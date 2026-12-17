use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use super::linux::{
    SetDefaultStrategy, claim_in_xdg, desktop_is_current_app, ensure_desktop_entry_for_scheme,
    restore_in_xdg, status_in_xdg,
};
use super::xdg::{
    AppIdentity, XdgPaths, extract_exec_exe, format_scheme_desktop_entry, is_valid_desktop_id,
    parse_desktop_file, remove_mimeapps_default, set_mimeapps_default, set_mimeapps_defaults,
    unblock_removed_associations, upsert_desktop_mime_type,
};
use super::macos::{bundle_name_from_path, macos_handler_matches_current};
use super::token::{
    HeadlessHandlerSnapshot, RegValueSnapshot, RestorePayload, UrlSchemeRestoreToken,
    WindowsHkcuSnapshot,
};
use super::windows::{
    handler_name_from_registry, parse_windows_command_exe, windows_file_stem, windows_paths_match,
};
use super::*;
use crate::app::{AppHandle, Shared};
use crate::el::el;
use crate::runtime::{Cx, Env, Runtime};

fn poll_ready<F: Future + Unpin>(mut f: F) -> Option<F::Output> {
    match Pin::new(&mut f).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(r) => Some(r),
        Poll::Pending => None,
    }
}

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let id = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-url-scheme-{tag}-{}-{id}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn make_xdg(root: &Path) -> XdgPaths {
    XdgPaths {
        config_home: root.join("config"),
        config_dirs: vec![root.join("etc-xdg")],
        data_home: root.join("data-home"),
        data_dirs: vec![root.join("usr-share")],
        desktop_envs: vec!["gnome".to_owned()],
        path_env: None,
    }
}

#[test]
fn only_url_schemes_are_claimed() {
    assert_eq!(check("rork-companion").as_deref(), Ok("rork-companion"));
    assert_eq!(check("MyApp+x.y-1").as_deref(), Ok("myapp+x.y-1"));
    for bad in [
        "",
        "1app",
        "-app",
        "my app",
        "myapp:",
        "myapp://",
        "my/app",
        "my_app",
        "ü",
        &"a".repeat(MAX_LEN + 1),
    ] {
        assert_eq!(check(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
    }
}

#[test]
fn headless_runs_record_the_scheme_and_claim_nothing() {
    let shared = Arc::new(Shared::default());
    let handle = AppHandle { shared: shared.clone() };
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default());
    let mut claim = handle.register_url_scheme("Rork-Companion");
    assert_eq!(
        Pin::new(&mut claim).poll(&mut Context::from_waker(Waker::noop())),
        Poll::Pending,
        "answers once the UI thread runs it"
    );
    assert_eq!(
        poll_ready(handle.register_url_scheme("not a scheme")),
        Some(Err(UrlSchemeError::Invalid))
    );
    shared.drain_window(&mut rt, |_| {});
    assert_eq!(poll_ready(claim), Some(Ok(())));
    assert_eq!(rt.take_url_scheme_requests(), ["rork-companion"]);
    assert!(rt.take_url_scheme_requests().is_empty());
}

#[test]
fn a_dropped_request_answers_instead_of_hanging() {
    let shared = Arc::new(Shared::<()>::default());
    let handle = AppHandle { shared: shared.clone() };
    let reg = handle.register_url_scheme("myapp");
    let st = handle.url_scheme_status("myapp");
    let cl = handle.claim_url_scheme("myapp");
    let rs = handle.restore_url_scheme("myapp", None);
    let unreg = handle.unregister_url_scheme("myapp");
    drop(shared.take_updates());
    assert!(matches!(poll_ready(reg), Some(Err(UrlSchemeError::Failed(_)))));
    assert!(matches!(poll_ready(st), Some(Err(UrlSchemeError::Failed(_)))));
    assert!(matches!(poll_ready(cl), Some(Err(UrlSchemeError::Failed(_)))));
    assert!(matches!(poll_ready(rs), Some(Err(UrlSchemeError::Failed(_)))));
    assert!(matches!(poll_ready(unreg), Some(Err(UrlSchemeError::Failed(_)))));
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
#[test]
fn a_live_window_elsewhere_answers_unsupported() {
    let shared = Arc::new(Shared::default());
    let handle = AppHandle { shared: shared.clone() };
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default());
    rt.host.open_urls_natively = true;
    let claim = handle.register_url_scheme("myapp");
    let status = handle.url_scheme_status("myapp");
    shared.drain_window(&mut rt, |_| {});
    assert!(matches!(poll_ready(claim), Some(Err(UrlSchemeError::Unsupported(_)))));
    assert_eq!(poll_ready(status), Some(Ok(UrlSchemeStatus { handler: None, can_claim: false })));
    assert!(rt.take_url_scheme_requests().is_empty());
}

#[test]
fn headless_status_claim_restore_and_not_current_default_guard() {
    let shared = Arc::new(Shared::default());
    let handle = AppHandle { shared: shared.clone() };
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el(), (100.0, 100.0), Env::default());

    let other = UrlSchemeHandler::from_parts(Some("Other App".to_owned()), Some(PathBuf::from("/Applications/Other.app")), Some("com.example.other".to_owned()), false);
    rt.host.set_headless_url_scheme_handler("myapp".to_owned(), Some(other.clone()));

    let st = handle.url_scheme_status("MyApp");
    shared.drain_window(&mut rt, |_| {});
    let status = poll_ready(st).unwrap().unwrap();
    assert!(status.can_claim);
    assert_eq!(status.handler.as_ref(), Some(&other));

    let unreg = handle.unregister_url_scheme("myapp");
    shared.drain_window(&mut rt, |_| {});
    assert_eq!(poll_ready(unreg), Some(Ok(UrlSchemeRestore::NotCurrentDefault)));
    assert_eq!(rt.take_url_scheme_restore_requests(), ["myapp"]);
    assert_eq!(rt.host.headless_url_scheme_handler("myapp"), Some(&other));

    let claim = handle.claim_url_scheme("MyApp");
    shared.drain_window(&mut rt, |_| {});
    let token = poll_ready(claim).unwrap().unwrap();
    assert_eq!(rt.take_url_scheme_requests(), ["myapp"]);
    assert!(rt.host.headless_url_scheme_handler("myapp").is_some_and(|h| h.is_current_app));

    let reparsed = UrlSchemeRestoreToken::from_str(token.as_str()).unwrap();
    let rest = handle.restore_url_scheme("myapp", Some(&reparsed));
    shared.drain_window(&mut rt, |_| {});
    assert_eq!(poll_ready(rest), Some(Ok(UrlSchemeRestore::Restored)));
    assert_eq!(rt.take_url_scheme_restore_requests(), ["myapp"]);
    assert_eq!(rt.host.headless_url_scheme_handler("myapp"), Some(&other));

    let mismatch = handle.restore_url_scheme("different", Some(&reparsed));
    shared.drain_window(&mut rt, |_| {});
    assert!(matches!(poll_ready(mismatch), Some(Err(UrlSchemeError::Failed(_)))));
}

