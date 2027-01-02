//! Connected reviews never provision, update a target, or fetch into
//! retained history. Each review and its activation get fresh private storage.
use super::*;
use crate::provision::transport_target;
use meshed_core::backup::{
    history::{DEVICE_REF, IncomingChange},
    transport::{Transport as Wire, TransportError, TransportTarget},
};
use std::os::unix::fs::PermissionsExt;

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Incoming {
    branches: Vec<Branch>,
    working: Option<String>,
    retained: Option<[u8; 32]>,
}

#[derive(Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Branch {
    id: TargetId,
    missing: bool,
    identity: Option<(u64, u64)>,
    tip: Option<String>,
}

pub(super) fn error(e: TransportError) -> BackupError {
    match e {
        TransportError::Denied => BackupError::AccessDenied,
        TransportError::Changed => BackupError::Stale,
        TransportError::Invalid => BackupError::Unverified,
        TransportError::HistoryCapacity => BackupError::Capacity,
        TransportError::Unavailable => BackupError::Unavailable,
    }
}

fn local_history(path: &Path) -> Result<TransportTarget> {
    let m = path
        .symlink_metadata()
        .map_err(|_| BackupError::Unverified)?;
    Ok(TransportTarget {
        network: None,
        url: path.to_str().ok_or(BackupError::UnsafePath)?.into(),
        device_ref: DEVICE_REF.into(),
        args: vec![],
        env: vec![("GIT_ALLOW_PROTOCOL".into(), "file".into())],
        identity: Some((m.dev(), m.ino())),
    })
}

impl Incoming {
    pub(super) fn new(access: &[(TargetId, Access)], reg: &Registry) -> Self {
        let mut branches = access
            .iter()
            .map(|(id, a)| Branch {
                id: id.clone(),
                missing: a.missing,
                identity: a.identity,
                tip: None,
            })
            .collect::<Vec<_>>();
        branches.sort_by_key(|row| reg.bindings[&row.id.0].role != Role::Primary);
        Self {
            branches,
            working: None,
            retained: None,
        }
    }

    /// On journal replay local files may have advanced since confirmation.
    /// Keep the reviewed policy and check the same remote observations.
    pub(crate) async fn recheck_tips(&self, enrollment: &Enrollment, reg: &Registry) -> Result<()> {
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(&enrollment.owner.state)
            .map_err(|_| BackupError::Io)?;
        self.clone()
            .read_branches(enrollment, reg, &Wire::new(dir.path()), None)
            .await?;
        Ok(())
    }

    async fn read_branches(
        &mut self,
        enrollment: &Enrollment,
        reg: &Registry,
        wire: &Wire,
        mut review: Option<&mut Preview>,
    ) -> Result<bool> {
        let mut any = false;
        for branch in &mut self.branches {
            let b = &reg.bindings[&branch.id.0];
            let profile = &reg.profiles[&b.profile_id.0];
            let observed = if branch.missing {
                if review.is_none()
                    && !enrollment
                        .provider
                        .inspect_binding(profile, b)
                        .await?
                        .missing
                {
                    return Err(BackupError::Stale);
                }
                None
            } else {
                let target =
                    transport_target(&enrollment.provider, profile, b, Some(reg.revision))?;
                if target.identity != branch.identity {
                    return Err(BackupError::IdentityMismatch);
                }
                let observed = wire.read_device(&target).await.map_err(error)?;
                if let Some(tip) = &observed {
                    any = true;
                    if review.is_some() {
                        wire.fetch(&target, tip).await.map_err(error)?;
                    }
                }
                observed
            };
            if let Some(preview) = &mut review {
                if observed.is_none() {
                    preview.effects.push(format!(
                        "No incoming tip for {} {}",
                        branch.id.0, b.device_ref
                    ));
                }
                branch.tip = observed;
            } else if branch.tip != observed {
                return Err(BackupError::Stale);
            }
        }
        Ok(any)
    }

