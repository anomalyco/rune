use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, mpsc};
use std::time::Duration;

use crate::{App, AppSpec, Env, Runtime, col, text};

#[test]
fn headless_runtimes_keep_async_system_fallbacks_disabled_and_deterministic() {
    let rt = Runtime::new(
        (),
        |_: &(), _| col().child(text("snow \u{2603} han \u{6F22}")),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.text.async_fallbacks_enabled(), "Runtime::new must stay synchronous");

    let spec = AppSpec::new("headless-fonts", (320.0, 120.0), || (), |_: &(), _| col().child(text("han \u{6F22}")));
    let headless = App::new(spec).headless_runtime((320.0, 120.0), Env::new(true, 1.0));
    assert!(!headless.text.async_fallbacks_enabled(), "App::headless_runtime must stay synchronous");
}

#[test]
fn live_runtime_async_system_fallbacks_wake_relayout_and_preserve_waker_on_replace() {
    // Use a unique uncached family name rather than Han/CJK so process-wide Linux fontconfig
    // script caches warmed by earlier tests in the same binary cannot turn Frame 0 into a
    // synchronous cache hit and skip background worker dispatch.
    let mut rt = Runtime::new(
        (),
        |_: &(), _| {
            col().child(text("probe").font(crate::tok::TextStyle {
                family: crate::tok::Family::Named("RuneUncachedAsyncWakerReplaceProbe"),
                ..crate::tok::TextStyle::new(14.0, 400.0)
            }))
        },
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    let old_wakes = Arc::new(AtomicUsize::new(0));
    let ow = old_wakes.clone();
    rt.set_live_waker(Arc::new(move || {
        ow.fetch_add(1, Ordering::SeqCst);
    }));
    rt.core_mut().enable_async_system_fallbacks();
    assert!(rt.text.async_fallbacks_enabled());

    // Replacing the live waker must keep async fallbacks enabled and switch to the new wake lane.
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    assert!(rt.text.async_fallbacks_enabled());

    // Frame 0: dispatches the uncached installed-family lookup off-thread without blocking.
    rt.frame(0.0);
    assert_eq!(old_wakes.load(Ordering::SeqCst), 0, "replaced waker must not fire");

    // Background worker finishes and wakes the live lane.
    rx.recv_timeout(Duration::from_secs(5))
        .expect("async system fallback worker must wake the live runtime");
    assert!(rt.live_pending(), "wake must mark live lane pending for host redraw");
    assert!(rt.text.async_fallbacks_ready());

    // Frame 1: picks up arrived fallback faces via follow_font_families, relayouts, and settles.
    let commits_before = rt.stats.commits;
    rt.frame(0.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.stats.commits >= commits_before);
    assert_eq!(rt.wake_deadline(), None, "settled runtime must leave no idle wake");
}

#[test]
fn ready_async_fallbacks_block_resting_settle_and_notify_replaced_waker() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _| col().child(text("probe").font(crate::tok::TextStyle { family: crate::tok::Family::Named("RuneUncachedAsyncWakeProbe"), ..crate::tok::TextStyle::new(14.0, 400.0) })),
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    rt.core_mut().enable_async_system_fallbacks();

    // Frame 0: dispatches the uncached installed-family lookup off-thread.
    rt.frame(0.0);
    rx.recv_timeout(Duration::from_secs(5))
        .expect("async system fallback worker must wake the live runtime");
    assert!(rt.text.async_fallbacks_ready());

    // Even if the live wake flag was cleared before settle, ready async fallbacks must prevent the
    // runtime from resting and prevent Presented::settle / unchanged from parking on the stale frame.
    let _ = rt.core_mut().take_live_wake();
    assert!(!rt.core().rests(), "runtime must not rest while async_fallbacks_ready is true");

    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format: wgpu::TextureFormat::Bgra8Unorm,
        width: 320,
        height: 120,
        present_mode: wgpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: wgpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    crate::window::Presented::record(&mut presented, &rt, &config, false);
    assert!(
        !presented.as_ref().unwrap().unchanged(&rt, &config, false, None),
        "resting timer frame must not treat frame as unchanged while async_fallbacks_ready is true"
    );
    let idle = crate::window::Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(!idle, "window must not settle idle while async_fallbacks_ready is true");
    assert!(!crate::window::Presented::is_valid(&presented), "window must not record a resting frame while fallbacks await");

    // Replacing the live waker while fallbacks are already ready must notify the new wake lane.
    let replaced_wakes = Arc::new(AtomicUsize::new(0));
    let rw = replaced_wakes.clone();
    rt.set_live_waker(Arc::new(move || {
        rw.fetch_add(1, Ordering::SeqCst);
    }));
    assert_eq!(replaced_wakes.load(Ordering::SeqCst), 1, "replacing waker with ready fallbacks must notify");

    // Frame 1: drains the ready fallback and settles cleanly.
    rt.frame(0.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.core().rests());
    let idle_after = crate::window::Presented::settle_core(&mut presented, rt.core(), &config, false, None, true, false);
    assert!(idle_after, "window settles cleanly once async fallbacks have been applied");
}

