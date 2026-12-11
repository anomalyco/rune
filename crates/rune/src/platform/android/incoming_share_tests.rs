use std::cell::Cell;
use std::io::{self, Cursor, Read};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::file_dialog::FileHandleProvider;
use crate::open_url::incoming::{Glue, Inbox};
#[cfg(target_pointer_width = "64")]
use crate::runtime::Node;
use crate::share::incoming::listen_with_inbox;
#[cfg(target_pointer_width = "64")]
use crate::El;
use crate::{App, AppSpec, Cx, FileHandle, SharedContent, WindowSpec, el};

use super::incoming_share::*;
use super::links::{ACTION_VIEW, FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY, IntentSource};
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

struct ReadOnlyMockProvider {
    bytes: Vec<u8>,
    mime: Option<String>,
    size: Option<u64>,
}

impl FileHandleProvider for ReadOnlyMockProvider {
    fn reader(&self) -> io::Result<Box<dyn Read + Send>> {
        Ok(Box::new(Cursor::new(self.bytes.clone())))
    }

    fn mime(&self) -> Option<&str> {
        self.mime.as_deref()
    }

    fn size(&self) -> Option<u64> {
        self.size
    }
}

fn mock_file_handle(file: ValidatedSharedFile) -> FileHandle {
    let payload = format!("payload:{}", file.uri).into_bytes();
    let size = file.size.or(Some(payload.len() as u64));
    FileHandle::from_provider(
        file.name,
        ReadOnlyMockProvider {
            bytes: payload,
            mime: file.mime,
            size,
        },
    )
}

fn fresh_inbox() -> &'static Inbox<SharedContent> {
    Box::leak(Box::new(Inbox::new()))
}

#[derive(Default)]
struct RecordedState {
    seen: Arc<Mutex<Vec<SharedContent>>>,
    frames_at_share: Arc<Mutex<Vec<usize>>>,
    view_calls: Arc<AtomicUsize>,
}

fn recorded_app(
    seen: Arc<Mutex<Vec<SharedContent>>>,
    frames_at_share: Arc<Mutex<Vec<usize>>>,
    view_calls: Arc<AtomicUsize>,
) -> App<RecordedState> {
    let spec = AppSpec::new(
        "android-share",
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
            frames_at_share: Arc::clone(&frames_at_share),
            view_calls: Arc::clone(&view_calls),
        })
        .on_share(|state, content, _| {
            state.seen.lock().unwrap().push(content);
            state
                .frames_at_share
                .lock()
                .unwrap()
                .push(state.view_calls.load(Ordering::SeqCst));
        })
}

#[test]
fn cold_launch_share_buffers_and_flushes_before_first_frame_on_page_stack() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();

    let single_files = [RawSharedFile {
        uri: "content://com.example.photos/media/1".into(),
        name: "sunset.jpg".into(),
        mime: Some("image/jpeg".into()),
        size: Some(2048),
    }];
    let first_intent = RawShareIntent {
        source: IntentSource::Create { recreated: false },
        action: Some(ACTION_SEND),
        flags: 0,
        text: Some("hi"),
        subject: Some("Trip"),
        html: None,
        mime: Some("image/jpeg"),
        files: &single_files,
    };
    assert!(dispatch_share_intent(inbox, &first_intent, mock_file_handle));

    inbox.prepare(&glue);

    let multi_files = [
        RawSharedFile {
            uri: "content://com.example.docs/item/1".into(),
            name: "a.png".into(),
            mime: Some("image/png".into()),
            size: Some(100),
        },
        RawSharedFile {
            uri: "content://com.example.docs/item/2".into(),
            name: "b.png".into(),
            mime: Some("image/png".into()),
            size: Some(200),
        },
    ];
    let second_intent = RawShareIntent {
        source: IntentSource::Create { recreated: false },
        action: Some(ACTION_SEND_MULTIPLE),
        flags: 0,
        text: None,
        subject: None,
        html: None,
        mime: Some("image/*"),
        files: &multi_files,
    };
    assert!(dispatch_share_intent(inbox, &second_intent, mock_file_handle));

    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_share = Arc::new(Mutex::new(Vec::new()));
    let view_calls = Arc::new(AtomicUsize::new(0));
    let app = recorded_app(
        Arc::clone(&seen),
        Arc::clone(&frames_at_share),
        Arc::clone(&view_calls),
    );
    let guard = listen_with_inbox(inbox, &app, &glue).expect("listener installs");
    inbox.settle(&glue);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);

    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(view_calls.load(Ordering::SeqCst), 0);
    assert!(
        stack.pump(),
        "buffered cold-launch shares should mark the page stack changed"
    );

    {
        let received = seen.lock().unwrap();
        assert_eq!(received.len(), 2);
        assert_eq!(received[0].text.as_deref(), Some("hi"));
        assert_eq!(received[0].subject.as_deref(), Some("Trip"));
        assert_eq!(received[0].mime.as_deref(), Some("image/jpeg"));
        assert_eq!(received[0].files.len(), 1);
        let file = &received[0].files[0];
        assert_eq!(file.name(), "sunset.jpg");
        assert_eq!(file.mime(), Some("image/jpeg"));
        assert_eq!(file.size(), Some(2048));
        assert!(file.path().is_none());
        assert_eq!(
            file.read_bytes().expect("readable content handle"),
            b"payload:content://com.example.photos/media/1"
        );
        let write_err = file
            .writer()
            .err()
            .expect("shared content handle must be read-only");
        assert_eq!(write_err.kind(), io::ErrorKind::Unsupported);

        assert_eq!(received[1].files.len(), 2);
        assert_eq!(received[1].files[0].name(), "a.png");
        assert_eq!(received[1].files[1].name(), "b.png");
    }
    assert_eq!(*frames_at_share.lock().unwrap(), vec![0, 0]);

    // Subsequent pump and first frame do not replay buffered shares.
    assert!(!stack.pump());
    stack.step_top_frame(0.0);
    assert!(view_calls.load(Ordering::SeqCst) >= 1);
    assert_eq!(seen.lock().unwrap().len(), 2);
    drop(guard);
}

