//! End-to-end `--inspect-socket` tests that drive offscreen GPU headless hosts over a real
//! socket or named pipe.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use rune_json::json;

use super::super::super::try_headless;
use super::*;
use crate::compose::{Compositor, Frame};
use crate::tooling::headless_run;

static SEQ: AtomicUsize = AtomicUsize::new(0);

fn temp_socket_path(tag: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    #[cfg(unix)]
    {
        PathBuf::from(format!(
            "/tmp/rune-hl-insp-{tag}-{}-{n}.sock",
            std::process::id()
        ))
    }
    #[cfg(windows)]
    {
        PathBuf::from(format!(
            r"\\.\pipe\rune-hl-insp-{tag}-{}-{n}",
            std::process::id()
        ))
    }
}

fn temp_file(tag: &str, ext: &str) -> PathBuf {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!(
        "rune-hl-insp-{tag}-{}-{n}.{ext}",
        std::process::id()
    ))
}

struct CleanFile(PathBuf);
impl Drop for CleanFile {
    fn drop(&mut self) {
        std::fs::remove_file(&self.0).ok();
    }
}

struct SocketClient {
    #[cfg(unix)]
    writer: std::os::unix::net::UnixStream,
    #[cfg(unix)]
    reader: BufReader<std::os::unix::net::UnixStream>,
    #[cfg(windows)]
    writer: std::fs::File,
    #[cfg(windows)]
    reader: BufReader<std::fs::File>,
}

impl SocketClient {
    fn connect(path: &std::path::Path, timeout: Duration) -> Self {
        let deadline = crate::time::now() + timeout;
        loop {
            #[cfg(unix)]
            let attempt = std::os::unix::net::UnixStream::connect(path).map(|stream| {
                stream.set_read_timeout(Some(Duration::from_secs(10))).ok();
                stream.set_write_timeout(Some(Duration::from_secs(10))).ok();
                let reader = BufReader::new(stream.try_clone().unwrap());
                Self {
                    writer: stream,
                    reader,
                }
            });
            #[cfg(windows)]
            let attempt = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map(|file| {
                    let reader = BufReader::new(file.try_clone().unwrap());
                    Self {
                        writer: file,
                        reader,
                    }
                });
            match attempt {
                Ok(client) => return client,
                Err(_) if crate::time::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(10));
                }
                Err(err) => panic!("failed to connect to {}: {err}", path.display()),
            }
        }
    }

    fn call(&mut self, req: &Value) -> Value {
        let mut bytes = rune_json::to_vec(req).unwrap();
        bytes.push(b'\n');
        self.writer.write_all(&bytes).unwrap();
        self.writer.flush().unwrap();
        let mut line = String::new();
        self.reader.read_line(&mut line).unwrap();
        rune_json::parse_owned(&line)
            .unwrap_or_else(|e| panic!("invalid JSON reply {line:?}: {e}"))
    }
}

