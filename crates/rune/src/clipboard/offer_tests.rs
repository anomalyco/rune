use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::offer::{
    MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, match_mime,
    normalize_offered_types, parse_uri_list_paths, uri_list_from_paths,
};
use super::windows::{
    WinFormatKind, decode_utf16_nul, encode_utf16_nul, mime_to_win_format, pack_hdrop,
    unpack_hdrop, win_format_name_to_mime,
};
use super::x11::{
    IncrReceiveStep, IncrReceiver, IncrSender, x11_filter_advertised_targets,
    x11_offered_target_names, x11_resolve_target_mime, x11_save_targets_names,
    x11_should_clear_ownership,
};
use super::*;
use crate::{El, Env, Runtime, el};

#[test]
fn offer_preserves_order_replaces_duplicates_and_validates_mimes() {
    let offer = ClipboardOffer::new()
        .mime("x-special/gnome-copied-files", b"cut\nfile:///a".to_vec())
        .mime("application/x-kde-cutselection", b"1".to_vec())
        .mime("", b"ignored".to_vec())
        .mime("bad mime", b"ignored".to_vec())
        .mime("bad\0mime", b"ignored".to_vec())
        .mime("x-special/gnome-copied-files", b"copy\nfile:///b".to_vec())
        .text("/b");

    assert_eq!(
        offer.formats(),
        vec![
            "x-special/gnome-copied-files",
            "application/x-kde-cutselection",
            MIME_TEXT_UTF8,
            MIME_TEXT_PLAIN,
        ]
    );
    assert_eq!(
        offer.resolve("x-special/gnome-copied-files").as_deref(),
        Some(&b"copy\nfile:///b"[..])
    );
    assert_eq!(offer.resolve("UTF8_STRING").as_deref(), Some(&b"/b"[..]));
    assert_eq!(offer.resolve("application/missing"), None);
    // Debug output must never leak payload bytes.
    let dbg = format!("{offer:?}");
    assert!(dbg.contains("x-special/gnome-copied-files"));
    assert!(!dbg.contains("file:///b"));
    assert!(is_valid_mime("application/vnd.rune+json"));
    assert!(!is_valid_mime(""));
    assert!(!is_valid_mime("a b"));
    assert!(!is_valid_mime(&"a".repeat(256)));
}

#[test]
fn offer_lazy_provider_runs_on_demand_and_isolates_panics() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_cl = Arc::clone(&calls);
    let offer = ClipboardOffer::new()
        .mime_lazy("application/x-lazy", move || {
            calls_cl.fetch_add(1, Ordering::SeqCst);
            Some(b"generated".to_vec())
        })
        .mime_lazy("application/x-panic", || -> Option<Vec<u8>> { panic!("boom") });

    assert_eq!(calls.load(Ordering::SeqCst), 0, "lazy provider must not run on construction");
    assert_eq!(offer.resolve("application/x-lazy").as_deref(), Some(&b"generated"[..]));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(offer.resolve("application/x-panic"), None, "panic in lazy provider returns None");
}

#[test]
fn clipboard_content_with_type_packs_all_forms_in_one_offer() {
    let content = ClipboardContent::new("/fixtures/a.txt")
        .with_html("<b>a.txt</b>")
        .with_files([PathBuf::from("/fixtures/a.txt")])
        .with_type("x-special/gnome-copied-files", b"cut\nfile:///fixtures/a.txt".to_vec())
        .with_type("application/x-kde-cutselection", b"1".to_vec());

    assert!(content.is_rich());
    assert_eq!(
        content.custom_type("application/x-kde-cutselection"),
        Some(&b"1"[..])
    );
    // Rich-text-only projection strips custom MIME types, files, and images.
    let text_only = content.clone().text_forms().unwrap();
    assert_eq!(text_only.custom_type("application/x-kde-cutselection"), None);
    assert_eq!(text_only.html(), Some("<b>a.txt</b>"));

    let offer = ClipboardOffer::from_content(&content);
    let formats = offer.formats();
    assert!(formats.contains(&"x-special/gnome-copied-files"));
    assert!(formats.contains(&"application/x-kde-cutselection"));
    assert!(formats.contains(&MIME_URI_LIST));
    assert!(formats.contains(&MIME_HTML));
    assert!(formats.contains(&MIME_TEXT_UTF8));
    assert!(formats.contains(&MIME_TEXT_PLAIN));
}

