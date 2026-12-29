//! Each pending version pins its own immutable issue pages. The live
//! committed report rotates between slots and cannot identify older holds.
use super::*;
use crate::backup::Issue;

#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(in crate::sync_cycle) struct Issues {
    pub(super) excluded: u64,
    pages: Vec<String>,
}

fn page_path(dir: &Path, pin: &str) -> Result<PathBuf> {
    if pin.len() != 64 || !pin.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(BackupError::Unverified);
    }
    Ok(dir.join(format!("pending-issues-{pin}.json")))
}

fn load_page(dir: &Path, pin: &str) -> Result<Vec<Issue>> {
    let rows: Vec<Issue> = read_record(&page_path(dir, pin)?)?.ok_or(BackupError::Unverified)?;
    if digest(&rows)? != pin {
        return Err(BackupError::Unverified);
    }
    Ok(rows)
}

impl Issues {
    pub(in crate::sync_cycle) fn capture(
        dir: &Path,
        save: &Save,
        inventory: &Inventory,
    ) -> Result<Self> {
        let mut pages = Vec::new();
        let mut rows = Vec::new();
        let mut size = 0;
        let mut flush = |rows: &mut Vec<Issue>| -> Result<()> {
            let pin = digest(&*rows)?;
            let path = page_path(dir, &pin)?;
            match read_record::<Vec<Issue>>(&path)? {
                None => write_record(&path, rows)?,
                Some(old) if digest(&old)? != pin => return Err(BackupError::Unverified),
                _ => (),
            }
            pages.push(pin);
            rows.clear();
            Ok(())
        };
        // Account for escaping, separators and the page envelope.
        let mut add = |path: &[u8], reason: &str, held| -> Result<()> {
            let row = Issue {
                path: RelativePath::from_bytes(path),
                reason: reason.into(),
                held,
            };
            let bytes = serde_json::to_vec(&row)
                .map_err(|_| BackupError::Invalid)?
                .len()
                + 1;
            if bytes > MAX_PAGE_BYTES - 1024 {
                return Err(BackupError::Capacity);
            }
            if rows.len() == 100 || size + bytes > MAX_PAGE_BYTES - 1024 {
                flush(&mut rows)?;
                size = 0;
            }
            size += bytes;
            rows.push(row);
            Ok(())
        };
        // Use the actual capture report, including files that became
        // unreadable after the initial scan.
        for row in save.held.iter() {
            let row = row.map_err(invalid)?;
            add(&row.path, &row.reason, true)?;
        }
        let excluded = inventory.excluded();
        if excluded > 0 {
            for entry in inventory.entries() {
                let entry = entry.map_err(invalid)?;
                if entry.reason.excluded() {
                    add(&entry.path, entry.reason.as_str(), false)?;
                }
            }
        }
        if !rows.is_empty() {
            flush(&mut rows)?;
        }
        Ok(Self { excluded, pages })
    }

    pub(super) fn held_reason(&self, dir: &Path, path: &[u8]) -> Result<Option<String>> {
        // Holds come first. A held directory also preserves its old descendants.
        for pin in &self.pages {
            for row in load_page(dir, pin)? {
                if !row.held {
                    return Ok(None);
                }
                let held = row.path.decode().map_err(|_| BackupError::Unverified)?;
                if path == held
                    || path
                        .strip_prefix(held.as_slice())
                        .is_some_and(|tail| tail.starts_with(b"/"))
                {
                    return Ok(Some(row.reason));
                }
            }
        }
        Ok(None)
    }
}

pub(crate) fn page(
    dir: &Path,
    id: &RootId,
    revision: u64,
    version: &str,
    cursor: Option<&str>,
) -> Result<Value> {
    let saved = load(dir, id, version)?;
    if saved.revision != revision {
        return Err(BackupError::Stale);
    }
    let report = saved.issues.ok_or(BackupError::Unavailable)?;
    let prefix = format!("{revision}-{version}-");
    let index = match cursor {
        None => 0,
        Some(cursor) => cursor
            .strip_prefix(&prefix)
            .and_then(|v| v.parse::<usize>().ok())
            .filter(|&n| n > 0 && n < report.pages.len())
            .ok_or(BackupError::Stale)?,
    };
    let entries = match report.pages.get(index) {
        Some(pin) => load_page(dir, pin)?,
        None => Vec::new(),
    };
    let next = (index + 1 < report.pages.len()).then(|| format!("{prefix}{}", index + 1));
    let page = json!({
        "source":id, "location":"local", "revision":revision, "snapshot":version,
        "version":{"pending":version, "tree":saved.tree, "time":saved.saved_at},
        "result":{"held":saved.held, "excluded":report.excluded, "entries":entries, "next":next}
    });
    if serde_json::to_vec(&page)
        .map_err(|_| BackupError::Invalid)?
        .len()
        > MAX_PAGE_BYTES
    {
        return Err(BackupError::Capacity);
    }
    Ok(page)
}
