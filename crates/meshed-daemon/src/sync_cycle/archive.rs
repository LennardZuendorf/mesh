//! Read-only stale proposals. IDs identify immutable content, never a decision.
use super::*;

pub(super) fn allowed(
    history: &History,
    inventory: &Inventory,
    rules: &ScanPolicy,
    name: &[u8],
) -> Result<()> {
    use meshed_core::backup::read::alias_key;
    let key = alias_key(name);
    if rules.exclusions.iter().any(|e| {
        let p = alias_key(e);
        key == p
            || key
                .strip_prefix(p.as_slice())
                .is_some_and(|tail| tail.starts_with(b"/"))
    }) || !inventory
        .ignored_paths(&[name.to_vec()])
        .map_err(invalid)?
        .is_empty()
    {
        return Err(BackupError::AccessDenied);
    }
    history.check_review_access(name).map_err(invalid)
}

pub(super) fn recheck(
    history: &History,
    root: &std::fs::File,
    current: &Inventory,
    rules: &mut ScanPolicy,
) -> Result<()> {
    if current.recheck(root).is_err() {
        let fresh = scan(root, rules).map_err(invalid)?;
        history.retain_exclusions(&fresh, rules).map_err(invalid)?;
        return Err(BackupError::Stale);
    }
    Ok(())
}

pub(super) async fn contents(
    history: &History,
    item: &Resolution,
    offset: u64,
) -> Result<(Option<Vec<u8>>, u64)> {
    if let Some(blob) = &item.blob {
        let (bytes, len) = history
            .proposal_range(blob, offset)
            .await
            .map_err(invalid)?;
        Ok((Some(bytes), len))
    } else if let Some(contents) = &item.contents {
        let start = (offset as usize).min(contents.len());
        Ok((
            Some(contents[start..(start + 65536).min(contents.len())].to_vec()),
            contents.len() as u64,
        ))
    } else {
        Ok((None, 0))
    }
}

pub(super) async fn inspect(
    state: &State,
    history: &History,
    current: &Inventory,
    rules: &ScanPolicy,
    command: &SyncCommand,
) -> Result<Value> {
    let SyncCommand::Inspect {
        path,
        preview_id,
        offset,
        byte_offset,
        tip: None,
        ..
    } = command
    else {
        return Err(BackupError::Invalid);
    };
    let index = digest(("archive", &state.archived, &state.previous))?;
    if path.is_none()
        && ((*offset > 0 && preview_id.is_none())
            || preview_id.as_ref().is_some_and(|p| *p != index))
    {
        return Err(BackupError::Stale);
    }
    let wanted = path
        .as_ref()
        .map(|p| p.decode().map_err(|_| BackupError::Invalid))
        .transpose()?;
    let mut list = Vec::new();
    let mut skipped = 0;
    for review in state.previous.iter().chain(state.archived.iter().rev()) {
        let Some(p) = &review.preview else { continue };
        let version = digest(("saved", &p.id, &review.proposed))?;
        for proposal in &review.proposed {
            if let Some(wanted) = &wanted {
                if &proposal.path != wanted || preview_id.as_ref() != Some(&version) {
                    continue;
                }
                allowed(history, current, rules, wanted)?;
                let (data, len) = contents(history, proposal, *byte_offset).await?;
                if len > rules.byte_limit {
                    return Err(BackupError::Capacity);
                }
                return Ok(
                    json!({"version":version,"base":p.base,"incoming":p.incoming,"local":p.local,
                    "contents":data,"length":len,"executable":proposal.executable}),
                );
            }
            if allowed(history, current, rules, &proposal.path).is_err() {
                continue;
            }
            if skipped < *offset {
                skipped += 1;
                continue;
            }
            if list.len() == 32 {
                return Ok(
                    json!({"preview_id":index,"archives":list,"next_offset":skipped+list.len()}),
                );
            }
            list.push(
                json!({"version":version,"path":RelativePath::from_bytes(&proposal.path),
                "base":p.base,"local":p.local,"incoming":p.incoming}),
            );
        }
    }
    if wanted.is_some() {
        return Err(BackupError::Stale);
    }
    Ok(json!({"preview_id":index,"archives":list}))
}
