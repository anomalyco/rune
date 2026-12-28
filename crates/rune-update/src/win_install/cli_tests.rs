use super::*;

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

#[test]
fn parse_uninstall_cleanup_accepts_quiet_and_purge() {
    let parsed = parse_action(&os(&[
        "--uninstall-cleanup",
        "--wait",
        "42",
        "--root",
        r"C:\Apps\Demo",
        "--purge",
        "--quiet",
    ]))
    .expect("parse --uninstall-cleanup");
    assert_eq!(
        parsed,
        ParsedAction::UninstallCleanup(UninstallCleanupOptions {
            wait_pid: 42,
            root: PathBuf::from(r"C:\Apps\Demo"),
            purge: true,
            quiet: true,
        })
    );

    let default_flags = parse_action(&os(&[
        "--uninstall-cleanup",
        "--wait",
        "0",
        "--root",
        r"C:\Apps\Demo",
    ]))
    .expect("parse minimal --uninstall-cleanup");
    assert_eq!(
        default_flags,
        ParsedAction::UninstallCleanup(UninstallCleanupOptions {
            wait_pid: 0,
            root: PathBuf::from(r"C:\Apps\Demo"),
            purge: false,
            quiet: false,
        })
    );

    assert_eq!(
        parse_action(&os(&["--apply-update", "--wait", "1"])).unwrap(),
        ParsedAction::None
    );
}
