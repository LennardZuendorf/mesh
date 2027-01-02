//! folder-backup/14. A location selects one independently verified history.
//! Remote objects never enter the device history during a read.
use crate::{
    activation::Activation, enrollment::policy, provider::Provider, provision::transport_target,
    registry::Registry,
};
use meshed_core::backup::{
    history::History,
    read::{HistoryReader, Selection as Pin, VerifiedTree},
    scan::{Inventory, scan_with_common},
    transport::Transport as GitTransport,
};
use meshed_protocol::{RelativePath, backup::*};
use serde_json::{Value, json};
use std::path::Path;
type Result<T> = std::result::Result<T, BackupError>;

pub struct Opened {
    pub tree: VerifiedTree,
    reader: HistoryReader,
    pin: Pin,
    _private: Option<tempfile::TempDir>,
}

pub async fn fetch(
    provider: &Provider,
    profile: &Profile,
    binding: &Binding,
    storage: &Path,
    receipt: Option<(&str, &str)>,
    source_revision: Option<u64>,
) -> Result<Opened> {
    fetch_pinned(
        provider,
        profile,
        binding,
        storage,
        receipt,
        source_revision,
        None,
    )
    .await
}

async fn fetch_pinned(
    provider: &Provider,
    profile: &Profile,
    binding: &Binding,
    storage: &Path,
    receipt: Option<(&str, &str)>,
    source_revision: Option<u64>,
    expected: Option<(u64, u64)>,
) -> Result<Opened> {
    let verify_local = || -> Result<()> {
        if let Some(identity) = expected
            && crate::provider::local_repository(Path::new(&binding.location.url))? != identity
        {
            return Err(BackupError::IdentityMismatch);
        }
        Ok(())
    };
    verify_local()?;
    let access = provider.inspect_binding(profile, binding).await?;
    if access.missing
        || matches!(profile.account, Account::Github { .. }) && binding.remote_id.is_none()
    {
        return Err(BackupError::Unverified);
    }
    let target = transport_target(provider, profile, binding, source_revision)?;
    if target.identity != access.identity || expected.is_some() && access.identity != expected {
        return Err(BackupError::IdentityMismatch);
    }
    let dir = tempfile::tempdir_in(storage).map_err(|_| BackupError::Io)?;
    let path = dir.path().join("quarantine");
    let history = History::new(&path);
    history.init().await.map_err(|_| BackupError::Io)?;
    let transport = GitTransport::new(&path);
    let tip = transport
        .read_device(&target)
        .await
        .map_err(|_| BackupError::Unavailable)?
        .ok_or(BackupError::Unverified)?;
    transport
        .fetch(&target, &tip)
        .await
        .map_err(|_| BackupError::Unverified)?;
    let (tip_tree, _) = history
        .version(&tip)
        .await
        .map_err(|_| BackupError::Unverified)?;
    let reader = HistoryReader::new(path);
    let commit = receipt.map_or_else(|| tip.clone(), |(c, _)| c.to_string());
    let pin = Pin {
        tip,
        tip_tree,
        commit,
    };
    let tree = reader
        .open(&pin)
        .await
        .map_err(|_| BackupError::Unverified)?;
    if receipt.is_some_and(|(_, tree_id)| tree.version().tree != tree_id) {
        return Err(BackupError::Unverified);
    }
    verify_local()?;
    Ok(Opened {
        tree,
        reader,
        pin,
        _private: Some(dir),
    })
}

pub async fn open(service: &Activation, reg: &Registry, selection: &Selection) -> Result<Opened> {
    open_for_read(service, reg, selection, None).await
}

// Only a genuinely absent component permits offline reads. Even a dangling
// symlink at the root or in a parent is a replacement, not a missing source.
pub(crate) fn missing(path: &Path) -> Result<bool> {
    let mut prefix = std::path::PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        match std::fs::symlink_metadata(&prefix) {
            Ok(m) if m.is_dir() => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(true),
            _ => return Err(BackupError::Conflict),
        }
    }
    Ok(false)
}

async fn open_for_read(
    service: &Activation,
    reg: &Registry,
    selection: &Selection,
    offline: Option<std::sync::Arc<meshed_core::LockGuard>>,
) -> Result<Opened> {
    let opened = select_version(service, reg, selection).await?;
    read_restricted(service, reg, selection, opened, offline, |opened, _| {
        Ok(opened)
    })
    .await
}