#[test]
fn headless_gpu_realtime_inspect_socket_full_v2_roundtrip() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let sock = temp_socket_path("full");
    let png_full = temp_file("full", "png");
    let png_crop = temp_file("crop", "png");
    let runecap = temp_file("cap", "runecap");
    let _c1 = CleanFile(png_full.clone());
    let _c2 = CleanFile(png_crop.clone());
    let _c3 = CleanFile(runecap.clone());

    let ready_ran = Arc::new(AtomicBool::new(false));
    let ready_hook = Arc::clone(&ready_ran);

    let sock_arg = sock.to_string_lossy().into_owned();
    let host_thread = std::thread::spawn(move || {
        let spec = AppSpec::new(
            "main",
            (200.0, 120.0),
            || CounterState {
                clicks: 0,
                tag: "main-root",
            },
            counter_view,
        );
        let app = App::new(spec).on_ready(move |_| {
            ready_hook.store(true, Ordering::Release);
        });
        let args = Args::parse_from(vec![
            "--realtime".into(),
            "--inspect-socket".into(),
            sock_arg,
            "--size".into(),
            "200x120".into(),
            "--scale".into(),
            "1".into(),
            "--theme".into(),
            "dark".into(),
            "--max-duration".into(),
            "15".into(),
        ]);
        try_headless(app, args)
    });

    let mut client = SocketClient::connect(&sock, Duration::from_secs(10));

    // 1. hello + on_ready verified.
    let hello = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"hello"}));
    assert_eq!(hello["result"]["protocol"], "rune-inspect");
    assert_eq!(hello["result"]["version"], 2);
    assert!(hello["result"]["frame"].as_u64().unwrap() >= 1);
    assert!(
        ready_ran.load(Ordering::Acquire),
        "on_ready must run in headless --inspect-socket"
    );

    // 2. tree + tree.diff.
    let tree = client.call(&json!({"jsonrpc":"2.0","id":2,"method":"tree"}));
    assert_eq!(tree["result"]["window"], "main");
    assert!(tree["result"]["tree"].to_string().contains("btn"));

    let diff0 = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree.diff"}));
    assert_eq!(diff0["result"]["full"], true);
    let rev0 = diff0["result"]["revision"].as_u64().unwrap();

    // 3. action + incremental tree.diff + wait.
    let act = client.call(&json!({
        "jsonrpc":"2.0","id":4,"method":"action",
        "params":{"revision":rev0,"key":"btn","action":"click","awaitFrame":true}
    }));
    assert_eq!(act["result"]["presented"], true);
    let diff1 = client.call(&json!({
        "jsonrpc":"2.0","id":5,"method":"tree.diff",
        "params":{"sinceRevision":rev0}
    }));
    assert_eq!(diff1["result"]["full"], false);
    let waited = client.call(&json!({
        "jsonrpc":"2.0","id":6,"method":"wait",
        "params":{"key":"done","timeout":5}
    }));
    assert_eq!(waited["result"]["matched"], true);

    // 4. virtual clock stepping.
    let clk_on = client.call(&json!({
        "jsonrpc":"2.0","id":7,"method":"clock",
        "params":{"mode":"virtual"}
    }));
    assert_eq!(clk_on["result"]["mode"], "virtual");
    let t0 = clk_on["result"]["t"].as_f64().unwrap();
    let clk_step = client.call(&json!({
        "jsonrpc":"2.0","id":8,"method":"clock",
        "params":{"advance":0.25,"awaitFrame":true}
    }));
    assert_eq!(clk_step["result"]["presented"], true);
    assert!(clk_step["result"]["t"].as_f64().unwrap() >= t0 + 0.249);

    // 5. snap (full and cropped rect).
    let snap = client.call(&json!({
        "jsonrpc":"2.0","id":9,"method":"snap",
        "params":{"path":png_full.to_string_lossy()}
    }));
    assert_eq!(snap["result"]["width"], 200);
    assert_eq!(snap["result"]["height"], 120);
    let bytes = std::fs::read(&png_full).expect("png written");
    assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");

    let snap_crop = client.call(&json!({
        "jsonrpc":"2.0","id":10,"method":"snap",
        "params":{"path":png_crop.to_string_lossy(),"rect":[0,0,50,40]}
    }));
    assert_eq!(snap_crop["result"]["width"], 50);
    assert_eq!(snap_crop["result"]["height"], 40);

    // 6. capture.save.
    let cap = client.call(&json!({
        "jsonrpc":"2.0","id":11,"method":"capture.save",
        "params":{"path":runecap.to_string_lossy()}
    }));
    assert!(cap["result"]["bytes"].as_u64().unwrap() > 0);
    assert!(runecap.exists());

    // 7. QuitRequest shuts down cleanly and cleans up socket.
    let quit = client.call(&json!({
        "jsonrpc":"2.0","id":12,"method":"input",
        "params":{"quit_request":true}
    }));
    assert_eq!(quit["result"]["dispatched"], 1);
    drop(client);

    host_thread
        .join()
        .unwrap()
        .map_err(|e| e.message())
        .expect("headless inspect host exited cleanly");
    #[cfg(unix)]
    assert!(!sock.exists(), "Unix socket must be unlinked on exit");
}

