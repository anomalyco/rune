use std::ffi::OsStr;

use super::{
    X11_TEXT_PROBE_ORDER, x11_advertised_metadata_atoms, x11_display_available,
    x11_encode_string_target, x11_matches_selection_notify, x11_normalize_text_bytes,
    x11_offered_target_names, x11_reply_type_atom, x11_resolve_target_mime,
    x11_save_targets_names, x11_selection_atom, x11_should_clear_ownership,
    x11_should_save_targets, x11_unwatched_incr_windows, x11_wait_write_reply,
};
use crate::clipboard::offer::{
    ClipboardOffer, MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST,
    SelectionKind, assemble_offered_content,
};
use crate::clipboard::{ClipboardContent, ClipboardImage};

#[test]
fn display_available_requires_non_empty_env_value() {
    assert!(!x11_display_available(None));
    assert!(!x11_display_available(Some(OsStr::new(""))));
    assert!(x11_display_available(Some(OsStr::new(":0"))));
    assert!(x11_display_available(Some(OsStr::new(":1.0"))));
}

#[test]
fn save_targets_applies_only_to_non_secret_clipboard_selections() {
    assert!(x11_should_save_targets(SelectionKind::Clipboard, false));
    assert!(!x11_should_save_targets(SelectionKind::Clipboard, true));
    assert!(!x11_should_save_targets(SelectionKind::Primary, false));
    assert!(!x11_should_save_targets(SelectionKind::Primary, true));
}

#[test]
fn reply_type_atom_maps_text_target_to_utf8_string_and_preserves_others() {
    const TEXT_ATOM: u32 = 400;
    const UTF8_ATOM: u32 = 401;
    const PNG_ATOM: u32 = 402;
    const STRING_ATOM: u32 = 31;

    assert_eq!(x11_reply_type_atom(TEXT_ATOM, TEXT_ATOM, UTF8_ATOM), UTF8_ATOM);
    assert_eq!(x11_reply_type_atom(UTF8_ATOM, TEXT_ATOM, UTF8_ATOM), UTF8_ATOM);
    assert_eq!(x11_reply_type_atom(STRING_ATOM, TEXT_ATOM, UTF8_ATOM), STRING_ATOM);
    assert_eq!(x11_reply_type_atom(PNG_ATOM, TEXT_ATOM, UTF8_ATOM), PNG_ATOM);
}

#[test]
fn primary_selection_ownership_and_targets_isolate_from_clipboard() {
    const CLIP: u32 = 100;
    const PRIM: u32 = 1;
    const WIN: u32 = 42;

    assert_eq!(x11_selection_atom(SelectionKind::Clipboard, CLIP, PRIM), CLIP);
    assert_eq!(x11_selection_atom(SelectionKind::Primary, CLIP, PRIM), PRIM);
    assert!(x11_should_clear_ownership(PRIM, PRIM, WIN, WIN));
    assert!(!x11_should_clear_ownership(CLIP, PRIM, WIN, WIN));
    assert!(!x11_should_clear_ownership(PRIM, CLIP, WIN, WIN));
    assert!(!x11_should_clear_ownership(PRIM, PRIM, WIN + 1, WIN));

    let offer = ClipboardOffer::new().text("primary text");
    let formats = offer.formats();
    let targets = x11_offered_target_names(&formats, false);
    assert!(targets.iter().any(|t| t == "UTF8_STRING"));
    assert!(targets.iter().any(|t| t == "STRING"));
    assert!(targets.iter().any(|t| t == "TEXT"));
    assert_eq!(x11_resolve_target_mime("TEXT", &formats), Some(MIME_TEXT_UTF8));
    assert_eq!(x11_resolve_target_mime("STRING", &formats), Some(MIME_TEXT_UTF8));
}

