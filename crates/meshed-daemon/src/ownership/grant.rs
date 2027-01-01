use super::blocked;
use std::{fs::File, io, path::Path};

pub(super) fn reopen(state: &Path, root: &Path) -> io::Result<Option<(File, GrantLease)>> {
    #[cfg(target_os = "macos")]
    return macos::reopen(state, root);
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (state, root);
        Ok(None)
    }
}

pub(super) struct GrantLease {
    digest: [u8; 32],
    #[cfg(target_os = "macos")]
    process: macos::Helper,
}

impl GrantLease {
    pub(super) fn recheck(&self, state: &Path, root: &Path) -> io::Result<()> {
        use sha2::{Digest, Sha256};
        #[cfg(target_os = "macos")]
        self.process.check_alive()?;
        let bytes = meshed_core::folder_grant::read(state, root)?;
        if <[u8; 32]>::from(Sha256::digest(&bytes)) != self.digest {
            return Err(blocked());
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use meshed_core::folder_grant;
    use sha2::{Digest, Sha256};
    use std::{
        io::Write,
        net::Shutdown,
        os::{
            fd::{AsRawFd, FromRawFd, OwnedFd},
            unix::net::UnixStream,
        },
        process::{Child, Command, Stdio},
        time::Duration,
    };

    const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);

    pub(super) struct Helper {
        channel: UnixStream,
        child: Option<Child>,
    }

    impl Helper {
        pub(super) fn check_alive(&self) -> io::Result<()> {
            let mut probe = 0u8;
            let n = unsafe {
                libc::recv(
                    self.channel.as_raw_fd(),
                    (&mut probe as *mut u8).cast(),
                    1,
                    libc::MSG_DONTWAIT | libc::MSG_PEEK,
                )
            };
            if n < 0 && io::Error::last_os_error().kind() == io::ErrorKind::WouldBlock {
                return Ok(());
            }
            Err(blocked())
        }
    }

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = self.channel.shutdown(Shutdown::Both);
            let Some(mut child) = self.child.take() else {
                return;
            };
            if !matches!(child.try_wait(), Ok(Some(_))) {
                // Let the helper leave its security scope. Keep reaping off
                // the source and runner-lock path even if the helper stalls.
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        if matches!(child.try_wait(), Ok(Some(_))) {
                            return;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                    let _ = child.kill();
                    let _ = child.wait();
                });
            }
        }
    }

    pub(super) fn reopen(state: &Path, root: &Path) -> io::Result<Option<(File, GrantLease)>> {
        let Some(tool) = folder_grant::helper()? else {
            return Ok(None);
        };
        let verified = crate::isolation::bundled_grant().map_err(|_| blocked())?;
        if tool != verified {
            return Err(blocked());
        }
        let bytes = folder_grant::read(state, root)?;
        let size = u32::try_from(bytes.len()).map_err(|_| blocked())?;
        let (channel, peer) = UnixStream::pair()?;
        channel.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
        channel.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        let fd: OwnedFd = peer.into();
        let child = {
            let _guard = meshed_core::git::process_exec_lock()?;
            Command::new(tool)
                .arg("handoff")
                .env_clear()
                .current_dir("/")
                .stdin(Stdio::from(fd))
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()?
        };
        let mut process = Helper {
            channel,
            child: Some(child),
        };
        process.channel.write_all(&size.to_be_bytes())?;
        process.channel.write_all(&bytes)?;
        let root = receive_directory(&process.channel)?;
        let lease = GrantLease {
            digest: Sha256::digest(&bytes).into(),
            process,
        };
        Ok(Some((root, lease)))
    }

    fn receive_directory(channel: &UnixStream) -> io::Result<File> {
        let mut ready = libc::pollfd {
            fd: channel.as_raw_fd(),
            events: libc::POLLIN,
            revents: 0,
        };
        if unsafe { libc::poll(&mut ready, 1, HANDSHAKE_TIMEOUT.as_millis() as libc::c_int) } <= 0 {
            return Err(blocked());
        }

        // Darwin recvmsg has no MSG_CMSG_CLOEXEC. Serialize acquiring the
        // directory rights and marking them CLOEXEC against worker spawn.
        let _guard = meshed_core::git::process_exec_lock()?;
        let mut token = [u8::MAX];
        let mut data = libc::iovec {
            iov_base: token.as_mut_ptr().cast(),
            iov_len: token.len(),
        };
        let mut control = [0usize; 8];
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &mut data;
        msg.msg_iovlen = 1;
        msg.msg_control = control.as_mut_ptr().cast();
        msg.msg_controllen = std::mem::size_of_val(&control) as libc::socklen_t;

        let mut files = Vec::new();
        let got = unsafe { libc::recvmsg(channel.as_raw_fd(), &mut msg, libc::MSG_DONTWAIT) };
        if got < 0 {
            return Err(io::Error::last_os_error());
        }
        let mut malformed = false;
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&msg);
            while !header.is_null() {
                let h = &*header;
                let prefix = libc::CMSG_LEN(0);
                if h.cmsg_level != libc::SOL_SOCKET
                    || h.cmsg_type != libc::SCM_RIGHTS
                    || h.cmsg_len < prefix
                    || !((h.cmsg_len - prefix) as usize)
                        .is_multiple_of(std::mem::size_of::<libc::c_int>())
                {
                    malformed = true;
                } else {
                    let count = (h.cmsg_len - prefix) as usize / std::mem::size_of::<libc::c_int>();
                    let fds = libc::CMSG_DATA(header).cast::<libc::c_int>();
                    for i in 0..count {
                        let fd = *fds.add(i);
                        let owned = OwnedFd::from_raw_fd(fd);
                        if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) < 0 {
                            malformed = true;
                        } else {
                            files.push(owned);
                        }
                    }
                }
                header = libc::CMSG_NXTHDR(&msg, header);
            }
        }
        if malformed
            || msg.msg_flags & (libc::MSG_CTRUNC | libc::MSG_TRUNC) != 0
            || got != 1
            || token != [0]
            || files.len() != 1
        {
            return Err(blocked());
        }
        let file = File::from(files.remove(0));
        if !file.metadata()?.is_dir() {
            return Err(blocked());
        }
        Ok(file)
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::os::unix::fs::MetadataExt;

        fn send(socket: &UnixStream, file: &File, count: usize) {
            let mut token = [0u8];
            let mut data = libc::iovec {
                iov_base: token.as_mut_ptr().cast(),
                iov_len: token.len(),
            };
            let mut control = [0usize; 8];
            let bytes = (count * std::mem::size_of::<libc::c_int>()) as u32;
            let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
            msg.msg_iov = &mut data;
            msg.msg_iovlen = 1;
            msg.msg_control = control.as_mut_ptr().cast();
            unsafe {
                msg.msg_controllen = libc::CMSG_SPACE(bytes);
                let header = libc::CMSG_FIRSTHDR(&msg);
                (*header).cmsg_len = libc::CMSG_LEN(bytes);
                (*header).cmsg_level = libc::SOL_SOCKET;
                (*header).cmsg_type = libc::SCM_RIGHTS;
                let fds = libc::CMSG_DATA(header).cast::<libc::c_int>();
                for i in 0..count {
                    *fds.add(i) = file.as_raw_fd();
                }
                assert_eq!(libc::sendmsg(socket.as_raw_fd(), &msg, 0), 1);
            }
        }

        #[test]
        fn admits_only_one_close_on_exec_directory_and_checks_helper_liveness() {
            let temp = tempfile::tempdir().unwrap();
            let folder = File::open(temp.path()).unwrap();
            let (channel, peer) = UnixStream::pair().unwrap();
            send(&peer, &folder, 1);
            let root = receive_directory(&channel).unwrap();
            assert_eq!(
                root.metadata().unwrap().ino(),
                folder.metadata().unwrap().ino()
            );
            assert_eq!(
                unsafe { libc::fcntl(root.as_raw_fd(), libc::F_GETFD) },
                libc::FD_CLOEXEC
            );
            send(&peer, &folder, 2);
            assert!(receive_directory(&channel).is_err());
            let file = tempfile::tempfile_in(temp.path()).unwrap();
            send(&peer, &file, 1);
            assert!(receive_directory(&channel).is_err());
            let lease = Helper {
                channel,
                child: None,
            };
            assert!(lease.check_alive().is_ok());
            // Parallel child launches may briefly inherit the peer before exec.
            // Shutdown signals EOF even while those descriptors are still open.
            peer.shutdown(Shutdown::Both).unwrap();
            drop(peer);
            assert!(lease.check_alive().is_err());
        }
    }
}
