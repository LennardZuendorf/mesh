//! folder-backup/7. Previews never provision a destination or create history.
mod incoming;
use crate::{
    backup::{SourceRecord, random_id, storage_key},
    ipc::ActorContext,
    ownership::{Ownership, SourcePermit, identify},
    provider::{Access, Provider},
    registry::{Registry, RegistryStore},
};
use incoming::Incoming;
use meshed_core::{
    OperationContext, OperationId, ProcessGitRunner,
    backup::{
        history::History,
        scan::{Inventory, Reason, ScanPolicy, scan_with_common},
    },
    git::SourceQuery,
};
use meshed_protocol::{ClientId, RelativePath, Revision, RootId, TargetId, backup::*};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::{self, BufWriter, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, BackupError>;

pub(crate) struct Review {
    pub before: Registry,
    pub after: Registry,
    pub preview: Preview,
    pub local: Vec<(TargetId, (u64, u64))>,
    details: PreviewDetails,
    pub scopes: BTreeMap<String, Scope>,
    access: Vec<(TargetId, Access)>,
    rotated_tips: BTreeMap<String, String>,
}

/// Anonymous files belong to one review, including its client, revision and
/// immutable source tips. The row index preserves offset-based cursors while
/// keeping both retained state and random page reads bounded in memory.
pub(crate) struct PreviewDetails {
    rows: BufWriter<File>,
    offsets: BufWriter<File>,
    bytes: u64,
    count: usize,
}

impl PreviewDetails {
    fn new(state: &Path) -> io::Result<Self> {
        Ok(Self {
            rows: BufWriter::new(tempfile::tempfile_in(state)?),
            offsets: BufWriter::new(tempfile::tempfile_in(state)?),
            bytes: 0,
            count: 0,
        })
    }

    fn push(&mut self, detail: Detail) -> io::Result<()> {
        let data = serde_json::to_vec(&detail)?;
        self.offsets.write_all(&self.bytes.to_le_bytes())?;
        self.rows.write_all(&data)?;
        self.rows.write_all(b"\n")?;
        self.bytes += data.len() as u64 + 1;
        self.count += 1;
        Ok(())
    }

    fn finish(mut self) -> io::Result<Self> {
        self.offsets.write_all(&self.bytes.to_le_bytes())?;
        self.offsets.flush()?;
        self.rows.flush()?;
        Ok(self)
    }

    fn offset(&self, n: usize) -> io::Result<u64> {
        let mut bytes = [0; 8];
        self.offsets
            .get_ref()
            .read_exact_at(&mut bytes, n as u64 * 8)?;
        Ok(u64::from_le_bytes(bytes))
    }

    fn page(&self, revision: Revision, cursor: Option<PageCursor>) -> Result<DetailPage> {
        let start = match cursor {
            None => 0,
            Some(c) if c.revision == revision && c.offset < self.count => c.offset,
            Some(_) => return Err(BackupError::Stale),
        };
        let begin = self.offset(start).map_err(|_| BackupError::Io)?;
        let end = self
            .offset((start + 100).min(self.count))
            .map_err(|_| BackupError::Io)?;
        // Budget for the largest possible cursor. Each stored newline takes
        // the place of a JSON separator. A partial row starts the next page.
        let mut page = DetailPage {
            entries: vec![],
            next: Some(PageCursor {
                revision,
                offset: self.count,
            }),
        };
        let overhead = serde_json::to_vec(&page)
            .map_err(|_| BackupError::Invalid)?
            .len();
        let mut bytes = vec![0; (end - begin).min((MAX_PAGE_BYTES - overhead) as u64) as usize];
        self.rows
            .get_ref()
            .read_exact_at(&mut bytes, begin)
            .map_err(|_| BackupError::Io)?;
        for line in bytes.split_inclusive(|&c| c == b'\n') {
            if line.ends_with(b"\n") {
                page.entries
                    .push(serde_json::from_slice(line).map_err(|_| BackupError::Invalid)?);
            }
        }
        if start < self.count && page.entries.is_empty() {
            return Err(BackupError::Capacity);
        }
        let offset = start + page.entries.len();
        page.next = (offset < self.count).then_some(PageCursor { revision, offset });
        Ok(page)
    }
}

/// The complete selection is compared by path, mode, size and disposition.
/// When reviewing incoming changes, also pin local content and exact branches.
#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scope {
    inventory: [u8; 32],
    pub tip: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub incoming: Option<Incoming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replacement: Option<Replacement>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rules: Option<[u8; 32]>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Replacement {
    pub previous: [u8; 32],
    pub paths: Vec<Vec<u8>>,
    rule_files: BTreeSet<Vec<u8>>,
    evidence: String,
}

pub(crate) async fn scan_scope(
    source: &SourceRecord,
    permit: SourcePermit,
    rules: ScanPolicy,
    history: &History,
    registry: &Registry,
    replace: bool,
) -> Result<(Scope, SourcePermit, Inventory)> {
    let own = source_remotes(source).await?;
    if registry
        .bindings
        .values()
        .any(|b| b.source_id == source.source_id && own.contains(&storage_key(&b.location.url)))
    {
        return Err(BackupError::Collision);
    }
    let tip = history.tip().await.map_err(|_| BackupError::Unverified)?;
    let effective = rules.clone();
    let (mut scope, permit, inv) = tokio::task::spawn_blocking(move || {
        let inv = scan_with_common(&permit.root, permit.common(), &rules)
            .map_err(|_| BackupError::UnsafePath)?;
        let mut inventory = Sha256::new();
        if let Some(common) = permit.common() {
            let metadata = common.metadata().map_err(|_| BackupError::Io)?;
            inventory.update(metadata.dev().to_le_bytes());
            inventory.update(metadata.ino().to_le_bytes());
        }
        // Keep source remote values, which may contain secrets, out of receipts.
        inventory.update(serde_json::to_vec(&own).map_err(|_| BackupError::Invalid)?);
        for entry in inv.entries() {
            let e = entry.map_err(|_| BackupError::Io)?;
            inventory.update((e.path.len() as u64).to_le_bytes());
            inventory.update(&e.path);
            inventory.update(e.mode.to_le_bytes());
            inventory.update(e.size.to_le_bytes());
            inventory.update(e.reason.as_str());
        }
        permit.recheck().map_err(|_| BackupError::Conflict)?;
        Ok::<_, BackupError>((
            Scope {
                incoming: None,
                replacement: None,
                rules: None,
                inventory: inventory.finalize().into(),
                tip,
            },
            permit,
            inv,
        ))
    })
    .await
    .map_err(|_| BackupError::Unavailable)??;
    if source.mode == SourceMode::Sync {
        scope.rules = Some(History::rules_digest(&inv).map_err(|_| BackupError::Unverified)?);
    }
    if replace {
        let proposed = history
            .preview_exclusions(&inv)
            .map_err(|_| BackupError::Unverified)?;
        let evidence = history
            .sync_evidence(&inv, &effective)
            .await
            .map_err(|_| BackupError::Unverified)?;
        scope.replacement = Some(Replacement {
            previous: proposed.previous,
            paths: proposed.paths,
            rule_files: proposed.rule_files,
            evidence,
        });
        inv.recheck(&permit.root).map_err(|_| BackupError::Stale)?;
        permit.recheck().map_err(|_| BackupError::Conflict)?;
    }
    Ok((scope, permit, inv))
}

struct Pending {
    expires: Instant,
    client: ClientId,
    change: Change,
    review: Arc<Review>,
}

pub struct Enrollment {
    pub owner: Ownership,
    pub provider: Provider,
    pending: Mutex<VecDeque<Pending>>,
}

pub fn policy(reg: &Registry, s: &SourceRecord) -> Result<ScanPolicy> {
    let byte_limit = reg
        .bindings
        .values()
        .filter(|b| b.source_id == s.source_id)
        .map(|b| reg.profiles[&b.profile_id.0].effective_byte_limit())
        .min()
        .ok_or(BackupError::Invalid)?;
    let exclusions = s
        .exclusions
        .iter()
        .map(|p| p.decode().map_err(|_| BackupError::UnsafePath))
        .collect::<Result<_>>()?;
    Ok(ScanPolicy {
        byte_limit,
        exclusions,
    })
}

// Derive stable, distinct random names when rechecking the same preview.
fn unique(seed: &str, index: usize) -> String {
    let digest = Sha256::digest(format!("{seed}/{index}"));
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

async fn source_remotes(s: &SourceRecord) -> Result<Vec<String>> {
    if s.common_dir.is_none() {
        return Ok(vec![]);
    }
    let ctx = OperationContext {
        operation_id: OperationId("preview".into()),
        cancellation: Default::default(),
    };
    let root = Path::new(&s.path);
    let deadline = Instant::now() + Duration::from_secs(10);
    let run = async |query: SourceQuery<'_>| {
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .ok_or(BackupError::Unavailable)?;
        let output = ProcessGitRunner::source_config(root, query, remaining, &ctx)
            .await
            .map_err(|_| BackupError::Unavailable)?;
        // A warning can mean Git skipped part of the configuration.
        if !output.stderr.is_empty() {
            return Err(BackupError::Unavailable);
        }
        Ok(output)
    };
    // Both reads need the source's full Git configuration, including user
    // and system rewrites. Backup transport keeps its separate environment.
    let output = run(SourceQuery::Remotes).await?;
    if output.status.code() == Some(1) && output.stdout.is_empty() {
        return Ok(vec![]);
    }
    if !output.status.success() {
        return Err(BackupError::Unavailable);
    }
    let key = |value: &str, effective: bool| {
        if value.is_empty() || value.contains(['\n', '\r', '\0']) {
            return Err(BackupError::Invalid);
        }
        let decoded;
        let v = if let Some(path) = value.strip_prefix("file://") {
            let (authority, _) = path.split_once('/').ok_or(BackupError::Invalid)?;
            if !authority.is_empty() && !authority.eq_ignore_ascii_case("localhost") {
                return Err(BackupError::Invalid);
            }
            let path = &path[authority.len()..];
            decoded = percent_encoding::percent_decode_str(path)
                .decode_utf8()
                .map_err(|_| BackupError::Invalid)?;
            decoded.as_ref()
        } else {
            value
        };
        // Git treats a colon following a slash as part of a local path.
        if v.split_once(':')
            .is_none_or(|(prefix, _)| prefix.contains('/'))
        {
            let path = match root.join(v).canonicalize() {
                Ok(path) => path,
                // Every effective URL has already been checked before we
                // consider the original spelling. A shorthand like work/notes
                // may use a prefix that is a file or does not exist at all.
                Err(_) if !effective => return Ok(None),
                Err(_) => return Err(BackupError::UnsafePath),
            };
            return Ok(Some(storage_key(
                path.to_str().ok_or(BackupError::UnsafePath)?,
            )));
        }
        Ok(Some(storage_key(v)))
    };
    let mut keys = BTreeSet::new();
    let mut configured = Vec::new();
    let mut remotes = BTreeMap::<_, (usize, usize)>::new();
    let config = std::str::from_utf8(&output.stdout).map_err(|_| BackupError::Invalid)?;
    for item in config.split_terminator('\0') {
        let (field, url) = item.split_once('\n').ok_or(BackupError::Invalid)?;
        let (name, kind) = field
            .strip_prefix("remote.")
            .and_then(|field| field.rsplit_once('.'))
            .ok_or(BackupError::Invalid)?;
        if name.is_empty() || name.contains('\r') {
            return Err(BackupError::Invalid);
        }
        if url.is_empty() || url.contains(['\n', '\r']) {
            return Err(BackupError::Invalid);
        }
        configured.push(url);
        let counts = remotes.entry(name).or_default();
        match kind {
            "url" => counts.0 += 1,
            "pushurl" => counts.1 += 1,
            _ => return Err(BackupError::Invalid),
        }
    }

    // get-url applies Git's longest-prefix rules and explicit pushurl
    // precedence without contacting the remote. It only emits line records.
    for (name, (fetch, push)) in remotes {
        for is_push in [false, true] {
            let output = run(SourceQuery::Urls {
                name,
                push: is_push,
            })
            .await?;
            if !output.status.success() {
                return Err(BackupError::Unavailable);
            }
            let urls = std::str::from_utf8(&output.stdout)
                .ok()
                .and_then(|out| out.strip_suffix('\n'))
                .ok_or(BackupError::Invalid)?;
            let limit = if is_push && push > 0 { push } else { fetch };
            for (index, url) in urls.split('\n').enumerate() {
                if index >= limit {
                    return Err(BackupError::Invalid);
                }
                keys.extend(key(url, true)?);
            }
        }
    }
    for url in configured {
        keys.extend(key(url, false)?);
    }
    Ok(keys.into_iter().collect())
}

fn next(rev: u64) -> Result<u64> {
    rev.checked_add(1).ok_or(BackupError::Capacity)
}

impl Enrollment {
    pub fn new(owner: Ownership, provider: Provider) -> Self {
        Self {
            owner,
            provider,
            pending: Mutex::default(),
        }
    }
    pub fn registry(&self) -> Result<Registry> {
        RegistryStore::new(self.owner.registry.clone())
            .load()
            .map_err(|_| BackupError::Unavailable)
    }
    pub async fn preview(&self, ctx: &ActorContext, change: Change) -> Result<Preview> {
        let id = random_id()?;
        let review = Arc::new(self.prepare(self.registry()?, &change, &id).await?);
        if self.registry()? != review.before {
            return Err(BackupError::Stale);
        }
        let mut pending = self.pending.lock().map_err(|_| BackupError::Unavailable)?;
        pending.retain(|p| {
            p.expires > Instant::now() && p.review.before.revision == review.before.revision
        });
        while pending.len() >= 8 {
            pending.pop_front();
        }
        let preview = review.preview.clone();
        pending.push_back(Pending {
            expires: Instant::now() + Duration::from_secs(300),
            client: ctx.client_id.clone(),
            change,
            review,
        });
        Ok(preview)
    }
    fn lookup(&self, ctx: &ActorContext, id: &str) -> Result<(Change, Arc<Review>)> {
        let pending = self.pending.lock().map_err(|_| BackupError::Unavailable)?;
        let p = pending
            .iter()
            .find(|p| {
                p.review.preview.preview_id == id
                    && p.client == ctx.client_id
                    && p.expires > Instant::now()
            })
            .ok_or(BackupError::Stale)?;
        Ok((p.change.clone(), p.review.clone()))
    }
    pub fn details(
        &self,
        ctx: &ActorContext,
        id: &str,
        cursor: Option<PageCursor>,
    ) -> Result<DetailPage> {
        let (_, review) = self.lookup(ctx, id)?;
        if review.before != self.registry()? {
            return Err(BackupError::Stale);
        }
        review.details.page(review.preview.revision, cursor)
    }
    // A provider API response cannot establish access over the selected Git
    // transport. Exercise each exact ref in fresh disposable object storage.
    async fn rotation_tip(
        &self,
        profile: &Profile,
        binding: &Binding,
        revision: u64,
    ) -> Result<String> {
        let target =
            crate::provision::transport_target(&self.provider, profile, binding, Some(revision))?;
        let scratch = crate::provider::Transfer::new(&self.owner.state).await?;
        let wire = &scratch.transport;
        let tip = wire
            .read_device(&target)
            .await
            .map_err(incoming::error)?
            .ok_or(BackupError::Unverified)?;
        wire.fetch(&target, &tip).await.map_err(incoming::error)?;
        Ok(tip)
    }

    pub(crate) async fn confirm(
        &self,
        ctx: &ActorContext,
        c: &Confirmation,
    ) -> Result<Arc<Review>> {
        let (change, review) = self.lookup(ctx, &c.preview_id)?;
        if c.category != Some(change.category()) {
            return Err(BackupError::Invalid);
        }
        if review.preview.revision != c.expected_revision || self.registry()? != review.before {
            return Err(BackupError::Stale);
        }
        if (review.preview.history && !c.history) || (review.preview.access && !c.access) {
            return Err(BackupError::AccessDenied);
        }
        // Provider checks may wait on the network. The queued transaction
        // checks the registry, source and history locally under runner.lock.
        if let Change::Profile(input) = &change {
            let mut profile = self.provider.discover(input).await?;
            let expected = &review.after.profiles[&input.profile_id.0];
            profile.revision = expected.revision;
            if &profile != expected {
                return Err(BackupError::Stale);
            }
        }
        for (id, expected) in &review.access {
            let b = &review.after.bindings[&id.0];
            let profile = &review.after.profiles[&b.profile_id.0];
            let access = self.provider.inspect_binding(profile, b).await?;
            if &access != expected {
                return Err(BackupError::Stale);
            }
            if let Some(tip) = review.rotated_tips.get(&id.0)
                && self.rotation_tip(profile, b, review.after.revision).await? != *tip
            {
                return Err(BackupError::Stale);
            }
            if !access.missing
                && !review.before.bindings.contains_key(&id.0)
                && review.after.sources[&b.source_id.0].mode != SourceMode::Sync
            {
                self.provider
                    .check_empty(profile, &b.location, &b.device_ref, review.after.revision)
                    .await?;
            }
        }
        self.lookup(ctx, &c.preview_id)?;
        Ok(review)
    }

    pub(crate) fn check_expiry(&self, id: &str) -> Result<()> {
        self.pending
            .lock()
            .map_err(|_| BackupError::Unavailable)?
            .iter()
            .any(|p| p.review.preview.preview_id == id && p.expires > Instant::now())
            .then_some(())
            .ok_or(BackupError::Stale)
    }

    async fn prepare(&self, before: Registry, change: &Change, id: &str) -> Result<Review> {
        let mut reg = if before.version == 2 {
            before.upgrade_v2().map_err(|_| BackupError::Invalid)?
        } else {
            before.clone()
        };
        reg.revision = next(before.revision)?;
        let mut sources = BTreeSet::new();
        let mut profiles = BTreeSet::new();
        let mut effects = vec![];
        let mut targets = None;
        let mut reauthorize = false;
        match change {
            Change::Profile(input) => {
                let mut p = self.provider.discover(input).await?;
                let key = p.profile_id.0.clone();
                let old = before.profiles.get(&key);
                p.revision = Revision(next(old.map_or(0, |p| p.revision.0))?);
                if let Some(old) = old {
                    reauthorize = crate::provider::replacing_grant(old, &p)?;
                    if reauthorize {
                        effects.push(
                            "Replace destination credentials and recheck all bound locations."
                                .into(),
                        );
                    }
                    for b in reg
                        .bindings
                        .values_mut()
                        .filter(|b| b.profile_id == p.profile_id)
                    {
                        if old.owner != p.owner
                            || old.host != p.host
                            || (!reauthorize && old.transport != p.transport)
                        {
                            return Err(BackupError::Conflict);
                        }
                        b.profile_revision = p.revision;
                        b.revision = Revision(next(b.revision.0)?);
                        sources.insert(b.source_id.0.clone());
                    }
                }
                effects.push(format!("Save destination {}", p.label));
                profiles.insert(key.clone());
                reg.profiles.insert(key, p);
            }
            Change::Upgrade { source_id } => {
                let source = reg
                    .sources
                    .get_mut(&source_id.0)
                    .ok_or(BackupError::Invalid)?;
                if source.mode != SourceMode::Backup || source.common_dir.is_some() {
                    return Err(BackupError::Conflict);
                }
                source.source.mode = SourceMode::Sync;
                sources.insert(source_id.0.clone());
                effects.push("Enable incoming edits and deletions from every configured branch. Preserve existing file history.".into());
            }
            Change::Synchronize {
                path,
                label,
                exclusions,
                destinations,
            }
            | Change::Add {
                path,
                label,
                exclusions,
                destinations,
            } => {
                let key = unique(id, 0);
                let claim = identify(&key, Path::new(path)).map_err(|_| BackupError::UnsafePath)?;
                let mode = if matches!(change, Change::Synchronize { .. }) {
                    if claim.common_dir.is_some() {
                        return Err(BackupError::Conflict);
                    }
                    SourceMode::Sync
                } else {
                    SourceMode::Backup
                };
                let source = Source {
                    source_id: RootId(key.clone()),
                    label: label.clone(),
                    path: path.clone(),
                    mode,
                    exclusions: exclusions.clone(),
                    paused: false,
                };
                let common_dir = claim
                    .common_dir
                    .map(|p| {
                        p.into_os_string()
                            .into_string()
                            .map_err(|_| BackupError::UnsafePath)
                    })
                    .transpose()?;
                reg.sources.insert(
                    key.clone(),
                    SourceRecord {
                        source,
                        dev: claim.dev,
                        ino: claim.ino,
                        common_dir,
                    },
                );
                effects.push(if mode==SourceMode::Sync {
                    "Enable sync. Incoming edits and deletions from any selected branch can change this folder and every copy. Git metadata stays in private Mesh storage. Remote file access stays off."
                } else { "Enable backup. Remote access stays off." }.into());
                targets = Some((key.clone(), destinations));
                sources.insert(key);
            }
            Change::Exclusions {
                source_id,
                exclusions,
            } => {
                let source = reg
                    .sources
                    .get_mut(&source_id.0)
                    .ok_or(BackupError::Invalid)?;
                source.source.exclusions.clone_from(exclusions);
                sources.insert(source_id.0.clone());
                effects.push(
                    "Replace explicit exclusions. Previously saved versions remain in history."
                        .into(),
                );
            }
            Change::Rebind {
                source_id,
                destinations,
            } => {
                if !reg.sources.contains_key(&source_id.0) {
                    return Err(BackupError::Invalid);
                }
                crate::sync_cycle::check_rebind(&self.owner, source_id)?;
                reg.bindings.retain(|_, b| b.source_id != *source_id);
                targets = Some((source_id.0.clone(), destinations));
                sources.insert(source_id.0.clone());
                effects.push("Replace destination selection. Keep prior storage.".into());
            }
            Change::Pause { source_id }
            | Change::Resume { source_id }
            | Change::Detach { source_id } => {
                let s = reg
                    .sources
                    .get_mut(&source_id.0)
                    .ok_or(BackupError::Invalid)?;
                sources.insert(source_id.0.clone());
                if matches!(change, Change::Detach { .. }) {
                    reg.sources.remove(&source_id.0);
                    reg.sync_order.remove(&source_id.0);
                    reg.bindings.retain(|_, b| b.source_id != *source_id);
                    effects.push("Detach. Keep local history and all remote storage.".into());
                } else {
                    s.source.paused = matches!(change, Change::Pause { .. });
                    effects.push(
                        if s.paused {
                            "Pause backup"
                        } else {
                            "Resume backup"
                        }
                        .into(),
                    );
                }
            }
        }
        if let Some((key, destinations)) = targets {
            if destinations.is_empty() || destinations.len() > 32 {
                return Err(BackupError::Invalid);
            }
            let mut ordered = Vec::new();
            for (i, d) in destinations.iter().enumerate() {
                let p = reg
                    .profiles
                    .get(&d.profile_id.0)
                    .ok_or(BackupError::Invalid)?;
                let mut matching = before.bindings.values().filter(|b| {
                    b.source_id.0 == key
                        && b.profile_id == d.profile_id
                        && d.location.as_ref().is_none_or(|l| l == &b.location)
                });
                if let Some(existing) = matching.next() {
                    if matching.next().is_some() {
                        return Err(BackupError::Invalid);
                    }
                    if d.location.is_some()
                        && matches!(p.account, Account::Github { .. })
                        && crate::provision::uncertain_creation(&self.owner.state, existing)?
                    {
                        // Only an explicit URL can authorize fresh inspection.
                        // Keep the uncertain intent under its original ID.
                        effects.push(
                            "Replace an unconfirmed creation with a verified empty location."
                                .into(),
                        );
                    } else {
                        let mut b = existing.clone();
                        b.role = d.role;
                        ordered.push(b.binding_id.clone());
                        if reg.bindings.insert(b.binding_id.0.clone(), b).is_some() {
                            return Err(BackupError::Collision);
                        }
                        continue;
                    }
                }
                let name = unique(id, i + 1);
                ordered.push(TargetId(name.clone()));
                let location = match (&d.location, &p.account) {
                    (Some(l), _) => l.clone(),
                    (None, Account::Github { .. }) if !self.provider.can_create(p) => {
                        return Err(BackupError::AccessDenied);
                    }
                    (None, Account::Github { .. }) => Location {
                        url: match p.transport {
                            Transport::GithubCli
                            | Transport::Isolated {
                                grant:
                                    Grant {
                                        git: GitIdentity::GithubHttps,
                                        ..
                                    },
                            } => {
                                format!("https://{}/{}/mesh-{name}.git", p.host, p.owner)
                            }
                            Transport::Ssh { .. }
                            | Transport::Isolated {
                                grant:
                                    Grant {
                                        git: GitIdentity::Ssh { .. },
                                        ..
                                    },
                            } => {
                                format!(
                                    "{}@{}:{}/mesh-{name}.git",
                                    p.github_ssh_login(),
                                    p.host,
                                    p.owner
                                )
                            }
                            _ => return Err(BackupError::Invalid),
                        },
                    },
                    _ => return Err(BackupError::Invalid),
                };
                let device_ref = if reg.sources[&key].mode == SourceMode::Sync {
                    self.provider
                        .verified_ssh_ref(p, &location, None)?
                        .unwrap_or_else(|| "refs/heads/main".into())
                } else {
                    crate::backup::REMOTE_DEVICE_REF.into()
                };
                reg.bindings.insert(
                    name.clone(),
                    Binding {
                        binding_id: TargetId(name.clone()),
                        source_id: RootId(key.clone()),
                        profile_id: p.profile_id.clone(),
                        profile_revision: p.revision,
                        revision: Revision(1),
                        role: d.role,
                        location,
                        owner: p.owner.clone(),
                        access: AccessPolicy {
                            private: matches!(p.account, Account::Github { .. }),
                            reviewed: d.reviewed,
                            readers: vec![p.owner.clone()],
                            incomplete: true,
                        },
                        remote_id: None,
                        device_ref,
                    },
                );
            }
            if reg.sources[&key].mode == SourceMode::Sync {
                reg.set_sync_order(&key, ordered)?;
            }
        }
        reg.check().map_err(|_| BackupError::Invalid)?;
        let mut preview = Preview {
            preview_id: id.into(),
            revision: Revision(before.revision),
            sources: vec![],
            profiles: vec![],
            bindings: vec![],
            effects,
            exposure: vec![],
            included: 0,
            bytes: 0,
            held: 0,
            excluded: 0,
            history: false,
            access: reauthorize,
        };
        let mut details = PreviewDetails::new(&self.owner.state).map_err(|_| BackupError::Io)?;
        let mut local = vec![];
        let mut accesses = vec![];
        let mut rotated_tips = BTreeMap::new();
        let mut scopes = BTreeMap::new();
        for key in sources {
            let s = reg
                .sources
                .get(&key)
                .or_else(|| before.sources.get(&key))
                .ok_or(BackupError::Invalid)?;
            preview.sources.push(s.source.clone());
            let stopping = matches!(change, Change::Detach { .. } | Change::Pause { .. });
            let rows = if stopping {
                &before.bindings
            } else {
                &reg.bindings
            };
            let mut ids: Vec<_> = rows
                .iter()
                .filter(|(_, b)| b.source_id == s.source_id)
                .map(|(id, _)| id.clone())
                .collect();
            if !stopping && let Some(order) = reg.sync_order.get(&key) {
                ids = order.iter().map(|id| id.0.clone()).collect();
            }
            for id in &ids {
                profiles.insert(rows[id].profile_id.0.clone());
            }
            if stopping {
                preview
                    .bindings
                    .extend(ids.iter().map(|id| before.bindings[id].clone()));
                continue;
            }
            if s.mode == SourceMode::Sync {
                preview.access = true;
                if ids.iter().any(|id| {
                    !matches!(
                        reg.profiles[&reg.bindings[id].profile_id.0].transport,
                        Transport::Local | Transport::Isolated { .. }
                    )
                }) {
                    return Err(BackupError::SignInRequired);
                }
            }
            let history = History::new(self.owner.state.join(format!("history-{key}")));
            let permit = self.owner.wait_for_source(&s.claim()).await?;
            let rules = policy(&reg, s)?;
            let limit = rules.byte_limit;
            let replace = s.mode == SourceMode::Sync && matches!(change, Change::Exclusions { .. });
            let (mut scope, permit, inv) =
                scan_scope(s, permit, rules, &history, &reg, replace).await?;
            if let Some(update) = &scope.replacement {
                preview.effects.push(format!(
                    "Replace the exclusion policy at revision {}. Allow {} previously protected files. Only the exact listed paths become eligible. Active rules and all other restrictions remain in effect. Review the paths and rule files before confirming.",
                    reg.revision,update.paths.len()
                ));
                for (path, reason) in update
                    .paths
                    .iter()
                    .map(|p| (p, "Allow this previously protected file"))
                    .chain(
                        update
                            .rule_files
                            .iter()
                            .map(|p| (p, "Retained or current ignore rules")),
                    )
                {
                    details
                        .push(Detail {
                            source_id: s.source_id.clone(),
                            path: RelativePath::from_bytes(path),
                            reason: reason.into(),
                        })
                        .map_err(|_| BackupError::Io)?;
                }
            }
            let protected =
                if s.mode == SourceMode::Sync && !replace && before.sources.contains_key(&key) {
                    history
                        .preview_exclusions(&inv)
                        .map_err(|_| BackupError::Unverified)?
                        .paths
                } else {
                    Vec::new()
                };
            let connected = s.mode == SourceMode::Sync
                && matches!(
                    change,
                    Change::Synchronize { .. } | Change::Upgrade { .. } | Change::Rebind { .. }
                );
            let mut expose = matches!(change, Change::Upgrade { .. });
            for k in ids {
                let b = reg.bindings.get_mut(&k).unwrap();
                let p = &reg.profiles[&b.profile_id.0];
                let changed = before
                    .bindings
                    .get(&k)
                    .is_none_or(|old| old.profile_revision != b.profile_revision);
                if changed || connected {
                    expose |= changed;
                    let a = self.provider.inspect_binding(p, b).await?;
                    if !before.bindings.contains_key(&k) {
                        let proposed = matches!(p.account, Account::Github { .. })
                            && b.location.url.ends_with(&format!("/mesh-{k}.git"));
                        if proposed != a.missing {
                            return Err(BackupError::Collision);
                        }
                        if !proposed && s.mode != SourceMode::Sync {
                            self.provider
                                .check_empty(p, &b.location, &b.device_ref, reg.revision)
                                .await?;
                        }
                        preview.effects.push(format!(
                            "{} {}",
                            if proposed {
                                "Create private repository"
                            } else if s.mode == SourceMode::Sync {
                                "Review incoming history before first sync from"
                            } else {
                                "Use empty location"
                            },
                            b.location.url
                        ));
                    }
                    if let Some(identity) = a.identity {
                        local.push((b.binding_id.clone(), identity));
                    }
                    b.remote_id = a.repository_id;
                    if before.bindings.contains_key(&k) {
                        crate::provision::checked_provision_id(&self.owner.state, p, b)?;
                    }
                    b.access.readers = a.readers.clone();
                    b.access.incomplete = a.incomplete;
                    preview.access = true;
                    if reauthorize && changed {
                        let tip = self.rotation_tip(p, b, reg.revision).await?;
                        preview.effects.push(format!(
                            "Verified {} {} at {tip}",
                            b.binding_id.0, b.device_ref
                        ));
                        rotated_tips.insert(k.clone(), tip);
                    }
                    accesses.push((b.binding_id.clone(), a));
                }
                preview.bindings.push(b.clone());
            }
            if connected {
                let mut incoming = Incoming::new(&accesses, &reg);
                incoming
                    .inspect(
                        self,
                        &reg,
                        &scope,
                        &permit,
                        &inv,
                        Some((&mut preview, &mut details)),
                    )
                    .await?;
                scope.incoming = Some(incoming);
            }
            drop(permit);
            if before.sources.contains_key(&key)
                && expose
                && let Some(tip) = scope.tip.clone()
            {
                let old = history
                    .visit_exposure(&tip, |path| {
                        details.push(Detail {
                            source_id: s.source_id.clone(),
                            path: RelativePath::from_bytes(&path),
                            reason: format!("retained history of {}", s.label),
                        })
                    })
                    .await
                    .map_err(|_| BackupError::Unverified)?;
                if old.largest_blob > limit {
                    return Err(BackupError::Capacity);
                }
                preview.history = true;
                preview.exposure.push(ExposureSummary {
                    source_id: s.source_id.clone(),
                    first: old.first,
                    tip,
                    bytes: old.bytes,
                    paths: old.paths,
                });
            }
            scopes.insert(key, scope);
            for e in inv.entries() {
                let e = e.map_err(|_| BackupError::Io)?;
                let reason = if protected.binary_search(&e.path).is_ok() {
                    Reason::Excluded
                } else {
                    e.reason
                };
                match reason {
                    Reason::Directory => continue,
                    Reason::Include => {
                        preview.included += 1;
                        preview.bytes = preview
                            .bytes
                            .checked_add(e.size)
                            .ok_or(BackupError::Capacity)?;
                        continue;
                    }
                    r if r.held() => preview.held += 1,
                    _ => preview.excluded += 1,
                }
                details
                    .push(Detail {
                        source_id: s.source_id.clone(),
                        path: RelativePath::from_bytes(&e.path),
                        reason: reason.as_str().into(),
                    })
                    .map_err(|_| BackupError::Io)?;
            }
        }
        preview.profiles = profiles.iter().map(|id| reg.profiles[id].clone()).collect();
        reg.check().map_err(|_| BackupError::Invalid)?;
        if serde_json::to_vec(&preview)
            .map_err(|_| BackupError::Invalid)?
            .len()
            > 1024 * 1024
            || serde_json::to_vec(&reg)
                .map_err(|_| BackupError::Invalid)?
                .len()
                > 1024 * 1024
        {
            return Err(BackupError::Capacity);
        }
        Ok(Review {
            before,
            after: reg,
            preview,
            local,
            details: details.finish().map_err(|_| BackupError::Io)?,
            scopes,
            access: accesses,
            rotated_tips,
        })
    }
}
