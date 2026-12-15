use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::str::FromStr;
use std::sync::atomic::{AtomicU64, Ordering};

use super::linux::{
    AppIdentity, SetDefaultStrategy, XdgPaths, claim_in_xdg, ensure_desktop_entry_for_scheme,
    extract_exec_exe, format_scheme_desktop_entry, is_valid_desktop_id, parse_desktop_file,
    remove_mimeapps_default, restore_in_xdg, set_mimeapps_default, status_in_xdg,
    upsert_desktop_mime_type,
};
use super::macos::{bundle_name_from_path, macos_handler_matches_current};
use super::token::{
    HeadlessHandlerSnapshot, RegValueSnapshot, RestorePayload, UrlSchemeRestoreToken,
    WindowsHkcuSnapshot,
};
use super::windows::{
    handler_name_from_registry, parse_windows_command_exe, windows_paths_match,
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

    // Pre-seed another app as default handler in headless state.
    let other = UrlSchemeHandler {
        name: Some("Other App".to_owned()),
        path: Some(PathBuf::from("/Applications/Other.app")),
        id: Some("com.example.other".to_owned()),
        is_current_app: false,
    };
    rt.host.set_headless_url_scheme_handler("myapp".to_owned(), Some(other.clone()));

    // Query status -> sees Other App, is_current_app == false.
    let st = handle.url_scheme_status("MyApp");
    shared.drain_window(&mut rt, |_| {});
    let status = poll_ready(st).unwrap().unwrap();
    assert!(status.can_claim);
    assert_eq!(status.handler.as_ref(), Some(&other));

    // Unregister while another app owns it -> NotCurrentDefault, untouched.
    let unreg = handle.unregister_url_scheme("myapp");
    shared.drain_window(&mut rt, |_| {});
    assert_eq!(poll_ready(unreg), Some(Ok(UrlSchemeRestore::NotCurrentDefault)));
    assert_eq!(rt.take_url_scheme_restore_requests(), ["myapp"]);
    assert_eq!(rt.host.headless_url_scheme_handler("myapp"), Some(&other));

    // Claim -> snapshots Other App, marks current app as default, records request.
    let claim = handle.claim_url_scheme("MyApp");
    shared.drain_window(&mut rt, |_| {});
    let token = poll_ready(claim).unwrap().unwrap();
    assert_eq!(rt.take_url_scheme_requests(), ["myapp"]);
    assert!(rt.host.headless_url_scheme_handler("myapp").is_some_and(|h| h.is_current_app));

    // Restore using persisted token string -> hands scheme back to Other App!
    let reparsed = UrlSchemeRestoreToken::from_str(token.as_str()).unwrap();
    let rest = handle.restore_url_scheme("myapp", Some(&reparsed));
    shared.drain_window(&mut rt, |_| {});
    assert_eq!(poll_ready(rest), Some(Ok(UrlSchemeRestore::Restored)));
    assert_eq!(rt.take_url_scheme_restore_requests(), ["myapp"]);
    assert_eq!(rt.host.headless_url_scheme_handler("myapp"), Some(&other));

    // Scheme mismatch on restore is rejected.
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
        ("myapp", RestorePayload::Linux { previous_desktop_id: None }),
        (
            "myapp",
            RestorePayload::Linux { previous_desktop_id: Some("org.example.App.desktop".to_owned()) },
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
        let token = UrlSchemeRestoreToken::encode(scheme, &payload);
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
            let json = serde_json::to_string(&token).expect("serialize token");
            let from_json: UrlSchemeRestoreToken = serde_json::from_str(&json).expect("deserialize");
            assert_eq!(from_json, token);
        }
    }

    for bad in [
        "",
        "not-a-token",
        "rune-url-scheme-restore:v2:linux:myapp:none",
        "rune-url-scheme-restore:v1:unknown:myapp:none",
        "rune-url-scheme-restore:v1:linux:UPPER:none",
        "rune-url-scheme-restore:v1:linux:myapp:id=zz",
        "rune-url-scheme-restore:v1:linux:myapp:id=ff",
        "rune-url-scheme-restore:v1:linux:myapp:id=00",
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:cmd=1:4100", // missing UTF-16 NUL
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:bogus=1:0000",
        "rune-url-scheme-restore:v1:windows:myapp:hkcu:def=1:0000;def=1:0000",
    ] {
        assert_eq!(UrlSchemeRestoreToken::from_str(bad), Err(UrlSchemeError::Invalid), "{bad:?}");
    }

    #[cfg(feature = "json")]
    {
        let err = serde_json::from_str::<UrlSchemeRestoreToken>("\"garbage\"");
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
    // Must reuse packaged desktop entry WITHOUT shadowing in $XDG_DATA_HOME/applications!
    assert!(!xdg.user_applications_dir().join("com.example.App.desktop").exists());
    let mimeapps = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(mimeapps.contains("[Default Applications]\nx-scheme-handler/myapp=com.example.App.desktop\n"));

    let status = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert!(status.can_claim);
    let handler = status.handler.unwrap();
    assert!(handler.is_current_app);
    assert_eq!(handler.name.as_deref(), Some("Packaged App"));
    assert_eq!(handler.id.as_deref(), Some("com.example.App.desktop"));

    // Restore removes mimeapps.list entry and leaves packaged .desktop untouched.
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    assert!(sys_apps.join("com.example.App.desktop").exists());
    let mimeapps_after = std::fs::read_to_string(xdg.config_home.join("mimeapps.list")).unwrap();
    assert!(!mimeapps_after.contains("x-scheme-handler/myapp="));
}

