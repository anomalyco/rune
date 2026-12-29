use std::sync::atomic::{AtomicUsize, Ordering};

use super::html::declare_utf8;
use super::ios::{
    IosItemValue, UTI_HTML, UTI_PNG, UTI_RTF, UTI_UTF8_PLAIN_TEXT, assemble_content,
    change_count_to_revision, map_pasteboard_types, prepare_offer, prepare_write,
    resolve_png_bytes,
};
use std::sync::Condvar;

use super::native::{IosSyncPaste, Worker, WorkerSlot};
use super::*;

fn sample_png() -> Vec<u8> {
    ClipboardImage::from_rgba(2, 1, &[255, 0, 0, 255, 0, 255, 0, 255])
        .expect("valid sample PNG")
        .png()
        .to_vec()
}

#[test]
fn ios_change_count_maps_non_negative_revisions_and_rejects_negative() {
    assert_eq!(change_count_to_revision(0), Some(0));
    assert_eq!(change_count_to_revision(42), Some(42));
    assert_eq!(change_count_to_revision(isize::MAX), Some(isize::MAX as u64));
    assert_eq!(change_count_to_revision(-1), None);
    assert_eq!(change_count_to_revision(isize::MIN), None);
}

#[test]
fn ios_declare_utf8_adds_meta_only_when_missing() {
    assert_eq!(
        declare_utf8("<b>hi</b>"),
        "<meta charset=\"utf-8\"><b>hi</b>"
    );
    let already = "<meta charset=\"UTF-8\"><b>hi</b>";
    let kept = declare_utf8(already);
    assert!(matches!(kept, std::borrow::Cow::Borrowed(_)), "existing charset must borrow without allocating");
    assert_eq!(kept, already);
}

#[test]
fn ios_prepare_write_handles_text_rich_image_custom_secret_and_files() {
    // Plain text.
    let plain = ClipboardWrite::new(ClipboardContent::new("hello"));
    let plan = prepare_write(&plain).expect("plain write");
    assert!(!plan.local_only);
    assert_eq!(plan.expiration_secs, None);
    assert_eq!(
        plan.entries,
        vec![(UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("hello".into()))]
    );

    // Rich content: text + HTML + RTF + PNG + custom MIME in one atomic pasteboard item.
    let png = sample_png();
    let img = ClipboardImage::from_png(png.clone()).unwrap();
    let rich = ClipboardWrite::new(
        ClipboardContent::new("caption")
            .with_html("<b>caption</b>")
            .with_rtf(r"{\rtf1 caption}")
            .with_image(img.clone())
            .with_type("application/x-rune-note", b"note-1".to_vec()),
    );
    let rich_plan = prepare_write(&rich).expect("rich write");
    assert!(!rich_plan.local_only);
    assert_eq!(
        rich_plan.entries,
        vec![
            (UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("caption".into())),
            (UTI_HTML.into(), IosItemValue::Data(b"<meta charset=\"utf-8\"><b>caption</b>".to_vec())),
            (UTI_RTF.into(), IosItemValue::Data(br"{\rtf1 caption}".to_vec())),
            (UTI_PNG.into(), IosItemValue::Data(png.clone())),
            ("application/x-rune-note".into(), IosItemValue::Data(b"note-1".to_vec())),
        ]
    );

    // Image-only omits empty plain text beside the PNG.
    let image_only = ClipboardWrite::new(ClipboardContent::default().with_image(img));
    let image_plan = prepare_write(&image_only).expect("image-only write");
    assert_eq!(
        image_plan.entries,
        vec![(UTI_PNG.into(), IosItemValue::Data(png))]
    );

    // Secret writes plain text only with localOnly + expirationDate options.
    let (secret, _handle) = ClipboardWrite::secret("otp-999".into(), Duration::from_secs(45));
    let secret_plan = prepare_write(&secret).expect("secret write");
    assert!(secret_plan.local_only, "secrets must set UIPasteboardOptionLocalOnly");
    assert_eq!(secret_plan.expiration_secs, Some(45.0));
    assert_eq!(
        secret_plan.entries,
        vec![(UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("otp-999".into()))]
    );

    // Files-only refuses to wipe existing pasteboard with empty text.
    let files_only = ClipboardWrite::new(
        ClipboardContent::new("").with_files([std::path::PathBuf::from("/tmp/doc.pdf")]),
    );
    assert!(prepare_write(&files_only).is_err());

    // Files alongside plain text falls back to writing the plain text.
    let files_with_text = ClipboardWrite::new(
        ClipboardContent::new("doc.pdf").with_files([std::path::PathBuf::from("/tmp/doc.pdf")]),
    );
    assert_eq!(
        prepare_write(&files_with_text).expect("fallback text").entries,
        vec![(UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("doc.pdf".into()))]
    );
}

