#![allow(unsafe_code)]

use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;

use super::document_file::ScopedDocumentFile;

static NEXT_TMP_ID: AtomicU64 = AtomicU64::new(1);

struct TempFilePath(PathBuf);

impl TempFilePath {
    fn new(tag: &str) -> Self {
        let id = NEXT_TMP_ID.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-android-doc-test-{}-{tag}-{id}.bin",
            std::process::id()
        ));
        Self(path)
    }
}

impl Drop for TempFilePath {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

struct OnCloseGuard<F: FnOnce()> {
    on_close: Option<F>,
}

impl<F: FnOnce()> OnCloseGuard<F> {
    fn new(on_close: F) -> Self {
        Self { on_close: Some(on_close) }
    }
}

impl<F: FnOnce()> Drop for OnCloseGuard<F> {
    fn drop(&mut self) {
        if let Some(f) = self.on_close.take() {
            f();
        }
    }
}

fn make_pipe() -> (OwnedFd, OwnedFd) {
    let mut fds = [-1i32; 2];
    // SAFETY: `fds` is a valid 2-element array for `pipe(2)`.
    let rc = unsafe { libc::pipe(fds.as_mut_ptr()) };
    assert_eq!(rc, 0, "pipe(2) failed: {}", io::Error::last_os_error());
    // SAFETY: `pipe(2)` succeeded and returned two open, uniquely owned fds.
    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) }
}

fn set_nonblocking(fd: &OwnedFd) {
    // SAFETY: `fd` is a valid open descriptor.
    let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFL) };
    assert!(flags >= 0, "F_GETFL failed: {}", io::Error::last_os_error());
    // SAFETY: `fd` is a valid open descriptor.
    let rc = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK) };
    assert_eq!(rc, 0, "F_SETFL failed: {}", io::Error::last_os_error());
}

#[test]
fn writer_keeps_guard_alive_until_drop_so_close_listener_sees_written_bytes() {
    let tmp = TempFilePath::new("write-size");
    let pfd_file = std::fs::File::create(&tmp.0).expect("create backing file");
    let closed = Arc::new(AtomicBool::new(false));
    let scanned_size = Arc::new(AtomicUsize::new(usize::MAX));

    let closed_cb = Arc::clone(&closed);
    let scanned_cb = Arc::clone(&scanned_size);
    let scan_path = tmp.0.clone();

    // SAFETY: `pfd_file` stays open across `from_borrowed_fd` and moves into the guard.
    let mut writer = unsafe {
        ScopedDocumentFile::from_borrowed_fd(pfd_file.as_raw_fd(), || {
            Ok(OnCloseGuard::new(move || {
                // Simulates `ParcelFileDescriptor.close()` closing the original fd and then
                // invoking `ExternalStorageProvider`'s `OnCloseListener` (MediaStore rescan).
                drop(pfd_file);
                let len = std::fs::metadata(&scan_path).expect("stat saved file").len() as usize;
                scanned_cb.store(len, Ordering::SeqCst);
                closed_cb.store(true, Ordering::SeqCst);
            }))
        })
    }
    .expect("duplicate fd for writer");

    // Verify `FD_CLOEXEC` is set on the duplicated descriptor.
    // SAFETY: `writer.file_mut()` holds a live fd.
    let fd_flags = unsafe { libc::fcntl(writer.file_mut().as_raw_fd(), libc::F_GETFD) };
    assert!(fd_flags >= 0);
    assert_ne!(fd_flags & libc::FD_CLOEXEC, 0, "duplicated fd must set FD_CLOEXEC");

    // Opening the writer must NOT trigger the close listener before bytes are written.
    assert!(!closed.load(Ordering::SeqCst));

    let payload = vec![b'a'; 4_309];
    writer.write_all(&payload).expect("write payload");
    writer.flush().expect("flush payload");

    // Flushing mid-stream must NOT close the guard either (more writes may follow).
    assert!(!closed.load(Ordering::SeqCst));

    drop(writer);

    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(scanned_size.load(Ordering::SeqCst), 4_309);
    assert_eq!(std::fs::read(&tmp.0).expect("read back file"), payload);
}

