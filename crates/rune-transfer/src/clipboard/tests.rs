use super::*;
use super::native::Worker;


#[derive(Default)]
struct State { text: String, revision: u64, clears: usize, drops: usize }

struct Fake { state: Arc<Mutex<State>>, dropped: Option<mpsc::Sender<()>> }

impl Backend for Fake {
    fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        s.text = copy.to_string(); s.revision += 1;
        Ok(())
    }
    fn text(&mut self) -> Option<Zeroizing<String>> { Some(Zeroizing::new(self.state.lock().unwrap().text.clone())) }
    fn revision(&self) -> Option<u64> { Some(self.state.lock().unwrap().revision) }
    fn clear(&mut self) -> Result<(), String> { let mut s = self.state.lock().unwrap(); s.text.clear(); s.clears += 1; Ok(()) }
}

impl Drop for Fake {
    fn drop(&mut self) {
        self.state.lock().unwrap().drops += 1;
        if let Some(dropped) = &self.dropped { dropped.send(()).ok(); }
    }
}

const LONG: Duration = Duration::from_secs(3600);

fn copy(m: &MemoryClipboard, text: &str, clear_after: Duration) -> SecretCopy {
    let (write, handle) = ClipboardWrite::secret(text.into(), clear_after);
    write.bind(Route::Memory(m.clone()));
    m.handle(Request::Write(write, None));
    handle
}

fn text(m: &MemoryClipboard) -> Option<String> { m.text().map(|t| t.to_string()) }

#[test]
fn shutdown_expires_only_our_pending_secret_before_dropping_backend() {
    for replacement in [None, Some("new value"), Some("fixture")] {
        let state = Arc::new(Mutex::new(State::default()));
        let shared = state.clone();
        let worker = Worker::spawn(move || Some(Fake { state: shared.clone(), dropped: None }));
        worker.sender.send(Request::Write(ClipboardWrite::secret("fixture".into(), LONG).0, None)).unwrap();
        let (reply, received) = mpsc::channel();
        worker.sender.send(Request::Read { purpose: Purpose::Paste(None, Forms::Text), reply, wake: Arc::new(|| {}) }).unwrap();
        received.recv().unwrap(); // Write and revision recorded.
        if let Some(text) = replacement {
            let mut s = state.lock().unwrap(); s.text = text.into(); s.revision += 1;
        }
        worker.stop(); worker.stop();
        let s = state.lock().unwrap();
        assert_eq!(s.text, replacement.unwrap_or(""));
        assert_eq!(s.clears, usize::from(replacement.is_none()));
        assert_eq!(s.drops, 1, "normal shutdown joins after clipboard handoff/drop");
    }
}

#[test]
fn shutdown_does_not_wait_indefinitely_for_a_blocked_backend() {
    let (entered, waiting) = mpsc::channel();
    let (release, released) = mpsc::channel();
    let (dropped, finished) = mpsc::channel();
    let worker = Worker::spawn(move || {
        entered.send(()).unwrap();
        released.recv().unwrap();
        Some(Fake { state: Arc::default(), dropped: Some(dropped.clone()) })
    });
    worker.sender.send(Request::Write(ClipboardWrite::secret("fixture".into(), LONG).0, None)).unwrap();
    waiting.recv().unwrap();
    worker.stop();
    assert!(finished.try_recv().is_err(), "stop must return while the backend is still blocked");
    release.send(()).unwrap();
    finished.recv().unwrap();
}

/// The OS worker reports the write, then notices another app's change on its own.
#[test]
fn worker_reports_the_write_and_watches_for_outside_changes() {
    let state = Arc::new(Mutex::new(State::default()));
    let shared = state.clone();
    let worker = Worker::spawn(move || Some(Fake { state: shared.clone(), dropped: None }));
    let (woke, wakes) = mpsc::channel();
    let notify = Notify { changed: Arc::default(), wake: Arc::new(move || { woke.send(()).ok(); }) };
    let changed = notify.changed.clone();
    let (write, handle) = ClipboardWrite::secret("fixture".into(), LONG);
    write.bind(Route::System(worker.sender.clone()));
    worker.sender.send(Request::Write(write, Some(notify))).unwrap();
    wakes.recv().unwrap();
    assert!(handle.holds() && changed.load(Ordering::SeqCst));
    { let mut s = state.lock().unwrap(); s.text = "theirs".into(); s.revision += 1; }
    wakes.recv().unwrap();
    assert_eq!(handle.state(), SecretState::Replaced);
    handle.clear_now();
    worker.stop();
    assert_eq!(state.lock().unwrap().text, "theirs");
}

