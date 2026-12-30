//! Local Git plumbing for a resolved, private Git directory. No command in
//! this adapter checks out files, invokes a remote or writes the live index.
use super::*;
use crate::{
    backup::{
        read::{self, HistoryReader, Selection},
        restore,
        scan::{ScanPolicy, scan},
    },
    sync::Resolution,
};
use std::collections::{BTreeMap, BTreeSet};

fn intersects(paths: &BTreeSet<Vec<u8>>, key: &[u8]) -> bool {
    if paths.is_empty() {
        return false;
    }
    if paths.contains(key)
        || key
            .iter()
            .enumerate()
            .any(|(i, &b)| b == b'/' && paths.contains(&key[..i]))
    {
        return true;
    }
    // Only the first key at or after "path/" can start a descendant range.
    let mut prefix = key.to_vec();
    prefix.push(b'/');
    paths
        .range::<Vec<u8>, _>(&prefix..)
        .next()
        .is_some_and(|p| p.starts_with(&prefix))
}

impl History {
    pub(crate) fn check_transaction(&self) -> io::Result<()> {
        for name in ["mesh-applying", "mesh-updating"] {
            if !fs::symlink_metadata(self.path.join(name))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(io::Error::other(
                    "pending Mesh operation requires inspection",
                ));
            }
        }
        self.check_git_markers()
    }

    pub(super) fn check_git_markers(&self) -> io::Result<()> {
        for name in [
            "MERGE_HEAD",
            "CHERRY_PICK_HEAD",
            "REVERT_HEAD",
            "REBASE_HEAD",
            "index.lock",
            "refs/heads/mesh/device.lock",
            "rebase-apply",
            "rebase-merge",
            "sequencer",
        ] {
            if !fs::symlink_metadata(self.path.join(name))
                .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            {
                return Err(io::Error::other(
                    "pending Git or Mesh operation requires inspection",
                ));
            }
        }
        Ok(())
    }

    /// Validate a reachable history against current and retained restrictions.
    pub async fn validate_input(
        &self,
        commit: &str,
        inventory: &Inventory,
        policy: &ScanPolicy,
    ) -> io::Result<()> {
        self.validate_input_with_history(commit, inventory, policy, self)
            .await
    }

    /// The quarantine holds the incoming objects. Restrictions remain in
    /// the device history, which a preview must never modify.
    pub async fn validate_input_with_history(
        &self,
        commit: &str,
        inventory: &Inventory,
        policy: &ScanPolicy,
        device: &History,
    ) -> io::Result<()> {
        let (tree, _) = self.version(commit).await?;
        let verified = HistoryReader::new(&self.path)
            .open(&Selection {
                commit: commit.to_owned(),
                tip: commit.to_owned(),
                tip_tree: tree,
            })
            .await?;
        // Simulate the full result in private storage. Current and retained
        // exclusions still apply if a rule is removed or negated.
        let mut proposed = None;
        let mut present = BTreeSet::new();
        for row in verified.files(None) {
            let (path, object) = row?;
            let leaf = path.rsplit(|b| *b == b'/').next().ok_or_else(invalid)?;
            if object.mode == 0o120000 && reserved_git_name(leaf, true) {
                return Err(invalid());
            }
            if leaf == b".gitignore" {
                if object.size > policy.byte_limit {
                    return Err(invalid());
                }
                let rules = match &proposed {
                    Some(rules) => rules,
                    None => proposed.insert(inventory.proposed_rules()?),
                };
                rules.replace(&path, Some(verified.blob(&object).await?))?;
                present.insert(path);
            }
        }
        let mut page = Vec::new();
        let retained = device.exclusions()?;
        let mut blocked = policy
            .exclusions
            .iter()
            .map(|p| read::alias_key(p))
            .collect::<BTreeSet<_>>();
        for row in inventory.entries() {
            let row = row?;
            if row.blocks_history() {
                blocked.insert(read::alias_key(&row.path));
            } else if row.reason == Reason::Include
                && row.path.rsplit(|b| *b == b'/').next() == Some(b".gitignore")
                && !present.contains(&row.path)
            {
                let rules = match &proposed {
                    Some(rules) => rules,
                    None => proposed.insert(inventory.proposed_rules()?),
                };
                rules.replace(&row.path, None)?;
            }
        }
        // A held file can be absent from every commit. A proposed rule
        // must not silently change its disposition during installation.
        if let Some(rules) = &proposed {
            for entry in inventory.entries() {
                let entry = entry?;
                if entry.reason.held() {
                    page.push(entry.path);
                    if page.len() == 512 {
                        rules.check_eligible(&page)?;
                        page.clear();
                    }
                }
            }
            if !page.is_empty() {
                rules.check_eligible(&page)?;
                page.clear();
            }
        }
        let verify = |page: &[Vec<u8>]| -> io::Result<()> {
            if !inventory.ignored_paths(page)?.is_empty() || !retained.protected(page)?.is_empty() {
                return Err(invalid());
            }
            if let Some(rules) = &proposed {
                rules.check_eligible(page)?;
            }
            Ok(())
        };
        let summary = self
            .visit_exposure(commit, |path| {
                read::validate(&path)?;
                let key = read::alias_key(&path);
                if key
                    .iter()
                    .enumerate()
                    .any(|(i, b)| *b == b'/' && blocked.contains(&key[..i]))
                    || blocked.contains(&key)
                {
                    return Err(invalid());
                }
                page.push(path);
                if page.len() == 512 {
                    verify(&page)?;
                    page.clear();
                }
                Ok(())
            })
            .await?;
        if summary.largest_blob > policy.byte_limit {
            return Err(invalid());
        }
        if !page.is_empty() {
            verify(&page)?;
        }
        Ok(())
    }

    pub(crate) async fn merge_base(&self, local: &str, incoming: &str) -> io::Result<String> {
        object_id(
            &self
                .git(&["merge-base", oid(local)?, oid(incoming)?])
                .await?,
        )
    }

    pub(crate) async fn merge(
        &self,
        local: &str,
        incoming: &str,
    ) -> io::Result<(String, Vec<Vec<u8>>)> {
        let args = [
            "-c",
            "rerere.enabled=false",
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            "-z",
            oid(local)?,
            oid(incoming)?,
        ]
        .map(OsString::from);
        let output = ProcessGitRunner::isolated()
            .run(
                &self.path,
                &args,
                TIMEOUT,
                None,
                &self.environment(),
                &self.context,
            )
            .await
            .map_err(io::Error::other)?;
        let mut fields = output
            .stdout
            .strip_suffix(&[0])
            .ok_or_else(invalid)?
            .split(|&b| b == 0);
        let tree = object_id(fields.next().ok_or_else(invalid)?)?;
        let mut conflicts = Vec::new();
        for path in fields {
            read::validate(path)?;
            conflicts.push(path.to_vec());
        }
        conflicts.sort();
        if output.status.code() != Some(i32::from(!conflicts.is_empty())) {
            return Err(invalid());
        }
        Ok((tree, conflicts))
    }

    pub(crate) async fn commit_result(
        &self,
        tree: &str,
        first: &str,
        second: Option<&str>,
    ) -> io::Result<String> {
        let mut args = vec!["commit-tree", oid(tree)?];
        let parents = match second {
            None if first == EMPTY => {
                args.extend(["-m", "Save files"]);
                String::new()
            }
            None => {
                args.extend(["-p", oid(first)?, "-m", "Save local additions"]);
                first.to_owned()
            }
            Some(id) => {
                args.extend([
                    "-p",
                    oid(first)?,
                    "-p",
                    oid(id)?,
                    "-m",
                    "Merge incoming changes",
                ]);
                format!("{first} {id}")
            }
        };
        // A later review may depend on this intermediate parent. Reuse
        // exactly the same object on replay, even across a clock tick.
        let key = format!(
            "refs/mesh/results/{tree}/{first}/{}",
            second.unwrap_or(EMPTY)
        );
        let found = self
            .git(&["for-each-ref", "--format=%(objectname)", &key])
            .await?;
        if !found.is_empty() {
            let pinned = object_id(&found)?;
            let info = self.git(&["show", "-s", "--format=%T %P", &pinned]).await?;
            if text(&info)? != format!("{tree} {parents}\n") {
                return Err(invalid());
            }
            return Ok(pinned);
        }
        let result = object_id(&self.git(&args).await?)?;
        self.git(&["update-ref", "--no-deref", &key, &result, EMPTY])
            .await?;
        Ok(result)
    }

    async fn overlay(&self, tree: &str, mut rows: File) -> io::Result<String> {
        let work = tempfile::tempdir_in(&self.path)?;
        let index = work.path().join("index");
        self.run(&["read-tree", oid(tree)?], Some(&index), None)
            .await?;
        rows.rewind()?;
        self.run(
            &["update-index", "-z", "--index-info"],
            Some(&index),
            Some(rows),
        )
        .await?;
        object_id(&self.run(&["write-tree"], Some(&index), None).await?)
    }

    pub(crate) async fn resolve(&self, tree: &str, answers: &[Resolution]) -> io::Result<String> {
        let mut rows = tempfile::tempfile_in(&self.path)?;
        for answer in answers {
            read::validate(&answer.path)?;
            if let Some(id) = &answer.blob {
                let mode = if answer.executable {
                    "100755"
                } else {
                    "100644"
                };
                write!(rows, "{mode} {}\t", oid(id)?)?;
            } else if let Some(bytes) = &answer.contents {
                let mut file = tempfile::tempfile_in(&self.path)?;
                file.write_all(bytes)?;
                file.rewind()?;
                let id = object_id(&self.run(HASH, None, Some(file)).await?)?;
                let mode = if answer.executable {
                    "100755"
                } else {
                    "100644"
                };
                write!(rows, "{mode} {id}\t")?;
            } else {
                write!(rows, "0 {EMPTY}\t")?;
            }
            rows.write_all(&answer.path)?;
            rows.write_all(&[0])?;
        }
        self.overlay(tree, rows).await
    }

    pub(crate) async fn import_tree(
        &self,
        remote: &str,
        local: &str,
    ) -> io::Result<(String, Vec<Vec<u8>>)> {
        let mut existing = BTreeMap::new();
        for row in self
            .tree_rows(&["ls-tree", "-r", "-t", "-z", oid(remote)?])
            .await?
        {
            let row = row?;
            let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
            existing.insert(read::alias_key(&row[tab + 1..]), row);
        }
        let mut overlap = Vec::new();
        let mut rows = tempfile::tempfile_in(&self.path)?;
        for row in self
            .tree_rows(&["ls-tree", "-r", "-t", "-z", oid(local)?])
            .await?
        {
            let row = row?;
            let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
            let path = &row[tab + 1..];
            let directory = row.starts_with(b"040000 tree ");
            if let Some(old) = existing.get(&read::alias_key(path)) {
                if old != &row
                    && !(directory
                        && old.starts_with(b"040000 tree ")
                        && old.splitn(2, |&b| b == b'\t').nth(1) == Some(path))
                {
                    overlap.push(path.to_vec());
                }
            } else if !directory {
                rows.write_all(&row)?;
                rows.write_all(&[0])?;
            }
        }
        if !overlap.is_empty() {
            // Include both path spellings and all descendants in the normal
            // paged review so a file/tree collision is fully inspectable.
            let roots = overlap
                .iter()
                .map(|p| read::alias_key(p))
                .collect::<BTreeSet<_>>();
            let mut paths = BTreeSet::new();
            for tree in [local, remote] {
                for row in self
                    .tree_rows(&["ls-tree", "-r", "-t", "-z", oid(tree)?])
                    .await?
                {
                    let row = row?;
                    let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
                    let name = &row[tab + 1..];
                    let key = read::alias_key(name);
                    if roots.contains(&key)
                        || key
                            .iter()
                            .enumerate()
                            .any(|(i, &b)| b == b'/' && roots.contains(&key[..i]))
                    {
                        paths.insert(name.to_vec());
                    }
                }
            }
            return Ok((local.to_owned(), paths.into_iter().collect()));
        }
        Ok((self.overlay(remote, rows).await?, overlap))
    }

    pub(crate) async fn inspect_blob(
        &self,
        tree: &str,
        path: &[u8],
    ) -> io::Result<Option<Vec<u8>>> {
        let Some((bytes, length)) = self.review_range(tree, path, 0).await? else {
            return Ok(None);
        };
        if length > 65536 {
            return Err(invalid());
        }
        Ok(Some(bytes))
    }

    /// Evaluate a page against one snapshot of retained exclusions.
    pub fn protected_review_paths(&self, paths: &[Vec<u8>]) -> io::Result<BTreeSet<Vec<u8>>> {
        for path in paths {
            read::validate(path)?;
        }
        self.exclusions()?.protected(paths)
    }

    pub fn check_review_access(&self, path: &[u8]) -> io::Result<()> {
        if !self.protected_review_paths(&[path.to_vec()])?.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
    pub async fn proposal_range(&self, id: &str, offset: u64) -> io::Result<(Vec<u8>, u64)> {
        let result = self.git(&["cat-file", "-s", oid(id)?]).await?;
        let size = text(&result)?
            .trim()
            .parse::<u64>()
            .map_err(|_| invalid())?;
        let obj = read::Object {
            id: id.to_owned(),
            size,
            mode: 0,
            link: None,
        };
        self.ranges.read(&self.path, &obj, offset).await
    }

    pub async fn review_mode(&self, tree: &str, path: &[u8]) -> io::Result<&'static str> {
        read::validate(path)?;
        let mut rows = self
            .tree_rows_at(&["ls-tree", "-z", oid(tree)?], Some(path))
            .await?;
        let Some(row) = rows.next().transpose()? else {
            return Ok("absent");
        };
        let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
        if row[tab + 1..] != *path || rows.next().is_some() {
            return Err(invalid());
        }
        match row.split(|&b| b == b' ').next() {
            Some(b"040000") => Ok("040000"),
            Some(b"100644") => Ok("100644"),
            Some(b"100755") => Ok("100755"),
            Some(b"120000") => Ok("120000"),
            _ => Err(invalid()),
        }
    }

    pub async fn review_range(
        &self,
        tree: &str,
        path: &[u8],
        offset: u64,
    ) -> io::Result<Option<(Vec<u8>, u64)>> {
        read::validate(path)?;
        let mut rows = self
            .tree_rows_at(&["ls-tree", "-r", "-z", "-l", oid(tree)?], Some(path))
            .await?;
        let Some(row) = rows.next().transpose()? else {
            return Ok(None);
        };
        let tab = row.iter().position(|&b| b == b'\t').ok_or_else(invalid)?;
        let fields = text(&row[..tab])?.split_whitespace().collect::<Vec<_>>();
        let [_, "blob", id, size] = fields.as_slice() else {
            return Err(invalid());
        };
        if row[tab + 1..] != *path {
            return Err(invalid());
        }
        let size = size.parse::<u64>().map_err(|_| invalid())?;
        let obj = read::Object {
            id: oid(id)?.to_owned(),
            size,
            mode: 0,
            link: None,
        };
        self.ranges.read(&self.path, &obj, offset).await.map(Some)
    }

    /// Store the exact reviewed bytes. Only the immutable blob name enters the decision journal.
    pub async fn stage_resolution(
        &self,
        mut source: File,
        expected: &str,
        limit: u64,
    ) -> io::Result<String> {
        use sha2::{Digest, Sha256};
        let mut file = tempfile::tempfile_in(&self.path)?;
        let mut digest = Sha256::new();
        let mut buf = vec![0; 65536];
        let mut size = 0u64;
        loop {
            let n = source.read(&mut buf)?;
            if n == 0 {
                break;
            }
            size = size
                .checked_add(n as u64)
                .filter(|n| *n <= limit)
                .ok_or_else(invalid)?;
            digest.update(&buf[..n]);
            file.write_all(&buf[..n])?;
        }
        let hash: String = digest
            .finalize()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if expected != hash {
            return Err(invalid());
        }
        file.rewind()?;
        let id = object_id(&self.run(HASH, None, Some(file)).await?)?;
        self.git(&[
            "update-ref",
            "--no-deref",
            &format!("refs/mesh/proposals/{id}"),
            &id,
        ])
        .await?;
        Ok(id)
    }

    pub async fn review_history(
        &self,
        tip: &str,
        inventory: &Inventory,
        rules: &ScanPolicy,
    ) -> io::Result<Exposure> {
        self.validate_input(tip, inventory, rules).await?;
        let mut paths = Vec::new();
        let exp = self
            .visit_exposure(tip, |path| {
                paths.push(path);
                Ok(())
            })
            .await?;
        Ok(Exposure {
            paths,
            first: exp.first,
            tip: exp.tip,
            bytes: exp.bytes,
            largest_blob: exp.largest_blob,
        })
    }

    pub(crate) async fn changed_paths(
        &self,
        before: &str,
        after: &str,
        held: &HeldList,
    ) -> io::Result<Vec<Vec<u8>>> {
        let holds = held
            .iter()
            .map(|h| Ok(read::alias_key(&h?.path)))
            .collect::<io::Result<BTreeSet<_>>>()?;
        let mut deleted = BTreeSet::new();
        let mut review = Vec::new();
        for filter in ["--diff-filter=D", "--diff-filter=d"] {
            for path in self
                .tree_rows(&[
                    "diff-tree",
                    "--no-commit-id",
                    "--no-renames",
                    "--name-only",
                    filter,
                    "-r",
                    "-z",
                    oid(before)?,
                    oid(after)?,
                ])
                .await?
            {
                let path = path?;
                read::validate(&path)?;
                let key = read::alias_key(&path);
                if intersects(&holds, &key) {
                    return Err(io::Error::other("incoming changes intersect a held file"));
                }
                if filter == "--diff-filter=D" {
                    deleted.insert(key);
                    review.push(path);
                } else if intersects(&deleted, &key) {
                    // Git reports file/directory replacements as separate
                    // deletions and additions. Pin both sides for inspection.
                    review.push(path);
                }
            }
        }
        review.sort_unstable();
        Ok(review)
    }
}

