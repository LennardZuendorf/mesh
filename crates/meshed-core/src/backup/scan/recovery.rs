//! Local-only recovery evidence. Keep the last effective ignore rules and
//! excluded names even if the source disappears. Never archive ignored files.
use super::*;
use sha2::{Digest, Sha256};

struct PolicyHash(Sha256);
impl Write for PolicyHash {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.update(data);
        Ok(data.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

// A reserved length before the first row pins a repository's case policy.
// Plain folders and legacy records keep Git's original scratch default.
const CASE_HEADER: u16 = u16::MAX;

fn validate_policy_path(path: &[u8], rule: bool) -> io::Result<()> {
    validate_relative(path)?;
    if !rule || path == INFO.as_bytes() || path == CONFIGURED.as_bytes() || path == b".gitignore" {
        return Ok(());
    }
    // At depth 128 the scanner still reads .gitignore. Validate the directory
    // separately so this private rule does not raise the restore depth limit.
    super::super::read::validate(path.strip_suffix(b"/.gitignore").ok_or_else(invalid)?)
}

/// The copied Git rules still apply to names that were absent at scan time.
/// Keep their private directory without keeping the inventory spool open.
pub(in crate::backup) struct RetainedRules(TempDir);

impl RetainedRules {
    pub(in crate::backup) fn ignored_paths(
        &self,
        paths: &[Vec<u8>],
    ) -> io::Result<BTreeSet<Vec<u8>>> {
        for path in paths {
            validate_relative(path)?;
        }
        Inventory::ignored_at(self.0.path(), paths)
    }
}

#[cfg(test)]
thread_local! {
    static REBUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Inventory {
    #[cfg(test)]
    pub(in crate::backup) fn policy_rebuilds() -> usize {
        REBUILDS.get()
    }

    pub fn source_identity(&self) -> (u64, u64) {
        (self.root.dev, self.root.ino)
    }

    /// Each row has a little-endian path length, literal path and flags.
    /// A rule is followed by its byte count and raw contents. Zero terminates.
    pub fn write_recovery_policy(&self, mut out: impl Write) -> io::Result<()> {
        if let Some(ignore_case) = self.ignore_case {
            out.write_all(&CASE_HEADER.to_le_bytes())?;
            out.write_all(&[u8::from(ignore_case)])?;
        }
        let mut emit = |path: &[u8], excluded: bool, rule: bool| -> io::Result<()> {
            validate_policy_path(path, rule)?;
            let len = u16::try_from(path.len()).map_err(|_| invalid())?;
            out.write_all(&len.to_le_bytes())?;
            out.write_all(path)?;
            out.write_all(&[u8::from(excluded) | (u8::from(rule) << 1)])?;
            if rule {
                let mut file = File::open(self.scratch.path().join(OsStr::from_bytes(path)))?;
                let size = file.metadata()?.len();
                out.write_all(&size.to_le_bytes())?;
                if size > MAX_RULE_BYTES || io::copy(&mut file, &mut out)? != size {
                    return Err(invalid());
                }
            }
            Ok(())
        };
        for rule in [INFO, CONFIGURED] {
            if self.scratch.path().join(rule).try_exists()? {
                emit(rule.as_bytes(), false, true)?;
            }
        }
        for item in self.entries() {
            let item = item?;
            let rule = item.path.rsplit(|c| *c == b'/').next() == Some(b".gitignore");
            if rule || item.blocks_history() {
                emit(&item.path, item.blocks_history(), rule)?;
            }
        }
        out.write_all(&0u16.to_le_bytes())
    }

    /// Bind history cursors to rule contents even if the only affected
    /// paths disappeared before the selected version was saved.
    pub(crate) fn history_policy_digest(&self) -> io::Result<[u8; 32]> {
        let mut hash = PolicyHash(Sha256::new());
        self.write_recovery_policy(&mut hash)?;
        Ok(hash.0.finalize().into())
    }

    // Parse once without creating files. A separate digest of rule bytes,
    // paths and case policy identifies which Git matchers to reconstruct.
    pub(in crate::backup) fn retained_rules(
        mut input: impl Read + Seek,
        expected: &str,
        seen: &mut BTreeSet<[u8; 32]>,
        mut observe: impl FnMut(Vec<u8>, bool),
    ) -> io::Result<Option<RetainedRules>> {
        struct Checked<R>(R, Sha256);
        impl<R: Read> Read for Checked<R> {
            fn read(&mut self, data: &mut [u8]) -> io::Result<usize> {
                let n = self.0.read(data)?;
                self.1.update(&data[..n]);
                Ok(n)
            }
        }
        let mut checked = Checked(&mut input, Sha256::new());
        let mut key = PolicyHash(Sha256::new());
        let (case, rules) = Self::visit_policy(&mut checked, |path, blocked, size, bytes| {
            if let Some(n) = size {
                key.0.update((path.len() as u16).to_le_bytes());
                key.0.update(&path);
                key.0.update(n.to_le_bytes());
                if io::copy(bytes, &mut key)? != n {
                    return Err(invalid());
                }
            }
            observe(path, blocked);
            Ok(())
        })?;
        let verified: [u8; 32] = checked.1.finalize().into();
        if verified
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
            != expected
        {
            return Err(invalid());
        }
        key.0.update([case.map_or(2, u8::from)]);
        if !rules || !seen.insert(key.0.finalize().into()) {
            return Ok(None);
        }
        input.rewind()?;
        let saved = Self::read_recovery_policy(input)?;
        if saved.history_policy_digest()? != verified {
            return Err(invalid());
        }
        Ok(Some(RetainedRules(saved.scratch)))
    }

    fn visit_policy(
        mut input: impl Read,
        mut visit: impl FnMut(Vec<u8>, bool, Option<u64>, &mut dyn Read) -> io::Result<()>,
    ) -> io::Result<(Option<bool>, bool)> {
        let mut ignore_case = None;
        let mut rules = false;

        let mut first = true;
        loop {
            let mut size = [0; 2];
            input.read_exact(&mut size)?;
            let len = u16::from_le_bytes(size) as usize;
            if len == usize::from(CASE_HEADER) && ignore_case.is_none() && !rules && first {
                let mut value = [0];
                input.read_exact(&mut value)?;
                ignore_case = Some(match value[0] {
                    0 => false,
                    1 => true,
                    _ => return Err(invalid()),
                });
                continue;
            }
            if len == 0 {
                break;
            }
            if len > 4096 {
                return Err(invalid());
            }
            first = false;
            let mut path = vec![0; len];
            input.read_exact(&mut path)?;
            let mut flags = [0];
            input.read_exact(&mut flags)?;
            if !(1..=3).contains(&flags[0]) {
                return Err(invalid());
            }
            let rule = flags[0] & 2 != 0;
            validate_policy_path(&path, rule)?;
            let count = if rule {
                rules = true;
                let mut count = [0; 8];
                input.read_exact(&mut count)?;
                let n = u64::from_le_bytes(count);
                if n > MAX_RULE_BYTES {
                    return Err(invalid());
                }
                Some(n)
            } else {
                None
            };
            let mut bytes = input.by_ref().take(count.unwrap_or_default());
            visit(path, flags[0] & 1 != 0, count, &mut bytes)?;
            if bytes.limit() != 0 {
                return Err(invalid());
            }
        }
        if input.read(&mut [0])? != 0 {
            return Err(invalid());
        }
        Ok((ignore_case, rules))
    }

    /// For history filtering only. Reconstruct in empty private storage,
    /// without reading the original path or trusting any stored Git config.
    pub fn read_recovery_policy(input: impl Read) -> io::Result<Self> {
        #[cfg(test)]
        REBUILDS.set(REBUILDS.get() + 1);
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let root = Stamp::of(&File::open(scratch.path())?)?;
        let mut data = NamedTempFile::new_in(scratch.path())?;
        let mut excluded = 0;
        let (ignore_case, rules) = Self::visit_policy(input, |path, blocked, size, bytes| {
            if let Some(n) = size {
                let target = scratch.path().join(OsStr::from_bytes(&path));
                fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
                let mut out = File::create_new(target)?;
                if io::copy(bytes, &mut out)? != n {
                    return Err(invalid());
                }
            }
            // Preserve ordinary .gitignore rows too, so the complete policy
            // can be hashed offline. Repository rules are emitted separately.
            if blocked || (path != INFO.as_bytes() && path != CONFIGURED.as_bytes()) {
                let entry = Entry {
                    path,
                    mode: 0,
                    size: 0,
                    stamp: None,
                    entered: false,
                    parents: vec![],
                    reason: if blocked {
                        Reason::Excluded
                    } else {
                        Reason::Include
                    },
                };
                serde_json::to_writer(&mut data, &entry)?;
                data.write_all(b"\n")?;
                excluded += u64::from(blocked);
            }
            Ok(())
        })?;
        if rules {
            Self::init_rules(scratch.path(), ignore_case)?;
        }
        Ok(Self {
            root,
            data,
            scratch,
            common: None,
            ignore_case,
            rules,
            excluded,
        })
    }
}
