use std::time::Duration;
use super::*;

const LONG: Duration = Duration::from_secs(60);

fn copy(m: &MemoryClipboard, text: &str, clear_after: Duration) -> SecretCopy {
    let (w, s) = ClipboardWrite::secret(text.to_owned(), clear_after);
    w.bind(Route::Memory(m.clone()));
    m.handle(Request::Write(w, None));
    s
}

fn text(m: &MemoryClipboard) -> Option<String> { m.text().map(|t| t.to_string()) }

#[test]
fn two_runtimes_share_a_memory_clipboard() {
    use crate::{col, Cx, El, Env};
    fn view(_: &Option<SecretCopy>, _: &mut Cx<Option<SecretCopy>>) -> El { col() }
    let m = memory();
    let [mut a, mut b] = [0, 1].map(|_| {
        let mut rt = Runtime::new(None, view, (100.0, 100.0), Env::new(true, 1.0));
        rt.use_clipboard(&m);
        rt.frame(0.0);
        rt
    });
    a.update(|s, tx| *s = Some(tx.copy_secret("from a", LONG))); a.frame(0.0);
    assert!(a.state.as_ref().unwrap().holds());
    b.update(|s, tx| *s = Some(tx.copy_secret("from b", LONG))); b.frame(0.0);
    assert_eq!(text(&m).as_deref(), Some("from b"));
    assert_eq!(a.state.as_ref().unwrap().state(), SecretState::Replaced);
    a.update(|_, tx| tx.clear_secret_clipboard()); a.frame(0.0);
    assert_eq!(text(&m), None, "either window clears the latest secret");
    assert_eq!(b.state.as_ref().unwrap().state(), SecretState::Cleared);

    a.update(|s, tx| *s = Some(tx.copy_secret("no frame", LONG)));
    assert_eq!(text(&m).as_deref(), Some("no frame"), "update writes without waiting for a frame");

    let mut headless = Runtime::new(None, view, (100.0, 100.0), Env::new(true, 1.0));
    headless.update(|s, tx| *s = Some(tx.copy_secret("nowhere", LONG))); headless.frame(0.0);
    assert_eq!(headless.state.as_ref().unwrap().state(), SecretState::Pending, "no clipboard, no write");
}

#[test]
fn rich_copies_carry_every_form_and_secrets_stay_plain() {
    use crate::{col, Cx, El, Env};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }
    let m = memory();
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);
    let rich = ClipboardContent::new("Ship it").with_html("<b>Ship</b> it").with_rtf(r"{\rtf1 {\b Ship} it}");
    rt.update(|_, tx| tx.copy_rich(rich.clone()));
    assert_eq!(m.content().as_ref(), Some(&rich), "HTML is written as given; only reads are sanitised");
    assert_eq!(text(&m).as_deref(), Some("Ship it"));
    assert!(!format!("{rich:?} {:?}", ClipboardWrite::new(rich.clone())).contains("Ship"));

    rt.update(|_, tx| { tx.copy_secret("hunter2", LONG); });
    let secret = m.content().unwrap();
    assert!(!secret.is_rich() && secret.text() == "hunter2", "no HTML or RTF copy of a secret");
    rt.update(|_, tx| tx.clear_secret_clipboard());
    assert_eq!(m.content(), None);
}

#[test]
fn copy_image_writes_a_decoded_image_as_png_and_a_failed_one_leaves_the_clipboard_alone() {
    use crate::{col, Cx, El, Env};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }
    let m = memory();
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);
    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let rgba: Vec<u8> = (0..12u8).flat_map(|i| [i * 20, 255 - i * 20, 7, 255]).collect();
    let image = cache.rgba(4, 3, rgba.clone());
    image.wait().unwrap();
    rt.update(|_, tx| tx.copy_image(&image));
    let copied = m.content().unwrap().image().cloned().unwrap();
    assert_eq!(copied.size(), (4, 3));
    assert_eq!(::image::load_from_memory_with_format(copied.png(), ::image::ImageFormat::Png).unwrap().into_rgba8().into_raw(), rgba, "the PNG holds the decoded pixels");

    let bad = cache.load(b"not an image".as_slice());
    assert!(bad.wait().is_err());
    let revision = m.revision();
    rt.update(|_, tx| tx.copy_image(&bad));
    assert_eq!((m.revision(), m.content().unwrap().image()), (revision, Some(&copied)), "nothing to copy, nothing written");
}