#[test]
fn ios_prepare_offer_maps_standard_mimes_and_custom_types() {
    let png = sample_png();
    let offer = ClipboardOffer::new()
        .text("hello")
        .html("<i>hello</i>")
        .rtf(r"{\rtf1 hello}")
        .mime("image/png", png.clone())
        .mime("application/x-custom", b"abc".to_vec());
    let plan = prepare_offer(&offer, false).expect("offer plan");
    assert!(!plan.local_only);
    assert_eq!(
        plan.entries,
        vec![
            (UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("hello".into())),
            (UTI_HTML.into(), IosItemValue::Data(b"<meta charset=\"utf-8\"><i>hello</i>".to_vec())),
            (UTI_RTF.into(), IosItemValue::Data(br"{\rtf1 hello}".to_vec())),
            (UTI_PNG.into(), IosItemValue::Data(png)),
            ("application/x-custom".into(), IosItemValue::Data(b"abc".to_vec())),
        ]
    );

    let secret_plan = prepare_offer(&offer, true).expect("secret offer");
    assert!(secret_plan.local_only);
    assert_eq!(
        secret_plan.entries,
        vec![(UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("hello".into()))]
    );

    assert!(prepare_offer(&ClipboardOffer::new(), false).is_err());
}

#[test]
fn ios_map_pasteboard_types_normalizes_utis_and_deduplicates() {
    let types = map_pasteboard_types([
        "public.utf8-plain-text".into(),
        "public.plain-text".into(),
        "public.html".into(),
        "public.rtf".into(),
        "public.png".into(),
        "public.jpeg".into(),
        "public.file-url".into(),
        "application/x-rune".into(),
        String::new(),
    ]);
    assert_eq!(
        types,
        vec![
            "text/plain;charset=utf-8",
            "text/html",
            "text/rtf",
            "image/png",
            "text/uri-list",
            "application/x-rune",
        ]
    );
}

#[test]
fn ios_assemble_content_validates_png_caps_rich_forms_and_tracks_offered_types() {
    assert_eq!(assemble_content(None, None, None, None, Vec::new()), None);
    assert_eq!(
        assemble_content(None, Some(String::new()), Some(String::new()), Some(b"bad".to_vec()), Vec::new()),
        None
    );

    let png = sample_png();
    let img_only = assemble_content(None, None, None, Some(png.clone()), vec!["image/png".into()])
        .expect("image-only clip");
    assert_eq!(img_only.text(), "");
    assert!(!img_only.has_plain());
    assert_eq!(img_only.image().map(ClipboardImage::png), Some(png.as_slice()));
    assert_eq!(img_only.offered_types(), &["image/png"]);

    let oversized = "a".repeat(html::MAX_RICH_BYTES + 1);
    let capped = assemble_content(
        Some("safe".into()),
        Some(oversized.clone()),
        Some(oversized),
        None,
        Vec::new(),
    )
    .expect("plain text preserved");
    assert_eq!(capped.text(), "safe");
    assert_eq!(capped.html(), None);
    assert_eq!(capped.rtf(), None);

    let rich = assemble_content(
        Some("hi".into()),
        Some("<b>hi</b><script>alert(1)</script>".into()),
        Some(r"{\rtf1 hi}".into()),
        None,
        vec!["text/plain;charset=utf-8".into(), "text/html".into()],
    )
    .expect("rich content")
    .untrusted();
    assert_eq!(rich.text(), "hi");
    assert_eq!(rich.html(), Some("<b>hi</b>"));
    assert_eq!(rich.rtf(), Some(r"{\rtf1 hi}"));

    let custom_only = assemble_content(
        None,
        None,
        None,
        None,
        vec!["public.webp".into(), "com.example.custom".into()],
    )
    .expect("offered-types-only iOS pasteboard preserved");
    assert!(custom_only.is_empty());
    assert!(!custom_only.has_plain());
    assert_eq!(custom_only.offered_types(), &["public.webp", "com.example.custom"]);
    assert!(custom_only.text_forms().is_none());

    let bad_png = assemble_content(
        None,
        None,
        None,
        Some(b"not-a-png".to_vec()),
        vec!["image/png".into()],
    )
    .expect("undecoded PNG preserves offered_types");
    assert!(bad_png.image().is_none());
    assert!(bad_png.is_empty());
    assert!(!bad_png.has_plain());
    assert_eq!(bad_png.offered_types(), &["image/png"]);
}

