use std::cell::Cell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::open_url::incoming::{Glue, Inbox};
use crate::{App, AppSpec, Cx, WindowSpec, el};

use super::links::*;
use super::stack::PageStack;

#[derive(Default)]
struct AndroidGlue {
    installs: Cell<usize>,
    removes: Cell<usize>,
}

impl Glue for AndroidGlue {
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

#[derive(Default)]
struct RecordedState {
    seen: Arc<Mutex<Vec<String>>>,
    frames_seen_at_open: Arc<Mutex<Vec<usize>>>,
    view_calls: Arc<AtomicUsize>,
}

fn recorded_app(
    seen: Arc<Mutex<Vec<String>>>,
    frames_seen_at_open: Arc<Mutex<Vec<usize>>>,
    view_calls: Arc<AtomicUsize>,
) -> App<RecordedState> {
    let spec = AppSpec::new(
        "android-links",
        (360.0, 800.0),
        RecordedState::default,
        |state: &RecordedState, _: &mut Cx<RecordedState>| {
            state.view_calls.fetch_add(1, Ordering::SeqCst);
            el()
        },
    );
    App::new(spec)
        .init(move || RecordedState {
            seen: Arc::clone(&seen),
            frames_seen_at_open: Arc::clone(&frames_seen_at_open),
            view_calls: Arc::clone(&view_calls),
        })
        .on_open_url(|state, url, _| {
        state.seen.lock().unwrap().push(url.to_owned());
        state
            .frames_seen_at_open
            .lock()
            .unwrap()
            .push(state.view_calls.load(Ordering::SeqCst));
    })
}

fn plain_app() -> App<()> {
    App::new(AppSpec::new("plain", (360.0, 800.0), || (), |_: &(), _: &mut Cx<()>| el()))
}

#[test]
fn cold_launch_queue_buffers_and_flushes_in_order_before_first_frame() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();

    // Arrives even before `prepare` (cold process launch before nativeInit / page attach).
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://callback?code=1"),
    ));
    inbox.prepare(&glue);
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("https://example.com/item/42?tab=info"),
    ));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_open = Arc::new(Mutex::new(Vec::new()));
    let view_calls = Arc::new(AtomicUsize::new(0));
    let app = recorded_app(Arc::clone(&seen), Arc::clone(&frames_at_open), Arc::clone(&view_calls));
    let _guard = inbox.listen(&app, &glue).expect("listener installs");
    inbox.settle(&glue);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Startup `set_initial` pumps `Shared` and flushes buffered cold-launch URLs before the first
    // frame draws.
    assert_eq!(view_calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            "myapp://callback?code=1".to_owned(),
            "https://example.com/item/42?tab=info".to_owned(),
        ]
    );
    assert_eq!(*frames_at_open.lock().unwrap(), vec![0, 0]);

    // Subsequent pump and first frame render once without replaying buffered URLs.
    assert!(!stack.pump());
    stack.step_top_frame(0.0);
    assert!(view_calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(seen.lock().unwrap().len(), 2);
}

#[test]
fn single_delivery_skips_recreation_and_recents_history() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();
    inbox.prepare(&glue);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_open = Arc::new(Mutex::new(Vec::new()));
    let app = recorded_app(Arc::clone(&seen), Arc::clone(&frames_at_open), Arc::new(AtomicUsize::new(0)));
    let _guard = inbox.listen(&app, &glue).expect("listener installs");
    inbox.settle(&glue);

    // Cold create with savedInstanceState == null delivers once.
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://callback?code=once"),
    ));
    // Rotation / activity recreation (savedInstanceState != null) must NOT redeliver.
    assert!(!dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: true },
        Some(ACTION_VIEW),
        0,
        Some("myapp://callback?code=once"),
    ));
    // Reopening from Android Recents (FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY) must NOT redeliver.
    assert!(!dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        Some("myapp://callback?code=once"),
    ));
    // Combined with other activity flags, LAUNCHED_FROM_HISTORY still blocks stale replay.
    assert!(!dispatch_view_intent(
        inbox,
        IntentSource::NewIntent,
        Some(ACTION_VIEW),
        FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY | 0x1000_0000,
        Some("myapp://callback?code=once"),
    ));

    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    assert_eq!(*seen.lock().unwrap(), vec!["myapp://callback?code=once".to_owned()]);
    assert!(!stack.pump());
}