#[test]
fn tx_copy_formats_available_formats_typed_read_and_on_lost_end_to_end() {
    #[derive(Default)]
    struct State {
        copy_results: Vec<Result<(), CopyError>>,
        formats: Vec<String>,
        custom_read: Option<Vec<u8>>,
        missing_read: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el() }

    let board = memory();
    let mut rt = Runtime::new(State::default(), view, (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let lost_count = Arc::new(AtomicUsize::new(0));
    let lost_cl = Arc::clone(&lost_count);
    let lazy_hits = Arc::new(AtomicUsize::new(0));
    let lazy_cl = Arc::clone(&lazy_hits);

    rt.update(|_, tx| {
        let offer = ClipboardOffer::new()
            .mime("x-special/gnome-copied-files", b"cut\nfile:///a".to_vec())
            .mime_lazy("application/x-custom", move || {
                lazy_cl.fetch_add(1, Ordering::SeqCst);
                Some(b"lazy-bytes".to_vec())
            })
            .text("fallback")
            .on_lost(move || {
                lost_cl.fetch_add(1, Ordering::SeqCst);
            });
        tx.copy_formats_then(offer, |s: &mut State, res, _| s.copy_results.push(res));
    });
    rt.frame(0.0);

    assert_eq!(rt.state.copy_results, vec![Ok(())]);
    assert_eq!(lost_count.load(Ordering::SeqCst), 0, "offer still owns clipboard");
    assert_eq!(board.available_formats(), vec!["x-special/gnome-copied-files", "application/x-custom", MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);

    // Inspect formats and read typed MIME through Tx.
    rt.update(|_, tx| {
        tx.clipboard_formats(|s: &mut State, fmts, _| s.formats = fmts);
        tx.read_clipboard_format("x-special/gnome-copied-files", |s: &mut State, data, _| s.custom_read = data);
        tx.read_clipboard_format("application/does-not-exist", |s: &mut State, data, _| s.missing_read = Some(data));
    });
    rt.frame(0.0);

    assert_eq!(rt.state.formats, vec!["x-special/gnome-copied-files", "application/x-custom", MIME_TEXT_UTF8, MIME_TEXT_PLAIN]);
    assert_eq!(rt.state.custom_read.as_deref(), Some(&b"cut\nfile:///a"[..]));
    assert_eq!(rt.state.missing_read, Some(None));
    assert_eq!(board.read_format("application/x-custom").as_deref(), Some(&b"lazy-bytes"[..]));
    assert!(lazy_hits.load(Ordering::SeqCst) >= 1);

    // Another application claims the clipboard -> on_lost fires exactly once.
    board.set_text("taken by another app");
    assert_eq!(lost_count.load(Ordering::SeqCst), 1);
    board.set_text("taken again");
    assert_eq!(lost_count.load(Ordering::SeqCst), 1, "on_lost must fire at most once");
}

#[test]
fn on_lost_fires_on_superseded_or_failed_copy() {
    let board = memory();
    let mut rt = Runtime::new((), |_, _| el(), (200.0, 200.0), Env::default());
    rt.use_clipboard(&board);
    rt.frame(0.0);

    let lost_first = Arc::new(AtomicUsize::new(0));
    let lost_first_cl = Arc::clone(&lost_first);
    let lost_second = Arc::new(AtomicUsize::new(0));
    let lost_second_cl = Arc::clone(&lost_second);

    // Two copy_formats in the same handler: the first is superseded immediately.
    rt.update(|_, tx| {
        tx.copy_formats(ClipboardOffer::new().text("one").on_lost(move || {
            lost_first_cl.fetch_add(1, Ordering::SeqCst);
        }));
        tx.copy_formats(ClipboardOffer::new().text("two").on_lost(move || {
            lost_second_cl.fetch_add(1, Ordering::SeqCst);
        }));
    });
    rt.frame(0.0);
    assert_eq!(lost_first.load(Ordering::SeqCst), 1);
    assert_eq!(lost_second.load(Ordering::SeqCst), 0);

    // A failed write fires on_lost on the failing offer.
    board.fail_writes(Some("denied"));
    let lost_failed = Arc::new(AtomicUsize::new(0));
    let lost_failed_cl = Arc::clone(&lost_failed);
    rt.update(|_, tx| {
        tx.copy_formats(ClipboardOffer::new().text("three").on_lost(move || {
            lost_failed_cl.fetch_add(1, Ordering::SeqCst);
        }));
    });
    rt.frame(0.0);
    assert_eq!(lost_failed.load(Ordering::SeqCst), 1);
}

#[test]
fn x11_targets_save_targets_selection_clear_and_incr_helpers() {
    let offered = ["x-special/gnome-copied-files", MIME_URI_LIST, MIME_TEXT_UTF8];
    let targets = x11_offered_target_names(&offered, false);
    assert_eq!(targets[0], "x-special/gnome-copied-files");
    assert_eq!(targets[1], MIME_URI_LIST);
    assert!(targets.contains(&"UTF8_STRING".to_owned()));
    assert!(targets.contains(&"STRING".to_owned()));
    assert!(!targets.contains(&"x-kde-passwordManagerHint".to_owned()));

    let secret_targets = x11_offered_target_names(&[MIME_TEXT_UTF8], true);
    assert!(secret_targets.contains(&"x-kde-passwordManagerHint".to_owned()));

    let saved = x11_save_targets_names(&offered);
    assert!(saved.contains(&"x-special/gnome-copied-files".to_owned()));
    assert!(saved.contains(&MIME_URI_LIST.to_owned()));
    assert!(saved.contains(&"UTF8_STRING".to_owned()));
    assert!(!saved.contains(&"TARGETS".to_owned()));
    assert!(!saved.contains(&"SAVE_TARGETS".to_owned()));

    assert_eq!(x11_resolve_target_mime("UTF8_STRING", &offered), Some(MIME_TEXT_UTF8));
    assert_eq!(x11_resolve_target_mime("x-special/gnome-copied-files", &offered), Some("x-special/gnome-copied-files"));
    assert_eq!(x11_resolve_target_mime(MIME_PNG, &offered), None);

    let filtered = x11_filter_advertised_targets(vec![
        "TARGETS".into(),
        "TIMESTAMP".into(),
        "application/x-my-app".into(),
        "UTF8_STRING".into(),
        "application/x-my-app".into(),
    ]);
    assert_eq!(filtered, vec!["application/x-my-app", "UTF8_STRING"]);

    assert!(x11_should_clear_ownership(100, 100, 42, 42));
    assert!(!x11_should_clear_ownership(101, 100, 42, 42));
    assert!(!x11_should_clear_ownership(100, 100, 43, 42));

    // INCR sender + receiver round-trip.
    let payload: Vec<u8> = (0..1000).map(|i| (i % 251) as u8).collect();
    let mut sender = IncrSender::new(payload.clone(), 300);
    let mut receiver = IncrReceiver::new(2048);
    loop {
        let chunk = sender.next_chunk().to_vec();
        match receiver.push_chunk(&chunk) {
            IncrReceiveStep::NeedMore => assert!(!sender.is_done()),
            IncrReceiveStep::Complete => { assert!(sender.is_done()); break; }
            IncrReceiveStep::TooLarge => panic!("unexpected TooLarge"),
        }
    }
    assert_eq!(receiver.into_bytes(), payload);

    // INCR receiver enforces byte bound.
    let mut bounded = IncrReceiver::new(10);
    assert_eq!(bounded.push_chunk(&[1; 6]), IncrReceiveStep::NeedMore);
    assert_eq!(bounded.push_chunk(&[2; 5]), IncrReceiveStep::TooLarge);
}

#[test]
fn wayland_mime_matching_and_uri_list_round_trip() {
    let offered = vec![
        "x-special/gnome-copied-files".to_owned(),
        "UTF8_STRING".to_owned(),
        MIME_TEXT_PLAIN.to_owned(),
    ];
    assert_eq!(match_mime(&offered, "x-special/gnome-copied-files"), Some("x-special/gnome-copied-files"));
    assert_eq!(match_mime(&offered, MIME_TEXT_UTF8), Some("UTF8_STRING"));
    assert_eq!(match_mime(&offered, "application/x-other"), None);
    assert_eq!(
        normalize_offered_types(vec!["a".into(), "".into(), "b".into(), "a".into()]),
        vec!["a", "b"]
    );

    let raw = b"# comment\r\nfile:///tmp/hello%20world.txt\r\nfile://localhost/var/a%25b.txt\r\n";
    let paths = parse_uri_list_paths(raw);
    assert_eq!(paths.len(), 2);
    assert!(paths[0].to_string_lossy().ends_with("hello world.txt"));
    assert!(paths[1].to_string_lossy().ends_with("a%b.txt"));
    assert!(!uri_list_from_paths(&paths).is_empty());
}

#[test]
fn windows_format_mapping_utf16_and_hdrop_round_trip() {
    assert_eq!(mime_to_win_format(MIME_TEXT_UTF8), WinFormatKind::UnicodeText);
    assert_eq!(mime_to_win_format(MIME_HTML), WinFormatKind::HtmlFormat);
    assert_eq!(mime_to_win_format(MIME_PNG), WinFormatKind::Png);
    assert_eq!(mime_to_win_format(MIME_URI_LIST), WinFormatKind::HDrop);
    assert_eq!(
        mime_to_win_format("application/x-my-app"),
        WinFormatKind::Registered("application/x-my-app")
    );
    assert_eq!(win_format_name_to_mime("HTML Format"), MIME_HTML);
    assert_eq!(win_format_name_to_mime("PNG"), MIME_PNG);
    assert_eq!(win_format_name_to_mime("application/x-my-app"), "application/x-my-app");

    let utf16 = encode_utf16_nul("hello café 🚀");
    assert_eq!(decode_utf16_nul(&utf16).as_deref(), Some("hello café 🚀"));

    let paths = vec![PathBuf::from("/fixtures/a.txt"), PathBuf::from("/fixtures/b c.png")];
    let hdrop = pack_hdrop(&paths).unwrap();
    assert_eq!(unpack_hdrop(&hdrop), paths);
}
