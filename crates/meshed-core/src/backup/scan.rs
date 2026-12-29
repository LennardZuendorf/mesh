//! Descriptor-relative, read-only inventory of a working folder.
use crate::{GitRunner, OperationContext, OperationId, ProcessGitRunner};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    ffi::{CStr, CString, OsStr},
    fs::{self, File},
    io::{self, BufRead, BufReader, BufWriter, Read, Seek, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
        io::{AsRawFd, FromRawFd, IntoRawFd},
    },
    path::{Path, PathBuf},
    time::Duration,
};
use tempfile::{NamedTempFile, TempDir};

pub type ScanError = io::Error;

#[derive(Clone, Debug)]
pub struct ScanPolicy {
    pub byte_limit: u64,
    pub exclusions: Vec<Vec<u8>>,
}
impl Default for ScanPolicy {
    fn default() -> Self {
        Self {
            byte_limit: u64::MAX,
            exclusions: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub enum Reason {
    Include,
    Directory,
    Git,
    Excluded,
    Ignored,
    Oversized,
    Unreadable,
    Unsupported,
    UnsafeLink,
    Changed,
}
impl Reason {
    pub fn excluded(self) -> bool {
        matches!(self, Self::Git | Self::Excluded | Self::Ignored)
    }
    pub fn held(self) -> bool {
        !self.excluded() && !matches!(self, Self::Include | Self::Directory)
    }
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Include => "included",
            Self::Directory => "directory",
            Self::Git => "git",
            Self::Excluded => "excluded",
            Self::Ignored => "ignored",
            Self::Oversized => "oversized",
            Self::Unreadable => "unreadable",
            Self::Unsupported => "unsupported",
            Self::UnsafeLink => "unsafe_link",
            Self::Changed => "changed",
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Entry {
    pub path: Vec<u8>,
    pub mode: u32,
    pub size: u64,
    pub reason: Reason,
    stamp: Option<Stamp>,
    entered: bool,
    parents: Vec<Stamp>,
}

const PAGE: usize = 512;
const MAX_DEPTH: usize = 128;
const MAX_RULE_BYTES: u64 = 8 * 1024 * 1024;
const INFO: &str = ".git/info/exclude";
const CONFIGURED: &str = ".git/info/mesh-excludes";

fn changed() -> io::Error {
    io::Error::other("source changed during scan")
}
fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsafe backup path")
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Stamp {
    dev: u64,
    ino: u64,
    size: u64,
    mode: u32,
    links: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl Stamp {
    fn of(file: &File) -> io::Result<Self> {
        let m = file.metadata()?;
        Ok(Self {
            dev: m.dev(),
            ino: m.ino(),
            size: m.len(),
            mode: m.mode(),
            links: m.nlink(),
            modified: (m.mtime(), m.mtime_nsec()),
            changed: (m.ctime(), m.ctime_nsec()),
        })
    }
    fn check(&self, file: &File) -> io::Result<()> {
        if *self == Self::of(file)? {
            Ok(())
        } else {
            Err(changed())
        }
    }
    fn dir(self) -> bool {
        self.mode & 0o170000 == 0o040000
    }
    fn git_mode(self) -> u32 {
        match self.mode & 0o170000 {
            0o100000 if self.mode & 0o100 != 0 => 0o100755,
            0o100000 => 0o100644,
            mode => mode,
        }
    }
}

fn name(s: &[u8]) -> io::Result<CString> {
    if s.is_empty() || s.contains(&b'/') || s == b".." {
        return Err(invalid());
    }
    CString::new(s).map_err(|_| invalid())
}

fn open(parent: &File, child: &[u8], directory: bool) -> io::Result<File> {
    let name = name(child)?;
    let flags = libc::O_RDONLY
        | libc::O_CLOEXEC
        | libc::O_NOFOLLOW
        | libc::O_NONBLOCK
        | if directory { libc::O_DIRECTORY } else { 0 };
    // SAFETY: name lives for this call. Only a new, successful fd is adopted.
    let fd = unsafe { libc::openat(parent.as_raw_fd(), name.as_ptr(), flags) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { File::from_raw_fd(fd) })
}

#[allow(clippy::unnecessary_cast)] // Different libc field widths on Darwin and Linux.
fn stat(parent: &File, child: &[u8]) -> io::Result<Stamp> {
    let name = name(child)?;
    let mut m = std::mem::MaybeUninit::uninit();
    // SAFETY: fstatat initializes m on success. Never follow the leaf.
    if unsafe {
        libc::fstatat(
            parent.as_raw_fd(),
            name.as_ptr(),
            m.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } < 0
    {
        return Err(io::Error::last_os_error());
    }
    let m = unsafe { m.assume_init() };
    Ok(Stamp {
        dev: m.st_dev as u64,
        ino: m.st_ino as u64,
        mode: m.st_mode as u32,
        size: m.st_size as u64,
        links: m.st_nlink as u64,
        modified: (m.st_mtime, m.st_mtime_nsec),
        changed: (m.st_ctime, m.st_ctime_nsec),
    })
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}

fn link(parent: &File, child: &[u8]) -> io::Result<Vec<u8>> {
    let name = name(child)?;
    let mut buf = vec![0u8; libc::PATH_MAX as usize + 1];
    // SAFETY: readlinkat writes at most buf.len() bytes, without a trailing nul.
    let n = unsafe {
        libc::readlinkat(
            parent.as_raw_fd(),
            name.as_ptr(),
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if n < 0 {
        return Err(io::Error::last_os_error());
    }
    if n as usize == buf.len() {
        return Err(invalid());
    }
    buf.truncate(n as usize);
    Ok(buf)
}

struct Directory(*mut libc::DIR);
impl Drop for Directory {
    fn drop(&mut self) {
        unsafe {
            libc::closedir(self.0);
        }
    }
}

impl Directory {
    fn new(dir: &File) -> io::Result<Self> {
        // dup() shares its directory cursor. Reopen "." for independent rescans.
        let fd = open(dir, b".", true)?.into_raw_fd();
        // SAFETY: fdopendir takes ownership on success only.
        let stream = unsafe { libc::fdopendir(fd) };
        if stream.is_null() {
            let error = io::Error::last_os_error();
            unsafe {
                libc::close(fd);
            }
            return Err(error);
        }
        Ok(Self(stream))
    }
    fn next(&mut self) -> io::Result<Option<&[u8]>> {
        // SAFETY: the name remains valid until this stream advances. Distinguish
        // errors from EOF, otherwise an interrupted listing implies deletions.
        unsafe {
            #[cfg(target_os = "macos")]
            let errno = libc::__error();
            #[cfg(target_os = "linux")]
            let errno = libc::__errno_location();
            *errno = 0;
            let item = libc::readdir(self.0);
            if item.is_null() {
                return if *errno == 0 {
                    Ok(None)
                } else {
                    Err(io::Error::last_os_error())
                };
            }
            Ok(Some(CStr::from_ptr((*item).d_name.as_ptr()).to_bytes()))
        }
    }
}

fn git_name(name: &[u8]) -> bool {
    name.eq_ignore_ascii_case(b".git") || name.eq_ignore_ascii_case(b"git~1")
}

// Git checks these names even in a bare backup. It also recognizes HFS+
// ignorable characters, NTFS streams and the DOS short names below.
pub(super) fn reserved_git_name(name: &[u8], symlink: bool) -> bool {
    if !matches!(
        name.first(),
        Some(b'.' | b'g' | b'G' | b'm' | b'M' | 128..=255)
    ) {
        return false;
    }
    let name = name.split(|&b| b == b':').next().unwrap_or_default();
    let Ok(name) = std::str::from_utf8(name) else {
        return false;
    };
    let folded: String = name.chars()
        .filter(|c| !matches!(*c, '\u{200c}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{206a}'..='\u{206f}' | '\u{feff}'))
        .map(|c| c.to_ascii_lowercase())
        .collect();
    let name = folded.trim_end_matches(['.', ' ']);
    let matches = |full: &str, hash: &str| {
        if name == full {
            return true;
        }
        let Some((prefix, number)) = name.split_once('~') else {
            return false;
        };
        name.len() == 8
            && !prefix.is_empty()
            && ((prefix == &full[1..7] && matches!(number, "1" | "2" | "3" | "4"))
                || (hash.starts_with(prefix)
                    && !number.starts_with('0')
                    && number.bytes().all(|b| b.is_ascii_digit())))
    };
    matches(".gitmodules", "gi7eba")
        || matches(".gitattributes", "gi7d29")
        || (symlink && (matches(".mailmap", "maba30") || matches(".gitignore", "gi250a")))
}

fn safe_link(text: &[u8]) -> bool {
    super::read::validate_link(text).is_ok()
}

// Keep each raw sibling alongside its folded key. Sorting makes all
// collisions adjacent, even when they span private runs. No alias group
// needs to fit in memory and we never descend into an ambiguous directory.
pub(super) fn siblings(
    dir: &File,
) -> io::Result<impl Iterator<Item = io::Result<(Vec<u8>, bool)>> + use<>> {
    let mut listing = Directory::new(dir)?;
    let mut names = super::history::Distinct::default();
    while let Some(child) = listing.next()? {
        if matches!(child, b"." | b"..") {
            continue;
        }
        let mut key = super::read::alias_key(child);
        key.push(0);
        key.extend_from_slice(child);
        names.insert(&key)?;
    }
    let mut rows = names.sorted()?.peekable();
    let mut same_as_previous = false;
    Ok(std::iter::from_fn(move || {
        let row = rows.next()?;
        Some(row.and_then(|row| {
            let separator = row.iter().position(|&b| b == 0).ok_or_else(invalid)?;
            let (prefix, child) = row.split_at(separator + 1);
            let same_as_next = match rows.peek() {
                Some(Ok(next)) => next.starts_with(prefix),
                Some(Err(_)) => return Err(invalid()),
                None => false,
            };
            let ambiguous = same_as_previous || same_as_next;
            same_as_previous = same_as_next;
            Ok((child.to_vec(), ambiguous))
        }))
    }))
}

fn checked_link(parent: &File, child: &[u8], stamp: Stamp) -> io::Result<Vec<u8>> {
    let bytes = link(parent, child)?;
    if bytes.len() as u64 != stamp.size || !safe_link(&bytes) || stat(parent, child)? != stamp {
        return Err(invalid());
    }
    Ok(bytes)
}

pub(super) struct RestoreLeaf {
    pub(super) identity: (u64, u64),
    pub(super) target: Option<Vec<u8>>,
    pub(super) directory: bool,
}

/// Read the entry itself, even when a relative target is dangling in staging.
/// A rename during readlinkat invalidates both the target and its identity.
pub(super) fn restore_leaf(parent: &File, child: &[u8]) -> io::Result<Option<RestoreLeaf>> {
    let Some(stamp) = optional(stat(parent, child))? else {
        return Ok(None);
    };
    if (!stamp.dir() && stamp.links != 1) || stamp.dev != parent.metadata()?.dev() {
        return Err(invalid());
    }
    let target = match stamp.git_mode() {
        0o120000 => Some(checked_link(parent, child, stamp)?),
        0o100644 | 0o100755 | 0o040000 => None,
        _ => return Err(invalid()),
    };
    Ok(Some(RestoreLeaf {
        identity: (stamp.dev, stamp.ino),
        directory: stamp.dir(),
        target,
    }))
}

fn copy_checked(parent: &File, child: &[u8], stamp: Stamp, to: &mut File) -> io::Result<()> {
    if stamp.git_mode() == 0o120000 {
        to.write_all(&checked_link(parent, child, stamp)?)?;
    } else {
        let mut file = open(parent, child, false)?;
        stamp.check(&file)?;
        if io::copy(&mut (&mut file).take(stamp.size), to)? != stamp.size {
            return Err(changed());
        }
        stamp.check(&file)?;
    }
    if stat(parent, child)? != stamp {
        return Err(changed());
    }
    Ok(())
}

impl Entry {
    // A directory probe ending in "/" can match a wildcard even though
    // Git re-includes some children. Check those filenames against the
    // saved rules individually. Explicit exclusions always block a subtree.
    /// Parent timestamps change when a sibling is installed. Parent identity
    /// and the complete leaf stamp must remain stable throughout the batch.
    pub(super) fn held_stamp(&self) -> io::Result<Option<Vec<u8>>> {
        let Some(stamp) = self.stamp else {
            return Ok(None);
        };
        let parents = self
            .parents
            .iter()
            .map(|p| (p.dev, p.ino))
            .collect::<Vec<_>>();
        Ok(Some(serde_json::to_vec(&(self.reason, stamp, parents))?))
    }

    pub(super) fn blocks_history(&self) -> bool {
        self.reason.excluded() && !(self.entered && self.reason == Reason::Ignored)
    }

    fn parent<'a>(&'a self, root: &File) -> io::Result<(File, &'a [u8])> {
        let mut parent = root.try_clone()?;
        let mut parts = self.path.split(|&b| b == b'/');
        let leaf = parts.next_back().ok_or_else(invalid)?;
        let mut ancestors = self.parents.iter();
        for part in parts {
            parent = open(&parent, part, true)?;
            ancestors.next().ok_or_else(invalid)?.check(&parent)?;
        }
        if ancestors.next().is_some() {
            return Err(invalid());
        }
        Ok((parent, leaf))
    }
}

mod recovery;
pub(super) use recovery::RetainedRules;

pub struct Inventory {
    root: Stamp,
    data: NamedTempFile,
    scratch: TempDir,
    common: Option<RepositoryRules>,
    ignore_case: Option<bool>,
    rules: bool,
    excluded: u64,
}

struct RepositoryRules {
    git: File,
    exclude: Option<Stamp>,
    configured: Option<(PathBuf, Stamp)>,
}

fn records(file: File) -> impl Iterator<Item = io::Result<Entry>> {
    BufReader::new(file)
        .lines()
        .map(|line| Ok(serde_json::from_str(&line?)?))
}

/// A private copy of the active rules with the reviewed edits overlaid.
pub(super) struct ProposedRules(TempDir);

impl ProposedRules {
    pub(super) fn replace(&self, path: &[u8], file: Option<File>) -> io::Result<()> {
        super::read::validate(path)?;
        let target = self.0.path().join(OsStr::from_bytes(path));
        if let Some(mut file) = file {
            if file.metadata()?.len() > MAX_RULE_BYTES {
                return Err(invalid());
            }
            fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
            io::copy(&mut file, &mut File::create(target)?)?;
        } else {
            fs::remove_file(target)?;
        }
        Ok(())
    }

    pub(super) fn check_eligible(&self, paths: &[Vec<u8>]) -> io::Result<()> {
        if !Inventory::ignored_at(self.0.path(), paths)?.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }

    pub(super) fn verify(&self, inventory: &Inventory) -> io::Result<()> {
        inventory.check_rules(self.0.path(), Reason::Ignored)
    }
}

impl Inventory {
    pub fn excluded(&self) -> u64 {
        self.excluded
    }

    pub fn entries(&self) -> impl Iterator<Item = Result<Entry, ScanError>> + Send {
        match self.data.reopen() {
            Ok(file) => {
                Box::new(records(file)) as Box<dyn Iterator<Item = io::Result<Entry>> + Send>
            }
            Err(e) => Box::new(std::iter::once(Err(e))),
        }
    }

    /// Historical paths may no longer be present, but current ignore rules
    /// still govern reads. Never query the original worktree.
    pub fn ignored_paths(&self, paths: &[Vec<u8>]) -> io::Result<BTreeSet<Vec<u8>>> {
        for path in paths {
            validate_relative(path)?;
        }
        if !self.rules || paths.is_empty() {
            return Ok(BTreeSet::new());
        }
        Self::ignored_at(self.scratch.path(), paths)
    }

    fn ignored_at(scratch: &Path, paths: &[Vec<u8>]) -> io::Result<BTreeSet<Vec<u8>>> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    let mut ignored = BTreeSet::new();
                    for page in paths.chunks(PAGE) {
                        let mut input = Vec::new();
                        for path in page {
                            input.extend_from_slice(b"./");
                            input.extend_from_slice(path);
                            input.push(0);
                        }
                        let output = git(
                            &runtime,
                            scratch,
                            &["check-ignore", "--no-index", "-z", "--stdin"],
                            Some(&input),
                        )?;
                        for raw in output.split(|&b| b == 0).filter(|p| !p.is_empty()) {
                            let path = raw.strip_prefix(b"./").ok_or_else(invalid)?;
                            ignored.insert(path.to_vec());
                        }
                    }
                    Ok(ignored)
                })
                .join()
                .map_err(|_| io::Error::other("ignore check failed"))?
        })
    }

    /// Recheck the post-exchange inventory against the original private rules.
    /// This also catches a newly arrived file that was absent from the preview.
    pub fn check_restore_capture(&self, after: &Inventory) -> io::Result<()> {
        if self.rules {
            after.check_rules(self.scratch.path(), Reason::Include)?;
        }
        Ok(())
    }

    fn check_rules(&self, scratch: &Path, reason: Reason) -> io::Result<()> {
        let mut paths = Vec::new();
        let check = |paths: &[Vec<u8>]| {
            let ignored = Self::ignored_at(scratch, paths)?;
            let expected = if reason == Reason::Ignored {
                paths.len()
            } else {
                0
            };
            if ignored.len() != expected {
                return Err(invalid());
            }
            Ok(())
        };
        for entry in self.entries() {
            let entry = entry?;
            if entry.reason == reason && entry.mode != 0o040000 {
                paths.push(entry.path);
                if paths.len() == PAGE {
                    check(&paths)?;
                    paths.clear();
                }
            }
        }
        if !paths.is_empty() {
            check(&paths)?;
        }
        Ok(())
    }

    fn init_rules(directory: &Path, ignore_case: Option<bool>) -> io::Result<()> {
        std::thread::scope(|scope| {
            scope
                .spawn(|| {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()?;
                    init_rules(&runtime, directory, ignore_case)
                })
                .join()
                .map_err(|_| io::Error::other("ignore initialization failed"))?
        })?;
        Ok(())
    }

    pub(super) fn proposed_rules(&self) -> io::Result<ProposedRules> {
        let proposed = ProposedRules(tempfile::tempdir_in(self.scratch.path())?);
        Self::init_rules(proposed.0.path(), self.ignore_case)?;
        for rule in [INFO, CONFIGURED] {
            if self.scratch.path().join(rule).try_exists()? {
                let target = proposed.0.path().join(rule);
                fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
                fs::copy(self.scratch.path().join(rule), target)?;
            }
        }
        for row in self.entries() {
            let path = row?.path;
            if path.rsplit(|&b| b == b'/').next() == Some(b".gitignore") {
                let file = File::open(self.scratch.path().join(OsStr::from_bytes(&path)))?;
                proposed.replace(&path, Some(file))?;
            }
        }
        Ok(proposed)
    }

    /// The caller can hash this private file with no source access by Git.
    pub fn read_stable(&self, root: &File, entry: &Entry) -> Result<File, ScanError> {
        if entry.reason != Reason::Include {
            return Err(invalid());
        }
        self.root.check(root)?;
        let (parent, leaf) = entry.parent(root)?;
        let stamp = entry.stamp.ok_or_else(invalid)?;
        if stamp != stat(&parent, leaf)? {
            return Err(changed());
        }
        let mut out = tempfile::tempfile_in(self.scratch.path())?;
        copy_checked(&parent, leaf, stamp, &mut out)?;
        let (parent, leaf) = entry.parent(root)?;
        if stamp != stat(&parent, leaf)? {
            return Err(changed());
        }
        self.root.check(root)?;
        out.rewind()?;
        Ok(out)
    }

    fn check_repository_rules(&self, root: &File) -> io::Result<()> {
        if let Some(rules) = &self.common
            && (exclude_stamp(&rules.git)? != rules.exclude
                || Some(ProcessGitRunner::source_ignore_case(root)?) != self.ignore_case
                || configured_rule(root, None)? != rules.configured)
        {
            return Err(changed());
        }
        Ok(())
    }

    /// Earlier exchanges change directory stamps. Compare only the rules
    /// governing this target, including an ignore file created since preview.
    pub(super) fn check_restore_path(
        &self,
        root: &File,
        path: &[u8],
        applied: Option<&ProposedRules>,
    ) -> io::Result<()> {
        self.check_repository_rules(root)?;
        let expected = applied.map_or(self.scratch.path(), |rules| rules.0.path());
        if applied.is_some() && !Self::ignored_at(expected, &[path.to_vec()])?.is_empty() {
            return Err(changed());
        }
        let mut relative = expected.to_path_buf();
        let mut dir = Some(root.try_clone()?);
        let mut parts = path.split(|&b| b == b'/').peekable();
        while let Some(part) = parts.next() {
            let live = match &dir {
                Some(dir) => optional(stat(dir, b".gitignore"))?,
                None => None,
            };
            let rule = relative.join(".gitignore");
            match (live, optional(File::open(&rule))?) {
                (None, None) => {}
                (Some(pin), Some(mut reviewed))
                    if pin.size <= MAX_RULE_BYTES
                        && pin.links == 1
                        && matches!(pin.git_mode(), 0o100644 | 0o100755) =>
                {
                    let parent = dir.as_ref().ok_or_else(changed)?;
                    let mut file = open(parent, b".gitignore", false)?;
                    pin.check(&file)?;
                    if reviewed.metadata()?.len() != pin.size {
                        return Err(changed());
                    }
                    let mut left = vec![0; 16384];
                    let mut right = vec![0; 16384];
                    let mut remaining = pin.size as usize;
                    while remaining != 0 {
                        let n = remaining.min(left.len());
                        file.read_exact(&mut left[..n])?;
                        reviewed.read_exact(&mut right[..n])?;
                        if left[..n] != right[..n] {
                            return Err(changed());
                        }
                        remaining -= n;
                    }
                    pin.check(&file)?;
                    if stat(parent, b".gitignore")? != pin {
                        return Err(changed());
                    }
                }
                _ => return Err(changed()),
            }
            if parts.peek().is_some() {
                relative.push(OsStr::from_bytes(part));
                if let Some(parent) = dir {
                    dir = optional(open(&parent, part, true))?;
                }
            }
        }
        Ok(())
    }

    /// Revalidate directory completeness and all rules before publishing a tree.
    pub fn recheck(&self, root: &File) -> Result<(), ScanError> {
        self.root.check(root)?;
        self.check_repository_rules(root)?;
        for entry in self.entries() {
            let entry = entry?;
            if !entry.stamp.is_some_and(Stamp::dir)
                && entry.path.rsplit(|&b| b == b'/').next() != Some(b".gitignore")
            {
                continue;
            }
            let (parent, leaf) = entry.parent(root)?;
            let current = stat(&parent, leaf)?;
            let previous = entry.stamp.ok_or_else(changed)?;
            if previous.dir() && !entry.entered {
                // A skipped subtree contributes only its boundary. Child
                // churn may change size, link count and timestamps.
                if (current.dev, current.ino, current.mode)
                    != (previous.dev, previous.ino, previous.mode)
                {
                    return Err(changed());
                }
            } else if current != previous {
                return Err(changed());
            }
        }
        self.root.check(root)
    }
}

// Sorted runs live under the daemon's private scratch directory. Merge equal
// sizes as pages arrive, so at most one open file per level is retained.
#[derive(Default)]
struct Runs(Vec<Option<NamedTempFile>>);

fn write_entry(writer: &mut impl Write, entry: &Entry) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, entry)?;
    writer.write_all(b"\n")
}

