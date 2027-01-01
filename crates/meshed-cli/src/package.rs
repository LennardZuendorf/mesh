//! An agent must never select an executable by searching the caller's PATH.
use std::{os::unix::fs::MetadataExt, path::PathBuf};

pub(crate) fn verified_cli() -> Result<PathBuf, String> {
    let bad = || {
        "A verified signed Mesh.app is required. Repair the package before installing agent instructions.".to_owned()
    };
    let exe = std::env::current_exe()
        .and_then(|p| p.canonicalize())
        .map_err(|_| bad())?;
    if !cfg!(target_os = "macos") || !exe.ends_with("Mesh.app/Contents/MacOS/mesh") {
        return Err(bad());
    }
    let app = exe.ancestors().nth(3).ok_or_else(bad)?;
    for item in exe.ancestors() {
        let m = item.symlink_metadata().map_err(|_| bad())?;
        let applications = item == std::path::Path::new("/Applications")
            && m.uid() == 0
            && m.gid() == 80
            && m.mode() & 0o7777 == 0o775;
        if ![0, unsafe { libc::geteuid() }].contains(&m.uid())
            || (!applications && m.mode() & 0o022 != 0)
            || (item == exe && (!m.is_file() || m.nlink() != 1 || m.mode() & 0o111 == 0))
            || (item != exe && !m.is_dir())
        {
            return Err(bad());
        }
    }
    let valid = std::process::Command::new("/usr/bin/codesign")
        .env_clear()
        .args([
            "--verify",
            "--strict",
            "--deep",
            "-R=anchor apple generic and identifier \"com.meshed.status\"",
        ])
        .arg(app)
        .output()
        .is_ok_and(|v| v.status.success());
    if !valid {
        return Err(bad());
    }
    Ok(exe)
}
