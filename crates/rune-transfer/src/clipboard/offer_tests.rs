use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use super::offer::{
    MIME_HTML, MIME_PNG, MIME_TEXT_PLAIN, MIME_TEXT_UTF8, MIME_URI_LIST, SelectionKind,
    assemble_offered_content, decode_primary_text, match_mime, normalize_offered_types,
    parse_uri_list_paths, read_matching_mime, uri_list_from_paths,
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
    assert_eq!(fallback_queries, vec![(MIME_TEXT_UTF8.into(), "UTF8_STRING".into())]);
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
fn clipboard_content_and_offer_url_round_trip_and_linux_uri_list() {
    let content = ClipboardContent::default()
        .with_url_and_title("  https://example.com/docs  ", "  Example\nDocs  ");
    assert_eq!(content.text(), "https://example.com/docs");
    assert_eq!(content.url(), Some("https://example.com/docs"));
    assert_eq!(content.url_title(), Some("Example Docs"));
    assert!(content.is_rich());
    assert!(content.has_plain());

    // Explicit plain text is preserved when adding a URL.
    let custom_text = ClipboardContent::new("Docs").with_url("https://example.com/docs");
    assert_eq!(custom_text.text(), "Docs");
    assert_eq!(custom_text.url(), Some("https://example.com/docs"));
    assert_eq!(custom_text.url_title(), None);

    // ClipboardOffer::from_content emits RFC 2483 text/uri-list + UTF-8 plain text fallback.
    let from_content = ClipboardOffer::from_content(&content);
    assert_eq!(from_content.url_title(), Some("Example Docs"));
    assert_eq!(
        from_content.resolve(MIME_URI_LIST).as_deref(),
        Some(b"https://example.com/docs\r\n".as_slice()),
    );
    assert_eq!(from_content.resolve_text().as_deref(), Some("https://example.com/docs"));

    // ClipboardOffer::url_with_title and ::url populate text/uri-list + plain fallback without
    // overriding an explicit .text() set before or after.
    let offer = ClipboardOffer::new().url_with_title("https://example.com/a", "Page A");
    assert_eq!(offer.resolve(MIME_URI_LIST).as_deref(), Some(b"https://example.com/a\r\n".as_slice()));
    assert_eq!(offer.resolve_text().as_deref(), Some("https://example.com/a"));
    assert_eq!(offer.url_title(), Some("Page A"));
    let back = offer.to_content();
    assert_eq!(back.text(), "https://example.com/a");
    assert_eq!(back.url(), Some("https://example.com/a"));
    assert_eq!(back.url_title(), Some("Page A"));

    let with_before = ClipboardOffer::new().text("Label").url("https://example.com/b");
    assert_eq!(with_before.resolve_text().as_deref(), Some("Label"));
    assert_eq!(with_before.resolve(MIME_URI_LIST).as_deref(), Some(b"https://example.com/b\r\n".as_slice()));

    let with_after = ClipboardOffer::new().url("https://example.com/c").text("After");
    assert_eq!(with_after.resolve_text().as_deref(), Some("After"));

    // Invalid / file / script URLs are ignored by both ClipboardContent and ClipboardOffer.
    assert!(ClipboardOffer::new().url("file:///tmp/a.txt").is_empty());
    assert!(ClipboardOffer::new().url("javascript:alert(1)").is_empty());
    assert_eq!(ClipboardContent::default().with_url("file:///tmp/a.txt").url(), None);

    // Linux Wayland/X11 assemble_offered_content reads non-file text/uri-list into content.url()
    // while keeping local file:// text/uri-list in content.files().
    let web_read = assemble_offered_content(
        vec![MIME_URI_LIST.into(), MIME_TEXT_UTF8.into()],
        true,
        |req, _| match req {
            MIME_URI_LIST => Some(b"# Title\r\nhttps://example.com/linux\r\n".to_vec()),
            MIME_TEXT_UTF8 => Some(b"https://example.com/linux".to_vec()),
            _ => None,
        },
    )
    .expect("assembled web URL content");
    assert_eq!(web_read.url(), Some("https://example.com/linux"));
    assert!(web_read.files().is_empty());
    assert_eq!(web_read.text(), "https://example.com/linux");

    let url_only = assemble_offered_content(vec![MIME_URI_LIST.into()], true, |req, _| {
        (req == MIME_URI_LIST).then(|| b"https://example.com/only\r\n".to_vec())
    })
    .expect("assembled URL-only content");
    assert_eq!(url_only.url(), Some("https://example.com/only"));
    assert_eq!(url_only.text(), "");
    assert!(!url_only.has_plain());
    assert!(url_only.clone().text_forms().is_none());

    let file_read = assemble_offered_content(vec![MIME_URI_LIST.into()], true, |req, _| {
        (req == MIME_URI_LIST).then(|| b"file:///tmp/doc.pdf\r\n".to_vec())
    })
    .expect("assembled file content");
    assert_eq!(file_read.files(), &[std::path::PathBuf::from("/tmp/doc.pdf")]);
    assert_eq!(file_read.url(), None);
}

#[test]
fn assemble_offered_content_falls_back_across_offered_text_aliases() {
    let arboard = vec![
        "UTF8_STRING".into(),
        "text/plain;charset=utf-8".into(),
        "text/plain;charset=UTF-8".into(),
        "TARGETS".into(),
    ];

    // 1. arboard 3.6.1 TARGETS: both text/plain;charset=* atoms return None; falls back to UTF8_STRING.
    let mut queries = Vec::new();
    let content = assemble_offered_content(arboard.clone(), false, |req, matched| {
        assert_eq!(req, MIME_TEXT_UTF8);
        queries.push(matched.to_owned());
        (matched == "UTF8_STRING").then(|| b"hello".to_vec())
    })
    .expect("fallback to UTF8_STRING");
    assert_eq!(
        queries,
        vec!["text/plain;charset=utf-8", "text/plain;charset=UTF-8", "UTF8_STRING"],
    );
    assert_eq!(content.text(), "hello");

    // 2. Distinct-case X11 atom: lowercase returns None, uppercase returns Some("upper").
    let mut case_queries = Vec::new();
    let upper = assemble_offered_content(arboard.clone(), false, |_, matched| {
        case_queries.push(matched.to_owned());
        (matched == "text/plain;charset=UTF-8").then(|| b"upper".to_vec())
    })
    .expect("fallback to uppercase charset atom");
    assert_eq!(case_queries, vec!["text/plain;charset=utf-8", "text/plain;charset=UTF-8"]);
    assert_eq!(upper.text(), "upper");

    // 3. All offered text aliases return None: returns None (all=false) without probing unoffered aliases
    //    or repeating exact duplicate entries.
    let mut dup_offered = arboard.clone();
    dup_offered.push("UTF8_STRING".into());
    let mut miss_queries = Vec::new();
    let miss = assemble_offered_content(dup_offered, false, |_, matched| {
        miss_queries.push(matched.to_owned());
        None
    });
    assert_eq!(miss, None);
    assert_eq!(
        miss_queries,
        vec!["text/plain;charset=utf-8", "text/plain;charset=UTF-8", "UTF8_STRING"],
    );

    // 4. First offered text alias serves Some(b"") (empty text): stops immediately without falling back.
    let mut empty_queries = Vec::new();
    let empty = assemble_offered_content(arboard.clone(), false, |_, matched| {
        empty_queries.push(matched.to_owned());
        match matched {
            "text/plain;charset=utf-8" => Some(Vec::new()),
            "UTF8_STRING" => Some(b"stale".to_vec()),
            _ => None,
        }
    })
    .expect("served empty text stays Some");
    assert_eq!(empty_queries, vec!["text/plain;charset=utf-8"]);
    assert_eq!(empty.text(), "");
    assert!(empty.has_plain());

    // 5. Direct read_matching_mime (shared with X11 read_format_for) mirrors the same fallback
    //    for plain text and queries non-plain MIME types only on exact match.
    let mut direct_queries = Vec::new();
    let direct = read_matching_mime(&arboard, MIME_TEXT_PLAIN, |matched| {
        direct_queries.push(matched.to_owned());
        (matched == "UTF8_STRING").then(|| b"from-utf8".to_vec())
    });
    assert_eq!(direct.as_deref(), Some(b"from-utf8".as_slice()));
    assert_eq!(
        direct_queries,
        vec!["text/plain;charset=utf-8", "text/plain;charset=UTF-8", "UTF8_STRING"],
    );
    assert_eq!(read_matching_mime(&arboard, "application/x-other", |_| unreachable!()), None);

    // 6. Explicit non-canonical text targets (STRING, UTF8_STRING, TEXT) stay exact-format only
    //    and never fall back to differently encoded aliases on refusal or absence.
    let mut explicit_offered = arboard.clone();
    explicit_offered.extend(["STRING".into(), "TEXT".into()]);
    for (req, serve) in [
        ("STRING", "UTF8_STRING"),
        ("UTF8_STRING", "STRING"),
        ("TEXT", "UTF8_STRING"),
    ] {
        let mut seen = Vec::new();
        let got = read_matching_mime(&explicit_offered, req, |matched| {
            seen.push(matched.to_owned());
            (matched == serve).then(|| b"other-encoding".to_vec())
        });
        assert_eq!(got, None, "explicit {req} must not fall back to {serve}");
        assert_eq!(seen, vec![req]);
    }
    assert_eq!(read_matching_mime(&arboard, "STRING", |_| unreachable!()), None);
    assert_eq!(
        read_matching_mime(&arboard, MIME_TEXT_UTF8, |m| (m == "UTF8_STRING").then(|| b"ok".to_vec()))
            .as_deref(),
        Some(b"ok".as_slice()),
    );
}

#[test]
fn clear_offer_withdraws_owned_offer_and_spares_peer_or_plain_or_secret() {
    let board = memory();

    // 1. Owned offer is cleared and `on_lost` fires exactly once.
    let lost = Arc::new(AtomicUsize::new(0));
    let lost_cb = Arc::clone(&lost);
    let offer = ClipboardOffer::new()
        .mime("x-special/gnome-copied-files", b"cut\nfile:///a".to_vec())
        .text("/a")
        .on_lost(move || { lost_cb.fetch_add(1, Ordering::SeqCst); });
    board.handle(Request::Write(ClipboardWrite::offer(offer), None));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("/a"));
    board.handle(Request::ClearOffer(None));
    assert!(board.content().is_none(), "withdrawn offer must leave clipboard empty");
    assert_eq!(lost.load(Ordering::SeqCst), 1);
    // Repeated withdraw is a no-op.
    board.handle(Request::ClearOffer(None));
    assert_eq!(lost.load(Ordering::SeqCst), 1);

    // 2. Peer takeover is never cleared.
    let lost2 = Arc::new(AtomicUsize::new(0));
    let lost2_cb = Arc::clone(&lost2);
    let offer2 = ClipboardOffer::new()
        .text("/b")
        .on_lost(move || { lost2_cb.fetch_add(1, Ordering::SeqCst); });
    board.handle(Request::Write(ClipboardWrite::offer(offer2), None));
    board.set_text("peer");
    board.handle(Request::ClearOffer(None));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("peer"));
    assert_eq!(lost2.load(Ordering::SeqCst), 1);

    // 3. Plain text copy is not cleared by `ClearOffer`.
    board.handle(Request::Write(ClipboardWrite::new(ClipboardContent::new("plain")), None));
    board.handle(Request::ClearOffer(None));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("plain"));
}

