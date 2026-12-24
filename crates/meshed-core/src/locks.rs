use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
pub type LockError = io::Error;
static NEXT: AtomicU64 = AtomicU64::new(0);
pub struct LockGuard {
    path: PathBuf,
    file: File,
    dev: u64,
    ino: u64,
    token: String,
}
impl LockGuard {
    pub fn owns_path(&self, path: &Path) -> bool {
        if self.path != path {
            return false;
        }
        let Ok(metadata) = fs::symlink_metadata(path) else {
            return false;
        };
        if !metadata.file_type().is_file()
            || metadata.dev() != self.dev
            || metadata.ino() != self.ino
        {
            return false;
        }
        let Ok(mut file) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(path)
        else {
            return false;
        };
        if !file
            .metadata()
            .is_ok_and(|m| m.dev() == self.dev && m.ino() == self.ino)
        {
            return false;
        }
        let mut contents = String::new();
        file.read_to_string(&mut contents).is_ok()
            && serde_json::from_str::<serde_json::Value>(&contents)
                .ok()
                .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_owned))
                .as_deref()
                == Some(&self.token)
    }
}
impl Drop for LockGuard {
    fn drop(&mut self) {
        let Ok(meta) = fs::symlink_metadata(&self.path) else {
            return;
        };
        if !meta.file_type().is_file() || meta.dev() != self.dev || meta.ino() != self.ino {
            return;
        }
        let Ok(mut f) = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&self.path)
        else {
            return;
        };
        let Ok(m) = f.metadata() else { return };
        if m.dev() != self.dev || m.ino() != self.ino {
            return;
        }
        let mut text = String::new();
        if f.read_to_string(&mut text).is_ok()
            && serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .and_then(|v| v.get("token").and_then(|t| t.as_str()).map(str::to_owned))
                .as_deref()
                == Some(&self.token)
        {
            // Pathname rechecks do not provide filesystem compare-and-swap against external writers.
            if fs::symlink_metadata(&self.path).is_ok_and(|m| {
                m.file_type().is_file() && m.dev() == self.dev && m.ino() == self.ino
            }) {
                let _ = fs::remove_file(&self.path);
            }
        }
        let _ = &self.file;
    }
}
pub fn acquire_lock(path: &Path) -> Result<Option<LockGuard>, LockError> {
    let mut file = match OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => return Ok(None),
        Err(e) => return Err(e),
    };
    let meta = file.metadata()?;
    let token = format!(
        "{}-{}-{}",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let created = time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .map_err(io::Error::other)?;
    let receipt = format!(
        "{}\n",
        serde_json::json!({"pid":std::process::id(), "token":token, "created":created})
    );
    if let Err(e) = file.write_all(receipt.as_bytes()) {
        if fs::symlink_metadata(path).is_ok_and(|m| {
            m.file_type().is_file() && m.dev() == meta.dev() && m.ino() == meta.ino()
        }) {
            let _ = fs::remove_file(path);
        }
        return Err(e);
    }
    Ok(Some(LockGuard {
        path: path.to_owned(),
        file,
        dev: meta.dev(),
        ino: meta.ino(),
        token,
    }))
}
pub fn ensure_directory(path: &Path) -> Result<(), LockError> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(path)?;
    if !fs::symlink_metadata(path)?.file_type().is_dir() {
        return Err(io::Error::other("Not a regular directory"));
    }
    Ok(())
}
pub fn repository_lock_path(state_dir: &Path, canonical: &Path) -> PathBuf {
    let digest = Sha256::digest(canonical.as_os_str().as_bytes());
    state_dir.join(format!(
        "repo-{}.lock",
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    ))
}
