//! Restore an approved selection under the same runner and source exclusions
//! as normal capture. The operation store owns replay. Never repeat an exchange
//! to infer the outcome of an interrupted operation.
mod segments;
use crate::{
    activation::Activation,
    backup::{
        SaveSummary, SourceRecord, random_id, read_record, read_save, write_record, write_save,
    },
    enrollment::policy,
    history::{Opened, open},
    ipc::ActorContext,
    ownership::SourcePermit,
    registry::{Registry, RegistryStore, safe_id},
};
use meshed_core::{
    LockGuard, OperationContext, ProcessGitRunner,
    backup::{
        history::History,
        read::{HistoryReader, Selection as HistoryPin, Version, alias_key},
        restore::{RestorePlan, apply_in_place, preview_in_place},
        scan::{Inventory, ScanPolicy, scan_with_common},
    },
    candidate::{RepoGit, args, path_output},
    config::read_regular_bounded,
};
use meshed_protocol::{
    ClientId, IdempotencyKey, OperationId, RelativePath,
    backup::{BackupError, Confirmation, MAX_PAGE_BYTES, Selection},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, VecDeque},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
type Result<T> = std::result::Result<T, BackupError>;

#[derive(Default)]
pub(crate) struct RestoreCache(Mutex<VecDeque<Arc<Reviewed>>>);

struct Reviewed {
    id: String,
    client: ClientId,
    expires: Instant,
    version: Version,
    selection: Selection,
    registry: Registry,
    tip: String,
    plan: RestorePlan,
    git: Option<GitGuard>,
}

impl Reviewed {
    // Bind each offset to this immutable plan without disclosing its random
    // confirmation ID until the last page. Repeating a cursor is safe.
    fn cursor(&self, offset: usize) -> String {
        let tag = Sha256::digest(format!("restore:{}:{offset}", self.id));
        let hex: String = tag.iter().map(|b| format!("{b:02x}")).collect();
        format!("{offset}-{hex}")
    }

    fn page(&self, offset: usize) -> Result<Value> {
        let mut response = json!({"revision":self.registry.revision,"selection":self.selection,
            "version":self.version,"edits":[],"in_place":true,
            "next":self.cursor(self.plan.edits.len())});
        // Budget the longest possible cursor and the surrounding reply.
        let mut bytes = serde_json::to_vec(&response)
            .map_err(|_| BackupError::Invalid)?
            .len()
            + 1024;
        let mut edits = Vec::new();
        for edit in self.plan.edits[offset..].iter().take(100) {
            let item = json!({"path":RelativePath::from_bytes(&edit.path),"change":edit.change});
            bytes += serde_json::to_vec(&item)
                .map_err(|_| BackupError::Invalid)?
                .len()
                + 1;
            if bytes > MAX_PAGE_BYTES {
                break;
            }
            edits.push(item);
        }
        if edits.is_empty() {
            return Err(BackupError::Capacity);
        }
        let end = offset + edits.len();
        response["edits"] = Value::Array(edits);
        if end == self.plan.edits.len() {
            response.as_object_mut().unwrap().remove("next");
            response["preview_id"] = json!(self.id);
        } else {
            response["next"] = json!(self.cursor(end));
        }
        Ok(response)
    }
}

pub(crate) struct FetchedRestore(Arc<Reviewed>, Opened);

pub struct PreparedRestore(Arc<RestoreWork>);

struct RestoreWork {
    state: PathBuf,
    registry: PathBuf,
    selection: Selection,
    rules: ScanPolicy,
    opened: Opened,
    plan: RestorePlan,
    tip: String,
    inventory: Inventory,
    source: SourcePermit,
    git: Option<GitGuard>,
    runner: LockGuard,
    registry_pin: Registry,
    exchange_started: AtomicBool,
}

#[derive(Serialize)]
pub(crate) struct RestoreRequest<'a> {
    pub id: &'a OperationId,
    pub client: &'a ClientId,
    pub key: &'a IdempotencyKey,
    pub confirmation: &'a Confirmation,
}