#[test]
fn normalize_text_bytes_decodes_latin1_string_and_text_without_touching_raw_or_binary() {
    // Valid UTF-8 passes through unchanged.
    let utf8 = "café".as_bytes().to_vec();
    assert_eq!(x11_normalize_text_bytes(MIME_TEXT_UTF8, "UTF8_STRING", false, utf8.clone()), utf8);

    // ISO-8859-1 bytes from STRING target decode to UTF-8 when caller requested UTF-8 text.
    let latin1 = vec![b'c', b'a', b'f', 0xE9];
    assert_eq!(
        x11_normalize_text_bytes(MIME_TEXT_UTF8, "STRING", true, latin1.clone()),
        "café".as_bytes(),
    );
    assert_eq!(
        x11_normalize_text_bytes(MIME_TEXT_PLAIN, "TEXT", true, latin1.clone()),
        "café".as_bytes(),
    );
    assert_eq!(
        x11_normalize_text_bytes("UTF8_STRING", "TEXT", false, latin1.clone()),
        "café".as_bytes(),
    );

    // Explicit raw "STRING" format requests preserve original bytes verbatim.
    assert_eq!(x11_normalize_text_bytes("STRING", "STRING", true, latin1.clone()), latin1);

    // Non-text MIME payloads (like image/png) are never transcoded.
    let png_like = vec![0x89, b'P', b'N', b'G', 0xE9];
    assert_eq!(x11_normalize_text_bytes(MIME_PNG, MIME_PNG, true, png_like.clone()), png_like);

    // Strict UTF8_STRING target with invalid UTF-8 and non-STRING reply type stays untouched.
    let bad_utf8 = vec![0xFF, 0xFE];
    assert_eq!(
        x11_normalize_text_bytes(MIME_TEXT_UTF8, "UTF8_STRING", false, bad_utf8.clone()),
        bad_utf8,
    );
}

#[test]
fn legacy_x11_probe_order_and_rich_offer_roundtrip_cover_text_html_png_and_files() {
    assert_eq!(
        X11_TEXT_PROBE_ORDER,
        ["UTF8_STRING", MIME_TEXT_UTF8, MIME_TEXT_PLAIN, "STRING", "TEXT"],
    );

    // Legacy owner rejecting TARGETS and only answering TEXT with Latin-1 bytes:
    let legacy = assemble_offered_content(Vec::new(), false, |requested, matched| {
        if matched == "TEXT" {
            Some(x11_normalize_text_bytes(requested, matched, true, vec![b'c', b'a', b'f', 0xE9]))
        } else {
            None
        }
    })
    .expect("legacy TEXT fallback should decode");
    assert_eq!(legacy.text(), "café");

    // Multi-format offer roundtrip through X11 target names (HTML + text + PNG + file URIs):
    let sample_file = std::env::temp_dir().join("rune-x11-example.txt");
    let png_img = ClipboardImage::from_rgba(1, 1, &[255, 0, 128, 255]).expect("encode 1x1 PNG");
    let content = ClipboardContent::new("hello")
        .with_html("<b>hello</b>")
        .with_image(png_img.clone())
        .with_files([sample_file.clone()]);
    let offer = ClipboardOffer::from_content(&content);
    let formats = offer.formats();
    let advertised = x11_offered_target_names(&formats, false);
    assert!(advertised.iter().any(|t| t == MIME_HTML));
    assert!(advertised.iter().any(|t| t == MIME_PNG));
    assert!(advertised.iter().any(|t| t == MIME_URI_LIST));
    assert!(advertised.iter().any(|t| t == "UTF8_STRING"));

    let saved = x11_save_targets_names(&formats);
    assert!(saved.iter().any(|t| t == MIME_PNG));
    assert!(saved.iter().any(|t| t == MIME_HTML));
    assert!(saved.iter().any(|t| t == MIME_URI_LIST));

    let read_back = assemble_offered_content(advertised, true, |_, matched| {
        let resolved = x11_resolve_target_mime(matched, &formats)?;
        offer.resolve(resolved)
    })
    .expect("assembled rich X11 content");
    assert_eq!(read_back.text(), "hello");
    assert_eq!(read_back.html(), Some("<b>hello</b>"));
    assert_eq!(read_back.image().map(ClipboardImage::size), Some((1, 1)));
    assert_eq!(read_back.files(), &[sample_file]);
}

