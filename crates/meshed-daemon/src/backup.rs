//! Private source identity. Never send these pins to clients.
use crate::{
    provider::{validate_location, validate_profile},
    registry::{Registry, RegistryError, absolute_clean, safe_id, text},
};
use meshed_core::backup::{history::Save, scan::Inventory};
use meshed_protocol::{
    RelativePath, RootId,
    backup::{Account, MAX_PAGE_BYTES, Role, Source, SourceMode},
};
use serde::{Deserialize, Serialize};
use std::{collections::HashSet, path::Path};

/// Every binding owns separate storage, with one well-known device branch.
pub(crate) const REMOTE_DEVICE_REF: &str = "refs/heads/mesh-device";

pub(crate) fn valid_ssh_branch(
    p: &meshed_protocol::backup::Profile,
    b: &meshed_protocol::backup::Binding,
) -> bool {
    use meshed_protocol::backup::{GitIdentity, GithubAuthority, Grant, Transport};
    matches!(
        &p.transport,
        Transport::Isolated {
            grant: Grant {
                git: GitIdentity::Ssh { .. },
                api: Some(GithubAuthority::App { .. }),
                ..
            }
        }
    ) && meshed_core::targets::validate_target_fields(
        &b.binding_id.0,
        &b.location.url,
        &b.device_ref,
    )
    .is_ok()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRecord {
    pub source: Source,
    pub dev: u64,
    pub ino: u64,
    pub common_dir: Option<String>,
}

impl std::ops::Deref for SourceRecord {
    type Target = Source;
    fn deref(&self) -> &Source {
        &self.source
    }
}

/// Compare the same repository across common HTTP(S), SSH and scp spellings.
pub fn storage_key(url: &str) -> String {
    let url = url.trim_end_matches('/');
    if url.starts_with('/') {
        return url.to_owned();
    }
    let url = url.to_ascii_lowercase();
    // A colon separates the path only in scp syntax. In a URL it can
    // belong to the user information or the port, never the path separator.
    let (scheme, rest, separator) = match url.split_once("://") {
        Some((scheme @ ("http" | "https" | "ssh" | "git+ssh" | "ssh+git" | "git"), rest)) => {
            (scheme, rest, '/')
        }
        _ => ("ssh", url.as_str(), ':'),
    };
    let (authority, path) = rest.split_once(separator).unwrap_or((rest, ""));
    // Decode URI escapes once. Git treats scp paths as literal arguments.
    let decoded = if separator == '/' {
        percent_encoding::percent_decode_str(path).decode_utf8_lossy()
    } else {
        std::borrow::Cow::Borrowed(path)
    };
    let mut parts = Vec::new();
    for part in decoded.split('/') {
        match part {
            "" | "." => (),
            ".." => {
                parts.pop();
            }
            _ => parts.push(part),
        }
    }
    let path = parts.join("/").to_ascii_lowercase();
    let path = path.strip_suffix(".git").unwrap_or(&path);
    let raw_host = authority.rsplit('@').next().unwrap_or_default();
    let normalized = percent_encoding::percent_decode_str(raw_host)
        .decode_utf8_lossy()
        .to_ascii_lowercase();
    let mut host = normalized.as_str();
    if let Some((hostname, port)) = host.rsplit_once(':')
        && let Ok(port) = port.parse::<u16>()
    {
        if !matches!(
            (scheme, port),
            ("http", 80) | ("https", 443) | ("ssh" | "git+ssh" | "ssh+git", 22)
        ) {
            return format!(
                "{scheme}://{}:{port}/{path}",
                hostname.trim_end_matches('.')
            );
        }
        host = hostname;
    }
    format!("{}/{path}", host.trim_end_matches('.'))
}

impl Registry {
    pub fn upgrade_v2(&self) -> Result<Self, RegistryError> {
        use sha2::{Digest, Sha256};
        self.check()?;
        if self.version != 2 {
            return Err(RegistryError::Invalid);
        }
        let mut next = self.clone();
        next.version = 3;
        let bytes = serde_json::to_vec(self).map_err(|_| RegistryError::Invalid)?;
        next.v2_sha256 = Some(Sha256::digest(bytes).into());
        Ok(next)
    }

    pub fn check_backups(&self) -> Result<(), RegistryError> {
        if self.version == 2
            && self.profiles.is_empty()
            && self.sources.is_empty()
            && self.bindings.is_empty()
            && self.v2_sha256.is_none()
        {
            return Ok(());
        }
        if self.version != 3 || self.v2_sha256.is_none() {
            return Err(RegistryError::Invalid);
        }
        if self.repositories.len() + self.sources.len() > 32 || self.bindings.len() > 32 * 32 {
            return Err(RegistryError::Capacity);
        }
        let mut ids = HashSet::new();
        let mut locations = HashSet::new();
        let mut roots = Vec::new();
        let mut common = HashSet::new();
        for (id, repo) in &self.repositories {
            ids.insert(id);
            roots.push(Path::new(&repo.source));
            common.insert(&repo.common_dir);
            for target in &repo.targets {
                ids.insert(&target.id);
                locations.insert(storage_key(&target.url));
            }
        }
        for (id, p) in &self.profiles {
            if !safe_id(id)
                || id != &p.profile_id.0
                || !ids.insert(id)
                || p.revision.0 == 0
                || !text(&p.label, 256)
                || p.byte_limit == 0
                || validate_profile(p).is_err()
            {
                return Err(RegistryError::Invalid);
            }
        }
        let mut identities = HashSet::new();
        for (id, s) in &self.sources {
            let path = Path::new(&s.path);
            if !safe_id(id)
                || id != &s.source_id.0
                || !ids.insert(id)
                || !text(&s.label, 256)
                || !absolute_clean(&s.path)
                || (s.mode == SourceMode::Sync && s.common_dir.is_some())
                || s.ino == 0
                || !identities.insert((s.dev, s.ino))
                || roots
                    .iter()
                    .any(|r| r.starts_with(path) || path.starts_with(r))
                || s.common_dir
                    .as_ref()
                    .is_some_and(|c| !absolute_clean(c) || !common.insert(c))
                || s.exclusions.iter().any(|path| path.decode().is_err())
            {
                return Err(RegistryError::Invalid);
            }
            roots.push(path);
            let mut primary = 0;
            let mut count = 0;
            for b in self
                .bindings
                .values()
                .filter(|b| b.source_id == s.source_id)
            {
                primary += usize::from(b.role == Role::Primary);
                count += 1;
            }
            if count > 32 {
                return Err(RegistryError::Capacity);
            }
            if primary != 1 {
                return Err(RegistryError::Invalid);
            }
        }
        let mut remote_ids = HashSet::new();
        for (id, b) in &self.bindings {
            let p = self
                .profiles
                .get(&b.profile_id.0)
                .ok_or(RegistryError::Invalid)?;
            if !safe_id(id)
                || id != &b.binding_id.0
                || !ids.insert(id)
                || (b.device_ref != REMOTE_DEVICE_REF
                    && !((b.device_ref == "refs/heads/main" || valid_ssh_branch(p, b))
                        && self
                            .sources
                            .get(&b.source_id.0)
                            .is_some_and(|s| s.mode == SourceMode::Sync)))
                || b.revision.0 == 0
                || !self.sources.contains_key(&b.source_id.0)
                || b.profile_revision != p.revision
                || p.owner != b.owner
                || validate_location(p, &b.location).is_err()
                || !locations.insert(storage_key(&b.location.url))
                || (b.location.url.starts_with('/')
                    && roots.iter().any(|root| {
                        let target = Path::new(&b.location.url);
                        target.starts_with(root) || root.starts_with(target)
                    }))
                || meshed_core::targets::validate_target_fields(id, &b.location.url, &b.device_ref)
                    .is_err()
                || b.remote_id.is_some_and(|rid| {
                    rid == 0 || !remote_ids.insert((p.host.to_ascii_lowercase(), rid))
                })
                || (matches!(p.account, Account::Generic { .. }) && !b.access.reviewed)
                || (matches!(p.account, Account::Github { .. }) && !b.access.private)
            {
                return Err(RegistryError::Invalid);
            }
        }
        Ok(())
    }
}

use meshed_protocol::backup::BackupError;
use std::{
    fs::{File, OpenOptions},
    io::{BufRead, BufReader, BufWriter, Read, Seek, SeekFrom, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

pub fn random_id() -> Result<String, BackupError> {
    let mut bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .map_err(|_| BackupError::Io)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

const MAX_RECORD_BYTES: usize = 8 * 1024 * 1024;

/// Private operation markers are exchanged within a daemon-owned directory.
/// Only a missing entry means no prior attempt. Corrupt evidence must stop work.
pub fn read_record<T: serde::de::DeserializeOwned>(path: &Path) -> Result<Option<T>, BackupError> {
    let Some(f) = open_record(path)? else {
        return Ok(None);
    };
    let bytes = meshed_core::config::read_bounded(f, MAX_RECORD_BYTES)
        .map_err(|_| BackupError::Capacity)?;
    let v: meshed_protocol::StrictValue =
        serde_json::from_slice(&bytes).map_err(|_| BackupError::Invalid)?;
    serde_json::from_value(v.0)
        .map(Some)
        .map_err(|_| BackupError::Invalid)
}

fn open_record(path: &Path) -> Result<Option<File>, BackupError> {
    let f = match OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(BackupError::Io),
    };
    let m = f.metadata().map_err(|_| BackupError::Io)?;
    if !m.is_file()
        || m.nlink() != 1
        || m.mode() & 0o077 != 0
        || m.uid() != unsafe { libc::geteuid() }
    {
        return Err(BackupError::UnsafePath);
    }
    Ok(Some(f))
}

pub fn write_record<T: Serialize>(path: &Path, record: &T) -> Result<(), BackupError> {
    let parent = path.parent().ok_or(BackupError::UnsafePath)?;
    let bytes = serde_json::to_vec(record).map_err(|_| BackupError::Invalid)?;
    if bytes.len() > MAX_RECORD_BYTES {
        return Err(BackupError::Capacity);
    }
    let dir = File::open(parent).map_err(|_| BackupError::Io)?;
    let meta = dir.metadata().map_err(|_| BackupError::Io)?;
    if !meta.is_dir()
        || meta.uid() != unsafe { libc::geteuid() }
        || meta.mode() & 0o077 != 0
        || parent.canonicalize().ok().as_deref() != Some(parent)
    {
        return Err(BackupError::UnsafePath);
    }
    let tmp = parent.join(format!(".mesh-{}.tmp", random_id()?));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|_| BackupError::Io)?;
    f.write_all(&bytes)
        .and_then(|_| f.sync_all())
        .and_then(|_| std::fs::rename(tmp, path))
        .and_then(|_| dir.sync_all())
        .map_err(|_| BackupError::Io)
}

/// Only this compact record is polled and passed to delivery. Older saves
/// carry inline held paths until the next successful reconciliation.
#[derive(Debug, Serialize, Deserialize)]
pub struct SaveSummary {
    #[serde(flatten)]
    pub save: Save,
    #[serde(default, rename = "held_count")]
    pub held: usize,
    pub excluded: Option<u64>,
    #[serde(default)]
    pub snapshot: String,
    #[serde(default)]
    slot: bool,
    #[serde(default)]
    detail_bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    policy_digest: Option<[u8; 32]>,
}

pub fn read_save(state: &Path, id: &RootId) -> Result<Option<SaveSummary>, BackupError> {
    if !safe_id(&id.0) {
        return Err(BackupError::Invalid);
    }
    let Some(mut summary) = read_record::<SaveSummary>(&state.join(format!("save-{}.json", id.0)))?
    else {
        return Ok(None);
    };
    if summary.snapshot.is_empty() && summary.excluded.is_none() {
        summary.held = summary.save.held.len();
    } else if summary.snapshot.len() != 32
        || !summary.snapshot.bytes().all(|b| b.is_ascii_hexdigit())
        || !summary.save.held.is_empty()
        || summary.excluded.is_none()
        || (summary.detail_bytes == 0) != (summary.held == 0 && summary.excluded == Some(0))
    {
        return Err(BackupError::Invalid);
    }
    Ok(Some(summary))
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Issue {
    pub(crate) path: RelativePath,
    pub(crate) reason: String,
    pub(crate) held: bool,
}

struct PolicyStream<T>(T, sha2::Sha256);

impl<T: Read> Read for PolicyStream<T> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.0.read(buf)?;
        sha2::Digest::update(&mut self.1, &buf[..n]);
        Ok(n)
    }
}

impl<T: Write> Write for PolicyStream<T> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        let n = self.0.write(buf)?;
        sha2::Digest::update(&mut self.1, &buf[..n]);
        Ok(n)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl SaveSummary {
    fn policy_path(&self, state: &Path, id: &RootId) -> std::path::PathBuf {
        state.join(format!("policy-{}-{}", id.0, u8::from(self.slot)))
    }

    fn policy_hash(&self, id: &RootId, identity: (u64, u64)) -> sha2::Sha256 {
        use sha2::Digest;
        sha2::Sha256::new_with_prefix(
            serde_json::to_vec(&(
                id,
                identity,
                &self.snapshot,
                &self.save.commit,
                &self.save.tree,
            ))
            .expect("source and save identifiers serialize"),
        )
    }

    pub(crate) fn recovery_inventory(
        &self,
        state: &Path,
        source: &SourceRecord,
    ) -> Result<Inventory, BackupError> {
        use sha2::Digest;
        let expected = self.policy_digest.ok_or(BackupError::Unverified)?;
        let file = open_record(&self.policy_path(state, &source.source_id))?
            .ok_or(BackupError::Unverified)?;
        let mut reader = PolicyStream(
            BufReader::new(file),
            self.policy_hash(&source.source_id, (source.dev, source.ino)),
        );
        let inventory =
            Inventory::read_recovery_policy(&mut reader).map_err(|_| BackupError::Unverified)?;
        if <[u8; 32]>::from(reader.1.finalize()) != expected
            || Some(inventory.excluded()) != self.excluded
        {
            return Err(BackupError::Unverified);
        }
        Ok(inventory)
    }

    fn detail_path(&self, state: &Path, id: &RootId) -> std::path::PathBuf {
        state.join(format!("issues-{}-{}.jsonl", id.0, u8::from(self.slot)))
    }

    pub(crate) fn issues(
        &self,
        state: &Path,
        id: &RootId,
        revision: u64,
        cursor: Option<&str>,
    ) -> Result<serde_json::Value, BackupError> {
        if self.snapshot.is_empty() {
            return Err(BackupError::Unavailable);
        }
        let prefix = format!("{revision}-{}-", self.snapshot);
        let mut offset = match cursor {
            None => 0,
            Some(c) => c
                .strip_prefix(&prefix)
                .and_then(|n| n.parse::<u64>().ok())
                .filter(|&n| n > 0 && n < self.detail_bytes)
                .ok_or(BackupError::Stale)?,
        };
        let mut entries = Vec::<Issue>::new();
        if self.detail_bytes > 0 {
            let mut file = open_record(&self.detail_path(state, id))?.ok_or(BackupError::Stale)?;
            if file.metadata().map_err(|_| BackupError::Io)?.len() != self.detail_bytes {
                return Err(BackupError::Stale);
            }
            if offset > 0 {
                let mut separator = [0];
                file.seek(SeekFrom::Start(offset - 1))
                    .and_then(|_| file.read_exact(&mut separator))
                    .map_err(|_| BackupError::Io)?;
                if separator[0] != b'\n' {
                    return Err(BackupError::Stale);
                }
            }
            // Each newline is replaced by at most one comma. Reserve the
            // remaining space for the source, version and continuation.
            let mut reader = BufReader::new(file).take((MAX_PAGE_BYTES - 1024) as u64);
            let mut line = Vec::new();
            while entries.len() < 100 && offset < self.detail_bytes {
                line.clear();
                reader
                    .read_until(b'\n', &mut line)
                    .map_err(|_| BackupError::Io)?;
                if !line.ends_with(b"\n") {
                    if entries.is_empty() {
                        return Err(BackupError::Invalid);
                    }
                    break;
                }
                entries.push(serde_json::from_slice(&line).map_err(|_| BackupError::Invalid)?);
                offset += line.len() as u64;
            }
        }
        let next = (offset < self.detail_bytes).then(|| format!("{prefix}{offset}"));
        let page = serde_json::json!({
            "source":id, "location":"local", "revision":revision, "snapshot":self.snapshot,
            "version":{"commit":self.save.commit, "time":self.save.time, "tree":self.save.tree},
            "result":{"held":self.held, "excluded":self.excluded, "entries":entries, "next":next}
        });
        if serde_json::to_vec(&page)
            .map_err(|_| BackupError::Invalid)?
            .len()
            > MAX_PAGE_BYTES
        {
            return Err(BackupError::Capacity);
        }
        Ok(page)
    }
}

/// Under runner exclusion write the inactive slot first. A crash can leave
/// one unused file, never an old summary pointing at new detail rows.
pub(crate) fn write_save(
    state: &Path,
    id: &RootId,
    save: &Save,
    inventory: &Inventory,
) -> Result<SaveSummary, BackupError> {
    let previous = read_save(state, id)?;
    let mut summary = SaveSummary {
        save: Save {
            commit: save.commit.clone(),
            tree: save.tree.clone(),
            time: save.time,
            changed: save.changed,
            held: Default::default(),
        },
        held: save.held.len(),
        excluded: Some(inventory.excluded()),
        snapshot: random_id()?,
        slot: !previous.as_ref().is_some_and(|s| s.slot),
        detail_bytes: 0,
        policy_digest: None,
    };
    // Alternate private slots so a crash cannot replace the last published
    // policy. The summary is the single publication point for all evidence.
    {
        use sha2::Digest;
        let tmp = tempfile::NamedTempFile::new_in(state).map_err(|_| BackupError::Io)?;
        summary.policy_digest = Some({
            let mut policy = PolicyStream(
                BufWriter::new(tmp.as_file()),
                summary.policy_hash(id, inventory.source_identity()),
            );
            inventory
                .write_recovery_policy(&mut policy)
                .and_then(|_| policy.flush())
                .map_err(|_| BackupError::Io)?;
            policy.1.finalize().into()
        });
        tmp.as_file().sync_all().map_err(|_| BackupError::Io)?;
        tmp.persist(summary.policy_path(state, id))
            .map_err(|_| BackupError::Io)?;
        File::open(state)
            .and_then(|d| d.sync_all())
            .map_err(|_| BackupError::Io)?;
    }
    if !save.held.is_empty() || inventory.excluded() > 0 {
        let tmp = tempfile::NamedTempFile::new_in(state).map_err(|_| BackupError::Io)?;
        let mut out = BufWriter::new(tmp.as_file());
        let mut emit = |path: &[u8], reason: &str, held| {
            serde_json::to_writer(
                &mut out,
                &Issue {
                    path: RelativePath::from_bytes(path),
                    reason: reason.into(),
                    held,
                },
            )
            .map_err(|_| BackupError::Io)?;
            out.write_all(b"\n").map_err(|_| BackupError::Io)
        };
        // Include holds discovered only while reading supposedly stable files.
        for item in save.held.iter() {
            let item = item.map_err(|_| BackupError::Io)?;
            emit(&item.path, &item.reason, true)?;
        }
        if inventory.excluded() > 0 {
            for entry in inventory.entries() {
                let entry = entry.map_err(|_| BackupError::Io)?;
                if entry.reason.excluded() {
                    emit(&entry.path, entry.reason.as_str(), false)?;
                }
            }
        }
        out.flush().map_err(|_| BackupError::Io)?;
        drop(out);
        tmp.as_file().sync_all().map_err(|_| BackupError::Io)?;
        summary.detail_bytes = tmp.as_file().metadata().map_err(|_| BackupError::Io)?.len();
        tmp.persist(summary.detail_path(state, id))
            .map_err(|_| BackupError::Io)?;
        File::open(state)
            .and_then(|d| d.sync_all())
            .map_err(|_| BackupError::Io)?;
    }
    write_record(&state.join(format!("save-{}.json", id.0)), &summary)?;
    if let Some(old) = &previous
        && old.policy_digest.is_some()
    {
        let _ = std::fs::remove_file(old.policy_path(state, id));
    }
    if let Some(old) = previous
        && old.detail_bytes > 0
    {
        let _ = std::fs::remove_file(old.detail_path(state, id));
    }
    Ok(summary)
}