#[test]
fn clear_offer_by_token_withdraws_only_matching_offer() {
    let board = memory();

    // 1. Cut A, then copy B with identical MIME types (e.g. another window of the same app).
    let lost_a = Arc::new(AtomicUsize::new(0));
    let lost_a_cb = Arc::clone(&lost_a);
    let (write_a, token_a) = ClipboardWrite::offer_with_token(
        ClipboardOffer::new()
            .mime("x-special/gnome-copied-files", b"cut\nfile:///a".to_vec())
            .text("/a")
            .on_lost(move || { lost_a_cb.fetch_add(1, Ordering::SeqCst); }),
    );
    board.handle(Request::Write(write_a, None));

    let lost_b = Arc::new(AtomicUsize::new(0));
    let lost_b_cb = Arc::clone(&lost_b);
    let (write_b, token_b) = ClipboardWrite::offer_with_token(
        ClipboardOffer::new()
            .mime("x-special/gnome-copied-files", b"cut\nfile:///b".to_vec())
            .text("/b")
            .on_lost(move || { lost_b_cb.fetch_add(1, Ordering::SeqCst); }),
    );
    assert_ne!(token_a, token_b);
    board.handle(Request::Write(write_b, None));
    assert_eq!(lost_a.load(Ordering::SeqCst), 1);
    assert_eq!(lost_b.load(Ordering::SeqCst), 0);

    // Clearing stale token A leaves B intact and does not fire B's `on_lost`.
    board.handle(Request::ClearOffer(Some(token_a)));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("/b"));
    assert_eq!(lost_b.load(Ordering::SeqCst), 0);

    // Clearing matching token B withdraws B and fires `on_lost` once.
    board.handle(Request::ClearOffer(Some(token_b)));
    assert!(board.content().is_none());
    assert_eq!(lost_b.load(Ordering::SeqCst), 1);

    // 2. External replacement makes the token stale even without another in-app copy.
    let (write_c, token_c) = ClipboardWrite::offer_with_token(ClipboardOffer::new().text("/c"));
    board.handle(Request::Write(write_c, None));
    board.set_text("external");
    board.handle(Request::ClearOffer(Some(token_c)));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("external"));

    // 3. A failed newer write keeps the earlier offer's token active.
    let (write_d, token_d) = ClipboardWrite::offer_with_token(ClipboardOffer::new().text("/d"));
    board.handle(Request::Write(write_d, None));
    board.fail_writes(Some("boom"));
    let (write_e, token_e) = ClipboardWrite::offer_with_token(ClipboardOffer::new().text("/e"));
    board.handle(Request::Write(write_e, None));
    board.fail_writes(None);
    board.handle(Request::ClearOffer(Some(token_e)));
    assert_eq!(board.text().as_deref().map(String::as_str), Some("/d"));
    board.handle(Request::ClearOffer(Some(token_d)));
    assert!(board.content().is_none());
}

