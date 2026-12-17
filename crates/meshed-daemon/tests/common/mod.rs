pub fn short_tempdir() -> tempfile::TempDir {
    // Use a short physical path so Unix socket names fit and Git paths stay canonical.
    let root = std::fs::canonicalize("/tmp").unwrap();
    tempfile::tempdir_in(root).unwrap()
}
