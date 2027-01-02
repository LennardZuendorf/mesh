//! Ordered reconciliation of admitted, locally pinned Git objects. No network
//! activity or source ownership decisions belong here. The caller holds both
//! leases and checks their continued validity through `recheck`.
use crate::backup::{
    history::{History, Save},
    scan::{Inventory, Reason, ScanPolicy, scan},
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{fs::File, io};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewKind {
    Conflict,
    Deletion,
    Import,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Preview {
    pub id: String,
    pub kind: ReviewKind,
    pub paths: Vec<Vec<u8>>,
    pub base: Option<String>,
    pub local: String,
    pub incoming: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Resolution {
    pub path: Vec<u8>,
    pub contents: Option<Vec<u8>>,
    #[serde(default)]
    pub blob: Option<String>,
    pub executable: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Approval {
    pub id: String,
    pub resolutions: Vec<Resolution>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConflictContents {
    pub base: Option<Vec<u8>>,
    pub local: Option<Vec<u8>>,
    pub incoming: Option<Vec<u8>>,
}
#[derive(Debug, Clone)]
pub enum Outcome {
    Ready(Save),
    Review(Preview),
}

/// Check the entire ordered fetch batch before selecting any merge parents.
/// An explicitly empty destination still needs a successful observation.
pub fn admit_inputs<'a>(
    expected: impl IntoIterator<Item = &'a str>,
    observed: impl IntoIterator<Item = (&'a str, Option<&'a str>)>,
    allow_empty_ref: bool,
) -> Option<Vec<&'a str>> {
    let mut expected = expected.into_iter();
    let mut seen = std::collections::BTreeSet::new();
    let mut tips = Vec::new();
    for (name, tip) in observed {
        if expected.next() != Some(name) || !seen.insert(name) {
            return None;
        }
        match tip {
            Some(id)
                if matches!(id.len(), 40 | 64)
                    && id.bytes().all(|b| b.is_ascii_hexdigit())
                    && id.bytes().any(|b| b != b'0') =>
            {
                tips.push(id)
            }
            None if allow_empty_ref => (),
            _ => return None,
        }
    }
    (expected.next().is_none() && !seen.is_empty()).then_some(tips)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Integration {
    Incorporated,
    FastForward,
    Merge,
}

/// Both adapters establish a common ancestor before asking for a decision.
/// Divergent history always needs a normal merge and unresolved conflicts
/// block delivery. Storage controls how to keep both sides recoverable.
pub fn integration(incoming_is_ancestor: bool, local_is_ancestor: bool) -> Integration {
    if incoming_is_ancestor {
        Integration::Incorporated
    } else if local_is_ancestor {
        Integration::FastForward
    } else {
        Integration::Merge
    }
}

fn stale() -> io::Error {
    io::Error::other("sync inputs changed or require inspection")
}

pub async fn contents(
    history: &History,
    preview: &Preview,
    path: &[u8],
) -> io::Result<ConflictContents> {
    if !preview.paths.iter().any(|p| p == path) {
        return Err(stale());
    }
    history.tip().await?;
    Ok(ConflictContents {
        base: match &preview.base {
            Some(id) => history.inspect_blob(id, path).await?,
            None => None,
        },
        local: history.inspect_blob(&preview.local, path).await?,
        incoming: history.inspect_blob(&preview.incoming, path).await?,
    })
}

impl History {
    /// A resolved import has a single inspectable tree. A remaining overlap
    /// blocks confirmation and cannot be resolved by selecting either side.
    pub async fn preview_import(&self, base: &str, pending: &str) -> io::Result<Option<String>> {
        let (tree, overlap) = self.import_tree(base, pending).await?;
        Ok(overlap.is_empty().then_some(tree))
    }

    /// Compute the private result for inspection, including clean changes.
    /// The caller checks all paths and binds the eventual decision to the tree.
    pub async fn proposed_merge(
        &self,
        preview: &Preview,
        answers: &[Resolution],
    ) -> io::Result<(String, Vec<Vec<u8>>)> {
        if preview.kind != ReviewKind::Conflict
            || !answers.iter().map(|r| &r.path).eq(preview.paths.iter())
        {
            return Err(stale());
        }
        let (tree, conflicts) = self.merge(&preview.local, &preview.incoming).await?;
        if conflicts != preview.paths {
            return Err(stale());
        }
        let tree = self.resolve(&tree, answers).await?;
        let mut paths = std::collections::BTreeSet::from_iter(conflicts);
        for row in self
            .tree_rows(&[
                "diff-tree",
                "--no-commit-id",
                "--no-renames",
                "--name-only",
                "-r",
                "-z",
                &preview.local,
                &tree,
            ])
            .await?
        {
            let path = row?;
            crate::backup::read::validate(&path)?;
            paths.insert(path);
        }
        Ok((tree, paths.into_iter().collect()))
    }

    /// Exact pre-fetch and pre-publication evidence, including held entries.
    pub async fn sync_evidence(
        &self,
        inventory: &Inventory,
        policy: &ScanPolicy,
    ) -> io::Result<String> {
        let tip = self.tip().await?;
        let index = self.checked_index(tip.as_deref()).await?;
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&(
            inventory.source_identity(),
            &tip,
            index,
            policy.byte_limit,
            &policy.exclusions,
            inventory.history_policy_digest()?,
        ))?);
        for entry in inventory.entries() {
            digest.update(serde_json::to_vec(&entry?)?);
        }
        Ok(digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect())
    }
}

struct Cycle<'a> {
    history: &'a History,
    root: &'a File,
    policy: &'a ScanPolicy,
    local: &'a Save,
    incoming: &'a [String],
    inventory: Inventory,
    digest: Sha256,
    index: Option<[u8; 32]>,
}

impl<'a> Cycle<'a> {
    async fn start(
        history: &'a History,
        root: &'a File,
        policy: &'a ScanPolicy,
        local: &'a Save,
        incoming: &'a [String],
    ) -> io::Result<Self> {
        history.check_transaction()?;
        let head = history.tip().await?;
        if head.as_deref().unwrap_or_default() != local.commit
            || (head.is_some() && history.version(&local.commit).await?.0 != local.tree)
        {
            return Err(stale());
        }
        let index = history.checked_index(head.as_deref()).await?;
        let inventory = scan(root, policy)?;
        local.held.verify(&inventory)?;
        let observed = history.candidate(root, &inventory).await?;
        if observed.tree != local.tree || observed.held.len() != local.held.len() {
            return Err(stale());
        }
        for (a, b) in observed.held.iter().zip(local.held.iter()) {
            if a? != b? {
                return Err(stale());
            }
        }
        let digest = Self::evidence(&inventory, index, local, incoming, policy)?;
        let mut validated = std::collections::BTreeSet::new();
        for tip in head.iter().chain(incoming) {
            if validated.insert(tip) {
                history.validate_input(tip, &inventory, policy).await?;
            }
        }
        Ok(Self {
            history,
            root,
            policy,
            local,
            incoming,
            inventory,
            digest,
            index,
        })
    }

    fn evidence(
        inventory: &Inventory,
        index: Option<[u8; 32]>,
        local: &Save,
        incoming: &[String],
        policy: &ScanPolicy,
    ) -> io::Result<Sha256> {
        // Review tokens include exact input order, root identity, working tree,
        // rule contents and inode stamps. Recreating equal bytes is a new input.
        let mut digest = Sha256::new();
        digest.update(serde_json::to_vec(&(
            inventory.source_identity(),
            index,
            &local.commit,
            &local.tree,
            incoming,
            policy.byte_limit,
            &policy.exclusions,
            inventory.history_policy_digest()?,
        ))?);
        for entry in inventory.entries() {
            let entry = entry?;
            if entry.reason == Reason::Git && !entry.path.contains(&b'/') {
                return Err(stale());
            }
            digest.update(serde_json::to_vec(&entry)?);
        }
        Ok(digest)
    }

    fn preview(
        &self,
        kind: ReviewKind,
        paths: Vec<Vec<u8>>,
        base: Option<String>,
        local: &str,
        incoming: &str,
        tree: &str,
    ) -> io::Result<Preview> {
        let mut state = self.digest.clone();
        state.update(serde_json::to_vec(&(&kind, &paths, &base, tree))?);
        Ok(Preview {
            id: state
                .finalize()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            kind,
            paths,
            base,
            local: local.into(),
            incoming: incoming.into(),
        })
    }

    async fn finish(
        &self,
        mut current: String,
        tips: &[String],
        approvals: &[Approval],
        recheck: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<Outcome> {
        let mut approval = approvals.iter();
        let h = self.history;
        let mut explicit_deletions = Vec::new();
        for incoming in tips {
            let base = h.merge_base(&current, incoming).await?;
            let decision = integration(base == *incoming, base == current);
            if decision == Integration::Incorporated {
                continue;
            }
            // A later destination can revert this change. Check each incoming
            // delta before accepting it, even when the final tree is identical.
            if !self.local.held.is_empty() {
                h.changed_paths(&base, incoming, &self.local.held).await?;
            }
            if decision == Integration::FastForward {
                current = incoming.clone();
                continue;
            }
            let (mut tree, paths) = h.merge(&current, incoming).await?;
            if !paths.is_empty() {
                let preview = self.preview(
                    ReviewKind::Conflict,
                    paths,
                    Some(base),
                    &current,
                    incoming,
                    &tree,
                )?;
                let Some(answer) = approval.next().filter(|a| a.id == preview.id) else {
                    return Ok(Outcome::Review(preview));
                };
                if answer.resolutions.len() != preview.paths.len() {
                    return Err(stale());
                }
                for (p, r) in preview.paths.iter().zip(&answer.resolutions) {
                    if *p != r.path
                        || r.contents
                            .as_ref()
                            .is_some_and(|b| b.len() as u64 > self.policy.byte_limit)
                    {
                        return Err(stale());
                    }
                    if r.contents.is_some() && r.blob.is_some() {
                        return Err(stale());
                    }
                    if r.contents.is_none() && r.blob.is_none() {
                        explicit_deletions.push(p.clone())
                    }
                }
                tree = h.resolve(&tree, &answer.resolutions).await?;
            }
            current = h.commit_result(&tree, &current, Some(incoming)).await?;
        }
        let (tree, time) = h.version(&current).await?;
        if current != self.local.commit && !self.incoming.contains(&current) {
            h.validate_input(&current, &self.inventory, self.policy)
                .await?;
        }
        let mut removed = h
            .changed_paths(&self.local.tree, &tree, &self.local.held)
            .await?;
        removed.retain(|p| !explicit_deletions.contains(p));
        if !removed.is_empty() {
            let review = self.preview(
                ReviewKind::Deletion,
                removed,
                None,
                if self.local.commit.is_empty() {
                    &self.local.tree
                } else {
                    &self.local.commit
                },
                &current,
                &tree,
            )?;
            if !approval
                .next()
                .is_some_and(|a| a.id == review.id && a.resolutions.is_empty())
            {
                return Ok(Outcome::Review(review));
            }
        }
        if approval.next().is_some() {
            return Err(stale());
        }
        recheck()?;
        h.check_transaction()?;
        h.verify_index(self.index)?;
        let fresh = scan(self.root, self.policy)?;
        let evidence = Self::evidence(&fresh, self.index, self.local, self.incoming, self.policy)?;
        if evidence.finalize() != self.digest.clone().finalize()
            || h.tip().await?.as_deref().unwrap_or_default() != self.local.commit
        {
            return Err(stale());
        }
        if current == self.local.commit {
            return Ok(Outcome::Ready(self.local.clone()));
        }
        let result = Save {
            commit: current,
            tree,
            time,
            changed: true,
            held: self.local.held.clone(),
        };
        h.apply_result(
            self.root,
            self.policy,
            &self.inventory,
            self.index,
            self.local,
            &result,
            self.incoming,
            recheck,
        )
        .await?;
        Ok(Outcome::Ready(result))
    }
}

/// Apply populated destinations only after the caller validates every required
/// fetch. The local commit and all fetched tips must be present in this store.
pub async fn reconcile(
    history: &History,
    root: &File,
    policy: &ScanPolicy,
    local: &Save,
    incoming: &[String],
    review: Option<&Approval>,
    recheck: impl Fn() -> io::Result<()> + Send + Sync,
) -> io::Result<Outcome> {
    reconcile_many(
        history,
        root,
        policy,
        local,
        incoming,
        review.map_or(&[][..], std::slice::from_ref),
        recheck,
    )
    .await
}

pub async fn reconcile_many(
    history: &History,
    root: &File,
    policy: &ScanPolicy,
    local: &Save,
    incoming: &[String],
    reviews: &[Approval],
    recheck: impl Fn() -> io::Result<()> + Send + Sync,
) -> io::Result<Outcome> {
    recheck()?;
    if local.commit.is_empty() {
        return Err(stale());
    }
    history.require_recovered()?;
    let cycle = Cycle::start(history, root, policy, local, incoming).await?;
    cycle
        .finish(local.commit.clone(), incoming, reviews, recheck)
        .await
}

/// Initial import uses the first confirmed remote as its base. Missing local
/// paths are additions from that base, never local deletion requests.
pub async fn bootstrap(
    history: &History,
    root: &File,
    policy: &ScanPolicy,
    pending: &Save,
    incoming: &[String],
    recheck: impl Fn() -> io::Result<()> + Send + Sync,
) -> io::Result<Outcome> {
    bootstrap_many(history, root, policy, pending, incoming, &[], recheck).await
}

pub async fn bootstrap_many(
    history: &History,
    root: &File,
    policy: &ScanPolicy,
    pending: &Save,
    incoming: &[String],
    reviews: &[Approval],
    recheck: impl Fn() -> io::Result<()> + Send + Sync,
) -> io::Result<Outcome> {
    recheck()?;
    if !pending.commit.is_empty() {
        return Err(stale());
    }
    history.require_recovered()?;
    let (first, later) = incoming.split_first().ok_or_else(stale)?;
    let cycle = Cycle::start(history, root, policy, pending, incoming).await?;
    for tip in later {
        history.merge_base(first, tip).await?;
    }
    let (tree, overlap) = history.import_tree(first, &pending.tree).await?;
    if !overlap.is_empty() {
        return Ok(Outcome::Review(cycle.preview(
            ReviewKind::Import,
            overlap,
            None,
            &pending.tree,
            first,
            &tree,
        )?));
    }
    if !pending.held.is_empty() {
        history
            .changed_paths(&pending.tree, &tree, &pending.held)
            .await?;
    }
    recheck()?;
    history
        .begin_bootstrap(&cycle.inventory, pending, incoming, &tree)
        .await?;
    recheck()?;
    let start = if history.version(first).await?.0 == tree {
        first.clone()
    } else {
        let commit = history.commit_result(&tree, first, None).await?;
        recheck()?;
        commit
    };
    let outcome = cycle.finish(start, later, reviews, &recheck).await;
    match &outcome {
        Ok(Outcome::Ready(_)) => {}
        Ok(Outcome::Review(_)) => history.finish_bootstrap()?,
        Err(_) => {
            // A later binding can still intersect a held file. Retire only
            // an untouched plan so the user can correct it and start over.
            history
                .retire_unstarted_bootstrap(root, policy, incoming, recheck)
                .await?;
        }
    }
    outcome
}
