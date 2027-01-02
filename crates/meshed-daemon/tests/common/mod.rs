pub fn short_tempdir() -> tempfile::TempDir {
    // Use a short physical path so Unix socket names fit and Git paths stay canonical.
    let root = std::fs::canonicalize("/tmp").unwrap();
    tempfile::tempdir_in(root).unwrap()
}

#[allow(dead_code)]
pub fn initialize(runtime: &std::path::Path, registry: &std::path::Path) {
    let output = std::process::Command::new(env!("CARGO_BIN_EXE_meshed-daemon"))
        .arg("--init")
        .arg("--runtime")
        .arg(runtime)
        .arg("--registry")
        .arg(registry)
        .env("HOME", runtime)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[allow(dead_code)]
pub mod fake_gh;

// Parallel fixtures can fork while a permit is live. A duplicate descriptor
// keeps its lock until exec. Retry only contention under the same runner.
#[allow(dead_code)]
pub fn admit_after_release(
    owner: &meshed_daemon::ownership::Ownership,
    runner: &meshed_core::LockGuard,
    claim: &meshed_core::ownership::Claim,
) -> std::io::Result<meshed_daemon::ownership::SourcePermit> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        match owner.admit(runner, claim) {
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            result => return result,
        }
    }
}