#[test]
fn holds_until_a_later_copy_or_an_outside_change() {
    let m = memory();
    let first = copy(&m, "fixture", LONG);
    assert!(first.holds());
    let second = copy(&m, "fixture", LONG);
    assert_eq!(first.state(), SecretState::Replaced, "identical text from a later copy still supersedes");
    assert!(second.holds());
    m.set_text("theirs");
    assert_eq!(second.state(), SecretState::Replaced);
    let expired = copy(&m, "brief", Duration::ZERO);
    assert_eq!(expired.state(), SecretState::Cleared);
    assert_eq!(text(&m), None);
    assert!(!format!("{expired:?} {m:?}").contains("brief"));
}

#[test]
fn clear_now_clears_only_while_it_holds() {
    let m = memory();
    let replaced = copy(&m, "secret", LONG);
    m.set_text("theirs");
    replaced.clear_now();
    assert_eq!(text(&m).as_deref(), Some("theirs"));
    let held = copy(&m, "secret", LONG);
    held.clear_now();
    held.clear_now();
    assert_eq!((held.state(), text(&m)), (SecretState::Cleared, None));
    let (write, unwritten) = ClipboardWrite::secret("never".into(), LONG);
    write.bind(Route::Memory(m.clone()));
    unwritten.clear_now();
    m.handle(Request::Write(write, None));
    assert_eq!((unwritten.state(), text(&m)), (SecretState::Cleared, None));
    let (write, dropped) = ClipboardWrite::secret("dropped".into(), LONG);
    drop(write);
    assert_eq!(dropped.state(), SecretState::Replaced);
}

#[test]
fn a_failed_write_reports_and_keeps_the_earlier_copy() {
    let m = memory();
    let earlier = copy(&m, "earlier", LONG);
    m.fail_writes(Some("pasteboard denied"));
    let failed = copy(&m, "later", LONG);
    assert_eq!(failed.state(), SecretState::Failed("pasteboard denied".into()));
    assert!(earlier.holds());
    assert_eq!(text(&m).as_deref(), Some("earlier"));
}

