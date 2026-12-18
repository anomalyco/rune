use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::Duration;

use crate::linux::LinuxBackend;
use crate::linux::client::{ConnSlot, new_test_conn, take_joinable};
use crate::linux::ssip::SsipEndpoint;
use crate::machine::SpeechEngine;
use crate::{SpeechEvent, SpeechOptions, SpeechState};

static SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

fn temp_sock_path(tag: &str) -> PathBuf {
    let seq = SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("rune-speech-client-{tag}-{}-{seq}.sock", std::process::id()))
}

fn write_reply(writer: &mut UnixStream, bytes: &[u8]) {
    let _ok = writer.write_all(bytes).is_ok();
    let _ok = writer.flush().is_ok();
}

fn make_test_engine(sock_path: &std::path::Path, timeout_ms: u64) -> (Arc<SpeechEngine>, Arc<LinuxBackend>) {
    let holder: Arc<OnceLock<Arc<LinuxBackend>>> = Arc::new(OnceLock::new());
    let h = holder.clone();
    let ep = SsipEndpoint::Unix(sock_path.to_string_lossy().into_owned());
    let engine = SpeechEngine::new(None, move |sink| {
        let b = LinuxBackend::with_endpoint_and_timeout_arc(ep, Duration::from_millis(timeout_ms), sink);
        let _ok = h.set(b.clone()).is_ok();
        b
    });
    let backend = holder.get().expect("backend initialized").clone();
    (engine, backend)
}

fn wait_until_finished(handle: &thread::JoinHandle<()>) {
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    while !handle.is_finished() && rune_core::time::now() < deadline {
        thread::sleep(Duration::from_millis(2));
    }
    assert!(handle.is_finished(), "thread did not finish in time");
}

fn wait_all_retired_finished(slot: &Mutex<ConnSlot>) {
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    loop {
        if slot.lock().expect("slot lock").retired.iter().all(|h| h.is_finished()) {
            return;
        }
        assert!(rune_core::time::now() < deadline, "retired workers did not finish in time");
        thread::sleep(Duration::from_millis(2));
    }
}

fn wait_until(
    engine: &SpeechEngine,
    budget: Duration,
    pred: impl Fn(&[SpeechEvent]) -> bool,
) -> Vec<SpeechEvent> {
    let deadline = rune_core::time::now() + budget;
    let mut collected = Vec::new();
    while rune_core::time::now() < deadline {
        collected.extend(engine.take_events());
        if pred(&collected) {
            break;
        }
        thread::sleep(Duration::from_millis(5));
    }
    collected.extend(engine.take_events());
    collected
}