#[test]
fn advertised_metadata_atoms_omit_save_targets_for_secrets_and_primary() {
    const TARGETS: u32 = 10;
    const TIMESTAMP: u32 = 11;
    const MULTIPLE: u32 = 12;
    const SAVE_TARGETS: u32 = 13;

    assert_eq!(
        x11_advertised_metadata_atoms(SelectionKind::Clipboard, false, TARGETS, TIMESTAMP, MULTIPLE, SAVE_TARGETS),
        vec![TARGETS, TIMESTAMP, MULTIPLE, SAVE_TARGETS],
    );
    assert_eq!(
        x11_advertised_metadata_atoms(SelectionKind::Clipboard, true, TARGETS, TIMESTAMP, MULTIPLE, SAVE_TARGETS),
        vec![TARGETS, TIMESTAMP, MULTIPLE],
    );
    assert_eq!(
        x11_advertised_metadata_atoms(SelectionKind::Primary, false, TARGETS, TIMESTAMP, MULTIPLE, SAVE_TARGETS),
        vec![TARGETS, TIMESTAMP, MULTIPLE],
    );
    assert_eq!(
        x11_advertised_metadata_atoms(SelectionKind::Primary, true, TARGETS, TIMESTAMP, MULTIPLE, SAVE_TARGETS),
        vec![TARGETS, TIMESTAMP, MULTIPLE],
    );
}

#[test]
fn outgoing_string_target_encodes_latin1_and_declines_non_latin1() {
    assert_eq!(x11_encode_string_target(b"hello"), Some(b"hello".to_vec()));
    assert_eq!(
        x11_encode_string_target("café\u{00ff}".as_bytes()),
        Some(vec![b'c', b'a', b'f', 0xE9, 0xFF]),
    );
    assert_eq!(x11_encode_string_target("日本語".as_bytes()), None);
    assert_eq!(x11_encode_string_target("ok 😀".as_bytes()), None);
    assert_eq!(x11_encode_string_target(&[0xFF, 0xFE]), None);
}

#[test]
fn legacy_string_fallback_probe_requests_utf8_so_latin1_normalizes() {
    let legacy = assemble_offered_content(Vec::new(), false, |requested, matched| {
        if matched == "STRING" {
            assert_eq!(requested, MIME_TEXT_UTF8);
            Some(x11_normalize_text_bytes(requested, matched, true, vec![b'c', b'a', b'f', 0xE9]))
        } else {
            None
        }
    })
    .expect("legacy STRING fallback should normalize Latin-1 to UTF-8");
    assert_eq!(legacy.text(), "café");
}

#[test]
fn x11_write_wait_cancels_unclaimed_timeout_and_awaits_claimed_reply() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    // 1. Unclaimed write times out, marks cancelled=true, and fires on_lost.
    let lost = Arc::new(AtomicBool::new(false));
    let lost_cb = Arc::clone(&lost);
    let offer = ClipboardOffer::new().text("secret").on_lost(move || {
        lost_cb.store(true, Ordering::Release);
    });
    let cancelled = Arc::new(AtomicBool::new(false));
    let (_tx, rx) = mpsc::channel::<Result<(), String>>();
    let err = x11_wait_write_reply(&offer, &cancelled, &rx, Duration::from_millis(5));
    assert!(err.is_err());
    assert!(cancelled.load(Ordering::Acquire));
    assert!(lost.load(Ordering::Acquire));

    // 2. Already-claimed write finishes after timeout and returns worker's Ok(()).
    let lost2 = Arc::new(AtomicBool::new(false));
    let lost2_cb = Arc::clone(&lost2);
    let offer2 = ClipboardOffer::new().text("claimed").on_lost(move || {
        lost2_cb.store(true, Ordering::Release);
    });
    let cancelled2 = Arc::new(AtomicBool::new(false));
    assert!(!cancelled2.swap(true, Ordering::AcqRel));
    let (tx2, rx2) = mpsc::channel();
    let handle = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(20));
        tx2.send(Ok(())).unwrap();
    });
    let ok = x11_wait_write_reply(&offer2, &cancelled2, &rx2, Duration::ZERO);
    handle.join().unwrap();
    assert_eq!(ok, Ok(()));
    assert!(!lost2.load(Ordering::Acquire));
}

