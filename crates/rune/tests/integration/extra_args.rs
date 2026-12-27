//! `rune::extra_args()` is ready before any `App` or window exists.

const CHILD: &str = "RUNE_EXTRA_ARGS_CHILD";

/// Runs in a child process with Rune and app flags after libtest's own: nothing has parsed
/// the arguments yet when it asks for its extras.
#[test]
fn child_reads_extras_before_run() {
    if std::env::var_os(CHILD).is_none() { return; }
    let extra = rune::extra_args();
    assert!(extra.ends_with(&["--scale", "2", "--doc", "a.txt"].map(String::from)), "args after -- are forwarded untouched: {extra:?}");
    assert!(!extra.iter().any(|a| a == "--"), "bare -- separator is consumed: {extra:?}");
}

#[test]
fn extra_args_are_ready_before_any_window() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["extra_args::child_reads_extras_before_run", "--exact", "--", "--scale", "2", "--doc", "a.txt"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "the child read its extras before run (status={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status,
    );
}

#[test]
fn tooling_flags_match_build_profile() {
    let list = rune::tooling::flags();
    assert_eq!(list, rune::tooling::Args::flags());
    if cfg!(any(feature = "tooling", feature = "hot", debug_assertions)) {
        assert!(!list.is_empty());
        assert!(list.iter().any(|f| f.name == "--snap"));
    } else {
        assert!(list.is_empty());
    }
}

const TRY_RUN_CHILD: &str = "RUNE_TRY_RUN_EXTRA_CHILD";

#[test]
fn child_try_run_does_not_latch_process_extra_args() {
    if std::env::var_os(TRY_RUN_CHILD).is_none() { return; }
    let dir = std::env::temp_dir().join(format!("rune-int-try-run-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let html = dir.join("out.html");
    let tree = dir.join("t.json");

    // Failed scene, bad flag, and --help must all return without exiting or latching EXTRA.
    let err = rune::App::new(rune::AppSpec::new("int", (80.0, 40.0), || (), |_, _| rune::el()))
        .args(["--scene", "typo", "--tree", tree.to_str().unwrap(), "--leaked-fail"].map(String::from))
        .try_run()
        .expect_err("unknown scene must return Err");
    assert!(err.contains(r#"no scene "typo""#), "{err}");
    rune::App::new(rune::AppSpec::new("int", (80.0, 40.0), || (), |_, _| rune::el()))
        .args(["--help".into()])
        .try_run()
        .expect("--help must return Ok(())");

    // Successful headless try_run sees only its own extra args and clears headless_run on return.
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let seen_in = std::sync::Arc::clone(&seen);
    rune::App::new(rune::AppSpec::new("int", (80.0, 40.0), || (), |_, _| rune::el()))
        .init(move || { *seen_in.lock().unwrap() = rune::extra_args().to_vec(); })
        .args(["--html", html.to_str().unwrap(), "--scoped-only"].map(String::from))
        .try_run()
        .expect("html try_run should succeed");
    assert_eq!(*seen.lock().unwrap(), vec!["--scoped-only".to_owned()]);
    assert!(rune::tooling::headless_run().is_none(), "headless_run must stay cleared after try_run");

    // Process-wide extra_args() is still unlatched and reads the child's own argv.
    let process_extra = rune::extra_args();
    assert!(process_extra.ends_with(&["--doc".to_string(), "a.txt".to_string()]), "{process_extra:?}");
    assert!(!process_extra.iter().any(|a| a == "--scoped-only" || a == "--leaked-fail"), "{process_extra:?}");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn try_run_leaves_process_extra_args_unlatched() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["extra_args::child_try_run_does_not_latch_process_extra_args", "--exact", "--", "--scale", "2", "--doc", "a.txt"])
        .env(TRY_RUN_CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child try_run test failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status,
    );
}

const SET_EXTRA_CHILD: &str = "RUNE_SET_EXTRA_ARGS_CHILD";

#[test]
fn child_set_extra_args_populates_before_run() {
    if std::env::var_os(SET_EXTRA_CHILD).is_none() { return; }
    let expected = vec![
        "--server".to_owned(),
        "http://127.0.0.1:4096".to_owned(),
        "--theme".to_owned(),
        "dark".to_owned(),
        "--help".to_owned(),
    ];
    rune::tooling::set_extra_args(expected.clone());
    rune::tooling::set_extra_args(vec!["--ignored".to_owned()]);
    assert_eq!(rune::extra_args(), expected.as_slice());
}

#[test]
fn set_extra_args_populates_extra_args_before_run() {
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["extra_args::child_set_extra_args_populates_before_run", "--exact", "--", "--scale", "2", "--doc", "a.txt"])
        .env(SET_EXTRA_CHILD, "1")
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        out.status.success() && stdout.contains("1 passed"),
        "child set_extra_args test failed (status={:?}):\nstdout:\n{stdout}\nstderr:\n{stderr}",
        out.status,
    );
}
