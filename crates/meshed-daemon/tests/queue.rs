use meshed_daemon::queue::RepositoryQueues;
use std::sync::Arc;
use tokio::sync::mpsc;

#[tokio::test]
async fn aliases_of_a_common_directory_serialize_in_fifo_order() {
    let dir = tempfile::tempdir().unwrap();
    let common = dir.path().join("common");
    std::fs::create_dir(&common).unwrap();
    std::os::unix::fs::symlink(&common, dir.path().join("alias")).unwrap();
    let queues = Arc::new(RepositoryQueues::default());
    let first = queues.acquire(&common).await.unwrap();
    let (tx, mut rx) = mpsc::channel(2);
    let mut tasks = Vec::new();
    for i in 0..2 {
        let queues = queues.clone();
        let path = dir.path().join("alias");
        let tx = tx.clone();
        tasks.push(tokio::spawn(async move {
            let _permit = queues.acquire(&path).await.unwrap();
            tx.send(i).await.unwrap();
        }));
        tokio::task::yield_now().await;
    }
    assert!(rx.try_recv().is_err());
    drop(first);
    assert_eq!(rx.recv().await, Some(0));
    assert_eq!(rx.recv().await, Some(1));
    for task in tasks {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn nonexistent_common_directory_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    assert!(
        RepositoryQueues::default()
            .acquire(&dir.path().join("missing"))
            .await
            .is_err()
    );
}

#[tokio::test]
async fn independent_runtimes_cannot_write_the_same_git_common_directory() {
    let dir = tempfile::tempdir().unwrap();
    let common = dir.path().join("common");
    std::fs::create_dir(&common).unwrap();
    let alias = dir.path().join("alias");
    std::os::unix::fs::symlink(&common, &alias).unwrap();
    let first = RepositoryQueues::default();
    let second = RepositoryQueues::default();
    let owner = first.acquire(&common).await.unwrap();
    assert!(
        matches!(second.acquire(&alias).await, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
    );
    drop(owner);
    let _next = second.acquire(&alias).await.unwrap();
    assert_eq!(std::fs::read_dir(common).unwrap().count(), 0);
}