    /// During admission read the same advertisements again. Object IDs bind
    /// the complete reachable histories, so the second pass needs no fetch.
    pub(crate) async fn inspect(
        &mut self,
        enrollment: &Enrollment,
        reg: &Registry,
        scope: &Scope,
        permit: &SourcePermit,
        inventory: &Inventory,
        mut review: Option<(&mut Preview, &mut PreviewDetails)>,
    ) -> Result<()> {
        let first = self.branches.first().ok_or(BackupError::Invalid)?;
        let id = &reg.bindings[&first.id.0].source_id;
        let source = &reg.sources[&id.0];
        let state = &enrollment.owner.state;
        let dir = tempfile::Builder::new()
            .permissions(std::fs::Permissions::from_mode(0o700))
            .tempdir_in(state)
            .map_err(|_| BackupError::Io)?;
        let db = dir.path().join("repo");
        let scratch = History::new(&db);
        scratch.init().await.map_err(|_| BackupError::Io)?;
        let wire = Wire::new(&db);
        let any = self
            .read_branches(
                enrollment,
                reg,
                &wire,
                review.as_mut().map(|(preview, _)| &mut **preview),
            )
            .await?;
        if any {
            let path = state.join(format!("history-{}", id.0));
            let original = History::new(&path);
            let mut rules = policy(reg, source)?;
            let retained = original
                .preview_exclusions(inventory)
                .map_err(|_| BackupError::Unverified)?;
            self.retained = Some(retained.previous);
            let effective;
            let selected = if retained.paths.is_empty() {
                inventory
            } else {
                rules.exclusions.extend(retained.paths);
                effective = scan_with_common(&permit.root, permit.common(), &rules)
                    .map_err(|_| BackupError::UnsafePath)?;
                &effective
            };
            let local = scratch
                .pending(&permit.root, selected)
                .await
                .map_err(|_| BackupError::Unverified)?;
            self.working = Some(local.tree.clone());
            if let Some((preview, details)) = review {
                let mut base = scope.tip.as_deref();
                if let Some(tip) = base {
                    wire.fetch(&local_history(&path)?, tip)
                        .await
                        .map_err(error)?;
                }
                for branch in &self.branches {
                    let Some(tip) = branch.tip.as_deref() else {
                        continue;
                    };
                    let b = &reg.bindings[&branch.id.0];
                    scratch
                        .validate_input_with_history(tip, selected, &rules, &original)
                        .await
                        .map_err(|_| BackupError::Unverified)?;
                    if let Some(base) = base {
                        wire.require_related(base, tip)
                            .await
                            .map_err(|_| BackupError::Conflict)?;
                    }
                    let mut counts = [0usize; 4];
                    scratch
                        .visit_incoming(base, &local, tip, |path, kind| {
                            let (i, label) = match kind {
                                IncomingChange::Add => (0, "addition"),
                                IncomingChange::Edit => (1, "edit"),
                                IncomingChange::Delete => (2, "deletion"),
                                IncomingChange::Overlap => (3, "overlap"),
                            };
                            counts[i] += 1;
                            details.push(Detail {
                                source_id: id.clone(),
                                path: RelativePath::from_bytes(&path),
                                reason: format!(
                                    "incoming {label} from {} {}",
                                    branch.id.0, b.device_ref
                                ),
                            })
                        })
                        .await
                        .map_err(|_| BackupError::Unverified)?;
                    let [adds, edits, deletes, overlaps] = counts;
                    preview.effects.push(format!("Incoming tip {tip} from {} {} · {adds} additions, {edits} edits, {deletes} deletions, {overlaps} overlaps",branch.id.0,b.device_ref));
                    base.get_or_insert(tip);
                }
                preview.effects.push(
                    "Enabling sync leaves incoming history pending separate approval.".into(),
                );
            }
        }
        inventory
            .recheck(&permit.root)
            .map_err(|_| BackupError::Stale)?;
        permit.recheck().map_err(|_| BackupError::Conflict)
    }
}