#[test]
fn warm_launch_new_intent_delivers_immediately_wakes_and_allows_same_url_again() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();
    inbox.prepare(&glue);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_open = Arc::new(Mutex::new(Vec::new()));
    let app = recorded_app(Arc::clone(&seen), Arc::clone(&frames_at_open), Arc::new(AtomicUsize::new(0)));
    let _guard = inbox.listen(&app, &glue).expect("listener installs");
    inbox.settle(&glue);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    // Cold launch delivers myapp://callback?code=1.
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://callback?code=1"),
    ));
    assert!(stack.pump());

    // Warm onNewIntent with the exact same URL must deliver again and wake the host.
    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::NewIntent,
        Some(ACTION_VIEW),
        0,
        Some("myapp://callback?code=1"),
    ));
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 1);
    assert!(stack.pump());

    // Distinct warm URL delivers and wakes again.
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::NewIntent,
        Some(ACTION_VIEW),
        0,
        Some("myapp://item/99"),
    ));
    assert_eq!(wakes.load(Ordering::SeqCst), wakes_before + 2);
    assert!(stack.pump());

    assert_eq!(
        *seen.lock().unwrap(),
        vec![
            "myapp://callback?code=1".to_owned(),
            "myapp://callback?code=1".to_owned(),
            "myapp://item/99".to_owned(),
        ]
    );
}

#[test]
fn non_view_actions_and_empty_or_null_uris_are_filtered() {
    for (action, data) in [
        (None, Some("myapp://callback?code=1")),
        (Some(""), Some("myapp://callback?code=1")),
        (Some("android.intent.action.MAIN"), Some("myapp://callback?code=1")),
        (Some("android.intent.action.SEND"), Some("myapp://callback?code=1")),
        (Some("android.intent.action.view"), Some("myapp://callback?code=1")),
        (Some(ACTION_VIEW), None),
        (Some(ACTION_VIEW), Some("")),
        (Some(ACTION_VIEW), Some("   \t\r\n  ")),
        (Some(ACTION_VIEW), Some("//scheme-relative.example/path")),
        (Some(ACTION_VIEW), Some("/relative/path")),
        (Some(ACTION_VIEW), Some("no-scheme")),
        (Some(ACTION_VIEW), Some("myapp:")),
        (Some(ACTION_VIEW), Some("1bad://host")),
        (Some(ACTION_VIEW), Some("bad_scheme://host")),
        (Some(ACTION_VIEW), Some("myapp://has space")),
        (Some(ACTION_VIEW), Some("myapp://has\nnewline")),
        (Some(ACTION_VIEW), Some("myapp://has\0nul")),
    ] {
        assert_eq!(
            extract_view_intent_url(IntentSource::Create { recreated: false }, action, 0, data),
            None,
            "must filter action={action:?} data={data:?}"
        );
        assert_eq!(
            extract_view_intent_url(IntentSource::NewIntent, action, 0, data),
            None,
            "must filter NewIntent action={action:?} data={data:?}"
        );
    }
}

#[test]
fn decode_utf16_and_utf8_accept_valid_uris_and_reject_invalid_encodings() {
    for (raw, want) in [
        ("myapp://callback?code=1", "myapp://callback?code=1"),
        ("  my.app+v2://auth/done#ok  ", "my.app+v2://auth/done#ok"),
        ("https://example.com/links/7", "https://example.com/links/7"),
        ("content://dev.rune.provider/doc/5", "content://dev.rune.provider/doc/5"),
        ("file:///storage/emulated/0/note.md", "file:///storage/emulated/0/note.md"),
        ("mailto:team@example.com", "mailto:team@example.com"),
        ("myapp://search?q=café", "myapp://search?q=café"),
        // Valid supplementary-plane emoji (UTF-16 surrogate pair 0xD83D 0xDE80).
        ("myapp://open/🚀", "myapp://open/🚀"),
    ] {
        let utf16: Vec<u16> = raw.encode_utf16().collect();
        assert_eq!(decode_utf16_url(&utf16).as_deref(), Some(want), "{raw:?}");
        assert_eq!(decode_utf8_url(raw.as_bytes()).as_deref(), Some(want), "{raw:?}");
    }

    // Empty and whitespace-only UTF-16 slices.
    assert_eq!(decode_utf16_url(&[]), None);
    assert_eq!(decode_utf16_url(&[0x0020, 0x0009, 0x000A, 0x000D]), None);

    // Unpaired UTF-16 surrogates (cannot represent valid UTF-8).
    let prefix: Vec<u16> = "myapp://bad/".encode_utf16().collect();
    for bad_tail in [vec![0xD800u16], vec![0xDC00u16], vec![0xDC00u16, 0xD800u16], vec![0x0000u16]] {
        let mut units = prefix.clone();
        units.extend(bad_tail);
        assert_eq!(decode_utf16_url(&units), None);
    }

    // Invalid raw UTF-8 byte sequences.
    assert_eq!(decode_utf8_url(b"myapp://bad/\xff\xfe"), None);
    assert_eq!(decode_utf8_url(b"myapp://bad/\xc3\x28"), None);

    // Oversize ASCII (> MAX_INCOMING_URL_LEN UTF-16 code units).
    let too_long_ascii: Vec<u16> = format!("myapp://{}", "a".repeat(MAX_INCOMING_URL_LEN))
        .encode_utf16()
        .collect();
    assert_eq!(decode_utf16_url(&too_long_ascii), None);

    // Oversize UTF-8 byte length even when UTF-16 code unit count is under MAX_INCOMING_URL_LEN.
    let too_long_multibyte: Vec<u16> = format!("myapp://{}", "中".repeat(6_000))
        .encode_utf16()
        .collect();
    assert!(too_long_multibyte.len() < MAX_INCOMING_URL_LEN);
    assert_eq!(decode_utf16_url(&too_long_multibyte), None);
}

