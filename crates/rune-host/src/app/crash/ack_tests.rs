use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::format::{MAX_REPORT_FILE_BYTES, RawCrash, write_report};
use super::{
    CrashKind, MAX_CRASH_REPORTS, acknowledge_crash_report_in, peek_crash_reports_in,
    take_crash_reports_in,
};

static TEMP_SEQ: AtomicU64 = AtomicU64::new(1);

struct TempDir(PathBuf);

impl TempDir {
    fn new(label: &str) -> Self {
        let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-crash-ack-test-{label}-{}-{seq}",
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

fn write_signal_report(dir: &Path, name: &str, signal: i32) {
    let mut buf = [0u8; 512];
    let len = write_report(
        &mut buf,
        &RawCrash {
            kind: CrashKind::Signal(signal),
            fault_address: None,
            backend: None,
            frame_stage: None,
            exc_name: &[],
            exc_reason: &[],
            pcs: &[],
            modules: None,
        },
    );
    std::fs::write(dir.join(name), &buf[..len]).unwrap();
}

#[test]
fn unacked_reports_survive_and_acked_reports_are_deleted() {
    let dir = TempDir::new("retry");
    let keep = dir.0.join("notes.txt");
    std::fs::write(&keep, b"keep me").unwrap();

    write_signal_report(&dir.0, "crash-00000000000000000010-1.report", 10);
    write_signal_report(&dir.0, "crash-00000000000000000011-1.report", 11);
    write_signal_report(&dir.0, "crash-00000000000000000012-1.report", 12);

    // Simulate a first launch where saving the first report succeeds, the second fails, and the
    // remaining handles are dropped without acknowledging.
    let first = peek_crash_reports_in(&dir.0);
    let kinds: Vec<_> = first.iter().map(|p| p.report.kind).collect();
    assert_eq!(
        kinds,
        vec![
            CrashKind::Signal(10),
            CrashKind::Signal(11),
            CrashKind::Signal(12),
        ]
    );
    assert!(first[0].acknowledge().unwrap());
    // Double-acknowledging the same handle is a safe no-op.
    assert!(!first[0].acknowledge().unwrap());
    drop(first);

    // Next launch sees only the two unacknowledged reports, still oldest-first.
    let second = peek_crash_reports_in(&dir.0);
    let kinds: Vec<_> = second.iter().map(|p| p.report.kind).collect();
    assert_eq!(kinds, vec![CrashKind::Signal(11), CrashKind::Signal(12)]);

    // Acknowledge by ID after moving the parsed report out of the handle.
    let second_id = second[0].id().to_owned();
    let moved_report = second.into_iter().next().unwrap().report;
    assert_eq!(moved_report.kind, CrashKind::Signal(11));
    assert!(acknowledge_crash_report_in(&dir.0, &second_id).unwrap());
    // Stale ID returns Ok(false) without affecting remaining reports.
    assert!(!acknowledge_crash_report_in(&dir.0, &second_id).unwrap());

    // Existing auto-drain API still consumes the last remaining report and deletes it.
    let drained = take_crash_reports_in(&dir.0);
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].kind, CrashKind::Signal(12));
    assert!(peek_crash_reports_in(&dir.0).is_empty());
    assert!(keep.exists());
}

#[test]
fn peek_caps_at_max_and_discards_malformed_and_oversized() {
    let dir = TempDir::new("cap");
    let malformed = dir.0.join("crash-00000000000000000001-1.report");
    let oversized = dir.0.join("crash-00000000000000000002-1.report");
    std::fs::write(&malformed, b"not a valid report").unwrap();
    std::fs::write(
        &oversized,
        vec![b'x'; (MAX_REPORT_FILE_BYTES + 1) as usize],
    )
    .unwrap();

    for i in 0..7 {
        write_signal_report(
            &dir.0,
            &format!("crash-{:020}-1.report", 10 + i),
            100 + i,
        );
    }

    let first = peek_crash_reports_in(&dir.0);
    assert_eq!(first.len(), MAX_CRASH_REPORTS);
    assert!(!malformed.exists());
    assert!(!oversized.exists());

    for pending in &first {
        assert!(pending.acknowledge().unwrap());
    }

    let second = peek_crash_reports_in(&dir.0);
    let kinds: Vec<_> = second.iter().map(|p| p.report.kind).collect();
    assert_eq!(kinds, vec![CrashKind::Signal(105), CrashKind::Signal(106)]);
}

