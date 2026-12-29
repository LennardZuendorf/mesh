//! An unborn branch has no ref or index that can identify its approved base.
//! Keep the preconditions until the install or index journal takes over.
use super::*;
use crate::backup::restore;
use sha2::{Digest, Sha256};

#[derive(Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Bootstrap {
    root: (u64, u64),
    working: String,
    entries: [u8; 32],
    held: [u8; 32],
    index: Option<[u8; 32]>,
    observations: Option<Observations>,
    inputs: Vec<String>,
    base: Option<String>,
    tree: String,
}

impl History {
    pub(crate) fn require_recovered(&self) -> io::Result<()> {
        if transaction::digest(&self.path.join("mesh-bootstrap"))?.is_some() {
            return Err(invalid());
        }
        Ok(())
    }

    async fn bootstrap_evidence(
        &self,
        inventory: &Inventory,
        pending: &Save,
        inputs: &[String],
        tree: &str,
        updating_root: bool,
    ) -> io::Result<Bootstrap> {
        if !pending.commit.is_empty()
            || self.observations.as_ref().is_some_and(Vec::is_empty)
            || (updating_root && !inputs.is_empty())
            || (!updating_root && self.tip().await?.is_some())
        {
            return Err(invalid());
        }
        let mut entries = Sha256::new();
        entries.update(inventory.history_policy_digest()?);
        for row in inventory.entries() {
            entries.update(serde_json::to_vec(&row?)?);
        }
        Ok(Bootstrap {
            root: inventory.source_identity(),
            working: pending.tree.clone(),
            entries: entries.finalize().into(),
            held: pending.held.pin()?,
            // The update journal checks the installed index and ref against
            // both postconditions. Its checked prior index was absent.
            index: if updating_root {
                None
            } else {
                self.checked_index(None).await?
            },
            observations: self.install_observations(inputs).await?,
            inputs: inputs.to_vec(),
            base: inputs.first().cloned(),
            tree: tree.into(),
        })
    }

    pub(crate) async fn begin_bootstrap(
        &self,
        inventory: &Inventory,
        pending: &Save,
        inputs: &[String],
        tree: &str,
    ) -> io::Result<()> {
        let intent = self
            .bootstrap_evidence(inventory, pending, inputs, tree, false)
            .await?;
        restore::write_new_private_file(
            &self.path.join("mesh-bootstrap"),
            &serde_json::to_vec(&intent)?,
        )
    }

    pub(crate) fn finish_bootstrap(&self) -> io::Result<()> {
        fs::remove_file(self.path.join("mesh-bootstrap"))?;
        File::open(&self.path)?.sync_all()
    }

    pub(crate) async fn retire_unstarted_bootstrap(
        &self,
        root: &File,
        policy: &crate::backup::scan::ScanPolicy,
        incoming: &[String],
        recheck: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        // Once installation takes over, only normal restart recovery may
        // advance or retire it. Check the original branch, index and files
        // against the same evidence as an interrupted bootstrap.
        if transaction::digest(&self.path.join("mesh-bootstrap"))?.is_none() {
            return Ok(());
        }
        recheck()?;
        self.check_transaction()?;
        let inventory = crate::backup::scan::scan(root, policy)?;
        let pending = self.candidate(root, &inventory).await?;
        self.recover_bootstrap(&inventory, &pending, incoming, false, || {
            recheck()?;
            self.check_transaction()
        })
        .await
    }

    /// Working files cannot have moved while this marker is active. For an
    /// empty root the index and ref may already be in their update journal.
    pub(super) async fn recover_bootstrap(
        &self,
        inventory: &Inventory,
        pending: &Save,
        incoming: &[String],
        updating_root: bool,
        recheck: impl Fn() -> io::Result<()>,
    ) -> io::Result<()> {
        let file = File::open(self.path.join("mesh-bootstrap"))?;
        let saved: Bootstrap = serde_json::from_reader(BufReader::new(file))?;
        let tree = match &saved.base {
            Some(base) => {
                let (tree, overlap) = self.import_tree(base, &pending.tree).await?;
                if !overlap.is_empty() {
                    return Err(invalid());
                }
                tree
            }
            None => pending.tree.clone(),
        };
        if saved
            != self
                .bootstrap_evidence(inventory, pending, incoming, &tree, updating_root)
                .await?
        {
            return Err(invalid());
        }
        recheck()?;
        if !updating_root {
            self.finish_bootstrap()?;
        }
        Ok(())
    }
}
