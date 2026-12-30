//! Retain approved restrictions independently of mutable .gitignore files.
//! Each immutable policy is addressed by its content. A subsequent scan may
//! add exclusions, but cannot withdraw a previously observed restriction.
use super::*;
use crate::backup::{
    read::{alias_key, within},
    scan::{RetainedRules, ScanPolicy},
};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;

/// A reviewed exception applies to one literal name, never a directory,
/// wildcard, alias or a later match of the same rule.
#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Approved {
    revision: u64,
    authorization: [u8; 32],
    released: BTreeSet<Vec<u8>>,
}

pub struct ExclusionPreview {
    pub previous: [u8; 32],
    pub paths: Vec<Vec<u8>>,
    pub rule_files: BTreeSet<Vec<u8>>,
}

pub(in crate::backup) struct Exclusions {
    rules: Vec<RetainedRules>,
    rule_files: BTreeSet<Vec<u8>>,
    stamps: BTreeSet<String>,
    approved: Approved,
    paths: BTreeSet<Vec<u8>>,
}

impl Exclusions {
    pub(in crate::backup) fn protected(&self, names: &[Vec<u8>]) -> io::Result<BTreeSet<Vec<u8>>> {
        let mut protected = BTreeSet::new();
        if !self.paths.is_empty() {
            for name in names {
                let key = alias_key(name);
                if self.paths.contains(&key)
                    || key
                        .iter()
                        .enumerate()
                        .any(|(i, b)| *b == b'/' && self.paths.contains(&key[..i]))
                {
                    protected.insert(name.clone());
                }
            }
        }
        for previous in &self.rules {
            protected.extend(previous.ignored_paths(names)?);
        }
        protected.retain(|p| !self.approved.released.contains(p));
        Ok(protected)
    }

    fn digest(&self) -> io::Result<[u8; 32]> {
        Ok(Sha256::digest(serde_json::to_vec(&(&self.stamps, &self.approved))?).into())
    }
}

fn private_directory(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_dir()
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
        || path.canonicalize()? != path
    {
        return Err(invalid());
    }
    Ok(())
}

fn read_policy(path: &Path) -> io::Result<Inventory> {
    Inventory::read_recovery_policy(policy_file(path)?)
}

fn policy_file(path: &Path) -> io::Result<BufReader<File>> {
    let meta = fs::symlink_metadata(path)?;
    if !meta.is_file()
        || meta.nlink() != 1
        || meta.mode() & 0o077 != 0
        || meta.uid() != unsafe { libc::geteuid() }
    {
        return Err(invalid());
    }
    Ok(BufReader::new(File::open(path)?))
}

impl History {
    pub fn rules_digest(inventory: &Inventory) -> io::Result<[u8; 32]> {
        inventory.history_policy_digest()
    }

    fn policy_stage(&self, id: &str) -> io::Result<PathBuf> {
        let mut name = self.path.file_name().ok_or_else(invalid)?.to_os_string();
        name.push(format!(".rules-{id}"));
        Ok(self.path.with_file_name(name))
    }

    /// Keep the reviewed rule bytes outside the operation log. Until publication
    /// this immutable snapshot has no effect, even if admission is interrupted.
    pub fn stage_rules(&self, inventory: &Inventory) -> io::Result<()> {
        let parent = self.path.parent().ok_or_else(invalid)?;
        private_directory(parent)?;
        let staged = self.policy_stage(&stamp(inventory)?)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        inventory.write_recovery_policy(&mut file)?;
        file.as_file().sync_all()?;
        match file.persist_noclobber(&staged) {
            Ok(_) => File::open(parent)?.sync_all(),
            Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {
                if read_policy(&staged)?.history_policy_digest()?
                    != inventory.history_policy_digest()?
                {
                    return Err(invalid());
                }
                Ok(())
            }
            Err(e) => Err(e.error),
        }
    }

