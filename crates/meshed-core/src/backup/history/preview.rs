//! Describe the incoming side of each branch in a disposable object store.
use super::*;
use crate::backup::read;
use std::collections::BTreeSet;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum IncomingChange {
    Add,
    Edit,
    Delete,
    Overlap,
}

impl History {
    /// An initial import keeps local-only files. Subsequent branches use
    /// shared ancestry so a local addition never appears as a remote deletion.
    pub async fn visit_incoming(
        &self,
        base: Option<&str>,
        local: &Save,
        tip: &str,
        mut visit: impl FnMut(Vec<u8>, IncomingChange) -> io::Result<()>,
    ) -> io::Result<()> {
        let (tree, _) = self.version(tip).await?;
        let (before, overlaps) = if let Some(base) = base {
            (self.merge_base(base, tip).await?, BTreeSet::new())
        } else {
            let (_, paths) = self.import_tree(tip, &local.tree).await?;
            (local.tree.clone(), paths.into_iter().collect())
        };
        self.changed_paths(&before, &tree, &local.held).await?;
        for (filter, kind) in [
            ("--diff-filter=A", IncomingChange::Add),
            ("--diff-filter=MT", IncomingChange::Edit),
            ("--diff-filter=D", IncomingChange::Delete),
        ] {
            if base.is_none() && kind == IncomingChange::Delete {
                continue;
            }
            for path in self
                .tree_rows(&[
                    "diff-tree",
                    "--no-commit-id",
                    "--no-renames",
                    "--name-only",
                    filter,
                    "-r",
                    "-z",
                    &before,
                    &tree,
                ])
                .await?
            {
                let path = path?;
                read::validate(&path)?;
                if !overlaps.contains(&path) {
                    visit(path, kind)?;
                }
            }
        }
        for path in overlaps {
            read::validate(&path)?;
            visit(path, IncomingChange::Overlap)?;
        }
        Ok(())
    }
}