#[test]
fn headless_gpu_inspect_socket_captures_custom_compositor_output() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let sock = temp_socket_path("comp");
    let png_path = temp_file("comp", "png");
    let _clean = CleanFile(png_path.clone());

    struct SolidGreenCompositor;
    impl Compositor<()> for SolidGreenCompositor {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let _pass = f.encoder.begin_render_pass(&rune_gpu::RenderPassDescriptor {
                label: Some("solid-green-inspect-test"),
                color_attachments: &[Some(rune_gpu::RenderPassColorAttachment {
                    view: f.target,
                    depth_slice: None,
                    resolve_target: None,
                    ops: rune_gpu::Operations {
                        load: rune_gpu::LoadOp::Clear(rune_gpu::Color {
                            r: 0.0,
                            g: 1.0,
                            b: 0.0,
                            a: 1.0,
                        }),
                        store: rune_gpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
        }
    }

    let sock_arg = sock.to_string_lossy().into_owned();
    let host_thread = std::thread::spawn(move || {
        let spec = AppSpec::new("main", (64.0, 64.0), || (), |_, _| el().w_full().h_full());
        let app = App::new(spec).compositor(SolidGreenCompositor);
        let args = Args::parse_from(vec![
            "--realtime".into(),
            "--inspect-socket".into(),
            sock_arg,
            "--size".into(),
            "64x64".into(),
            "--scale".into(),
            "1".into(),
            "--max-duration".into(),
            "15".into(),
        ]);
        try_headless(app, args)
    });

    let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
    let snap = client.call(&json!({
        "jsonrpc":"2.0","id":1,"method":"snap",
        "params":{"path":png_path.to_string_lossy()}
    }));
    assert_eq!(snap["result"]["width"], 64);
    assert_eq!(snap["result"]["height"], 64);

    let img = crate::tooling::test_png::open(&png_path).expect("decode snap png");
    let px = img.get_pixel(32, 32).0;
    assert!(
        px[0] <= 2 && px[1] >= 250 && px[2] <= 2 && px[3] == 255,
        "expected compositor green pixel, got {px:?}"
    );

    let quit = client.call(&json!({
        "jsonrpc":"2.0","id":2,"method":"input",
        "params":{"quit_request":true}
    }));
    assert_eq!(quit["result"]["dispatched"], 1);
    drop(client);
    host_thread
        .join()
        .unwrap()
        .map_err(|e| e.message())
        .expect("clean compositor exit");
}

#[test]
fn headless_gpu_inspect_socket_multi_window_and_duration_exit() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let sock = temp_socket_path("multi");
    let png_sec = temp_file("multi-sec", "png");
    let _clean = CleanFile(png_sec.clone());

    let sock_arg = sock.to_string_lossy().into_owned();
    let host_thread = std::thread::spawn(move || {
        let main_spec = AppSpec::new(
            "main",
            (160.0, 100.0),
            || CounterState {
                clicks: 0,
                tag: "main-root",
            },
            counter_view,
        );
        let sec_spec = AppSpec::new(
            "inspector",
            (120.0, 80.0),
            || CounterState {
                clicks: 0,
                tag: "inspector-root",
            },
            counter_view,
        );
        let mut app = App::new(main_spec);
        let _inspector = app.window(crate::WindowSpec::new("inspector", sec_spec));
        let args = Args::parse_from(vec![
            "--realtime".into(),
            "--inspect-socket".into(),
            sock_arg,
            "--scale".into(),
            "1".into(),
            "--duration".into(),
            "15".into(),
        ]);
        try_headless(app, args)
    });

    let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
    let wins = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"windows"}));
    let list = wins["result"]["windows"].as_array().unwrap();
    assert_eq!(list.len(), 2);
    assert!(list.iter().any(|w| w["key"] == "main"));
    assert!(list.iter().any(|w| w["key"] == "inspector"));

    let tree_sec = client.call(&json!({
        "jsonrpc":"2.0","id":2,"method":"tree",
        "params":{"window":"inspector"}
    }));
    assert_eq!(tree_sec["result"]["window"], "inspector");
    assert!(
        tree_sec["result"]["tree"]
            .to_string()
            .contains("inspector-root")
    );

    let snap_sec = client.call(&json!({
        "jsonrpc":"2.0","id":3,"method":"snap",
        "params":{"window":"inspector","path":png_sec.to_string_lossy()}
    }));
    assert_eq!(snap_sec["result"]["window"], "inspector");
    assert_eq!(snap_sec["result"]["width"], 120);
    assert_eq!(snap_sec["result"]["height"], 80);
    assert!(png_sec.exists());

    let quit = client.call(&json!({
        "jsonrpc":"2.0","id":4,"method":"input",
        "params":{"quit_request":true}
    }));
    assert_eq!(quit["result"]["dispatched"], 1);
    drop(client);
    host_thread
        .join()
        .unwrap()
        .map_err(|e| e.message())
        .expect("clean multi-window exit");
}