async fn select_version(
    service: &Activation,
    reg: &Registry,
    selection: &Selection,
) -> Result<Opened> {
    let e = &service.enrollment;
    let s = reg
        .sources
        .get(&selection.source.0)
        .ok_or(BackupError::Invalid)?;
    let mut opened = if let Some(target) = &selection.target {
        let record =
            crate::recovery_export::record(reg, &e.owner.state, &selection.source, target)?;
        let proof = record.version.as_ref().ok_or(BackupError::Unverified)?;
        let local = (record.profile.transport == Transport::Local)
            .then(|| crate::provision::checked_local_identity(&e.owner.state, &record.binding))
            .transpose()?;
        let mut o = fetch_pinned(
            &e.provider,
            &record.profile,
            &record.binding,
            &e.owner.state,
            Some((&proof.commit, &proof.tree)),
            Some(reg.revision),
            local,
        )
        .await?;
        // Never allow an older receipt to authorize a later unverified version.
        o.pin.tip.clone_from(&proof.commit);
        o.pin.tip_tree.clone_from(&proof.tree);
        o
    } else {
        let path = e.owner.state.join(format!("history-{}", s.source_id.0));
        let history = History::new(&path);
        let tip = history
            .tip()
            .await
            .map_err(|_| BackupError::Io)?
            .ok_or(BackupError::Unavailable)?;
        let (tip_tree, _) = history
            .version(&tip)
            .await
            .map_err(|_| BackupError::Unverified)?;
        let pin = Pin {
            commit: tip.clone(),
            tip,
            tip_tree,
        };
        let reader = HistoryReader::new(path);
        let tree = reader
            .open(&pin)
            .await
            .map_err(|_| BackupError::Unverified)?;
        Opened {
            tree,
            reader,
            pin,
            _private: None,
        }
    };
    if let Some(commit) = &selection.version {
        opened.pin.commit.clone_from(commit);
        opened.tree = opened
            .reader
            .open(&opened.pin)
            .await
            .map_err(|_| BackupError::Unverified)?;
    }
    Ok(opened)
}

async fn read_restricted<T: Send + 'static>(
    service: &Activation,
    reg: &Registry,
    selection: &Selection,
    mut opened: Opened,
    offline: Option<Guard>,
    read: impl FnOnce(Opened, &Inventory) -> Result<T> + Send + 'static,
) -> Result<T> {
    let e = &service.enrollment;
    let s = reg
        .sources
        .get(&selection.source.0)
        .ok_or(BackupError::Invalid)?;
    let rules = policy(reg, s)?;
    let permit = if offline.is_none() {
        Some(e.owner.wait_for_source(&s.claim()).await?)
    } else {
        None
    };
    let owner = e.owner.clone();
    let source = s.clone();
    let result = tokio::task::spawn_blocking(move || {
        let inventory = if let Some(permit) = &permit {
            scan_with_common(&permit.root, permit.common(), &rules)
                .map_err(|_| BackupError::UnsafePath)?
        } else {
            // Keep the runner even if the request is cancelled during this read.
            let _guard = offline.as_ref().ok_or(BackupError::Conflict)?;
            let summary = crate::backup::read_save(&owner.state, &source.source_id)?
                .ok_or(BackupError::Unavailable)?;
            if summary.save.commit != opened.pin.tip || summary.save.tree != opened.pin.tip_tree {
                return Err(BackupError::Unverified);
            }
            summary.recovery_inventory(&owner.state, &source)?
        };
        opened
            .tree
            .restrict(&inventory, &rules.exclusions)
            .map_err(|_| BackupError::UnsafePath)?;
        // Keep the source permit or offline guard through the whole page,
        // even if the request is cancelled while Git is checking exclusions.
        let result = read(opened, &inventory)?;
        if let Some(permit) = permit {
            inventory
                .recheck(&permit.root)
                .map_err(|_| BackupError::Stale)?;
            permit.recheck().map_err(|_| BackupError::Conflict)?;
        } else if !missing(Path::new(&source.path))? {
            return Err(BackupError::Conflict);
        }
        Ok(result)
    })
    .await
    .map_err(|_| BackupError::Unavailable)??;
    if e.registry()? != *reg {
        return Err(BackupError::Stale);
    }
    Ok(result)
}