/// Proves the iOS 16+ privacy contract: while holding a `SecretCopy` or an `on_lost` offer,
/// ticking, expiring, clearing, detecting external changes, and shutting down ONLY inspect
/// `changeCount` (`revision()`) and NEVER read pasteboard contents (`text()`/`content()`).
/// Content reads happen strictly on explicit paste / read requests.
#[test]
fn ios_privacy_never_reads_pasteboard_contents_in_background() {
    #[derive(Default)]
    struct MockIosPasteboard {
        entries: Vec<(String, IosItemValue)>,
        local_only: bool,
        expiration_secs: Option<f64>,
        change_count: isize,
        content_reads: Arc<AtomicUsize>,
        clears: usize,
    }

    struct MockIosBoard(Arc<Mutex<MockIosPasteboard>>);
    impl Backend for MockIosBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            let plan = prepare_write(copy)?;
            let mut s = self.0.lock().unwrap();
            s.entries = plan.entries;
            s.local_only = plan.local_only;
            s.expiration_secs = plan.expiration_secs;
            s.change_count += 1;
            Ok(())
        }
        fn write_offer(&mut self, offer: &ClipboardOffer, secret: bool) -> Result<(), String> {
            let plan = prepare_offer(offer, secret)?;
            let mut s = self.0.lock().unwrap();
            s.entries = plan.entries;
            s.local_only = plan.local_only;
            s.expiration_secs = plan.expiration_secs;
            s.change_count += 1;
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            let s = self.0.lock().unwrap();
            s.content_reads.fetch_add(1, Ordering::SeqCst);
            s.entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                (UTI_UTF8_PLAIN_TEXT, IosItemValue::String(text)) => Some(Zeroizing::new(text.clone())),
                _ => None,
            })
        }
        fn content(&mut self, all: bool) -> Option<ClipboardContent> {
            let s = self.0.lock().unwrap();
            s.content_reads.fetch_add(1, Ordering::SeqCst);
            let text = s.entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                (UTI_UTF8_PLAIN_TEXT, IosItemValue::String(t)) => Some(t.clone()),
                _ => None,
            });
            let html = s.entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                (UTI_HTML, IosItemValue::Data(b)) => String::from_utf8(b.clone()).ok(),
                _ => None,
            });
            let rtf = s.entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                (UTI_RTF, IosItemValue::Data(b)) => String::from_utf8(b.clone()).ok(),
                _ => None,
            });
            let png = if all {
                s.entries.iter().find_map(|(k, v)| match (k.as_str(), v) {
                    (UTI_PNG, IosItemValue::Data(b)) => Some(b.clone()),
                    _ => None,
                })
            } else {
                None
            };
            let offered = if all {
                map_pasteboard_types(s.entries.iter().map(|(k, _)| k.clone()))
            } else {
                Vec::new()
            };
            assemble_content(text, html, rtf, png, offered)
        }
        fn available_formats(&mut self) -> Vec<String> {
            let s = self.0.lock().unwrap();
            map_pasteboard_types(s.entries.iter().map(|(k, _)| k.clone()))
        }
        fn revision(&self) -> Option<u64> {
            change_count_to_revision(self.0.lock().unwrap().change_count)
        }
        fn revision_only_unchanged(&self) -> bool {
            true
        }
        fn clear(&mut self) -> Result<(), String> {
            let mut s = self.0.lock().unwrap();
            s.entries.clear();
            s.local_only = false;
            s.expiration_secs = None;
            s.change_count += 1;
            s.clears += 1;
            Ok(())
        }
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let state = Arc::new(Mutex::new(MockIosPasteboard {
        content_reads: Arc::clone(&reads),
        ..Default::default()
    }));

    // 1. Secret copy held, ticked, expired via clear_now -> 0 content reads!
    let mut core = Core::default();
    let mut board = MockIosBoard(Arc::clone(&state));
    let (secret_write, handle) = ClipboardWrite::secret("secret-pin".into(), Duration::from_secs(30));
    core.handle(&mut board, Request::Write(secret_write, None));
    assert!(handle.holds());
    assert!(state.lock().unwrap().local_only);
    assert_eq!(state.lock().unwrap().expiration_secs, Some(30.0));
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Tick while still holding (before expiry): checks changeCount only, 0 content reads.
    core.tick_at(&mut board, rune_core::time::now() + Duration::from_secs(5));
    assert!(handle.holds());
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Tick past expiry: wipes via changeCount match alone, 0 content reads!
    core.tick_at(&mut board, rune_core::time::now() + Duration::from_secs(60));
    assert_eq!(handle.state(), SecretState::Cleared);
    assert_eq!(state.lock().unwrap().clears, 1);
    assert_eq!(reads.load(Ordering::SeqCst), 0, "secret expiry must never read UIPasteboard contents");

    // 2. External app changes UIPasteboard while secret is held -> transitions to Replaced without
    //    wiping their pasteboard AND with 0 content reads!
    let (secret_write2, handle2) = ClipboardWrite::secret("otp-2".into(), Duration::from_secs(30));
    core.handle(&mut board, Request::Write(secret_write2, None));
    assert!(handle2.holds());
    {
        let mut s = state.lock().unwrap();
        s.entries = vec![(UTI_UTF8_PLAIN_TEXT.into(), IosItemValue::String("other-app".into()))];
        s.change_count += 1;
    }
    core.clear(&mut board, None);
    assert_eq!(handle2.state(), SecretState::Replaced);
    assert_eq!(state.lock().unwrap().clears, 1, "external app's pasteboard must not be wiped");
    assert_eq!(reads.load(Ordering::SeqCst), 0, "clear check must never read UIPasteboard contents");

    // 3. Worker thread: on_lost fires via changeCount and shutdown clears held secret with 0 reads.
    let shared = Arc::clone(&state);
    let worker = Worker::spawn(move || Some(MockIosBoard(Arc::clone(&shared))));
    let (lost_tx, lost_rx) = mpsc::channel();
    let offer = ClipboardOffer::new().text("from-rune").on_lost(move || {
        lost_tx.send(()).ok();
    });
    let (wr_tx, wr_rx) = mpsc::channel();
    worker.sender.send(Request::WriteDirect { offer, token: crate::clipboard::ClipboardOfferToken::next(), reply: wr_tx }).unwrap();
    assert_eq!(wr_rx.recv_timeout(Duration::from_secs(5)).unwrap(), Ok(()));
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Explicit format listing uses metadata only (0 content reads).
    let (fmt_tx, fmt_rx) = mpsc::channel();
    worker.sender.send(Request::FormatsDirect { reply: fmt_tx }).unwrap();
    assert_eq!(
        fmt_rx.recv_timeout(Duration::from_secs(5)).unwrap(),
        vec!["text/plain;charset=utf-8"]
    );
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // Explicit paste/read DOES read content on demand (1 content read).
    let (rd_tx, rd_rx) = mpsc::channel();
    worker
        .sender
        .send(Request::Read {
            purpose: Purpose::Paste(None, Forms::All),
            reply: rd_tx,
            wake: Arc::new(|| {}),
        })
        .unwrap();
    match rd_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::Content { content, .. } => assert_eq!(content.text(), "from-rune"),
        _ => panic!("expected pasted content"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // Another app writes: on_lost fires on revision bump without another content read.
    state.lock().unwrap().change_count += 1;
    lost_rx.recv_timeout(Duration::from_secs(5)).expect("on_lost fired on changeCount bump");
    assert_eq!(reads.load(Ordering::SeqCst), 1);

    // Shutdown with a held secret wipes it without any content read.
    let (secret_write3, _handle3) = ClipboardWrite::secret("shutdown-secret".into(), Duration::from_secs(3600));
    worker.send_write(secret_write3, None, None);
    // Sync worker queue using metadata-only FormatsDirect.
    let (sync_tx, sync_rx) = mpsc::channel();
    worker.sender.send(Request::FormatsDirect { reply: sync_tx }).unwrap();
    let _ = sync_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    worker.stop();
    assert_eq!(reads.load(Ordering::SeqCst), 1, "shutdown cleanup must never read UIPasteboard contents");
    assert!(state.lock().unwrap().entries.is_empty(), "held secret wiped on shutdown");
}

