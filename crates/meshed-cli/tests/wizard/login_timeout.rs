use super::*;
use std::os::unix::process::ExitStatusExt;
use tokio::io::AsyncReadExt;

#[tokio::test]
async fn unresponsive_login_is_killed_and_reaped_without_changing_interrupt_exit() {
    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", "trap '' TERM; echo ready; exec sleep 10"])
        .stdout(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut ready = [0; 6];
    child
        .stdout
        .take()
        .unwrap()
        .read_exact(&mut ready)
        .await
        .unwrap();
    assert_eq!(&ready, b"ready\n");
    let interrupted = Failure::new(143, "interrupted", "CLI interrupted.", "");
    let failure = tokio::time::timeout(
        Duration::from_secs(2),
        finish_login(&mut child, Err(interrupted), Duration::from_millis(100)),
    )
    .await
    .unwrap()
    .unwrap_err();
    assert_eq!(failure.exit, 143);
    assert!(failure.next.contains("cleanup"));
    assert!(child.id().is_none());
    assert_eq!(
        child.try_wait().unwrap().unwrap().signal(),
        Some(libc::SIGKILL)
    );
}

#[tokio::test]
async fn helper_hung_after_ack_is_reaped_without_requesting_a_second_record() {
    use std::process::Stdio;
    let mut child = tokio::process::Command::new("/bin/sh")
        .args(["-c", r#"trap '' TERM; test "$(dd bs=1 count=1 2>/dev/null)" = 1 || exit 1; echo ack; exec sleep 10"#])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut output = child.stdout.take().unwrap();
    let exit = tokio::time::timeout(
        Duration::from_secs(3),
        finish_login(&mut child, Ok(0), Duration::from_millis(500)),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(exit, 5);
    assert_eq!(
        child.try_wait().unwrap().unwrap().signal(),
        Some(libc::SIGKILL)
    );
    let mut received = String::new();
    output.read_to_string(&mut received).await.unwrap();
    assert_eq!(received, "ack\n");
}
