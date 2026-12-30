//! Write immutable pages before the atomic manifest. Read-only status clients
//! need only the manifest and active save, even for large pending reviews.
use super::*;
use std::path::Path;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Manifest {
    version: u8,
    pending: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending_version: Option<String>,
    revision: u64,
    status: SyncStatus,
    pages: Vec<String>,
}

fn page_path(path: &Path, id: &str) -> Result<PathBuf> {
    if id.len() != 64 || !id.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(BackupError::Unverified);
    }
    Ok(path.with_file_name(format!("sync-page-{id}.json")))
}

fn manifest(path: &Path) -> Result<Option<Manifest>> {
    let saved: Option<Manifest> = read_record(path)?;
    if saved
        .as_ref()
        .is_some_and(|m| m.version != 1 || m.pages.is_empty())
    {
        return Err(BackupError::Unverified);
    }
    Ok(saved)
}

pub(super) fn status(
    path: &Path,
    id: &RootId,
    revision: u64,
) -> Result<(SyncStatus, Option<PendingSave>)> {
    let Some(m) = manifest(path)? else {
        return Ok((SyncStatus::Idle, None));
    };
    if m.revision != revision {
        return Ok((SyncStatus::Pending, None));
    }
    let pending = match m.pending_version {
        Some(version) => Some(pending::status(
            path.parent().ok_or(BackupError::UnsafePath)?,
            id,
            version,
            m.pending.as_deref().ok_or(BackupError::Unverified)?,
            revision,
        )?),
        None => None,
    };
    Ok((m.status, pending))
}

pub(super) fn load(path: &Path) -> Result<State> {
    let Some(m) = manifest(path)? else {
        return Ok(State::default());
    };
    let mut json = String::new();
    for pin in &m.pages {
        let text: String = read_record(&page_path(path, pin)?)?.ok_or(BackupError::Unverified)?;
        if digest(&text)? != *pin {
            return Err(BackupError::Unverified);
        }
        json.push_str(&text);
    }
    let state: State = serde_json::from_str(&json).map_err(|_| BackupError::Unverified)?;
    if state.pending != m.pending
        || state.revision != m.revision
        || state.phase() != m.status
        || (m.pending_version.is_some()
            && m.pending_version != state.pending.as_ref().and(state.saved_head.clone()))
    {
        return Err(BackupError::Unverified);
    }
    Ok(state)
}

// The writer lease serializes all sources. A crashed writer can leave orphan
// pages on either side of the manifest rename. Only sweep after write_record
// has synced that rename, and only after reading *all* source manifests.
// Status readers skip pages. Full readers share the writer lease.
fn reclaim(dir: &Path, runner: &LockGuard) -> Result<()> {
    use std::{collections::HashSet, fs};
    let mut reachable = HashSet::new();
    let mut candidates = Vec::new();
    let hex = |s: &str| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit());
    for entry in fs::read_dir(dir).map_err(invalid)? {
        let entry = entry.map_err(invalid)?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let Some(id) = name
            .strip_prefix("sync-")
            .and_then(|s| s.strip_suffix(".json"))
        else {
            continue;
        };
        if let Some(pin) = id.strip_prefix("page-").filter(|p| hex(p)) {
            candidates.push(pin.to_owned());
        } else if !id.strip_prefix("save-").is_some_and(hex) {
            let m = manifest(&entry.path())?.ok_or(BackupError::Unverified)?;
            for pin in m.pages {
                if !hex(&pin) {
                    return Err(BackupError::Unverified);
                }
                reachable.insert(pin.to_ascii_lowercase());
            }
        }
    }
    let lock = dir.join("runner.lock");
    for pin in candidates {
        if reachable.contains(&pin.to_ascii_lowercase()) {
            continue;
        }
        let path = dir.join(format!("sync-page-{pin}.json"));
        // A filename alone is not proof that this is a Mesh page.
        let Ok(Some(text)) = read_record::<String>(&path) else {
            continue;
        };
        if digest(&text)? == pin && runner.owns_path(&lock) {
            fs::remove_file(path).map_err(invalid)?;
        }
    }
    Ok(())
}

