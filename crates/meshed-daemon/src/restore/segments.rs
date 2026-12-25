//! Write each edit once. Only the small journal changes at exchange boundaries.
use super::{BackupError, Deserialize, RestorePlan, Result, Serialize, digest, read_record};
use meshed_core::backup::restore::Edit;
use std::{
    fs::{File, OpenOptions},
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

// Paths are at most 4096 bytes, each represented by at most four JSON bytes.
// Even a full segment with two fingerprints per edit fits in 2 MiB.
const EDITS_PER_SEGMENT: usize = 64;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Manifest {
    header: RestorePlan,
    count: usize,
    sha256: [u8; 32],
}

#[derive(Deserialize)]
#[serde(untagged)]
pub(super) enum StoredPlan {
    Segmented(Manifest),
    Inline(RestorePlan),
}

impl Manifest {
    pub(super) fn persist(journal: &Path, plan: &RestorePlan) -> Result<Self> {
        let directory = journal.parent().ok_or(BackupError::UnsafePath)?;
        for (index, edits) in plan.edits.chunks(EDITS_PER_SEGMENT).enumerate() {
            let bytes = serde_json::to_vec(edits).map_err(|_| BackupError::Invalid)?;
            if bytes.len() > 2 * 1024 * 1024 {
                return Err(BackupError::Capacity);
            }
            // Never replace an existing plan or follow a pre-existing link.
            // A partial write is unreferenced until the journal is published.
            let mut file = OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(journal.with_extension(format!("plan-{index}")))
                .map_err(|_| BackupError::Io)?;
            file.write_all(&bytes)
                .and_then(|_| file.sync_all())
                .map_err(|_| BackupError::Io)?;
        }
        File::open(directory)
            .and_then(|dir| dir.sync_all())
            .map_err(|_| BackupError::Io)?;
        Ok(Self {
            header: plan.header(),
            count: plan.edits.len(),
            sha256: digest(plan)?,
        })
    }
}

impl StoredPlan {
    pub(super) fn load(self, journal: &Path, last: usize) -> Result<RestorePlan> {
        let count = last.checked_add(1).ok_or(BackupError::Unverified)?;
        let manifest = match self {
            Self::Inline(plan) if plan.edits.len() == count => return Ok(plan),
            Self::Segmented(m) if m.count == count && m.header.edits.is_empty() => m,
            _ => return Err(BackupError::Unverified),
        };
        let mut plan = manifest.header;
        // Never reserve based on an unverified journal count.
        for index in 0..count.div_ceil(EDITS_PER_SEGMENT) {
            let path = journal.with_extension(format!("plan-{index}"));
            let edits: Vec<Edit> = read_record(&path)?.ok_or(BackupError::Unverified)?;
            if edits.len() != (count - plan.edits.len()).min(EDITS_PER_SEGMENT) {
                return Err(BackupError::Unverified);
            }
            plan.edits.extend(edits);
        }
        if digest(&plan)? != manifest.sha256 {
            return Err(BackupError::Unverified);
        }
        Ok(plan)
    }
}
