//! Each saved tree has a private Git ref. Link its immutable capture evidence
//! to the previous save before publishing the new sync manifest. A cursor
//! remains stable when another scan adds a newer head.
mod issues;
use super::*;
pub(super) use issues::Issues;
pub(crate) use issues::page as pending_issues;
use meshed_core::backup::read::alias_key;
use std::path::Path;

const PAGE: usize = 64;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Saved {
    tree: String,
    base: Option<String>,
    evidence: Option<String>,
    revision: u64,
    saved_at: Option<i64>,
    // Omit absent counts so older capture digests continue to verify.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    held: Option<usize>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    issues: Option<Issues>,
    previous: Option<String>,
}

fn file(dir: &Path, version: &str) -> Result<PathBuf> {
    if version.len() != 64
        || !version
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(BackupError::Invalid);
    }
    Ok(dir.join(format!("sync-save-{version}.json")))
}

fn load(dir: &Path, id: &RootId, version: &str) -> Result<Saved> {
    let save: Saved = read_record(&file(dir, version)?)?.ok_or(BackupError::Unverified)?;
    if digest((id, &save))? != version {
        return Err(BackupError::Unverified);
    }
    Ok(save)
}

pub(super) fn status(
    dir: &Path,
    id: &RootId,
    version: String,
    tree: &str,
    revision: u64,
) -> Result<PendingSave> {
    let save = load(dir, id, &version)?;
    if save.tree != tree || save.revision != revision {
        return Err(BackupError::Unverified);
    }
    Ok(PendingSave {
        version,
        saved_at: save
            .saved_at
            .map(u64::try_from)
            .transpose()
            .map_err(|_| BackupError::Unverified)?,
        held: save.held,
        excluded: save.issues.as_ref().map(|report| report.excluded),
    })
}

/// Older manifests retain only the active capture. Import it before the
/// next scan replaces its evidence, without inventing a capture time.
pub(super) fn migrate(dir: &Path, id: &RootId, state: &mut State) -> Result<()> {
    if state.saved_head.is_none() && state.pending.is_some() {
        remember(dir, id, state, None, None, None)?;
    }
    Ok(())
}

pub(super) fn remember(
    dir: &Path,
    id: &RootId,
    state: &mut State,
    now: Option<i64>,
    held: Option<usize>,
    issues: Option<Issues>,
) -> Result<()> {
    let tree = state.pending.as_ref().ok_or(BackupError::Invalid)?;
    if let Some(head) = &state.saved_head {
        let last = load(dir, id, head)?;
        if last.tree == *tree
            && last.base == state.base
            && last.evidence == state.evidence
            && last.revision == state.revision
            && last.held == held
            && last.issues == issues
        {
            return Ok(());
        }
    }
    let save = Saved {
        tree: tree.clone(),
        base: state.base.clone(),
        evidence: state.evidence.clone(),
        revision: state.revision,
        saved_at: now,
        held,
        issues,
        previous: state.saved_head.clone(),
    };
    let version = digest((id, &save))?;
    let path = file(dir, &version)?;
    match read_record::<Saved>(&path)? {
        None => write_record(&path, &save)?,
        Some(existing) if existing != save => return Err(BackupError::Unverified),
        _ => {}
    }
    state.saved_head = Some(version);
    Ok(())
}

fn list(dir: &Path, id: &RootId, state: &State, cursor: Option<&str>) -> Result<Value> {
    let mut next = cursor.or(state.saved_head.as_deref()).map(str::to_owned);
    let mut saves = Vec::new();
    while saves.len() < PAGE {
        let Some(version) = next else { break };
        let row = load(dir, id, &version)?;
        saves.push(json!({
            "version":version,"tree":row.tree,"base":row.base,"evidence":row.evidence,
            "revision":row.revision,"saved_at":row.saved_at,"held":row.held
        }));
        next = row.previous;
    }
    let pending = state.pending.as_ref().and(state.saved_head.as_ref());
    Ok(json!({"pending":pending,"saves":saves,"next":next}))
}

pub(super) async fn inspect(
    owner: &Ownership,
    runner: &LockGuard,
    registry: &Registry,
    source: &SourceRecord,
    history: &History,
    state: &State,
    command: &SyncCommand,
) -> Result<Value> {
    let SyncCommand::Pending {
        source_id: id,
        path,
        version,
        cursor,
        byte_offset,
    } = command
    else {
        return Err(BackupError::Invalid);
    };
    let Some(relative) = path else {
        if version.is_some() || *byte_offset != 0 {
            return Err(BackupError::Invalid);
        }
        return list(&owner.state, id, state, cursor.as_deref());
    };
    if cursor.is_some() || (*byte_offset != 0 && version.is_none()) {
        return Err(BackupError::Invalid);
    }
    let selected = match version.as_deref() {
        Some(version) => version,
        None if state.revision != registry.revision => return Err(BackupError::Stale),
        None => state
            .pending
            .as_ref()
            .and(state.saved_head.as_deref())
            .ok_or(BackupError::Unavailable)?,
    };
    let save = load(&owner.state, id, selected)?;
    if version.is_none() && state.pending.as_ref() != Some(&save.tree) {
        return Err(BackupError::Unverified);
    }
    let bytes = relative.decode().map_err(|_| BackupError::Invalid)?;
    let mut rules = policy(registry, source)?;
    let key = alias_key(&bytes);
    if rules.exclusions.iter().any(|excluded| {
        let p = alias_key(excluded);
        key == p
            || key
                .strip_prefix(p.as_slice())
                .is_some_and(|tail| tail.starts_with(b"/"))
    }) {
        return Err(BackupError::AccessDenied);
    }
    let root = Path::new(&source.path);
    let permit = if crate::history::missing(root)? {
        None
    } else {
        let lease = admit_for_review(owner, runner, source).await?;
        let inventory = scan(&lease.root, &rules).map_err(invalid)?;
        history
            .retain_exclusions(&inventory, &mut rules)
            .map_err(invalid)?;
        lease.recheck().map_err(invalid)?;
        Some((lease, inventory))
    };
    history.check_review_access(&bytes).map_err(invalid)?;
    let reason = match &save.issues {
        Some(report) if save.held != Some(0) => report.held_reason(&owner.state, &bytes)?,
        _ => None,
    };
    let origin = if reason.is_some() {
        "retained"
    } else if save.issues.is_some() || save.held == Some(0) {
        "captured"
    } else {
        "unknown"
    };
    let (contents, length) = history
        .review_range(&save.tree, &bytes, *byte_offset)
        .await
        .map_err(invalid)?
        .ok_or(BackupError::Invalid)?;
    if length > rules.byte_limit {
        return Err(BackupError::Capacity);
    }
    if *byte_offset > length {
        return Err(BackupError::Invalid);
    }
    if let Some((permit, inventory)) = permit {
        inventory
            .recheck(&permit.root)
            .map_err(|_| BackupError::Stale)?;
        permit.recheck().map_err(invalid)?;
    } else if !crate::history::missing(root)? {
        return Err(BackupError::Stale);
    }
    Ok(
        json!({"version":selected,"tree":save.tree,"contents":contents,"length":length,"base":save.base,"evidence":save.evidence,
            "content_origin":origin,"held_reason":reason}),
    )
}

#[cfg(test)]
#[path = "../../tests/sync/pending.rs"]
mod tests;
