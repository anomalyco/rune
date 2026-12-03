use std::sync::Mutex;

use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, el};

use super::host::{AppLaunchStep, take_for_app_launch, take_for_scene_connect};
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
    assert_eq!(take_for_scene_connect(&pending, false), None);
    assert_eq!(*pending.lock().unwrap(), Some("app-payload"));

    // `RuneIosSceneDelegate::scene:willConnectToSession:options:` takes `PENDING_APP`, harvests
    // `connectionOptions.URLContexts`, and settles `INBOX`.
    assert_eq!(take_for_scene_connect(&pending, true), Some("app-payload"));
    assert!(pending.lock().unwrap().is_none());
    assert!(dispatch_incoming_url(&INBOX, "myapp://scene-launch?code=42"));
    INBOX.settle(&TestGlue);

    // Subsequent scene reconnect sees `None` cleanly.
    assert_eq!(take_for_scene_connect(&pending, true), None);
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
    assert_eq!(take_for_scene_connect(&pending, true), None);
}
