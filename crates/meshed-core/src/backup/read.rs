//! Verified, immutable views of local history and fetched private quarantine.
//! The caller authenticates the binding and supplies its receipt as the tip pin.
use super::{
    history::{Distinct, History},
    scan::Inventory,
};
use crate::{GitRunner, OperationContext, OperationId, ProcessGitRunner};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::OsString,
    fs::{File, OpenOptions},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    os::unix::{
        ffi::OsStringExt,
        fs::{FileExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

pub type ReadError = io::Error;
const PAGE: usize = 50;
const PAGE_BYTES: usize = 192 * 1024;
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Selection {
    pub tip: String,
    pub tip_tree: String,
    pub commit: String,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Version {
    pub commit: String,
    pub tree: String,
    pub time: u64,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct VersionPage {
    pub entries: Vec<Version>,
    pub next: Option<String>,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct Difference {
    pub path: Vec<u8>,
    pub change: String,
    pub binary: bool,
}
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub struct DiffPage {
    pub version: Version,
    pub other: Version,
    pub entries: Vec<Difference>,
    pub next: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
pub(super) struct Object {
    pub id: String,
    pub mode: u32,
    pub size: u64,
    pub link: Option<Vec<u8>>,
}
#[derive(Debug)]
pub struct VerifiedTree {
    reader: HistoryReader,
    version: Version,
    files: File,
    pub(super) restricted: bool,
    blocked: File,
    policy: [u8; 32],
}

#[derive(Clone, Debug)]
pub struct HistoryReader {
    path: PathBuf,
}
pub(super) fn invalid() -> io::Error {
    io::Error::other("invalid backup version or path")
}
fn text(b: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(b).map_err(|_| invalid())
}
fn check_id(s: &str) -> io::Result<()> {
    if s.len() == 40 && s.bytes().all(|c| c.is_ascii_hexdigit()) {
        Ok(())
    } else {
        Err(invalid())
    }
}
pub(super) fn within(path: &[u8], prefix: Option<&[u8]>) -> bool {
    prefix.is_none_or(|p| {
        path == p
            || path
                .strip_prefix(p)
                .is_some_and(|tail| tail.starts_with(b"/"))
    })
}

/// Comparison key only. Always use original path bytes for filesystem and Git operations.
pub fn alias_key(path: &[u8]) -> Vec<u8> {
    use unicode_normalization::UnicodeNormalization;

    // Match scanner sibling keys even under a non-UTF-8 parent. Never
    // change the raw bytes used by Git or filesystem operations.
    let mut key = Vec::with_capacity(path.len());
    for (i, part) in path.split(|&b| b == b'/').enumerate() {
        if i != 0 {
            key.push(b'/');
        }
        match std::str::from_utf8(part) {
            Ok(name) if !name.is_ascii() => {
                let decomposed = name.nfd().collect::<String>();
                let folded = unicase::UniCase::unicode(decomposed).to_folded_case();
                key.extend_from_slice(folded.nfc().collect::<String>().as_bytes());
            }
            _ => key.extend(part.iter().map(u8::to_ascii_lowercase)),
        }
    }
    key
}

pub(crate) fn validate(path: &[u8]) -> io::Result<()> {
    if path.len() > 4096 || path.contains(&0) {
        return Err(invalid());
    }
    for (depth, part) in path.split(|&b| b == b'/').enumerate() {
        if depth >= 128
            || part.is_empty()
            || part.len() > 255
            || part == b"."
            || part == b".."
            || part.eq_ignore_ascii_case(b".git")
            || part.eq_ignore_ascii_case(b"git~1")
            || part.ends_with(b".")
            || part.ends_with(b" ")
            || part.contains(&b'\\')
        {
            return Err(invalid());
        }
        // HFS+ ignores these code points in a Git metadata alias.
        if let Ok(name) = std::str::from_utf8(part) {
            let clean:String=name.chars().filter(|c|!matches!(*c,'\u{200c}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{206a}'..='\u{206f}'|'\u{feff}')).collect();
            if clean.eq_ignore_ascii_case(".git") {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

// Relative links often begin with "./". Check the remaining components
// against the same portable path policy, preserving the original link bytes.
pub(super) fn validate_link(mut target: &[u8]) -> io::Result<()> {
    if target.len() > 4096 {
        return Err(invalid());
    }
    while let Some(rest) = target.strip_prefix(b"./") {
        target = rest;
    }
    validate(target)
}

fn cursor(scope: &impl Serialize, offset: usize) -> io::Result<String> {
    let tag = Sha256::digest(serde_json::to_vec(&(scope, offset))?);
    let token: String = tag.iter().map(|b| format!("{b:02x}")).collect();
    Ok(format!("{offset}-{token}"))
}
fn start(scope: &impl Serialize, value: Option<&str>) -> io::Result<usize> {
    let Some(value) = value else { return Ok(0) };
    let offset = value
        .split_once('-')
        .ok_or_else(invalid)?
        .0
        .parse()
        .map_err(|_| invalid())?;
    if cursor(scope, offset)? != value {
        return Err(invalid());
    }
    Ok(offset)
}

impl HistoryReader {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }
    async fn git(&self, cwd: &Path, args: &[&str]) -> io::Result<Vec<u8>> {
        self.git_args(cwd, &args.iter().map(Into::into).collect::<Vec<_>>())
            .await
    }
    async fn git_args(&self, cwd: &Path, args: &[OsString]) -> io::Result<Vec<u8>> {
        let out = ProcessGitRunner::isolated()
            .run(
                cwd,
                args,
                Duration::from_secs(120),
                None,
                &[("GIT_DIR".into(), self.path.as_os_str().to_owned())],
                &OperationContext {
                    operation_id: OperationId("backup-read".into()),
                    cancellation: Default::default(),
                },
            )
            .await
            .map_err(io::Error::other)?;
        if !out.status.success() {
            return Err(invalid());
        }
        Ok(out.stdout)
    }

    async fn verify(&self, pin: &Selection) -> io::Result<Version> {
        check_id(&pin.commit)?;
        let history = History::new(&self.path);
        let (tree, time) = history.version(&pin.tip).await?;
        if tree != pin.tip_tree {
            return Err(invalid());
        }
        self.git(
            &self.path,
            &[
                "fsck",
                "--strict",
                "--no-reflogs",
                "--no-progress",
                "--no-dangling",
                &pin.tip,
            ],
        )
        .await?;
        self.git(
            &self.path,
            &["merge-base", "--is-ancestor", &pin.commit, &pin.tip],
        )
        .await?;
        let (tree, time) = if pin.commit == pin.tip {
            (tree, time)
        } else {
            history.version(&pin.commit).await?
        };
        Ok(Version {
            commit: pin.commit.clone(),
            tree,
            time,
        })
    }

    pub async fn versions(&self, pin: &Selection, page: Option<&str>) -> io::Result<VersionPage> {
        self.versions_at(pin, page, None).await
    }

    pub async fn versions_at(
        &self,
        pin: &Selection,
        page: Option<&str>,
        path: Option<&[u8]>,
    ) -> io::Result<VersionPage> {
        self.versions_scoped(pin, page, path, &()).await
    }

    pub async fn versions_scoped(
        &self,
        pin: &Selection,
        page: Option<&str>,
        path: Option<&[u8]>,
        context: &impl Serialize,
    ) -> io::Result<VersionPage> {
        let version = self.verify(pin).await?;
        self.versions_page(&version, page, path, context, None)
            .await
    }

    async fn versions_page(
        &self,
        version: &Version,
        page: Option<&str>,
        path: Option<&[u8]>,
        context: &impl Serialize,
        filter: Option<(&VerifiedTree, &Inventory)>,
    ) -> io::Result<VersionPage> {
        let scope = ("history", context, version, path);
        let offset = start(&scope, page)?;
        let mut entries = Vec::new();
        if let Some(path) = path {
            validate(path)?;
            // A Git pathspec may name a directory. Only test actual changed
            // filenames against ignore rules, so !folder/ can reopen a subtree.
            if let Some((view, _)) = filter
                && view.blocked()(path)?
            {
                return Ok(VersionPage {
                    entries,
                    next: None,
                });
            }
        }
        // Budget one batch of Git candidates, even when every change is
        // excluded. The extra row signals a continuation without a diff.
        let mut args: Vec<OsString> = vec![
            "log".into(),
            "--format=%H %T %ct".into(),
            format!("--skip={offset}").into(),
            format!("--max-count={}", PAGE + 1).into(),
            (&version.commit).into(),
            "--".into(),
        ];
        if let Some(path) = path {
            args.push(OsString::from_vec(path.to_vec()));
        }
        let data = self.git_args(&self.path, &args).await?;
        if data.is_empty() && (path.is_none() || page.is_some()) {
            return Err(invalid());
        }
        let mut lines = text(&data)?.lines();
        for line in lines.by_ref().take(PAGE) {
            let mut fields = line.split_whitespace();
            let commit = fields.next().ok_or_else(invalid)?;
            let tree = fields.next().ok_or_else(invalid)?;
            let time = fields
                .next()
                .ok_or_else(invalid)?
                .parse()
                .map_err(|_| invalid())?;
            check_id(commit)?;
            check_id(tree)?;
            if let (Some((view, inventory)), Some(prefix)) = (filter, path)
                && !view.changed_visible_path(commit, prefix, inventory).await?
            {
                continue;
            }
            entries.push(Version {
                commit: commit.into(),
                tree: tree.into(),
                time,
            });
        }
        let next = if lines.next().is_some() {
            Some(cursor(
                &scope,
                offset.checked_add(PAGE).ok_or_else(invalid)?,
            )?)
        } else {
            None
        };
        Ok(VersionPage { entries, next })
    }

    pub async fn open(&self, pin: &Selection) -> io::Result<VerifiedTree> {
        let version = self.verify(pin).await?;
        let files = self.objects(&version.tree).await?;
        Ok(VerifiedTree {
            reader: self.clone(),
            version,
            files,
            restricted: false,
            blocked: tempfile::tempfile_in(&self.path)?,
            policy: [0; 32],
        })
    }

    pub(super) async fn objects(&self, tree: &str) -> io::Result<File> {
        check_id(tree)?;
        let history = History::new(&self.path);
        let list = history
            .tree_rows(&["ls-tree", "-r", "-t", "-l", "-z", tree])
            .await?;
        let mut aliases = Distinct::default();
        let mut files = BufWriter::new(tempfile::tempfile_in(&self.path)?);
        for row in list {
            let row = row?;
            let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
            let path = &row[tab + 1..];
            validate(path)?;
            aliases.insert(&alias_key(path))?;
            let fields: Vec<_> = text(&row[..tab])?.split_whitespace().collect();
            let [mode, kind, id, size] = fields.as_slice() else {
                return Err(invalid());
            };
            check_id(id)?;
            if *kind == "tree" && *mode == "040000" {
                continue;
            }
            if *kind != "blob" || !matches!(*mode, "100755" | "100644" | "120000") {
                return Err(invalid());
            }
            let mode = u32::from_str_radix(mode, 8).map_err(|_| invalid())?;
            let size = size.parse().map_err(|_| invalid())?;
            let link = if mode == 0o120000 {
                if size > 4096 {
                    return Err(invalid());
                }
                let target = self.git(&self.path, &["cat-file", "blob", id]).await?;
                validate_link(&target)?;
                Some(target)
            } else {
                None
            };
            // Recursive ls-tree emits the leaves in raw byte order. Keep
            // that order for streaming comparison and restore.
            files.write_all(path)?;
            files.write_all(&[0])?;
            serde_json::to_writer(
                &mut files,
                &Object {
                    id: (*id).into(),
                    mode,
                    size,
                    link,
                },
            )?;
            files.write_all(b"\n")?;
        }
        aliases.ensure_unique()?;
        files.into_inner().map_err(|e| e.into_error())
    }
}

// Independent cursors over an unlinked, private file. The same verified
// revision can be compared with itself without sharing a seek position.
pub(super) struct Cursor<'a>(pub(super) &'a File, pub(super) u64);
impl Read for Cursor<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.0.read_at(buf, self.1)?;
        self.1 += n as u64;
        Ok(n)
    }
}

type Row<T> = io::Result<(Vec<u8>, T)>;

pub(super) fn join_sorted<L, R>(
    left: impl Iterator<Item = Row<L>>,
    right: impl Iterator<Item = Row<R>>,
) -> impl Iterator<Item = io::Result<(Vec<u8>, Option<L>, Option<R>)>> {
    use std::cmp::Ordering::*;
    let mut left = left.peekable();
    let mut right = right.peekable();
    std::iter::from_fn(move || {
        let order = match (left.peek(), right.peek()) {
            (None, None) => return None,
            (Some(Err(_)), _) | (_, None) => Less,
            (_, Some(Err(_))) | (None, _) => Greater,
            (Some(Ok((a, _))), Some(Ok((b, _)))) => a.cmp(b),
        };
        Some(match order {
            Less => left.next()?.map(|(p, a)| (p, Some(a), None)),
            Greater => right.next()?.map(|(p, b)| (p, None, Some(b))),
            Equal => left
                .next()?
                .and_then(|(p, a)| right.next().unwrap().map(|(_, b)| (p, Some(a), Some(b)))),
        })
    })
}

// Consume ordered queries alongside sorted exclusions. A directory has
// separate exact and slash-terminated keys because "a-" sorts between
// "a" and "a/". Keep the outermost blocked prefix across nested rules.
pub(super) fn matching_paths(
    keys: impl Iterator<Item = io::Result<Vec<u8>>>,
) -> impl FnMut(&[u8]) -> io::Result<bool> {
    let mut keys = keys.peekable();
    let mut prefix = Vec::new();
    move |path| {
        while let Some(key) = keys.peek() {
            let key = key.as_deref().map_err(|_| invalid())?;
            if key > path {
                break;
            }
            if key == path {
                return Ok(true);
            }
            if key.ends_with(b"/") && (prefix.is_empty() || !key.starts_with(&prefix)) {
                prefix = key.to_vec();
            }
            keys.next();
        }
        Ok(!prefix.is_empty() && path.starts_with(&prefix))
    }
}

impl VerifiedTree {
    /// Digest of the effective exclusions, including rules on historical paths.
    pub fn policy_digest(&self) -> &[u8; 32] {
        &self.policy
    }

    /// Reuse the checked revision, including the rules for names which are
    /// absent from this tree but present in earlier versions.
    pub async fn versions_scoped(
        &self,
        page: Option<&str>,
        path: Option<&[u8]>,
        inventory: &Inventory,
        context: &impl Serialize,
    ) -> io::Result<VersionPage> {
        if !self.restricted {
            return Err(invalid());
        }
        let rules = path
            .map(|_| inventory.history_policy_digest())
            .transpose()?;
        self.reader
            .versions_page(
                &self.version,
                page,
                path,
                &(context, self.policy_digest(), rules),
                Some((self, inventory)),
            )
            .await
    }

    async fn changed_visible_path(
        &self,
        commit: &str,
        prefix: &[u8],
        inventory: &Inventory,
    ) -> io::Result<bool> {
        let mut blocked = self.blocked();
        // Raw, ordered names include root commits and deletions. Keep both
        // sides of a rename separate so a hidden name cannot hide its peer.
        let rows = History::new(&self.reader.path)
            .tree_rows_at(
                &[
                    "diff-tree",
                    "--diff-merges=first-parent",
                    "--root",
                    "--no-commit-id",
                    "--name-only",
                    "--no-renames",
                    "-r",
                    "-z",
                    commit,
                ],
                Some(prefix),
            )
            .await?;
        let mut batch = Vec::new();
        for row in rows {
            let path = row?;
            if !within(&path, Some(prefix)) || blocked(&path)? {
                continue;
            }
            validate(&path)?;
            batch.push(path);
            if batch.len() == 512 {
                if inventory.ignored_paths(&batch)?.len() < batch.len() {
                    return Ok(true);
                }
                batch.clear();
            }
        }
        Ok(inventory.ignored_paths(&batch)?.len() < batch.len())
    }

    pub fn version(&self) -> &Version {
        &self.version
    }
    pub(super) fn blocked(&self) -> impl FnMut(&[u8]) -> io::Result<bool> {
        matching_paths(BufReader::new(Cursor(&self.blocked, 0)).split(0))
    }

    pub(super) fn files(&self, prefix: Option<&[u8]>) -> impl Iterator<Item = Row<Object>> {
        let mut reader = BufReader::new(Cursor(&self.files, 0));
        let mut line = Vec::new();
        let mut blocked = self.blocked();
        std::iter::from_fn(move || {
            loop {
                let mut path = Vec::new();
                match reader.read_until(0, &mut path) {
                    Ok(0) => return None,
                    Err(e) => return Some(Err(e)),
                    _ if path.pop() != Some(0) => return Some(Err(invalid())),
                    _ => {}
                }
                line.clear();
                match reader.read_until(b'\n', &mut line) {
                    Err(e) => return Some(Err(e)),
                    _ if line.last() != Some(&b'\n') => return Some(Err(invalid())),
                    _ => {}
                }
                if within(&path, prefix) {
                    match blocked(&path) {
                        Ok(true) => continue,
                        Ok(false) => (),
                        Err(e) => return Some(Err(e)),
                    }
                    return Some(
                        serde_json::from_slice(&line)
                            .map(|object| (path, object))
                            .map_err(Into::into),
                    );
                }
            }
        })
    }

    /// Apply today's exclusions even when a historical file is currently absent.
    pub fn restrict(&mut self, inventory: &Inventory, exclusions: &[Vec<u8>]) -> io::Result<()> {
        let mut keys = Distinct::default();
        for old in BufReader::new(Cursor(&self.blocked, 0)).split(0) {
            keys.insert(&old?)?;
        }
        let mut block = |path: &[u8]| -> io::Result<()> {
            if path.contains(&0) {
                return Err(invalid());
            }
            keys.insert(path)?;
            keys.insert(&[path, b"/"].concat())
        };
        for entry in inventory.entries() {
            let e = entry?;
            // Held files retain their last good version for extraction. The
            // in-place planner independently refuses uncertain live entries.
            if e.blocks_history() {
                block(&e.path)?;
            }
        }
        for path in exclusions {
            block(path)?;
        }
        let mut page = Vec::new();
        let retained = History::new(&self.reader.path).exclusions()?;
        {
            let mut files = self.files(None);
            loop {
                for row in files.by_ref().take(512) {
                    page.push(row?.0);
                }
                for path in retained.protected(&page)? {
                    block(&path)?;
                }
                for path in inventory.ignored_paths(&page)? {
                    block(&path)?;
                }
                if page.len() < 512 {
                    break;
                }
                page.clear();
            }
        }
        let mut digest = Sha256::new();
        let mut out = BufWriter::new(tempfile::tempfile_in(&self.reader.path)?);
        for key in keys.sorted()? {
            let key = key?;
            digest.update(&key);
            digest.update([0]);
            out.write_all(&key)?;
            out.write_all(&[0])?;
        }
        self.blocked = out.into_inner().map_err(|e| e.into_error())?;
        self.policy = digest.finalize().into();
        self.restricted = true;
        Ok(())
    }

    /// Materialize only the requested blob in temporary private storage. Git's
    /// unpack-file writes exact bytes without attributes or a source checkout.
    pub(super) async fn blob(&self, object: &Object) -> io::Result<File> {
        self.reader.unpack(object).await
    }
}

// A review can alternate between base, local, incoming, result and proposal.
// Keep only unlinked, read-only files. Never cache path resolution or access.
const RANGE_SLOTS: usize = 5;
const MAX_CACHED_BLOB: u64 = 100 * 1024 * 1024;

#[derive(Clone, Default)]
pub struct RangeCache(Arc<tokio::sync::Mutex<VecDeque<CachedBlob>>>);

struct CachedBlob {
    path: PathBuf,
    id: String,
    size: u64,
    file: File,
}

impl RangeCache {
    pub(super) async fn read(
        &self,
        path: &Path,
        object: &Object,
        offset: u64,
    ) -> io::Result<(Vec<u8>, u64)> {
        let mut entries = self.0.lock().await;
        let entry = if let Some(index) = entries
            .iter()
            .position(|e| e.path == path && e.id == object.id && e.size == object.size)
        {
            entries.remove(index).ok_or_else(invalid)?
        } else {
            CachedBlob {
                path: path.to_owned(),
                id: object.id.clone(),
                size: object.size,
                file: HistoryReader::new(path).unpack(object).await?,
            }
        };
        let mut bytes = vec![0; object.size.saturating_sub(offset).min(65536) as usize];
        entry
            .file
            .read_exact_at(&mut bytes, offset.min(object.size))?;
        if object.size <= MAX_CACHED_BLOB {
            if entries.len() == RANGE_SLOTS {
                entries.pop_front();
            }
            entries.push_back(entry);
        }
        Ok((bytes, object.size))
    }
}

#[cfg(test)]
thread_local! {
    static EXTRACTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[cfg(test)]
#[path = "../../tests/fixtures/range_cache.rs"]
mod range_cache_tests;

impl HistoryReader {
    pub(super) async fn unpack(&self, object: &Object) -> io::Result<File> {
        #[cfg(test)]
        EXTRACTIONS.set(EXTRACTIONS.get() + 1);
        let scratch = tempfile::tempdir_in(&self.path)?;
        let name = self
            .git(scratch.path(), &["unpack-file", &object.id])
            .await?;
        let name = text(&name)?.strip_suffix('\n').ok_or_else(invalid)?;
        if !name.starts_with(".merge_file_") || name.contains('/') {
            return Err(invalid());
        }
        let file = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(scratch.path().join(name))?;
        let m = file.metadata()?;
        if !m.is_file() || m.len() != object.size {
            return Err(invalid());
        }
        let digest = self
            .git(scratch.path(), &["hash-object", "--no-filters", "--", name])
            .await?;
        if text(&digest)?.trim_end() != object.id {
            return Err(invalid());
        }
        Ok(file)
    }
}

impl VerifiedTree {
    async fn binary(&self, obj: Option<&Object>) -> io::Result<bool> {
        let Some(obj) = obj else { return Ok(false) };
        let mut data = Vec::new();
        self.blob(obj).await?.take(8000).read_to_end(&mut data)?;
        Ok(data.contains(&0))
    }

    pub async fn compare(&self, other: &VerifiedTree, path: Option<&[u8]>) -> io::Result<DiffPage> {
        self.compare_page(other, path, None).await
    }
    pub async fn compare_page(
        &self,
        other: &VerifiedTree,
        path: Option<&[u8]>,
        page: Option<&str>,
    ) -> io::Result<DiffPage> {
        self.compare_scoped(other, path, page, &()).await
    }

    pub async fn compare_scoped(
        &self,
        other: &VerifiedTree,
        path: Option<&[u8]>,
        page: Option<&str>,
        context: &impl Serialize,
    ) -> io::Result<DiffPage> {
        if let Some(path) = path {
            validate(path)?;
        }
        let scope = (
            "compare",
            context,
            &self.version,
            &other.version,
            path,
            &self.policy,
            &other.policy,
        );
        let offset = start(&scope, page)?;
        let mut entries = Vec::new();
        let mut indicators = BTreeMap::new();
        let mut bytes = 0;
        let mut skipped = 0;
        let mut more = false;
        let mut left = self.blocked();
        let mut right = other.blocked();
        for row in join_sorted(self.files(path), other.files(path)) {
            let (p, a, b) = row?;
            if a == b || left(&p)? || right(&p)? {
                continue;
            }
            if skipped < offset {
                skipped += 1;
                continue;
            }
            if entries.len() == PAGE {
                more = true;
                break;
            }
            let (a, b) = (a.as_ref(), b.as_ref());
            let change = if a.is_none() {
                "added"
            } else if b.is_none() {
                "removed"
            } else {
                "modified"
            };
            let mut binary = false;
            for (tree, obj) in [(self, a), (other, b)] {
                if let Some(o) = obj {
                    if !indicators.contains_key(&o.id) {
                        indicators.insert(o.id.clone(), tree.binary(obj).await?);
                    }
                    binary |= indicators[&o.id];
                }
            }
            let item = Difference {
                path: p,
                change: change.into(),
                binary,
            };
            bytes += serde_json::to_vec(&item)?.len() + 1;
            if bytes > PAGE_BYTES {
                more = true;
                break;
            }
            entries.push(item);
        }
        if offset > 0 && entries.is_empty() {
            return Err(invalid());
        }
        let end = offset + entries.len();
        let next = if more {
            Some(cursor(&scope, end)?)
        } else {
            None
        };
        Ok(DiffPage {
            version: self.version.clone(),
            other: other.version.clone(),
            entries,
            next,
        })
    }
}