#[test]
fn headless_gpu_inspect_socket_exits_on_duration_and_cleans_up_socket() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();
    let sock = temp_socket_path("dur");
    let spec = AppSpec::new(
        "main",
        (80.0, 80.0),
        || (),
        |_, _| el().key("root").w_full().h_full(),
    );
    let args = Args::parse_from(vec![
        "--inspect-socket".into(),
        sock.to_string_lossy().into_owned(),
        "--duration".into(),
        "0.15".into(),
        "--scale".into(),
        "1".into(),
    ]);
    try_headless(App::new(spec), args)
        .map_err(|e| e.message())
        .expect("duration-bounded headless inspect exits cleanly");
    #[cfg(unix)]
    assert!(
        !sock.exists(),
        "Unix socket must be unlinked after duration exit"
    );
}

#[test]
fn headless_gpu_inspect_socket_app_handle_wake_polls_visible_and_hidden() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    // 1. Visible window: background AppHandle::wake / wake_urgent runs poll and updates tree
    // with no incoming input/action/snap RPC, and rests without busy-spinning once drained.
    {
        let sock = temp_socket_path("wake-vis");
        let sock_arg = sock.to_string_lossy().into_owned();
        let (ready_tx, ready_rx) = mpsc::channel();
        let host_thread = std::thread::spawn(move || {
            let (app, handle, tx, polls) = make_wake_poll_app(false);
            ready_tx.send((handle, tx, polls)).unwrap();
            let args = Args::parse_from(vec![
                "--realtime".into(),
                "--inspect-socket".into(),
                sock_arg,
                "--size".into(),
                "160x100".into(),
                "--scale".into(),
                "1".into(),
                "--max-duration".into(),
                "15".into(),
            ]);
            try_headless(app, args)
        });

        let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
        let (handle, tx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let tree0 = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"tree"}));
        let frame0 = tree0["result"]["frame"].as_u64().unwrap();
        assert!(tree0["result"]["tree"].to_string().contains("initial"));

        let (rtx, rrx) = mpsc::channel();
        let h_bg = handle.clone();
        let tx_bg = tx.clone();
        let bg = std::thread::spawn(move || {
            tx_bg.send(("bg-woken", rtx)).unwrap();
            h_bg.wake();
        });
        bg.join().unwrap();
        assert_eq!(
            rrx.recv_timeout(Duration::from_secs(3))
                .expect("AppHandle::wake must run AppSpec::poll without socket input"),
            "bg-woken"
        );

        let tree1 = client.call(&json!({"jsonrpc":"2.0","id":2,"method":"tree"}));
        assert!(tree1["result"]["frame"].as_u64().unwrap() > frame0);
        assert!(tree1["result"]["tree"].to_string().contains("bg-woken"));

        let polls_settled = polls.load(Ordering::Acquire);
        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(
            polls.load(Ordering::Acquire),
            polls_settled,
            "host must rest without busy-spinning once wake is drained"
        );

        let (utx, urx) = mpsc::channel();
        tx.send(("bg-urgent", utx)).unwrap();
        handle.wake_urgent();
        assert_eq!(urx.recv_timeout(Duration::from_secs(3)).unwrap(), "bg-urgent");
        let tree2 = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree"}));
        assert!(tree2["result"]["tree"].to_string().contains("bg-urgent"));

        let quit = client.call(&json!({
            "jsonrpc":"2.0","id":4,"method":"input","params":{"quit_request":true}
        }));
        assert_eq!(quit["result"]["dispatched"], 1);
        drop(client);
        host_thread
            .join()
            .unwrap()
            .map_err(|e| e.message())
            .expect("visible wake host exited cleanly");
    }

    // 2. Hidden (windowless) window: AppHandle::wake runs AppSpec::poll while hidden with no
    // socket traffic, does not spin, and showing later renders the state updated while hidden.
    {
        let sock = temp_socket_path("wake-hid");
        let sock_arg = sock.to_string_lossy().into_owned();
        let (ready_tx, ready_rx) = mpsc::channel();
        let host_thread = std::thread::spawn(move || {
            let (app, handle, tx, polls) = make_wake_poll_app(true);
            ready_tx.send((handle, tx, polls)).unwrap();
            let args = Args::parse_from(vec![
                "--realtime".into(),
                "--inspect-socket".into(),
                sock_arg,
                "--scale".into(),
                "1".into(),
                "--max-duration".into(),
                "15".into(),
            ]);
            try_headless(app, args)
        });

        let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
        let (handle, tx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();

        let wins = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"windows"}));
        assert_eq!(wins["result"]["windows"][0]["shown"], false);
        assert_eq!(polls.load(Ordering::Acquire), 0);

        let (htx, hrx) = mpsc::channel();
        let h_bg = handle.clone();
        let bg = std::thread::spawn(move || {
            tx.send(("hidden-woken", htx)).unwrap();
            h_bg.wake();
        });
        bg.join().unwrap();
        assert_eq!(
            hrx.recv_timeout(Duration::from_secs(3))
                .expect("AppHandle::wake must run AppSpec::poll on hidden windows"),
            "hidden-woken"
        );
        assert_eq!(polls.load(Ordering::Acquire), 1);

        std::thread::sleep(Duration::from_millis(80));
        assert_eq!(
            polls.load(Ordering::Acquire),
            1,
            "hidden window must not busy-spin once wake is drained"
        );

        handle.show();
        let waited = client.call(&json!({
            "jsonrpc":"2.0","id":2,"method":"wait",
            "params":{"key":"hidden-woken","timeout":5}
        }));
        assert_eq!(waited["result"]["matched"], true);
        let tree = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"tree"}));
        assert!(tree["result"]["tree"].to_string().contains("hidden-woken"));

        let quit = client.call(&json!({
            "jsonrpc":"2.0","id":4,"method":"input","params":{"quit_request":true}
        }));
        assert_eq!(quit["result"]["dispatched"], 1);
        drop(client);
        host_thread
            .join()
            .unwrap()
            .map_err(|e| e.message())
            .expect("hidden wake host exited cleanly");
    }
}

