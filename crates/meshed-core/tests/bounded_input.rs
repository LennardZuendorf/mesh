use meshed_core::config::{read_bounded, read_regular, read_regular_bounded};
use std::io::{ErrorKind, Read};
use std::os::unix::fs::symlink;
use std::{fs, process::Command};

#[test]
fn exact_limit_including_zero_and_legacy_unbounded_read() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("input");
    fs::write(&path, b"").unwrap();
    assert!(read_regular_bounded(&path, 0).unwrap().is_empty());
    fs::write(&path, b"abcd").unwrap();
    assert_eq!(read_regular_bounded(&path, 4).unwrap(), b"abcd");
    assert_eq!(
        read_regular_bounded(&path, 3).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    assert_eq!(read_regular(&path).unwrap(), b"abcd");
    assert_eq!(
        read_regular_bounded(&path, usize::MAX).unwrap_err().kind(),
        ErrorKind::InvalidInput
    );
}

#[test]
fn reads_at_most_one_excess_byte_even_if_the_source_grows() {
    let mut growing = b"ab".as_slice().chain(b"cdef".as_slice());
    assert_eq!(
        read_bounded(&mut growing, 3).unwrap_err().kind(),
        ErrorKind::InvalidData
    );
    let mut remaining = Vec::new();
    growing.read_to_end(&mut remaining).unwrap();
    assert_eq!(remaining, b"ef");
}

#[test]
fn neither_reader_follows_symlinks_or_waits_for_a_fifo_writer() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("input");
    fs::write(&file, b"data").unwrap();
    let link = dir.path().join("link");
    symlink(file, &link).unwrap();
    let fifo = dir.path().join("fifo");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success()
    );
    for path in [link.as_path(), fifo.as_path(), dir.path()] {
        assert!(read_regular_bounded(path, 8).is_err());
        assert!(read_regular(path).is_err());
    }
}
