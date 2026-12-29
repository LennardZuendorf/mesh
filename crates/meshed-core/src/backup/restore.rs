//! No-follow extraction and recoverable same-volume restore. The daemon owns
//! source exclusion, staged-path checks, operation identity and durable journal.
use super::{
    read::{Object, VerifiedTree, invalid, join_sorted, validate, within},
    scan::{Inventory, Reason},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    ffi::{CStr, CString},
    fs::{File, Permissions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        io::{AsRawFd, FromRawFd},
    },
    path::Path,
};

mod subtree;

pub type RestoreError = io::Error;

#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct RestoreReport {
    pub files: usize,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize)]
pub struct Progress {
    pub index: usize,
    pub phase: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Fingerprint {
    mode: u32,
    sha256: [u8; 32],
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    members: Vec<Vec<u8>>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: Vec<u8>,
    pub change: String,
    before: Option<Fingerprint>,
    after: Option<Fingerprint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pin: Option<Pin>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RestorePlan {
    pub edits: Vec<Edit>,
    root: (u64, u64),
    commit: String,
}

fn identity(file: &File) -> io::Result<(u64, u64)> {
    let meta = file.metadata()?;
    Ok((meta.dev(), meta.ino()))
}

fn name(s: &[u8]) -> io::Result<CString> {
    if s.is_empty() || s == b"." || s == b".." || s.contains(&b'/') {
        return Err(invalid());
    }
    CString::new(s).map_err(|_| invalid())
}

fn open_at(parent: &File, child: &CStr, flags: i32) -> io::Result<File> {
    // SAFETY: parent and name remain valid. Adopt only the fresh descriptor.
    let fd = unsafe {
        libc::openat(
            parent.as_raw_fd(),
            child.as_ptr(),
            flags | libc::O_NONBLOCK | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            0o600 as libc::c_uint,
        )
    };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}
fn mkdir(parent: &File, child: &CStr) -> io::Result<()> {
    // SAFETY: child is one NUL-terminated component under a held descriptor.
    if unsafe { libc::mkdirat(parent.as_raw_fd(), child.as_ptr(), 0o700) } != 0 {
        return Err(io::Error::last_os_error());
    }
    parent.sync_all()
}

fn directory(parent: &File, child: &CStr) -> io::Result<File> {
    open_at(parent, child, libc::O_RDONLY | libc::O_DIRECTORY)
}

fn parent(root: &File, path: &[u8], create: bool) -> io::Result<(File, CString)> {
    let mut parts = path.split(|&b| b == b'/');
    let leaf = name(parts.next_back().ok_or_else(invalid)?)?;
    let mut dir = root.try_clone()?;
    for part in parts {
        let child = name(part)?;
        dir = match directory(&dir, &child) {
            Err(e) if create && e.kind() == io::ErrorKind::NotFound => {
                mkdir(&dir, &child)?;
                directory(&dir, &child)?
            }
            result => result?,
        };
        if dir.metadata()?.dev() != root.metadata()?.dev() {
            return Err(invalid());
        }
    }
    Ok((dir, leaf))
}

fn outside(path: &Path) -> io::Result<(File, CString)> {
    let dir = path.parent().ok_or_else(invalid)?;
    if !path.is_absolute() || dir.canonicalize()? != dir {
        return Err(invalid());
    }
    let mut current = File::open("/")?;
    for part in dir.iter().skip(1) {
        current = directory(&current, &name(part.as_bytes())?)?;
    }
    Ok((
        current,
        name(path.file_name().ok_or_else(invalid)?.as_bytes())?,
    ))
}

/// Both operations preserve any competing write. A missing platform primitive
/// never falls back to overwrite or a check followed by unlink.
pub(super) fn transfer(
    from: &File,
    old: &CStr,
    to: &File,
    new: &CStr,
    exchange: bool,
) -> io::Result<()> {
    // SAFETY: names live through the syscall. Both directories remain open.
    #[cfg(target_os = "macos")]
    let status = unsafe {
        libc::renameatx_np(
            from.as_raw_fd(),
            old.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
            if exchange {
                libc::RENAME_SWAP
            } else {
                libc::RENAME_EXCL
            },
        )
    };
    #[cfg(target_os = "linux")]
    let status = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            from.as_raw_fd(),
            old.as_ptr(),
            to.as_raw_fd(),
            new.as_ptr(),
            if exchange {
                libc::RENAME_EXCHANGE
            } else {
                libc::RENAME_NOREPLACE
            },
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    let status = {
        return Err(io::ErrorKind::Unsupported.into());
    };
    if status != 0 {
        return Err(io::Error::last_os_error());
    }
    from.sync_all()?;
    to.sync_all()
}

async fn write_object(
    tree: &VerifiedTree,
    obj: &Object,
    dir: &File,
    child: &CStr,
) -> io::Result<()> {
    if (obj.mode == 0o120000) != obj.link.is_some() {
        return Err(invalid());
    }
    if let Some(target) = &obj.link {
        super::read::validate_link(target)?;
        let target = CString::new(target.as_slice()).map_err(|_| invalid())?;
        // SAFETY: the target is validated relative text; symlinkat refuses existing entries.
        if unsafe { libc::symlinkat(target.as_ptr(), dir.as_raw_fd(), child.as_ptr()) } != 0 {
            return Err(io::Error::last_os_error());
        }
    } else {
        let mut input = tree.blob(obj).await?;
        let mut file = open_at(dir, child, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL)?;
        if io::copy(&mut input, &mut file)? != obj.size {
            return Err(invalid());
        }
        file.set_permissions(Permissions::from_mode(if obj.mode == 0o100755 {
            0o700
        } else {
            0o600
        }))?;
        file.sync_all()?;
    }
    dir.sync_all()
}

/// Write a recovery record through the same no-follow directory walk used
/// for extraction. Keep the parent pinned through creation and sync.
pub fn write_new_private_file(path: &Path, bytes: &[u8]) -> io::Result<()> {
    use std::io::Write;
    let (parent, leaf) = outside(path)?;
    let mut file = open_at(
        &parent,
        &leaf,
        libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL,
    )?;
    file.write_all(bytes)?;
    file.sync_all()?;
    parent.sync_all()?;
    if identity(&outside(path)?.0)? != identity(&parent)?
        || identity(&open_at(&parent, &leaf, libc::O_RDONLY)?)? != identity(&file)?
    {
        return Err(invalid());
    }
    Ok(())
}

pub async fn extract_new(tree: &VerifiedTree, destination: &Path) -> io::Result<RestoreReport> {
    extract_selected(tree, destination, None).await
}

pub async fn extract_selected(
    tree: &VerifiedTree,
    destination: &Path,
    path: Option<&[u8]>,
) -> io::Result<RestoreReport> {
    extract_checked(tree, destination, path, || Ok(())).await
}

/// Validate ownership immediately before creating a private stage and again
/// before publishing it. The caller keeps its exclusion through both checks.
pub async fn extract_checked(
    tree: &VerifiedTree,
    destination: &Path,
    path: Option<&[u8]>,
    mut check: impl FnMut() -> io::Result<()>,
) -> io::Result<RestoreReport> {
    if let Some(p) = path {
        validate(p)?;
        if tree.files(path).next().transpose()?.is_none() {
            return Err(invalid());
        }
    }
    let (parent_dir, dest) = outside(destination)?;
    // Reject visible conflicts before staging; exclusivity at publication
    // also protects a late arrival. Leave interrupted private stages identifiable.
    if !std::fs::symlink_metadata(destination).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
        return Err(invalid());
    }
    let mut id = [0; 16];
    File::open("/dev/urandom")?.read_exact(&mut id)?;
    let stage = name(format!(".mesh-restore-{:032x}", u128::from_ne_bytes(id)).as_bytes())?;
    check()?;
    mkdir(&parent_dir, &stage)?;
    let scratch = directory(&parent_dir, &stage)?;
    let mut files = 0;
    for row in tree.files(path) {
        let (key, obj) = row?;
        let (dir, leaf) = parent(&scratch, &key, true)?;
        write_object(tree, &obj, &dir, &leaf).await?;
        files += 1;
    }
    scratch.sync_all()?;
    check()?;
    if identity(&outside(destination)?.0)? != identity(&parent_dir)?
        || identity(&directory(&parent_dir, &stage)?)? != identity(&scratch)?
    {
        return Err(invalid());
    }
    transfer(&parent_dir, &stage, &parent_dir, &dest, false)?;
    Ok(RestoreReport { files })
}

fn digest(mut input: impl Read, mode: u32) -> io::Result<Fingerprint> {
    let mut buf = vec![0; 16384];
    let mut hash = Sha256::new();
    loop {
        let count = input.read(&mut buf)?;
        if count == 0 {
            break;
        }
        hash.update(&buf[..count]);
    }
    Ok(Fingerprint {
        mode,
        sha256: hash.finalize().into(),
        members: Vec::new(),
    })
}

fn preimage(
    dir: &File,
    leaf: &CStr,
    expected: &Option<Fingerprint>,
) -> io::Result<Option<Fingerprint>> {
    let Some(entry) = super::scan::restore_leaf(dir, leaf.to_bytes())? else {
        return Ok(None);
    };
    if entry.directory {
        let expected = expected
            .as_ref()
            .filter(|f| f.mode == subtree::DIRECTORY && !f.members.is_empty())
            .ok_or_else(invalid)?;
        return subtree::read(&directory(dir, leaf)?, &expected.members).map(Some);
    }
    if let Some(link) = entry.target {
        return digest(link.as_slice(), 0o120000).map(Some);
    }
    let file = open_at(dir, leaf, libc::O_RDONLY)?;
    if identity(&file)? != entry.identity {
        return Err(invalid());
    }
    let m = file.metadata()?;
    if !m.is_file() || m.nlink() != 1 || m.dev() != dir.metadata()?.dev() {
        return Err(invalid());
    }
    let mode = if m.mode() & 0o100 != 0 {
        0o100755
    } else {
        0o100644
    };
    let mark = digest(&file, mode)?;
    let current = file.metadata()?;
    if (m.ctime(), m.ctime_nsec(), m.len())
        != (current.ctime(), current.ctime_nsec(), current.len())
    {
        return Err(invalid());
    }
    Ok(Some(mark))
}

fn check_edit(root: &File, edit: &Edit) -> io::Result<()> {
    validate(&edit.path)?;
    match parent(root, &edit.path, false) {
        Ok((dir, leaf)) if preimage(&dir, &leaf, &edit.before)? == edit.before => Ok(()),
        Err(e) if edit.before.is_none() && e.kind() == io::ErrorKind::NotFound => Ok(()),
        _ => Err(invalid()),
    }
}

pub async fn preview_in_place(
    tree: &VerifiedTree,
    root: &File,
    inventory: &Inventory,
    path: Option<&[u8]>,
) -> io::Result<RestorePlan> {
    let mut plan = preview_guarded(tree, root, inventory, path, &Default::default(), false).await?;
    let pins = plan.pins(root)?;
    for (edit, pin) in plan.edits.iter_mut().zip(pins.0) {
        edit.pin = Some(pin);
    }
    Ok(plan)
}

/// A sync leaves unrelated held files in place. The caller has already
/// rejected changes to every held name, ancestor and descendant.
pub(super) async fn preview_guarded(
    tree: &VerifiedTree,
    root: &File,
    inventory: &Inventory,
    path: Option<&[u8]>,
    held: &std::collections::BTreeSet<Vec<u8>>,
    sync: bool,
) -> io::Result<RestorePlan> {
    if !tree.restricted {
        return Err(invalid());
    }
    if let Some(p) = path {
        validate(p)?;
        if tree.blocked()(p)? {
            return Err(invalid());
        }
    }
    let current = inventory.entries().filter_map(|row| match row {
        Err(e) => Some(Err(e)),
        Ok(entry)
            if !within(&entry.path, path)
                || held.contains(&entry.path)
                || entry.reason.excluded()
                || entry.reason == Reason::Directory =>
        {
            None
        }
        Ok(entry) if entry.reason != Reason::Include => Some(Err(invalid())),
        Ok(entry) => Some(Ok((entry.path.clone(), entry))),
    });
    let mut edits = vec![];
    let mut proposed = None;
    let files = tree.files(path).filter(|row| {
        !row.as_ref()
            .is_ok_and(|(key, _)| held.iter().any(|h| within(key, Some(h))))
    });
    for row in join_sorted(current, files) {
        let (key, entry, object) = row?;
        let before = match entry {
            Some(entry) => Some(digest(inventory.read_stable(root, &entry)?, entry.mode)?),
            None => None,
        };
        let after = match &object {
            Some(obj) => Some(digest(tree.blob(obj).await?, obj.mode)?),
            None => None,
        };
        if before == after {
            continue;
        }
        // Only sync authorizes a link as a leaf. In-place restore keeps
        // its existing restriction on changing links.
        if !sync
            && before
                .iter()
                .chain(after.iter())
                .any(|x| x.mode == 0o120000)
        {
            return Err(invalid());
        }
        let name = key.rsplit(|b| *b == b'/').next().ok_or_else(invalid)?;
        if name.eq_ignore_ascii_case(b".gitignore") {
            if name != b".gitignore" {
                return Err(invalid());
            }
            let rules = match &proposed {
                Some(rules) => rules,
                None => proposed.insert(inventory.proposed_rules()?),
            };
            let file = match object {
                Some(obj) => Some(tree.blob(&obj).await?),
                None => None,
            };
            rules.replace(&key, file)?;
        }
        let change = if before.is_none() {
            "create"
        } else if after.is_none() {
            "remove"
        } else {
            "replace"
        };
        let edit = Edit {
            path: key,
            change: change.into(),
            before,
            after,
            pin: None,
        };
        edits.push(edit);
    }
    let edits = if sync { subtree::group(edits)? } else { edits };
    for edit in &edits {
        check_edit(root, edit)?;
    }
    if let Some(rules) = proposed {
        rules.verify(inventory)?;
    }
    inventory.recheck(root)?;
    Ok(RestorePlan {
        edits,
        root: identity(root)?,
        commit: tree.version().commit.clone(),
    })
}

impl RestorePlan {
    /// Keep the source identity and selected commit when storing edits separately.
    pub fn header(&self) -> Self {
        Self {
            root: self.root,
            commit: self.commit.clone(),
            edits: Vec::new(),
        }
    }