fn merge(dir: &Path, a: NamedTempFile, b: NamedTempFile) -> io::Result<NamedTempFile> {
    let mut left = records(a.reopen()?).peekable();
    let mut right = records(b.reopen()?).peekable();
    let out = NamedTempFile::new_in(dir)?;
    let mut writer = BufWriter::new(out.as_file());
    while let (Some(x), Some(y)) = (left.peek(), right.peek()) {
        let next = if x.as_ref().map(|e| &e.path).ok() < y.as_ref().map(|e| &e.path).ok() {
            left.next()
        } else {
            right.next()
        };
        write_entry(&mut writer, &next.unwrap()?)?;
    }
    for entry in left.chain(right) {
        write_entry(&mut writer, &entry?)?;
    }
    writer.flush()?;
    drop(writer);
    Ok(out)
}

impl Runs {
    fn add(&mut self, dir: &Path, page: &mut Vec<Entry>) -> io::Result<()> {
        page.sort_unstable_by(|a, b| a.path.cmp(&b.path));
        let mut run = NamedTempFile::new_in(dir)?;
        {
            let mut out = BufWriter::new(run.as_file());
            for e in page.drain(..) {
                write_entry(&mut out, &e)?;
            }
            out.flush()?;
        }
        for slot in &mut self.0 {
            let Some(other) = slot.take() else {
                *slot = Some(run);
                return Ok(());
            };
            run = merge(dir, other, run)?;
        }
        self.0.push(Some(run));
        Ok(())
    }