pub(super) fn save(path: &Path, state: &State, runner: &LockGuard) -> Result<()> {
    let dir = path.parent().ok_or(BackupError::UnsafePath)?;
    let lease = dir.join("runner.lock");
    if !runner.owns_path(&lease) {
        return Err(BackupError::Unverified);
    }
    let json = serde_json::to_string(state).map_err(|_| BackupError::Invalid)?;
    let mut remaining = json.as_str();
    let mut pages = Vec::new();
    while !remaining.is_empty() {
        let mut count = remaining.len().min(MAX_PAGE_BYTES);
        while !remaining.is_char_boundary(count) {
            count -= 1;
        }
        let (page, rest) = remaining.split_at(count);
        let pin = digest(page)?;
        let dest = page_path(path, &pin)?;
        match read_record::<String>(&dest)? {
            None => write_record(&dest, &page)?,
            Some(previous) if previous != page => return Err(BackupError::Unverified),
            _ => (),
        }
        remaining = rest;
        pages.push(pin);
    }
    if !runner.owns_path(&lease) {
        return Err(BackupError::Unverified);
    }
    write_record(
        path,
        &Manifest {
            version: 1,
            pending: state.pending.clone(),
            pending_version: state.pending.as_ref().and(state.saved_head.clone()),
            revision: state.revision,
            status: state.phase(),
            pages,
        },
    )?;
    // Cleanup failure cannot undo a durable publication. A later successful
    // save retries collection, including pages from interrupted writes.
    let _ = reclaim(dir, runner);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn publication_collects_only_proven_obsolete_pages_across_restarts() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let runner = meshed_core::acquire_lock(&dir.join("runner.lock"))
            .unwrap()
            .unwrap();
        let a = dir.join("sync-a.json");
        let b = dir.join("sync-b.json");
        let mut state = State::default();
        save(&a, &state, &runner).unwrap();
        save(&b, &state, &runner).unwrap();
        let version =
            |file: &Path| page_path(file, &manifest(file).unwrap().unwrap().pages[0]).unwrap();
        let shared = version(&a);
        assert_eq!(version(&b), shared);
        state.revision = 1;
        save(&a, &state, &runner).unwrap();
        let old = version(&a);
        assert_ne!(old, shared);
        assert!(shared.exists());
        drop(runner);

        // A crash between writing a page and publishing its manifest.
        let runner = meshed_core::acquire_lock(&dir.join("runner.lock"))
            .unwrap()
            .unwrap();
        let orphan = page_path(&a, &digest("interrupted").unwrap()).unwrap();
        write_record(&orphan, &"interrupted").unwrap();
        let foreign = page_path(&a, &"0".repeat(64)).unwrap();
        write_record(&foreign, &"unverified").unwrap();
        let saved = dir.join(format!("sync-save-{}.json", "a".repeat(64)));
        write_record(&saved, &"pending evidence").unwrap();
        assert_eq!(load(&a).unwrap().revision, 1);
        for revision in 2..12 {
            state.revision = revision;
            let previous = version(&a);
            save(&a, &state, &runner).unwrap();
            assert!(
                !previous.exists(),
                "obsolete page survived manifest replacement"
            );
            assert_eq!(load(&a).unwrap().revision, revision);
            assert_eq!(load(&b).unwrap().revision, 0);
        }
        assert!(!orphan.exists());
        assert!(foreign.exists() && saved.exists());
        save(&b, &state, &runner).unwrap();
        assert!(!shared.exists());
        assert_eq!(version(&a), version(&b));
        let old_page = version(&b);
        let corrupt = dir.join("sync-other.json");
        write_record(&corrupt, &"not a manifest").unwrap();
        state.revision += 1;
        save(&a, &state, &runner).unwrap();
        save(&b, &state, &runner).unwrap();
        assert!(old_page.exists());
        let wrong = meshed_core::acquire_lock(&dir.join("other.lock"))
            .unwrap()
            .unwrap();
        assert!(save(&b, &State::default(), &wrong).is_err());
        assert_eq!(load(&b).unwrap().revision, state.revision);
    }

    #[test]
    fn large_review_reopens_and_missing_pages_block() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().canonicalize().unwrap();
        std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))
            .unwrap();
        let path = dir.join("sync-test.json");
        let state = State {
            pending: Some("a".repeat(40)),
            review: Some(Review {
                nonce: "a".into(),
                result_tree: None,
                observations: vec![],
                original_bindings: vec![],
                revision: 0,
                pins: "pins".into(),
                tips: vec![],
                queued_tips: vec![],
                recreate: false,
                preview: None,
                declined: false,
                exposure: vec![],
                staged: (0..30000)
                    .map(|i| format!("{}-{i}", "x".repeat(88)).into_bytes())
                    .collect(),
                pages: BTreeMap::new(),
                proposed: vec![],
            }),
            ..Default::default()
        };
        let runner = meshed_core::acquire_lock(&dir.join("runner.lock"))
            .unwrap()
            .unwrap();
        save(&path, &state, &runner).unwrap();
        assert_eq!(load(&path).unwrap().review.unwrap().staged.len(), 30000);
        let manifest = manifest(&path).unwrap().unwrap();
        assert!(manifest.pages.len() > 32);
        std::fs::write(page_path(&path, &manifest.pages[0]).unwrap(), b"null").unwrap();
        assert!(load(&path).is_err());
    }
}
