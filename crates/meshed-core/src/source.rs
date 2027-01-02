//! One read model for v1 jobs, imported repositories and enrolled folders.
//! Decoding is offline. A historical target keeps its identity but has no
//! authority for inbound changes until an explicit review selects a primary.
use crate::{Repository, TargetId, targets::targets_from_v1};
use std::path::PathBuf;

/// Resolved under the root lease. Linked worktrees share objects but have
/// separate indexes, HEADs and operation markers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GitLocation {
    pub git_dir: PathBuf,
    pub common_dir: PathBuf,
    pub index: PathBuf,
    pub objects: PathBuf,
}

impl GitLocation {
    pub(crate) fn new(git_dir: PathBuf, common_dir: PathBuf) -> Self {
        Self {
            index: git_dir.join("index"),
            objects: common_dir.join("objects"),
            git_dir,
            common_dir,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Storage {
    /// Preserve hooks, signing and grouping in the existing repository. A v1
    /// job without a pinned common directory still needs location inspection.
    Existing { common_dir: Option<PathBuf> },
    /// A folder with separate repository metadata cannot upgrade automatically.
    Private {
        existing_common_dir: Option<PathBuf>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileRef {
    pub id: String,
    pub revision: u64,
    /// Host-backed credentials from earlier releases lack an isolated grant.
    pub generation: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Primary,
    Copy,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Binding {
    pub id: TargetId,
    pub revision: u64,
    pub profile: Option<ProfileRef>,
    pub role: Option<Role>,
    pub enabled: bool,
    pub url: String,
    pub target_ref: String,
    pub checkpoint_namespace: Option<String>,
    pub remote_id: Option<u64>,
    pub byte_limit: Option<u64>,
    pub consent_digest: Option<[u8; 32]>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub id: String,
    pub revision: u64,
    pub root: PathBuf,
    pub storage: Storage,
    pub branch: String,
    pub groups: Vec<(String, String)>,
    pub exclusions: Vec<Vec<u8>>,
    pub paused: bool,
    pub inbound_reviewed: bool,
    /// Preserve original execution order. Primary selection is independent.
    pub bindings: Vec<Binding>,
}

impl Source {
    pub fn from_v1(repository: &Repository) -> Result<Self, String> {
        let bindings = targets_from_v1(repository)?
            .into_iter()
            .map(|t| Binding {
                id: TargetId(t.id),
                revision: 0,
                profile: None,
                role: None,
                enabled: true,
                url: t.url,
                target_ref: t.target_ref,
                checkpoint_namespace: Some("refs/meshed/checkpoints".into()),
                remote_id: None,
                byte_limit: None,
                consent_digest: None,
            })
            .collect();
        Ok(Self {
            id: repository.id.clone(),
            revision: 0,
            root: repository.path.clone(),
            storage: Storage::Existing { common_dir: None },
            branch: repository.branch.clone(),
            groups: repository
                .groups
                .iter()
                .map(|g| (g.path.clone(), g.commit_message.clone()))
                .collect(),
            exclusions: vec![],
            paused: false,
            inbound_reviewed: false,
            bindings,
        })
    }

    /// Enforce consent independently of disk format and remote name. Never
    /// silently omit an enabled destination when its grant cannot be proven.
    pub fn sync_targets(&self) -> Result<Vec<TargetId>, &'static str> {
        if self.paused
            || !self.inbound_reviewed
            || !matches!(
                self.storage,
                Storage::Private {
                    existing_common_dir: None
                }
            )
        {
            return Err("source requires review");
        }
        self.reviewed_targets()
    }

    /// The common policy is usable by a disposable checkout adapter. The
    /// production entry point still requires a private source above.
    pub fn reviewed_targets(&self) -> Result<Vec<TargetId>, &'static str> {
        if self.paused || !self.inbound_reviewed || self.revision == 0 || self.branch.is_empty() {
            return Err("source requires review");
        }
        let mut names = std::collections::BTreeSet::new();
        let mut primary = None;
        let mut copies = vec![];
        for b in self.bindings.iter().filter(|b| b.enabled) {
            if !names.insert(&b.id.0)
                // Local history may live on a device ref while remote copies use main.
                || crate::targets::validate_target_fields(&b.id.0, &b.url, &b.target_ref).is_err()
                || !matches!(
                    b.profile.as_ref(),
                    Some(ProfileRef {
                        revision: 1..,
                        generation: Some(1..),
                        ..
                    })
                )
                || b.revision == 0
                || b.consent_digest.is_none()
            {
                return Err("binding requires review");
            }
            match b.role {
                Some(Role::Primary) if primary.is_none() => primary = Some(b.id.clone()),
                Some(Role::Copy) => copies.push(b.id.clone()),
                _ => return Err("select one primary"),
            }
        }
        Ok(std::iter::once(primary.ok_or("select one primary")?)
            .chain(copies)
            .collect())
    }

    /// Applying a review is valid only for the same source, selected
    /// generations, bindings and execution order that were inspected.
    pub fn matches_review<'a>(
        &self,
        current: &Self,
        order: impl IntoIterator<Item = &'a str>,
    ) -> bool {
        self == current
            && current
                .reviewed_targets()
                .is_ok_and(|targets| targets.iter().map(|id| id.0.as_str()).eq(order))
    }
}

/// Read-back is evidence for just one exact binding. A failed guard is
/// handled before this step and can never be repaired by a racing writer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Readback {
    Verified,
    Unchanged,
    Diverged,
}
pub fn readback(expected: &str, previous: Option<&str>, observed: Option<&str>) -> Readback {
    if observed == Some(expected)
        && matches!(expected.len(), 40 | 64)
        && expected.bytes().all(|c| c.is_ascii_hexdigit())
        && expected.bytes().any(|c| c != b'0')
    {
        Readback::Verified
    } else if observed == previous {
        Readback::Unchanged
    } else {
        Readback::Diverged
    }
}