#[test]
fn selection_notify_matcher_filters_stale_slots_and_distinguishes_rejection() {
    const WIN: u32 = 10;
    const CLIP: u32 = 20;
    const PRIM: u32 = 1;
    const TGT: u32 = 30;
    const PROP0: u32 = 40;
    const PROP1: u32 = 41;
    const NONE: u32 = 0;

    assert_eq!(
        x11_matches_selection_notify(WIN, CLIP, TGT, PROP0, WIN, CLIP, TGT, PROP0, NONE),
        Some(true),
    );
    assert_eq!(
        x11_matches_selection_notify(WIN, CLIP, TGT, NONE, WIN, CLIP, TGT, PROP0, NONE),
        Some(false),
    );
    // Late reply targeting a rotated-away property slot must be ignored.
    assert_eq!(
        x11_matches_selection_notify(WIN, CLIP, TGT, PROP1, WIN, CLIP, TGT, PROP0, NONE),
        None,
    );
    // Mismatched target (including NONE rejection), selection, or requestor must be ignored.
    assert_eq!(
        x11_matches_selection_notify(WIN, CLIP, TGT + 1, PROP0, WIN, CLIP, TGT, PROP0, NONE),
        None,
    );
    assert_eq!(
        x11_matches_selection_notify(WIN, CLIP, TGT + 1, NONE, WIN, CLIP, TGT, PROP0, NONE),
        None,
    );
    assert_eq!(
        x11_matches_selection_notify(WIN, PRIM, TGT, PROP0, WIN, CLIP, TGT, PROP0, NONE),
        None,
    );
    assert_eq!(
        x11_matches_selection_notify(WIN + 1, CLIP, TGT, PROP0, WIN, CLIP, TGT, PROP0, NONE),
        None,
    );
}

#[test]
fn unwatched_incr_windows_excludes_self_and_active_windows_and_deduplicates() {
    const SELF: u32 = 100;

    assert_eq!(
        x11_unwatched_incr_windows(SELF, [SELF, 200, 201, 200, 202], [201, 300]),
        vec![200, 202],
    );
    assert!(x11_unwatched_incr_windows(SELF, [SELF], []).is_empty());
    assert!(x11_unwatched_incr_windows(SELF, [], [200]).is_empty());
    assert!(x11_unwatched_incr_windows(SELF, [200, 200], [200]).is_empty());
    assert_eq!(x11_unwatched_incr_windows(SELF, [200], []), vec![200]);
}

#[test]
fn save_targets_notify_classification_checks_target_and_rejection() {
    use super::x11_classify_save_targets_notify;
    use crate::clipboard::ClipboardHandoffOutcome;

    const WIN: u32 = 10;
    const MGR: u32 = 20;
    const SAVE: u32 = 30;
    const PROP: u32 = 40;
    const NONE: u32 = 0;

    assert_eq!(
        x11_classify_save_targets_notify(WIN, MGR, SAVE, PROP, WIN, MGR, SAVE, NONE),
        Some(ClipboardHandoffOutcome::Saved),
    );
    assert_eq!(
        x11_classify_save_targets_notify(WIN, MGR, SAVE, NONE, WIN, MGR, SAVE, NONE),
        Some(ClipboardHandoffOutcome::Rejected),
    );
    // Unrelated target, selection, or requestor must be ignored.
    assert_eq!(
        x11_classify_save_targets_notify(WIN, MGR, SAVE + 1, PROP, WIN, MGR, SAVE, NONE),
        None,
    );
    assert_eq!(
        x11_classify_save_targets_notify(WIN, MGR + 1, SAVE, PROP, WIN, MGR, SAVE, NONE),
        None,
    );
    assert_eq!(
        x11_classify_save_targets_notify(WIN + 1, MGR, SAVE, PROP, WIN, MGR, SAVE, NONE),
        None,
    );
}