/// On Windows, a corrupt PNG in `ClipboardContent` must return an error without
/// falling through to `set_text("")` and wiping the clipboard, and `Tx::copy_image` must reuse
/// its pre-encoded RGBA buffer without decoding the freshly encoded PNG back to pixels.
#[cfg(target_os = "windows")]
#[test]
fn write_one_form_never_clobbers_clipboard_with_empty_text_on_bad_png_and_borrows_preencoded_rgba() {
    // Valid 24-byte PNG signature + IHDR header (2x1), but no IDAT: `from_png` accepts header, decode fails.
    let corrupt_png = [&b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR"[..], &[0, 0, 0, 2, 0, 0, 0, 1]].concat();
    let bad_img = ClipboardImage::from_png(corrupt_png).expect("header-valid PNG");
    let copy = ClipboardWrite::new(ClipboardContent::default().with_image(bad_img));
    let res = native::prepare_one_form(&copy);
    assert!(res.is_err(), "corrupt PNG must return Err instead of falling through to Text");

    // Pre-encoded RGBA from `ClipboardWrite::image` is borrowed directly (no PNG decode pass).
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let rgba = vec![10, 20, 30, 255, 40, 50, 60, 128];
    let img = cache.rgba(2, 1, rgba.clone());
    img.wait().unwrap();
    let mut write = ClipboardWrite::image(img);
    assert!(write.encode_image().is_ok());
    match native::prepare_one_form(&write).unwrap() {
        native::OneForm::Image { png, width, height, rgba: bytes } => {
            assert_eq!((width, height), (2, 1));
            assert!(png.starts_with(b"\x89PNG"));
            assert!(matches!(bytes, std::borrow::Cow::Borrowed(_)), "copy_image must reuse pre-encoded RGBA instead of decoding PNG back");
            assert_eq!(&bytes[..4], &rgba[..4]);
        }
        _ => panic!("expected OneForm::Image"),
    }
}

#[test]
fn windows_pack_dibv5_writes_bottom_up_bgra_with_v5_header() {
    let rgba = vec![
        255, 0, 0, 255, 0, 255, 0, 128,
        0, 0, 255, 64, 255, 255, 255, 255,
    ];
    let dib = windows::pack_dibv5(2, 2, &rgba).expect("valid 2x2 DIBV5");
    assert_eq!(dib.len(), 124 + 16);
    assert_eq!(u32::from_le_bytes(dib[0..4].try_into().unwrap()), 124);
    assert_eq!(i32::from_le_bytes(dib[4..8].try_into().unwrap()), 2);
    assert_eq!(i32::from_le_bytes(dib[8..12].try_into().unwrap()), 2);
    assert_eq!(u32::from_le_bytes(dib[16..20].try_into().unwrap()), 3);
    assert_eq!(&dib[124..132], &[255, 0, 0, 64, 255, 255, 255, 255]);
    assert_eq!(&dib[132..140], &[0, 0, 255, 255, 0, 255, 0, 128]);
    assert!(windows::pack_dibv5(0, 2, &[]).is_none());
    assert!(windows::pack_dibv5(2, 2, &[0; 4]).is_none());
}

/// A slow image encode must never overwrite newer clipboard content written either by another app
/// (OS revision advanced during encode) or by a newer in-app write (generation superseded), while
/// consecutive in-app writes that snapshotted the same initial revision still both land in order.
#[test]
fn late_image_encode_never_overwrites_newer_external_or_in_app_clipboard_write() {
    #[derive(Clone, Default)]
    struct SharedBoard(Arc<Mutex<Board>>);
    impl Backend for SharedBoard {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> { lock(&self.0).write(copy) }
        fn text(&mut self) -> Option<Zeroizing<String>> { lock(&self.0).text() }
        fn content(&mut self, all: bool) -> Option<ClipboardContent> { lock(&self.0).content(all) }
        fn revision(&self) -> Option<u64> { lock(&self.0).revision() }
        fn clear(&mut self) -> Result<(), String> { lock(&self.0).clear() }
    }
    struct Hook<F: Fn()>(F);
    impl<F: Fn()> WriteSteps for Hook<F> {
        fn now(&self) -> Instant { rune_core::time::now() }
        fn encoding(&self) { (self.0)(); }
    }

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let image = cache.rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    image.wait().unwrap();

    // Case 1: External app writes while image is encoding -> OS revision advances -> image write aborted.
    let mut board = SharedBoard::default();
    let mut core = Core::default();
    let latest = Arc::new(AtomicU64::new(1));
    let mut img_write = ClipboardWrite::image(image.clone());
    img_write.stamp(1, latest.clone(), board.revision());
    let board_clone = board.clone();
    let steps = Hook(move || {
        let mut b = lock(&board_clone.0);
        b.content = Some(ClipboardContent::new("copied from browser"));
        b.revision += 1;
    });
    core.write(&mut board, img_write, None, &steps);
    assert_eq!(board.text().as_deref().map(String::as_str), Some("copied from browser"), "external write preserved");
    assert!(board.content(true).unwrap().image().is_none(), "late image must not overwrite external write");

    // Case 2: Newer in-app write is queued while image is encoding -> generation superseded -> image aborted.
    let mut board2 = SharedBoard::default();
    let mut core2 = Core::default();
    let latest2 = Arc::new(AtomicU64::new(1));
    let mut img_write2 = ClipboardWrite::image(image.clone());
    img_write2.stamp(1, latest2.clone(), board2.revision());
    let latest2_bump = latest2.clone();
    let steps2 = Hook(move || { latest2_bump.store(2, Ordering::Release); });
    core2.write(&mut board2, img_write2, None, &steps2);
    assert!(board2.content(true).is_none(), "superseded image must not write");
    let mut newer_text = ClipboardWrite::new(ClipboardContent::new("newer in-app text"));
    newer_text.stamp(2, latest2, Some(0));
    core2.write(&mut board2, newer_text, None, &RealTime);
    assert_eq!(board2.text().as_deref().map(String::as_str), Some("newer in-app text"));

    // Case 3: Consecutive in-app writes that snapshotted the same initial OS revision still land.
    let mut board3 = SharedBoard::default();
    let mut core3 = Core::default();
    let latest3 = Arc::new(AtomicU64::new(1));
    let mut first = ClipboardWrite::new(ClipboardContent::new("first"));
    first.stamp(1, latest3.clone(), Some(0));
    core3.write(&mut board3, first, None, &RealTime);
    assert_eq!(board3.revision(), Some(1));
    // Second write was stamped before `first` finished (so revision_before == Some(0)), but its
    // generation is current and rev 1 is `last_own_revision` (our own write, not another app's).
    latest3.store(2, Ordering::Release);
    let mut second = ClipboardWrite::new(ClipboardContent::new("second"));
    second.stamp(2, latest3, Some(0));
    core3.write(&mut board3, second, None, &RealTime);
    assert_eq!(board3.text().as_deref().map(String::as_str), Some("second"));
}

/// A plain paste leaves an empty clipboard alone; a read always answers.
#[test]
fn the_worker_answers_reads_with_sanitised_content() {
    let state = Arc::new(Mutex::new(State::default()));
    let shared = state.clone();
    let worker = Worker::spawn(move || Some(Fake { state: shared.clone(), dropped: None }));
    state.lock().unwrap().text = "<script>".into();
    let (reply, replies) = mpsc::channel();
    worker.sender.send(Request::Read { purpose: Purpose::Read(7), reply, wake: Arc::new(|| {}) }).unwrap();
    let Reply::Content { purpose, content } = replies.recv().unwrap() else { panic!("expected Reply::Content") };
    assert_eq!((purpose, content.text()), (Purpose::Read(7), "<script>"), "plain text is never rewritten");
    worker.stop();
    assert!(Purpose::Paste(None, Forms::Rich).reply(None).is_none());
    assert!(matches!(
        Purpose::PasteQueued { id: 42, forms: Forms::Rich }.reply(None),
        Some(Reply::PasteEmpty { id: 42 }),
    ));
    let Reply::Content { purpose: queued_purpose, content: queued_content } =
        Purpose::PasteQueued { id: 43, forms: Forms::Text }
            .reply(Some(ClipboardContent::new("queued")))
            .unwrap()
    else {
        panic!("expected Reply::Content");
    };
    assert_eq!(
        (queued_purpose, queued_content.text()),
        (Purpose::PasteQueued { id: 43, forms: Forms::Text }, "queued"),
    );
    let mut board = Board { content: Some(ClipboardContent::new("t").with_html("<b>t</b>")), ..Board::default() };
    let Reply::Content { content: plain, .. } = Purpose::Paste(None, Forms::Text).answer(&mut board).unwrap() else { panic!("expected Reply::Content") };
    assert!(!plain.is_rich() && plain.text() == "t", "a plain target reads only the text, as before");
    let Reply::Content { content: read, .. } = Purpose::Read(1).reply(Some(ClipboardContent::new("").with_html("<p onclick=x>t</p>"))).unwrap() else { panic!("expected Reply::Content") };
    assert_eq!(read.html(), Some("<p>t</p>"));
    let Reply::Content { content: empty, .. } = Purpose::Read(2).reply(None).unwrap() else { panic!("expected Reply::Content") };
    assert_eq!(empty, ClipboardContent::default());
}

#[test]
fn a_staged_pending_copy_stays_pending_and_clear_now_is_a_no_op() {
    let copy = SecretCopy::pending();
    let clone = copy.clone();
    drop(copy);
    assert_eq!(clone.state(), SecretState::Pending);
    clone.clear_now();
    assert_eq!(clone.state(), SecretState::Pending);
    assert!(!clone.holds());
}

#[test]
fn system_clipboard_revision_matches_platform_support() {
    let first = revision();
    let second = revision();
    #[cfg(target_os = "macos")]
    {
        // Without a window server session (ssh to a Mac no one is logged in to) there is no
        // pasteboard, and so no counter.
        if native::general_pasteboard().is_some() {
            assert!(first.is_some() && second.is_some());
        } else {
            assert_eq!((first, second), (None, None));
        }
        assert!(!native::worker_started(), "reading the change counter must not start the clipboard worker");
    }
    #[cfg(target_os = "windows")]
    {
        assert!(first.is_some() && second.is_some());
        assert!(!native::worker_started(), "reading the change counter must not start the clipboard worker");
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        assert_eq!((first, second), (None, None));
    }
}

#[test]
fn web_event_files_become_bounded_handles() {
    let many: Vec<_> = (1..=40).map(|id| rune_json::json!({ "id": id, "name": "a.pdf", "type": "application/pdf", "size": 9 })).collect();
    let files = web_file::from_event(&rune_json::Value::Array(many));
    assert_eq!(files.len(), MAX_WEB_FILES);
    assert_eq!((files[0].name(), files[0].mime(), files[0].size()), ("a.pdf", "application/pdf", 9));
    assert!(web_file::from_event(&rune_json::json!([{ "name": "no id" }])).is_empty());
    assert!(web_file::from_event(&rune_json::Value::Null).is_empty());
}

#[test]
fn web_files_are_rich_and_text_forms_drop_them() {
    let files = vec![WebFile::new(1, "a.zip".into(), String::new(), 3)];
    let content = ClipboardContent::new("").with_web_files(files);
    assert!(content.is_rich() && !content.has_plain());
    assert!(!format!("{content:?}").contains("a.zip"), "Debug never shows names");
    assert_eq!(content.web_files().len(), 1);
    assert!(content.text_forms().is_none(), "a rich field without a hook hears nothing of a files-only paste");
}

/// Internal `ClipboardWrite::pixels` copies both raw `Pixels::set` frames and mip-backed
/// `Image::pixels()` handles off the event thread, and reports `NotReady` for empty `Pixels`.
#[test]
fn clipboard_write_pixels_copies_raw_and_mip_backed_pixels_and_reports_empty_as_not_ready() {
    let m = memory();
    let px = rune_image::Pixels::new();
    let (tx0, rx0) = mpsc::channel();
    let mut empty_w = ClipboardWrite::pixels(px.clone());
    empty_w.attach_copy_reply(CopyReply { id: 1, sender: tx0, wake: Arc::new(|| {}) });
    m.handle(Request::Write(empty_w, None));
    assert!(matches!(rx0.try_recv().unwrap(), Reply::CopyImage { id: 1, result: Err(CopyImageError::NotReady) }));
    assert_eq!(m.revision(), 0, "empty Pixels must not touch clipboard");

    let raw = vec![12, 34, 56, 255, 78, 90, 12, 128];
    px.set(2, 1, raw.clone());
    let (tx1, rx1) = mpsc::channel();
    let mut raw_w = ClipboardWrite::pixels(px);
    raw_w.attach_copy_reply(CopyReply { id: 2, sender: tx1, wake: Arc::new(|| {}) });
    m.handle(Request::Write(raw_w, None));
    assert!(matches!(rx1.try_recv().unwrap(), Reply::CopyImage { id: 2, result: Ok(()) }));
    let copied = m.content().unwrap().image().cloned().unwrap();
    assert_eq!(copied.size(), (2, 1));
    #[cfg(feature = "png")]
    assert_eq!(rune_image::png_rgba8(copied.png()).unwrap().into_raw(), raw);

    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let mip_rgba = vec![200, 100, 50, 255, 10, 20, 30, 255];
    let img = cache.rgba(2, 1, mip_rgba.clone());
    img.wait().unwrap();
    let mut mip_w = ClipboardWrite::pixels(img.pixels().clone());
    let (tx2, rx2) = mpsc::channel();
    mip_w.attach_copy_reply(CopyReply { id: 3, sender: tx2, wake: Arc::new(|| {}) });
    m.handle(Request::Write(mip_w, None));
    assert!(matches!(rx2.try_recv().unwrap(), Reply::CopyImage { id: 3, result: Ok(()) }));
    let copied2 = m.content().unwrap().image().cloned().unwrap();
    assert_eq!(copied2.size(), (2, 1));
    #[cfg(feature = "png")]
    assert_eq!(rune_image::png_rgba8(copied2.png()).unwrap().into_raw(), mip_rgba);
}

/// `ClipboardImage::from_rgba` enforces zero sides, exact RGBA byte length, multiplication
/// overflow (especially on 32-bit wasm32), and the 64 MP ceiling without panicking.
#[test]
fn clipboard_image_from_rgba_enforces_contract_without_panicking() {
    assert!(ClipboardImage::from_rgba(0, 0, &[]).is_none());
    assert!(ClipboardImage::from_rgba(0, 4, &[]).is_none());
    assert!(ClipboardImage::from_rgba(4, 0, &[]).is_none());
    assert!(ClipboardImage::from_rgba(2, 2, &[0; 4]).is_none());
    assert!(ClipboardImage::from_rgba(2, 2, &[0; 20]).is_none());
    assert!(ClipboardImage::from_rgba(u32::MAX, 2, &[]).is_none());
    assert!(ClipboardImage::from_rgba(u32::MAX, u32::MAX, &[]).is_none());
    // Over 64 megapixels (8193 * 8193 > 64_000_000) is rejected before touching the slice.
    assert!(ClipboardImage::from_rgba(8193, 8193, &[]).is_none());
    // `encode_png` itself also guards against multiplication overflow without panicking.
    assert!(crate::drag_out::encode_png(u32::MAX, 2, &[]).is_none());
    assert!(crate::drag_out::encode_png(0, 1, &[]).is_none());
    // Straight-alpha sRGB round-trip is bit-exact for both opaque and partial alpha.
    let rgba = [255, 0, 0, 255, 10, 200, 30, 77, 1, 2, 3, 0];
    let img = ClipboardImage::from_rgba(3, 1, &rgba).expect("valid 3x1 RGBA");
    assert_eq!(img.size(), (3, 1));
    assert_eq!(ClipboardImage::from_png_slice(img.png()), Some(img.clone()));
    assert!(ClipboardImage::from_png_slice(b"\xFF\xD8\xFF\xE0not-png").is_none());
    assert!(ClipboardImage::from_png_slice(b"\x89PNG\r\n\x1a\n").is_none());
    assert_eq!(content::inspect_png_header(img.png()), content::PngHeader::Valid((3, 1)));
    assert_eq!(content::inspect_png_header(b"\xFF\xD8\xFF\xE0not-png"), content::PngHeader::NotPng);
    let mut bomb = Vec::from(&b"\x89PNG\r\n\x1a\n\x00\x00\x00\x0dIHDR"[..]);
    bomb.extend_from_slice(&9000u32.to_be_bytes());
    bomb.extend_from_slice(&9000u32.to_be_bytes());
    assert_eq!(content::inspect_png_header(&bomb), content::PngHeader::Oversized);
    #[cfg(feature = "png")]
    assert_eq!(rune_image::png_rgba8(img.png()).unwrap().into_raw(), rgba);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn worker_encodes_images_off_calling_thread_and_reports_missing_clipboard() {
    let cache = rune_image::ImageCache::new(Arc::new(|| {}));
    let good = cache.rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    good.wait().unwrap();

    struct ThreadRecorder {
        caller: std::thread::ThreadId,
        ran_on: Arc<Mutex<Option<std::thread::ThreadId>>>,
        rev: u64,
    }
    impl Backend for ThreadRecorder {
        fn write(&mut self, copy: &ClipboardWrite) -> Result<(), String> {
            assert!(copy.content().image().is_some(), "PNG was encoded before Backend::write");
            *self.ran_on.lock().unwrap() = Some(std::thread::current().id());
            assert_ne!(std::thread::current().id(), self.caller, "encode and write must run off the caller thread");
            self.rev += 1;
            Ok(())
        }
        fn text(&mut self) -> Option<Zeroizing<String>> { None }
        fn revision(&self) -> Option<u64> { Some(self.rev) }
        fn clear(&mut self) -> Result<(), String> { Ok(()) }
    }
    let caller = std::thread::current().id();
    let ran_on = Arc::new(Mutex::new(None));
    let ran_on_w = ran_on.clone();
    let worker = Worker::spawn(move || Some(ThreadRecorder { caller, ran_on: ran_on_w.clone(), rev: 0 }));
    let (tx_reply, rx_reply) = mpsc::channel();
    let mut w = ClipboardWrite::image(good.clone());
    w.attach_copy_reply(CopyReply { id: 9, sender: tx_reply, wake: Arc::new(|| {}) });
    worker.send_write(w, None, Some(0));
    match rx_reply.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::CopyImage { id: 9, result: Ok(()) } => {}
        _ => panic!("expected Reply::CopyImage Ok"),
    }
    assert_ne!(ran_on.lock().unwrap().unwrap(), caller);
    worker.stop();

    let no_cb = Worker::spawn(|| None::<Board>);
    let (tx_reply2, rx_reply2) = mpsc::channel();
    let mut w2 = ClipboardWrite::image(good);
    w2.attach_copy_reply(CopyReply { id: 10, sender: tx_reply2, wake: Arc::new(|| {}) });
    no_cb.send_write(w2, None, None);
    match rx_reply2.recv_timeout(Duration::from_secs(5)).unwrap() {
        Reply::CopyImage { id: 10, result: Err(CopyImageError::Failed(_)) } => {}
        _ => panic!("expected Failed when no clipboard"),
    }
    let (tx_reply3, rx_reply3) = mpsc::channel();
    let mut w3 = ClipboardWrite::new(ClipboardContent::new("offline"));
    w3.set_copy_image_id(99);
    w3.attach_copy_reply(CopyReply { id: 99, sender: tx_reply3, wake: Arc::new(|| {}) });
    no_cb.send_write(w3, None, None);
    match rx_reply3.recv_timeout(Duration::from_secs(2)).unwrap() {
        Reply::CopyImage { id: 99, result: Err(CopyImageError::Failed(_)) } => {}
        _ => panic!("expected Failed reply from no-clipboard worker"),
    }
    no_cb.stop();
}