struct SetupWakeState {
    label: &'static str,
    polls: Arc<AtomicUsize>,
    rx: mpsc::Receiver<WakeMsg>,
    waker_tx: Option<mpsc::Sender<crate::Waker>>,
    sync_wake: bool,
    live: crate::Live<f32>,
}

fn default_setup_wake_state() -> SetupWakeState {
    let (_tx, rx) = mpsc::channel();
    SetupWakeState {
        label: "initial",
        polls: Arc::new(AtomicUsize::new(0)),
        rx,
        waker_tx: None,
        sync_wake: false,
        live: crate::Live::new(1.0),
    }
}

fn setup_wake_init(s: &mut SetupWakeState, waker: crate::Waker) {
    if let Some(tx) = s.waker_tx.take() {
        tx.send(waker.clone()).unwrap();
    }
    if s.sync_wake {
        waker();
    }
}

fn setup_wake_view(s: &SetupWakeState, _: &mut Cx<SetupWakeState>) -> El {
    el().key("setup-wake-root")
        .size(160.0, 100.0)
        .live_scale(&s.live)
        .child(el().key(s.label).size(80.0, 24.0).child(text(s.label)))
}

fn setup_wake_poll(s: &mut SetupWakeState, _clock: f64, _tx: &mut crate::Tx) -> bool {
    s.polls.fetch_add(1, Ordering::AcqRel);
    let mut changed = false;
    while let Ok((next, reply)) = s.rx.try_recv() {
        s.label = next;
        changed = true;
        reply.send(next).ok();
    }
    changed
}

