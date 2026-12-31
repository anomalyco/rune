use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use super::format::{MAX_REPORT_FILE_BYTES, RawCrash, write_report};
use super::{
    CrashKind, MAX_CRASH_REPORTS, PendingCrashReport, pending_crash_reports_in,
    take_crash_reports_in,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rcp-{label}-{}-{seq}",
            std::process::id()
        ));
        drop(std::fs::remove_dir_all(&path));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        drop(std::fs::remove_dir_all(&self.0));
    }
}

fn write_signal_report(dir: &std::path::Path, stamp: u64, signal: i32, reason: &[u8]) -> PathBuf {
    let mut buf = [0u8; 512];
    let len = write_report(
        &mut buf,
        &RawCrash {
            kind: CrashKind::Signal(signal),
            fault_address: None,
            backend: None,
            frame_stage: None,
            exc_name: &[],
            exc_reason: reason,
            pcs: &[],
            modules: None,
        },
    );
    let path = dir.join(format!("crash-{stamp:020}-1.report"));
    std::fs::write(&path, &buf[..len]).unwrap();
    path
}

#[test]
fn pending_crash_report_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PendingCrashReport>();
}

#[test]
fn pending_keeps_files_until_acknowledged_and_retries_remaining() {
    let dir = TempDir::new("retry");
    let keep = dir.0.join("notes.txt");
    std::fs::write(&keep, b"keep me").unwrap();

    let malformed = dir.0.join("crash-00000000000000000001-1.report");
    std::fs::write(&malformed, b"garbage").unwrap();
    let oversized = dir.0.join("crash-00000000000000000002-1.report");
    std::fs::write(&oversized, vec![b'x'; (MAX_REPORT_FILE_BYTES + 1) as usize]).unwrap();

    let mut report_paths = Vec::new();
    for i in 0..7 {
        report_paths.push(write_signal_report(&dir.0, 10 + i as u64, 100 + i, b"secret"));
    }

    // First pass: simulate failing on the very first write before acknowledging anything.
    {
        let first = pending_crash_reports_in(&dir.0);
        assert_eq!(first.len(), MAX_CRASH_REPORTS);
        let codes: Vec<_> = first.iter().map(|p| p.report().kind).collect();
        assert_eq!(
            codes,
            vec![
                CrashKind::Signal(100),
                CrashKind::Signal(101),
                CrashKind::Signal(102),
                CrashKind::Signal(103),
                CrashKind::Signal(104),
            ]
        );
        // Malformed and oversized reports are discarded; unrelated and valid files remain.
        assert!(!malformed.exists());
        assert!(!oversized.exists());
        assert!(keep.exists());
        for path in &report_paths {
            assert!(path.exists(), "valid report should stay on disk before ack");
        }
    }

    // Second pass: retry sees the exact same oldest batch, sanitizes and acks the first two, then
    // aborts on the third without acknowledging the rest.
    {
        let mut second = pending_crash_reports_in(&dir.0);
        assert_eq!(second.len(), MAX_CRASH_REPORTS);
        assert_eq!(second[0].as_ref().kind, CrashKind::Signal(100));
        assert_eq!(second[0].report().exception_reason.as_deref(), Some("secret"));
        second[0].report_mut().exception_reason = None;
        assert_eq!(second[0].report().exception_reason, None);

        let mut iter = second.into_iter();
        iter.next().unwrap().acknowledge().unwrap();
        iter.next().unwrap().acknowledge().unwrap();
        // Drop remaining handles unacknowledged.
    }

    assert!(!report_paths[0].exists());
    assert!(!report_paths[1].exists());
    for path in &report_paths[2..] {
        assert!(path.exists(), "unacknowledged report should stay on disk");
    }

    // Third pass: picks up the remaining five reports oldest-first and acknowledges all of them.
    let third = pending_crash_reports_in(&dir.0);
    let codes: Vec<_> = third.iter().map(|p| p.report().kind).collect();
    assert_eq!(
        codes,
        vec![
            CrashKind::Signal(102),
            CrashKind::Signal(103),
            CrashKind::Signal(104),
            CrashKind::Signal(105),
            CrashKind::Signal(106),
        ]
    );
    for pending in third {
        pending.acknowledge().unwrap();
    }

    assert!(pending_crash_reports_in(&dir.0).is_empty());
    assert!(keep.exists());
}

#[test]
fn acknowledge_is_idempotent_when_file_was_already_removed() {
    let dir = TempDir::new("idempotent");
    let path = write_signal_report(&dir.0, 1, 6, b"");

    let mut pending = pending_crash_reports_in(&dir.0);
    assert_eq!(pending.len(), 1);
    let item = pending.pop().unwrap();

    // Simulate another call (`take_crash_reports_in`) removing the file before `acknowledge`.
    let taken = take_crash_reports_in(&dir.0);
    assert_eq!(taken.len(), 1);
    assert!(!path.exists());

    item.acknowledge().expect("missing file should be treated as already acknowledged");
}

#[test]
fn acknowledge_propagates_non_not_found_io_error() {
    let dir = TempDir::new("ack-err");
    let path = write_signal_report(&dir.0, 1, 6, b"");

    let mut pending = pending_crash_reports_in(&dir.0);
    assert_eq!(pending.len(), 1);
    let item = pending.pop().unwrap();

    // Replace the file with a directory so `remove_file` fails with a non-NotFound error even
    // when tests run as root.
    std::fs::remove_file(&path).unwrap();
    std::fs::create_dir(&path).unwrap();

    let err = item
        .acknowledge()
        .expect_err("removing a directory with remove_file must return an error");
    assert_ne!(err.kind(), std::io::ErrorKind::NotFound);
    assert!(path.is_dir());
}

#[test]
fn pending_skips_directories_and_symlinks_without_deleting_them() {
    let dir = TempDir::new("nf");
    let subdir = dir.0.join("crash-00000000000000000001-1.report");
    std::fs::create_dir(&subdir).unwrap();

    #[cfg(unix)]
    let (outside, link, broken_link, sock_path, _listener) = {
        let outside = TempDir::new("sym");
        let target = write_signal_report(&outside.0, 2, 11, b"");
        let link = dir.0.join("crash-00000000000000000002-1.report");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let broken_link = dir.0.join("crash-00000000000000000003-1.report");
        std::os::unix::fs::symlink(outside.0.join("missing.report"), &broken_link).unwrap();

        // Keep the path short for Unix `sun_path` limits (~104 bytes on macOS).
        let sock_path = dir.0.join("crash-4.report");
        let listener = std::os::unix::net::UnixListener::bind(&sock_path).unwrap();
        (outside, link, broken_link, sock_path, listener)
    };

    let valid = write_signal_report(&dir.0, 10, 6, b"");

    let pending = pending_crash_reports_in(&dir.0);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].report().kind, CrashKind::Signal(6));
    assert!(subdir.is_dir());
    assert!(valid.exists());
    #[cfg(unix)]
    {
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert!(outside.0.join("crash-00000000000000000002-1.report").exists());
        assert!(broken_link.symlink_metadata().unwrap().file_type().is_symlink());
        let sock_meta = sock_path.symlink_metadata().unwrap();
        assert!(!sock_meta.file_type().is_file());
    }
}

#[test]
fn pending_returns_empty_for_missing_directory() {
    let dir = TempDir::new("missing");
    let nonexistent = dir.0.join("does-not-exist");
    assert!(pending_crash_reports_in(&nonexistent).is_empty());
}