    /// Protect newly enrolled sources even before the first watcher scan.
    /// On recovery accept only the reviewed snapshot or its installed copy.
    pub fn activate_rules(&self, digest: [u8; 32], policy: &mut ScanPolicy) -> io::Result<()> {
        private_directory(&self.path)?;
        let id = digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        let stage = self.policy_stage(&id)?;
        let saved = match read_policy(&stage) {
            Ok(snapshot) => snapshot,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                let dir = self.path.join("mesh-rules");
                private_directory(&dir)?;
                if read_policy(&dir.join(id))?.history_policy_digest()? != digest {
                    return Err(invalid());
                }
                return Ok(());
            }
            Err(e) => return Err(e),
        };
        if saved.history_policy_digest()? != digest {
            return Err(invalid());
        }
        self.retain_exclusions(&saved, policy)?;
        fs::remove_file(&stage)?;
        File::open(self.path.parent().ok_or_else(invalid)?)?.sync_all()
    }

    fn approved_exclusions(&self) -> io::Result<Approved> {
        let path = self.path.join("mesh-policy.json");
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Approved::default()),
            result => result?,
        };
        if !meta.is_file()
            || meta.nlink() != 1
            || meta.mode() & 0o077 != 0
            || meta.uid() != unsafe { libc::geteuid() }
        {
            return Err(invalid());
        }
        let policy: Approved = serde_json::from_reader(BufReader::new(File::open(path)?))?;
        if policy.revision == 0 {
            return Err(invalid());
        }
        for path in &policy.released {
            crate::backup::read::validate(path)?;
        }
        Ok(policy)
    }

    fn store_approved(&self, policy: &Approved) -> io::Result<()> {
        private_directory(&self.path)?;
        let mut tmp = tempfile::NamedTempFile::new_in(&self.path)?;
        serde_json::to_writer(&mut tmp, policy)?;
        tmp.as_file().sync_all()?;
        tmp.persist(self.path.join("mesh-policy.json"))
            .map_err(|e| e.error)?;
        File::open(&self.path)?.sync_all()
    }

    /// Show only live eligible files. Keep every other historical restriction,
    /// including rules whose other matches have not yet been created.
    pub fn preview_exclusions(&self, inventory: &Inventory) -> io::Result<ExclusionPreview> {
        self.check_transaction()?;
        let retained = self.exclusions()?;
        let mut paths = Vec::new();
        let mut rule_files = retained.rule_files.clone();
        for row in inventory.entries() {
            let row = row?;
            if row.path.rsplit(|&b| b == b'/').next() == Some(b".gitignore") {
                rule_files.insert(row.path);
            }
        }
        let mut entries = inventory.entries();
        loop {
            let page = entries.by_ref().take(512).collect::<io::Result<Vec<_>>>()?;
            let names = page
                .iter()
                .filter(|e| e.reason == Reason::Include)
                .map(|e| e.path.clone())
                .collect::<Vec<_>>();
            paths.extend(retained.protected(&names)?);
            if page.len() < 512 {
                break;
            }
        }
        paths.sort();
        Ok(ExclusionPreview {
            previous: retained.digest()?,
            paths,
            rule_files,
        })
    }

    /// Apply only the durable plan already revalidated under runner and
    /// source leases. A replay cannot restore subsequently revoked exceptions.
    pub fn replace_exclusions(
        &self,
        revision: u64,
        previous: [u8; 32],
        paths: &[Vec<u8>],
    ) -> io::Result<()> {
        self.check_transaction()?;
        let retained = self.exclusions()?;
        let authorization = Sha256::digest(serde_json::to_vec(&(previous, paths))?).into();
        if retained.approved.revision == revision
            && retained.approved.authorization == authorization
        {
            return Ok(());
        }
        if revision <= retained.approved.revision
            || retained.digest()? != previous
            || !paths.windows(2).all(|p| p[0] < p[1])
            || retained.protected(paths)?.len() != paths.len()
        {
            return Err(invalid());
        }
        let mut released = retained.approved.released;
        for path in paths {
            crate::backup::read::validate(path)?;
            released.insert(path.clone());
        }
        self.store_approved(&Approved {
            revision,
            authorization,
            released,
        })
    }

    fn withdraw_restricted(&self, inventory: &Inventory, policy: &ScanPolicy) -> io::Result<()> {
        let mut approved = self.approved_exclusions()?;
        if approved.released.is_empty() {
            return Ok(());
        }
        let count = approved.released.len();
        let names = approved.released.iter().cloned().collect::<Vec<_>>();
        let ignored = inventory.ignored_paths(&names)?;
        let mut blocked = policy
            .exclusions
            .iter()
            .map(|p| alias_key(p))
            .collect::<BTreeSet<_>>();
        for entry in inventory.entries() {
            let e = entry?;
            if e.blocks_history() {
                blocked.insert(alias_key(&e.path));
            }
        }
        approved.released.retain(|name| {
            let key = alias_key(name);
            !ignored.contains(name)
                && !blocked.contains(&key)
                && !key
                    .iter()
                    .enumerate()
                    .any(|(i, b)| *b == b'/' && blocked.contains(&key[..i]))
        });
        if approved.released.len() != count {
            self.store_approved(&approved)?;
        }
        Ok(())
    }

    pub(in crate::backup) fn exclusions(&self) -> io::Result<Exclusions> {
        let mut retained = Exclusions {
            rules: Vec::new(),
            rule_files: BTreeSet::new(),
            stamps: BTreeSet::new(),
            approved: self.approved_exclusions()?,
            paths: BTreeSet::new(),
        };
        let dir = self.path.join("mesh-rules");
        match private_directory(&dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(retained),
            result => result?,
        }
        let mut seen_rules = BTreeSet::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let stamp = entry.file_name().into_string().map_err(|_| invalid())?;
            let rules = Inventory::retained_rules(
                policy_file(&path)?,
                &stamp,
                &mut seen_rules,
                |path, blocked| {
                    if blocked {
                        retained.paths.insert(alias_key(&path));
                    }
                    if path.rsplit(|&b| b == b'/').next() == Some(b".gitignore") {
                        retained.rule_files.insert(path);
                    }
                },
            )?;
            retained.stamps.insert(stamp);
            if let Some(rules) = rules {
                retained.rules.push(rules);
            }
        }
        Ok(retained)
    }

    /// Guarded sync may remove a rule only once the old protection is
    /// durable. Represent its live matches as explicit exclusions for both
    /// the in-place planner and the post-installation candidate.
    pub(super) fn install_scan(
        &self,
        root: &File,
        policy: &ScanPolicy,
        inventory: &Inventory,
    ) -> io::Result<(ScanPolicy, Inventory)> {
        let mut effective = policy.clone();
        self.retain_exclusions(inventory, &mut effective)?;
        for entry in inventory.entries() {
            let row = entry?;
            if row.reason == Reason::Ignored && row.blocks_history() {
                effective.exclusions.push(row.path);
            }
        }
        effective.exclusions.sort();
        effective.exclusions.dedup();
        let checked = crate::backup::scan::scan(root, &effective)?;
        inventory.recheck(root)?;
        Ok((effective, checked))
    }

    /// The caller re-scans if the returned policy excludes additional files.
    /// Record the initial inventory before a transport wait or incoming edit.
    pub fn retain_exclusions(
        &self,
        inventory: &Inventory,
        policy: &mut ScanPolicy,
    ) -> io::Result<bool> {
        private_directory(&self.path)?;
        self.withdraw_restricted(inventory, policy)?;
        let dir = self.path.join("mesh-rules");
        match fs::DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => File::open(&self.path)?.sync_all()?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => private_directory(&dir)?,
            Err(e) => return Err(e),
        }
        let destination = dir.join(stamp(inventory)?);
        if !destination.try_exists()? {
            let mut tmp = tempfile::NamedTempFile::new_in(&self.path)?;
            inventory.write_recovery_policy(&mut tmp)?;
            tmp.as_file().sync_all()?;
            tmp.persist_noclobber(destination).map_err(|e| e.error)?;
            File::open(&dir)?.sync_all()?;
        }
        let retained = self.exclusions()?;
        let initial = policy.exclusions.len();
        let mut entries = inventory.entries();
        loop {
            let page = entries.by_ref().take(512).collect::<io::Result<Vec<_>>>()?;
            let names = page
                .iter()
                .filter(|e| !e.reason.excluded() && e.reason != Reason::Directory)
                .map(|e| e.path.clone())
                .collect::<Vec<_>>();
            if !names.is_empty() {
                for name in retained.protected(&names)? {
                    if !policy.exclusions.iter().any(|p| within(&name, Some(p))) {
                        policy.exclusions.push(name);
                    }
                }
            }
            if page.len() < 512 {
                break;
            }
        }
        Ok(policy.exclusions.len() != initial)
    }
}
fn stamp(inventory: &Inventory) -> io::Result<String> {
    Ok(inventory
        .history_policy_digest()?
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

#[cfg(test)]
#[tokio::test]
async fn retained_names_share_a_rule_set_without_losing_approval_evidence() {
    use crate::backup::scan::scan;
    let temp = tempfile::tempdir().unwrap();
    let dir = temp.path().canonicalize().unwrap();
    let history = History::new(dir.join("history"));
    history.init().await.unwrap();
    let work = dir.join("work");
    fs::create_dir(&work).unwrap();
    let root = File::open(&work).unwrap();
    fs::write(work.join(".gitignore"), "*.private\n!public.private\n").unwrap();
    for i in 0..10 {
        let path = work.join(format!("{i}.private"));
        fs::write(&path, "ignored").unwrap();
        let mut policy = ScanPolicy::default();
        history
            .retain_exclusions(&scan(&root, &policy).unwrap(), &mut policy)
            .unwrap();
        fs::remove_file(path).unwrap();
    }
    fs::write(work.join(".gitignore"), "*.other\n").unwrap();
    let mut policy = ScanPolicy::default();
    history
        .retain_exclusions(&scan(&root, &policy).unwrap(), &mut policy)
        .unwrap();
    let before = Inventory::policy_rebuilds();
    let retained = history.exclusions().unwrap();
    assert_eq!(Inventory::policy_rebuilds() - before, 2);
    assert_eq!(retained.stamps.len(), 11);
    assert_eq!(retained.rules.len(), 2);
    for i in 0..10 {
        assert!(
            retained
                .paths
                .contains(&alias_key(format!("{i}.private").as_bytes()))
        );
    }
    let names = ["new.private", "new.other", "public.private"].map(|s| s.as_bytes().to_vec());
    assert_eq!(
        retained.protected(&names).unwrap(),
        BTreeSet::from([names[0].clone(), names[1].clone()])
    );
}
