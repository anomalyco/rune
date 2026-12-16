//! Integration tests for `rune-unix` (compiled only on Unix non-`wasm` targets).

#[cfg(all(unix, not(target_family = "wasm")))]
#[allow(unsafe_code)]
mod unix_tests {
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, SeekFrom};
    use std::os::fd::{AsFd, AsRawFd};
    use std::sync::atomic::{AtomicU64, Ordering};

    use rune_unix::dl::Library;
    use rune_unix::err::{cv_eintr, cv_neg, last_os_error};
    use rune_unix::fd::{
        dup_cloexec, dup_cloexec_above, ftruncate, is_cloexec, is_nonblocking, lseek,
        pipe_cloexec, pipe_cloexec_nonblock, read, set_cloexec, set_nonblocking, write,
    };
    use rune_unix::poll::{PollFd, PollFlags, poll, poll_retry};
    use rune_unix::shm::{Mmap, MmapMut, create_shm_file, create_shm_file_sized};
    use rune_unix::socket::{MAX_MSG_FDS, recv_with_fds, send_with_fds, socketpair_cloexec};

    #[test]
    fn err_helpers_convert_and_retry() {
        assert_eq!(cv_neg(0i32).unwrap(), 0);
        assert_eq!(cv_neg(42isize).unwrap(), 42);
        assert_eq!(cv_neg(7i64).unwrap(), 7);
        assert!(cv_neg(-1i32).is_err());
        assert!(cv_neg(-1i64).is_err());
        assert!(cv_neg(-1isize).is_err());
        assert!(last_os_error().raw_os_error().is_some());

        let mut attempts = 0usize;
        let val = cv_eintr(|| {
            attempts += 1;
            if attempts < 3 {
                Err(io::Error::new(io::ErrorKind::Interrupted, "retry"))
            } else {
                Ok(99usize)
            }
        })
        .unwrap();
        assert_eq!(attempts, 3);
        assert_eq!(val, 99);

        let err = cv_eintr(|| -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::InvalidInput, "fatal"))
        })
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn pipe_cloexec_nonblock_and_dup() {
        let (r, w) = pipe_cloexec().expect("pipe_cloexec");
        assert!(is_cloexec(r.as_fd()).unwrap());
        assert!(is_cloexec(w.as_fd()).unwrap());
        assert!(!is_nonblocking(r.as_fd()).unwrap());

        assert_eq!(write(w.as_fd(), b"hello").unwrap(), 5);
        let mut buf = [0u8; 8];
        assert_eq!(read(r.as_fd(), &mut buf).unwrap(), 5);
        assert_eq!(&buf[..5], b"hello");

        set_nonblocking(r.as_fd(), true).unwrap();
        assert!(is_nonblocking(r.as_fd()).unwrap());
        let err = read(r.as_fd(), &mut buf).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::WouldBlock);

        set_cloexec(r.as_fd(), false).unwrap();
        assert!(!is_cloexec(r.as_fd()).unwrap());
        set_cloexec(r.as_fd(), true).unwrap();
        assert!(is_cloexec(r.as_fd()).unwrap());

        let dup = dup_cloexec(r.as_fd()).expect("dup_cloexec");
        assert!(is_cloexec(dup.as_fd()).unwrap());
        assert_ne!(dup.as_raw_fd(), r.as_raw_fd());

        let dup_hi = dup_cloexec_above(r.as_fd(), 20).expect("dup_cloexec_above");
        assert!(dup_hi.as_raw_fd() >= 20);
        assert!(is_cloexec(dup_hi.as_fd()).unwrap());

        let (nr, nw) = pipe_cloexec_nonblock().expect("pipe_cloexec_nonblock");
        assert!(is_cloexec(nr.as_fd()).unwrap());
        assert!(is_cloexec(nw.as_fd()).unwrap());
        assert!(is_nonblocking(nr.as_fd()).unwrap());
        assert!(is_nonblocking(nw.as_fd()).unwrap());
    }

    #[test]
    fn shm_file_mmap_mut_write_read_and_drop() {
        let fd = create_shm_file(c"rune-unix-test").expect("create_shm_file");
        assert!(is_cloexec(fd.as_fd()).unwrap());

        // SAFETY: `fd` is a valid anonymous shm fd; zero-length is rejected before `mmap`.
        let zero_ro = unsafe { Mmap::map(fd.as_fd(), 0) };
        assert_eq!(zero_ro.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        // SAFETY: `fd` is a valid anonymous shm fd; zero-length is rejected before `mmap`.
        let zero_rw = unsafe { MmapMut::map(fd.as_fd(), 0) };
        assert_eq!(zero_rw.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        // SAFETY: `fd` is a valid anonymous shm fd; oversized length is rejected before `mmap`.
        let huge_ro = unsafe { Mmap::map(fd.as_fd(), usize::MAX) };
        assert_eq!(huge_ro.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        assert_eq!(
            ftruncate(fd.as_fd(), u64::MAX).unwrap_err().kind(),
            io::ErrorKind::InvalidInput
        );

        let len = 4096usize;
        ftruncate(fd.as_fd(), len as u64).expect("ftruncate");
        // Darwin `shm_open` descriptors do not support `lseek`; regular files are tested below.
        #[cfg(not(target_vendor = "apple"))]
        {
            assert_eq!(lseek(fd.as_fd(), SeekFrom::End(0)).unwrap(), len as u64);
            assert_eq!(
                lseek(fd.as_fd(), SeekFrom::Current(-16)).unwrap(),
                (len - 16) as u64
            );
            assert_eq!(lseek(fd.as_fd(), SeekFrom::Start(0)).unwrap(), 0);
        }

        {
            // SAFETY: `fd` is a private, 4096-byte anonymous shm file with no other mappings.
            let mut map = unsafe { MmapMut::map(fd.as_fd(), len) }.expect("MmapMut::map");
            assert_eq!(map.len(), len);
            assert!(!map.is_empty());
            map[..11].copy_from_slice(b"rune-shm-ok");
            map[len - 1] = 0x5A;
            assert_eq!(&map.as_slice()[..11], b"rune-shm-ok");
        }

        // SAFETY: `fd` is a 4096-byte anonymous shm file and the mutable mapping was dropped.
        let ro = unsafe { Mmap::map(fd.as_fd(), len) }.expect("Mmap::map");
        assert_eq!(ro.len(), len);
        assert!(!ro.is_empty());
        assert_eq!(&ro[..11], b"rune-shm-ok");
        assert_eq!(ro[len - 1], 0x5A);
        drop(ro);

        // Darwin `shm_open` descriptors do not support `MAP_PRIVATE`; regular files are tested below.
        #[cfg(not(target_vendor = "apple"))]
        {
            // SAFETY: `fd` is a 4096-byte anonymous shm file with no active mutable mappings.
            let cow = unsafe { MmapMut::map_private(fd.as_fd(), 0, len) }.expect("map_private");
            assert_eq!(&cow[..11], b"rune-shm-ok");
            drop(cow);
        }

        let sized = create_shm_file_sized(c"rune-unix-sized", 128).expect("create_shm_file_sized");
        // SAFETY: `sized` is a fresh 128-byte zero-filled anonymous shm file with no other mappings.
        let sized_map = unsafe { Mmap::map(sized.as_fd(), 128) }.expect("Mmap::map sized");
        assert_eq!(sized_map.len(), 128);
        assert_eq!(sized_map[0], 0);
        assert_eq!(sized_map[127], 0);
        drop(sized_map);
        #[cfg(not(target_vendor = "apple"))]
        assert_eq!(lseek(sized.as_fd(), SeekFrom::End(0)).unwrap(), 128);
    }

    fn create_unlinked_temp_file() -> File {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let dir = std::env::temp_dir();
        let pid = std::process::id();
        for _ in 0..128 {
            let seq = SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("rune-unix-test-{pid}-{seq}.tmp"));
            match OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => {
                    fs::remove_file(&path).expect("unlink temp file");
                    return file;
                }
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => panic!("create temp file {}: {err}", path.display()),
            }
        }
        panic!("failed to create unique temp file");
    }

    #[test]
    fn regular_file_lseek_and_map_private() {
        let file = create_unlinked_temp_file();
        let len = 4096usize;
        ftruncate(file.as_fd(), len as u64).expect("ftruncate temp file");
        assert_eq!(lseek(file.as_fd(), SeekFrom::End(0)).unwrap(), len as u64);
        assert_eq!(
            lseek(file.as_fd(), SeekFrom::Current(-16)).unwrap(),
            (len - 16) as u64
        );
        assert_eq!(lseek(file.as_fd(), SeekFrom::Start(0)).unwrap(), 0);
        assert_eq!(write(file.as_fd(), b"rune-file-ok").unwrap(), 12);
        assert_eq!(lseek(file.as_fd(), SeekFrom::Start(0)).unwrap(), 0);

        // SAFETY: `file` is an unlinked, private 4096-byte regular file with no other mappings.
        let ro = unsafe { Mmap::map_private(file.as_fd(), 0, len) }.expect("Mmap::map_private");
        assert_eq!(&ro[..12], b"rune-file-ok");
        drop(ro);

        // SAFETY: `file` is an unlinked, private 4096-byte regular file with no other mappings.
        let mut cow =
            unsafe { MmapMut::map_private(file.as_fd(), 0, len) }.expect("MmapMut::map_private");
        assert_eq!(&cow[..12], b"rune-file-ok");
        cow[0] = b'X';
        drop(cow);

        // SAFETY: `file` is unlinked and no other mapping exists; COW write must not alter it.
        let after = unsafe { Mmap::map_private(file.as_fd(), 0, len) }.expect("re-map private");
        assert_eq!(&after[..12], b"rune-file-ok");
    }

    #[test]
    fn poll_readiness_and_timeout() {
        let (r, w) = pipe_cloexec_nonblock().expect("pipe_cloexec_nonblock");

        let mut empty = [PollFd::new(r.as_fd(), PollFlags::IN)];
        assert_eq!(poll(&mut empty, 5).expect("poll timeout"), 0);
        assert!(empty[0].revents().is_empty());

        let mut writable = [PollFd::new(w.as_fd(), PollFlags::OUT)];
        assert_eq!(poll(&mut writable, 50).expect("poll write"), 1);
        assert!(writable[0].revents().contains(PollFlags::OUT));

        assert_eq!(write(w.as_fd(), b"x").unwrap(), 1);
        let mut both = [PollFd::ignored(), PollFd::new(r.as_fd(), PollFlags::IN)];
        assert_eq!(poll_retry(&mut both, 50).expect("poll_retry read"), 1);
        assert!(both[0].revents().is_empty());
        assert!(both[1].revents().contains(PollFlags::IN));

        let mut byte = [0u8; 1];
        assert_eq!(read(r.as_fd(), &mut byte).unwrap(), 1);
        assert_eq!(byte[0], b'x');
        drop(w);

        let mut hup = [PollFd::new(r.as_fd(), PollFlags::IN)];
        assert!(poll(&mut hup, 50).expect("poll hup") >= 1);
        assert!(hup[0].revents().intersects(PollFlags::HUP | PollFlags::IN));
    }

    #[test]
    fn socketpair_and_scm_rights_fd_passing() {
        let (a, b) = socketpair_cloexec().expect("socketpair_cloexec");
        assert!(is_cloexec(a.as_fd()).unwrap());
        assert!(is_cloexec(b.as_fd()).unwrap());

        let (pr, pw) = pipe_cloexec_nonblock().expect("pipe_cloexec_nonblock");
        assert_eq!(write(pw.as_fd(), b"fd-pass").unwrap(), 7);

        let sent = send_with_fds(a.as_fd(), b"!", &[pr.as_fd()]).expect("send_with_fds");
        assert_eq!(sent, 1);
        drop(pr);

        let mut buf = [0u8; 4];
        let mut received = Vec::new();
        let n = recv_with_fds(b.as_fd(), &mut buf, &mut received).expect("recv_with_fds");
        assert_eq!(n, 1);
        assert_eq!(buf[0], b'!');
        assert_eq!(received.len(), 1);
        assert!(is_cloexec(received[0].as_fd()).unwrap());

        let mut msg = [0u8; 16];
        assert_eq!(read(received[0].as_fd(), &mut msg).unwrap(), 7);
        assert_eq!(&msg[..7], b"fd-pass");

        let too_many = vec![a.as_fd(); MAX_MSG_FDS + 1];
        let err = send_with_fds(a.as_fd(), b"!", &too_many).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn dl_open_errors_and_leak() {
        // SAFETY: attempting to open a nonexistent SONAME runs no code on failure.
        let missing = unsafe { Library::open("lib__rune_unix_nonexistent_test__.so.99") };
        assert!(missing.is_err());

        // SAFETY: interior NUL is rejected before `dlopen`.
        let nul = unsafe { Library::open("bad\0name.so") };
        assert_eq!(nul.unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let lib = Library::open_self().expect("open_self");
        assert_eq!(
            lib.get_raw(c"__rune_unix_definitely_missing_sym__")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
        // SAFETY: size check rejects non-pointer-sized `u8` before `dlsym` or `transmute_copy`.
        let bad_size = unsafe { lib.get::<u8>(c"__rune_unix_definitely_missing_sym__") };
        assert_eq!(bad_size.unwrap_err().kind(), io::ErrorKind::InvalidInput);
        // SAFETY: missing NUL terminator is rejected before `dlsym`.
        let bad_bytes = unsafe { lib.get_bytes::<usize>(b"no_nul_terminator") };
        assert_eq!(bad_bytes.unwrap_err().kind(), io::ErrorKind::InvalidInput);

        let leaked: &'static Library = lib.leak();
        assert_eq!(
            leaked
                .get_raw(c"__rune_unix_definitely_missing_sym__")
                .unwrap_err()
                .kind(),
            io::ErrorKind::NotFound
        );
    }
}
