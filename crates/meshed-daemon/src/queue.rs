//! FIFO admission by canonical Git common directory.
use std::{
    collections::HashMap,
    io,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

#[derive(Default)]
pub struct RepositoryQueues {
    queues: Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>,
}

// Drop the process lock before waking the next local waiter.
pub struct RepositoryPermit {
    _directory: std::fs::File,
    _turn: OwnedMutexGuard<()>,
}

impl RepositoryQueues {
    pub async fn acquire(&self, common_dir: &Path) -> io::Result<RepositoryPermit> {
        let canonical = std::fs::canonicalize(common_dir)?;
        let expected = std::fs::metadata(&canonical)?;
        if !expected.is_dir() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "common directory is not a directory",
            ));
        }
        let queue = {
            let mut queues = self
                .queues
                .lock()
                .map_err(|_| io::Error::other("queue state poisoned"))?;
            queues.retain(|_, queue| queue.strong_count() > 0);
            if let Some(queue) = queues.get(&canonical).and_then(Weak::upgrade) {
                queue
            } else {
                let queue = Arc::new(AsyncMutex::new(()));
                queues.insert(canonical.clone(), Arc::downgrade(&queue));
                queue
            }
        };
        let turn = queue.lock_owned().await;
        // Two independent registries may have different runner lock roots.
        // Lock the common directory itself without creating any Git files.
        let directory = std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&canonical)?;
        directory.try_lock()?;
        let actual = directory.metadata()?;
        if (actual.dev(), actual.ino()) != (expected.dev(), expected.ino())
            || std::fs::canonicalize(common_dir)? != canonical
        {
            return Err(io::Error::other("common directory changed while queued"));
        }
        Ok(RepositoryPermit {
            _directory: directory,
            _turn: turn,
        })
    }
}
