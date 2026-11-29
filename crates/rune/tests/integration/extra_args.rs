//! `rune::extra_args()` is ready before any `App` or window exists.

const CHILD: &str = "RUNE_EXTRA_ARGS_CHILD";

/// Runs in a child process with Rune and app flags after libtest's own: nothing has parsed
/// the arguments yet when it asks for its extras.
#[test]
fn child_reads_extras_before_run() {
    if std::env::var_os(CHILD).is_none() { return; }
    let extra = rune::extra_args();
    assert!(extra.ends_with(&["--doc".to_string(), "a.txt".to_string()]), "{extra:?}");
    assert!(!extra.iter().any(|a| a == "--scale" || a == "2"), "Rune's own flags are not extras: {extra:?}");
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