#[test]
fn restore_token_round_trips_all_platforms_and_rejects_malformed() {
    let cases = [
        ("myapp", RestorePayload::Headless { previous: None }),
        (
            "my-app+1.0",
            RestorePayload::Headless {
                previous: Some(HeadlessHandlerSnapshot {
                    name: Some("Café App".to_owned()),
                    path: Some("/opt/my app/bin".to_owned()),
                    id: Some("com.example.cafe".to_owned()),
                    is_current_app: false,
                }),
            },
        ),
        (
            "myapp",
            RestorePayload::Linux {
                mimeapps_file: "mimeapps.list".to_owned(),
                previous_desktop_id: None,
            },
        ),
        (
            "myapp",
            RestorePayload::Linux {
                mimeapps_file: "gnome-mimeapps.list".to_owned(),
                previous_desktop_id: Some("org.example.App.desktop".to_owned()),
            },
        ),
        ("myapp", RestorePayload::Macos { previous_app_path: None }),
        (
            "myapp",
            RestorePayload::Macos { previous_app_path: Some("/Applications/My App — Dev.app".to_owned()) },
        ),
        ("myapp", RestorePayload::Windows(WindowsHkcuSnapshot::Absent)),
        (
            "myapp",
            RestorePayload::Windows(WindowsHkcuSnapshot::Present {
                def: Some(RegValueSnapshot { ty: 1, bytes: vec![b'U', 0, b'R', 0, b'L', 0, 0, 0] }),
                proto: Some(RegValueSnapshot { ty: 1, bytes: vec![0, 0] }),
                icon: None,
                cmd: Some(RegValueSnapshot {
                    ty: 2,
                    bytes: vec![b'C', 0, b':', 0, b'\\', 0, b'a', 0, 0, 0],
                }),
            }),
        ),
    ];

    for (scheme, payload) in cases {
        let token = UrlSchemeRestoreToken::encode(scheme, &payload).expect("encode valid token");
        let text = token.to_string();
        assert_eq!(text, token.as_str());
        let parsed = UrlSchemeRestoreToken::from_str(&text).expect("valid token");
        assert_eq!(parsed, token);
        assert_eq!(parsed.decode().unwrap(), (scheme.to_owned(), payload.clone()));
        assert_eq!(parsed.decode_for_scheme(scheme).unwrap(), payload);
        assert!(matches!(
            parsed.decode_for_scheme("other-scheme"),
            Err(UrlSchemeError::Failed(_))
        ));

        #[cfg(feature = "json")]
        {
            let json = rune_json::to_string(&rune_json::Value::from(token.as_str()))
                .expect("serialize token");
            let value = rune_json::parse_owned(&json).expect("parse token json");
            let from_json =
                UrlSchemeRestoreToken::from_str(value.as_str().expect("token json string"))
                    .expect("deserialize");
            assert_eq!(from_json, token);
        }
    }

    // Encode rejects unrepresentable payloads BEFORE any system mutation occurs.
    assert!(matches!(
        UrlSchemeRestoreToken::encode(
            "myapp",
            &RestorePayload::Windows(WindowsHkcuSnapshot::Present {
                def: Some(RegValueSnapshot { ty: 1, bytes: vec![b'A', 0] }), // missing UTF-16 NUL
                proto: None,
                icon: None,
                cmd: None,
            })
        ),
        Err(UrlSchemeError::Failed(_))
    ));
    assert!(matches!(
        UrlSchemeRestoreToken::encode(
            "myapp",
            &RestorePayload::Linux {
                mimeapps_file: "mimeapps.list".to_owned(),
                previous_desktop_id: Some("a".repeat(40_000)),
            }
        ),
        Err(UrlSchemeError::Failed(_))
    ));
    for bad_file in ["../mimeapps.list", "sub/mimeapps.list", "evil.txt", "-mimeapps.list", "GNOME-mimeapps.list"] {
        assert!(matches!(
            UrlSchemeRestoreToken::encode(
                "myapp",
                &RestorePayload::Linux {
                    mimeapps_file: bad_file.to_owned(),
                    previous_desktop_id: None,
                }
            ),
            Err(UrlSchemeError::Failed(_))
        ), "expected rejection for {bad_file:?}");
    }

    for bad in [
        "",
        "not-a-token",
        "rune-url-scheme-restore:v2:linux:myapp:file=6d696d65617070732e6c697374;none",
        "rune-url-scheme-restore:v1:unknown:myapp:none",
        "rune-url-scheme-restore:v1:linux:UPPER:file=6d696d65617070732e6c697374;none",
        "rune-url-scheme-restore:v1:linux:myapp:none",
        "rune-url-scheme-restore:v1:linux:myapp:file=2e2e2f6d696d65617070732e6c697374;none",
        "rune-url-scheme-restore:v1:linux:myapp:file=6d696d65617070732e6c697374;id=zz",
        "rune-url-scheme-restore:v1:linux:myapp:file=6d696d65617070732e6c697374;id=ff",
        "rune-url-scheme-restore:v1:linux:myapp:file=6d696d65617070732e6c697374;id=00",
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:cmd=1:4100",
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:bogus=1:0000",
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:def=1:0000;def=1:0000",
    ] {
        assert_eq!(UrlSchemeRestoreToken::from_str(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
    }

    #[cfg(feature = "json")]
    {
        let value = rune_json::parse_owned("\"garbage\"").expect("parse json string");
        let err = UrlSchemeRestoreToken::from_str(value.as_str().expect("json string"));
        assert!(err.is_err());
    }
}

#[test]
fn linux_xdg_reuses_packaged_desktop_without_shadowing() {
    let tmp = TempDir::new("linux-packaged");
    let xdg = make_xdg(tmp.path());
    let sys_apps = xdg.data_dirs[0].join("applications");
    std::fs::create_dir_all(&sys_apps).unwrap();
    std::fs::write(
        sys_apps.join("com.example.App.desktop"),
        "[Desktop Entry]\nType=Application\nName=Packaged App\nExec=/nix/store/abc-app/bin/app %u\nMimeType=text/plain;x-scheme-handler/myapp;\n",
    )
    .unwrap();

    let identity = AppIdentity::from_parts(
        Some("com.example.App"),
        Some(PathBuf::from("/nix/store/abc-app/bin/app")),
    )
    .unwrap();

    let token = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert!(!xdg.user_applications_dir().join("com.example.App.desktop").exists());
    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(mimeapps.contains("[Default Applications]\nx-scheme-handler/myapp=com.example.App.desktop\n"));

    let status = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert!(status.can_claim);
    let handler = status.handler.unwrap();
    assert!(handler.is_current_app);
    assert_eq!(handler.name.as_deref(), Some("Packaged App"));
    assert_eq!(handler.id.as_deref(), Some("com.example.App.desktop"));

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    assert!(sys_apps.join("com.example.App.desktop").exists());
    let mimeapps_after = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(!mimeapps_after.contains("x-scheme-handler/myapp="));
}

#[test]
fn linux_ownership_verifies_resolved_exec_and_path_not_bare_stem() {
    let tmp = TempDir::new("linux-owner");
    let bin_a = tmp.path().join("bin-a");
    let bin_b = tmp.path().join("bin-b");
    std::fs::create_dir_all(&bin_a).unwrap();
    std::fs::create_dir_all(&bin_b).unwrap();
    let exe_a = bin_a.join("companion");
    let exe_b = bin_b.join("companion");
    std::fs::write(&exe_a, "a").unwrap();
    std::fs::write(&exe_b, "b").unwrap();

    let identity_a = AppIdentity::from_parts(None, Some(exe_a.clone())).unwrap();
    let other_desktop = parse_desktop_file(&format!(
        "[Desktop Entry]\nName=Other Companion\nExec=\"{}\" %u\nMimeType=x-scheme-handler/myapp;\n",
        exe_b.display()
    ));
    // Same executable filename ("companion.desktop"), DIFFERENT directory -> NOT current app!
    assert!(!desktop_is_current_app("companion.desktop", Some(&other_desktop), &identity_a, None));

    // Bare command in Exec= resolved through $PATH to our binary -> IS current app!
    let path_desktop = parse_desktop_file(
        "[Desktop Entry]\nName=Path Companion\nExec=companion %u\nMimeType=x-scheme-handler/myapp;\n",
    );
    let path_env = std::env::join_paths([&bin_a]).unwrap();
    assert!(desktop_is_current_app(
        "companion.desktop",
        Some(&path_desktop),
        &identity_a,
        Some(path_env.as_os_str()),
    ));
    let other_path_env = std::env::join_paths([&bin_b]).unwrap();
    assert!(!desktop_is_current_app(
        "companion.desktop",
        Some(&path_desktop),
        &identity_a,
        Some(other_path_env.as_os_str()),
    ));
}

#[test]
fn linux_packaged_desktop_shadowed_by_mismatched_user_entry_is_not_reused() {
    let tmp = TempDir::new("linux-shadowed");
    let xdg = make_xdg(tmp.path());
    let sys_apps = xdg.data_dirs[0].join("applications");
    let user_apps = xdg.user_applications_dir();
    std::fs::create_dir_all(&sys_apps).unwrap();
    std::fs::create_dir_all(&user_apps).unwrap();
    // System entry matches our binary, but user entry shadows the same ID with a different binary!
    std::fs::write(
        sys_apps.join("com.example.App.desktop"),
        "[Desktop Entry]\nType=Application\nName=Packaged App\nExec=/nix/store/abc-app/bin/app %u\nMimeType=x-scheme-handler/myapp;\n",
    )
    .unwrap();
    std::fs::write(
        user_apps.join("com.example.App.desktop"),
        "[Desktop Entry]\nType=Application\nName=Other App\nExec=/opt/other/bin/other %u\nMimeType=x-scheme-handler/myapp;\n",
    )
    .unwrap();
    let identity = AppIdentity::from_parts(
        Some("com.example.App"),
        Some(PathBuf::from("/nix/store/abc-app/bin/app")),
    )
    .unwrap();
    let res = ensure_desktop_entry_for_scheme(&xdg, &identity, "myapp");
    assert!(matches!(res, Err(UrlSchemeError::Failed(_))), "shadowed ID must not be reused: {res:?}");
}

#[test]
fn linux_desktop_specific_mimeapps_single_file_snapshot_and_isolation() {
    let tmp = TempDir::new("linux-de-mimeapps");
    let mut xdg = make_xdg(tmp.path());
    xdg.desktop_envs = vec!["gnome".to_owned(), "ubuntu".to_owned()];
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();
    for (id, name, bin) in [
        ("gnome-other.desktop", "GNOME Other", "/usr/bin/gnome-other"),
        ("ubuntu-other.desktop", "Ubuntu Other", "/usr/bin/ubuntu-other"),
        ("generic-other.desktop", "Generic Other", "/usr/bin/generic-other"),
    ] {
        std::fs::write(
            xdg.user_applications_dir().join(id),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={bin} %u\nMimeType=x-scheme-handler/myapp;\n"),
        )
        .unwrap();
    }
    std::fs::write(
        xdg.config_home.join("gnome-mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=gnome-other.desktop\n",
    )
    .unwrap();
    std::fs::write(
        xdg.config_home.join("ubuntu-mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=ubuntu-other.desktop\n",
    )
    .unwrap();
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=generic-other.desktop\n",
    )
    .unwrap();

    let identity = AppIdentity::from_parts(Some("com.example.App"), Some(PathBuf::from("/opt/app"))).unwrap();
    let token = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    let claimed = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert!(claimed.handler.as_ref().is_some_and(|h| h.is_current_app));
    // Secondary desktop-specific and generic files MUST remain untouched!
    assert!(std::fs::read_to_string(xdg.config_home.join("ubuntu-mimeapps.list")).unwrap().contains("ubuntu-other.desktop"));
    assert!(std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap().contains("generic-other.desktop"));

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    let restored = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert_eq!(restored.handler.as_ref().and_then(|h| h.id.as_deref()), Some("gnome-other.desktop"));
    assert!(std::fs::read_to_string(xdg.config_home.join("ubuntu-mimeapps.list")).unwrap().contains("ubuntu-other.desktop"));
    assert!(std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap().contains("generic-other.desktop"));

    // Re-claim and unregister: removes ONLY from governing gnome-mimeapps.list, never strips ubuntu/generic!
    claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    assert!(std::fs::read_to_string(xdg.config_home.join("ubuntu-mimeapps.list")).unwrap().contains("ubuntu-other.desktop"));
    assert!(std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap().contains("generic-other.desktop"));
}

#[test]
fn linux_restore_targets_persisted_mimeapps_file_after_desktop_env_switch() {
    let tmp = TempDir::new("linux-de-switch");
    let mut xdg = make_xdg(tmp.path());
    xdg.desktop_envs = vec!["gnome".to_owned()];
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();
    std::fs::write(
        xdg.user_applications_dir().join("generic-other.desktop"),
        "[Desktop Entry]\nType=Application\nName=Generic Other\nExec=/usr/bin/generic-other %u\nMimeType=x-scheme-handler/myapp;\n",
    )
    .unwrap();
    std::fs::write(
        xdg.user_applications_dir().join("kde-other.desktop"),
        "[Desktop Entry]\nType=Application\nName=KDE Other\nExec=/usr/bin/kde-other %u\nMimeType=x-scheme-handler/myapp;\n",
    )
    .unwrap();
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=generic-other.desktop\n",
    )
    .unwrap();

    // Claim under GNOME (no gnome-mimeapps.list exists -> claims generic mimeapps.list).
    let identity = AppIdentity::from_parts(Some("com.example.App"), Some(PathBuf::from("/opt/app"))).unwrap();
    let token = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();

    // Switch $XDG_CURRENT_DESKTOP to KDE where kde-mimeapps.list has a stale/missing desktop ID
    // (so mimeapps.list still governs the live handler, while primary_mimeapps_filename would pick
    // kde-mimeapps.list if the token did not persist mimeapps_file).
    xdg.desktop_envs = vec!["kde".to_owned()];
    std::fs::write(
        xdg.config_home.join("kde-mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=missing-kde.desktop\n",
    )
    .unwrap();
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    // Generic mimeapps.list is restored to generic-other.desktop; kde-mimeapps.list is untouched!
    assert!(std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap().contains("generic-other.desktop"));
    assert!(std::fs::read_to_string(xdg.config_home.join("kde-mimeapps.list")).unwrap().contains("missing-kde.desktop"));

    // If KDE instead has an active different handler, restore returns NotCurrentDefault untouched.
    xdg.desktop_envs = vec!["gnome".to_owned()];
    let token2 = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    xdg.desktop_envs = vec!["kde".to_owned()];
    std::fs::write(
        xdg.config_home.join("kde-mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=kde-other.desktop\n",
    )
    .unwrap();
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token2), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::NotCurrentDefault)
    );
    assert!(std::fs::read_to_string(xdg.config_home.join("kde-mimeapps.list")).unwrap().contains("kde-other.desktop"));
}

#[test]
fn linux_xdg_creates_and_updates_desktop_preserving_mime_and_mimeapps() {
    let tmp = TempDir::new("linux-user");
    let xdg = make_xdg(tmp.path());
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();

    std::fs::write(
        xdg.user_applications_dir().join("other.desktop"),
        "[Desktop Entry]\nType=Application\nName=Other Handler\nExec=/usr/bin/other %u\nMimeType=x-scheme-handler/myapp;\n",
    )
    .unwrap();
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        "# user choices\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/myapp=other.desktop\n\n[Added Associations]\ntext/plain=gedit.desktop;\n",
    )
    .unwrap();

    let identity = AppIdentity::resolve_with_env(
        Some("com.example.MyApp"),
        |k| (k == "APPIMAGE").then(|| OsString::from("/opt/My Apps/100%App$1.AppImage")),
        || Ok(PathBuf::from("/tmp/.mount_xyz/usr/bin/app")),
    )
    .unwrap();
    assert_eq!(identity.exe_path.as_deref(), Some(Path::new("/opt/My Apps/100%App$1.AppImage")));

    let before = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert_eq!(before.handler.as_ref().and_then(|h| h.id.as_deref()), Some("other.desktop"));
    assert!(!before.handler.as_ref().unwrap().is_current_app);

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::NotCurrentDefault)
    );

    let token = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    let desktop_path = xdg.user_applications_dir().join("com.example.MyApp.desktop");
    let desktop_text = std::fs::read_to_string(&desktop_path).unwrap();
    assert!(desktop_text.contains("Exec=\"/opt/My Apps/100%%App\\\\$1.AppImage\" %u\n"), "{desktop_text}");
    assert!(desktop_text.contains("MimeType=x-scheme-handler/myapp;\n"));
    let parsed = parse_desktop_file(&desktop_text);
    assert_eq!(parsed.exec_exe.as_deref(), Some("/opt/My Apps/100%App$1.AppImage"));
    assert!(parsed.rune_managed);
    let claimed = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert!(claimed.handler.as_ref().is_some_and(|h| h.is_current_app));

    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(mimeapps.contains("# user choices\n"));
    assert!(mimeapps.contains("text/html=firefox.desktop\n"));
    assert!(mimeapps.contains("x-scheme-handler/myapp=com.example.MyApp.desktop\n"));
    assert!(mimeapps.contains("[Added Associations]\ntext/plain=gedit.desktop;\n"));

    ensure_desktop_entry_for_scheme(&xdg, &identity, "myapp-beta").unwrap();
    let updated_desktop = std::fs::read_to_string(&desktop_path).unwrap();
    assert!(updated_desktop.contains("MimeType=x-scheme-handler/myapp;x-scheme-handler/myapp-beta;\n"));

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    let restored = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert_eq!(restored.handler.as_ref().and_then(|h| h.id.as_deref()), Some("other.desktop"));
    assert!(!restored.handler.as_ref().unwrap().is_current_app);

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::NotCurrentDefault)
    );
}