/// Proves `Request::ReadPrefetched` reconciles `own_pills` without reading `UIPasteboard`
/// off-thread when `write_gen` matches, clears `own_pills` when an external revision moved, and
/// falls back to reading the backend when `write_gen` is stale.
#[test]
fn ios_read_prefetched_preserves_own_pills_and_falls_back_on_stale_write_gen() {
    #[derive(Default)]
    struct CountingBoard {
        content: Option<ClipboardContent>,
        rev: u64,
        reads: Arc<AtomicUsize>,
    }

    impl Backend for CountingBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            self.content = Some(copy.content.clone());
            self.rev += 1;
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.content.as_ref().map(|c| Zeroizing::new(c.text().to_owned()))
        }
        fn content(&mut self, _all: bool) -> Option<ClipboardContent> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.content.clone()
        }
        fn revision(&self) -> Option<u64> {
            Some(self.rev)
        }
        fn revision_only_unchanged(&self) -> bool {
            true
        }
        fn clear(&mut self) -> Result<(), String> {
            self.content = None;
            self.rev += 1;
            Ok(())
        }
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let mut board = CountingBoard {
        content: None,
        rev: 10,
        reads: Arc::clone(&reads),
    };
    let mut core = Core::default();

    let pill_html = r#"a <span data-pill="agent:x">@x</span> b"#;
    let pill_content = ClipboardContent::new("a @x b").with_html(pill_html);
    core.handle(&mut board, Request::Write(ClipboardWrite::new(pill_content.clone()), None));
    assert_eq!(board.rev, 11);
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // 1. Matching write_gen (1) and matching revision (Some(11)) marks own_pills with 0 backend reads.
    let (tx1, rx1) = mpsc::channel();
    core.handle(
        &mut board,
        Request::ReadPrefetched {
            purpose: Purpose::PasteQueued { id: 1, forms: Forms::All },
            content: Some(pill_content.clone()),
            revision: Some(11),
            write_gen: 1,
            reply: tx1,
            wake: Arc::new(|| {}),
        },
    );
    match rx1.recv_timeout(Duration::from_secs(2)).unwrap() {
        Reply::Content { content, .. } => {
            assert_eq!(content.text(), "a @x b");
            assert!(content.has_own_pills(), "matching prefetched read must preserve own_pills");
        }
        _ => panic!("expected prefetched Content reply"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0, "matching ReadPrefetched must not read backend");

    // 2. External revision bump (Some(12)) with matching write_gen does NOT mark own_pills and still
    //    avoids reading the backend off-thread.
    let (tx2, rx2) = mpsc::channel();
    core.handle(
        &mut board,
        Request::ReadPrefetched {
            purpose: Purpose::PasteQueued { id: 2, forms: Forms::All },
            content: Some(pill_content.clone()),
            revision: Some(12),
            write_gen: 1,
            reply: tx2,
            wake: Arc::new(|| {}),
        },
    );
    match rx2.recv_timeout(Duration::from_secs(2)).unwrap() {
        Reply::Content { content, .. } => {
            assert!(!content.has_own_pills(), "external revision mismatch must clear own_pills");
        }
        _ => panic!("expected prefetched Content reply"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 0);

    // 3. A newer write advances Core's write_gen to 2; a stale ReadPrefetched (write_gen == 1)
    //    falls back to reading the backend so the newer write is returned instead of stale text.
    core.handle(
        &mut board,
        Request::Write(ClipboardWrite::new(ClipboardContent::new("fresh-write")), None),
    );
    let (tx3, rx3) = mpsc::channel();
    core.handle(
        &mut board,
        Request::ReadPrefetched {
            purpose: Purpose::PasteQueued { id: 3, forms: Forms::Text },
            content: Some(ClipboardContent::new("stale-prefetch")),
            revision: Some(11),
            write_gen: 1,
            reply: tx3,
            wake: Arc::new(|| {}),
        },
    );
    match rx3.recv_timeout(Duration::from_secs(2)).unwrap() {
        Reply::Content { content, .. } => {
            assert_eq!(content.text(), "fresh-write", "stale write_gen must re-read backend");
        }
        _ => panic!("expected fallback Content reply"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1, "stale write_gen triggers exactly one fallback read");
}

/// Proves `WorkerSlot::try_read_sync_with` skips spawning a worker in paste-only sessions, uses
/// `ReadPrefetched` when idle after a copy (preserving `own_pills` with 0 off-thread reads),
/// and falls back to strict FIFO `Request::Read` whenever `in_flight_writes > 0`.
#[test]
fn ios_sync_paste_skips_worker_when_idle_and_falls_back_fifo_when_write_in_flight() {
    #[derive(Default)]
    struct WriteGate {
        block: bool,
        entered: bool,
    }
    struct LiveBoard {
        data: Mutex<(Option<ClipboardContent>, u64)>,
        backend_reads: AtomicUsize,
        gate: Mutex<WriteGate>,
        cv: Condvar,
    }
    struct LiveBackend(Arc<LiveBoard>);
    impl Backend for LiveBackend {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            {
                let mut gate = self.0.gate.lock().unwrap();
                gate.entered = true;
                self.0.cv.notify_all();
                while gate.block {
                    gate = self.0.cv.wait(gate).unwrap();
                }
            }
            let mut d = self.0.data.lock().unwrap();
            d.0 = Some(copy.content.clone());
            d.1 += 1;
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            self.0.backend_reads.fetch_add(1, Ordering::SeqCst);
            self.0.data.lock().unwrap().0.as_ref().map(|c| Zeroizing::new(c.text().to_owned()))
        }
        fn content(&mut self, _all: bool) -> Option<ClipboardContent> {
            self.0.backend_reads.fetch_add(1, Ordering::SeqCst);
            self.0.data.lock().unwrap().0.clone()
        }
        fn available_formats(&mut self) -> Vec<String> {
            Vec::new()
        }
        fn revision(&self) -> Option<u64> {
            Some(self.0.data.lock().unwrap().1)
        }
        fn revision_only_unchanged(&self) -> bool {
            true
        }
        fn clear(&mut self) -> Result<(), String> {
            let mut d = self.0.data.lock().unwrap();
            d.0 = None;
            d.1 += 1;
            Ok(())
        }
    }

    let live = Arc::new(LiveBoard {
        data: Mutex::new((Some(ClipboardContent::new("initial")), 1)),
        backend_reads: AtomicUsize::new(0),
        gate: Mutex::new(WriteGate::default()),
        cv: Condvar::new(),
    });
    let live_open = Arc::clone(&live);
    let slot = WorkerSlot::new(move || Some(LiveBackend(Arc::clone(&live_open))));

    // 1. Paste-only session: worker never spawns and paste returns Immediate.
    assert!(!slot.is_running());
    let (tx0, _rx0) = mpsc::channel();
    let res0 = slot.try_read_sync_with(
        Purpose::PasteQueued { id: 10, forms: Forms::Text },
        tx0,
        Arc::new(|| {}),
        |_| (Some(ClipboardContent::new("main-thread-paste")), Some(1)),
    );
    match res0 {
        IosSyncPaste::Immediate(Some(c)) => assert_eq!(c.text(), "main-thread-paste"),
        _ => panic!("paste-only session must return Immediate without spawning worker"),
    }
    assert!(!slot.is_running());
    assert_eq!(slot.spawn_count(), 0);
    assert_eq!(live.backend_reads.load(Ordering::SeqCst), 0);

    // 2. Copy with own_pills -> worker runs and finishes -> in_flight_writes returns to 0 ->
    //    try_read_sync_with queues ReadPrefetched and preserves own_pills with 0 backend reads.
    let pill_html = r#"hi <span data-pill="u:1">@ada</span>"#;
    let pill_content = ClipboardContent::new("hi @ada").with_html(pill_html);
    slot.send_write(ClipboardWrite::new(pill_content.clone()), None, Some(1));
    // Wait until the write completes via metadata-only FormatsDirect barrier.
    let (sync_tx, sync_rx) = mpsc::channel();
    assert!(slot.send(Request::FormatsDirect { reply: sync_tx }));
    let _ = sync_rx.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(slot.ios_write_snapshot(), (0, 1));
    assert!(slot.is_running());

    let rev_now = live.data.lock().unwrap().1;
    let (tx1, rx1) = mpsc::channel();
    let res1 = slot.try_read_sync_with(
        Purpose::PasteQueued { id: 11, forms: Forms::All },
        tx1,
        Arc::new(|| {}),
        |_| (Some(pill_content.clone()), Some(rev_now)),
    );
    assert!(matches!(res1, IosSyncPaste::Queued));
    match rx1.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::Content { content, .. } => {
            assert_eq!(content.text(), "hi @ada");
            assert!(content.has_own_pills(), "running worker ReadPrefetched must preserve own_pills");
        }
        _ => panic!("expected Content reply from ReadPrefetched"),
    }
    assert_eq!(live.backend_reads.load(Ordering::SeqCst), 0);

    // 3. Blocked in-flight write -> in_flight_writes > 0 -> try_read_sync_with skips read_sync
    //    and queues standard FIFO Request::Read so the read observes the newly written value.
    {
        let mut gate = live.gate.lock().unwrap();
        gate.block = true;
        gate.entered = false;
    }
    slot.send_write(ClipboardWrite::new(ClipboardContent::new("after-write")), None, Some(rev_now));
    {
        let mut gate = live.gate.lock().unwrap();
        while !gate.entered {
            gate = live.cv.wait(gate).unwrap();
        }
    }
    assert_eq!(slot.ios_write_snapshot(), (1, 2));

    let sync_calls = Arc::new(AtomicUsize::new(0));
    let sync_calls_cb = Arc::clone(&sync_calls);
    let (tx2, rx2) = mpsc::channel();
    let res2 = slot.try_read_sync_with(
        Purpose::PasteQueued { id: 12, forms: Forms::Text },
        tx2,
        Arc::new(|| {}),
        move |_| {
            sync_calls_cb.fetch_add(1, Ordering::SeqCst);
            (Some(ClipboardContent::new("should-not-run")), None)
        },
    );
    assert!(matches!(res2, IosSyncPaste::Queued));
    assert_eq!(sync_calls.load(Ordering::SeqCst), 0, "in-flight write must skip sync read");

    // Unblock the write and verify strict FIFO Write -> Read ordering.
    {
        let mut gate = live.gate.lock().unwrap();
        gate.block = false;
        live.cv.notify_all();
    }
    match rx2.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::Content { content, .. } => {
            assert_eq!(content.text(), "after-write", "FIFO Read must observe completed write");
        }
        _ => panic!("expected FIFO Content reply"),
    }
    assert_eq!(live.backend_reads.load(Ordering::SeqCst), 1);
    assert_eq!(slot.ios_write_snapshot(), (0, 2));

    // 4. Generic `slot.send(Request::Write / Request::Clear)` tracks `in_flight_writes` and
    //    `latest_write` symmetrically without underflowing, and `ReadPrefetched` preserves PNG
    //    images (`Forms::All`) cleanly.
    let png = sample_png();
    let img = ClipboardImage::from_png(png.clone()).unwrap();
    let img_content = ClipboardContent::default().with_image(img);
    assert!(slot.send(Request::Write(ClipboardWrite::new(img_content.clone()), None)));
    let (sync_tx2, sync_rx2) = mpsc::channel();
    assert!(slot.send(Request::FormatsDirect { reply: sync_tx2 }));
    let _ = sync_rx2.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(slot.ios_write_snapshot(), (0, 3));

    let rev_img = live.data.lock().unwrap().1;
    let (img_tx, img_rx) = mpsc::channel();
    let img_res = slot.try_read_sync_with(
        Purpose::PasteQueued { id: 13, forms: Forms::All },
        img_tx,
        Arc::new(|| {}),
        |forms| {
            assert_eq!(forms, Forms::All);
            (Some(img_content.clone()), Some(rev_img))
        },
    );
    assert!(matches!(img_res, IosSyncPaste::Queued));
    match img_rx.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::Content { content, .. } => {
            assert_eq!(content.image().map(ClipboardImage::png), Some(png.as_slice()));
        }
        _ => panic!("expected prefetched image Content reply"),
    }
    assert_eq!(live.backend_reads.load(Ordering::SeqCst), 1);

    // 5. Generic `Request::Clear` advances `mutation_gen` without underflowing `in_flight_writes`
    //    or advancing `latest_write` (so unrelated pending `WriteStamp` writes are not superseded).
    let writes_before_clear = slot.latest_write_gen();
    assert_eq!(writes_before_clear, 3);
    assert!(slot.send(Request::Clear(None)));
    let (sync_tx3, sync_rx3) = mpsc::channel();
    assert!(slot.send(Request::FormatsDirect { reply: sync_tx3 }));
    let _ = sync_rx3.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(slot.ios_write_snapshot(), (0, 4));
    assert_eq!(
        slot.latest_write_gen(),
        writes_before_clear,
        "Request::Clear must advance mutation_gen without superseding pending writes via latest_write"
    );
    assert_eq!(live.backend_reads.load(Ordering::SeqCst), 1);
    slot.shutdown();
}

