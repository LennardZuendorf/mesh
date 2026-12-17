//! FIFO admission by canonical Git common directory.
use std::{
    collections::HashMap,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, Weak},
};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

#[derive(Default)]
pub struct RepositoryQueues {
    queues: Mutex<HashMap<PathBuf, Weak<AsyncMutex<()>>>>,
}

impl RepositoryQueues {
    pub async fn acquire(&self, common_dir: &Path) -> io::Result<OwnedMutexGuard<()>> {
        let canonical = std::fs::canonicalize(common_dir)?;
        if !canonical.is_dir() {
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
                queues.insert(canonical, Arc::downgrade(&queue));
                queue
            }
        };
        Ok(queue.lock_owned().await)
    }
}
