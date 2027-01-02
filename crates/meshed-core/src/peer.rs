//! Verify the running daemon image against the reviewed installation.
use std::path::Path;
#[cfg(target_os = "linux")]
use std::{fs, os::unix::fs::MetadataExt};

#[cfg(target_os = "macos")]
pub fn matches_daemon(pid: u32, expected: &Path, packaged: bool) -> bool {
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn proc_pidpath(pid: libc::pid_t, buffer: *mut libc::c_void, size: u32) -> libc::c_int;
        fn csops(
            pid: libc::pid_t,
            operation: libc::c_uint,
            address: *mut libc::c_void,
            size: usize,
        ) -> libc::c_int;
    }
    let Ok(pid) = libc::pid_t::try_from(pid) else {
        return false;
    };
    let mut path = vec![0u8; 4096];
    if unsafe { proc_pidpath(pid, path.as_mut_ptr().cast(), path.len() as u32) } <= 0
        || path.split(|byte| *byte == 0).next() != Some(expected.as_os_str().as_bytes())
    {
        return false;
    }
    if !packaged {
        return true;
    }
    // The verified bundle seals the code-directory hash of its daemon. The
    // kernel reports the running image, even if its path has since changed.
    let Some(contents) = expected.ancestors().nth(2) else {
        return false;
    };
    let pin = contents.join("Helpers/MeshGrant.app/Contents/Resources/daemon-cdhash");
    let Ok(pin) = crate::config::read_regular_bounded(&pin, 64) else {
        return false;
    };
    const CS_OPS_CDHASH: libc::c_uint = 5;
    let mut hash = [0u8; 20];
    if unsafe { csops(pid, CS_OPS_CDHASH, hash.as_mut_ptr().cast(), hash.len()) } != 0 {
        return false;
    }
    let actual: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
    pin.strip_suffix(b"\n") == Some(actual.as_bytes())
}

#[cfg(target_os = "linux")]
pub fn matches_daemon(pid: u32, expected: &Path, _packaged: bool) -> bool {
    let live = std::path::PathBuf::from(format!("/proc/{pid}/exe"));
    fs::read_link(&live).is_ok_and(|path| path == expected)
        && fs::metadata(live)
            .and_then(|running| {
                fs::symlink_metadata(expected).map(|local| {
                    local.is_file() && (running.dev(), running.ino()) == (local.dev(), local.ino())
                })
            })
            .unwrap_or(false)
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
pub fn matches_daemon(_pid: u32, _expected: &Path, _packaged: bool) -> bool {
    false
}