    fn finish(self, dir: &Path) -> io::Result<NamedTempFile> {
        let mut iter = self.0.into_iter().flatten();
        match iter.next() {
            Some(first) => iter.try_fold(first, |a, b| merge(dir, a, b)),
            None => NamedTempFile::new_in(dir),
        }
    }
}

fn exclude_stamp(git: &File) -> io::Result<Option<Stamp>> {
    match optional(open(git, b"info", true))? {
        Some(info) => optional(stat(&info, b"exclude")),
        None => Ok(None),
    }
}

// Only the user's default ignore file may be read outside a repository.
// Resolve each component from / without following links. Both the config
// directory and its git subdirectory must be under the user's control.
fn user_ignore_dir(path: &Path) -> io::Result<File> {
    let relative = path
        .as_os_str()
        .as_bytes()
        .strip_prefix(b"/")
        .ok_or_else(invalid)?;
    validate_relative(relative)?;
    let config = relative.strip_suffix(b"/git/ignore").ok_or_else(invalid)?;
    let mut dir = File::open("/")?;
    for part in config.split(|&b| b == b'/') {
        dir = open(&dir, part, true)?;
    }
    // SAFETY: geteuid has no preconditions.
    let uid = unsafe { libc::geteuid() };
    let git = open(&dir, b"git", true)?;
    for dir in [&dir, &git] {
        let meta = dir.metadata()?;
        if meta.uid() != uid || meta.mode() & 0o022 != 0 {
            return Err(invalid());
        }
    }
    Ok(git)
}

