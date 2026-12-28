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
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edit {
    pub path: Vec<u8>,
    pub change: String,
    before: Option<Fingerprint>,
    after: Option<Fingerprint>,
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
fn transfer(from: &File, old: &CStr, to: &File, new: &CStr, exchange: bool) -> io::Result<()> {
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
    if let Some(target) = &obj.link {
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
    })
}

fn preimage(dir: &File, leaf: &CStr) -> io::Result<Option<Fingerprint>> {
    let file = match open_at(dir, leaf, libc::O_RDONLY) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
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
        Ok((dir, leaf)) if preimage(&dir, &leaf)? == edit.before => Ok(()),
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
    for row in join_sorted(current, tree.files(path)) {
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
        // In-place replacement of a link needs proof of its live referent.
        // Leave those paths untouched until that proof is available.
        if before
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
        };
        check_edit(root, &edit)?;
        edits.push(edit);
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
            if preimage(&dir, &leaf)? != edit.after || preimage(&undo, &staged)? != edit.before {
                return Err(invalid());
            }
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
    mut journal: impl FnMut(&Progress) -> io::Result<()>,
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
    let edits = (0..plan.edits.len()).map(|i| Ok((plan.edits[i].path.clone(), i)));
    for row in join_sorted(edits, tree.files(None)) {
        let (_, edit, object) = row?;
        let Some(i) = edit else { continue };
        let edit = &plan.edits[i];
        if object.is_some() != edit.after.is_some() {
            return Err(invalid());
        }
        if let Some(obj) = object {
            let staged = name(i.to_string().as_bytes())?;
            write_object(tree, &obj, &undo, &staged).await?;
            if preimage(&undo, &staged)? != edit.after {
                return Err(invalid());
            }
        }
    }
    inventory.recheck(root)?;
    let mut applied_rules = None;
    for (index, edit) in plan.edits.iter().enumerate() {
        let record = |phase: &str| Progress {
            index,
            phase: phase.into(),
        };
        let staged = name(index.to_string().as_bytes())?;
        check_edit(root, edit)?;
        journal(&record("prepared"))?;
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
                .map(|_| open_at(&undo, &staged, libc::O_RDONLY))
                .transpose()?;
            rules.replace(&edit.path, next)?;
        }
        before_exchange()?;
        let (dir, leaf) = parent(root, &edit.path, edit.before.is_none())?;
        match (edit.before.is_some(), edit.after.is_some()) {
            (true, true) => transfer(&undo, &staged, &dir, &leaf, true)?,
            (true, false) => transfer(&dir, &leaf, &undo, &staged, false)?,
            (false, true) => transfer(&undo, &staged, &dir, &leaf, false)?,
            _ => return Err(invalid()),
        }
        // A writer may have changed the old inode after the last read.
        // Preserve the displacement even if either side is now unexpected.
        if preimage(&undo, &staged).ok().as_ref() != Some(&edit.before)
            || preimage(&dir, &leaf).ok().as_ref() != Some(&edit.after)
            || identity(&parent(root, &edit.path, false)?.0)? != identity(&dir)?
        {
            journal(&record("conflict"))?;
            return Err(io::Error::other(
                "concurrent change retained in restore recovery",
            ));
        }
        journal(&record("applied"))?;
    }
    plan.verify_result(root, recovery)?;
    Ok(RestoreReport {
        files: plan.edits.len(),
    })
}