// Only the final durable transition can replace a missing success receipt.
// Earlier phases lack one or more of these fields and stay blocked.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SavedRestore {
    phase: String,
    operation: OperationId,
    selection: Selection,
    version: Version,
    before: String,
    recovery: PathBuf,
    plan: segments::StoredPlan,
    pending: String,
    index: usize,
    commit: String,
    save_digest: [u8; 32],
}

fn digest(data: &impl Serialize) -> Result<[u8; 32]> {
    // Keep the original serialized pin format without allocating a second
    // complete copy of a potentially large plan.
    use io::Write;
    struct HashWriter(Sha256);
    impl Write for HashWriter {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.update(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut hash = HashWriter(Sha256::new());
    let mut writer = io::BufWriter::new(&mut hash);
    serde_json::to_writer(&mut writer, data).map_err(|_| BackupError::Invalid)?;
    writer.flush().map_err(|_| BackupError::Io)?;
    drop(writer);
    Ok(hash.0.finalize().into())
}

impl RestoreRequest<'_> {
    fn pin(
        &self,
        registry: &Registry,
        selection: &Selection,
        version: &Version,
        before: &str,
        plan: &RestorePlan,
    ) -> Result<[u8; 32]> {
        if self.confirmation.expected_revision.0 != registry.revision {
            return Err(BackupError::Stale);
        }
        digest(&(self, registry, selection, version, before, plan))
    }

    pub(crate) async fn prove_saved(
        &self,
        service: &Activation,
        runner: &LockGuard,
        registry: &Registry,
        pin: [u8; 32],
    ) -> Result<Value> {
        let owner = &service.enrollment.owner;
        if !safe_id(&self.id.0) || !runner.owns_path(&owner.state.join("runner.lock")) {
            return Err(BackupError::Conflict);
        }
        let journal = owner.state.join(format!("restore-{}.json", self.id.0));
        let saved: SavedRestore = read_record(&journal)?.ok_or(BackupError::Unverified)?;
        let recovery = owner.state.join(format!("restore-{}.files", self.id.0));
        if saved.phase != "saved" || &saved.operation != self.id || saved.recovery != recovery {
            return Err(BackupError::Unverified);
        }
        let plan = saved.plan.load(&journal, saved.index)?;
        if self.pin(
            registry,
            &saved.selection,
            &saved.version,
            &saved.before,
            &plan,
        )? != pin
        {
            return Err(BackupError::Unverified);
        }
        let id = &saved.selection.source.0;
        let record = registry
            .sources
            .get(id)
            .filter(|s| !s.paused)
            .ok_or(BackupError::Conflict)?;
        let source = owner
            .admit(runner, &record.claim())
            .map_err(|_| BackupError::Conflict)?;
        let summary =
            read_save(&owner.state, &saved.selection.source)?.ok_or(BackupError::Unverified)?;
        let save = &summary.save;
        let save_digest = if summary.snapshot.is_empty() {
            digest(save)?
        } else {
            digest(&summary)?
        };
        let path = owner.state.join(format!("history-{id}"));
        let history = History::new(&path);
        if !save.changed
            || save.commit != saved.commit
            || save_digest != saved.save_digest
            || history.tip().await.map_err(|_| BackupError::Io)?.as_ref() != Some(&save.commit)
        {
            return Err(BackupError::Unverified);
        }
        // The pending capture can be a no-op. The final save must always
        // descend directly from pending, with neither a merge nor a gap.
        let versions = HistoryReader::new(&path)
            .versions(
                &HistoryPin {
                    tip: save.commit.clone(),
                    tip_tree: save.tree.clone(),
                    commit: save.commit.clone(),
                },
                None,
            )
            .await
            .map_err(|_| BackupError::Unverified)?
            .entries;
        if !versions
            .first()
            .is_some_and(|v| v.commit == save.commit && v.tree == save.tree && v.time == save.time)
            || versions.get(1).is_none_or(|v| v.commit != saved.pending)
            || (saved.pending != saved.before
                && versions.get(2).is_none_or(|v| v.commit != saved.before))
        {
            return Err(BackupError::Unverified);
        }
        GitGuard::inspect(record, &plan).await?;
        plan.verify_in_place_result(&source.root, &recovery)
            .map_err(|_| BackupError::Conflict)?;
        source.recheck().map_err(|_| BackupError::Conflict)?;
        owner
            .verify(runner, registry.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        if service.enrollment.registry()? != *registry {
            return Err(BackupError::Stale);
        }
        Ok(
            json!({"files":plan.edits.len(),"commit":save.commit,"before":saved.pending,"operation":self.id,"revision":registry.revision}),
        )
    }
}

#[derive(PartialEq, Eq)]
struct GitGuard {
    dir: PathBuf,
    index: Option<[u8; 32]>,
    head: Vec<u8>,
    tip: HeadTip,
}

#[derive(PartialEq, Eq)]
enum HeadTip {
    Commit(Vec<u8>),
    Unborn,
}

impl HeadTip {
    async fn resolve(git: &RepoGit<'_, ProcessGitRunner>, head: &[u8]) -> Result<Self> {
        let out = git
            .output(
                &args(&["rev-parse", "--verify", "--quiet", "HEAD^{commit}"]),
                None,
                &[],
            )
            .await
            .map_err(|_| BackupError::Conflict)?;
        if !out.stderr.is_empty() {
            return Err(BackupError::Conflict);
        }
        let oid = out.stdout.trim_ascii_end();
        if out.status.success()
            && matches!(oid.len(), 40 | 64)
            && oid.iter().all(u8::is_ascii_hexdigit)
        {
            return Ok(Self::Commit(oid.to_vec()));
        }
        // A broken ref or missing object is not proof of an unborn branch.
        if out.status.code() != Some(1) || !out.stdout.is_empty() {
            return Err(BackupError::Conflict);
        }
        let branch = head
            .strip_prefix(b"ref: ")
            .map(<[u8]>::trim_ascii_end)
            .filter(|name| name.starts_with(b"refs/heads/"))
            .ok_or(BackupError::Conflict)?;
        // Some system Git versions lack show-ref --exists. Quiet verification
        // alone reports both missing and malformed loose refs as absent.
        let branch = std::ffi::OsStr::from_bytes(branch);
        let mut format = args(&["check-ref-format"]);
        format.push(branch.to_owned());
        git.checked(&format, None, &[])
            .await
            .map_err(|_| BackupError::Conflict)?;
        let mut query = args(&["show-ref", "--verify", "--quiet", "--"]);
        query.push(branch.to_owned());
        let exists = git
            .output(&query, None, &[])
            .await
            .map_err(|_| BackupError::Conflict)?;
        if exists.status.code() != Some(1) || !exists.stdout.is_empty() || !exists.stderr.is_empty()
        {
            return Err(BackupError::Conflict);
        }
        // Ask Git for the actual ref path so linked worktrees use their
        // shared repository. A dangling symlink or symbolic ref is a conflict.
        let mut locate = args(&["rev-parse", "--git-path"]);
        locate.push(branch.to_owned());
        let loose = path_output(
            git.checked(&locate, None, &[])
                .await
                .map_err(|_| BackupError::Conflict)?,
        );
        if !fs::symlink_metadata(git.repo.join(loose))
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            return Err(BackupError::Conflict);
        }
        Ok(Self::Unborn)
    }

    // The per-file exchange callback is synchronous, inside a Tokio runtime.
    // Keep Git's timeout and output limits without nesting runtimes.
    fn recheck(&self, dir: &Path, head: &[u8]) -> Result<()> {
        let current = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .spawn_scoped(scope, || {
                    let git = RepoGit {
                        runner: &ProcessGitRunner::isolated(),
                        repo: dir,
                        timeout: Duration::from_secs(30),
                        context: &OperationContext {
                            operation_id: meshed_core::OperationId("restore-check".into()),
                            cancellation: Default::default(),
                        },
                    };
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .map_err(|_| BackupError::Conflict)?
                        .block_on(Self::resolve(&git, head))
                })
                .map_err(|_| BackupError::Conflict)?
                .join()
                .map_err(|_| BackupError::Conflict)?
        })?;
        if self != &current {
            return Err(BackupError::Conflict);
        }
        Ok(())
    }
}