fn configured_rule(
    root: &File,
    walker: Option<&mut Walker<'_>>,
) -> io::Result<Option<(PathBuf, Stamp)>> {
    let Some(path) = ProcessGitRunner::source_excludes(root)? else {
        return Ok(None);
    };
    // Never open arbitrary paths supplied by repository configuration.
    let raw = path.as_os_str().as_bytes();
    let (parent, name, user) = if raw == b"/dev/null" {
        return Ok(None);
    } else if let Some(leaf) = raw.strip_prefix(b".git/info/") {
        if leaf.contains(&b'/') {
            return Err(invalid());
        }
        super::read::validate(leaf)?;
        let git = open(root, b".git", true)?;
        (open(&git, b"info", true)?, leaf, false)
    } else if ProcessGitRunner::default_excludes_path()
        .is_some_and(|p| p.as_os_str() == path.as_os_str())
    {
        (user_ignore_dir(&path)?, b"ignore".as_slice(), true)
    } else {
        return Err(invalid());
    };
    let pin = stat(&parent, name)?;
    if user {
        if !matches!(pin.git_mode(), 0o100644 | 0o100755) || pin.links != 1 || pin.mode & 0o022 != 0
        {
            return Err(invalid());
        }
        let file = open(&parent, name, false)?;
        pin.check(&file)?;
        // SAFETY: geteuid has no preconditions.
        if file.metadata()?.uid() != unsafe { libc::geteuid() } {
            return Err(invalid());
        }
    }
    if let Some(walker) = walker {
        walker.rule(&parent, name, pin, Path::new(CONFIGURED))?;
    }
    Ok(Some((path, pin)))
}

