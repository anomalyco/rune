use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::offer::{
    MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, SelectionKind,
    assemble_offered_content, decode_primary_text, match_mime, normalize_offered_types,
    parse_uri_list_paths, uri_list_from_paths,
};
use super::windows::{
    WinFormatKind, decode_utf16_nul, encode_utf16_nul, mime_to_win_format, pack_hdrop,
    unpack_hdrop, win_format_name_to_mime,
};
use super::x11::{
    AtomCache, IncrReceiveStep, IncrReceiver, IncrSender, MAX_DYNAMIC_ATOMS,
    x11_filter_advertised_targets, x11_offered_target_names, x11_resolve_target_mime,
    x11_save_targets_names, x11_selection_atom, x11_should_clear_ownership,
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

#[test]
fn read_primary_selection_reads_primary_separately_from_clipboard() {
    #[derive(Default)]
    struct State {
        primary_reads: Vec<Option<String>>,
        primary_raw: Vec<Option<Vec<u8>>>,
        clip_text: Option<String>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    let board = memory();
    board.set_text("C");
    board.set_primary_offer(
        ClipboardOffer::new()
            .text("P")
            .mime("application/x-term", b"term-bytes".to_vec()),
    );

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.frame(0.0);

    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.primary_reads.push(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_primary_selection_format("application/x-term", |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_primary_selection_format("bad mime", |s: &mut State, data, _| s.primary_raw.push(data));
        tx.read_clipboard(|s: &mut State, content, _| s.clip_text = Some(content.text().to_owned()));
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.primary_reads, vec![Some("P".to_owned())]);
    assert_eq!(
        rt.state.primary_raw,
        vec![Some(b"P".to_vec()), Some(b"term-bytes".to_vec()), None]
    );
    assert_eq!(rt.state.clip_text.as_deref(), Some("C"));

    // Empty PRIMARY delivers None once.
    board.set_primary_text("");
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.primary_reads.push(text));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.primary_reads, vec![Some("P".to_owned()), None]);
}

#[test]
fn read_primary_selection_uses_in_process_owned_primary_until_lost() {
    #[derive(Default)]
    struct State {
        owned: String,
        reads: Vec<Option<String>>,
        raw_utf8: Option<Option<Vec<u8>>>,
        raw_custom: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    let board = memory();
    board.set_primary_text("external-P");
    board.set_text("external-C");

    let mut rt = Runtime::new(
        State { owned: "in-process-P".into(), ..State::default() },
        view,
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    // App offers its own PRIMARY and reads it back before/while owning PRIMARY.
    rt.update(|_, tx| {
        tx.offer_primary_selection(|s: &State| s.owned.clone());
        tx.read_primary_selection(|s: &mut State, text, _| s.reads.push(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.raw_utf8 = Some(data));
        tx.read_primary_selection_format("image/png", |s: &mut State, data, _| s.raw_custom = Some(data));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reads, vec![Some("in-process-P".to_owned())]);
    assert_eq!(rt.state.raw_utf8, Some(Some(b"in-process-P".to_vec())));
    assert_eq!(rt.state.raw_custom, Some(None));

    // Once ownership is lost to another client, reading falls back to the backend's PRIMARY.
    rt.core_mut().primary_selection_lost();
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.reads.push(text));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.reads,
        vec![Some("in-process-P".to_owned()), Some("external-P".to_owned())]
    );
}

#[test]
fn x11_primary_selection_atom_and_text_decoding() {
    const CLIP: u32 = 42;
    const PRIMARY: u32 = 1;
    assert_eq!(x11_selection_atom(SelectionKind::Clipboard, CLIP, PRIMARY), CLIP);
    assert_eq!(x11_selection_atom(SelectionKind::Primary, CLIP, PRIMARY), PRIMARY);
    assert!(
        !x11_should_clear_ownership(PRIMARY, CLIP, 100, 100),
        "losing PRIMARY must not clear owned CLIPBOARD state"
    );

    let spaced = vec!["text/plain; charset=utf-8".to_owned()];
    assert_eq!(match_mime(&spaced, MIME_TEXT_UTF8), Some("text/plain; charset=utf-8"));
    assert_eq!(decode_primary_text(Vec::new()), None);
    assert_eq!(decode_primary_text(b"hello".to_vec()).as_deref(), Some("hello"));
    assert!(decode_primary_text(vec![0xff, b'a']).is_some());
}

#[test]
fn worker_routes_primary_selection_requests_and_handles_missing_backend() {
    struct PrimaryFake {
        clip: &'static str,
        primary: Option<&'static str>,
    }
    impl Backend for PrimaryFake {
        fn write(&mut self, _: &ClipboardWrite) -> Result<(), String> { Ok(()) }
        fn text(&mut self) -> Option<Zeroizing<String>> { Some(Zeroizing::new(self.clip.into())) }
        fn primary_text(&mut self) -> Option<String> { self.primary.map(str::to_owned) }
        fn read_primary_format(&mut self, mime: &str) -> Option<Vec<u8>> {
            (mime == "application/x-pri").then(|| b"pri-raw".to_vec())
        }
        fn revision(&self) -> Option<u64> { None }
        fn clear(&mut self) -> Result<(), String> { Ok(()) }
    }

    let worker = super::native::Worker::spawn(|| {
        Some(PrimaryFake { clip: "C", primary: Some("P") })
    });
    let (reply_tx, reply_rx) = mpsc::channel();
    worker
        .sender
        .send(Request::ReadPrimary { id: 7, reply: reply_tx.clone(), wake: Arc::new(|| {}) })
        .unwrap();
    match reply_rx.recv().unwrap() {
        Reply::PrimaryText { id, text } => {
            assert_eq!(id, 7);
            assert_eq!(text.as_deref(), Some("P"));
        }
        _ => panic!("expected Reply::PrimaryText"),
    }

    let (direct_tx, direct_rx) = mpsc::channel();
    worker.sender.send(Request::ReadPrimaryDirect { reply: direct_tx }).unwrap();
    assert_eq!(direct_rx.recv().unwrap().as_deref(), Some("P"));

    let (fmt_reply_tx, fmt_reply_rx) = mpsc::channel();
    worker
        .sender
        .send(Request::ReadPrimaryFormat {
            id: 8,
            mime: "application/x-pri".into(),
            reply: fmt_reply_tx,
            wake: Arc::new(|| {}),
        })
        .unwrap();
    match fmt_reply_rx.recv().unwrap() {
        Reply::FormatData { id, data } => {
            assert_eq!(id, 8);
            assert_eq!(data.as_deref(), Some(&b"pri-raw"[..]));
        }
        _ => panic!("expected Reply::FormatData"),
    }

    let (fmt_tx, fmt_rx) = mpsc::channel();
    worker
        .sender
        .send(Request::ReadPrimaryFormatDirect { mime: "application/x-pri".into(), reply: fmt_tx })
        .unwrap();
    assert_eq!(fmt_rx.recv().unwrap().as_deref(), Some(&b"pri-raw"[..]));
    worker.stop();

    // Missing backend replies None cleanly instead of hanging.
    let missing = super::native::Worker::spawn(|| None::<PrimaryFake>);
    let (none_tx, none_rx) = mpsc::channel();
    missing.sender.send(Request::ReadPrimaryDirect { reply: none_tx }).unwrap();
    assert_eq!(none_rx.recv().unwrap(), None);
    let (none_fmt_tx, none_fmt_rx) = mpsc::channel();
    missing
        .sender
        .send(Request::ReadPrimaryFormatDirect { mime: MIME_TEXT_UTF8.into(), reply: none_fmt_tx })
        .unwrap();
    assert_eq!(none_fmt_rx.recv().unwrap(), None);
    missing.stop();
}

#[cfg(not(target_os = "linux"))]
#[test]
fn non_linux_primary_reads_are_clean_noops() {
    #[derive(Default)]
    struct State {
        got_text: Option<Option<String>>,
        got_fmt: Option<Option<Vec<u8>>>,
    }
    fn view(_: &State, _: &mut crate::Cx<State>) -> El { el().w_full().h_full() }

    assert_eq!(clipboard_read_primary(), None);
    assert_eq!(clipboard_read_primary_format(MIME_TEXT_UTF8), None);

    let mut rt = Runtime::new(State::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    let client = Client::default();
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.read_primary_selection(|s: &mut State, text, _| s.got_text = Some(text));
        tx.read_primary_selection_format(MIME_TEXT_UTF8, |s: &mut State, data, _| s.got_fmt = Some(data));
    });
    client.flush_core(rt.core_mut());
    assert!(client.receive_core(rt.core_mut()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.got_text, Some(None));
    assert_eq!(rt.state.got_fmt, Some(None));
}

#[test]
fn assemble_offered_content_queries_only_advertised_mimes_and_falls_back_when_targets_empty() {
    // 1. Plain-text X11 selection advertising only UTF8_STRING: queries ONLY UTF8_STRING once,
    //    never probing text/html, image/png, or text/uri-list even when `all = true`.
    let mut queries = Vec::new();
    let plain = assemble_offered_content(
        vec!["UTF8_STRING".into(), "application/x-extra".into()],
        true,
        |req, matched| {
            queries.push((req.to_owned(), matched.to_owned()));
            (matched == "UTF8_STRING").then(|| b"hello x11".to_vec())
        },
    )
    .expect("plain content");
    assert_eq!(queries, vec![(MIME_TEXT_UTF8.to_owned(), "UTF8_STRING".to_owned())]);
    assert_eq!(plain.text(), "hello x11");
    assert_eq!(plain.offered_types(), &["UTF8_STRING", "application/x-extra"]);

    // 2. Rich + image + URI list: `all = false` skips image/png and text/uri-list; `all = true` reads them.
    let png = ClipboardImage::from_rgba(1, 1, &[10, 20, 30, 255]).unwrap().png().to_vec();
    let offered = vec![
        "text/plain; charset=utf-8".into(),
        MIME_HTML.into(),
        MIME_PNG.into(),
        MIME_URI_LIST.into(),
    ];
    let mut paste_queries = Vec::new();
    let rich_paste = assemble_offered_content(offered.clone(), false, |_, matched| {
        paste_queries.push(matched.to_owned());
        match matched {
            "text/plain; charset=utf-8" => Some(b"hi".to_vec()),
            MIME_HTML => Some(b"<b>hi</b>".to_vec()),
            _ => unreachable!("unrequested format queried when all=false: {matched}"),
        }
    })
    .expect("rich paste");
    assert_eq!(paste_queries, vec!["text/plain; charset=utf-8", MIME_HTML]);
    assert_eq!(rich_paste.text(), "hi");
    assert_eq!(rich_paste.html(), Some("<b>hi</b>"));
    assert!(rich_paste.image().is_none() && rich_paste.files().is_empty());
    assert!(rich_paste.offered_types().is_empty());

    let full = assemble_offered_content(offered, true, |_, matched| match matched {
        "text/plain; charset=utf-8" => Some(b"hi".to_vec()),
        MIME_HTML => Some(b"<b>hi</b>".to_vec()),
        MIME_PNG => Some(png.clone()),
        MIME_URI_LIST => Some(b"file:///fixtures/a.txt\r\n".to_vec()),
        _ => None,
    })
    .expect("full content");
    assert_eq!(full.image().map(ClipboardImage::size), Some((1, 1)));
    assert_eq!(full.files().len(), 1);

    // 3. Legacy X11 client that rejects TARGETS (`offered.is_empty()`): falls back to probing UTF8_STRING
    //    without querying HTML, PNG, or URI-list.
    let mut fallback_queries = Vec::new();
    let legacy = assemble_offered_content(Vec::new(), true, |req, matched| {
        fallback_queries.push((req.to_owned(), matched.to_owned()));
        (matched == "UTF8_STRING").then(|| b"legacy-xterm".to_vec())
    })
    .expect("legacy fallback text");
    assert_eq!(fallback_queries, vec![("UTF8_STRING".into(), "UTF8_STRING".into())]);
    assert_eq!(legacy.text(), "legacy-xterm");
}

#[test]
fn x11_atom_cache_caps_dynamic_entries_at_512_and_never_evicts_core_atoms() {
    let mut cache = AtomCache::with_core([
        ("CLIPBOARD", 1),
        ("TARGETS", 2),
        ("SAVE_TARGETS", 3),
    ]);
    for i in 0..600u32 {
        cache.insert(format!("application/x-foreign-{i}"), 1000 + i);
    }
    assert_eq!(cache.dynamic_len(), MAX_DYNAMIC_ATOMS);
    assert_eq!(MAX_DYNAMIC_ATOMS, 512);

    // Core atoms stay pinned regardless of dynamic churn.
    assert_eq!(cache.get_atom("CLIPBOARD"), Some(1));
    assert_eq!(cache.get_name(1), Some("CLIPBOARD"));
    assert_eq!(cache.get_atom("TARGETS"), Some(2));
    assert_eq!(cache.get_name(2), Some("TARGETS"));
    assert_eq!(cache.get_atom("SAVE_TARGETS"), Some(3));
    assert_eq!(cache.get_name(3), Some("SAVE_TARGETS"));

    // Oldest 88 dynamic atoms were evicted from both maps; newest 512 remain bijective.
    for evicted in 0..88u32 {
        assert_eq!(cache.get_atom(&format!("application/x-foreign-{evicted}")), None);
        assert_eq!(cache.get_name(1000 + evicted), None);
    }
    for kept in 88..600u32 {
        let name = format!("application/x-foreign-{kept}");
        assert_eq!(cache.get_atom(&name), Some(1000 + kept));
        assert_eq!(cache.get_name(1000 + kept), Some(name.as_str()));
    }
}

#[test]
fn from_read_forms_preserves_offered_types_when_no_builtin_form_decoded() {
    assert_eq!(ClipboardContent::from_read_forms(ReadForms::default()), None);

    let custom = ClipboardContent::from_read_forms(ReadForms {
        offered_types: vec!["image/webp".into(), "application/x-custom".into()],
        ..ReadForms::default()
    })
    .expect("custom-only offered_types preserved");
    assert_eq!(custom.text(), "");
    assert!(custom.is_empty());
    assert!(!custom.is_rich());
    assert!(!custom.has_plain());
    assert_eq!(custom.offered_types(), &["image/webp", "application/x-custom"]);
    assert!(custom.text_forms().is_none());

    let rejected = ClipboardContent::from_read_forms(ReadForms {
        html: Some(String::new()),
        rtf: Some("x".repeat(html::MAX_RICH_BYTES + 1)),
        png: Some(b"not-a-png".to_vec()),
        offered_types: vec![MIME_PNG.into(), MIME_HTML.into(), "text/rtf".into()],
        ..ReadForms::default()
    })
    .expect("rejected built-in forms keep offered_types");
    assert!(rejected.html().is_none());
    assert!(rejected.rtf().is_none());
    assert!(rejected.image().is_none());
    assert!(rejected.is_empty());
    assert!(!rejected.has_plain());
    assert_eq!(rejected.offered_types(), &[MIME_PNG, MIME_HTML, "text/rtf"]);
    assert!(rejected.text_forms().is_none());

    let empty_text = ClipboardContent::from_read_forms(ReadForms {
        text: Some(Zeroizing::new(String::new())),
        offered_types: vec![MIME_TEXT_UTF8.into()],
        ..ReadForms::default()
    })
    .expect("explicit empty plain text preserved");
    assert!(empty_text.is_empty());
    assert!(empty_text.has_plain(), "explicit empty text stays plain-pasteable");
    assert_eq!(empty_text.offered_types(), &[MIME_TEXT_UTF8]);
    assert!(empty_text.text_forms().is_some());
}

#[test]
fn assemble_offered_content_preserves_offered_types_for_custom_and_undecoded_formats() {
    let custom_types = vec!["image/webp".into(), "application/x-diagram".into()];
    let mut queries = 0usize;
    let custom = assemble_offered_content(custom_types.clone(), true, |_, _| {
        queries += 1;
        None
    })
    .expect("all=true keeps custom-only offered_types");
    assert_eq!(queries, 0, "unrecognized MIME types are not eagerly fetched");
    assert!(custom.is_empty());
    assert!(!custom.has_plain());
    assert_eq!(custom.offered_types(), &["image/webp", "application/x-diagram"]);
    assert!(custom.text_forms().is_none());
    assert_eq!(assemble_offered_content(custom_types, false, |_, _| None), None);

    let bad_png = assemble_offered_content(vec![MIME_PNG.into()], true, |_, _| {
        Some(b"corrupt".to_vec())
    })
    .expect("all=true keeps offered_types when PNG validation fails");
    assert!(bad_png.image().is_none());
    assert!(bad_png.is_empty());
    assert!(!bad_png.has_plain());
    assert_eq!(bad_png.offered_types(), &[MIME_PNG]);
    assert_eq!(
        assemble_offered_content(vec![MIME_PNG.into()], false, |_, _| unreachable!("PNG skipped when all=false")),
        None
    );

    let bad_utf8 = assemble_offered_content(vec![MIME_TEXT_UTF8.into()], true, |_, _| {
        Some(vec![0xff, 0xfe])
    })
    .expect("all=true keeps offered_types when UTF-8 decoding fails");
    assert_eq!(bad_utf8.text(), "");
    assert!(bad_utf8.is_empty());
    assert!(!bad_utf8.has_plain());
    assert_eq!(bad_utf8.offered_types(), &[MIME_TEXT_UTF8]);
    assert!(bad_utf8.text_forms().is_none());
    assert_eq!(
        assemble_offered_content(vec![MIME_TEXT_UTF8.into()], false, |_, _| Some(vec![0xff, 0xfe])),
        None
    );
}

#[test]
fn offered_only_clipboard_read_and_declined_paste_hook_preserve_selection() {
    struct State {
        edit: crate::TextEdit,
        reads: Vec<(bool, Vec<String>)>,
        hook_offered: Vec<Vec<String>>,
        plain_pastes: Vec<String>,
    }
    fn view(s: &State, _: &mut crate::Cx<State>) -> El {
        let field = crate::text_input(&s.edit, crate::TextStyle::new(14.0, 400.0))
            .key("field")
            .size(160.0, 32.0)
            .on_edit(|s: &mut State| &mut s.edit)
            .on_input_paste(|s: &mut State, content, _| {
                s.hook_offered.push(content.offered_types().to_vec());
                false
            });
        el().size(200.0, 60.0)
            .on_paste(|s: &mut State, text, _| s.plain_pastes.push(text.to_owned()))
            .child(field)
    }

    let mut edit = crate::TextEdit::new("keep");
    edit.anchor = 0;
    edit.focus = edit.text.len();
    edit.focused = true;
    let board = memory();
    let mut rt = Runtime::new(
        State { edit, reads: Vec::new(), hook_offered: Vec::new(), plain_pastes: Vec::new() },
        view,
        (200.0, 60.0),
        Env::default(),
    );
    rt.use_clipboard(&board);
    rt.frame(0.0);

    board.set_offer(ClipboardOffer::new().mime(MIME_PNG, b"not-a-png".to_vec()));
    assert!(board.text().is_none(), "undecoded PNG offer has no plain text");

    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.reads.push((content.is_empty(), content.offered_types().to_vec()));
        });
        tx.request_paste();
    });
    rt.frame(1.0 / 60.0);

    assert_eq!(rt.state.reads, vec![(true, vec![MIME_PNG.to_owned()])]);
    assert_eq!(rt.state.hook_offered, vec![vec![MIME_PNG.to_owned()]]);
    assert_eq!(rt.state.edit.text, "keep", "declined hook must not overwrite selection with empty text");
    assert_eq!((rt.state.edit.anchor, rt.state.edit.focus), (0, 4));
    assert!(rt.state.plain_pastes.is_empty());

    // Lazy custom format returning None also remains offered-only with no fabricated plain text.
    board.set_offer(ClipboardOffer::new().mime_lazy("image/webp", || None));
    assert!(board.text().is_none());
    rt.update(|s, _| s.edit.focused = false);
    rt.frame(2.0 / 60.0);
    rt.update(|_, tx| {
        tx.read_clipboard(|s: &mut State, content, _| {
            s.reads.push((content.is_empty(), content.offered_types().to_vec()));
        });
        tx.request_paste();
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.reads.last(), Some(&(true, vec!["image/webp".to_owned()])));
    assert!(rt.state.plain_pastes.is_empty(), "plain root on_paste must not fire for offered-only content");
}
