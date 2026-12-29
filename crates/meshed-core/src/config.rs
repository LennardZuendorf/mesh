//! Preserve the original config API alongside the writer's file readers.
pub(crate) use meshed_config::lexical_normalize_path;
pub use meshed_config::{
    Config, ConfigError, Group, Remote, Repository, render_launch_agent, validate_config,
};
use std::{
    fs::OpenOptions,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

pub fn open_regular(path: &Path) -> io::Result<std::fs::File> {
    let f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)?;
    if !f.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Not a regular file",
        ));
    }
    Ok(f)
}
/// Read through the first excess byte. File metadata can become stale mid-read.
pub fn read_bounded(reader: impl Read, limit: usize) -> io::Result<Vec<u8>> {
    let count = limit.checked_add(1).ok_or(io::ErrorKind::InvalidInput)?;
    let mut bytes = Vec::new();
    reader.take(count as u64).read_to_end(&mut bytes)?;
    if bytes.len() > limit {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Input exceeds byte limit",
        ));
    }
    Ok(bytes)
}
pub fn read_regular_bounded(path: &Path, limit: usize) -> io::Result<Vec<u8>> {
    read_bounded(open_regular(path)?, limit)
}
pub fn read_regular(path: &Path) -> io::Result<Vec<u8>> {
    let mut b = Vec::new();
    open_regular(path)?.read_to_end(&mut b)?;
    Ok(b)
}