pub(crate) async fn files(service: &Activation, command: FileCommand) -> Result<Value> {
    let owner = &service.enrollment.owner;
    let reg = service.enrollment.registry()?;
    let (selection, cursor) = match &command {
        FileCommand::Issues { source, cursor } => {
            let record = reg.sources.get(&source.0).ok_or(BackupError::Invalid)?;
            let pending = || {
                if record.mode != SourceMode::Sync {
                    return Ok(None);
                }
                let (phase, save) = crate::sync_cycle::status(owner, source, reg.revision)?;
                if phase != SyncStatus::Idle && save.is_none() {
                    return Err(BackupError::Unavailable);
                }
                Ok(save)
            };
            if let Some(active) = pending()? {
                let page = crate::sync_cycle::pending_issues(
                    &owner.state,
                    source,
                    reg.revision,
                    &active.version,
                    cursor.as_deref(),
                )?;
                if pending()? != Some(active) || service.enrollment.registry()? != reg {
                    return Err(BackupError::Stale);
                }
                return Ok(page);
            }
            let latest =
                || crate::backup::read_save(&owner.state, source)?.ok_or(BackupError::Unavailable);
            let summary = latest()?;
            let page = summary.issues(&owner.state, source, reg.revision, cursor.as_deref())?;
            let history = History::new(owner.state.join(format!("history-{}", source.0)));
            if history.tip().await.map_err(|_| BackupError::Io)?.as_ref()
                != Some(&summary.save.commit)
                || latest()?.snapshot != summary.snapshot
                || pending()?.is_some()
                || service.enrollment.registry()? != reg
            {
                return Err(BackupError::Stale);
            }
            return Ok(page);
        }
        FileCommand::History { selection, cursor }
        | FileCommand::Compare {
            selection, cursor, ..
        } => (selection, cursor.as_deref()),
        _ => return Err(BackupError::Invalid),
    };
    let path = selection
        .path
        .as_ref()
        .map(RelativePath::decode)
        .transpose()
        .map_err(|_| BackupError::UnsafePath)?;
    let offline = offline_guard(service, &reg, selection).await?;
    // A continuation selects the first page's commit, never a new tip.
    // The cursor is not proof: recheck the selected location and ancestry
    // against the current local tip or current verified receipt on every page.
    let mut pinned = selection.clone();
    let cursor = if let Some(token) = cursor {
        let (commit, rest) = token.split_once('-').ok_or(BackupError::Stale)?;
        if commit.len() != 40
            || !commit.bytes().all(|b| b.is_ascii_hexdigit())
            || selection.version.as_deref().is_some_and(|id| id != commit)
        {
            return Err(BackupError::Stale);
        }
        pinned.version = Some(commit.to_owned());
        Some(rest)
    } else {
        None
    };
    let opened = select_version(service, &reg, &pinned)
        .await
        .map_err(|error| {
            if cursor.is_some() && error == BackupError::Unverified {
                BackupError::Stale
            } else {
                error
            }
        })?;
    let version = opened.tree.version().clone();
    // Copies may contain identical Git objects. Pin the reviewed location,
    // not the random quarantine path created for this request.
    let binding = selection
        .target
        .as_ref()
        .and_then(|id| reg.bindings.get(&id.0));
    let scope = (
        reg.revision,
        selection.clone(),
        binding.cloned(),
        offline.is_some(),
    );
    let mut data = match &command {
        FileCommand::History { .. } => {
            let cursor = cursor.map(str::to_owned);
            read_restricted(
                service,
                &reg,
                &pinned,
                opened,
                offline,
                move |opened, inventory| {
                    // Hash policy, stream changed names and check ignores on the
                    // scanner's blocking thread. At most one Git page per request.
                    let page = tokio::runtime::Handle::current()
                        .block_on(opened.tree.versions_scoped(
                            cursor.as_deref(),
                            path.as_deref(),
                            inventory,
                            &scope,
                        ))
                        .map_err(|_| BackupError::Stale)?;
                    Ok(json!(page))
                },
            )
            .await?
        }
        FileCommand::Compare { other, .. } => {
            let opened = read_restricted(
                service,
                &reg,
                &pinned,
                opened,
                offline.clone(),
                |opened, _| Ok(opened),
            )
            .await?;
            let mut other_selection = selection.clone();
            other_selection.version = Some(other.clone());
            let second = open_for_read(service, &reg, &other_selection, offline.clone()).await?;
            let page = opened
                .tree
                .compare_scoped(&second.tree, path.as_deref(), cursor, &scope)
                .await
                .map_err(|_| BackupError::Stale)?;
            let changes=page.entries.iter().map(|d|json!({"path":RelativePath::from_bytes(&d.path),"change":d.change,"binary":d.binary})).collect::<Vec<_>>();
            json!({"other":page.other,"entries":changes,"next":page.next})
        }
        _ => return Err(BackupError::Invalid),
    };
    if let Some(next) = data["next"].as_str() {
        data["next"] = Value::String(format!("{}-{next}", version.commit));
    }
    read_result(selection, &version, data)
}

use meshed_core::backup::read::Version;
use std::sync::Arc;
type Guard = Arc<meshed_core::LockGuard>;