struct Walker<'a> {
    policy: &'a ScanPolicy,
    scratch: &'a Path,
    runtime: tokio::runtime::Runtime,
    ignore_case: Option<bool>,
    rules: bool,
    excluded: u64,
    page: Vec<Entry>,
    runs: Runs,
}

fn git(
    runtime: &tokio::runtime::Runtime,
    scratch: &Path,
    args: &[&str],
    input: Option<&[u8]>,
) -> io::Result<Vec<u8>> {
    let error = || io::Error::other("could not verify backup ignore rules");
    let ctx = OperationContext {
        operation_id: OperationId("backup-ignore".into()),
        cancellation: Default::default(),
    };
    let result = runtime
        .block_on(ProcessGitRunner::isolated().run(
            scratch,
            &args.iter().map(Into::into).collect::<Vec<_>>(),
            Duration::from_secs(30),
            input,
            &[],
            &ctx,
        ))
        .map_err(|_| error())?;
    if !result.stderr.is_empty()
        || !(result.status.success() || (input.is_some() && result.status.code() == Some(1)))
    {
        return Err(error());
    }
    Ok(result.stdout)
}

fn init_rules(
    runtime: &tokio::runtime::Runtime,
    scratch: &Path,
    ignore_case: Option<bool>,
) -> io::Result<()> {
    git(
        runtime,
        scratch,
        &["init", "--quiet", "--template=", "--initial-branch=main"],
        None,
    )?;
    if let Some(ignore_case) = ignore_case {
        let value = if ignore_case { "true" } else { "false" };
        git(
            runtime,
            scratch,
            &["config", "--local", "core.ignoreCase", value],
            None,
        )?;
    }
    Ok(())
}

