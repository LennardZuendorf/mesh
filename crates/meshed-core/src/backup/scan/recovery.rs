//! Local-only recovery evidence. Keep the last effective ignore rules and
//! excluded names even if the source disappears. Never archive ignored files.
use super::*;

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

impl Inventory {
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
        let mut hash = PolicyHash(Sha256::new());
        self.write_recovery_policy(&mut hash)?;
        Ok(hash.0.finalize().into())
    }

    /// For history filtering only. Reconstruct in empty private storage,
    /// without reading the original path or trusting any stored Git config.
    pub fn read_recovery_policy(mut input: impl Read) -> io::Result<Self> {
        let scratch = tempfile::Builder::new()
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir()?;
        let root = Stamp::of(&File::open(scratch.path())?)?;
        let mut data = NamedTempFile::new_in(scratch.path())?;
        let mut ignore_case = None;
        let mut rules = false;
        let mut excluded = 0;
        loop {
            let mut size = [0; 2];
            input.read_exact(&mut size)?;
            let len = u16::from_le_bytes(size) as usize;
            if len == usize::from(CASE_HEADER) && ignore_case.is_none() && !rules && excluded == 0 {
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
            let mut path = vec![0; len];
            input.read_exact(&mut path)?;
            let mut flags = [0];
            input.read_exact(&mut flags)?;
            if !(1..=3).contains(&flags[0]) {
                return Err(invalid());
            }
            let rule = flags[0] & 2 != 0;
            validate_policy_path(&path, rule)?;
            if rule {
                if !rules {
                    Self::init_rules(scratch.path(), ignore_case)?;
                    rules = true;
                }
                let mut count = [0; 8];
                input.read_exact(&mut count)?;
                let n = u64::from_le_bytes(count);
                let target = scratch.path().join(OsStr::from_bytes(&path));
                fs::create_dir_all(target.parent().ok_or_else(invalid)?)?;
                let mut out = File::create_new(target)?;
                if n > MAX_RULE_BYTES || io::copy(&mut input.by_ref().take(n), &mut out)? != n {
                    return Err(invalid());
                }
            }
            // Preserve ordinary .gitignore rows too, so the complete policy
            // can be hashed offline. Repository rules are emitted separately.
            let blocked = flags[0] & 1 != 0;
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
        }
        if input.read(&mut [0])? != 0 {
            return Err(invalid());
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