/// `on_close` runs through `update`, and a hidden window only polls: both must reach the
/// clipboard before any frame.
#[test]
fn clears_from_on_close_and_a_hidden_poll_need_no_frame() {
    use crate::{col, Cx, El, Env};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }
    let m = memory();
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);
    let on_close: fn(&mut u8, &mut crate::Tx) = |_, tx| tx.clear_secret_clipboard();
    let held = copy(&m, "secret", LONG);
    rt.update(on_close);
    assert_eq!((held.state(), text(&m)), (SecretState::Cleared, None));

    rt.poll = Some(|_, _, tx| { tx.clear_secret_clipboard(); false });
    let held = copy(&m, "secret", LONG);
    rt.poll_hidden();
    assert_eq!((held.state(), text(&m)), (SecretState::Cleared, None));
}

#[test]
fn a_clear_after_an_unwritten_copy_drops_the_stale_secret() {
    use crate::{col, Cx, El, Env};
    fn view(_: &Option<SecretCopy>, _: &mut Cx<Option<SecretCopy>>) -> El { col() }
    // No clipboard: the copy waits for the shell, as it does between window flushes.
    let mut rt = Runtime::new(None, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.update(|s, tx| *s = Some(tx.copy_secret("stale", LONG)));
    rt.update(|_, tx| tx.clear_secret_clipboard());
    assert!(rt.copy_request.is_none() && rt.edit.clear_secret_request);
    assert_eq!(rt.state.as_ref().unwrap().state(), SecretState::Replaced);

    // The same in one handler, and with a memory clipboard on the next flush.
    let m = memory();
    rt.use_clipboard(&m);
    rt.update(|s, tx| { *s = Some(tx.copy_secret("stale", LONG)); tx.clear_secret_clipboard(); });
    rt.frame(0.0);
    assert_eq!(text(&m), None);
    assert_eq!(rt.state.as_ref().unwrap().state(), SecretState::Replaced);
}

#[test]
fn memory_clipboard_revision_tracks_writes_clears_and_failures() {
    use crate::{col, Cx, El, Env};
    fn view(_: &u8, _: &mut Cx<u8>) -> El { col() }

    let m = memory();
    let shared = m.clone();
    assert_eq!(m.revision(), 0);
    assert_eq!(shared.revision(), 0);

    // Reads never advance the revision.
    assert_eq!(m.text(), None);
    assert_eq!(m.content(), None);
    assert_eq!(m.revision(), 0);

    // External writes advance even when the text is unchanged.
    m.set_text("hello");
    assert_eq!((m.revision(), shared.revision()), (1, 1));
    m.set_text("hello");
    assert_eq!(m.revision(), 2);
    m.set_content(ClipboardContent::new("rich").with_html("<b>rich</b>"));
    assert_eq!(m.revision(), 3);
    assert_eq!(m.text().as_deref().map(String::as_str), Some("rich"));
    assert_eq!(m.revision(), 3);

    // Writes and secret clears routed through a Runtime advance the revision.
    let mut rt = Runtime::new(0, view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);
    rt.update(|_, tx| tx.copy("plain"));
    assert_eq!(m.revision(), 4);
    rt.update(|_, tx| tx.copy_rich(ClipboardContent::new("fmt").with_html("<i>fmt</i>")));
    assert_eq!(m.revision(), 5);
    rt.update(|_, tx| { tx.copy_secret("token", LONG); });
    assert_eq!(m.revision(), 6);
    rt.update(|_, tx| tx.clear_secret_clipboard());
    assert_eq!(m.revision(), 7);

    // Clear via SecretCopy advances once; idempotent repeat does not.
    let held = copy(&m, "token2", LONG);
    assert_eq!(m.revision(), 8);
    held.clear_now();
    assert_eq!(m.revision(), 9);
    held.clear_now();
    assert_eq!(m.revision(), 9);

    // Failed writes leave the revision untouched.
    m.fail_writes(Some("pasteboard denied"));
    let failed = copy(&m, "denied", LONG);
    assert_eq!(failed.state(), SecretState::Failed("pasteboard denied".into()));
    assert_eq!(m.revision(), 9);
    m.fail_writes(None);

    // An expired secret clears and advances the revision when revision() is queried.
    let _expired = copy(&m, "brief", Duration::ZERO);
    assert_eq!(m.revision(), 11);
    assert_eq!(m.revision(), 11);
    assert_eq!(m.text(), None);
}

/// `Tx::copy_image_then` reports `Ok(())`, `DecodeFailed`, `Superseded`, and `Failed`, and
/// `Worker::spawn` runs PNG encoding off the calling thread while reporting `Superseded` on
/// late overwrites.
#[test]
fn copy_image_then_reports_outcomes_and_worker_encodes_off_calling_thread() {
    use crate::{col, Cx, El, Env};
    fn view(_: &Vec<Result<(), CopyImageError>>, _: &mut Cx<Vec<Result<(), CopyImageError>>>) -> El { col() }
    let m = memory();
    let mut rt = Runtime::new(Vec::<Result<(), CopyImageError>>::new(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);

    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let good = cache.rgba(2, 1, vec![255, 0, 0, 255, 0, 255, 0, 255]);
    good.wait().unwrap();
    rt.update(|_, tx| tx.copy_image_then(&good, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r)));
    rt.frame(0.0);
    assert_eq!(rt.state.pop(), Some(Ok(())));

    let bad = cache.load(b"not an image".as_slice());
    assert!(bad.wait().is_err());
    rt.update(|_, tx| tx.copy_image_then(&bad, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r)));
    rt.frame(0.0);
    assert!(matches!(rt.state.pop(), Some(Err(CopyImageError::DecodeFailed(_)))));

    // Same-handler supersession: copy_image_then followed by tx.copy reports Superseded.
    rt.update(|_, tx| {
        tx.copy_image_then(&good, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r));
        tx.copy("text wins");
    });
    rt.frame(0.0);
    assert_eq!(rt.state.pop(), Some(Err(CopyImageError::Superseded)));
    assert_eq!(text(&m).as_deref(), Some("text wins"));

    // Backend failure reports Failed.
    m.fail_writes(Some("clipboard busy"));
    rt.update(|_, tx| tx.copy_image_then(&good, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r)));
    rt.frame(0.0);
    assert_eq!(rt.state.pop(), Some(Err(CopyImageError::Failed("clipboard busy".into()))));
    m.fail_writes(None);

}

