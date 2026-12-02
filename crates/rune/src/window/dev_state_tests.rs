use std::cell::RefCell;
use std::ffi::OsStr;
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use super::*;
use crate::app::dev_state::{DESKTOP_MAX_FILE_BYTES, MAX_RAW_BYTES};
use crate::{App, AppSpec, Cx, Env, el};

fn temp_state_path(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let seq = NEXT.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "rune-dev-state-test-{}-{}-{seq}",
        std::process::id(),
        label
    ));
    let _ = std::fs::create_dir_all(&dir);
    dir.join("dev-state.bin")
}

struct CleanupDir(PathBuf);

impl Drop for CleanupDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn parse_env_helpers_ignore_absent_empty_and_non_loopback_values() {
    assert_eq!(parse_snapshot_path(None), None);
    assert_eq!(parse_snapshot_path(Some(OsStr::new(""))), None);
    assert_eq!(
        parse_snapshot_path(Some(OsStr::new("state.bin"))),
        Some(PathBuf::from("state.bin"))
    );

    assert_eq!(parse_control_addr(None), None);
    assert_eq!(parse_control_addr(Some(OsStr::new(""))), None);
    assert_eq!(parse_control_addr(Some(OsStr::new("not-an-addr"))), None);
    assert_eq!(
        parse_control_addr(Some(OsStr::new("192.0.2.10:18744"))),
        None,
        "non-loopback control addresses must be rejected"
    );
    assert_eq!(
        parse_control_addr(Some(OsStr::new("127.0.0.1:18744"))),
        Some("127.0.0.1:18744".parse().unwrap())
    );
    assert_eq!(
        parse_control_addr(Some(OsStr::new("[::1]:18744"))),
        Some("[::1]:18744".parse().unwrap())
    );
}

#[test]
fn write_and_take_snapshot_file_round_trips_and_consumes_once() {
    let path = temp_state_path("roundtrip");
    let _cleanup = CleanupDir(path.parent().unwrap().to_path_buf());

    assert!(take_snapshot_file(&path).is_empty());
    assert!(write_snapshot_file(
        &path,
        &[("main", b"page=2;draft=hello"), ("inspector", b"open=1")]
    ));
    assert!(path.is_file());

    // First read restores both windows and immediately removes the handoff file.
    let first = take_snapshot_file(&path);
    assert_eq!(first.get("main").map(Vec::as_slice), Some(&b"page=2;draft=hello"[..]));
    assert_eq!(first.get("inspector").map(Vec::as_slice), Some(&b"open=1"[..]));
    assert!(!path.exists(), "snapshot file must be consumed once on startup");

    // Second read sees nothing.
    assert!(take_snapshot_file(&path).is_empty());
}

#[test]
fn take_snapshot_file_ignores_and_removes_corrupt_truncated_and_oversized_files() {
    let path = temp_state_path("corrupt");
    let _cleanup = CleanupDir(path.parent().unwrap().to_path_buf());

    // Arbitrary garbage bytes.
    std::fs::write(&path, b"not a valid rune dev state file").unwrap();
    assert!(take_snapshot_file(&path).is_empty());
    assert!(!path.exists(), "corrupt file must be deleted so it does not repeat");

    // Valid snapshot with one flipped byte fails BLAKE3 verification.
    assert!(write_snapshot_file(&path, &[("main", b"payload")]));
    let mut bytes = std::fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    std::fs::write(&path, &bytes).unwrap();
    assert!(take_snapshot_file(&path).is_empty());
    assert!(!path.exists());

    // Truncated file.
    assert!(write_snapshot_file(&path, &[("main", b"payload")]));
    let bytes = std::fs::read(&path).unwrap();
    std::fs::write(&path, &bytes[..bytes.len() - 2]).unwrap();
    assert!(take_snapshot_file(&path).is_empty());
    assert!(!path.exists());

    // Oversized file (> DESKTOP_MAX_FILE_BYTES) is rejected and deleted.
    let oversized = vec![b'x'; DESKTOP_MAX_FILE_BYTES + 128];
    std::fs::write(&path, &oversized).unwrap();
    assert!(take_snapshot_file(&path).is_empty());
    assert!(!path.exists(), "oversized file must be deleted so it does not repeat");

    // Attempting to write an oversized payload clears any stale snapshot and returns false.
    assert!(write_snapshot_file(&path, &[("main", b"fresh")]));
    let too_big = vec![0x5Au8; MAX_RAW_BYTES + 1];
    assert!(!write_snapshot_file(&path, &[("main", &too_big)]));
    assert!(!path.exists(), "oversized write must clear stale handoff file");
}