#[test]
fn save_targets_wait_distinguishes_timeout_saved_rejected_eintr_and_zero() {
    use std::cell::Cell;
    use std::time::Duration;
    use super::{SaveTargetsPoll, x11_handoff_join_bound, x11_wait_save_targets};
    use crate::clipboard::{ClipboardHandoffOutcome, DEFAULT_HANDOFF_TIMEOUT};

    // Zero timeout skips without draining or polling.
    assert_eq!(
        x11_wait_save_targets(
            Duration::ZERO,
            rune_core::time::now,
            || panic!("zero timeout must not drain"),
            |_| panic!("zero timeout must not poll"),
        ),
        ClipboardHandoffOutcome::Skipped,
    );

    // Manager accepts SAVE_TARGETS and never replies -> TimedOut once deadline passes.
    let base = rune_core::time::now();
    let elapsed = Cell::new(Duration::ZERO);
    let outcome = x11_wait_save_targets(
        Duration::from_millis(50),
        || base + elapsed.get(),
        || None,
        |rem| {
            assert!(rem <= Duration::from_millis(50));
            elapsed.set(elapsed.get() + rem);
            SaveTargetsPoll::Timeout
        },
    );
    assert_eq!(outcome, ClipboardHandoffOutcome::TimedOut);
    assert_eq!(elapsed.get(), Duration::from_millis(50));

    // Manager replies after an EINTR and an unrelated wakeup, before the deadline -> Saved.
    let elapsed = Cell::new(Duration::ZERO);
    let step = Cell::new(0u32);
    let outcome = x11_wait_save_targets(
        Duration::from_millis(200),
        || base + elapsed.get(),
        || (step.get() >= 2).then_some(ClipboardHandoffOutcome::Saved),
        |_| {
            let n = step.get();
            step.set(n + 1);
            elapsed.set(elapsed.get() + Duration::from_millis(10));
            if n == 0 { SaveTargetsPoll::Interrupted } else { SaveTargetsPoll::Ready }
        },
    );
    assert_eq!(outcome, ClipboardHandoffOutcome::Saved);

    // Duration::MAX never overflows Instant arithmetic.
    let outcome = x11_wait_save_targets(
        Duration::MAX,
        || base,
        || Some(ClipboardHandoffOutcome::Rejected),
        |_| SaveTargetsPoll::Error,
    );
    assert_eq!(outcome, ClipboardHandoffOutcome::Rejected);

    // Join bound stays at base for default 200 ms, grows for larger timeouts, and clamps MAX.
    let base_bound = Duration::from_millis(500);
    assert_eq!(x11_handoff_join_bound(DEFAULT_HANDOFF_TIMEOUT, base_bound), base_bound);
    assert_eq!(
        x11_handoff_join_bound(Duration::from_secs(2), base_bound),
        Duration::from_millis(2100),
    );
    assert!(x11_handoff_join_bound(Duration::MAX, base_bound) <= Duration::from_secs(3601));

    // Multi-MIME PRIMARY offer advertises both text/uri-list and plain-text aliases without SAVE_TARGETS.
    let offer = ClipboardOffer::new()
        .mime(MIME_URI_LIST, b"file:///tmp/a.txt\r\n".to_vec())
        .text("/tmp/a.txt");
    let formats = offer.formats();
    let targets = x11_offered_target_names(&formats, false);
    assert!(targets.iter().any(|t| t == MIME_URI_LIST));
    assert!(targets.iter().any(|t| t == MIME_TEXT_UTF8));
    assert!(targets.iter().any(|t| t == "UTF8_STRING"));
    assert_eq!(x11_resolve_target_mime(MIME_URI_LIST, &formats), Some(MIME_URI_LIST));
    assert_eq!(x11_resolve_target_mime("UTF8_STRING", &formats), Some(MIME_TEXT_UTF8));
    assert!(!x11_should_save_targets(SelectionKind::Primary, false));
}