#[test]
fn linux_worker_take_joinable_drains_only_finished_other_handles() {
    // Case A: calling worker is itself in `slot.retired` alongside finished handles and a live peer.
    let slot = Arc::new(Mutex::new(ConnSlot::default()));
    let f1 = thread::spawn(|| {});
    let f2 = thread::spawn(|| {});
    wait_until_finished(&f1);
    wait_until_finished(&f2);
    let (f1_id, f2_id) = (f1.thread().id(), f2.thread().id());

    let (peer_tx, peer_rx) = mpsc::channel::<()>();
    let peer = thread::spawn(move || { let _ok = peer_rx.recv_timeout(Duration::from_secs(3)).is_ok(); });
    let peer_id = peer.thread().id();

    let (arm_tx, arm_rx) = mpsc::channel::<()>();
    let (step2_tx, step2_rx) = mpsc::channel::<()>();
    let (done_tx, done_rx) = mpsc::channel::<()>();
    let (done2_tx, done2_rx) = mpsc::channel::<()>();
    let s = slot.clone();
    let worker = thread::spawn(move || {
        assert!(arm_rx.recv_timeout(Duration::from_secs(3)).is_ok());
        let drained = take_joinable(&mut s.lock().expect("slot lock"));
        let drained_ids: Vec<_> = drained.iter().map(|h| h.thread().id()).collect();
        assert_eq!(drained_ids, vec![f1_id, f2_id]);
        for h in drained { h.join().expect("join finished handle"); }

        // While `peer` is still running, a second call returns nothing.
        assert!(take_joinable(&mut s.lock().expect("slot lock")).is_empty());
        let _ok = done_tx.send(()).is_ok();

        // After `peer` finishes, the worker reaps `peer` while keeping itself deferred.
        assert!(step2_rx.recv_timeout(Duration::from_secs(3)).is_ok());
        let drained2 = take_joinable(&mut s.lock().expect("slot lock"));
        let drained2_ids: Vec<_> = drained2.iter().map(|h| h.thread().id()).collect();
        assert_eq!(drained2_ids, vec![peer_id]);
        for h in drained2 { h.join().expect("join finished peer"); }
        let _ok = done2_tx.send(()).is_ok();
    });
    let worker_id = worker.thread().id();
    slot.lock().expect("slot lock").retired = vec![f1, worker, peer, f2];
    let _ok = arm_tx.send(()).is_ok();
    assert!(done_rx.recv_timeout(Duration::from_secs(3)).is_ok());

    {
        let guard = slot.lock().expect("slot lock");
        let kept_ids: Vec<_> = guard.retired.iter().map(|h| h.thread().id()).collect();
        assert_eq!(kept_ids, vec![worker_id, peer_id]);
    }
    let _ok = peer_tx.send(()).is_ok();
    {
        let deadline = rune_core::time::now() + Duration::from_secs(3);
        loop {
            let done = slot.lock().expect("slot lock").retired.iter()
                .find(|h| h.thread().id() == peer_id)
                .is_some_and(|h| h.is_finished());
            if done { break; }
            assert!(rune_core::time::now() < deadline);
            thread::sleep(Duration::from_millis(2));
        }
    }
    let _ok = step2_tx.send(()).is_ok();
    assert!(done2_rx.recv_timeout(Duration::from_secs(3)).is_ok());
    let final_retired = take_joinable(&mut slot.lock().expect("slot lock"));
    assert_eq!(final_retired.len(), 1);
    assert_eq!(final_retired[0].thread().id(), worker_id);
    for h in final_retired { h.join().expect("join worker"); }
    assert!(slot.lock().expect("slot lock").retired.is_empty());

    // Case B: calling worker is `active.writer` while `slot.retired` holds a finished handle and a live peer.
    let slot_b = Arc::new(Mutex::new(ConnSlot::default()));
    let f3 = thread::spawn(|| {});
    wait_until_finished(&f3);
    let f3_id = f3.thread().id();
    let (p2_tx, p2_rx) = mpsc::channel::<()>();
    let p2 = thread::spawn(move || { let _ok = p2_rx.recv_timeout(Duration::from_secs(3)).is_ok(); });
    let p2_id = p2.thread().id();
    let (arm_b_tx, arm_b_rx) = mpsc::channel::<()>();
    let (done_b_tx, done_b_rx) = mpsc::channel::<()>();
    let sb = slot_b.clone();
    let active_worker = thread::spawn(move || {
        assert!(arm_b_rx.recv_timeout(Duration::from_secs(3)).is_ok());
        let drained = take_joinable(&mut sb.lock().expect("slot lock"));
        let ids: Vec<_> = drained.iter().map(|h| h.thread().id()).collect();
        assert_eq!(ids, vec![f3_id]);
        for h in drained { h.join().expect("join f3"); }
        let _ok = done_b_tx.send(()).is_ok();
    });
    let (sock, _peer_sock) = UnixStream::pair().expect("pair");
    let (mut conn, _rx, _disc) = new_test_conn(sock);
    conn.writer = Some(active_worker);
    {
        let mut g = slot_b.lock().expect("slot lock");
        g.active = Some(conn);
        g.retired = vec![f3, p2];
    }
    let _ok = arm_b_tx.send(()).is_ok();
    assert!(done_b_rx.recv_timeout(Duration::from_secs(3)).is_ok());
    let active_h = slot_b.lock().expect("slot lock").active.as_mut().and_then(|c| c.writer.take()).expect("writer");
    active_h.join().expect("join active worker");
    {
        let g = slot_b.lock().expect("slot lock");
        assert_eq!(g.retired.len(), 1);
        assert_eq!(g.retired[0].thread().id(), p2_id);
    }
    let _ok = p2_tx.send(()).is_ok();
    for h in take_joinable(&mut slot_b.lock().expect("slot lock")) { h.join().expect("join p2"); }
}