fn make_setup_waker_app(
    windowless: bool,
    sync_wake: bool,
) -> (
    App<SetupWakeState>,
    crate::AppHandle<SetupWakeState>,
    mpsc::Sender<WakeMsg>,
    mpsc::Receiver<crate::Waker>,
    Arc<AtomicUsize>,
    crate::Live<f32>,
) {
    let (tx, rx) = mpsc::channel();
    let (waker_tx, waker_rx) = mpsc::channel();
    let polls = Arc::new(AtomicUsize::new(0));
    let polls_app = Arc::clone(&polls);
    let live = crate::Live::new(1.0);
    let live_app = live.clone();
    let mut spec = AppSpec::new("main", (160.0, 100.0), default_setup_wake_state, setup_wake_view);
    spec.setup = Some(setup_wake_init);
    spec.poll = Some(setup_wake_poll);
    let app = App::new(spec).init(move || SetupWakeState {
        label: "initial",
        polls: polls_app,
        rx,
        waker_tx: Some(waker_tx),
        sync_wake,
        live: live_app,
    });
    let app = if windowless { app.windowless() } else { app };
    let handle = app.handle();
    (app, handle, tx, waker_rx, polls, live)
}

#[test]
fn headless_setup_waker_sets_inspect_woken_and_preserves_live_lane() {
    use crate::tooling::AnyWindowSpecHeadlessExt as _;

    let _opened = OpenedGuard::new();
    let args = Args::parse_from(["--scale", "1"].map(String::from).into());
    let desktop = try_desktop(&args, None).unwrap();
    let wake = HeadlessWake::default();

    let (app_typed, _ht, tx_t, wrx_t, polls_t, live_t) = make_setup_waker_app(false, false);
    let mut w_typed = HostedWindow::from_app(
        "typed".into(), app_typed, WindowOptions::default(), None, false,
        &args, true, true, 1.0, true, wake.clone(),
    ).unwrap();
    step_cpu_frame(&mut w_typed, 0.0);

    let (app_erased, _he, tx_e, wrx_e, polls_e, live_e) = make_setup_waker_app(false, false);
    let erased_spec: crate::AnyWindowSpec = crate::WindowSpec::from_app("erased", app_erased).into();
    let mut w_erased = erased_spec.into_headless(&args, false, false, 1.0, true, wake.clone()).unwrap();
    step_cpu_frame(&mut w_erased, 0.0);

    let (app_hid, _hh, tx_h, wrx_h, polls_h, _live_h) = make_setup_waker_app(true, false);
    let w_hid = HostedWindow::from_app(
        "hidden".into(), app_hid, WindowOptions::default(), None, true,
        &args, false, false, 1.0, true, wake.clone(),
    ).unwrap();

    let (app_sync, _hs, _tx_s, _wrx_s, _polls_s, _live_s) = make_setup_waker_app(false, true);
    let sync_spec: crate::AnyWindowSpec = crate::WindowSpec::from_app("sync", app_sync).into();
    let w_sync = sync_spec.into_headless(&args, false, false, 1.0, true, wake.clone()).unwrap();

    let (w_t, w_e, w_h) = (wrx_t.try_recv().unwrap(), wrx_e.try_recv().unwrap(), wrx_h.try_recv().unwrap());
    let mut pool = WindowPool::new(vec![w_typed, w_erased, w_hid, w_sync], &args, &desktop, 1.0, true, wake.clone()).unwrap();
    pool.drain_all(&args, &desktop, 0.01, None).unwrap();
    assert!(!pool.windows[0].inspect.woken && !pool.windows[1].inspect.woken && !pool.windows[2].inspect.woken);
    assert!(pool.windows[3].inspect.woken, "synchronous setup waker call must latch inspect.woken");
    pool.windows[3].inspect.woken = false;

    for (idx, live, setup_waker, tx, polls, tag) in [
        (0, &live_t, &w_t, &tx_t, &polls_t, "typed-woken"),
        (1, &live_e, &w_e, &tx_e, &polls_e, "erased-woken"),
    ] {
        let _ = wake.wait_timeout(Duration::ZERO);
        let polls_before = polls.load(Ordering::Acquire);
        assert!(live.set(0.75));
        assert!(wake.wait_timeout(Duration::ZERO), "Live update must still notify HeadlessWake");
        pool.drain_all(&args, &desktop, 0.02, None).unwrap();
        assert!(!pool.windows[idx].inspect.woken, "Live update must not trip SharedCore::wake_app");
        assert_eq!(polls.load(Ordering::Acquire), polls_before);
        step_cpu_frame(&mut pool.windows[idx], 0.0);

        let (rtx, rrx) = mpsc::channel();
        tx.send((tag, rtx)).unwrap();
        setup_waker();
        assert!(wake.wait_timeout(Duration::ZERO));
        pool.drain_all(&args, &desktop, 0.03, None).unwrap();
        assert!(pool.windows[idx].inspect.woken);
        pool.drain_all(&args, &desktop, 0.03, None).unwrap();
        assert!(pool.windows[idx].inspect.woken, "repeated drain must preserve pending setup wake");
        step_cpu_frame(&mut pool.windows[idx], 0.0);
        assert_eq!(rrx.try_recv().unwrap(), tag);
        pool.drain_all(&args, &desktop, 0.03, None).unwrap();
        assert!(!pool.windows[idx].inspect.woken, "drained setup wake must not re-arm");
    }

    let now = crate::time::now();
    let mut hid_clock = FrameClock::new(now);
    super::super::pacing::poll_hidden_window(&mut pool.windows[2], &mut hid_clock, now);
    assert_eq!(polls_h.load(Ordering::Acquire), 1);
    let (htx, hrx) = mpsc::channel();
    tx_h.send(("hid-setup", htx)).unwrap();
    w_h();
    pool.drain_all(&args, &desktop, 0.04, None).unwrap();
    assert!(pool.windows[2].inspect.woken);
    assert!(super::super::pacing::window_needs_immediate_work(&pool.windows[2]));
    pool.windows[2].inspect.woken = false;
    super::super::pacing::poll_hidden_window(&mut pool.windows[2], &mut hid_clock, now + Duration::from_millis(50));
    assert_eq!(hrx.try_recv().unwrap(), "hid-setup");
    assert_eq!(polls_h.load(Ordering::Acquire), 2);
}