#[test]
fn acknowledge_rejects_traversal_invalid_and_stale_ids() {
    let root = TempDir::new("safety");
    let crash_dir = root.0.join("crashes");
    let nested_dir = crash_dir.join("sub");
    std::fs::create_dir_all(&nested_dir).unwrap();

    let outside = root.0.join("crash-00000000000000000001-1.report");
    let nested = nested_dir.join("crash-00000000000000000002-1.report");
    let unrelated = crash_dir.join("notes.txt");
    let dir_named_report = crash_dir.join("crash-00000000000000000003-1.report");
    let weird_name = crash_dir.join("crash-bad.name.report");

    write_signal_report(&root.0, "crash-00000000000000000001-1.report", 1);
    write_signal_report(&nested_dir, "crash-00000000000000000002-1.report", 2);
    std::fs::write(&unrelated, b"keep").unwrap();
    std::fs::create_dir(&dir_named_report).unwrap();
    write_signal_report(&crash_dir, "crash-bad.name.report", 4);

    let abs_outside = outside.to_string_lossy().into_owned();
    let too_long = format!("crash-{}.report", "a".repeat(200));
    let rejected = [
        "",
        "notes.txt",
        "crash-.report",
        "crash-report",
        "crash-1.txt",
        "../crash-00000000000000000001-1.report",
        "..\\crash-00000000000000000001-1.report",
        "crash-../crash-00000000000000000001-1.report",
        "crash-..\\crash-00000000000000000001-1.report",
        "sub/crash-00000000000000000002-1.report",
        "sub\\crash-00000000000000000002-1.report",
        "crash-bad.name.report",
        "crash-1:stream.report",
        "crash-1.report:stream",
        "crash-1\0.report",
        "crash-1.report ",
        "crash-1.report.",
        "crash-00000000000000000003-1.report", // directory, not a regular file
        "crash-00000000000000000999-1.report", // stale / nonexistent
        abs_outside.as_str(),
        too_long.as_str(),
    ];

    for id in rejected {
        assert!(
            !acknowledge_crash_report_in(&crash_dir, id).unwrap(),
            "expected rejection for id {id:?}"
        );
    }

    assert!(peek_crash_reports_in(&crash_dir).is_empty());
    assert!(outside.exists());
    assert!(nested.exists());
    assert!(unrelated.exists());
    assert!(dir_named_report.is_dir());
    assert!(weird_name.exists());

    // Missing directory is also a safe no-op.
    let missing = root.0.join("does-not-exist");
    assert!(peek_crash_reports_in(&missing).is_empty());
    assert!(!acknowledge_crash_report_in(&missing, "crash-00000000000000000001-1.report").unwrap());
}

#[cfg(unix)]
#[test]
fn peek_and_acknowledge_ignore_symlinks() {
    let root = TempDir::new("symlink");
    let crash_dir = root.0.join("crashes");
    std::fs::create_dir_all(&crash_dir).unwrap();

    let target = root.0.join("outside.report");
    write_signal_report(&root.0, "outside.report", 11);

    let link_name = "crash-00000000000000000001-1.report";
    let link = crash_dir.join(link_name);
    std::os::unix::fs::symlink(&target, &link).unwrap();

    assert!(peek_crash_reports_in(&crash_dir).is_empty());
    assert!(!acknowledge_crash_report_in(&crash_dir, link_name).unwrap());
    assert!(target.exists());
    assert!(std::fs::symlink_metadata(&link).unwrap().file_type().is_symlink());
}
