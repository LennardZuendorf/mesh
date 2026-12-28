pub mod history;
pub mod scan;

pub mod read;
pub mod restore;
pub mod transport;

/// Resolve the effective user for a local destination independently in both
/// processes. Never take the account from the environment or the client.
pub fn local_user() -> Option<String> {
    let mut buffer = vec![0u8; 16384];
    // SAFETY: passwd contains only integer and pointer fields, all zero-valid.
    let mut record: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result = std::ptr::null_mut();
    // SAFETY: provide writable storage for the record, its strings and the
    // result pointer. All three live through the call and the copy below.
    let status = unsafe {
        libc::getpwuid_r(
            libc::geteuid(),
            &mut record,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || !std::ptr::eq(result, &record) {
        return None;
    }
    // Read only from the caller-owned buffer. Neither pointer returned by
    // libc is dereferenced, even if a platform reports an invalid record.
    let start = record.pw_name.addr().checked_sub(buffer.as_ptr().addr())?;
    let name = std::ffi::CStr::from_bytes_until_nul(buffer.get(start..)?)
        .ok()?
        .to_str()
        .ok()?;
    (!name.is_empty()).then(|| name.to_owned())
}