fn run_visible_setup_waker_case(tag: &'static str, via_erased: bool) {
    use crate::tooling::AnyWindowSpecHeadlessExt as _;

    let sock = temp_socket_path(tag);
    let sock_arg = sock.to_string_lossy().into_owned();
    let (ready_tx, ready_rx) = mpsc::channel();
    let host_thread = std::thread::spawn(move || {
        let (app, _handle, tx, waker_rx, polls, _live) = make_setup_waker_app(false, false);
        ready_tx.send((tx, waker_rx, polls)).unwrap();
        let args = Args::parse_from(vec![
            "--realtime".into(), "--inspect-socket".into(), sock_arg,
            "--size".into(), "160x100".into(), "--scale".into(), "1".into(),
            "--max-duration".into(), "15".into(),
        ]);
        if via_erased {
            let spec: crate::AnyWindowSpec = crate::WindowSpec::from_app("main", app).into();
            spec.headless(args, 1.0)
        } else {
            try_headless(app, args)
        }
    });

    let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
    let (tx, waker_rx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let waker = waker_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let tree0 = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"tree"}));
    let frame0 = tree0["result"]["frame"].as_u64().unwrap();
    assert!(tree0["result"]["tree"].to_string().contains("initial"));

    let (rtx, rrx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send((tag, rtx)).unwrap();
        waker();
    })
    .join()
    .unwrap();

    assert_eq!(
        rrx.recv_timeout(Duration::from_secs(3))
            .expect("setup waker must run AppSpec::poll without socket input"),
        tag
    );

    let waited = client.call(&json!({
        "jsonrpc":"2.0","id":2,"method":"wait","params":{"key":tag,"timeout":5}
    }));
    assert_eq!(waited["result"]["matched"], true, "{tag}: wait must resolve on setup waker: {waited}");
    assert!(waited["result"]["frame"].as_u64().unwrap() > frame0);

    let polls_settled = polls.load(Ordering::Acquire);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(polls.load(Ordering::Acquire), polls_settled, "{tag}: host must rest once setup wake drains");

    let quit = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"input","params":{"quit_request":true}}));
    assert_eq!(quit["result"]["dispatched"], 1);
    drop(client);
    host_thread.join().unwrap().map_err(|e| e.message()).expect("visible setup-waker host exited cleanly");
}