#[cfg(debug_assertions)]
#[test]
fn desktop_startup_runs_restore_after_init_and_before_setup_and_first_view() {
    #[derive(Default)]
    struct State {
        order: Rc<RefCell<Vec<&'static str>>>,
        tab: u32,
        input: String,
    }

    let path = temp_state_path("order");
    let _cleanup = CleanupDir(path.parent().unwrap().to_path_buf());

    assert!(write_snapshot_file(&path, &[("main", b"4:typed text")]));
    let mut pending = take_snapshot_file(&path);
    assert!(!path.exists());

    let order = Rc::new(RefCell::new(Vec::new()));
    let init_order = Rc::clone(&order);
    let restore_order = Rc::clone(&order);

    let mut spec = AppSpec::new(
        "DesktopDevStateOrder",
        (320.0, 200.0),
        State::default,
        |s: &State, _cx: &mut Cx<State>| {
            s.order.borrow_mut().push("view");
            assert_eq!(s.tab, 4, "first view must observe restored tab");
            assert_eq!(s.input, "typed text", "first view must observe restored input");
            el()
        },
    );
    spec.setup = Some(|s: &mut State, _wake| {
        s.order.borrow_mut().push("setup");
        assert_eq!(s.tab, 4, "setup must observe restored tab");
        assert_eq!(s.input, "typed text", "setup must observe restored input");
    });

    let app = App::new(spec)
        .init(move || {
            init_order.borrow_mut().push("init");
            State {
                order: Rc::clone(&init_order),
                tab: 0,
                input: String::new(),
            }
        })
        .dev_state(
            |s| format!("{}:{}", s.tab, s.input).into_bytes(),
            move |s, bytes| {
                restore_order.borrow_mut().push("restore");
                if let Ok(text) = String::from_utf8(bytes)
                    && let Some((tab, input)) = text.split_once(':')
                {
                    s.tab = tab.parse().unwrap_or(0);
                    s.input = input.to_owned();
                }
            },
        );

    let (spec, state, _shared, runtime, dev_state) =
        init_state_with_dev_state(app, None, pending.remove("main"));
    let wake: crate::Waker = Arc::new(|| {});
    let mut rt = crate::tooling::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(false, 1.0),
        wake,
        Some(runtime),
    );
    assert_eq!(*order.borrow(), vec!["init", "restore", "setup"]);

    rt.frame(0.0);
    assert_eq!(*order.borrow(), vec!["init", "restore", "setup", "view"]);

    // Mutate state and verify save captures the updated state cleanly.
    rt.state.tab = 9;
    rt.state.input = "after edit".into();
    let saved = dev_state.expect("dev_state retained").save(&rt.state);
    assert_eq!(saved, b"9:after edit");
}

#[cfg(debug_assertions)]
#[test]
fn dev_state_bridge_handles_control_save_handshake_and_relaunch_restore() {
    let path = temp_state_path("bridge-handshake");
    let _cleanup = CleanupDir(path.parent().unwrap().to_path_buf());

    // Simulate the dev launcher binding a loopback control listener.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    // Channel simulating EventLoopProxy<WakeEvent> delivering SaveTrigger to the UI thread.
    let (ui_tx, ui_rx) = mpsc::channel::<SaveTrigger>();
    let wake: Arc<dyn Fn(SaveTrigger) -> bool + Send + Sync> =
        Arc::new(move |trigger| ui_tx.send(trigger).is_ok());

    let mut bridge = DevStateBridge::start(path.clone(), Some(addr), wake);

    // Accept the app's background control connection on the launcher thread and send SAVE.
    let launcher = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream.set_read_timeout(Some(Duration::from_secs(3))).unwrap();
        stream.write_all(b"SAVE
").unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream);
        let mut reply = String::new();
        reader.read_line(&mut reply).unwrap();
        reply
    });

    // UI thread receives SaveTrigger::Save, runs save(&state) in memory, and enqueues off-thread write.
    let trigger = ui_rx
        .recv_timeout(Duration::from_secs(3))
        .expect("control thread must wake UI thread on SAVE");
    match trigger {
        SaveTrigger::Save(ack) => {
            assert!(!bridge.saved_for_restart());
            bridge.enqueue_save(vec![("main".to_owned(), b"route=/settings;draft=abc".to_vec())], ack);
            assert!(bridge.saved_for_restart());
        }
        SaveTrigger::SaveAndExit => panic!("expected Save, got SaveAndExit"),
    }

    let reply = launcher.join().unwrap();
    assert_eq!(reply, "OK
", "launcher must receive OK after atomic snapshot write completes");
    bridge.shutdown();

    // Simulated relaunch consumes the snapshot once and recovers exact bytes.
    let restored = take_snapshot_file(&path);
    assert_eq!(
        restored.get("main").map(Vec::as_slice),
        Some(&b"route=/settings;draft=abc"[..])
    );
    assert!(!path.exists());
}