#[test]
fn settle_without_listener_drops_buffered_links_and_rejects_later_ones() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();
    inbox.prepare(&glue);
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://dropped"),
    ));
    let app = plain_app();
    assert!(inbox.listen(&app, &glue).is_none());
    inbox.settle(&glue);
    assert!(!dispatch_view_intent(
        inbox,
        IntentSource::NewIntent,
        Some(ACTION_VIEW),
        0,
        Some("myapp://ignored"),
    ));

    // A later activity in the same process with `on_open_url` can still re-attach cleanly without
    // receiving the stale pre-settle URL.
    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_open = Arc::new(Mutex::new(Vec::new()));
    let next = recorded_app(Arc::clone(&seen), Arc::clone(&frames_at_open), Arc::new(AtomicUsize::new(0)));
    let _guard = inbox.listen(&next, &glue).expect("re-attaches after Closed");
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://fresh"),
    ));
    let mut stack = PageStack::new(Arc::new(|| {}));
    stack.set_initial(vec![WindowSpec::from_app("main", next).into()]);
    assert_eq!(*seen.lock().unwrap(), vec!["myapp://fresh".to_owned()]);
    assert!(!stack.pump());
}

#[test]
fn secondary_window_receives_buffered_cold_launch_and_listener_teardown_stops_old_page() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();
    inbox.prepare(&glue);
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::Create { recreated: false },
        Some(ACTION_VIEW),
        0,
        Some("myapp://auth?code=abc"),
    ));

    let primary = plain_app();
    assert!(inbox.listen(&primary, &glue).is_none());

    let seen_a = Arc::new(Mutex::new(Vec::new()));
    let frames_a = Arc::new(Mutex::new(Vec::new()));
    let page_a = recorded_app(Arc::clone(&seen_a), Arc::clone(&frames_a), Arc::new(AtomicUsize::new(0)));
    let guard_a = inbox.listen(&page_a, &glue).expect("secondary attaches");
    inbox.settle(&glue);

    let mut stack_a = PageStack::new(Arc::new(|| {}));
    stack_a.set_initial(vec![WindowSpec::from_app("auth", page_a).into()]);
    assert_eq!(*seen_a.lock().unwrap(), vec!["myapp://auth?code=abc".to_owned()]);
    assert!(!stack_a.pump());

    // Destroy activity A; attach activity B (same process). New links go only to B.
    drop(guard_a);
    let seen_b = Arc::new(Mutex::new(Vec::new()));
    let frames_b = Arc::new(Mutex::new(Vec::new()));
    let page_b = recorded_app(Arc::clone(&seen_b), Arc::clone(&frames_b), Arc::new(AtomicUsize::new(0)));
    let _guard_b = inbox.listen(&page_b, &glue).expect("new activity attaches");
    assert!(dispatch_view_intent(
        inbox,
        IntentSource::NewIntent,
        Some(ACTION_VIEW),
        0,
        Some("myapp://next"),
    ));
    let mut stack_b = PageStack::new(Arc::new(|| {}));
    stack_b.set_initial(vec![WindowSpec::from_app("main", page_b).into()]);
    assert_eq!(seen_a.lock().unwrap().len(), 1);
    assert_eq!(*seen_b.lock().unwrap(), vec!["myapp://next".to_owned()]);
    assert!(!stack_b.pump());
}

#[test]
fn android_open_app_settings_kotlin_and_jni_contract_match() {
    let kt = include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");
    let start = kt
        .find("fun openAppSettings(): String?")
        .expect("RuneView.openAppSettings must exist");
    let body = &kt[start..kt[start..].find("fun handleOpenUrl").map_or(kt.len(), |i| start + i)];
    assert!(body.contains("Settings.ACTION_APPLICATION_DETAILS_SETTINGS"));
    assert!(body.contains(r#"Uri.fromParts("package", pkg, null)"#));
    assert!(body.contains("Intent.FLAG_ACTIVITY_NEW_TASK"));
    assert!(body.contains("ActivityNotFoundException"));

    let host = include_str!("host/mod.rs");
    assert!(host.contains(r#"get_method(c"openAppSettings", c"()Ljava/lang/String;")"#));
}
