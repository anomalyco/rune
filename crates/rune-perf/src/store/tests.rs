use super::*;
use crate::{Frame, Outcome, Recorder};
use std::{
    path::PathBuf,
    sync::{Arc, atomic::AtomicU64, mpsc::sync_channel},
};

struct TempDir {
    path: PathBuf,
}

impl TempDir {
    fn new() -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let base = std::env::temp_dir();
        std::fs::create_dir_all(&base)?;
        let pid = std::process::id();
        for _ in 0..1024 {
            let seq = NEXT.fetch_add(1, Relaxed);
            let path = base.join(format!("rune-perf-test-{pid}-{seq}"));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self { path }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            "failed to create unique temp directory",
        ))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        // Ignore cleanup errors (e.g. already removed); `.ok()` satisfies `let_underscore_must_use`.
        std::fs::remove_dir_all(&self.path).ok();
    }
}

fn parse_slice(bytes: &[u8]) -> Value {
    rune_json::parse_owned(std::str::from_utf8(bytes).unwrap()).unwrap()
}

fn frame(at_ms: u64) -> Sample {
    Sample { at_ms, frame: Frame::new(0, at_ms, Outcome::Drawn).update_ms(300.0).render_ms(1.0) }
}

#[test]
fn writer_publishes_snapshot_and_bounded_incidents_even_when_hook_is_full() {
    let dir = TempDir::new().unwrap();
    let (tx, rx) = sync_channel(1);
    let config = Config::new(dir.path(), "fixture").build("1.0").incidents(tx);
    let health = Health::default();
    let mut w = Writer::new(&config, crate::now(), &health);
    for n in 0..40 {
        let mut s = frame(n * 2000);
        s.frame.window = n;
        w.accept(s);
    }
    w.snapshot();
    assert_eq!(w.incidents, 40);
    assert_eq!(w.hook_dropped, 39);
    assert!(rx.try_recv().unwrap().is_file());
    let files: Vec<_> = std::fs::read_dir(dir.path()).unwrap().map(|e| e.unwrap()).collect();
    assert_eq!(files.iter().filter(|e| e.file_name().to_string_lossy().starts_with("perf-incident-")).count(), 16);
    for e in files.iter().filter(|e| e.path().extension().is_some_and(|s| s == "json")) {
        let bytes = std::fs::read(e.path()).unwrap();
        assert!(bytes.len() <= INCIDENT_BYTES);
        parse_slice(&bytes);
    }
    let snapshot = parse_slice(&std::fs::read(dir.path().join("perf.json")).unwrap());
    assert_eq!(snapshot.get("frames").and_then(|v| v.get("total")).and_then(Value::as_u64), Some(40));
    assert_eq!(snapshot.get("version").and_then(Value::as_str), Some("1.0"));
    assert!(snapshot.get("frames").and_then(|v| v.get("ui_allocated_bytes")).is_some_and(Value::is_null));
    assert_eq!(snapshot.get("write_errors").and_then(Value::as_u64), Some(0));
}

#[test]
fn logs_rotate_and_failed_writes_are_visible() {
    let dir = TempDir::new().unwrap();
    let mut log = Log { dir: dir.path(), file: None, size: 0, limit: 128 };
    for n in 0_u64..50 { log.append(&obj([kv("seq", n)])).unwrap(); }
    for name in ["perf.log", "perf.log.1"] {
        let text = std::fs::read_to_string(dir.path().join(name)).unwrap();
        assert!(text.len() <= 128);
        for line in text.lines() { rune_json::parse_owned(line).unwrap(); }
    }
    // Simulate a prior partial write with stale in-memory size accounting.
    std::fs::write(dir.path().join("perf.log"), vec![b' '; 125]).unwrap();
    log.size = 0;
    log.file = None;
    log.append(&obj([kv("seq", 51_u64)])).unwrap();
    assert!(std::fs::metadata(dir.path().join("perf.log")).unwrap().len() <= 128);
    assert_eq!(std::fs::metadata(dir.path().join("perf.log.1")).unwrap().len(), 125);
    let config = Config::new(dir.path().join("absent"), "fixture");
    let health = Health::default();
    let mut w = Writer::new(&config, crate::now(), &health);
    w.snapshot();
    assert!(health.errors.load(Relaxed) >= 1);
    assert!(atomic_json(dir.path(), "big.json", &Value::from("oversize"), 1).is_err());
}