#[test]
fn linux_unregister_cleans_rune_managed_and_strips_added_mime_from_custom() {
    let tmp = TempDir::new("linux-unreg");
    let xdg = make_xdg(tmp.path());
    let identity = AppIdentity::from_parts(Some("dev.rune.solo"), Some(PathBuf::from("/usr/bin/solo"))).unwrap();

    claim_in_xdg(&xdg, &identity, "solo", SetDefaultStrategy::MimeappsOnly).unwrap();
    let desktop_path = xdg.user_applications_dir().join("dev.rune.solo.desktop");
    assert!(desktop_path.exists());

    assert_eq!(
        restore_in_xdg(&xdg, &identity, "solo", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    assert!(!desktop_path.exists(), "empty Rune-managed desktop entry is cleaned up");
    assert!(status_in_xdg(Some(&xdg), Some(&identity), "solo", false).handler.is_none());

    // Non-managed user `.desktop`: claim adds `x-scheme-handler/solo`, unregister strips ONLY
    // `x-scheme-handler/solo` while preserving the file, Icon=, and `text/plain;`!
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();
    std::fs::write(
        &desktop_path,
        "[Desktop Entry]\nType=Application\nName=Custom Solo\nIcon=solo\nExec=/usr/bin/solo %u\nMimeType=text/plain;\n",
    )
    .unwrap();
    claim_in_xdg(&xdg, &identity, "solo", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert!(std::fs::read_to_string(&desktop_path).unwrap().contains("x-scheme-handler/solo"));
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "solo", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    let custom_after = std::fs::read_to_string(&desktop_path).unwrap();
    assert!(custom_after.contains("Icon=solo"));
    assert!(custom_after.contains("MimeType=text/plain;"));
    assert!(!custom_after.contains("x-scheme-handler/solo"));
    assert!(status_in_xdg(Some(&xdg), Some(&identity), "solo", false).handler.is_none());
}

#[test]
fn linux_concurrent_claims_preserve_all_schemes() {
    let tmp = TempDir::new("linux-concurrent");
    let xdg = make_xdg(tmp.path());
    let identity = AppIdentity::from_parts(Some("dev.rune.conc"), Some(PathBuf::from("/usr/bin/conc"))).unwrap();
    std::thread::scope(|scope| {
        for scheme in ["alpha", "beta", "gamma", "delta"] {
            let xdg = xdg.clone();
            let identity = identity.clone();
            scope.spawn(move || {
                claim_in_xdg(&xdg, &identity, scheme, SetDefaultStrategy::MimeappsOnly).unwrap();
            });
        }
    });
    let desktop = std::fs::read_to_string(xdg.user_applications_dir().join("dev.rune.conc.desktop")).unwrap();
    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    for scheme in ["alpha", "beta", "gamma", "delta"] {
        assert!(desktop.contains(&format!("x-scheme-handler/{scheme}")), "missing {scheme} in {desktop}");
        assert!(mimeapps.contains(&format!("x-scheme-handler/{scheme}=dev.rune.conc.desktop")), "missing {scheme} in {mimeapps}");
    }
}

#[test]
fn linux_pure_helpers_and_xdg_env_validation() {
    assert!(is_valid_desktop_id("com.example.App.desktop"));
    for bad in ["", ".desktop", "../evil.desktop", "a/b.desktop", "a\\b.desktop", "a;b.desktop", "foo"] {
        assert!(!is_valid_desktop_id(bad), "{bad:?}");
    }
    assert_eq!(extract_exec_exe("\"/opt/My App/app\" %u").as_deref(), Some("/opt/My App/app"));
    assert_eq!(extract_exec_exe("/usr/bin/app %u").as_deref(), Some("/usr/bin/app"));

    let entry = format_scheme_desktop_entry("com.example.app", "My App", "/usr/bin/my app", "myapp");
    assert!(entry.contains("Exec=\"/usr/bin/my app\" %u\n"));

    let upserted = upsert_desktop_mime_type("[Desktop Entry]\nName=A\n[Desktop Action New]\nName=New\n", "x-scheme-handler/x");
    assert!(upserted.contains("Name=A\nMimeType=x-scheme-handler/x;\n[Desktop Action New]"));

    let edited = set_mimeapps_default("[Removed Associations]\nx-scheme-handler/x=a.desktop;b.desktop;\n", "x-scheme-handler/x", "a.desktop");
    assert!(edited.contains("x-scheme-handler/x=b.desktop;\n"));
    assert!(edited.contains("[Default Applications]\nx-scheme-handler/x=a.desktop\n"));
    let cleared = remove_mimeapps_default(&edited, "x-scheme-handler/x");
    assert!(!cleared.contains("x-scheme-handler/x=a.desktop"));
    assert!(cleared.contains("x-scheme-handler/x=b.desktop;"));
    let multi = set_mimeapps_defaults("[Removed Associations]\nx-scheme-handler/x=a.desktop;b.desktop;c.desktop;\n", "x-scheme-handler/x", &["a.desktop", "b.desktop"]);
    assert!(multi.contains("[Default Applications]\nx-scheme-handler/x=a.desktop;b.desktop;\n"));
    assert!(multi.contains("[Removed Associations]\nx-scheme-handler/x=c.desktop;\n"));
    assert!(unblock_removed_associations(&multi, "x-scheme-handler/x", &["a.desktop"]).is_none());
    assert_eq!(unblock_removed_associations(&multi, "x-scheme-handler/x", &["c.desktop"]).as_deref(), Some("[Removed Associations]\n\n[Default Applications]\nx-scheme-handler/x=a.desktop;b.desktop;\n"));

    assert!(XdgPaths::from_env(|_| None).is_none());
    let tmp = TempDir::new("xdg-env");
    let abs_home = tmp.path().to_path_buf();
    let paths = XdgPaths::from_env(|k| match k {
        "HOME" => Some(abs_home.clone().into_os_string()),
        "XDG_CONFIG_HOME" => Some(OsString::from("relative/ignored")),
        "XDG_CURRENT_DESKTOP" => Some(OsString::from("GNOME:../bad:ubuntu")),
        _ => None,
    })
    .unwrap();
    assert_eq!(paths.config_home, abs_home.join(".config"));
    assert_eq!(paths.desktop_envs, vec!["gnome", "ubuntu"]);
}

#[cfg(unix)]
#[test]
fn linux_refuses_symlinks_in_user_writable_targets() {
    use std::os::unix::fs::symlink;
    let tmp = TempDir::new("linux-symlink");
    let xdg = make_xdg(tmp.path());
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    let victim = tmp.path().join("victim.txt");
    std::fs::write(&victim, "keep-me").unwrap();
    symlink(&victim, xdg.config_home.join("mimeapps.list")).unwrap();

    let identity = AppIdentity::from_parts(Some("dev.rune.sym"), Some(PathBuf::from("/usr/bin/sym"))).unwrap();
    let res = claim_in_xdg(&xdg, &identity, "sym", SetDefaultStrategy::MimeappsOnly);
    assert!(matches!(res, Err(UrlSchemeError::Failed(_))));
    assert_eq!(std::fs::read_to_string(&victim).unwrap(), "keep-me");
}

#[test]
fn windows_and_macos_pure_helpers() {
    assert_eq!(
        parse_windows_command_exe("\"C:\\Program Files\\My App\\app.exe\" \"%1\""),
        Some(PathBuf::from("C:\\Program Files\\My App\\app.exe"))
    );
    assert_eq!(
        parse_windows_command_exe("C:\\Tools\\app.exe %1"),
        Some(PathBuf::from("C:\\Tools\\app.exe"))
    );
    assert_eq!(
        parse_windows_command_exe("C:\\Program Files\\App\\app.exe %1"),
        Some(PathBuf::from("C:\\Program Files\\App\\app.exe"))
    );
    assert!(windows_paths_match(
        Path::new(r"\\?\C:\Program Files\App\App.exe"),
        Path::new(r"c:\program files\app\app.exe"),
    ));
    assert_eq!(windows_file_stem(Path::new(r"C:\companion.exe")).as_deref(), Some("companion"));
    assert_eq!(windows_file_stem(Path::new(r"\\?\C:\Program Files\My App\my.tool.exe")).as_deref(), Some("my.tool"));
    assert_eq!(windows_file_stem(Path::new("C:/Tools/app.exe")).as_deref(), Some("app"));
    assert_eq!(
        handler_name_from_registry(Some("URL:My Companion"), "myapp", Some(Path::new("C:\\app.exe"))).as_deref(),
        Some("My Companion")
    );
    assert_eq!(
        handler_name_from_registry(Some("URL:myapp"), "myapp", Some(Path::new("C:\\companion.exe"))).as_deref(),
        Some("companion")
    );

    assert!(macos_handler_matches_current(
        Some(Path::new("/Applications/Foo.app")),
        Some("com.example.foo"),
        Some(Path::new("/Applications/Foo.app")),
        Some("com.example.foo"),
    ));
    assert!(!macos_handler_matches_current(
        Some(Path::new("/Applications/Foo.app")),
        Some("com.example.foo"),
        Some(Path::new("/tmp/Dev/Foo.app")),
        Some("com.example.foo"),
    ));
    assert!(macos_handler_matches_current(None, Some("com.example.foo"), None, Some("com.example.foo")));
    assert_eq!(bundle_name_from_path(Path::new("/Applications/My App.app")).as_deref(), Some("My App"));
}

#[test]
fn linux_dangling_and_multi_fallback_defaults_claim_and_restore() {
    let tmp = TempDir::new("linux-fallbacks");
    let xdg = make_xdg(tmp.path());
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();
    let write_desktop = |id: &str, name: &str, exe: &str, mimes: &str| {
        std::fs::write(
            xdg.user_applications_dir().join(id),
            format!("[Desktop Entry]\nType=Application\nName={name}\nExec={exe} %u\nMimeType={mimes}\n"),
        )
        .unwrap();
    };
    write_desktop("first.desktop", "First", "/usr/bin/first", "x-scheme-handler/myapp;x-scheme-handler/multi;");
    write_desktop("second.desktop", "Second", "/usr/bin/second", "x-scheme-handler/multi;");
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        "[Default Applications]\nx-scheme-handler/myapp=gone.desktop;first.desktop;\nx-scheme-handler/multi=gone.desktop;first.desktop;second.desktop;\nx-scheme-handler/ghost=gone.desktop;\n",
    )
    .unwrap();
    let identity = AppIdentity::from_parts(Some("dev.rune.fb"), Some(PathBuf::from("/usr/bin/fb"))).unwrap();

    // 1. Dangling primary + single installed fallback restores the installed fallback.
    let tok_one = claim_in_xdg(&xdg, &identity, "myapp", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert!(status_in_xdg(Some(&xdg), Some(&identity), "myapp", false).handler.is_some_and(|h| h.is_current_app));
    // Prepend a dangling ID ahead of current app to verify ownership checks first installed entry.
    let cur_mime = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        cur_mime.replace("x-scheme-handler/myapp=dev.rune.fb.desktop", "x-scheme-handler/myapp=gone.desktop;dev.rune.fb.desktop;"),
    )
    .unwrap();
    assert_eq!(restore_in_xdg(&xdg, &identity, "myapp", Some(&tok_one), SetDefaultStrategy::MimeappsOnly), Ok(UrlSchemeRestore::Restored));
    assert_eq!(status_in_xdg(Some(&xdg), Some(&identity), "myapp", false).handler.as_ref().and_then(|h| h.id.as_deref()), Some("first.desktop"));

    // 2. Multi-fallback installed list round-trips through v1 restore token and survives primary removal.
    let tok_multi = claim_in_xdg(&xdg, &identity, "multi", SetDefaultStrategy::MimeappsOnly).unwrap();
    let reparsed = UrlSchemeRestoreToken::from_str(tok_multi.as_str()).unwrap();
    assert_eq!(restore_in_xdg(&xdg, &identity, "multi", Some(&reparsed), SetDefaultStrategy::MimeappsOnly), Ok(UrlSchemeRestore::Restored));
    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(mimeapps.contains("x-scheme-handler/multi=first.desktop;second.desktop;\n"), "{mimeapps}");
    std::fs::remove_file(xdg.user_applications_dir().join("first.desktop")).unwrap();
    assert_eq!(status_in_xdg(Some(&xdg), Some(&identity), "multi", false).handler.as_ref().and_then(|h| h.id.as_deref()), Some("second.desktop"));

    // 3. Deleted/hidden saved fallback before restore filters it out or removes default cleanly.
    let tok_del = claim_in_xdg(&xdg, &identity, "multi", SetDefaultStrategy::MimeappsOnly).unwrap();
    std::fs::remove_file(xdg.user_applications_dir().join("second.desktop")).unwrap();
    assert_eq!(restore_in_xdg(&xdg, &identity, "multi", Some(&tok_del), SetDefaultStrategy::MimeappsOnly), Ok(UrlSchemeRestore::Restored));
    let mime_after_del = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(!mime_after_del.contains("x-scheme-handler/multi="), "deleted saved fallback must not leave a dangling default: {mime_after_del}");
    assert!(status_in_xdg(Some(&xdg), Some(&identity), "multi", false).handler.is_none());

    // 4. Dangling-only entry captures None and unregisters cleanly instead of restoring a dead ID.
    let tok_ghost = claim_in_xdg(&xdg, &identity, "ghost", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert_eq!(restore_in_xdg(&xdg, &identity, "ghost", Some(&tok_ghost), SetDefaultStrategy::MimeappsOnly), Ok(UrlSchemeRestore::Restored));
    assert!(status_in_xdg(Some(&xdg), Some(&identity), "ghost", false).handler.is_none());

    // 4. Malformed multi-segment desktop IDs in restore tokens are rejected as Invalid.
    claim_in_xdg(&xdg, &identity, "ghost", SetDefaultStrategy::MimeappsOnly).unwrap();
    for bad_prev in ["first.desktop;../evil.desktop", "first.desktop;"] {
        let bad_tok = UrlSchemeRestoreToken::encode(
            "ghost",
            &RestorePayload::Linux { mimeapps_file: "mimeapps.list".to_owned(), previous_desktop_id: Some(bad_prev.to_owned()) },
        )
        .unwrap();
        assert_eq!(restore_in_xdg(&xdg, &identity, "ghost", Some(&bad_tok), SetDefaultStrategy::MimeappsOnly), Err(UrlSchemeError::Invalid));
    }
}

#[cfg(unix)]
#[test]
fn linux_xdg_mime_locked_concurrent_claims_and_removed_associations_cleanup() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new("linux-xdg-mime-stub");
    let stub_bin = tmp.path().join("bin");
    std::fs::create_dir_all(&stub_bin).unwrap();
    let stub_path = stub_bin.join("xdg-mime");
    let stub_script = concat!(
        "#!/bin/sh\nset -eu\n[ \"$1\" = \"default\" ] || exit 1\n",
        "id=\"$2\"; mime=\"$3\"; mkdir -p \"$XDG_CONFIG_HOME\"\n",
        "f=\"$XDG_CONFIG_HOME/mimeapps.list\"; tmp=\"$f.stub.$$\"\n",
        "if [ -f \"$f\" ]; then\n",
        "  in_def=0; rep=0\n",
        "  while IFS= read -r line || [ -n \"$line\" ]; do\n",
        "    case \"$line\" in\n",
        "      \"[Default Applications]\") in_def=1; printf '%s\\n' \"$line\" ;;\n",
        "      \\[*\\]) if [ \"$in_def\" -eq 1 ] && [ \"$rep\" -eq 0 ]; then printf '%s=%s\\n' \"$mime\" \"$id\"; rep=1; fi; in_def=0; printf '%s\\n' \"$line\" ;;\n",
        "      *) if [ \"$in_def\" -eq 1 ]; then case \"$line\" in \"$mime=\"*) if [ \"$rep\" -eq 0 ]; then printf '%s=%s\\n' \"$mime\" \"$id\"; rep=1; fi; continue ;; esac; fi; printf '%s\\n' \"$line\" ;;\n",
        "    esac\n",
        "  done < \"$f\" > \"$tmp\"\n",
        "  if [ \"$rep\" -eq 0 ]; then if [ \"$in_def\" -eq 0 ]; then printf '\\n[Default Applications]\\n' >> \"$tmp\"; fi; printf '%s=%s\\n' \"$mime\" \"$id\" >> \"$tmp\"; fi\n",
        "else\n  printf '[Default Applications]\\n%s=%s\\n' \"$mime\" \"$id\" > \"$tmp\"\nfi\n",
        "mv \"$tmp\" \"$f\"\n",
    );
    std::fs::write(&stub_path, stub_script).unwrap();
    std::fs::set_permissions(&stub_path, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut path_entries = vec![stub_bin];
    if let Some(sys_path) = std::env::var_os("PATH") {
        path_entries.extend(std::env::split_paths(&sys_path));
    }
    let mut xdg = make_xdg(tmp.path());
    xdg.path_env = Some(std::env::join_paths(path_entries).unwrap());
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::write(
        xdg.config_home.join("mimeapps.list"),
        "[Removed Associations]\nx-scheme-handler/alpha=dev.rune.stub.desktop;keep.desktop;\n",
    )
    .unwrap();
    let identity = AppIdentity::from_parts(Some("dev.rune.stub"), Some(PathBuf::from("/usr/bin/stub"))).unwrap();

    std::thread::scope(|scope| {
        for scheme in ["alpha", "beta", "gamma", "delta"] {
            let (xdg, identity) = (xdg.clone(), identity.clone());
            scope.spawn(move || {
                claim_in_xdg(&xdg, &identity, scheme, SetDefaultStrategy::XdgMimeWithFallback).unwrap();
            });
        }
    });
    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    for scheme in ["alpha", "beta", "gamma", "delta"] {
        assert!(mimeapps.contains(&format!("x-scheme-handler/{scheme}=dev.rune.stub.desktop")), "missing {scheme} in {mimeapps}");
    }
    assert!(mimeapps.contains("[Removed Associations]\nx-scheme-handler/alpha=keep.desktop;\n"), "must unblock claimed desktop_id from [Removed Associations]: {mimeapps}");
}