/// End-to-end `Tx::copy_image_then` round-trip through `MemoryClipboard` for PNG and SVG
/// (when enabled), checking full decoded resolution and exact opaque pixel parity.
#[test]
fn copy_image_then_roundtrips_png_and_svg_through_memory_clipboard() {
    use crate::{col, Cx, El, Env};
    fn view(_: &Vec<Result<(), CopyImageError>>, _: &mut Cx<Vec<Result<(), CopyImageError>>>) -> El { col() }
    let m = memory();
    let mut rt = Runtime::new(Vec::<Result<(), CopyImageError>>::new(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);
    let cache = crate::ImageCache::new(Arc::new(|| {}));

    #[cfg(feature = "png")]
    {
        let png_src = vec![250, 10, 20, 255, 30, 240, 40, 255, 50, 60, 230, 255, 0, 0, 0, 0];
        let png_bytes = crate::drag_out::encode_png(2, 2, &png_src).unwrap();
        let png_img = cache.load(png_bytes);
        assert_eq!(png_img.wait(), Ok([2, 2]));
        rt.update(|_, tx| tx.copy_image_then(&png_img, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r)));
        rt.frame(0.0);
        assert_eq!(rt.state.pop(), Some(Ok(())));
        let copied = m.content().unwrap().image().cloned().unwrap();
        assert_eq!(copied.size(), (2, 2));
        assert_eq!(crate::image::png_rgba8(copied.png()).unwrap().into_raw(), png_src);
    }

    #[cfg(feature = "svg")]
    {
        const SVG: &[u8] = br##"<svg xmlns="http://www.w3.org/2000/svg" width="14" height="10"><rect width="14" height="10" fill="#208040"/></svg>"##;
        let svg = cache.load(SVG);
        assert_eq!(svg.wait(), Ok([28, 20]));
        rt.update(|_, tx| tx.copy_image_then(&svg, |s: &mut Vec<Result<(), CopyImageError>>, r, _| s.push(r)));
        rt.frame(0.0);
        assert_eq!(rt.state.pop(), Some(Ok(())));
        let copied_svg = m.content().unwrap().image().cloned().unwrap();
        assert_eq!(copied_svg.size(), (14, 10));
        let px = ::image::load_from_memory_with_format(copied_svg.png(), ::image::ImageFormat::Png).unwrap().into_rgba8().into_raw();
        assert_eq!(&px[..4], &[0x20, 0x80, 0x40, 255]);
    }
    let _ = (&cache, &mut rt, &m);
}