#[test]
fn replacement_wait_is_cancellable_without_touching_owner_files() {
    let dir = TempDir::new().unwrap();
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.path().join(".perf.lock")).unwrap();
    lock.lock().unwrap();
    let recorder = Recorder::start(Config::new(dir.path(), "replacement")).unwrap();
    for _ in 0..1000 { recorder.record(Frame::default()); }
    assert!(recorder.dropped_samples() >= 744);
    recorder.shutdown().unwrap();
    assert!(!dir.path().join("perf.json").exists());
}

#[test]
fn replacement_acquires_after_old_owner_releases() {
    let dir = TempDir::new().unwrap();
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.path().join(".perf.lock")).unwrap();
    lock.lock().unwrap();
    let (tx, rx) = sync_channel(1);
    let config = Config::new(dir.path(), "replacement").incidents(tx);
    let recorder = Recorder::start(config).unwrap();
    recorder.record(frame(0).frame);
    drop(lock);
    let path = rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert!(path.is_file());
    recorder.shutdown().unwrap();
    let snapshot = parse_slice(&std::fs::read(dir.path().join("perf.json")).unwrap());
    assert_eq!(snapshot.get("frames").and_then(|v| v.get("total")).and_then(Value::as_u64), Some(1));
}

#[test]
fn dropped_recorder_cancels_lock_wait() {
    let dir = TempDir::new().unwrap();
    let lock = OpenOptions::new().create(true).truncate(false).read(true).write(true).open(dir.path().join(".perf.lock")).unwrap();
    lock.lock().unwrap();
    let health = Arc::new(Health::default());
    let h = health.clone();
    let (done, wait) = sync_channel(1);
    let path = dir.path().join(".perf.lock");
    let worker = std::thread::spawn(move || {
        let lock = OpenOptions::new().read(true).write(true).open(path).unwrap();
        done.send(acquire(&lock, &h).unwrap()).unwrap();
    });
    health.stop.store(true, Relaxed);
    assert!(!wait.recv_timeout(Duration::from_secs(5)).unwrap());
    worker.join().unwrap();
}

fn logged_frames(dir: &Path) -> usize {
    ["perf.log.1", "perf.log"].iter()
        .filter_map(|name| std::fs::read_to_string(dir.join(name)).ok())
        .map(|text| text.lines().filter(|l| rune_json::parse_owned(l).unwrap().get("kind").and_then(Value::as_str) == Some("frame")).count())
        .sum()
}

#[test]
fn a_short_burst_waits_for_quiet_and_writes_once() {
    let dir = TempDir::new().unwrap();
    let config = Config::new(dir.path(), "fixture");
    let health = Health::default();
    let mut w = Writer::new(&config, crate::now(), &health);
    for n in 0..40 { w.accept(frame(n * 100)); }
    assert_eq!(w.lines.len(), 40);
    assert!(w.due.is_some());
    assert!(!dir.path().join("perf.log").exists(), "nothing is written mid-burst");
    w.flush();
    assert_eq!(logged_frames(dir.path()), 40);
}

#[test]
fn a_sustained_burst_holds_a_bounded_backlog_and_loses_no_line() {
    let dir = TempDir::new().unwrap();
    let config = Config::new(dir.path(), "fixture");
    let health = Health::default();
    let mut w = Writer::new(&config, crate::now(), &health);
    let n = MAX_LINES as u64 * 3 + 5;
    for k in 0..n {
        w.accept(frame(k * 100));
        assert!(w.lines.len() < MAX_LINES, "{} lines held after {k} frames", w.lines.len());
    }
    assert_eq!(logged_frames(dir.path()), MAX_LINES * 3, "each full backlog is written as it fills");
    assert!(w.due.is_some(), "the rest still waits for quiet");
    w.flush();
    assert_eq!(logged_frames(dir.path()), n as usize);
    assert_eq!(health.errors.load(Relaxed), 0);
}

#[test]
#[ignore = "manual optimized background cost measurement"]
fn instrumentation_overhead_writer() {
    let dir = TempDir::new().unwrap();
    let config = Config::new(dir.path(), "benchmark");
    let health = Health::default();
    let mut w = Writer::new(&config, crate::now(), &health);
    for n in 0..crate::RECENT { w.stats.accept(frame(n as u64)); }
    let mut times = Vec::new();
    for round in 0..22 {
        let at = crate::now();
        for _ in 0..100 { w.snapshot(); }
        if round > 0 { times.push(at.elapsed().as_secs_f64() * 10.0); }
    }
    println!("METRIC writer_snapshot_ms {}", rune_json::to_string(&crate::stats::percentiles(times)).unwrap());
}
