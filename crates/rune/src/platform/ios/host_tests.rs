use std::sync::Mutex;

use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, el};

use super::host::{
    APP_WINDOW_SCENE_ROLE, AppLaunchStep, should_assign_default_scene_delegate,
    take_for_app_launch, take_for_scene_connect,
};
use super::links::dispatch_incoming_url;

struct TestGlue;

impl Glue for TestGlue {
    fn handled_elsewhere(&self) -> bool {
        false
    }
    fn install(&self) -> bool {
        true
    }
    fn remove(&self) {}
}

#[test]
fn scene_manifest_defers_pending_app_from_app_delegate_to_scene_delegate() {
    static INBOX: Inbox<String> = Inbox::new();
    INBOX.prepare(&TestGlue);

    let spec = AppSpec::new("SceneApp", (390.0, 844.0), Vec::<String>::new, |_, _| el());
    let app = App::new(spec).on_open_url(|urls, url, _| {
        urls.push(url.to_owned());
    });
    let _guard = INBOX.listen(&app, &TestGlue);

    let pending = Mutex::new(Some("app-payload"));

    // UIKit always calls `application:didFinishLaunchingWithOptions:` first. When
    // `UIApplicationSceneManifest` is present, `PENDING_APP` must remain untouched and `INBOX`
    // must NOT be settled early.
    assert_eq!(take_for_app_launch(&pending, true), AppLaunchStep::DeferToScene);
    assert_eq!(*pending.lock().unwrap(), Some("app-payload"));

    // Non-window scenes (e.g. external / CarPlay) do not steal the main window app.
    assert_eq!(take_for_scene_connect(&pending, false, false), None);
    assert_eq!(*pending.lock().unwrap(), Some("app-payload"));

    // `RuneIosSceneDelegate::scene:willConnectToSession:options:` takes `PENDING_APP`, harvests
    // `connectionOptions.URLContexts`, and settles `INBOX`.
    assert_eq!(take_for_scene_connect(&pending, true, false), Some("app-payload"));
    assert!(pending.lock().unwrap().is_none());
    assert!(dispatch_incoming_url(&INBOX, "myapp://scene-launch?code=42"));
    INBOX.settle(&TestGlue);

    // Subsequent scene connect sees `None` cleanly without panicking.
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
}

#[test]
fn legacy_launch_without_scene_manifest_consumes_pending_app_in_app_delegate() {
    let pending = Mutex::new(Some("legacy-app"));

    assert_eq!(
        take_for_app_launch(&pending, false),
        AppLaunchStep::LegacyWindow(Some("legacy-app"))
    );
    assert!(pending.lock().unwrap().is_none());
    assert_eq!(take_for_app_launch(&pending, false), AppLaunchStep::LegacyWindow(None));
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
}

#[test]
fn already_connected_scene_delegate_does_not_overwrite_window_or_steal_pending_app() {
    let pending = Mutex::new(Some("pending-app"));

    // A scene delegate that already owns a window must leave the pending slot untouched.
    assert_eq!(take_for_scene_connect(&pending, true, true), None);
    assert_eq!(*pending.lock().unwrap(), Some("pending-app"));

    // A fresh window scene can still claim the pending app once, and a third scene sees `None`.
    assert_eq!(take_for_scene_connect(&pending, true, false), Some("pending-app"));
    assert_eq!(take_for_scene_connect(&pending, true, false), None);
    assert_eq!(take_for_scene_connect(&pending, true, true), None);
}

#[test]
fn default_scene_delegate_assigned_only_for_unconfigured_application_window_scenes() {
    // Minimal `UIApplicationSceneManifest` with no `UISceneDelegateClassName` gets
    // `RuneIosSceneDelegate` for primary application window scenes.
    assert!(should_assign_default_scene_delegate(false, Some(APP_WINDOW_SCENE_ROLE)));

    // Explicit `Info.plist` delegate class is preserved untouched.
    assert!(!should_assign_default_scene_delegate(true, Some(APP_WINDOW_SCENE_ROLE)));

    // External display, CarPlay, or missing roles do not receive `RuneIosSceneDelegate`.
    assert!(!should_assign_default_scene_delegate(
        false,
        Some("UIWindowSceneSessionRoleExternalDisplayNonInteractive")
    ));
    assert!(!should_assign_default_scene_delegate(
        false,
        Some("CPTemplateApplicationSceneSessionRoleApplication")
    ));
    assert!(!should_assign_default_scene_delegate(false, None));
}

#[test]
fn ios_auto_prewarm_gate_respects_cpu_only_env_override_and_custom_gpu() {
    use super::host::should_auto_prewarm;
    use crate::CpuFirst;

    let cases = [
        (CpuFirst::Auto, None, false, true),
        (CpuFirst::Gpu, None, false, true),
        (CpuFirst::Off, None, false, true),
        (CpuFirst::Only, None, false, false),
        (CpuFirst::Auto, Some("only"), false, false),
        (CpuFirst::Gpu, Some("only"), false, false),
        (CpuFirst::Off, Some("ONLY"), false, false),
        (CpuFirst::Only, Some("auto"), false, true),
        (CpuFirst::Only, Some("gpu"), false, true),
        (CpuFirst::Only, Some("prefer-gpu"), false, true),
        (CpuFirst::Only, Some("off"), false, true),
        (CpuFirst::Only, Some("0"), false, true),
        (CpuFirst::Only, Some("bogus"), false, false),
        (CpuFirst::Auto, Some("bogus"), false, true),
        (CpuFirst::Gpu, Some("bogus"), false, true),
        (CpuFirst::Auto, None, true, false),
        (CpuFirst::Gpu, None, true, false),
        (CpuFirst::Off, Some("0"), true, false),
        (CpuFirst::Only, Some("auto"), true, false),
        (CpuFirst::Only, Some("gpu"), true, false),
    ];
    for (mode, env, has_gpu, expected) in cases {
        assert_eq!(
            should_auto_prewarm(mode, env, has_gpu),
            expected,
            "mode={mode:?} env={env:?} has_gpu={has_gpu}"
        );
    }
}

#[test]
fn ios_auto_prewarm_is_idempotent_after_explicit_prewarm_and_skips_when_cpu_only() {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::host::should_auto_prewarm;
    use crate::CpuFirst;

    let started = OnceLock::new();
    let count = AtomicUsize::new(0);
    let trigger = || {
        started.get_or_init(|| {
            count.fetch_add(1, Ordering::SeqCst);
        });
    };

    // CPU-only launch never triggers prewarm.
    if should_auto_prewarm(CpuFirst::Only, None, false) {
        trigger();
    }
    assert_eq!(count.load(Ordering::SeqCst), 0);

    // Explicit prewarm followed by App::run auto-prewarm invokes startup once.
    trigger();
    if should_auto_prewarm(CpuFirst::Auto, None, false) {
        trigger();
    }
    assert_eq!(count.load(Ordering::SeqCst), 1);
}