#[test]
fn duplicated_fd_closes_before_guard_runs_on_drop() {
    let (read_end, write_end) = make_pipe();
    set_nonblocking(&read_end);
    let mut reader = std::fs::File::from(read_end);

    let saw_eof_inside_guard = Arc::new(AtomicBool::new(false));
    let eof_flag = Arc::clone(&saw_eof_inside_guard);

    // SAFETY: `write_end` stays open across `from_borrowed_fd` and moves into the guard.
    let mut writer = unsafe {
        ScopedDocumentFile::from_borrowed_fd(write_end.as_raw_fd(), || {
            Ok(OnCloseGuard::new(move || {
                // Closing the original write fd inside the guard only produces EOF on the pipe
                // if `ScopedDocumentFile` has ALREADY closed the duplicated fd first.
                drop(write_end);
                let mut out = Vec::new();
                match reader.read_to_end(&mut out) {
                    Ok(_) => {
                        assert_eq!(out, b"hello-saf");
                        eof_flag.store(true, Ordering::SeqCst);
                    }
                    Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                        panic!("duplicated write fd was still open when guard dropped");
                    }
                    Err(err) => panic!("unexpected pipe read error: {err}"),
                }
            }))
        })
    }
    .expect("duplicate pipe write end");

    writer.write_all(b"hello-saf").expect("write to pipe");
    drop(writer);

    assert!(saw_eof_inside_guard.load(Ordering::SeqCst));
}

#[test]
fn guard_creation_failure_closes_duplicated_fd_before_returning() {
    let (read_end, write_end) = make_pipe();
    set_nonblocking(&read_end);
    let mut reader = std::fs::File::from(read_end);

    // SAFETY: `write_end` is a valid open pipe fd.
    let err = unsafe {
        ScopedDocumentFile::<()>::from_borrowed_fd(write_end.as_raw_fd(), || {
            Err(io::Error::other("simulated NewGlobalRef failure"))
        })
    }
    .err()
    .expect("expected make_guard error");
    assert_eq!(err.kind(), io::ErrorKind::Other);

    // Closing the original fd immediately yields EOF only if the duplicated fd was already closed.
    drop(write_end);
    let mut buf = [0u8; 8];
    let n = reader.read(&mut buf).expect("pipe must be at EOF with no leaked duplicate fd");
    assert_eq!(n, 0);
}

#[test]
fn invalid_raw_fd_fails_without_invoking_guard_constructor() {
    let called = AtomicBool::new(false);
    // SAFETY: negative fd is rejected before borrowing.
    let err = unsafe {
        ScopedDocumentFile::<()>::from_borrowed_fd(-1, || {
            called.store(true, Ordering::SeqCst);
            Ok(())
        })
    }
    .err()
    .expect("negative fd must fail");
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    assert!(!called.load(Ordering::SeqCst));
}

#[test]
fn reader_and_read_range_keep_guard_alive_until_drop() {
    let tmp = TempFilePath::new("read-range");
    std::fs::write(&tmp.0, b"0123456789abcdef").expect("seed file");

    let pfd_file = std::fs::File::open(&tmp.0).expect("open backing file");
    let closed = Arc::new(AtomicBool::new(false));
    let closed_cb = Arc::clone(&closed);

    // SAFETY: `pfd_file` stays open across `from_borrowed_fd` and moves into the guard.
    let mut doc = unsafe {
        ScopedDocumentFile::from_borrowed_fd(pfd_file.as_raw_fd(), || {
            Ok(OnCloseGuard::new(move || {
                drop(pfd_file);
                closed_cb.store(true, Ordering::SeqCst);
            }))
        })
    }
    .expect("duplicate fd for reader");

    assert!(!closed.load(Ordering::SeqCst));
    let slice = crate::file_dialog::read_file_range(doc.file_mut(), 4, 6).expect("read range");
    assert_eq!(slice, b"456789");
    assert!(!closed.load(Ordering::SeqCst));

    let mut rest = Vec::new();
    doc.read_to_end(&mut rest).expect("read tail");
    assert_eq!(rest, b"abcdef");
    assert!(!closed.load(Ordering::SeqCst));

    drop(doc);
    assert!(closed.load(Ordering::SeqCst));
}