fn index_pin(dir: &Path) -> Result<Option<[u8; 32]>> {
    match read_regular_bounded(&dir.join("index"), 64 * 1024 * 1024) {
        Ok(bytes) => Ok(Some(Sha256::digest(bytes).into())),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(BackupError::Conflict),
    }
}
impl GitGuard {
    fn check(&self) -> Result<()> {
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "BISECT_START",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
            "index.lock",
            "HEAD.lock",
        ] {
            if !fs::symlink_metadata(self.dir.join(name))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(BackupError::Conflict);
            }
        }
        self.tip.recheck(&self.dir, &self.head)?;
        if self.index != index_pin(&self.dir)?
            || self.head
                != read_regular_bounded(&self.dir.join("HEAD"), 4096)
                    .map_err(|_| BackupError::Conflict)?
        {
            return Err(BackupError::Conflict);
        }
        Ok(())
    }

    async fn inspect(record: &SourceRecord, plan: &RestorePlan) -> Result<Option<Self>> {
        if record.common_dir.is_none() {
            return Ok(None);
        }
        let git = RepoGit {
            runner: &ProcessGitRunner::isolated(),
            repo: Path::new(&record.path),
            timeout: Duration::from_secs(30),
            context: &OperationContext {
                operation_id: meshed_core::OperationId("restore-check".into()),
                cancellation: Default::default(),
            },
        };
        let dir = path_output(
            git.checked(&args(&["rev-parse", "--absolute-git-dir"]), None, &[])
                .await
                .map_err(|_| BackupError::Conflict)?,
        );
        if !dir.is_absolute() || dir.canonicalize().ok().as_deref() != Some(&dir) {
            return Err(BackupError::UnsafePath);
        }
        let head =
            read_regular_bounded(&dir.join("HEAD"), 4096).map_err(|_| BackupError::Conflict)?;
        let guard = Self {
            index: index_pin(&dir)?,
            tip: HeadTip::resolve(&git, &head).await?,
            head,
            dir,
        };
        guard.check()?;
        if !git
            .checked(&args(&["ls-files", "--unmerged", "-z"]), None, &[])
            .await
            .map_err(|_| BackupError::Conflict)?
            .is_empty()
        {
            return Err(BackupError::Conflict);
        }
        let staged = git
            .checked(
                &args(&[
                    "diff",
                    "--cached",
                    "--no-renames",
                    "--no-ext-diff",
                    "--no-textconv",
                    "--name-only",
                    "-z",
                    "--",
                ]),
                None,
                &[],
            )
            .await
            .map_err(|_| BackupError::Conflict)?;
        if !staged.is_empty() {
            // Git can precompose a filename that the filesystem decomposes.
            // Compare scanner keys, preserving raw paths for actual exchanges.
            let keys: BTreeSet<_> = staged
                .split(|&b| b == 0)
                .filter(|p| !p.is_empty())
                .map(alias_key)
                .collect();
            for edit in &plan.edits {
                let mut key = alias_key(&edit.path);
                if keys.contains(&key)
                    || key
                        .iter()
                        .enumerate()
                        .any(|(i, &b)| b == b'/' && keys.contains(&key[..i]))
                {
                    return Err(BackupError::Conflict);
                }
                // A staged descendant would sort first at or after this prefix.
                key.push(b'/');
                if keys
                    .range(key.clone()..)
                    .next()
                    .is_some_and(|p| p.starts_with(&key))
                {
                    return Err(BackupError::Conflict);
                }
            }
        }
        guard.check()?;
        Ok(Some(guard))
    }
}

