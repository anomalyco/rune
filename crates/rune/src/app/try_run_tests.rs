//! In-process and subprocess tests for fallible `App::try_run` / `try_run_windows_with_args`
//! error returns and thread-scoped CLI / headless state isolation (#3763).

use std::path::PathBuf;
use std::sync::{
    Arc, Barrier, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};

use crate::{App, AppSpec, Playground, RunOptions, WindowSpec, el};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "rune-try-run-{tag}-{}-{id}",
            std::process::id(),
        ));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self(path)
    }

    fn join(&self, name: impl AsRef<std::path::Path>) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn scene_app(init_ran: Option<Arc<AtomicBool>>) -> App<u8> {
    fn empty(s: &mut u8) { *s = 1; }
    fn loaded(s: &mut u8) { *s = 2; }
    static SCENES: &[(&str, fn(&mut u8))] = &[("empty", empty), ("loaded", loaded)];
    let spec = AppSpec {
        scenes: SCENES,
        ..AppSpec::new("try-run-test", (120.0, 80.0), || 0u8, |_, _| el().key("root"))
    };
    let app = App::new(spec);
    match init_ran {
        Some(flag) => app.init(move || {
            flag.store(true, Ordering::SeqCst);
            0
        }),
        None => app,
    }
}

#[test]
fn invalid_scene_returns_err_without_exiting_or_running_init() {
    let dir = TempDir::new("scene");
    let tree = dir.join("t.json");
    let init_ran = Arc::new(AtomicBool::new(false));
    let err = scene_app(Some(Arc::clone(&init_ran)))
        .args(["--scene", "typo", "--tree", tree.to_str().unwrap()].map(String::from))
        .try_run()
        .expect_err("unknown --scene must return Err");
    assert!(err.contains(r#"no scene "typo""#), "unexpected error: {err}");
    assert!(err.contains("empty, loaded"), "expected scene list in error: {err}");
    assert!(!init_ran.load(Ordering::SeqCst), "invalid scene should fail before init runs");
    assert!(!tree.exists(), "failed run must not write tree file");

    // Non-headless --scene typo also returns Err before opening a window.
    let err_window = scene_app(None)
        .args(["--scene", "typo"].map(String::from))
        .try_run()
        .expect_err("unknown windowed --scene must return Err");
    assert!(err_window.contains(r#"no scene "typo""#), "unexpected error: {err_window}");

    // --html with invalid scene also returns Err without writing output.
    let html = dir.join("out.html");
    let err_html = scene_app(None)
        .args(["--scene", "typo", "--html", html.to_str().unwrap()].map(String::from))
        .try_run()
        .expect_err("unknown --html --scene must return Err");
    assert!(err_html.contains(r#"no scene "typo""#), "unexpected error: {err_html}");
    assert!(!html.exists(), "failed --html run must not write output");
}

#[test]
fn help_returns_ok_without_running_init() {
    let init_ran = Arc::new(AtomicBool::new(false));
    scene_app(Some(Arc::clone(&init_ran)))
        .args(["--help".into()])
        .try_run()
        .expect("--help must return Ok(()) in try_run");
    assert!(!init_ran.load(Ordering::SeqCst), "--help must not initialize app state");

    let factory_ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&factory_ran);
    crate::try_run_windows_with_args(RunOptions::default(), ["--help".into()], move |_| {
        flag.store(true, Ordering::SeqCst);
        Vec::<crate::AnyWindowSpec>::new()
    })
    .expect("--help must return Ok(()) in try_run_windows_with_args");
    assert!(!factory_ran.load(Ordering::SeqCst), "--help must not invoke window factory");
}

#[test]
fn invalid_cli_flags_and_scripts_return_err() {
    let dir = TempDir::new("flags");
    let missing_script = dir.join("missing.json");
    let bad_json = dir.join("bad.json");
    std::fs::write(&bad_json, "{ not json").unwrap();
    let bad_event = dir.join("bad_event.json");
    std::fs::write(&bad_event, r#"[{"t": 0.1, "type": "bogus-event"}]"#).unwrap();
    let no_backdrop = dir.join("no-backdrop.png");
    let tree = dir.join("t.json");

    let missing_s = missing_script.to_str().unwrap();
    let bad_json_s = bad_json.to_str().unwrap();
    let bad_event_s = bad_event.to_str().unwrap();
    let no_backdrop_s = no_backdrop.to_str().unwrap();
    let tree_s = tree.to_str().unwrap();

    let cases: &[(&[&str], &str)] = &[
        (&["--size"], "needs a value"),
        (&["--tree", "--scene", "on"], "--tree needs a value"),
        (&["--size", "not-a-size"], "--size is WxH"),
        (&["--scale", "0"], "--scale is a number above 0"),
        (&["--fps", "abc"], "not a number"),
        (&["--fps", "0"], "--fps must be finite"),
        (&["--variant", "1"], "--variant needs --playground"),
        (&["--crop", "1,2"], "--crop is x,y,w,h"),
        (&["--keys-theme", "neon"], "--keys-theme"),
        (&["--html-widths", "0,-5"], "--html-widths"),
        (&["--tree-at", "not-a-time", "--tree", tree_s], "--tree-at"),
        (&["--settle"], "--settle needs --snap, --tree, --video, --out, --strip or --frames"),
        (&["--scroll-bars", "never"], "--scroll-bars"),
        (&["--font-smoothing", "invalid"], "--font-smoothing"),
        (&["--script", missing_s, "--tree", tree_s], "missing.json"),
        (&["--script", bad_json_s, "--tree", tree_s], "bad.json"),
        (&["--script", bad_event_s, "--tree", tree_s], "unknown event type bogus-event"),
        (&["--window-script", missing_s], "missing.json"),
        (&["--desktop", no_backdrop_s, "--tree", tree_s], "no-backdrop.png"),
        (&["--desktop", no_backdrop_s, "--size", "100x80", "--list-scenes"], "--list-scenes"),
    ];

    for &(argv, needle) in cases {
        let Err(err) = scene_app(None).args(argv.iter().map(|s| (*s).to_owned())).try_run() else {
            panic!("expected Err for {argv:?}");
        };
        assert!(err.contains(needle), "argv={argv:?}: expected {needle:?} in {err:?}");
    }

    let pg_err = scene_app(None)
        .playground(Playground::new())
        .args(["--playground", "nope", "--tree", tree_s].map(String::from))
        .try_run()
        .expect_err("unknown --playground story must return Err");
    assert!(pg_err.contains(r#"no story "nope""#), "unexpected playground error: {pg_err}");
}

#[test]
fn try_run_windows_with_args_returns_err_for_outer_and_per_window_arg_errors() {
    let dir = TempDir::new("win-args");
    let tree = dir.join("t.json");

    let factory_ran = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&factory_ran);
    let err = crate::try_run_windows_with_args(
        RunOptions::default(),
        ["--size", "bad"].map(String::from),
        move |_| {
            flag.store(true, Ordering::SeqCst);
            Vec::<crate::AnyWindowSpec>::new()
        },
    )
    .expect_err("bad outer args must return Err");
    assert!(err.contains("--size is WxH"), "unexpected error: {err}");
    assert!(!factory_ran.load(Ordering::SeqCst), "bad outer args must not invoke factory");

    let scene_err = crate::try_run_windows_with_args(
        RunOptions::default(),
        ["--scene", "typo", "--tree", tree.to_str().unwrap()].map(String::from),
        |_| [WindowSpec::from_app("main", scene_app(None))],
    )
    .expect_err("bad --scene must return Err");
    assert!(scene_err.contains(r#"no scene "typo""#), "unexpected error: {scene_err}");

    let child_err = crate::try_run_windows_with_args(
        RunOptions::default(),
        ["--tree", tree.to_str().unwrap()].map(String::from),
        |_| [WindowSpec::from_app("main", scene_app(None).args(["--scale", "0"].map(String::from)))],
    )
    .expect_err("bad per-window args must return Err");
    assert!(child_err.contains("--scale is a number above 0"), "unexpected error: {child_err}");
}

#[test]
fn scoped_extra_args_and_headless_state_isolate_runs_and_restore_on_unwind() {
    std::thread::spawn(|| {
        let _turn = crate::app::headless_run::test_turn();
        let dir = TempDir::new("scoped");
        rune_core::headless::set_headless_for_thread(Some(false));
        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(Some(false));
        assert!(!crate::credentials::headless_runtime_noted());
        assert!(!rune_core::headless::is_headless());
        #[cfg(feature = "media")]
        assert!(!crate::audio::is_headless_audio());
        assert!(crate::app::headless_run().is_none());
        assert!(crate::displays().is_empty());

        let run_html = |name: &str, extra: &[&str]| -> (Vec<String>, bool, bool) {
            let out = dir.join(name);
            let seen = Arc::new(Mutex::new(None));
            let seen_in = Arc::clone(&seen);
            let mut argv = vec!["--html".to_owned(), out.to_str().unwrap().to_owned()];
            argv.extend(extra.iter().map(|s| (*s).to_owned()));
            App::new(AppSpec::new("scoped", (80.0, 40.0), || 0u8, |_, _| el().key("root")))
                .init(move || {
                    #[cfg(feature = "media")]
                    let audio_headless = crate::audio::is_headless_audio();
                    #[cfg(not(feature = "media"))]
                    let audio_headless = true;
                    *seen_in.lock().unwrap() = Some((
                        crate::extra_args().to_vec(),
                        crate::credentials::headless_runtime_noted(),
                        audio_headless,
                    ));
                    0
                })
                .args(argv)
                .try_run()
                .expect("html export should succeed");
            assert!(out.exists(), "html output should exist");
            let observed = seen.lock().unwrap().take().expect("init ran");
            assert!(!crate::credentials::headless_runtime_noted(), "headless runtime flag must restore");
            #[cfg(feature = "media")]
            assert!(!crate::audio::is_headless_audio(), "headless audio override must restore to Some(false)");
            assert!(crate::app::headless_run().is_none(), "headless_run must restore");
            assert!(crate::displays().is_empty(), "virtual displays must restore");
            observed
        };

        assert_eq!(run_html("a.html", &["--alpha", "1"]), (vec!["--alpha".into(), "1".into()], true, true));
        assert_eq!(run_html("b.html", &["--beta", "2"]), (vec!["--beta".into(), "2".into()], true, true));
        assert_eq!(run_html("c.html", &[]), (Vec::new(), true, true));

        // Failed run also restores all scoped state.
        let tree = dir.join("fail.json");
        let _err = scene_app(None)
            .args(["--scene", "typo", "--tree", tree.to_str().unwrap(), "--gamma", "3"].map(String::from))
            .try_run()
            .expect_err("expected scene error");
        assert!(!crate::credentials::headless_runtime_noted());
        #[cfg(feature = "media")]
        assert!(!crate::audio::is_headless_audio());
        assert!(crate::app::headless_run().is_none());
        assert!(crate::displays().is_empty());

        // Panic inside init unwinds cleanly and restores every guard.
        let panic_out = dir.join("panic.html");
        let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            App::new(AppSpec::new("panic", (80.0, 40.0), || 0u8, |_, _| el()))
                .init(|| -> u8 {
                    assert_eq!(crate::extra_args(), ["--delta", "4"].as_slice());
                    assert!(crate::credentials::headless_runtime_noted());
                    assert!(rune_core::headless::is_headless());
                    #[cfg(feature = "media")]
                    assert!(crate::audio::is_headless_audio());
                    panic!("deliberate unwind inside try_run");
                })
                .args(["--html", panic_out.to_str().unwrap(), "--delta", "4"].map(String::from))
                .try_run()
        }));
        assert!(caught.is_err(), "panic must propagate out of try_run");
        assert!(!crate::credentials::headless_runtime_noted(), "headless runtime must restore after unwind");
        assert!(!rune_core::headless::is_headless(), "rune_core headless must restore after unwind");
        #[cfg(feature = "media")]
        assert!(!crate::audio::is_headless_audio(), "headless audio must restore after unwind");
        assert!(crate::app::headless_run().is_none(), "headless_run must restore after unwind");
        assert!(crate::displays().is_empty(), "virtual displays must restore after unwind");

        // Next run sees its own extra args, not the unwound run's args.
        assert_eq!(run_html("d.html", &["--epsilon", "5"]), (vec!["--epsilon".into(), "5".into()], true, true));

        #[cfg(feature = "media")]
        crate::audio::set_headless_audio_for_thread(None);
        rune_core::headless::set_headless_for_thread(None);
    })
    .join()
    .expect("scoped isolation thread panicked");
}

#[test]
fn parallel_try_run_threads_isolate_extra_args() {
    let dir = Arc::new(TempDir::new("parallel"));
    let barrier = Arc::new(Barrier::new(4));
    let handles: Vec<_> = (0..4)
        .map(|idx| {
            let dir = Arc::clone(&dir);
            let barrier = Arc::clone(&barrier);
            std::thread::spawn(move || {
                #[cfg(feature = "media")]
                crate::audio::set_headless_audio_for_thread(Some(false));
                let out = dir.join(format!("w{idx}.html"));
                let tag = format!("worker-{idx}");
                let seen = Arc::new(Mutex::new(Vec::<String>::new()));
                let seen_in = Arc::clone(&seen);
                let b = Arc::clone(&barrier);
                App::new(AppSpec::new("par", (60.0, 30.0), || 0u8, |_, _| el()))
                    .init(move || {
                        b.wait();
                        *seen_in.lock().unwrap() = crate::extra_args().to_vec();
                        b.wait();
                        0
                    })
                    .args(["--html".into(), out.to_str().unwrap().to_owned(), "--tag".into(), tag.clone()])
                    .try_run()
                    .expect("parallel html run should succeed");
                assert_eq!(*seen.lock().unwrap(), vec!["--tag".to_owned(), tag]);
                #[cfg(feature = "media")]
                assert!(!crate::audio::is_headless_audio());
                assert!(!crate::credentials::headless_runtime_noted());
                #[cfg(feature = "media")]
                crate::audio::set_headless_audio_for_thread(None);
            })
        })
        .collect();
    for h in handles {
        h.join().expect("parallel worker panicked");
    }
}

#[test]
fn finish_try_start_maps_help_to_ok_and_errors_to_err() {
    use crate::app::{StartError, finish_try_start};
    assert_eq!(finish_try_start(Ok(())), Ok(()));
    assert_eq!(finish_try_start(Err(StartError::Help)), Ok(()));
    assert_eq!(
        finish_try_start(Err(StartError::Headless("bad flag".into()))),
        Err("bad flag".into()),
    );
    assert_eq!(
        finish_try_start(Err(StartError::Window("no display".into()))),
        Err("no display".into()),
    );
    assert_eq!(
        finish_try_start(Err(StartError::CheckFailed("loop check failed: 2 steps differ".into()))),
        Err("loop check failed: 2 steps differ".into()),
    );
}

const CHILD_MODE_ENV: &str = "RUNE_TRY_RUN_CHILD_MODE";
const CHILD_SCRIPT_ENV: &str = "RUNE_TRY_RUN_CHILD_SCRIPT";

#[test]
fn child_app_run_exit_codes() {
    let Some(mode) = std::env::var_os(CHILD_MODE_ENV) else { return };
    let _turn = crate::app::headless_run::test_turn();
    crate::app::with_process_exit_allowed(|| match mode.to_string_lossy().as_ref() {
        "help" => scene_app(None).args(["--help".into()]).run(),
        "bad-flag" => scene_app(None).args(["--size".into(), "bad".into()]).run(),
        "bad-scene" => {
            let dir = TempDir::new("child-scene");
            let tree = dir.join("t.json");
            scene_app(None)
                .args(["--scene", "typo", "--tree", tree.to_str().unwrap()].map(String::from))
                .run();
        }
        "script-timeout" => {
            struct LoggedState;
            impl Drop for LoggedState {
                fn drop(&mut self) {
                    eprintln!("QUIT_LOG:drop");
                }
            }
            let script = std::env::var_os(CHILD_SCRIPT_ENV).expect("script path env");
            let script = script.to_string_lossy().into_owned();
            App::new(AppSpec::new("child-timeout", (100.0, 60.0), || LoggedState, |_, _| el().key("root")))
                .on_quit(|_, _| eprintln!("QUIT_LOG:on_quit"))
                .on_quit_cleanup(std::time::Duration::from_secs(5), |_, tok, _| {
                    std::thread::spawn(move || {
                        std::thread::sleep(std::time::Duration::from_millis(25));
                        eprintln!("QUIT_LOG:cleanup_done");
                        tok.finish();
                    });
                })
                .args(["--script", &script, "--at", "0.1", "--fps", "10", "--scale", "1"].map(String::from))
                .run();
        }
        "check-failed" => {
            crate::app::finish_start(Err(crate::app::StartError::CheckFailed(
                "loop check failed: synthetic".into(),
            )));
        }
        other => panic!("unknown child mode: {other}"),
    });
}

#[test]
fn app_run_preserves_exit_codes_in_child_process() {
    let exe = std::env::current_exe().expect("test binary path");
    let run_mode = |mode: &str, script: Option<&std::path::Path>| {
        let mut cmd = std::process::Command::new(&exe);
        cmd.args(["app::try_run_tests::child_app_run_exit_codes", "--exact", "--nocapture"])
            .env(CHILD_MODE_ENV, mode);
        if let Some(path) = script {
            cmd.env(CHILD_SCRIPT_ENV, path);
        }
        cmd.output().expect("spawn child test")
    };

    let help = run_mode("help", None);
    assert_eq!(help.status.code(), Some(0), "stderr: {}", String::from_utf8_lossy(&help.stderr));
    assert!(String::from_utf8_lossy(&help.stderr).contains("--snap"));

    let bad_flag = run_mode("bad-flag", None);
    assert_eq!(bad_flag.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&bad_flag.stderr));
    assert!(String::from_utf8_lossy(&bad_flag.stderr).contains("--size is WxH"));

    let bad_scene = run_mode("bad-scene", None);
    assert_eq!(bad_scene.status.code(), Some(2), "stderr: {}", String::from_utf8_lossy(&bad_scene.stderr));
    assert!(String::from_utf8_lossy(&bad_scene.stderr).contains(r#"no scene "typo""#));

    if crate::render::Gpu::test_adapter_available() {
        let dir = TempDir::new("child-timeout");
        let script = dir.join("script.json");
        std::fs::write(&script, r#"[{"t": 0.0, "type": "tap", "key": "missing", "wait_s": 0.05}]"#).unwrap();
        let timeout = run_mode("script-timeout", Some(&script));
        let stderr = String::from_utf8_lossy(&timeout.stderr);
        assert_eq!(timeout.status.code(), Some(2), "stderr: {stderr}");
        assert!(stderr.contains(r#"no element with key "missing" after 0.05 s"#), "stderr: {stderr}");
        let events: Vec<&str> = stderr
            .lines()
            .filter_map(|line| line.strip_prefix("QUIT_LOG:"))
            .collect();
        assert_eq!(events, vec!["on_quit", "cleanup_done", "drop"], "stderr: {stderr}");
    }

    let check_failed = run_mode("check-failed", None);
    assert_eq!(check_failed.status.code(), Some(3), "stderr: {}", String::from_utf8_lossy(&check_failed.stderr));
    assert!(
        !String::from_utf8_lossy(&check_failed.stderr).contains("synthetic"),
        "exit 3 must not duplicate stderr already printed by report_run_summary",
    );
}