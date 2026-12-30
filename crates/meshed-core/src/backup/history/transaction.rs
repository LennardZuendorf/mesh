//! Guarded publication of a prepared index and its corresponding branch.
//! The caller holds source and writer exclusion. An interruption leaves
//! immutable evidence and blocks capture until its postconditions are proved.
use super::*;
use crate::backup::{
    restore::{self, Pins, RestorePlan},
    scan::{ScanPolicy, scan},
};
use sha2::{Digest, Sha256};
use std::os::unix::fs::OpenOptionsExt;

type Fingerprint = [u8; 32];

pub(super) fn digest(path: &Path) -> io::Result<Option<Fingerprint>> {
    let mut f = match fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = f.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 || meta.uid() != unsafe { libc::geteuid() } {
        return Err(invalid());
    }
    let mut hash = Sha256::new();
    let mut buf = vec![0u8; 16384];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    Ok(Some(hash.finalize().into()))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    root: (u64, u64),
    before: String,
    after: String,
    tree: String,
    prior: Option<Fingerprint>,
    intended: Fingerprint,
    stage: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Install {
    pub origin: String,
    pub previous: String,
    pub commit: String,
    pub tree: String,
    pub inputs: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observations: Option<Observations>,
    pub plan: RestorePlan,
    pub pins: Pins,
    pub index: Option<Fingerprint>,
    pub held: [u8; 32],
    pub limit: u64,
    pub exclusions: Vec<Vec<u8>>,
}

impl History {
    pub(crate) fn verify_index(&self, expected: Option<Fingerprint>) -> io::Result<()> {
        if digest(&self.path.join("index"))? != expected {
            return Err(invalid());
        }
        Ok(())
    }

    pub(crate) async fn checked_index(
        &self,
        commit: Option<&str>,
    ) -> io::Result<Option<Fingerprint>> {
        let file = self.path.join("index");
        let index = digest(&file)?;
        if index.is_some() != commit.is_some() {
            return Err(invalid());
        }
        if index.is_some() {
            let expected = oid(commit.ok_or_else(invalid)?)?;
            // Work on a copy: even write-tree can refresh an index cache.
            let tmp = tempfile::tempdir_in(&self.path)?;
            let scratch = tmp.path().join("index");
            fs::copy(&file, &scratch)?;
            if digest(&scratch)? != index {
                return Err(invalid());
            }
            let actual = object_id(&self.run(&["write-tree"], Some(&scratch), None).await?)?;
            if self.commit_info(expected).await?.0 != actual {
                return Err(invalid());
            }
        }
        self.verify_index(index)?;
        Ok(index)
    }

    /// Only the confirmed #41 backup-to-sync transition may initialize an
    /// absent index for an existing branch. Pin the reviewed tip, never the
    /// working files. The caller holds the runner and source exclusions.
    pub async fn initialize_backup_index(
        &self,
        reviewed: Option<&str>,
        recheck: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<()> {
        self.check_transaction()?;
        self.require_recovered()?;
        if self.tip().await?.as_deref() != reviewed {
            return Err(invalid());
        }
        let index = self.path.join("index");
        if let Some(tip) = reviewed
            && digest(&index)?.is_none()
        {
            let tree = self.commit_info(oid(tip)?).await?.0;
            let scratch = tempfile::tempdir_in(&self.path)?;
            let next = scratch.path().join("next");
            self.run(&["read-tree", &tree], Some(&next), None).await?;
            if object_id(&self.run(&["write-tree"], Some(&next), None).await?)? != tree {
                return Err(invalid());
            }
            File::open(&next)?.sync_all()?;
            let private = File::open(scratch.path())?;
            let live = File::open(&self.path)?;
            if self.tip().await?.as_deref() != reviewed {
                return Err(invalid());
            }
            recheck()?;
            self.check_transaction()?;
            self.require_recovered()?;
            // No replacement. A retry after this rename validates the existing index.
            restore::transfer(&private, c"next", &live, c"index", false)?;
            live.sync_all()?;
        }
        self.checked_index(reviewed).await?;
        if self.tip().await?.as_deref() != reviewed {
            return Err(invalid());
        }
        recheck()
    }

    pub(super) async fn advance(
        &self,
        root: &File,
        before: &str,
        after: &str,
        tree: &str,
        prior: Option<Fingerprint>,
        verify: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<()> {
        self.check_git_markers()?;
        if self.tip().await?.as_deref().unwrap_or(EMPTY) != before
            || digest(&self.path.join("index"))? != prior
        {
            return Err(invalid());
        }
        let scratch = tempfile::Builder::new()
            .prefix("index-")
            .tempdir_in(&self.path)?;
        let file = scratch.path().join("next");
        self.run(&["read-tree", oid(tree)?], Some(&file), None)
            .await?;
        File::open(&file)?.sync_all()?;
        File::open(scratch.path())?.sync_all()?;
        let root = root.metadata()?;
        let update = Update {
            root: (root.dev(), root.ino()),
            before: before.into(),
            after: after.into(),
            tree: tree.into(),
            prior,
            intended: digest(&file)?.ok_or_else(invalid)?,
            stage: scratch
                .path()
                .file_name()
                .and_then(|s| s.to_str())
                .ok_or_else(invalid)?
                .into(),
        };
        let _dir = scratch.keep();
        restore::write_new_private_file(
            &self.path.join("mesh-updating"),
            &serde_json::to_vec(&update)?,
        )?;
        self.finish_update(&update, verify).await
    }

    async fn finish_update(
        &self,
        update: &Update,
        verify: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<()> {
        self.check_git_markers()?;
        let old = &update.before;
        let new = oid(&update.after)?;
        if !update.stage.starts_with("index-")
            || update.stage.contains('/')
            || self.version(new).await?.0 != update.tree
        {
            return Err(invalid());
        }
        let head = self.tip().await?.unwrap_or_else(|| EMPTY.to_owned());
        if head != *old && head != new {
            return Err(invalid());
        }
        let index = self.path.join("index");
        let scratch = self.path.join(&update.stage);
        if scratch.canonicalize()? != scratch {
            return Err(invalid());
        }
        let private = File::open(&scratch)?;
        let live = File::open(&self.path)?;
        verify()?;
        let current = digest(&index)?;
        if current != Some(update.intended) {
            if head != *old || digest(&scratch.join("next"))? != Some(update.intended) {
                return Err(invalid());
            }
            if current.is_some() {
                if current != update.prior {
                    return Err(invalid());
                }
                restore::transfer(&live, c"index", &private, c"previous", false)?;
            }
            if digest(&scratch.join("previous"))? != update.prior {
                return Err(invalid());
            }
            restore::transfer(&private, c"next", &live, c"index", false)?;
        }
        if digest(&index)? != Some(update.intended) {
            return Err(invalid());
        }
        if head != new {
            verify()?;
            self.git(&["update-ref", "--no-deref", DEVICE_REF, new, old])
                .await?;
        }
        if self.tip().await?.as_deref() != Some(new) || digest(&index)? != Some(update.intended) {
            return Err(invalid());
        }
        if old == EMPTY && digest(&self.path.join("mesh-bootstrap"))?.is_some() {
            self.finish_bootstrap()?;
        }
        fs::remove_file(self.path.join("mesh-updating"))?;
        live.sync_all()?;

        // The journal is durably retired. Only discard this transaction's
        // pinned files. An unchanged index can leave "next" in place.
        let opened = private.metadata()?;
        let current = scratch.symlink_metadata()?;
        if (opened.dev(), opened.ino()) != (current.dev(), current.ino()) {
            return Err(invalid());
        }
        for (name, expected) in [("previous", update.prior), ("next", Some(update.intended))] {
            let path = scratch.join(name);
            if let Some(actual) = digest(&path)? {
                if Some(actual) != expected {
                    return Err(invalid());
                }
                fs::remove_file(path)?;
            }
        }
        fs::remove_dir(scratch)?;
        live.sync_all()
    }

    /// Bind one cycle to all enabled destinations in configured order, including
    /// absent branches. The caller supplies stable identities from its transport.
    pub fn with_observations(&self, rows: Vec<(String, Option<String>)>) -> io::Result<Self> {
        let mut ids = std::collections::BTreeSet::new();
        for (id, tip) in &rows {
            if id.is_empty() || !ids.insert(id) {
                return Err(invalid());
            }
            if let Some(tip) = tip {
                oid(tip)?;
            }
        }
        Ok(Self {
            path: self.path.clone(),
            context: OperationContext {
                operation_id: self.context.operation_id.clone(),
                cancellation: self.context.cancellation.clone(),
            },
            ranges: self.ranges.clone(),
            observations: Some(rows),
        })
    }

    /// Reopen only the parents the user actually inspected. A previously
    /// absent ref may now exist, but is queued for the next reconciliation.
    pub async fn retain_observations(
        &self,
        original: Vec<(String, Option<String>)>,
    ) -> io::Result<Self> {
        let current = self.observations.as_ref().ok_or_else(invalid)?;
        if original.len() != current.len() {
            return Err(invalid());
        }
        for ((key, old), (id, new)) in original.iter().zip(current) {
            if key != id {
                return Err(invalid());
            }
            if let Some(old) = old {
                let latest = new.as_ref().ok_or_else(invalid)?;
                if old != latest && self.merge_base(old, latest).await? != *old {
                    return Err(invalid());
                }
            }
        }
        self.with_observations(original)
    }

    pub(super) async fn install_observations(
        &self,
        inputs: &[String],
    ) -> io::Result<Option<Observations>> {
        if let Some(rows) = &self.observations {
            self.check_parents(rows, inputs).await?;
        }
        Ok(self.observations.clone())
    }

    // A retained review can authorize an older parent. Keep both that
    // installation input and the fetched tip so neither can be rewound.
    async fn check_parents(&self, rows: &Observations, inputs: &[String]) -> io::Result<()> {
        let mut parents = inputs.iter();
        for tip in rows.iter().filter_map(|(_, tip)| tip.as_ref()) {
            let parent = parents.next().ok_or_else(invalid)?;
            if tip != parent && self.merge_base(parent, tip).await? != *parent {
                return Err(invalid());
            }
        }
        if parents.next().is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    async fn verify_advance(
        &self,
        pinned: &str,
        latest: &str,
        inventory: &Inventory,
        policy: &ScanPolicy,
    ) -> io::Result<()> {
        if pinned != latest {
            self.validate_input(latest, inventory, policy).await?;
            if self.merge_base(pinned, latest).await? != pinned {
                return Err(invalid());
            }
        }
        Ok(())
    }

    async fn verify_install_inputs(
        &self,
        intent: &Install,
        incoming: &[String],
        inventory: &Inventory,
        policy: &ScanPolicy,
    ) -> io::Result<()> {
        if let Some(current) = &self.observations
            && current.iter().filter_map(|(_, t)| t.as_ref()).ne(incoming)
        {
            return Err(invalid());
        }
        let Some(saved) = &intent.observations else {
            // Old journals have no evidence for an additional destination.
            if intent.inputs.len() != incoming.len() {
                return Err(invalid());
            }
            for (pinned, latest) in intent.inputs.iter().zip(incoming) {
                self.verify_advance(pinned, latest, inventory, policy)
                    .await?;
            }
            return Ok(());
        };
        let current = self.observations.as_ref().ok_or_else(invalid)?;
        if current.len() != saved.len() {
            return Err(invalid());
        }
        self.check_parents(saved, &intent.inputs).await?;
        for ((id, pinned), (now, latest)) in saved.iter().zip(current) {
            if id != now {
                return Err(invalid());
            }
            match (pinned, latest) {
                (Some(parent), Some(tip)) => {
                    self.verify_advance(parent, tip, inventory, policy).await?;
                }
                (Some(_), None) => return Err(invalid()),
                (None, None) => {}
                (None, Some(tip)) => {
                    // Only prove relatedness. A new copy has no authority
                    // to change the edits or parents of this installation.
                    self.validate_input(tip, inventory, policy).await?;
                    self.merge_base(&intent.commit, tip).await?;
                }
            }
        }
        Ok(())
    }

    /// Resume a proven sequence of prepared, displaced and installed edits.
    /// No new merge is computed. A wholly untouched plan can be replanned.
    /// Ambiguous states retain the marker and all recovery files.
    pub async fn recover_sync(
        &self,
        root: &File,
        policy: &ScanPolicy,
        incoming: &[String],
        recheck: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<()> {
        let marker = self.path.join("mesh-applying");
        let updating = self.path.join("mesh-updating");
        let bootstrap = digest(&self.path.join("mesh-bootstrap"))?.is_some();
        if !bootstrap && digest(&marker)?.is_none() && digest(&updating)?.is_none() {
            return Ok(());
        }
        recheck()?;
        self.check().await?;
        self.check_git_markers()?;
        let scanned = scan(root, policy)?;
        if bootstrap {
            // Compare against the original scan, before installation folds
            // ignored entries into the retained exclusions.
            let pending = self.candidate(root, &scanned).await?;
            let updating_root = digest(&updating)?.is_some();
            if updating_root && digest(&marker)?.is_some() {
                return Err(invalid());
            }
            self.recover_bootstrap(&scanned, &pending, incoming, updating_root, &recheck)
                .await?;
            if !updating_root && digest(&marker)?.is_none() {
                return Ok(());
            }
        }
        let (effective, inventory) = self.install_scan(root, policy, &scanned)?;
        let policy = &effective;
        let mut actual = self.candidate(root, &inventory).await?;
        let install = if digest(&marker)?.is_some() {
            let name = fs::read_to_string(&marker)?;
            if !name.starts_with("reconcile-") || name.contains('/') {
                return Err(invalid());
            }
            let folder = self.path.join(name);
            if folder.canonicalize()? != folder {
                return Err(invalid());
            }
            let intent: Install =
                serde_json::from_reader(BufReader::new(File::open(folder.join("intent"))?))?;
            if actual.held.pin()? != intent.held
                || policy.byte_limit != intent.limit
                || policy.exclusions != intent.exclusions
            {
                return Err(invalid());
            }
            self.verify_install_inputs(&intent, incoming, &inventory, policy)
                .await?;
            self.validate_input(&intent.commit, &inventory, policy)
                .await?;
            let prior = self.tip().await?.unwrap_or_else(|| EMPTY.to_owned());
            if actual.tree == intent.previous
                && prior == intent.origin
                && digest(&updating)?.is_none()
                && digest(&self.path.join("index"))? == intent.index
                && digest(&folder.join("0-prepared"))?.is_none()
            {
                if intent.plan.pins(root)? != intent.pins {
                    return Err(invalid());
                }
                recheck()?;
                fs::remove_file(marker)?;
                return File::open(&self.path)?.sync_all();
            }
            if self.version(&intent.commit).await?.0 != intent.tree
                || (prior != intent.origin && prior != intent.commit)
            {
                return Err(invalid());
            }
            // Only the original branch/index pair can resume working-file
            // changes. Index publication starts after the last installation.
            let index_started = digest(&updating)?.is_some() || prior != intent.origin;
            if index_started && actual.tree != intent.tree {
                return Err(invalid());
            }
            if !index_started && digest(&self.path.join("index"))? != intent.index {
                return Err(invalid());
            }
            if actual.tree != intent.tree {
                // Refuse drift outside the reviewed edit set before touching
                // any path. Per-edit recovery separately checks both inodes.
                for path in self
                    .tree_rows(&[
                        "diff-tree",
                        "--no-commit-id",
                        "--no-renames",
                        "--name-only",
                        "-r",
                        "-z",
                        oid(&intent.previous)?,
                        oid(&actual.tree)?,
                    ])
                    .await?
                {
                    let path = path?;
                    if !intent.plan.includes_change(&path) {
                        return Err(invalid());
                    }
                }
            }
            intent.plan.resume_install(
                root,
                &inventory,
                &intent.pins,
                &folder.join("files"),
                index_started,
                || {
                    recheck()?;
                    self.check_git_markers()?;
                    if !index_started && digest(&self.path.join("index"))? != intent.index {
                        return Err(invalid());
                    }
                    Ok(())
                },
            )?;
            let installed = scan(root, policy)?;
            inventory.check_restore_capture(&installed)?;
            actual = self.candidate(root, &installed).await?;
            if actual.tree != intent.tree || actual.held.pin()? != intent.held {
                return Err(invalid());
            }
            intent.plan.verify_result(root, &folder.join("files"))?;
            Some(intent)
        } else {
            None
        };
        if digest(&updating)?.is_some() {
            let update: Update = serde_json::from_reader(File::open(&updating)?)?;
            if (bootstrap && (update.before != EMPTY || update.prior.is_some()))
                || inventory.source_identity() != update.root
                || actual.tree != update.tree
                || install
                    .as_ref()
                    .is_some_and(|i| i.origin != update.before || i.commit != update.after)
            {
                return Err(invalid());
            }
            recheck()?;
            self.finish_update(&update, || actual.held.verify_live(root, policy))
                .await?;
        }
        if let Some(intent) = install {
            let current = self.tip().await?.unwrap_or_else(|| EMPTY.to_owned());
            if current == intent.origin {
                recheck()?;
                self.advance(
                    root,
                    &intent.origin,
                    &intent.commit,
                    &intent.tree,
                    intent.index,
                    || actual.held.verify_live(root, policy),
                )
                .await?;
            } else if current != intent.commit
                || self.checked_index(Some(&current)).await?.is_none()
            {
                return Err(invalid());
            }
            recheck()?;
            actual.held.verify_live(root, policy)?;
            fs::remove_file(marker)?;
            File::open(&self.path)?.sync_all()?;
        }
        Ok(())
    }
}
