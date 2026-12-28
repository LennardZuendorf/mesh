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