#[cfg(all(feature = "bmp", not(target_arch = "wasm32")))]
fn make_bmp_24(width: i32, height: i32, pixel_offset: u32, pixels: &[u8]) -> Vec<u8> {
    let total = (54usize + pixels.len()) as u32;
    let mut out = Vec::with_capacity(54 + pixels.len());
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&total.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&pixel_offset.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixels.len() as u32).to_le_bytes());
    out.extend_from_slice(&[0u8; 16]);
    out.extend_from_slice(pixels);
    out
}

#[cfg(all(feature = "bmp", not(target_arch = "wasm32")))]
#[test]
fn assemble_offered_content_decodes_bmp_under_image_png_and_image_bmp() {
    use super::offer::decode_offered_image;

    // 3x2 24-bit BGR rows padded to 12-byte stride (3 bytes padding per row).
    let top_row = [0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 0];
    let bot_row = [255, 255, 255, 10, 20, 30, 0, 0, 0, 0, 0, 0];
    let mut bottom_up_px = Vec::new();
    bottom_up_px.extend_from_slice(&bot_row);
    bottom_up_px.extend_from_slice(&top_row);
    let bmp_bottom_up = make_bmp_24(3, 2, 54, &bottom_up_px);

    let mut top_down_px = Vec::new();
    top_down_px.extend_from_slice(&top_row);
    top_down_px.extend_from_slice(&bot_row);
    let bmp_top_down = make_bmp_24(3, -2, 54, &top_down_px);

    #[cfg(feature = "png")]
    let expected_rgba = [
        255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255,
        255, 255, 255, 255, 30, 20, 10, 255, 0, 0, 0, 255,
    ];

    // 1. Valid PNG under image/png passes through verbatim without probing image/bmp.
    let real_png = crate::drag_out::encode_png(1, 1, &[12, 34, 56, 255]).expect("encode png");
    let offered = vec!["image/bmp".to_owned(), MIME_PNG.to_owned()];
    let mut queries = Vec::new();
    let passthrough = assemble_offered_content(offered.clone(), true, |_, matched| {
        queries.push(matched.to_owned());
        (matched == MIME_PNG).then(|| real_png.clone())
    })
    .expect("png content");
    assert_eq!(queries, vec![MIME_PNG]);
    assert_eq!(passthrough.image().expect("png image").png(), real_png.as_slice());

    // 2. BMP bytes served under image/png (bottom-up and top-down) decode to PNG without querying image/bmp.
    for bmp in [&bmp_bottom_up, &bmp_top_down] {
        let mut seen = Vec::new();
        let content = assemble_offered_content(offered.clone(), true, |_, matched| {
            seen.push(matched.to_owned());
            (matched == MIME_PNG).then(|| bmp.clone())
        })
        .expect("bmp-under-png content");
        assert_eq!(seen, vec![MIME_PNG]);
        let img = content.image().expect("decoded clipboard image");
        assert_eq!(img.size(), (3, 2));
        assert!(img.png().starts_with(b"\x89PNG\r\n\x1a\n"));
        #[cfg(feature = "png")]
        assert_eq!(rune_image::png_rgba8(img.png()).expect("decode png").as_raw(), &expected_rgba);
    }

    // 3. Corrupt/truncated image/png falls back to image/bmp; image/bmp-only also decodes.
    let fallback = assemble_offered_content(offered.clone(), true, |_, matched| match matched {
        MIME_PNG => Some(b"\x89PNG\r\n\x1a\ntruncated".to_vec()),
        "image/bmp" => Some(bmp_bottom_up.clone()),
        _ => None,
    })
    .expect("fallback content");
    assert_eq!(fallback.image().map(ClipboardImage::size), Some((3, 2)));

    let bmp_only = assemble_offered_content(vec!["image/bmp".into()], true, |req, matched| {
        assert_eq!((req, matched), ("image/bmp", "image/bmp"));
        Some(bmp_bottom_up.clone())
    })
    .expect("bmp-only content");
    assert_eq!(bmp_only.image().map(ClipboardImage::size), Some((3, 2)));

    // 4. all=false skips both image/png and image/bmp.
    assert_eq!(
        assemble_offered_content(offered, false, |_, _| unreachable!("images skipped when all=false")),
        None,
    );

    // 5. Malformed, truncated, overflowing, and oversized BMP payloads are rejected cleanly.
    let bad_payloads = [
        Vec::new(),
        b"BM".to_vec(),
        make_bmp_24(3, 2, 54, &[0u8; 8]),
        make_bmp_24(3, 2, 10, &bottom_up_px),
        make_bmp_24(3, 2, 9999, &bottom_up_px),
        make_bmp_24(0, 2, 54, &bottom_up_px),
        make_bmp_24(-3, 2, 54, &bottom_up_px),
        make_bmp_24(3, 0, 54, &bottom_up_px),
        make_bmp_24(3, i32::MIN, 54, &bottom_up_px),
        make_bmp_24(9_000, 1, 54, &[]),
        make_bmp_24(100_000, 100_000, 54, &[]),
    ];
    for bad in bad_payloads {
        assert!(decode_offered_image(bad).is_none());
    }
    let mut over_cap = vec![0u8; MAX_IMAGE_BYTES + 1];
    over_cap[..2].copy_from_slice(b"BM");
    assert!(decode_offered_image(over_cap).is_none());
}