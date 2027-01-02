use std::{fs::OpenOptions, io::Read, os::unix::fs::OpenOptionsExt, path::PathBuf};

fn main() {
    let mut input = String::new();
    let target = std::env::var("MESH_TARGET_REF").unwrap_or_default();
    let old = std::env::var("MESH_OLD_TIP").unwrap_or_default();
    let new = std::env::var("MESH_NEW_TIP").unwrap_or_default();
    let receipt = std::env::var_os("MESH_PUSH_ACCEPTED")
        .map(PathBuf::from)
        .unwrap_or_default();
    if target.is_empty()
        || old.is_empty()
        || new.is_empty()
        || !receipt.is_absolute()
        || std::io::stdin()
            .take(4096)
            .read_to_string(&mut input)
            .is_err()
        || !meshed_daemon::isolation::check_push_advertisement(&input, &target, &old, &new)
        || OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(receipt)
            .is_err()
    {
        std::process::exit(1);
    }
}