async fn offline_guard(
    service: &Activation,
    reg: &Registry,
    selection: &Selection,
) -> Result<Option<Guard>> {
    let owner = &service.enrollment.owner;
    let source = reg
        .sources
        .get(&selection.source.0)
        .ok_or(BackupError::Invalid)?;
    let offline = if selection.target.is_none() && missing(Path::new(&source.path))? {
        let runner = owner.runner().await?;
        owner
            .verify(&runner, reg.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        owner
            .check_legacy(&source.claim())
            .map_err(|_| BackupError::Conflict)?;
        if service.enrollment.registry()? != *reg || !missing(Path::new(&source.path))? {
            return Err(BackupError::Stale);
        }
        Some(std::sync::Arc::new(runner))
    } else {
        None
    };
    Ok(offline)
}

fn read_result(selection: &Selection, version: &Version, data: Value) -> Result<Value> {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    Ok(
        json!({"source":selection.source,"location":selection.target.as_ref().map_or("local",|t|&t.0),"version":version,"age_seconds":now.saturating_sub(version.time),"result":data}),
    )
}

// Fetch remote versions before joining the serialized writer queue.
pub(crate) async fn fetch_output(
    service: &Activation,
    command: &FileCommand,
) -> Result<Option<(Registry, Opened)>> {
    if let FileCommand::Extract { selection, .. } = command
        && selection.target.is_some()
    {
        let reg = service.enrollment.registry()?;
        let opened = select_version(service, &reg, selection).await?;
        return Ok(Some((reg, opened)));
    }
    Ok(None)
}

pub(crate) struct Output {
    _runner: Guard,
    pub revision: u64,
    action: OutputAction,
}

enum OutputAction {
    Export(String, Box<crate::recovery_export::RecoveryRecord>),
    Extract(String, Selection, Option<Vec<u8>>, Box<Opened>),
}

impl Output {
    pub fn version(&self) -> Option<&Version> {
        match &self.action {
            OutputAction::Export(_, record) => record.version.as_ref(),
            OutputAction::Extract(_, _, _, opened) => Some(opened.tree.version()),
        }
    }

    pub async fn prepare(
        service: &Activation,
        command: FileCommand,
        remote: Option<(Registry, Opened)>,
    ) -> Result<Self> {
        use crate::recovery_export::{checked_output, record};
        let owner = &service.enrollment.owner;
        let reg = service.enrollment.registry()?;
        let runner = Arc::new(owner.runner().await?);
        owner
            .verify(&runner, reg.source_claims())
            .map_err(|_| BackupError::Conflict)?;
        if service.enrollment.registry()? != reg {
            return Err(BackupError::Stale);
        }
        let action = match command {
            FileCommand::Extract {
                selection,
                directory,
            } => {
                let path = selection
                    .path
                    .as_ref()
                    .map(RelativePath::decode)
                    .transpose()
                    .map_err(|_| BackupError::UnsafePath)?;
                let source = reg
                    .sources
                    .get(&selection.source.0)
                    .ok_or(BackupError::Invalid)?;
                let opened = match remote {
                    Some((checked, opened)) if checked == reg => {
                        read_restricted(service, &reg, &selection, opened, None, |opened, _| {
                            Ok(opened)
                        })
                        .await?
                    }
                    Some(_) => return Err(BackupError::Stale),
                    None if selection.target.is_none() => {
                        let absent = missing(Path::new(&source.path))?;
                        if absent {
                            owner
                                .check_legacy(&source.claim())
                                .map_err(|_| BackupError::Conflict)?;
                        }
                        let opened = open_for_read(
                            service,
                            &reg,
                            &selection,
                            absent.then(|| runner.clone()),
                        )
                        .await?;
                        if absent && !missing(Path::new(&source.path))? {
                            return Err(BackupError::Conflict);
                        }
                        opened
                    }
                    None => return Err(BackupError::Invalid),
                };
                OutputAction::Extract(directory, selection, path, Box::new(opened))
            }
            FileCommand::Export {
                source,
                target,
                file,
            } => {
                let record = record(&reg, &owner.state, &source, &target)?;
                OutputAction::Export(file, Box::new(record))
            }
            _ => return Err(BackupError::Invalid),
        };
        let (OutputAction::Export(path, _) | OutputAction::Extract(path, ..)) = &action;
        checked_output(owner, &reg, Path::new(path))?;
        Ok(Self {
            _runner: runner,
            revision: reg.revision,
            action,
        })
    }

    pub async fn publish(self) -> Result<Value> {
        match self.action {
            OutputAction::Export(file, record) => {
                crate::recovery_export::export(&record, Path::new(&file))?;
                Ok(
                    json!({"record":file,"location":record.binding.location,"verified":record.version}),
                )
            }
            OutputAction::Extract(directory, selection, path, opened) => {
                let result = meshed_core::backup::restore::extract_selected(
                    &opened.tree,
                    Path::new(&directory),
                    path.as_deref(),
                )
                .await
                .map_err(|_| BackupError::UnsafePath)?;
                let data = json!({"restored":result.files,"directory":directory});
                read_result(&selection, opened.tree.version(), data)
            }
        }
    }
}