/// Proves `Request::Clear` advances `Core::write_gen` so a prefetched paste captured before a
/// queued secret clear falls back to reading the cleared backend instead of returning stale text.
#[test]
fn ios_clear_advances_write_gen_and_invalidates_stale_prefetched_paste() {
    #[derive(Default)]
    struct ClearBoard {
        text: Option<String>,
        rev: u64,
        reads: Arc<AtomicUsize>,
    }

    impl Backend for ClearBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            self.text = Some(copy.content.text().to_owned());
            self.rev += 1;
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            self.text.clone().map(Zeroizing::new)
        }
        fn revision(&self) -> Option<u64> {
            Some(self.rev)
        }
        fn revision_only_unchanged(&self) -> bool {
            true
        }
        fn clear(&mut self) -> Result<(), String> {
            self.text = None;
            self.rev += 1;
            Ok(())
        }
    }

    let reads = Arc::new(AtomicUsize::new(0));
    let mut board = ClearBoard {
        text: None,
        rev: 1,
        reads: Arc::clone(&reads),
    };
    let mut core = Core::default();

    let (secret_write, handle) = ClipboardWrite::secret("otp-123".into(), Duration::from_secs(30));
    core.handle(&mut board, Request::Write(secret_write, None));
    assert!(handle.holds());
    assert_eq!(board.rev, 2);

    // Clear the held secret -> advances write_gen from 1 to 2 and wipes the backend.
    core.handle(&mut board, Request::Clear(None));
    assert_eq!(handle.state(), SecretState::Cleared);
    assert_eq!(board.text, None);

    // A stale ReadPrefetched carrying write_gen == 1 (from before Clear) MUST re-read the cleared
    // backend and answer PasteEmpty rather than leaking "otp-123".
    let (tx, rx) = mpsc::channel();
    core.handle(
        &mut board,
        Request::ReadPrefetched {
            purpose: Purpose::PasteQueued { id: 99, forms: Forms::Text },
            content: Some(ClipboardContent::new("otp-123")),
            revision: Some(2),
            write_gen: 1,
            reply: tx,
            wake: Arc::new(|| {}),
        },
    );
    match rx.recv_timeout(Duration::from_secs(2)).unwrap() {
        Reply::PasteEmpty { id } => assert_eq!(id, 99),
        Reply::Content { content, .. } => {
            panic!("stale prefetched paste leaked cleared secret: {:?}", content.text());
        }
        _ => panic!("expected PasteEmpty after Clear"),
    }
    assert_eq!(reads.load(Ordering::SeqCst), 1);
}