#[test]
fn linux_worker_driven_reconnects_bound_and_reap_retired_handles() {
    const FAIL_COUNT: usize = 6;
    let sock_path = temp_sock_path("worker-reconnect-reap");
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");

    let (engine, backend) = make_test_engine(&sock_path, 300);
    let conn_slot = backend.conn_slot().clone();
    let peak_retired = Arc::new(AtomicUsize::new(0));
    let peak = peak_retired.clone();
    let (start_tx, start_rx) = mpsc::channel::<()>();

    let server = thread::spawn(move || {
        for idx in 0..FAIL_COUNT {
            let (stream, _) = listener.accept().expect("accept failing conn");
            let mut writer = stream.try_clone().expect("clone writer");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.starts_with("SET SELF CLIENT_NAME") {
                    write_reply(&mut writer, b"208 OK\r\n");
                } else if trimmed == "LIST SYNTHESIS_VOICES" {
                    write_reply(&mut writer, b"249-Mock\ten_US\tnone\r\n249 OK\r\n");
                } else if trimmed == "SPEAK" {
                    if idx == 0 {
                        assert!(start_rx.recv_timeout(Duration::from_secs(3)).is_ok());
                    }
                    let len = conn_slot.lock().expect("slot lock").retired.len();
                    peak.fetch_max(len, Ordering::Relaxed);
                    wait_all_retired_finished(&conn_slot);
                    // Drop the connection mid-SPEAK so writer_loop fails and reconnects on-worker.
                    break;
                } else {
                    write_reply(&mut writer, b"200 OK\r\n");
                }
            }
            drop(writer);
            drop(reader);
        }

        // Final healthy connection serves 2 utterances; utterance 2 is dispatched on `reader_loop`
        // via `on_finished` -> `ensure_connected()` fast path, reaping the last retired pair.
        let (stream, _) = listener.accept().expect("accept healthy conn");
        let mut writer = stream.try_clone().expect("clone healthy writer");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut in_data = false;
        let mut msg_id = 100u64;
        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if in_data {
                if trimmed == "." {
                    in_data = false;
                    wait_all_retired_finished(&conn_slot);
                    msg_id += 1;
                    let resp = format!(
                        "225-{msg_id}\r\n225 OK MESSAGE QUEUED\r\n\
                         701-{msg_id}\r\n701-1\r\n701 BEGIN\r\n\
                         702-{msg_id}\r\n702-1\r\n702 END\r\n"
                    );
                    write_reply(&mut writer, resp.as_bytes());
                }
                continue;
            }
            if trimmed.starts_with("SET SELF CLIENT_NAME") {
                write_reply(&mut writer, b"208 OK\r\n");
            } else if trimmed == "LIST SYNTHESIS_VOICES" {
                write_reply(&mut writer, b"249-Mock\ten_US\tnone\r\n249 OK\r\n");
            } else if trimmed == "SPEAK" {
                in_data = true;
                write_reply(&mut writer, b"230 OK\r\n");
            } else if trimmed == "QUIT" {
                write_reply(&mut writer, b"231 BYE\r\n");
                break;
            } else {
                write_reply(&mut writer, b"200 OK\r\n");
            }
        }
    });

    let opts = SpeechOptions::new();
    let _first = engine.speak("u0".into(), &opts);
    let mut expected_finished = Vec::new();
    for i in 1..FAIL_COUNT {
        let _id = engine.enqueue(format!("u{i}"), &opts);
    }
    expected_finished.push(engine.enqueue("ok1".into(), &opts));
    expected_finished.push(engine.enqueue("ok2".into(), &opts));
    let _ok = start_tx.send(()).is_ok();

    let events = wait_until(&engine, Duration::from_secs(5), |evs| {
        expected_finished.iter().all(|target| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if id == target))
        })
    });

    let failed_count = events.iter().filter(|e| matches!(e, SpeechEvent::Failed { .. })).count();
    let finished_count = events.iter().filter(|e| matches!(e, SpeechEvent::Finished { .. })).count();
    assert_eq!(failed_count, FAIL_COUNT);
    assert_eq!(finished_count, 2);
    assert_eq!(engine.state(), SpeechState::Idle);

    // Before any external `ensure_connected()` or `shutdown()`, workers must have bounded and
    // reaped all retired handles from the `FAIL_COUNT` reconnects.
    let peak_seen = peak_retired.load(Ordering::Relaxed);
    assert!(
        peak_seen <= 2,
        "expected worker-driven reconnects to keep retired handles bounded (<= 2), saw peak {peak_seen}"
    );
    let remaining = backend.conn_slot().lock().expect("slot lock").retired.len();
    assert_eq!(
        remaining, 0,
        "expected reader_loop fast-path reconnect to reap remaining retired handles, found {remaining}"
    );

    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}
