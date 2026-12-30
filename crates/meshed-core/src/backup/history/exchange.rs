//! Local object exchange has no remote, transport environment or credentials.
use super::*;

impl History {
    /// Copy exactly the objects reachable from an already checked commit.
    /// Generate a fresh pack so extra objects sent by an endpoint (or saved
    /// privately on this device) can never travel with the selected history.
    pub async fn copy_commit_to(&self, commit: &str, destination: &History) -> io::Result<()> {
        let version = self.version(commit).await?;
        let base = destination.tip().await?;
        if destination.commit_info(commit).await.is_ok() {
            return Ok(());
        }
        let mut revisions = tempfile::tempfile_in(&self.path)?;
        writeln!(revisions, "{}", oid(commit)?)?;
        // Do not store a duplicate of the entire device history on every
        // advance. An empty publication area always gets a complete graph.
        if let Some(base) = base
            && self.commit_info(&base).await.is_ok()
        {
            writeln!(revisions, "^{base}")?;
        }
        revisions.rewind()?;
        let scratch = tempfile::tempdir_in(&self.path)?;
        let name = scratch
            .path()
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(invalid)?;
        let hash = object_id(
            &self
                .run(
                    &[
                        "pack-objects",
                        "--quiet",
                        "--revs",
                        "--no-reuse-delta",
                        "--no-reuse-object",
                        "--threads=1",
                        &format!("{name}/transfer"),
                    ],
                    None,
                    Some(revisions),
                )
                .await?,
        )?;
        let file = File::open(scratch.path().join(format!("transfer-{hash}.pack")))?;
        let receipt = destination
            .run(&["index-pack", "--stdin", "--strict"], None, Some(file))
            .await?;
        if receipt != format!("pack\t{hash}\n").as_bytes()
            || destination.commit_info(commit).await? != version
        {
            return Err(invalid());
        }
        Ok(())
    }
}