#[test]
fn warm_launch_on_new_intent_delivers_live_shares_including_repeats() {
    let inbox = fresh_inbox();
    let glue = AndroidGlue::default();
    inbox.prepare(&glue);

    let seen = Arc::new(Mutex::new(Vec::new()));
    let frames_at_share = Arc::new(Mutex::new(Vec::new()));
    let view_calls = Arc::new(AtomicUsize::new(0));
    let app = recorded_app(
        Arc::clone(&seen),
        Arc::clone(&frames_at_share),
        Arc::clone(&view_calls),
    );
    let guard = listen_with_inbox(inbox, &app, &glue).expect("listener installs");
    inbox.settle(&glue);

    let wakes = Arc::new(AtomicUsize::new(0));
    let wake_count = Arc::clone(&wakes);
    let mut stack = PageStack::new(Arc::new(move || {
        wake_count.fetch_add(1, Ordering::SeqCst);
    }));
    stack.set_initial(vec![WindowSpec::from_app("main", app).into()]);
    stack.step_top_frame(0.0);

    let live_intent = RawShareIntent {
        source: IntentSource::NewIntent,
        action: Some(ACTION_SEND),
        flags: 0,
        text: Some("repeat me"),
        subject: None,
        html: None,
        mime: Some("text/plain"),
        files: &[],
    };

    let wakes_before = wakes.load(Ordering::SeqCst);
    assert!(dispatch_share_intent(inbox, &live_intent, mock_file_handle));
    assert!(wakes.load(Ordering::SeqCst) > wakes_before);
    assert!(stack.pump());

    assert!(dispatch_share_intent(inbox, &live_intent, mock_file_handle));
    assert!(stack.pump());

    let received = seen.lock().unwrap();
    assert_eq!(received.len(), 2);
    assert_eq!(received[0].text.as_deref(), Some("repeat me"));
    assert_eq!(received[1].text.as_deref(), Some("repeat me"));
    drop(guard);
}

#[test]
fn rotation_and_recents_history_intents_are_ignored() {
    let base = RawShareIntent {
        source: IntentSource::Create { recreated: true },
        action: Some(ACTION_SEND),
        flags: 0,
        text: Some("stale"),
        subject: None,
        html: None,
        mime: Some("text/plain"),
        files: &[],
    };
    assert!(extract_share_intent(&base).is_none());

    let from_history_create = RawShareIntent {
        source: IntentSource::Create { recreated: false },
        flags: FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        ..base
    };
    assert!(extract_share_intent(&from_history_create).is_none());

    let from_history_new_intent = RawShareIntent {
        source: IntentSource::NewIntent,
        flags: FLAG_ACTIVITY_LAUNCHED_FROM_HISTORY,
        ..base
    };
    assert!(extract_share_intent(&from_history_new_intent).is_none());
}

#[test]
fn non_share_actions_and_empty_or_untrusted_intents_are_ignored() {
    let view_intent = RawShareIntent {
        source: IntentSource::Create { recreated: false },
        action: Some(ACTION_VIEW),
        flags: 0,
        text: Some("hi"),
        subject: None,
        html: None,
        mime: Some("text/plain"),
        files: &[],
    };
    assert!(extract_share_intent(&view_intent).is_none());

    let no_action = RawShareIntent {
        action: None,
        ..view_intent
    };
    assert!(extract_share_intent(&no_action).is_none());

    let empty_text_and_files = RawShareIntent {
        action: Some(ACTION_SEND),
        text: Some(""),
        subject: Some(""),
        html: Some(""),
        mime: Some("text/plain"),
        files: &[],
        ..view_intent
    };
    assert!(extract_share_intent(&empty_text_and_files).is_none());

    let file_uri_only = [RawSharedFile {
        uri: "file:///data/data/dev.rune.app/shared_prefs/secret.xml".into(),
        name: "secret.xml".into(),
        mime: Some("text/xml".into()),
        size: Some(42),
    }];
    let untrusted_file_scheme = RawShareIntent {
        action: Some(ACTION_SEND),
        text: None,
        subject: None,
        html: None,
        mime: Some("text/xml"),
        files: &file_uri_only,
        ..view_intent
    };
    assert!(
        extract_share_intent(&untrusted_file_scheme).is_none(),
        "file:// URIs from external share intents must be rejected"
    );
}