#[test]
fn headless_gpu_inspect_socket_setup_waker_polls_visible_and_hidden() {
    if !crate::render::Gpu::test_adapter_available() {
        return;
    }
    let _turn = headless_run::test_turn();

    run_visible_setup_waker_case("setup-vis-typed", false);
    run_visible_setup_waker_case("setup-vis-erased", true);

    let sock = temp_socket_path("setup-hid");
    let sock_arg = sock.to_string_lossy().into_owned();
    let (ready_tx, ready_rx) = mpsc::channel();
    let host_thread = std::thread::spawn(move || {
        let (app, handle, tx, waker_rx, polls, _live) = make_setup_waker_app(true, false);
        ready_tx.send((handle, tx, waker_rx, polls)).unwrap();
        let args = Args::parse_from(vec![
            "--realtime".into(), "--inspect-socket".into(), sock_arg,
            "--scale".into(), "1".into(), "--max-duration".into(), "15".into(),
        ]);
        try_headless(app, args)
    });

    let mut client = SocketClient::connect(&sock, Duration::from_secs(10));
    let (handle, tx, waker_rx, polls) = ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    let waker = waker_rx.recv_timeout(Duration::from_secs(5)).unwrap();

    let wins = client.call(&json!({"jsonrpc":"2.0","id":1,"method":"windows"}));
    assert_eq!(wins["result"]["windows"][0]["shown"], false);
    assert_eq!(polls.load(Ordering::Acquire), 0);

    let (htx, hrx) = mpsc::channel();
    std::thread::spawn(move || {
        tx.send(("hidden-setup", htx)).unwrap();
        waker();
    })
    .join()
    .unwrap();
    assert_eq!(
        hrx.recv_timeout(Duration::from_secs(3)).expect("setup waker must run poll on hidden windows"),
        "hidden-setup"
    );
    assert_eq!(polls.load(Ordering::Acquire), 1);
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(polls.load(Ordering::Acquire), 1, "hidden window must not busy-spin once setup wake drains");

    handle.show();
    let waited = client.call(&json!({
        "jsonrpc":"2.0","id":2,"method":"wait","params":{"key":"hidden-setup","timeout":5}
    }));
    assert_eq!(waited["result"]["matched"], true);

    let quit = client.call(&json!({"jsonrpc":"2.0","id":3,"method":"input","params":{"quit_request":true}}));
    assert_eq!(quit["result"]["dispatched"], 1);
    drop(client);
    host_thread.join().unwrap().map_err(|e| e.message()).expect("hidden setup-waker host exited cleanly");
}
