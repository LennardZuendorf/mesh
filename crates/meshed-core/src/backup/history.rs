//! Device-local file history. The caller owns the source and runner leases.
//! Only private files, explicitly addressed Git storage and immutable IDs reach Git.
mod bootstrap;
mod distinct;
mod exclusions;
mod held;
mod local;
mod preview;
pub use preview::IncomingChange;
mod exchange;
mod transaction;
use super::scan::{Inventory, Reason, reserved_git_name};
use crate::{GitRunner, OperationContext, OperationId, ProcessGitRunner};
pub(super) use distinct::Distinct;
pub use held::HeldList;
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsString,
    fs::{self, File},
    io::{self, BufRead, BufReader, Read, Seek, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::Duration,
};

pub const DEVICE_REF: &str = "refs/heads/mesh/device";
const TIMEOUT: Duration = Duration::from_secs(120);
const EMPTY: &str = "0000000000000000000000000000000000000000";
const INIT: &[&str] = &[
    "init",
    "--quiet",
    "--bare",
    "--template=",
    "--object-format=sha1",
    "--initial-branch=mesh/device",
];
const HASH: &[&str] = &["hash-object", "-w", "--no-filters", "--stdin"];
pub type HistoryError = io::Error;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Held {
    pub path: Vec<u8>,
    pub reason: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Save {
    pub commit: String,
    pub tree: String,
    /// Commit timestamp in Unix seconds, preserved across unchanged captures.
    pub time: u64,
    pub changed: bool,
    pub held: HeldList,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Exposure<P = Vec<Vec<u8>>> {
    pub first: String,
    pub tip: String,
    pub bytes: u64,
    pub largest_blob: u64,
    pub paths: P,
}

type Observations = Vec<(String, Option<String>)>;

pub struct History {
    ranges: super::read::RangeCache,
    observations: Option<Observations>,
    path: PathBuf,
    context: OperationContext,
}

fn invalid() -> HistoryError {
    io::Error::other("invalid private backup history")
}

fn text(bytes: &[u8]) -> io::Result<&str> {
    std::str::from_utf8(bytes).map_err(|_| invalid())
}

fn oid(id: &str) -> io::Result<&str> {
    if id.len() == EMPTY.len() && id.bytes().all(|b| b.is_ascii_hexdigit()) && id != EMPTY {
        Ok(id)
    } else {
        Err(invalid())
    }
}

fn object_id(bytes: &[u8]) -> io::Result<String> {
    oid(text(bytes)?.trim_end()).map(str::to_owned)
}

fn strict_fsck(tree: &str) -> [&str; 6] {
    [
        "fsck",
        "--strict",
        "--no-progress",
        "--no-dangling",
        "--no-reflogs",
        tree,
    ]
}

impl History {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            ranges: Default::default(),
            observations: None,
            path: path.into(),
            context: OperationContext {
                operation_id: OperationId("backup-history".into()),
                cancellation: Default::default(),
            },
        }
    }

    /// Share verified range data across requests under the same daemon.
    pub fn with_range_cache(mut self, ranges: super::read::RangeCache) -> Self {
        self.ranges = ranges;
        self
    }

    fn environment(&self) -> Vec<(OsString, OsString)> {
        vec![("GIT_DIR".into(), self.path.clone().into_os_string())]
    }

    async fn run(
        &self,
        args: &[&str],
        index: Option<&Path>,
        file: Option<File>,
    ) -> io::Result<Vec<u8>> {
        let mut env = self.environment();
        if let Some(index) = index {
            env.push(("GIT_INDEX_FILE".into(), index.as_os_str().to_owned()));
        }
        let command: Vec<OsString> = args.iter().map(OsString::from).collect();
        let result = if let Some(file) = file {
            ProcessGitRunner::isolated_file(
                &self.path,
                &command,
                file,
                &env,
                TIMEOUT,
                &self.context,
            )
            .await
        } else {
            ProcessGitRunner::isolated()
                .run(&self.path, &command, TIMEOUT, None, &env, &self.context)
                .await
        }
        .map_err(io::Error::other)?;
        if !result.status.success() {
            return Err(io::Error::other(format!("private Git {} failed", args[0])));
        }
        Ok(result.stdout)
    }

    async fn git(&self, args: &[&str]) -> io::Result<Vec<u8>> {
        self.run(args, None, None).await
    }

    pub(crate) async fn tree_rows(
        &self,
        args: &[&str],
    ) -> io::Result<impl Iterator<Item = io::Result<Vec<u8>>> + Send + use<>> {
        self.tree_rows_at(args, None).await
    }

    pub(super) async fn tree_rows_at(
        &self,
        args: &[&str],
        path: Option<&[u8]>,
    ) -> io::Result<impl Iterator<Item = io::Result<Vec<u8>>> + Send + use<>> {
        use std::os::unix::ffi::OsStrExt;
        let mut spool = tempfile::tempfile_in(&self.path)?;
        let mut command = args.iter().map(OsString::from).collect::<Vec<_>>();
        if let Some(path) = path {
            command.push("--".into());
            command.push(std::ffi::OsStr::from_bytes(path).to_owned());
        }
        let output = ProcessGitRunner::isolated_tree(
            &self.path,
            &command,
            &mut spool,
            TIMEOUT,
            &self.context,
        )
        .await
        .map_err(io::Error::other)?;
        if !output.status.success() {
            return Err(invalid());
        }
        spool.rewind()?;
        let mut reader = BufReader::new(spool);
        Ok(std::iter::from_fn(move || {
            // Path policy permits 4096 bytes plus the mode, kind, ID and size.
            let mut row = Vec::new();
            match reader.by_ref().take(4096 + 128).read_until(0, &mut row) {
                Ok(0) => None,
                Ok(_) if row.pop() == Some(0) => Some(Ok(row)),
                Ok(_) => Some(Err(invalid())),
                Err(e) => Some(Err(e)),
            }
        }))
    }

    // Never let an existing worktree, path alias or non-private directory be
    // mistaken for this source's managed store.
    async fn check(&self) -> io::Result<()> {
        let meta = fs::symlink_metadata(&self.path)?;
        if !meta.is_dir()
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
            || self.path.canonicalize()? != self.path
        {
            return Err(invalid());
        }
        // A linked, shallow or grafted store cannot prove the full history
        // that adding another destination would expose.
        for key in [
            "commondir",
            "shallow",
            "info/grafts",
            "objects/info/alternates",
        ] {
            if !fs::symlink_metadata(self.path.join(key))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(invalid());
            }
        }
        for key in ["refs", "objects", "config", "HEAD"] {
            if fs::symlink_metadata(self.path.join(key))?.is_symlink() {
                return Err(invalid());
            }
        }
        ProcessGitRunner::check_transport_config(
            &self.path,
            &self.environment(),
            TIMEOUT,
            &self.context,
        )
        .await
        .map_err(io::Error::other)?;
        if self.git(&["rev-parse", "--is-bare-repository"]).await? != b"true\n"
            || self.git(&["symbolic-ref", "HEAD"]).await? != format!("{DEVICE_REF}\n").as_bytes()
        {
            return Err(invalid());
        }
        Ok(())
    }

    pub async fn init(&self) -> Result<(), HistoryError> {
        if self
            .path
            .parent()
            .is_none_or(|p| p.canonicalize().ok().as_deref() != Some(p))
        {
            return Err(invalid());
        }
        match fs::DirBuilder::new().mode(0o700).create(&self.path) {
            Ok(()) => {
                self.git(INIT).await?;
                File::open(&self.path)?.sync_all()?;
                File::open(self.path.parent().ok_or_else(invalid)?)?.sync_all()?;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e),
        }
        self.check().await
    }

    pub async fn tip(&self) -> Result<Option<String>, HistoryError> {
        if fs::symlink_metadata(&self.path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
            return Ok(None);
        }
        self.check().await?;
        let data = self
            .git(&[
                "for-each-ref",
                "--format=%(objectname) %(refname) %(symref)",
                DEVICE_REF,
            ])
            .await?;
        if data.is_empty() {
            if fs::symlink_metadata(self.path.join(DEVICE_REF)).is_ok() {
                return Err(invalid());
            }
            return Ok(None);
        }
        let id = text(&data)?
            .strip_suffix(&format!(" {DEVICE_REF} \n"))
            .ok_or_else(invalid)?;
        Ok(Some(oid(id)?.to_owned()))
    }

    pub async fn version(&self, commit: &str) -> io::Result<(String, u64)> {
        self.check().await?;
        self.commit_info(commit).await
    }

    async fn commit_info(&self, commit: &str) -> io::Result<(String, u64)> {
        let data = self
            .git(&["log", "-1", "--format=%T %ct", oid(commit)?])
            .await?;
        let (tree, time) = text(&data)?
            .trim_end()
            .split_once(' ')
            .ok_or_else(invalid)?;
        Ok((oid(tree)?.to_owned(), time.parse().map_err(|_| invalid())?))
    }

    // Git validates .gitmodules and .gitattributes by name and content.
    // Probe the stable copy in its own object database. A rejected tree in
    // the real store would also break subsequent strict history checks.
    async fn accepts_reserved_blob(
        &self,
        file: &mut File,
        leaf: &[u8],
        mode: u32,
    ) -> io::Result<bool> {
        let scratch = tempfile::tempdir_in(&self.path)?;
        let probe = History::new(scratch.path());
        probe.git(INIT).await?;
        let blob = object_id(&probe.run(HASH, None, Some(file.try_clone()?)).await?)?;
        file.rewind()?;
        let mut row = tempfile::tempfile_in(scratch.path())?;
        write!(row, "{mode:o} blob {blob}\t")?;
        row.write_all(leaf)?;
        row.write_all(&[0])?;
        row.rewind()?;
        let tree = object_id(&probe.run(&["mktree", "-z"], None, Some(row)).await?)?;
        let result = ProcessGitRunner::isolated()
            .run(
                scratch.path(),
                &strict_fsck(&tree).map(OsString::from),
                TIMEOUT,
                None,
                &probe.environment(),
                &self.context,
            )
            .await
            .map_err(io::Error::other)?;
        // Some Git versions report a parse failure as a warning with exit 0.
        if matches!(result.status.code(), Some(0 | 1))
            && result
                .stderr
                .split(|b| *b == b' ')
                .any(|word| word.starts_with(b"gitmodules") || word.starts_with(b"gitattributes"))
        {
            return Ok(false);
        }
        if !result.status.success() {
            return Err(invalid());
        }
        Ok(true)
    }

    /// Store a recoverable working tree without committing or moving HEAD.
    /// The private tree ref keeps pending bytes reachable across outages.
    pub async fn pending(&self, root: &File, inventory: &Inventory) -> io::Result<Save> {
        let save = self.candidate(root, inventory).await?;
        let name = format!("refs/mesh/pending/{}", save.tree);
        self.git(&["update-ref", "--no-deref", &name, &save.tree])
            .await?;
        Ok(save)
    }

    pub(crate) async fn candidate(&self, root: &File, inventory: &Inventory) -> io::Result<Save> {
        let previous = self.tip().await?;
        let work = tempfile::tempdir_in(&self.path)?;
        let index = work.path().join("index");
        let mut records = tempfile::tempfile_in(work.path())?;
        let mut held = held::HeldWriter::default();
        let mut paths = Distinct::default();
        // Rebuild a private index from the complete inventory. Keep previous
        // entries (including whole subtrees) where absence cannot be proven.
        for item in inventory.entries() {
            let entry = item?;
            let reason = match entry.reason {
                Reason::Include => match inventory.read_stable(root, &entry) {
                    Ok(mut file) => {
                        if !matches!(entry.mode, 0o100644 | 0o100755 | 0o120000)
                            || file.metadata()?.len() != entry.size
                        {
                            return Err(invalid());
                        }
                        let leaf = entry
                            .path
                            .rsplit(|&b| b == b'/')
                            .next()
                            .ok_or_else(invalid)?;
                        if reserved_git_name(leaf, false)
                            && !self
                                .accepts_reserved_blob(&mut file, leaf, entry.mode)
                                .await?
                        {
                            Reason::Unsupported
                        } else {
                            let blob = object_id(&self.run(HASH, None, Some(file)).await?)?;
                            write!(records, "{:o} {blob}\t", entry.mode)?;
                            records.write_all(&entry.path)?;
                            records.write_all(&[0])?;
                            continue;
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::PermissionDenied => Reason::Unreadable,
                    Err(_) => Reason::Changed,
                },
                reason if reason.held() => reason,
                _ => continue,
            };
            if previous.is_some() {
                paths.insert(&entry.path)?;
                paths.insert(&[entry.path.as_slice(), b"/"].concat())?;
            }
            held.push(Held {
                path: entry.path,
                reason: reason.as_str().into(),
            })?;
        }
        let held = held.finish()?.bind(inventory)?;
        if !held.is_empty()
            && let Some(parent) = previous.as_deref()
        {
            // Read the previous tree once, even when a whole volume of files
            // is unreadable. Match exact paths or children of held directories.
            let mut matches = super::read::matching_paths(paths.sorted()?);
            for record in self.tree_rows(&["ls-tree", "-r", "-z", parent]).await? {
                let row = record?;
                let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
                let path = &row[tab + 1..];
                if matches(path)? {
                    records.write_all(&row)?;
                    records.write_all(&[0])?;
                }
            }
        }
        records.rewind()?;
        self.run(
            &["update-index", "-z", "--index-info"],
            Some(&index),
            Some(records),
        )
        .await?;
        let tree = object_id(&self.run(&["write-tree"], Some(&index), None).await?)?;
        if let Some(parent) = &previous {
            let (prior, time) = self.commit_info(parent).await?;
            if prior == tree {
                inventory.recheck(root)?;
                return Ok(Save {
                    commit: String::new(),
                    tree,
                    time,
                    changed: false,
                    held,
                });
            }
        }
        self.git(&strict_fsck(&tree)).await?;
        // Check the final tree, including held entries inherited from the
        // previous save, with the exact path, alias and byte limits of restore.
        super::read::HistoryReader::new(&self.path)
            .objects(&tree)
            .await?;
        inventory.recheck(root)?;
        Ok(Save {
            commit: String::new(),
            tree,
            time: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_err(io::Error::other)?
                .as_secs(),
            changed: true,
            held,
        })
    }

    pub async fn capture(&self, root: &File, inventory: &Inventory) -> Result<Save, HistoryError> {
        self.check_transaction()?;
        self.require_recovered()?;
        let previous = self.tip().await?;
        let index = self.checked_index(previous.as_deref()).await?;
        let pending = self.candidate(root, inventory).await?;
        let bootstrap = previous.is_none() && self.observations.is_some();
        if bootstrap {
            self.begin_bootstrap(inventory, &pending, &[], &pending.tree)
                .await?;
        }
        let Save {
            tree,
            held,
            changed,
            time,
            ..
        } = pending;
        if self.tip().await? != previous {
            return Err(invalid());
        }
        if !changed {
            return Ok(Save {
                commit: previous.ok_or_else(invalid)?,
                tree,
                time,
                changed,
                held,
            });
        }
        let commit = if bootstrap {
            inventory.recheck(root)?;
            self.commit_result(&tree, EMPTY, None).await?
        } else {
            let mut args = vec!["commit-tree", &tree, "-m", "Save files"];
            if let Some(parent) = previous.as_deref() {
                args.extend(["-p", parent]);
            }
            object_id(&self.git(&args).await?)?
        };
        let (_, time) = self.commit_info(&commit).await?;
        inventory.recheck(root)?;
        self.advance(
            root,
            previous.as_deref().unwrap_or(EMPTY),
            &commit,
            &tree,
            index,
            || inventory.recheck(root),
        )
        .await?;
        Ok(Save {
            commit,
            tree,
            time,
            changed: true,
            held,
        })
    }

    pub async fn exposure(&self, tip: &str) -> Result<Exposure, HistoryError> {
        let mut paths = Vec::new();
        let summary = self
            .visit_exposure(tip, |path| {
                paths.push(path);
                Ok(())
            })
            .await?;
        Ok(Exposure {
            first: summary.first,
            tip: summary.tip,
            bytes: summary.bytes,
            largest_blob: summary.largest_blob,
            paths,
        })
    }

    /// Stream sorted, distinct names to the caller without retaining the
    /// whole history in memory. The returned path field is a count.
    pub async fn visit_exposure(
        &self,
        tip: &str,
        mut visit: impl FnMut(Vec<u8>) -> io::Result<()>,
    ) -> Result<Exposure<usize>, HistoryError> {
        self.check().await?;
        let mut objects = Distinct::default();
        let mut commits = Distinct::default();
        let mut roots = Distinct::default();
        let mut paths = Distinct::default();
        let mut first = String::new();
        // A pinned topological traversal includes every merge parent.
        // Bound each response even for long-lived sources.
        let mut offset = 0usize;
        loop {
            let data = self
                .git(&[
                    "log",
                    "--topo-order",
                    "--format=%H %T",
                    "--max-count=512",
                    &format!("--skip={offset}"),
                    oid(tip)?,
                ])
                .await?;
            let page = text(&data)?;
            for line in page.lines() {
                let (id, tree) = line.split_once(' ').ok_or_else(invalid)?;
                commits.insert(oid(id)?.as_bytes())?;
                objects.insert(id.as_bytes())?;
                first = id.to_owned();
                roots.insert(oid(tree)?.as_bytes())?;
            }
            if page.lines().count() < 512 {
                break;
            }
            offset = offset.checked_add(512).ok_or_else(invalid)?;
        }
        if first.is_empty() {
            return Err(invalid());
        }
        commits.ensure_unique()?;
        // A subtree seen in a newer version may once have been the root.
        // Count its objects once and disclose every root-relative name.
        for root in roots.sorted()? {
            let root = root?;
            let tree = text(&root)?;
            objects.insert(&root)?;
            for record in self.tree_rows(&["ls-tree", "-r", "-t", "-z", tree]).await? {
                let record = record?;
                let tab = record
                    .iter()
                    .position(|b| *b == b'\t')
                    .ok_or_else(invalid)?;
                let (kind, id) = text(&record[..tab])?.rsplit_once(' ').ok_or_else(invalid)?;
                objects.insert(oid(id)?.as_bytes())?;
                match kind {
                    "100644 blob" | "100755 blob" | "120000 blob" => {
                        paths.insert(&record[tab + 1..])?;
                    }
                    "040000 tree" => (),
                    _ => return Err(invalid()),
                }
            }
        }
        let mut bytes = 0u64;
        let mut largest_blob = 0;
        let mut ids = objects.sorted()?;
        loop {
            let mut input = Vec::new();
            for id in ids.by_ref().take(4096) {
                input.extend_from_slice(&id?);
                input.push(b'\n');
            }
            if input.is_empty() {
                break;
            }
            let command = [
                "cat-file".into(),
                "--batch-check=%(objecttype) %(objectsize)".into(),
            ];
            let result = ProcessGitRunner::isolated()
                .run(
                    &self.path,
                    &command,
                    TIMEOUT,
                    Some(&input),
                    &self.environment(),
                    &self.context,
                )
                .await
                .map_err(io::Error::other)?;
            if !result.status.success() {
                return Err(invalid());
            }
            let lines = text(&result.stdout)?.lines();
            if lines.clone().count() != input.len() / (EMPTY.len() + 1) {
                return Err(invalid());
            }
            for line in lines {
                let (kind, size) = line.split_once(' ').ok_or_else(invalid)?;
                let size: u64 = size.parse().map_err(|_| invalid())?;
                bytes = bytes.checked_add(size).ok_or_else(invalid)?;
                if kind == "blob" {
                    largest_blob = largest_blob.max(size);
                }
            }
        }
        let mut count = 0;
        for path in paths.sorted()? {
            visit(path?)?;
            count += 1;
        }
        Ok(Exposure {
            first,
            tip: tip.into(),
            bytes,
            largest_blob,
            paths: count,
        })
    }
}
