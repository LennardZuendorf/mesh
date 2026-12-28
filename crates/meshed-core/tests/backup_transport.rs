#[test]
fn disconnected_device_errors_retry_but_unsafe_paths_do_not() {
    use meshed_core::backup::transport::{TransportError, local_directory_error};
    let classify = |errno| local_directory_error(std::io::Error::from_raw_os_error(errno));
    for errno in [
        libc::EIO,
        libc::ENODEV,
        libc::ENXIO,
        libc::ESTALE,
        libc::ETIMEDOUT,
        libc::ENOTCONN,
    ] {
        assert_eq!(
            classify(errno),
            TransportError::Unavailable,
            "errno {errno}"
        );
    }
    for errno in [libc::ELOOP, libc::ENOTDIR, libc::EACCES, libc::EPERM] {
        assert_eq!(classify(errno), TransportError::Changed, "errno {errno}");
    }
}

#[test]
fn local_account_matches_effective_user() {
    let output = std::process::Command::new("/usr/bin/id")
        .arg("-un")
        .env_clear()
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(
        meshed_core::backup::local_user().unwrap(),
        std::str::from_utf8(&output.stdout).unwrap().trim_end()
    );
}