impl Walker<'_> {
    fn rule(&mut self, parent: &File, child: &[u8], stamp: Stamp, path: &Path) -> io::Result<()> {
        if !matches!(stamp.git_mode(), 0o100644 | 0o100755)
            || stamp.size > MAX_RULE_BYTES
            || stamp.links != 1
        {
            return Err(invalid());
        }
        if !self.rules {
            init_rules(&self.runtime, self.scratch, self.ignore_case)?;
            self.rules = true;
        }
        let target = self.scratch.join(path);
        fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
        let mut out = File::create_new(target)?;
        copy_checked(parent, child, stamp, &mut out)
    }

    fn flush(&mut self) -> io::Result<()> {
        if self.page.is_empty() {
            return Ok(());
        }
        if self.rules {
            let mut input = Vec::new();
            for entry in &self.page {
                // Even check-ignore --stdin interprets a leading colon as magic.
                input.extend_from_slice(b"./");
                input.extend_from_slice(&entry.path);
                if entry.mode == 0o040000 {
                    input.push(b'/');
                }
                input.push(0);
            }
            let matches = git(
                &self.runtime,
                self.scratch,
                &["check-ignore", "--no-index", "-z", "--stdin"],
                Some(&input),
            )?;
            let mut ignored = matches.as_slice();
            for (entry, path) in self.page.iter_mut().zip(input.split_inclusive(|&b| b == 0)) {
                if let Some(rest) = ignored.strip_prefix(path) {
                    if !entry.reason.excluded() {
                        entry.reason = Reason::Ignored;
                    }
                    ignored = rest;
                }
            }
            if !ignored.is_empty() {
                return Err(invalid());
            }
        }
        self.excluded += self.page.iter().filter(|e| e.reason.excluded()).count() as u64;
        self.runs.add(self.scratch, &mut self.page)
    }

    fn walk(&mut self, dir: &File, prefix: &[u8], parents: &mut Vec<Stamp>) -> io::Result<()> {
        if parents.len() > MAX_DEPTH {
            return Err(invalid());
        }
        let before = Stamp::of(dir)?;
        if (!prefix.is_empty() && optional(stat(dir, b".git"))?.is_some())
            || (optional(stat(dir, b"HEAD"))?.is_some()
                && optional(stat(dir, b"objects"))?.is_some_and(Stamp::dir)
                && optional(stat(dir, b"refs"))?.is_some_and(Stamp::dir))
        {
            return Err(io::Error::other(
                "exclude nested repositories before backup",
            ));
        }
        let rules = optional(stat(dir, b".gitignore"))?;
        if let Some(stamp) = rules {
            let dest = Path::new(OsStr::from_bytes(prefix)).join(".gitignore");
            self.rule(dir, b".gitignore", stamp, &dest)?;
        }
        // A case- or normalization-insensitive lookup must not silently bypass
        // a byte-exact exclusion. Check every existing prefix against readdir.
        let mut expected = BTreeSet::<&[u8]>::from([b".git".as_slice(), b".gitignore"]);
        for path in &self.policy.exclusions {
            if let Some(rest) = path.strip_prefix(prefix)
                && let Some(suffix) = if prefix.is_empty() {
                    Some(rest)
                } else {
                    rest.strip_prefix(b"/")
                }
                && let Some(first) = suffix.split(|&b| b == b'/').next()
            {
                expected.insert(first);
            }
        }
        for sibling in siblings(dir)? {
            let (child, ambiguous) = sibling?;
            let child = child.as_slice();
            expected.remove(child);
            let mut path = prefix.to_vec();
            if !path.is_empty() {
                path.push(b'/');
            }
            path.extend_from_slice(child);
            if path.len() > 4096 {
                return Err(invalid());
            }
            let stamp = match stat(dir, child) {
                Ok(s) => Some(s),
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => None,
                Err(_) => return Err(changed()),
            };
            let mode = stamp.map_or(0, Stamp::git_mode);
            let mut reason = if git_name(child) {
                Reason::Git
            } else if self.policy.exclusions.contains(&path) {
                Reason::Excluded
            } else if super::read::validate(&path).is_err()
                || ambiguous
                || (matches!(mode, 0o040000 | 0o120000)
                    && reserved_git_name(child, mode == 0o120000))
            {
                Reason::Unsupported
            } else if let Some(s) = stamp {
                match mode {
                    0o040000 => Reason::Directory,
                    0o100644 | 0o100755 | 0o120000 if s.links != 1 => Reason::Unsupported,
                    0o100644 | 0o100755 | 0o120000 if s.size > self.policy.byte_limit => {
                        Reason::Oversized
                    }
                    0o100644 | 0o100755 if s.mode & 0o444 == 0 => Reason::Unreadable,
                    0o100644 | 0o100755 => Reason::Include,
                    0o120000 if safe_link(&link(dir, child)?) => Reason::Include,
                    0o120000 => Reason::UnsafeLink,
                    _ => Reason::Unsupported,
                }
            } else {
                Reason::Unreadable
            };
            if reason == Reason::Directory {
                match open(dir, child, true) {
                    Ok(sub) => {
                        let pin = stamp.ok_or_else(changed)?;
                        pin.check(&sub)?;
                        parents.push(pin);
                        self.walk(&sub, &path, parents)?;
                        parents.pop();
                    }
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                        reason = Reason::Unreadable
                    }
                    Err(_) => return Err(changed()),
                }
            }
            self.page.push(Entry {
                path,
                size: stamp.map_or(0, |s| s.size),
                stamp,
                // Ignore rules can relabel a traversed directory at flush.
                entered: reason == Reason::Directory,
                parents: parents.clone(),
                mode,
                reason,
            });
            if self.page.len() >= PAGE {
                self.flush()?;
            }
        }
        for missing in expected {
            if optional(stat(dir, missing))?.is_some() {
                return Err(invalid());
            }
        }
        if optional(stat(dir, b".gitignore"))? != rules {
            return Err(changed());
        }
        before.check(dir)
    }
}