impl History {
    /// An incomplete installation is a hard barrier to another capture. The
    /// recovery directory always outlives the marker and all source changes.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn apply_result(
        &self,
        root: &File,
        policy: &ScanPolicy,
        inventory: &Inventory,
        index: Option<[u8; 32]>,
        before: &Save,
        after: &Save,
        tips: &[String],
        recheck: impl Fn() -> io::Result<()> + Send + Sync,
    ) -> io::Result<()> {
        self.check_transaction()?;
        let (effective, prepared) = self.install_scan(root, policy, inventory)?;
        let policy = &effective;
        let inventory = &prepared;
        before.held.verify(inventory)?;
        let pin = Selection {
            commit: after.commit.clone(),
            tip: after.commit.clone(),
            tip_tree: after.tree.clone(),
        };
        let mut tree = HistoryReader::new(&self.path).open(&pin).await?;
        tree.restrict(inventory, &policy.exclusions)?;
        let held = before
            .held
            .iter()
            .map(|h| Ok(h?.path))
            .collect::<io::Result<BTreeSet<_>>>()?;
        let plan = restore::preview_guarded(&tree, root, inventory, None, &held, true).await?;
        let pins = plan.pins(root)?;
        if self.candidate(root, inventory).await?.tree != before.tree
            || self.tip().await?.as_deref().unwrap_or_default() != before.commit
        {
            return Err(invalid());
        }
        recheck()?;
        let operation = tempfile::Builder::new()
            .prefix("reconcile-")
            .tempdir_in(&self.path)?
            .keep();
        let recovery = operation.join("files");
        let marker = self.path.join("mesh-applying");
        let origin = if before.commit.is_empty() {
            EMPTY
        } else {
            &before.commit
        };
        self.verify_index(index)?;
        let evidence = serde_json::to_vec(&transaction::Install {
            origin: origin.to_owned(),
            previous: before.tree.clone(),
            commit: after.commit.clone(),
            tree: after.tree.clone(),
            inputs: tips.to_vec(),
            observations: self.install_observations(tips).await?,
            plan: plan.clone(),
            pins: pins.clone(),
            index,
            held: before.held.pin()?,
            limit: policy.byte_limit,
            exclusions: policy.exclusions.clone(),
        })?;
        restore::write_new_private_file(&operation.join("intent"), &evidence)?;
        use std::os::unix::ffi::OsStrExt;
        restore::write_new_private_file(
            &marker,
            operation.file_name().ok_or_else(invalid)?.as_bytes(),
        )?;
        if before.commit.is_empty() {
            self.finish_bootstrap()?;
        }
        restore::apply_guarded(
            &tree,
            root,
            inventory,
            &plan,
            &recovery,
            || {
                recheck()?;
                self.check_git_markers()?;
                self.verify_index(index)
            },
            |progress| {
                restore::write_new_private_file(
                    &operation.join(format!("{}-{}", progress.index, progress.phase)),
                    b"",
                )
            },
            &pins,
        )
        .await?;
        let final_scan = scan(root, policy)?;
        inventory.check_restore_capture(&final_scan)?;
        let actual = self.candidate(root, &final_scan).await?;
        if actual.tree != after.tree || actual.held.pin()? != before.held.pin()? {
            return Err(invalid());
        }
        plan.verify_result(root, &recovery)?;
        recheck()?;
        self.check_git_markers()?;
        self.advance(root, origin, &after.commit, &after.tree, index, || {
            before.held.verify_live(root, policy)
        })
        .await?;
        if self.tip().await?.as_ref() != Some(&after.commit) {
            return Err(invalid());
        }
        plan.verify_result(root, &recovery)?;
        recheck()?;
        before.held.verify_live(root, policy)?;
        restore::write_new_private_file(&operation.join("complete"), b"")?;
        fs::remove_file(marker)?;
        File::open(&self.path)?.sync_all()
    }
}
