use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use crate::{Env, Runtime, el::el};

use super::{PathAction, PathRequest, build_xdg_open_path_command, file_manager_startup_id};

#[test]
fn file_manager_startup_id_forwards_non_empty_token_and_defaults_to_empty() {
    assert_eq!(file_manager_startup_id(Some("kwin-tok-42")), "kwin-tok-42");
    assert_eq!(file_manager_startup_id(Some("")), "");
    assert_eq!(file_manager_startup_id(None), "");
}

#[test]
fn xdg_open_path_command_guards_dash_and_scopes_activation_token_to_child() {
    let before = std::env::var_os("XDG_ACTIVATION_TOKEN");

    let with_token = build_xdg_open_path_command(Path::new("-report.pdf"), Some("tok-reveal"));
    assert_eq!(with_token.get_program(), OsStr::new("xdg-open"));
    let args: Vec<_> = with_token.get_args().collect();
    assert_eq!(args, vec![OsStr::new("./-report.pdf")]);
    let envs: Vec<_> = with_token.get_envs().collect();
    assert!(
        envs.contains(&(OsStr::new("XDG_ACTIVATION_TOKEN"), Some(OsStr::new("tok-reveal")))),
        "child env must contain XDG_ACTIVATION_TOKEN: {envs:?}"
    );
    assert!(
        envs.contains(&(OsStr::new("DESKTOP_STARTUP_ID"), None)),
        "child env must clear stale DESKTOP_STARTUP_ID when setting XDG_ACTIVATION_TOKEN: {envs:?}"
    );

    for empty in [None, Some("")] {
        let without_token = build_xdg_open_path_command(Path::new("/tmp/docs"), empty);
        let envs: Vec<_> = without_token.get_envs().collect();
        assert!(
            envs.contains(&(OsStr::new("XDG_ACTIVATION_TOKEN"), None)),
            "child env must clear inherited XDG_ACTIVATION_TOKEN without a fresh token: {envs:?}"
        );
    }

    assert_eq!(std::env::var_os("XDG_ACTIVATION_TOKEN"), before);
}

#[cfg(all(target_os = "linux", feature = "dbus"))]
#[test]
fn open_uri_portal_options_includes_activation_token_only_when_non_empty() {
    let with_token = super::freedesktop::open_uri_portal_options("handle_1", Some("tok-99"));
    assert_eq!(with_token.get("handle_token").and_then(|v| v.as_str()), Some("handle_1"));
    assert_eq!(with_token.get("activation_token").and_then(|v| v.as_str()), Some("tok-99"));

    for empty in [None, Some("")] {
        let opts = super::freedesktop::open_uri_portal_options("handle_2", empty);
        assert_eq!(opts.get("handle_token").and_then(|v| v.as_str()), Some("handle_2"));
        assert!(!opts.contains_key("activation_token"));
    }
}

#[test]
fn deferred_open_paths_queue_only_when_native_and_deferred() {
    let mut rt = Runtime::new((), |_, _| el().size(10.0, 10.0), (50.0, 50.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // Headless runs ignore defer_open_urls and keep recording requests for take_path_requests.
    rt.core_mut().host.defer_open_urls = true;
    rt.update(|_, tx| {
        tx.reveal_path("/tmp/headless.txt").unwrap();
    });
    assert!(rt.core_mut().host.take_pending_open_paths().is_empty());
    assert_eq!(
        rt.take_path_requests(),
        [PathRequest { path: PathBuf::from("/tmp/headless.txt"), action: PathAction::Reveal }]
    );

    // Live Wayland hosts queue both open_path and reveal_path for activation-token handoff.
    rt.core_mut().host.open_urls_natively = true;
    rt.update(|_, tx| {
        tx.open_path("/tmp/open.txt").unwrap();
        tx.reveal_path("/tmp/reveal.txt").unwrap();
    });
    assert!(rt.take_path_requests().is_empty());
    assert_eq!(
        rt.core_mut().host.take_pending_open_paths(),
        [
            PathRequest { path: PathBuf::from("/tmp/open.txt"), action: PathAction::Open },
            PathRequest { path: PathBuf::from("/tmp/reveal.txt"), action: PathAction::Reveal },
        ]
    );
    assert!(rt.core_mut().host.take_pending_open_paths().is_empty());
}