#[test]
fn parsing_text_subject_html_and_multiple_uris_deduplicates_and_sanitizes() {
    let raw_files = [
        RawSharedFile {
            uri: "  content://com.android.providers.media/external/images/42  ".into(),
            name: "../../nested\\photo.png\n".into(),
            mime: Some("image/png".into()),
            size: Some(1234),
        },
        // Duplicate URI (as happens when EXTRA_STREAM and ClipData overlap).
        RawSharedFile {
            uri: "content://com.android.providers.media/external/images/42".into(),
            name: "duplicate.png".into(),
            mime: Some("image/png".into()),
            size: Some(9999),
        },
        // Non-content URI must be skipped without dropping valid siblings.
        RawSharedFile {
            uri: "javascript:alert(1)".into(),
            name: "bad.js".into(),
            mime: Some("text/javascript".into()),
            size: None,
        },
        // Valid content URI with empty display name falls back to URI segment.
        RawSharedFile {
            uri: "content://org.example.provider/docs/report.pdf?download=1".into(),
            name: String::new(),
            mime: Some("invalid mime".into()),
            size: None,
        },
    ];
    let intent = RawShareIntent {
        source: IntentSource::NewIntent,
        action: Some(ACTION_SEND_MULTIPLE),
        flags: 0,
        text: Some("  indented line\nsecond line  "),
        subject: Some("Quarterly Docs"),
        html: Some("<p>Quarterly Docs</p>"),
        mime: Some(" */* "),
        files: &raw_files,
    };

    let validated = extract_share_intent(&intent).expect("valid multi-share");
    assert_eq!(validated.text.as_deref(), Some("  indented line\nsecond line  "));
    assert_eq!(validated.subject.as_deref(), Some("Quarterly Docs"));
    assert_eq!(validated.html.as_deref(), Some("<p>Quarterly Docs</p>"));
    assert_eq!(validated.mime.as_deref(), Some("*/*"));
    assert_eq!(validated.files.len(), 2);

    assert_eq!(
        validated.files[0].uri,
        "content://com.android.providers.media/external/images/42"
    );
    assert_eq!(validated.files[0].name, "photo.png");
    assert_eq!(validated.files[0].mime.as_deref(), Some("image/png"));
    assert_eq!(validated.files[0].size, Some(1234));

    assert_eq!(
        validated.files[1].uri,
        "content://org.example.provider/docs/report.pdf?download=1"
    );
    assert_eq!(validated.files[1].name, "report.pdf");
    assert_eq!(validated.files[1].mime, None);
    assert_eq!(validated.files[1].size, None);
}

#[test]
fn utf16_strict_decoding_rejects_unpaired_surrogates_nuls_and_empty() {
    let valid_ascii: Vec<u16> = "hi\nthere".encode_utf16().collect();
    assert_eq!(
        decode_utf16_text(&valid_ascii, MAX_SHARED_TEXT_LEN).as_deref(),
        Some("hi\nthere")
    );

    let emoji: Vec<u16> = "note 🚀".encode_utf16().collect();
    assert_eq!(
        decode_utf16_text(&emoji, MAX_SHARED_TEXT_LEN).as_deref(),
        Some("note 🚀")
    );

    let unpaired_high = [b'a' as u16, 0xD800, b'b' as u16];
    assert!(decode_utf16_text(&unpaired_high, MAX_SHARED_TEXT_LEN).is_none());

    let with_nul = [b'a' as u16, 0, b'b' as u16];
    assert!(decode_utf16_text(&with_nul, MAX_SHARED_TEXT_LEN).is_none());

    assert!(decode_utf16_text(&[], MAX_SHARED_TEXT_LEN).is_none());
    assert!(decode_utf16_text(&valid_ascii, 4).is_none());
}

#[test]
fn sanitize_shared_uri_and_mime_enforce_bounds() {
    assert_eq!(
        sanitize_shared_uri("CONTENT://authority/path").as_deref(),
        Some("CONTENT://authority/path")
    );
    assert!(sanitize_shared_uri("content:///missing-authority").is_none());
    assert!(sanitize_shared_uri("content://").is_none());
    assert!(sanitize_shared_uri("https://example.com/a.png").is_none());
    assert!(sanitize_shared_uri("file:///etc/passwd").is_none());

    assert_eq!(sanitize_mime("image/png").as_deref(), Some("image/png"));
    assert!(sanitize_mime("image").is_none());
    assert!(sanitize_mime("image/png/extra").is_none());
    assert!(sanitize_mime("/png").is_none());
    assert!(sanitize_mime("image/").is_none());
    assert!(sanitize_mime("image/png\r\n").is_none());
    assert!(sanitize_mime("\r\nimage/png").is_none());
    assert!(sanitize_mime("\timage/png").is_none());
    assert!(sanitize_mime("image/png\t").is_none());
}

#[cfg(target_pointer_width = "64")]
#[test]
fn el_and_node_64bit_sizes_unchanged() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain 144 bytes");
}