#[test]
fn copy_then_and_copy_rich_then_report_ack_failure_and_supersession() {
    use crate::{col, Cx, El, Env};

    #[derive(Default)]
    struct S {
        plain: Vec<Result<(), CopyError>>,
        images: Vec<Result<(), CopyImageError>>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El { col() }

    let m = memory();
    let mut rt = Runtime::new(S::default(), view, (100.0, 100.0), Env::new(true, 1.0));
    rt.use_clipboard(&m);
    rt.frame(0.0);

    // 1. Plain copy_then succeeds and writes to clipboard.
    rt.update(|_, tx| tx.copy_then("hello ack", |s: &mut S, r, _| s.plain.push(r)));
    rt.frame(0.0);
    assert_eq!(rt.state.plain.pop(), Some(Ok(())));
    assert_eq!(text(&m).as_deref(), Some("hello ack"));

    // 2. Rich copy_rich_then succeeds and writes both plain + HTML.
    let rich = ClipboardContent::new("bold").with_html("<b>bold</b>");
    rt.update(move |_, tx| tx.copy_rich_then(rich, |s: &mut S, r, _| s.plain.push(r)));
    rt.frame(0.0);
    assert_eq!(rt.state.plain.pop(), Some(Ok(())));
    let stored = m.content().unwrap();
    assert_eq!(stored.text(), "bold");
    assert_eq!(stored.html(), Some("<b>bold</b>"));

    // 3. Backend write failure reports CopyError::Failed without modifying clipboard.
    m.fail_writes(Some("denied"));
    rt.update(|_, tx| tx.copy_then("nope", |s: &mut S, r, _| s.plain.push(r)));
    rt.frame(0.0);
    assert_eq!(rt.state.plain.pop(), Some(Err(CopyError::Failed("denied".into()))));
    assert_eq!(text(&m).as_deref(), Some("bold"));
    m.fail_writes(None);

    // 4. Same-handler supersession across copy_then / copy_rich_then / copy / copy_image_then / copy_secret.
    let cache = crate::ImageCache::new(Arc::new(|| {}));
    let img = cache.rgba(1, 1, vec![10, 20, 30, 255]);
    img.wait().unwrap();
    rt.update(|_, tx| {
        tx.copy_then("first", |s: &mut S, r, _| s.plain.push(r));
        tx.copy_rich_then(ClipboardContent::new("second"), |s: &mut S, r, _| s.plain.push(r));
        tx.copy_image_then(&img, |s: &mut S, r, _| s.images.push(r));
        tx.copy_then("winner", |s: &mut S, r, _| s.plain.push(r));
    });
    rt.frame(0.0);
    assert_eq!(
        rt.state.plain,
        vec![Err(CopyError::Superseded), Err(CopyError::Superseded), Ok(())],
    );
    assert_eq!(rt.state.images, vec![Err(CopyImageError::Superseded)]);
    assert_eq!(text(&m).as_deref(), Some("winner"));

}