impl Activation {
    async fn inspect_restore(
        &self,
        registry: Registry,
        selection: Selection,
        mut opened: Opened,
    ) -> Result<RestoreWork> {
        let owner = &self.enrollment.owner;
        let record = registry
            .sources
            .get(&selection.source.0)
            .filter(|s| !s.paused)
            .ok_or(BackupError::Invalid)?;
        let path = selection
            .path
            .as_ref()
            .map(RelativePath::decode)
            .transpose()
            .map_err(|_| BackupError::UnsafePath)?;
        let runner = owner.runner().await?;
        if self.enrollment.registry()? != registry {
            return Err(BackupError::Stale);
        }
        owner
            .verify(&runner, registry.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        // A reader may still hold the source after fetch. Retain the runner
        // while waiting for the descriptor and recheck ownership afterward.
        let source = owner.wait_for_source(&record.claim()).await?;
        owner
            .verify(&runner, registry.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        if source.root.metadata().map_err(|_| BackupError::Io)?.dev()
            != fs::metadata(&owner.state)
                .map_err(|_| BackupError::Io)?
                .dev()
        {
            return Err(BackupError::Unsupported);
        }
        let mut rules = policy(&registry, record)?;
        let sync = record.mode == meshed_protocol::backup::SourceMode::Sync;
        let history = History::new(owner.state.join(format!("history-{}", record.source_id.0)));
        let tip = history
            .tip()
            .await
            .map_err(|_| BackupError::Io)?
            .ok_or(BackupError::Unverified)?;
        // Move both permits with the scan. Even if the caller disconnects,
        // the blocking worker keeps exclusion until inventory work ends.
        let (source, runner, rules, opened, inventory, plan) =
            tokio::task::spawn_blocking(move || {
                let mut inventory = scan_with_common(&source.root, source.common(), &rules)
                    .map_err(|_| BackupError::UnsafePath)?;
                if sync
                    && history
                        .retain_exclusions(&inventory, &mut rules)
                        .map_err(|_| BackupError::Unverified)?
                {
                    inventory = scan_with_common(&source.root, source.common(), &rules)
                        .map_err(|_| BackupError::UnsafePath)?;
                }
                opened
                    .tree
                    .restrict(&inventory, &rules.exclusions)
                    .map_err(|_| BackupError::UnsafePath)?;
                let plan = tokio::runtime::Handle::current()
                    .block_on(preview_in_place(
                        &opened.tree,
                        &source.root,
                        &inventory,
                        path.as_deref(),
                    ))
                    .map_err(|_| BackupError::UnsafePath)?;
                Ok::<_, BackupError>((source, runner, rules, opened, inventory, plan))
            })
            .await
            .map_err(|_| BackupError::Unavailable)??;
        if plan.edits.is_empty() {
            return Err(BackupError::Invalid);
        }
        let git = GitGuard::inspect(record, &plan).await?;
        let prepared = RestoreWork {
            state: owner.state.clone(),
            registry: owner.registry.clone(),
            selection,
            rules,
            opened,
            plan,
            tip,
            inventory,
            source,
            git,
            runner,
            registry_pin: registry,
            exchange_started: AtomicBool::new(false),
        };
        prepared.check()?;
        Ok(prepared)
    }

    pub fn restore_page(
        &self,
        ctx: &ActorContext,
        selection: &Selection,
        cursor: &str,
    ) -> Result<Value> {
        let offset = cursor
            .split_once('-')
            .and_then(|(n, _)| n.parse::<usize>().ok())
            .ok_or(BackupError::Stale)?;
        let review = self
            .restores
            .0
            .lock()
            .map_err(|_| BackupError::Unavailable)?
            .iter()
            .find(|r| {
                r.client == ctx.client_id
                    && r.expires > Instant::now()
                    && &r.selection == selection
                    && offset < r.plan.edits.len()
                    && r.cursor(offset) == cursor
            })
            .cloned()
            .ok_or(BackupError::Stale)?;
        if self.enrollment.registry()? != review.registry {
            return Err(BackupError::Stale);
        }
        review.page(offset)
    }

    pub async fn preview_restore(&self, ctx: &ActorContext, selection: Selection) -> Result<Value> {
        let registry = self.enrollment.registry()?;
        let opened = open(self, &registry, &selection).await?;
        let tx = self.inspect_restore(registry, selection, opened).await?;
        let now = Instant::now();
        let review = Arc::new(Reviewed {
            id: random_id()?,
            client: ctx.client_id.clone(),
            expires: now + Duration::from_secs(300),
            version: tx.opened.tree.version().clone(),
            selection: tx.selection,
            registry: tx.registry_pin,
            tip: tx.tip,
            plan: tx.plan,
            git: tx.git,
        });
        let response = review.page(0)?;
        let mut cache = self
            .restores
            .0
            .lock()
            .map_err(|_| BackupError::Unavailable)?;
        cache.retain(|p| p.expires > now && p.registry.revision == review.registry.revision);
        while cache.len() >= 8 {
            cache.pop_front();
        }
        cache.push_back(review);
        Ok(response)
    }

    pub async fn prepare_restore(
        &self,
        ctx: &ActorContext,
        c: &Confirmation,
    ) -> Result<PreparedRestore> {
        self.admit_restore(self.fetch_restore(ctx, c).await?).await
    }

    pub(crate) async fn fetch_restore(
        &self,
        ctx: &ActorContext,
        c: &Confirmation,
    ) -> Result<FetchedRestore> {
        if c.category.is_some() {
            return Err(BackupError::Invalid);
        }
        let review = self
            .restores
            .0
            .lock()
            .map_err(|_| BackupError::Unavailable)?
            .iter()
            .find(|r| {
                r.id == c.preview_id
                    && r.registry.revision == c.expected_revision.0
                    && r.client == ctx.client_id
                    && r.expires > Instant::now()
            })
            .cloned()
            .ok_or(BackupError::Stale)?;
        if self.enrollment.registry()? != review.registry {
            return Err(BackupError::Stale);
        }
        let opened = open(self, &review.registry, &review.selection).await?;
        Ok(FetchedRestore(review, opened))
    }

    pub(crate) async fn admit_restore(
        &self,
        FetchedRestore(review, opened): FetchedRestore,
    ) -> Result<PreparedRestore> {
        let tx = self
            .inspect_restore(review.registry.clone(), review.selection.clone(), opened)
            .await?;
        // A restore commits local changes. Require a fresh complete
        // observation under the same leases used by the restore transaction.
        let id = &review.selection.source;
        if review.registry.sources[&id.0].mode == meshed_protocol::backup::SourceMode::Sync {
            let targets = review
                .registry
                .sync_targets(id)
                .map_err(|_| BackupError::Invalid)?;
            let delivery = crate::delivery::Delivery::new(
                self.enrollment.owner.clone(),
                self.enrollment.provider.clone(),
                self.permits.clone(),
            );
            let inputs = delivery
                .fetch_inputs(&tx.runner, &tx.source, id, &targets)
                .await?;
            if inputs.unapproved()
                || inputs.tips().iter().any(|tip| tip != &review.tip)
                || inputs.tips().len() != targets.len()
            {
                self.refresh
                    .lock()
                    .map_err(|_| BackupError::Unavailable)?
                    .insert(id.clone());
                return Err(BackupError::Stale);
            }
        }
        if review.plan != tx.plan
            || review.tip != tx.tip
            || review.git != tx.git
            || review.expires <= Instant::now()
        {
            return Err(BackupError::Stale);
        }
        let mut cache = self
            .restores
            .0
            .lock()
            .map_err(|_| BackupError::Unavailable)?;
        let index = cache
            .iter()
            .position(|r| Arc::ptr_eq(r, &review))
            .ok_or(BackupError::Stale)?;
        cache.remove(index);
        Ok(PreparedRestore(Arc::new(tx)))
    }
}

impl PreparedRestore {
    pub(crate) fn pin(&self, request: &RestoreRequest<'_>) -> Result<[u8; 32]> {
        request.pin(
            &self.0.registry_pin,
            &self.0.selection,
            self.0.opened.tree.version(),
            &self.0.tip,
            &self.0.plan,
        )
    }

    pub(crate) fn exchange_started(&self) -> bool {
        self.0.exchange_started.load(Ordering::Relaxed)
    }

    pub async fn apply(&self, op: &OperationId) -> Result<Value> {
        // Keep the entire sequence on a blocking worker, including inventory
        // rechecks, journal writes, exchanges, final scan and save verification.
        // The same transaction retains both permits through the final receipt.
        let work = self.0.clone();
        let op = op.clone();
        tokio::task::spawn_blocking(move || {
            tokio::runtime::Handle::current().block_on(work.run(&op))
        })
        .await
        .map_err(|_| BackupError::Unavailable)?
    }
}

impl RestoreWork {
    fn check(&self) -> Result<()> {
        if !self.runner.owns_path(&self.state.join("runner.lock")) {
            return Err(BackupError::Conflict);
        }
        self.source
            .recheck()
            .map_err(|_| BackupError::IdentityMismatch)?;
        if RegistryStore::new(self.registry.clone())
            .load()
            .map_err(|_| BackupError::Unavailable)?
            != self.registry_pin
        {
            return Err(BackupError::Stale);
        }
        if let Some(git) = &self.git {
            git.check()?;
        }
        Ok(())
    }

    async fn capture(&self, history: &History, inventory: &Inventory) -> Result<SaveSummary> {
        self.check()?;
        let save = history
            .capture(&self.source.root, inventory)
            .await
            .map_err(|_| BackupError::Io)?;
        self.check()?;
        let summary = write_save(&self.state, &self.selection.source, &save, inventory)?;
        for item in save.held.iter() {
            let held = item.map_err(|_| BackupError::Io)?;
            if self
                .plan
                .edits
                .binary_search_by(|e| e.path.cmp(&held.path))
                .is_ok()
            {
                return Err(BackupError::Conflict);
            }
        }
        Ok(summary)
    }

    async fn run(&self, op: &OperationId) -> Result<Value> {
        self.check()?;
        if !safe_id(&op.0) {
            return Err(BackupError::Invalid);
        }
        let journal = self.state.join(format!("restore-{}.json", op.0));
        let recovery = self.state.join(format!("restore-{}.files", op.0));
        for path in [&journal, &recovery] {
            if !fs::symlink_metadata(path).is_err_and(|e| e.kind() == io::ErrorKind::NotFound) {
                return Err(BackupError::Conflict);
            }
        }
        let history = History::new(
            self.state
                .join(format!("history-{}", self.selection.source.0)),
        );
        if history.tip().await.map_err(|_| BackupError::Io)?.as_ref() != Some(&self.tip) {
            return Err(BackupError::Stale);
        }
        let manifest = segments::Manifest::persist(&journal, &self.plan)?;
        let mut evidence = json!({"operation":op,"selection":self.selection,"version":self.opened.tree.version(),
            "before":self.tip,"recovery":recovery,"plan":manifest,"phase":"pending_capture"});
        write_record(&journal, &evidence)?;
        let pending = self.capture(&history, &self.inventory).await?.save;
        evidence["pending"] = json!(pending.commit);
        evidence["phase"] = json!("captured");
        write_record(&journal, &evidence)?;
        let record = &self.registry_pin.sources[&self.selection.source.0];
        if GitGuard::inspect(record, &self.plan).await? != self.git {
            return Err(BackupError::Conflict);
        }
        self.inventory
            .recheck(&self.source.root)
            .map_err(|_| BackupError::Stale)?;
        let outcome = apply_in_place(
            &self.opened.tree,
            &self.source.root,
            &self.inventory,
            &self.plan,
            &recovery,
            || {
                self.check()
                    .map_err(|_| io::Error::other("restore inputs changed"))?;
                self.exchange_started.store(true, Ordering::Relaxed);
                Ok(())
            },
            |p| {
                self.check()
                    .map_err(|_| io::Error::other("restore ownership changed"))?;
                evidence["phase"] = json!(p.phase);
                evidence["index"] = json!(p.index);
                write_record(&journal, &evidence)
                    .map_err(|_| io::Error::other("restore journal failed"))?;
                Ok(())
            },
        )
        .await
        .map_err(|_| BackupError::Conflict)?;
        evidence["phase"] = json!("saving");
        write_record(&journal, &evidence)?;
        self.check()?;
        let inventory = scan_with_common(&self.source.root, self.source.common(), &self.rules)
            .map_err(|_| BackupError::UnsafePath)?;
        self.inventory
            .check_restore_capture(&inventory)
            .map_err(|_| BackupError::Conflict)?;
        let summary = self.capture(&history, &inventory).await?;
        let save = &summary.save;
        if !save.changed
            || self
                .plan
                .verify_in_place_result(&self.source.root, &recovery)
                .is_err()
        {
            evidence["phase"] = json!("conflict");
            write_record(&journal, &evidence)?;
            return Err(BackupError::Conflict);
        }
        evidence["phase"] = json!("saved");
        evidence["commit"] = json!(save.commit);
        evidence["save_digest"] = json!(digest(&summary)?);
        write_record(&journal, &evidence)?;
        Ok(
            json!({"files":outcome.files,"commit":save.commit,"before":pending.commit,"operation":op}),
        )
    }
}