pub fn scan(root: &File, policy: &ScanPolicy) -> Result<Inventory, ScanError> {
    scan_with_common(root, None, policy)
}

pub fn scan_with_common(
    root: &File,
    common: Option<&File>,
    policy: &ScanPolicy,
) -> Result<Inventory, ScanError> {
    // A caller may already be inside Tokio. The bounded Git runner needs its
    // own runtime on a blocking thread, never a nested block_on.
    std::thread::scope(|scope| {
        scope
            .spawn(|| scan_inner(root, common, policy))
            .join()
            .map_err(|_| io::Error::other("scan failed"))?
    })
}

fn validate_relative(path: &[u8]) -> io::Result<()> {
    if path.len() > 4096
        || path.contains(&0)
        || path
            .split(|&b| b == b'/')
            .any(|p| p.is_empty() || p == b"." || p == b"..")
    {
        return Err(invalid());
    }
    Ok(())
}

fn scan_inner(root: &File, common: Option<&File>, policy: &ScanPolicy) -> io::Result<Inventory> {
    for path in &policy.exclusions {
        validate_relative(path)?;
    }
    let pin = Stamp::of(root)?;
    let tmp = std::env::temp_dir().canonicalize()?;
    for ancestor in tmp.ancestors() {
        let meta = fs::metadata(ancestor)?;
        if (meta.dev(), meta.ino()) == (pin.dev, pin.ino) {
            return Err(invalid());
        }
    }
    let scratch = tempfile::Builder::new()
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(tmp)?;
    let mut walker = Walker {
        policy,
        scratch: scratch.path(),
        runtime: tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?,
        ignore_case: None,
        rules: false,
        excluded: 0,
        page: Vec::new(),
        runs: Runs::default(),
    };
    let git = match common {
        Some(file) => Some(file.try_clone()?),
        None if optional(stat(root, b".git"))?.is_some() => Some(open(root, b".git", true)?),
        None => None,
    };
    let common = if let Some(git) = git {
        walker.ignore_case = Some(ProcessGitRunner::source_ignore_case(root)?);
        let stamp = exclude_stamp(&git)?;
        if let Some(s) = stamp {
            walker.rule(&open(&git, b"info", true)?, b"exclude", s, Path::new(INFO))?;
        }
        Some(RepositoryRules {
            git,
            exclude: stamp,
            configured: configured_rule(root, Some(&mut walker))?,
        })
    } else {
        None
    };
    walker.walk(root, b"", &mut Vec::new())?;
    walker.flush()?;
    let data = walker.runs.finish(scratch.path())?;
    let inventory = Inventory {
        rules: walker.rules,
        ignore_case: walker.ignore_case,
        excluded: walker.excluded,
        data,
        scratch,
        root: pin,
        common,
    };
    inventory.recheck(root)?;
    Ok(inventory)
}
