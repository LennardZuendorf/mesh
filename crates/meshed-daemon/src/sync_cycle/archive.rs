//! Read-only stale proposals. IDs identify immutable content, never a decision.
use super::*;

const PAGE: usize = 32;

fn excluded(rules: &ScanPolicy, name: &[u8]) -> bool {
    use meshed_core::backup::read::alias_key;
    let key = alias_key(name);
    rules.exclusions.iter().any(|e| {
        let p = alias_key(e);
        key == p
            || key
                .strip_prefix(p.as_slice())
                .is_some_and(|tail| tail.starts_with(b"/"))
    })
}

pub(super) fn allowed(
    history: &History,
    inventory: &Inventory,
    rules: &ScanPolicy,
    name: &[u8],
) -> Result<()> {
    if excluded(rules, name)
        || !inventory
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
    let reviews = state
        .previous
        .iter()
        .chain(state.archived.iter().rev())
        .filter_map(|r| r.preview.as_ref().map(|p| (p, &r.proposed)));
    if let Some(path) = path {
        let wanted = path.decode().map_err(|_| BackupError::Invalid)?;
        for (p, proposals) in reviews {
            let version = digest(("saved", &p.id, proposals))?;
            if preview_id.as_ref() != Some(&version) {
                continue;
            }
            let Some(proposal) = proposals.iter().find(|r| r.path == wanted) else {
                continue;
            };
            allowed(history, current, rules, &wanted)?;
            let (data, len) = contents(history, proposal, *byte_offset).await?;
            if len > rules.byte_limit {
                return Err(BackupError::Capacity);
            }
            let mut result = json!({"version":version,"base":p.base,"incoming":p.incoming,"local":p.local,
                "contents":data,"length":len,"executable":proposal.executable});
            let next = byte_offset.saturating_add(65536);
            if next < len {
                result["next_byte_offset"] = json!(next);
            }
            return Ok(result);
        }
        return Err(BackupError::Stale);
    }

    let index = digest(("archive-v2", &state.archived, &state.previous))?;
    if (*offset > 0 && preview_id.is_none()) || preview_id.as_ref().is_some_and(|p| *p != index) {
        return Err(BackupError::Stale);
    }

    // Count pinned positions, even if an entire page is now hidden. Skip
    // earlier reviews by length and only resolve versions on this page.
    let mut skip = *offset;
    let mut names = Vec::new();
    let mut entries = Vec::new();
    let mut more = false;
    for (p, proposals) in reviews {
        if skip >= proposals.len() {
            skip -= proposals.len();
            continue;
        }
        if names.len() == PAGE {
            more = true;
            break;
        }
        let version = digest(("saved", &p.id, proposals))?;
        let remaining = &proposals[skip..];
        skip = 0;
        let count = remaining.len().min(PAGE - names.len());
        for proposal in &remaining[..count] {
            names.push(proposal.path.clone());
            entries.push((p, version.clone()));
        }
        if count < remaining.len() {
            more = true;
            break;
        }
    }

    let mut hidden = current.ignored_paths(&names).map_err(invalid)?;
    hidden.extend(history.protected_review_paths(&names).map_err(invalid)?);
    let mut list = Vec::new();
    for (name, (p, version)) in names.iter().zip(entries) {
        if !hidden.contains(name) && !excluded(rules, name) {
            list.push(
                json!({"version":version,"path":RelativePath::from_bytes(name),
                "base":p.base,"local":p.local,"incoming":p.incoming}),
            );
        }
    }
    let mut result = json!({"preview_id":index,"archives":list});
    if more {
        result["next_offset"] = json!(offset + names.len());
    }
    Ok(result)
}

#[cfg(test)]
#[path = "../../tests/sync/archive.rs"]
mod tests;