#[test]
fn ios_resolve_png_bytes_falls_back_when_public_png_holds_non_png_bytes() {
    let png = sample_png();

    // Valid PNG under `public.png` passes through untouched without invoking the UIImage fallback.
    let mut fallback_called = false;
    let direct = resolve_png_bytes(Some(&png), || {
        fallback_called = true;
        None
    });
    assert_eq!(direct, Some(png.clone()));
    assert!(!fallback_called, "valid PNG must not invoke UIImage fallback");

    // Non-PNG bytes (e.g. JPEG) under `public.png` fall back to UIImagePNGRepresentation.
    let jpeg_like = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
    let mut fallback_called = false;
    let converted = resolve_png_bytes(Some(&jpeg_like), || {
        fallback_called = true;
        Some(png.clone())
    });
    assert!(fallback_called, "non-PNG bytes under public.png must fall back");
    assert_eq!(converted, Some(png.clone()));

    // Corrupt non-PNG bytes with no UIImage fallback return None instead of leaking raw bytes.
    assert_eq!(resolve_png_bytes(Some(b"not-a-png"), || None), None);

    // Oversized PNG header (> 64 MP) under `public.png` is rejected without calling UIKit fallback.
    let mut bomb = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"[..]);
    bomb.extend_from_slice(&9000u32.to_be_bytes());
    bomb.extend_from_slice(&9000u32.to_be_bytes());
    let mut bomb_fallback = false;
    let bomb_out = resolve_png_bytes(Some(&bomb), || {
        bomb_fallback = true;
        Some(png.clone())
    });
    assert!(!bomb_fallback, "oversized PNG must not trigger UIImage fallback decode");
    assert_eq!(bomb_out, None);

    // Byte-oversized `public.png` (> MAX_IMAGE_BYTES) is rejected without calling UIKit fallback.
    let mut huge = vec![0u8; MAX_IMAGE_BYTES + 1];
    huge[..png.len()].copy_from_slice(&png);
    let mut huge_fallback = false;
    let huge_out = resolve_png_bytes(Some(&huge), || {
        huge_fallback = true;
        Some(png.clone())
    });
    assert!(!huge_fallback, "byte-oversized public.png must not trigger UIImage fallback decode");
    assert_eq!(huge_out, None);

    // Oversized or invalid PNG produced by the UIImage fallback is rejected too.
    assert_eq!(
        resolve_png_bytes(Some(&jpeg_like), || Some(bomb.clone())),
        None,
        "oversized fallback PNG must be rejected"
    );
    assert_eq!(
        resolve_png_bytes(None, || Some(b"not-a-png".to_vec())),
        None,
        "invalid fallback PNG must be rejected"
    );
}
