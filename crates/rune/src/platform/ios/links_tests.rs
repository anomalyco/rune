use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::open_url::OpenUrlError;
use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, Cx, Env, Runtime, el};

use super::links::*;

#[derive(Default)]
struct IosGlue {
    installs: Cell<usize>,
    removes: Cell<usize>,
}

impl Glue for IosGlue {
    fn handled_elsewhere(&self) -> bool {
        false
    }
    fn install(&self) -> bool {
        self.installs.set(self.installs.get() + 1);
        true
    }
    fn remove(&self) {
        self.removes.set(self.removes.get() + 1);
    }
}

fn fresh_inbox() -> &'static Inbox<String> {
    Box::leak(Box::new(Inbox::new()))
}

#[test]
fn prepare_outgoing_url_validates_and_encodes_non_ascii_outside_host() {
    assert_eq!(
        prepare_outgoing_url("  HTTPS://example.com/docs?q=1#top  ").as_deref(),
        Ok("https://example.com/docs?q=1#top"),
    );
    assert_eq!(
        prepare_outgoing_url("mailto:hello@example.com?subject=Hi").as_deref(),
        Ok("mailto:hello@example.com?subject=Hi"),
    );
    // Non-ASCII in path is percent-encoded; non-ASCII host stays intact for Foundation IDNA.
    assert_eq!(
        prepare_outgoing_url("https://münchen.de/café?x=1").as_deref(),
        Ok("https://münchen.de/caf%C3%A9?x=1"),
    );
    // Existing %XX escapes are preserved without double-encoding.
    assert_eq!(
        prepare_outgoing_url("https://example.com/a%20b/café").as_deref(),
        Ok("https://example.com/a%20b/caf%C3%A9"),
    );
}

#[test]
fn prepare_outgoing_url_rejects_unsafe_and_malformed_urls() {
    assert_eq!(prepare_outgoing_url(""), Err(OpenUrlError::Empty));
    assert_eq!(prepare_outgoing_url("   "), Err(OpenUrlError::Empty));
    assert_eq!(
        prepare_outgoing_url("javascript:alert(1)"),
        Err(OpenUrlError::UnsupportedScheme("javascript".into())),
    );
    assert_eq!(
        prepare_outgoing_url("file:///etc/passwd"),
        Err(OpenUrlError::UnsupportedScheme("file".into())),
    );
    assert_eq!(
        prepare_outgoing_url("myapp://open/123"),
        Err(OpenUrlError::UnsupportedScheme("myapp".into())),
    );
    for bad in [
        "example.com",
        "https://",
        "https://a b.example",
        "https://example.com/a\nb",
        "https://example.com/%ZZ",
        "https://example.com/%00",
        "mailto:",
        "mailto://example.com",
    ] {
        assert_eq!(prepare_outgoing_url(bad), Err(OpenUrlError::Invalid), "{bad:?}");
    }
}

#[test]
fn sanitize_incoming_url_accepts_custom_schemes_universal_links_and_file_urls() {
    for (raw, want) in [
        ("myapp://open/item/42?tab=details#top", "myapp://open/item/42?tab=details#top"),
        ("  my.app+v2://callback?code=AbC123  ", "my.app+v2://callback?code=AbC123"),
        ("https://example.com/universal/link?id=7", "https://example.com/universal/link?id=7"),
        ("file:///Documents/note.md", "file:///Documents/note.md"),
        ("mailto:team@example.com", "mailto:team@example.com"),
        ("MyApp://KeepCase/Path", "MyApp://KeepCase/Path"),
    ] {
        assert_eq!(sanitize_incoming_url(raw).as_deref(), Some(want), "{raw:?}");
    }
}

