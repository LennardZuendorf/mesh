//! Local-only folder permissions. Bookmark bytes never enter the registry,
//! a network job, a caller's arguments or diagnostic output.
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

const MAX: usize = 256 * 1024;
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    version: u8,
    path: PathBuf,
    device: u64,
    inode: u64,
    bookmark: Option<String>,
}
fn denied() -> io::Error {
    io::Error::other("select the original folder again in mesh install")
}
fn parse(data: &[u8]) -> io::Result<Selection> {
    let s: Selection = serde_json::from_slice(data).map_err(|_| denied())?;
    if data.len() > MAX
        || s.version != 1
        || !s.path.is_absolute()
        || s.path.canonicalize()?.as_os_str() != s.path.as_os_str()
        || s.path
            .to_str()
            .is_none_or(|v| v.chars().any(char::is_control))
    {
        return Err(denied());
    }
    let m = s.path.symlink_metadata()?;
    if !m.is_dir() || (m.dev(), m.ino()) != (s.device, s.inode) {
        return Err(denied());
    }
    Ok(s)
}
fn location(state: &Path, root: &Path) -> io::Result<PathBuf> {
    let m = state.symlink_metadata()?;
    if !m.is_dir()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
        || state.canonicalize()?.as_os_str() != state.as_os_str()
    {
        return Err(denied());
    }
    let id: String = Sha256::digest(root.as_os_str().as_encoded_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(state.join(format!("grant-{id}.json")))
}
pub fn selected(data: &[u8]) -> io::Result<PathBuf> {
    let s = parse(data)?;
    if s.bookmark.as_ref().is_none_or(String::is_empty) {
        return Err(denied());
    }
    Ok(s.path)
}
pub fn store(state: &Path, data: &[u8], expected: Option<[u8; 32]>) -> io::Result<PathBuf> {
    let root = selected(data)?;
    if root.starts_with(state) || state.starts_with(&root) {
        return Err(denied());
    }
    let path = location(state, &root)?;
    let _guard = crate::acquire_lock(&state.join("runner.lock"))?.ok_or_else(denied)?;
    let current = revision(state, &root)?;
    if current == Some(Sha256::digest(data).into()) {
        return Ok(root);
    }
    if current != expected {
        return Err(denied());
    }
    let mut tmp = tempfile::NamedTempFile::new_in(state)?;
    use std::io::Write;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    if selected(data)? != root {
        return Err(denied());
    }
    tmp.persist(path).map_err(|e| e.error)?;
    Ok(root)
}
fn owned(state: &Path, root: &Path) -> io::Result<Vec<u8>> {
    let file = location(state, root)?;
    let m = file.symlink_metadata()?;
    if !m.is_file()
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o777 != 0o600
        || m.nlink() != 1
    {
        return Err(denied());
    }
    let data = crate::config::read_regular_bounded(&file, MAX)?;
    let saved: Selection = serde_json::from_slice(&data).map_err(|_| denied())?;
    if saved.version != 1
        || saved.path.as_os_str() != root.as_os_str()
        || saved.bookmark.is_none_or(|b| b.is_empty())
    {
        return Err(denied());
    }
    Ok(data)
}
pub fn read(state: &Path, root: &Path) -> io::Result<Vec<u8>> {
    let data = owned(state, root)?;
    if selected(&data)? != root {
        return Err(denied());
    }
    Ok(data)
}
/// Revocation authenticates the saved grant even if the source moved.
pub fn revision(state: &Path, root: &Path) -> io::Result<Option<[u8; 32]>> {
    match location(state, root)?.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
        Ok(_) => Ok(Some(Sha256::digest(owned(state, root)?).into())),
    }
}
pub fn revoke(state: &Path, root: &Path, expected: [u8; 32]) -> io::Result<()> {
    let file = location(state, root)?;
    let _guard = crate::acquire_lock(&state.join("runner.lock"))?.ok_or_else(denied)?;
    match revision(state, root)? {
        None => Ok(()),
        Some(current) if current == expected => fs::remove_file(file),
        Some(_) => Err(denied()),
    }
}
pub fn check_resolution(root: &Path, resolved: &[u8]) -> io::Result<()> {
    let result = parse(resolved)?;
    if result.path != root || result.bookmark.is_some() {
        return Err(denied());
    }
    Ok(())
}
pub fn helper() -> io::Result<Option<PathBuf>> {
    let exe = std::env::current_exe()?;
    if !cfg!(target_os = "macos") || !exe.parent().is_some_and(|p| p.ends_with("Contents/MacOS")) {
        return Ok(None);
    }
    let contents = exe.ancestors().nth(2).ok_or_else(denied)?;
    let tool = contents.join("Helpers/MeshGrant.app/Contents/MacOS/mesh-grant");
    if tool.canonicalize()? != tool || !tool.is_file() {
        return Err(denied());
    }
    Ok(Some(tool))
}