#[test]
fn linux_xdg_creates_and_updates_desktop_preserving_mime_and_mimeapps() {
    let tmp = TempDir::new("linux-user");
    let xdg = make_xdg(tmp.path());
    std::fs::create_dir_all(&xdg.config_home).unwrap();
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();

    // Seed an existing unrelated desktop handler and rich mimeapps.list.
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

    // Test $APPIMAGE preference over current_exe() and Desktop Entry Exec= escaping.
    let identity = AppIdentity::resolve_with_env(
        Some("com.example.MyApp"),
        |k| (k == "APPIMAGE").then(|| OsString::from("/opt/My Apps/100%App$1.AppImage")),
        || Ok(PathBuf::from("/tmp/.mount_xyz/usr/bin/app")),
    )
    .unwrap();
    assert_eq!(identity.exe_path.as_deref(), Some(Path::new("/opt/My Apps/100%App$1.AppImage")));

    // Before claiming, status shows Other Handler (`is_current_app == false`).
    let before = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert_eq!(before.handler.as_ref().and_then(|h| h.id.as_deref()), Some("other.desktop"));
    assert!(!before.handler.as_ref().unwrap().is_current_app);

    // Unregister while Other Handler is active -> NotCurrentDefault, untouched!
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::NotCurrentDefault)
    );

    // Claim -> writes escaped user `.desktop` and updates mimeapps.list preserving other entries.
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

    // Claiming a second scheme updates the existing user `.desktop` preserving the first scheme!
    ensure_desktop_entry_for_scheme(&xdg, &identity, "myapp-beta").unwrap();
    let updated_desktop = std::fs::read_to_string(&desktop_path).unwrap();
    assert!(updated_desktop.contains("MimeType=x-scheme-handler/myapp;x-scheme-handler/myapp-beta;\n"));

    // Restore with token -> hands myapp back to other.desktop and keeps unrelated entries!
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    let restored = status_in_xdg(Some(&xdg), Some(&identity), "myapp", false);
    assert_eq!(restored.handler.as_ref().and_then(|h| h.id.as_deref()), Some("other.desktop"));
    assert!(!restored.handler.as_ref().unwrap().is_current_app);

    // Restoring again now that other.desktop owns it returns NotCurrentDefault.
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "myapp", Some(&token), SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::NotCurrentDefault)
    );
}

#[test]
fn linux_unregister_removes_rune_managed_desktop_when_empty_and_keeps_custom() {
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

    // Non-managed user `.desktop` file is updated, never deleted.
    std::fs::create_dir_all(xdg.user_applications_dir()).unwrap();
    std::fs::write(
        &desktop_path,
        "[Desktop Entry]\nType=Application\nName=Custom Solo\nIcon=solo\nExec=/usr/bin/solo %u\nMimeType=text/plain;\n",
    )
    .unwrap();
    claim_in_xdg(&xdg, &identity, "solo", SetDefaultStrategy::MimeappsOnly).unwrap();
    assert_eq!(
        restore_in_xdg(&xdg, &identity, "solo", None, SetDefaultStrategy::MimeappsOnly),
        Ok(UrlSchemeRestore::Restored)
    );
    assert!(desktop_path.exists(), "user-authored desktop entry must never be deleted");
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