    /// Recheck both sides at the end of the batch and after the daemon captures
    /// the result. An editor may still hold an open displaced file.
    pub fn verify_result(&self, root: &File, recovery: &Path) -> io::Result<()> {
        let (base, slot) = outside(recovery)?;
        let undo = directory(&base, &slot)?;
        let metadata = undo.metadata()?;
        if identity(root)? != self.root
            || metadata.dev() != self.root.0
            || metadata.mode() & 0o077 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(invalid());
        }
        for (index, edit) in self.edits.iter().enumerate() {
            validate(&edit.path)?;
            let (dir, leaf) = parent(root, &edit.path, false)?;
            let staged = name(index.to_string().as_bytes())?;
            if preimage(&dir, &leaf, &edit.after)? != edit.after
                || preimage(&undo, &staged, &edit.before)? != edit.before
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}

/// Directory and outgoing inode identities at preview, in edit order.
/// File contents and executable bits are already pinned by RestorePlan.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(super) struct Pins(Vec<Pin>);
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Pin {
    dir: Option<(u64, u64)>,
    file: Option<EntryId>,
}

impl RestorePlan {
    pub(super) fn pins(&self, root: &File) -> io::Result<Pins> {
        if identity(root)? != self.root {
            return Err(invalid());
        }
        let mut pins = Vec::new();
        for edit in &self.edits {
            check_edit(root, edit)?;
            let pin = match parent(root, &edit.path, false) {
                Ok((dir, leaf)) => Pin {
                    dir: Some(identity(&dir)?),
                    file: if edit.before.is_some() {
                        Some(entry_id(&dir, &leaf, &edit.before)?.ok_or_else(invalid)?)
                    } else {
                        None
                    },
                },
                Err(e) if edit.before.is_none() && e.kind() == io::ErrorKind::NotFound => Pin {
                    dir: None,
                    file: None,
                },
                Err(e) => return Err(e),
            };
            pins.push(pin);
        }
        Ok(Pins(pins))
    }
}

// Persist the actual incoming inodes before any source edit. A competing
// writer can recreate identical bytes at a prepared or installed name.
type Identity = (u64, u64);
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stage {
    directory: Identity,
    files: Vec<Option<EntryId>>,
}

// Leaf IDs retain their original two-number serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum EntryId {
    Leaf(Identity),
    Tree([u8; 32]),
}

fn entry_id(
    dir: &File,
    leaf: &CStr,
    expected: &Option<Fingerprint>,
) -> io::Result<Option<EntryId>> {
    let Some(entry) = super::scan::restore_leaf(dir, leaf.to_bytes())? else {
        return Ok(None);
    };
    if entry.directory
        && let Some(f) = expected
            .as_ref()
            .filter(|f| f.mode == subtree::DIRECTORY && !f.members.is_empty())
    {
        return subtree::tree_identity(&directory(dir, leaf)?, &f.members).map(Some);
    }
    Ok(Some(EntryId::Leaf(entry.identity)))
}

fn matches_entry(
    dir: &File,
    leaf: &CStr,
    id: Option<EntryId>,
    expected: &Option<Fingerprint>,
) -> io::Result<bool> {
    Ok(entry_id(dir, leaf, expected)? == id
        && preimage(dir, leaf, expected)?.as_ref() == expected.as_ref()
        && entry_id(dir, leaf, expected)? == id)
}

impl Stage {
    fn record(plan: &RestorePlan, undo: &File, recovery: &Path) -> io::Result<Self> {
        let mut files = Vec::new();
        for (i, edit) in plan.edits.iter().enumerate() {
            let incoming = name(format!("new-{i}").as_bytes())?;
            let id = entry_id(undo, &incoming, &edit.after)?;
            if id.is_some() != edit.after.is_some() {
                return Err(invalid());
            }
            files.push(id);
        }
        let stage = Self {
            directory: identity(undo)?,
            files,
        };
        write_new_private_file(&recovery.join("staged"), &serde_json::to_vec(&stage)?)?;
        Ok(stage)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Step {
    Waiting,
    Prepared,
    Displaced,
    Installed,
}

/// A parent created during application could not be pinned at preview.
/// Persist its identity before installing the first new file there.
fn new_parent(undo: &File, index: usize) -> io::Result<Option<Identity>> {
    match open_at(
        undo,
        &name(format!("parent-{index}").as_bytes())?,
        libc::O_RDONLY,
    ) {
        Ok(file) => Ok(Some(serde_json::from_reader(file)?)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn has_phase(dir: &File, index: usize, phase: &str) -> io::Result<bool> {
    let key = name(format!("{index}-{phase}").as_bytes())?;
    match open_at(dir, &key, libc::O_RDONLY) {
        Ok(file) => {
            let m = file.metadata()?;
            if !m.is_file()
                || m.nlink() != 1
                || m.len() != 0
                || m.uid() != unsafe { libc::geteuid() }
            {
                return Err(invalid());
            }
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

impl RestorePlan {
    /// Compare all three names before resuming the first incomplete step.
    /// A rename can commit immediately before its progress record, so either
    /// adjacent state is admissible only with the exact retained identities.
    fn steps(
        &self,
        root: &File,
        pins: &Pins,
        stage: &Stage,
        undo: &File,
        operation: &File,
    ) -> io::Result<Vec<Step>> {
        let meta = undo.metadata()?;
        if identity(root)? != self.root
            || identity(undo)? != stage.directory
            || meta.dev() != self.root.0
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || self.edits.len() != pins.0.len()
            || self.edits.len() != stage.files.len()
            || !self.edits.windows(2).all(|p| p[0].path < p[1].path)
        {
            return Err(invalid());
        }
        let mut steps = Vec::new();
        let mut pending = false;
        for (i, edit) in self.edits.iter().enumerate() {
            validate(&edit.path)?;
            let prepared = has_phase(operation, i, "prepared")?;
            let displaced = has_phase(operation, i, "displaced")?;
            let applied = has_phase(operation, i, "applied")?;
            let pin = &pins.0[i];
            let after = stage.files[i];
            let parent_id = match pin.dir {
                Some(id) => Some(id),
                None => new_parent(undo, i)?,
            };
            if has_phase(operation, i, "conflict")?
                || (pending && prepared)
                || (!prepared && (displaced || applied))
                || (displaced && pin.file.is_none())
                || pin.file.is_some() != edit.before.is_some()
                || after.is_some() != edit.after.is_some()
                || (pin.file.is_none() && after.is_none())
            {
                return Err(invalid());
            }
            let saved = name(i.to_string().as_bytes())?;
            let incoming = name(format!("new-{i}").as_bytes())?;
            let (before_live, missing, installed) = match parent(root, &edit.path, false) {
                Ok((dir, leaf)) => {
                    if parent_id.is_some_and(|expected| identity(&dir).ok() != Some(expected)) {
                        return Err(invalid());
                    }
                    (
                        matches_entry(&dir, &leaf, pin.file, &edit.before)?,
                        entry_id(&dir, &leaf, &None)?.is_none(),
                        matches_entry(&dir, &leaf, after, &edit.after)?,
                    )
                }
                Err(e)
                    if e.kind() == io::ErrorKind::NotFound
                        && parent_id.is_none()
                        && pin.file.is_none() =>
                {
                    (true, true, false)
                }
                Err(e) => return Err(e),
            };
            let old_ok = matches_entry(undo, &saved, pin.file, &edit.before)?;
            let staged = matches_entry(undo, &incoming, after, &edit.after)?;
            let step = if !applied
                && !displaced
                && before_live
                && staged
                && entry_id(undo, &saved, &None)?.is_none()
            {
                if prepared {
                    Step::Prepared
                } else {
                    Step::Waiting
                }
            } else if prepared
                && !applied
                && missing
                && pin.file.is_some()
                && old_ok
                && staged
                && after.is_some()
            {
                Step::Displaced
            } else if prepared
                && installed
                && parent_id.is_some()
                && old_ok
                && entry_id(undo, &incoming, &None)?.is_none()
                && (displaced || pin.file.is_none() || (!applied && after.is_none()))
            {
                Step::Installed
            } else {
                return Err(invalid());
            };
            pending |= !applied;
            steps.push(step);
        }
        Ok(steps)
    }

    pub(super) fn resume_install(
        &self,
        root: &File,
        inventory: &Inventory,
        pins: &Pins,
        recovery: &Path,
        index_started: bool,
        check: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let (operation, slot) = outside(recovery)?;
        let undo = directory(&operation, &slot)?;
        let stage: Stage = serde_json::from_reader(open_at(&undo, c"staged", libc::O_RDONLY)?)?;
        let steps = self.steps(root, pins, &stage, &undo, &operation)?;
        if index_started && steps.iter().any(|s| *s != Step::Installed) {
            return Err(invalid());
        }
        inventory.recheck(root)?;
        check()?;
        let mark = |progress: &Progress| {
            if !has_phase(&operation, progress.index, &progress.phase)? {
                write_new_private_file(
                    &recovery
                        .parent()
                        .ok_or_else(invalid)?
                        .join(format!("{}-{}", progress.index, progress.phase)),
                    b"",
                )?;
            }
            Ok(())
        };
        // Recreate any marker missing between a rename and its fsync.
        for (index, step) in steps.iter().enumerate() {
            if *step == Step::Installed {
                if pins.0[index].file.is_some() {
                    mark(&Progress {
                        index,
                        phase: "displaced".into(),
                    })?;
                }
                mark(&Progress {
                    index,
                    phase: "applied".into(),
                })?;
            } else if *step == Step::Displaced {
                mark(&Progress {
                    index,
                    phase: "displaced".into(),
                })?;
            }
        }
        check()?;
        self.install(
            root,
            inventory,
            recovery,
            &undo,
            check,
            mark,
            (pins, &steps, &stage),
        )?;
        if self
            .steps(root, pins, &stage, &undo, &operation)?
            .iter()
            .any(|s| *s != Step::Installed)
        {
            return Err(invalid());
        }
        Ok(())
    }
}
pub async fn apply_in_place(
    tree: &VerifiedTree,
    root: &File,
    inventory: &Inventory,
    plan: &RestorePlan,
    recovery: &Path,
    before_exchange: impl Fn() -> io::Result<()>,
    journal: impl FnMut(&Progress) -> io::Result<()>,
) -> io::Result<RestoreReport> {
    let pins = plan.pins(root)?;
    if plan
        .edits
        .iter()
        .map(|e| e.pin.as_ref())
        .ne(pins.0.iter().map(Some))
    {
        return Err(invalid());
    }
    apply_guarded(
        tree,
        root,
        inventory,
        plan,
        recovery,
        before_exchange,
        journal,
        &pins,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn apply_guarded(
    tree: &VerifiedTree,
    root: &File,
    inventory: &Inventory,
    plan: &RestorePlan,
    recovery: &Path,
    before_exchange: impl Fn() -> io::Result<()>,
    journal: impl FnMut(&Progress) -> io::Result<()>,
    pins: &Pins,
) -> io::Result<RestoreReport> {
    if !tree.restricted || identity(root)? != plan.root || tree.version().commit != plan.commit {
        return Err(invalid());
    }
    let (base, slot) = outside(recovery)?;
    if plan.root.0 != base.metadata()?.dev() {
        return Err(io::ErrorKind::Unsupported.into());
    }
    if !plan
        .edits
        .windows(2)
        .all(|pair| pair[0].path < pair[1].path)
    {
        return Err(invalid());
    }
    let mut blocked = tree.blocked();
    for edit in &plan.edits {
        if blocked(&edit.path)? {
            return Err(invalid());
        }
        check_edit(root, edit)?;
    }
    mkdir(&base, &slot)?;
    let undo = directory(&base, &slot)?;
    // Prepare and verify every new file before the first source change.
    let mut files = std::collections::BTreeMap::new();
    for (i, edit) in plan.edits.iter().enumerate() {
        if let Some(after) = &edit.after
            && after.mode == subtree::DIRECTORY
        {
            mkdir(&undo, &name(format!("new-{i}").as_bytes())?)?;
            for member in &after.members {
                files.insert(
                    [edit.path.as_slice(), b"/", member].concat(),
                    (i, Some(member)),
                );
            }
        } else {
            files.insert(edit.path.clone(), (i, None));
        }
    }
    for row in join_sorted(files.into_iter().map(Ok), tree.files(None)) {
        let (_, edit, object) = row?;
        let Some((i, member)) = edit else { continue };
        if object.is_some() != plan.edits[i].after.is_some() {
            return Err(invalid());
        }
        if let Some(obj) = object {
            let staged = name(format!("new-{i}").as_bytes())?;
            if let Some(member) = member {
                let (base, leaf) = parent(&directory(&undo, &staged)?, member, true)?;
                write_object(tree, &obj, &base, &leaf).await?;
            } else {
                write_object(tree, &obj, &undo, &staged).await?;
            }
        }
    }
    for (i, edit) in plan.edits.iter().enumerate() {
        let staged = name(format!("new-{i}").as_bytes())?;
        if preimage(&undo, &staged, &edit.after)? != edit.after {
            return Err(invalid());
        }
    }
    inventory.recheck(root)?;
    let stage = Stage::record(plan, &undo, recovery)?;
    let steps = vec![Step::Waiting; plan.edits.len()];
    plan.install(
        root,
        inventory,
        recovery,
        &undo,
        before_exchange,
        journal,
        (pins, &steps, &stage),
    )
}

impl RestorePlan {
    #[allow(clippy::too_many_arguments)]
    fn install(
        &self,
        root: &File,
        inventory: &Inventory,
        recovery: &Path,
        undo: &File,
        before_exchange: impl Fn() -> io::Result<()>,
        mut journal: impl FnMut(&Progress) -> io::Result<()>,
        (pins, steps, stage): (&Pins, &[Step], &Stage),
    ) -> io::Result<RestoreReport> {
        let mut applied_rules = if steps.iter().any(|s| *s != Step::Waiting) {
            Some(inventory.proposed_rules()?)
        } else {
            None
        };
        for (index, edit) in self.edits.iter().enumerate() {
            let step = steps[index];
            if step == Step::Installed {
                continue;
            }
            let record = |phase: &str| Progress {
                index,
                phase: phase.into(),
            };
            let staged = name(index.to_string().as_bytes())?;
            let incoming = name(format!("new-{index}").as_bytes())?;
            if step != Step::Displaced {
                check_edit(root, edit)?;
            }
            if step == Step::Waiting {
                journal(&record("prepared"))?;
            }
            inventory.check_restore_path(root, &edit.path, applied_rules.as_ref())?;
            // Use the reviewed staged bytes as the expected rule for subsequent
            // edits. Never adopt an editor's replacement as part of this restore.
            if edit.path.rsplit(|&b| b == b'/').next() == Some(b".gitignore") {
                let rules = match &applied_rules {
                    Some(rules) => rules,
                    None => applied_rules.insert(inventory.proposed_rules()?),
                };
                let next = edit
                    .after
                    .as_ref()
                    .map(|_| open_at(undo, &incoming, libc::O_RDONLY))
                    .transpose()?;
                rules.replace(&edit.path, next)?;
            }
            let pin = pins.0.get(index).ok_or_else(invalid)?;
            if edit.before.is_none() {
                before_exchange()?; // Opening a missing parent may create it.
            }
            let (dir, leaf) = parent(root, &edit.path, edit.before.is_none())?;
            let parent_id = identity(&dir)?;
            match pin.dir.or(new_parent(undo, index)?) {
                Some(expected) if parent_id != expected => return Err(invalid()),
                Some(_) => (),
                None => write_new_private_file(
                    &recovery.join(format!("parent-{index}")),
                    &serde_json::to_vec(&parent_id)?,
                )?,
            }
            // A racing writer keeps its open inode in private recovery.
            if let Some(expected) = pin.file
                && step != Step::Displaced
            {
                if !matches_entry(&dir, &leaf, Some(expected), &edit.before)? {
                    journal(&record("conflict"))?;
                    return Err(invalid());
                }
                before_exchange()?;
                // Recheck the whole directory after the last callback. A new
                // private descendant must stay in the source, not move to undo.
                if matches!(expected, EntryId::Tree(_))
                    && !matches_entry(&dir, &leaf, Some(expected), &edit.before)?
                {
                    return Err(invalid());
                }
                transfer(&dir, &leaf, undo, &staged, false)?;
                journal(&record("displaced"))?;
            }
            if edit.after.is_some() {
                before_exchange()?;
                if identity(&parent(root, &edit.path, false)?.0)? != parent_id
                    || !matches_entry(undo, &incoming, stage.files[index], &edit.after)?
                {
                    return Err(invalid());
                }
            }
            // Validate what actually moved before publishing anything. Never
            // replace a name that an editor recreated during displacement.
            if !matches_entry(undo, &staged, pin.file, &edit.before)? {
                journal(&record("conflict"))?;
                return Err(io::Error::other("displaced entry changed during restore"));
            }
            if edit.after.is_some() {
                transfer(undo, &incoming, &dir, &leaf, false)?;
            }
            if !matches_entry(undo, &staged, pin.file, &edit.before)?
                || !matches_entry(&dir, &leaf, stage.files[index], &edit.after)?
                || identity(&parent(root, &edit.path, false)?.0)? != parent_id
            {
                journal(&record("conflict"))?;
                return Err(io::Error::other(
                    "concurrent change retained in restore recovery",
                ));
            }
            journal(&record("applied"))?;
        }
        self.verify_in_place_result(root, recovery)?;
        Ok(RestoreReport {
            files: self.edits.len(),
        })
    }

    /// During capture and receipt recovery, identical bytes at a replacement
    /// inode are not evidence that this operation installed the current file.
    pub fn verify_in_place_result(&self, root: &File, recovery: &Path) -> io::Result<()> {
        self.verify_result(root, recovery)?;
        // Legacy saved journals predate pins. Sync checks its own transaction pins.
        if self.edits.iter().all(|edit| edit.pin.is_none()) {
            return Ok(());
        }
        let (base, slot) = outside(recovery)?;
        let undo = directory(&base, &slot)?;
        let stage: Stage = serde_json::from_reader(open_at(&undo, c"staged", libc::O_RDONLY)?)?;
        if stage.directory != identity(&undo)? || stage.files.len() != self.edits.len() {
            return Err(invalid());
        }
        for (index, edit) in self.edits.iter().enumerate() {
            let pin = edit.pin.as_ref().ok_or_else(invalid)?;
            let (dir, leaf) = parent(root, &edit.path, false)?;
            let saved = name(index.to_string().as_bytes())?;
            if pin.dir.or(new_parent(&undo, index)?) != Some(identity(&dir)?)
                || entry_id(&dir, &leaf, &edit.after)? != stage.files[index]
                || entry_id(&undo, &saved, &edit.before)? != pin.file
            {
                return Err(invalid());
            }
        }
        Ok(())
    }
}