#[test]
fn sanitize_incoming_url_rejects_empty_control_whitespace_oversize_and_schemeless() {
    let too_long = format!("myapp://{}", "a".repeat(MAX_INCOMING_URL_LEN));
    for bad in [
        "",
        "   ",
        "//evil.example/path",
        "/relative/path",
        "no-scheme",
        "1bad://host",
        "bad_scheme://host",
        "://missing-scheme",
        "myapp:",
        "myapp://has space",
        "myapp://has\nnewline",
        "myapp://has\rcarriage",
        "myapp://has\0nul",
        "myapp://has\x07bell",
        too_long.as_str(),
    ] {
        assert_eq!(sanitize_incoming_url(bad), None, "must reject {bad:?}");
    }
}

#[test]
fn incoming_dispatch_buffers_launch_url_and_wakes_running_app() {
    let inbox = fresh_inbox();
    let glue = IosGlue::default();
    inbox.prepare(&glue);

    // Cold-launch URL arriving before the view attaches is buffered in arrival order.
    assert!(dispatch_incoming_url(inbox, "myapp://launch?step=1"));
    assert!(!dispatch_incoming_url(inbox, "   "));
    assert!(!dispatch_incoming_url(inbox, "myapp://bad\0nul"));

    let spec = AppSpec::new(
        "ios-links",
        (390.0, 844.0),
        Vec::<String>::new,
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
    );
    let app = App::new(spec).on_open_url(|seen, url, _| seen.push(url.to_owned()));
    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    app.shared.connect(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));

    let _guard = inbox.listen(&app, &glue).expect("iOS glue installs listener");
    inbox.settle(&glue);

    // Runtime URL wakes the view immediately.
    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(dispatch_incoming_url(inbox, "https://example.com/universal/42"));
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 1);

    let mut rt = Runtime::new(
        Vec::<String>::new(),
        |_: &Vec<String>, _: &mut Cx<Vec<String>>| el(),
        (390.0, 844.0),
        Env::new(true, 3.0),
    );
    for f in app.shared.take_updates() {
        rt.update_if(f);
    }
    assert_eq!(
        rt.state,
        vec![
            "myapp://launch?step=1".to_owned(),
            "https://example.com/universal/42".to_owned(),
        ]
    );
}

#[test]
fn incoming_dispatch_returns_false_after_settle_when_no_listener_exists() {
    let inbox = fresh_inbox();
    let glue = IosGlue::default();
    inbox.prepare(&glue);
    let plain = App::new(AppSpec::new("plain", (390.0, 844.0), || (), |_: &(), _: &mut Cx<()>| el()));
    assert!(inbox.listen(&plain, &glue).is_none());
    inbox.settle(&glue);
    assert!(!dispatch_incoming_url(inbox, "myapp://ignored"));
}

#[test]
fn ios_open_failure_log_redacts_sensitive_parts_and_omits_url_when_requested() {
    let url = "https://auth.example.com/oauth/authorize?state=s3cr3t&code_challenge=pkce#frag";

    let default_log = format_open_failure(url, false);
    assert_eq!(
        default_log,
        "rune: open_url(https://auth.example.com/<redacted>): UIApplication failed to open URL",
    );
    assert!(!default_log.contains("s3cr3t"));
    assert!(!default_log.contains("pkce"));
    assert!(!default_log.contains("frag"));

    let redacted_log = format_open_failure(url, true);
    assert_eq!(
        redacted_log,
        "rune: open_url(<redacted>): UIApplication failed to open URL",
    );
    assert!(!redacted_log.contains("auth.example.com"));
    assert!(!redacted_log.contains("https"));
}

#[test]
fn ios_open_app_settings_uses_public_uikit_constant_without_relaxing_open_url() {
    assert_eq!(
        prepare_outgoing_url("app-settings:"),
        Err(OpenUrlError::UnsupportedScheme("app-settings".into())),
    );
    let src = include_str!("links.rs");
    assert!(src.contains("static UIApplicationOpenSettingsURLString: *const AnyObject;"));
    assert!(src.contains("openURL: ns_url.as_ptr()"));
    assert!(src.contains("NSThread::is_main_thread()"));
    assert!(src.contains("main_queue::on_main"));
    let forbidden = concat!("App-", "Prefs:");
    assert!(!src.contains(forbidden));
}