#[test]
fn fallback_font_arrival_for_label_preserves_settled_multiline_text_input() {
    use std::rc::Rc;

    use crate::text::{FontConfig, TextLayout, TextSystem, system_fonts_enabled};
    use crate::{Cx, El, TextEdit, TextStyle, text_input};

    if !system_fonts_enabled() {
        return;
    }

    struct State {
        label: String,
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(320.0, 420.0)
            .gap(8.0)
            .child(text(&s.label).key("label").font(TextStyle::new(14.0, 400.0)))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .w(240.0),
            )
    }

    fn editor_layout(rt: &Runtime<State>) -> Rc<crate::text::ParagraphLayout> {
        let node = rt
            .core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("editor"))
            .expect("editor node");
        match node.text_layout() {
            Some(TextLayout::Paragraphs(p)) => p.clone(),
            _ => panic!("expected TextLayout::Paragraphs on multiline text_input"),
        }
    }

    // 600 wrapping ASCII lines settle completely on Frame 0 with 0 waiting lines.
    let doc: String = (0..600)
        .map(|i| {
            format!(
                "Line {i:03}: unaffected wrapping prose inside a separate multiline editor note"
            )
        })
        .collect::<Vec<_>>()
        .join("\n");
    let ts = TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(true),
    );
    // Include PUA U+E000 in the initial label: `needs_no_font` skips any OS lookup on Frame 0
    // while shaping a `.notdef` glyph so `has_unresolved_fallback` is deterministically armed
    // even on hosts where a prewarmed synchronous CJK fallback hit fires immediately on Frame 1.
    let mut rt = Runtime::with_text(
        State { label: "A\u{E000}".to_owned(), edit: TextEdit::new(&doc) },
        view,
        (320.0, 420.0),
        Env::new(true, 1.0),
        ts,
    );
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    rt.core_mut().enable_async_system_fallbacks();

    rt.frame(0.0);
    let pl0 = editor_layout(&rt);
    assert_eq!(pl0.paragraphs.len(), 600);
    assert!(!pl0.waiting(), "600-line wrapping editor must start settled with 0 waiting lines");
    let ptrs0: Vec<usize> = pl0
        .paragraphs
        .iter()
        .map(|p| Rc::as_ptr(&p.layout).addr())
        .collect();
    let epoch0 = rt.text.text_epoch();
    let shaped_before_label = rt.text.shaped;
    drop(pl0);

    // Update only the separate label to "に" to trigger CJK fallback arrival.
    rt.update(|s, _| s.label = "に".to_owned());
    rt.frame(1.0 / 60.0);

    if rt.text.text_epoch() == epoch0 {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("async CJK fallback worker must wake the runtime");
        assert!(
            rt.text.async_fallbacks_ready(),
            "arrived CJK fallback must be ready in the inbox before Frame 2"
        );
        let shaped_before_arrival = rt.text.shaped;
        rt.frame(2.0 / 60.0);
        assert!(!rt.text.async_fallbacks_ready());
        assert!(
            rt.text.text_epoch() > epoch0,
            "CJK fallback arrival must advance text_epoch"
        );
        let arrival_shapes = rt.text.shaped - shaped_before_arrival;
        assert_eq!(
            arrival_shapes, 1,
            "fallback arrival frame must shape only the 1 label and 0 editor paragraphs"
        );
    } else {
        // Prewarmed synchronous cache hit armed by Frame 0's unresolved glyph: run a follow-up
        // frame so any `text_epoch_behind` relayout completes and verify only the label shaped.
        rt.frame(2.0 / 60.0);
        assert!(
            rt.text.shaped - shaped_before_label <= 2,
            "sync fallback arrival must not rebuild the 600-line editor; shaped {}",
            rt.text.shaped - shaped_before_label
        );
    }
    assert!(
        rt.text.text_epoch() > epoch0,
        "fallback arrival must have advanced text_epoch (no vacuous pass)"
    );

    let pl1 = editor_layout(&rt);
    assert_eq!(pl1.paragraphs.len(), 600);
    assert!(!pl1.waiting(), "editor must remain settled with 0 waiting lines after arrival");
    let ptrs1: Vec<usize> = pl1
        .paragraphs
        .iter()
        .map(|p| Rc::as_ptr(&p.layout).addr())
        .collect();
    assert_eq!(
        ptrs1, ptrs0,
        "every paragraph in the unchanged multiline editor must keep identical Rc<Layout> pointer"
    );
}
