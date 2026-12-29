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

    let config = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8Unorm,
        width: 320,
        height: 120,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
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

    use crate::text::{FontConfig, TextSystem, system_fonts_enabled};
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
    // Frame 0 bounds unpainted multiline inputs to the visible viewport band; step until
    // off-screen waiting paragraphs finish shaping before triggering fallback arrival.
    for _ in 0..8 {
        if !paragraph_layout_of(&rt, "editor").waiting() {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    let pl0 = paragraph_layout_of(&rt, "editor");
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
        let (rebuilds_before, relayouts_before) = (rt.stats.rebuilds, rt.stats.relayouts);
        rt.frame(2.0 / 60.0);
        assert!(!rt.text.async_fallbacks_ready());
        assert_eq!(
            rt.stats.rebuilds, rebuilds_before,
            "async fallback arrival must not run a full view rebuild"
        );
        assert_eq!(
            rt.stats.relayouts,
            relayouts_before + 1,
            "async fallback arrival must commit via Relayout"
        );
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

    let pl1 = paragraph_layout_of(&rt, "editor");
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

fn paragraph_layout_of<S>(rt: &Runtime<S>, key: &str) -> std::rc::Rc<crate::text::ParagraphLayout> {
    let node = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node `{key}`"));
    match node.text_layout() {
        Some(crate::text::TextLayout::Paragraphs(p)) => p.clone(),
        _ => panic!("expected TextLayout::Paragraphs on `{key}`"),
    }
}

#[test]
fn async_fallback_arrival_during_ime_preedit_relayouts_without_rebuilding_view() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::text::{FontConfig, TextSystem, system_fonts_enabled};
    use crate::{Cx, El, Ime, TextEdit, TextStyle, text_input};

    if !system_fonts_enabled() {
        return;
    }

    struct State {
        edit: TextEdit,
        views: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(320.0, 420.0)
            .gap(8.0)
            // Seed PUA U+E000 so Frame 0 shapes a `.notdef` glyph (without triggering an OS
            // lookup) and deterministically arms `has_unresolved_fallback` even when a sibling
            // test already warmed the process-wide CJK cache.
            .child(text("A\u{E000}").key("arm").font(TextStyle::new(14.0, 400.0)))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("editor")
                    .w(240.0)
                    .on_edit(|s: &mut State| &mut s.edit),
            )
    }

    let doc: String = (0..32)
        .map(|i| {
            format!("Paragraph {i:02}: unaffected wrapping prose in a composing multiline editor")
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut edit = TextEdit::new(&doc);
    edit.focused = true;
    edit.set_caret(0);
    let ts = TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(true),
    );
    let mut rt = Runtime::with_text(
        State { edit, views: Cell::new(0) },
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

    // Frame 0: settle the document, then open ASCII preedit so composition is active.
    rt.frame(0.0);
    rt.ime(Ime::Preedit("n".into(), Some((0, 1)), Vec::new()));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.edit.preedit().map(|(p, _)| p), Some("n"));

    let pl_ascii = paragraph_layout_of(&rt, "editor");
    assert_eq!(pl_ascii.paragraphs.len(), 32);
    assert!(!pl_ascii.waiting(), "32-paragraph editor must stay settled");
    let p0_ascii = pl_ascii.paragraphs[0].layout.clone();
    let unaffected_before: Vec<usize> = pl_ascii.paragraphs[1..]
        .iter()
        .map(|p| Rc::as_ptr(&p.layout).addr())
        .collect();
    let epoch_before = rt.text.text_epoch();
    drop(pl_ascii);

    // Transition preedit to CJK ("に") to trigger CJK fallback during active composition.
    rt.ime(Ime::Preedit("に".into(), Some((0, "に".len())), Vec::new()));
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.edit.preedit().map(|(p, _)| p), Some("に"));

    if rt.text.text_epoch() == epoch_before {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("async CJK fallback worker must wake the runtime");
        assert!(
            rt.text.async_fallbacks_ready(),
            "arrived CJK fallback must be ready in the inbox before the arrival frame"
        );
        let pl_pending = paragraph_layout_of(&rt, "editor");
        let p0_pending = pl_pending.paragraphs[0].layout.clone();
        let unaffected_pending: Vec<usize> = pl_pending.paragraphs[1..]
            .iter()
            .map(|p| Rc::as_ptr(&p.layout).addr())
            .collect();
        assert_eq!(
            unaffected_pending, unaffected_before,
            "entering CJK preedit must preserve unaffected paragraph Rc<Layout> pointers"
        );
        drop(pl_pending);

        let views_before = rt.state.views.get();
        let (rebuilds_before, relayouts_before) = (rt.stats.rebuilds, rt.stats.relayouts);
        rt.frame(3.0 / 60.0);
        assert!(!rt.text.async_fallbacks_ready());
        assert_eq!(
            rt.state.views.get(),
            views_before,
            "async fallback arrival during IME preedit must call view() 0 times"
        );
        assert_eq!(
            rt.stats.rebuilds, rebuilds_before,
            "async fallback arrival during IME preedit must not rebuild"
        );
        assert_eq!(
            rt.stats.relayouts,
            relayouts_before + 1,
            "async fallback arrival during IME preedit must commit via Relayout"
        );
        assert!(
            rt.text.text_epoch() > epoch_before,
            "async fallback arrival must advance text_epoch"
        );
        let pl_after = paragraph_layout_of(&rt, "editor");
        assert_ne!(
            Rc::as_ptr(&pl_after.paragraphs[0].layout).addr(),
            Rc::as_ptr(&p0_pending).addr(),
            "composing paragraph must re-shape once the CJK fallback arrives"
        );
        let unaffected_after: Vec<usize> = pl_after.paragraphs[1..]
            .iter()
            .map(|p| Rc::as_ptr(&p.layout).addr())
            .collect();
        assert_eq!(
            unaffected_after, unaffected_pending,
            "unaffected paragraphs must keep identical Rc<Layout> pointers on arrival"
        );
        drop(p0_pending);
    } else {
        // Prewarmed synchronous cache hit: draining a follow-up frame with no input must not
        // re-run view(), while paragraph 0 updates and unaffected paragraphs keep their Rcs.
        let views_before = rt.state.views.get();
        let rebuilds_before = rt.stats.rebuilds;
        rt.frame(3.0 / 60.0);
        assert_eq!(
            rt.state.views.get(),
            views_before,
            "follow-up frame with no input must call view() 0 times"
        );
        assert_eq!(rt.stats.rebuilds, rebuilds_before);
        let pl_after = paragraph_layout_of(&rt, "editor");
        assert_ne!(
            Rc::as_ptr(&pl_after.paragraphs[0].layout).addr(),
            Rc::as_ptr(&p0_ascii).addr(),
            "composing paragraph layout must update for CJK preedit"
        );
        let unaffected_after: Vec<usize> = pl_after.paragraphs[1..]
            .iter()
            .map(|p| Rc::as_ptr(&p.layout).addr())
            .collect();
        assert_eq!(
            unaffected_after, unaffected_before,
            "unaffected paragraphs must keep identical Rc<Layout> pointers"
        );
    }
    assert!(
        rt.text.text_epoch() > epoch_before,
        "CJK fallback arrival must advance text_epoch"
    );
    assert_eq!(rt.state.edit.preedit().map(|(p, _)| p), Some("に"));
    drop(p0_ascii);
}

#[test]
fn update_before_async_fallback_arrival_still_rebuilds_view() {
    use std::cell::Cell;

    use crate::text::{FontConfig, TextSystem, system_fonts_enabled};
    use crate::{Cx, El, TextStyle};

    if !system_fonts_enabled() {
        return;
    }

    struct State {
        label: String,
        tick: usize,
        views: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(320.0, 120.0)
            .child(text(format!("{} #{}", s.label, s.tick)).font(TextStyle::new(14.0, 400.0)))
    }

    let ts = TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(true),
    );
    let mut rt = Runtime::with_text(
        State { label: "A\u{E000}".to_owned(), tick: 0, views: Cell::new(0) },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
        ts,
    );
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    rt.core_mut().enable_async_system_fallbacks();

    rt.frame(0.0);
    let epoch0 = rt.text.text_epoch();
    rt.update(|s, _| s.label = "に".to_owned());
    rt.frame(1.0 / 60.0);

    if rt.text.text_epoch() == epoch0 {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("async CJK fallback worker must wake the runtime");
        assert!(rt.text.async_fallbacks_ready());
    }

    // State update right before the arrival frame must preserve `commit.dirty` and run `view()`.
    let views_before = rt.state.views.get();
    let rebuilds_before = rt.stats.rebuilds;
    rt.update(|s, _| s.tick += 1);
    rt.frame(2.0 / 60.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.text.text_epoch() > epoch0);
    assert_eq!(
        rt.state.views.get(),
        views_before + 1,
        "rt.update before fallback arrival must still run view()"
    );
    assert_eq!(
        rt.stats.rebuilds,
        rebuilds_before + 1,
        "rt.update before fallback arrival must increment rebuilds by 1"
    );
}

#[test]
fn explicit_set_font_families_still_rebuilds_view() {
    use std::cell::Cell;

    use crate::{Cx, El, TextStyle};

    struct State {
        views: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(320.0, 120.0)
            .child(text("Explicit font family update").font(TextStyle::new(14.0, 400.0)))
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0) },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.stats.rebuilds, 1);

    // Explicit `set_font_families` (`chosen == true`) must set `commit.dirty` and run `view()`.
    let (orig_sans, orig_mono) = {
        let (s, m) = rt.font_families();
        (s.to_owned(), m.to_owned())
    };
    let next_sans = if orig_sans == "monospace" { "sans-serif" } else { "monospace" };
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    rt.set_font_families(next_sans, &orig_mono);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.get(),
        views0 + 1,
        "set_font_families must run view()"
    );
    assert_eq!(
        rt.stats.rebuilds,
        rebuilds0 + 1,
        "set_font_families must count as a Rebuild"
    );

    // Restore original thread-local families so subsequent tests on this thread stay clean.
    rt.set_font_families(&orig_sans, &orig_mono);
    rt.frame(2.0 / 60.0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
#[ignore = "invoked in a fresh child process by explicit_add_font_still_rebuilds_view"]
fn explicit_add_font_still_rebuilds_view_child() {
    use std::cell::Cell;

    use crate::{Cx, El, TextStyle};

    struct State {
        views: Cell<usize>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col()
            .size(320.0, 120.0)
            .child(text("Explicit add_font update").font(TextStyle::new(14.0, 400.0)))
    }

    let mut rt = Runtime::new(
        State { views: Cell::new(0) },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.stats.rebuilds, 1);

    // Explicit `add_font` (`faces == true`) mutates the process-wide font registry, so this runs
    // in a dedicated child process to avoid causing unexpected rebuilds in parallel tests.
    const INTER_MEDIUM: &[u8] = include_bytes!("../../assets/Inter-Medium.ttf");
    let views0 = rt.state.views.get();
    let rebuilds0 = rt.stats.rebuilds;
    let added = rt.add_font(INTER_MEDIUM.to_vec());
    assert!(!added.is_empty(), "Inter-Medium.ttf must register at least one family");
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.views.get(),
        views0 + 1,
        "add_font must run view()"
    );
    assert_eq!(
        rt.stats.rebuilds,
        rebuilds0 + 1,
        "add_font must count as a Rebuild"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn explicit_add_font_still_rebuilds_view() {
    let exe = std::env::current_exe().expect("test binary path");
    let out = std::process::Command::new(exe)
        .args([
            "--exact",
            "runtime::font_families::tests::explicit_add_font_still_rebuilds_view_child",
            "--ignored",
            "--nocapture",
        ])
        .output()
        .expect("spawn isolated add_font guard");
    assert!(
        out.status.success(),
        "isolated add_font guard failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr),
    );
}

#[test]
fn async_fallback_arrival_reruns_view_in_pass_two_when_layout_size_changes() {
    use std::cell::Cell;

    use crate::text::{FontConfig, TextSystem, system_fonts_enabled};
    use crate::{Cx, El, TextStyle, row};

    struct State {
        label: String,
        views: Cell<usize>,
        seen_size: Cell<Option<[f32; 2]>>,
    }

    fn view(s: &State, cx: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        s.seen_size.set(cx.layout_size("target"));
        row()
            .size(480.0, 120.0)
            .child(text(&s.label).key("target").font(TextStyle::new(14.0, 400.0)))
    }

    fn target_size(rt: &Runtime<State>) -> [f32; 2] {
        let i = rt.core().tree.find_slot(|n| n.key.as_deref() == Some("target")).expect("target node");
        let t = rt.core().node_target(i);
        [t[2], t[3]]
    }

    // 1. Deterministic bundled-font Pass 2 guard (zero host-font dependency, runs on every OS):
    //    switch from bundled `Inter` to bundled `IBM Plex Mono` on 32 `'i'` glyphs (guaranteed
    //    large width expansion) while leaving `commit.dirty == false` so `follow_font_families`
    //    schedules a relayout-only commit (`text_epoch_behind`). Pass 1 runs `Relayout`, sees the
    //    widened `target` box, and `settle_layout_reads` re-runs `view()` in Pass 2.
    const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
    let deterministic_ts = TextSystem::with_config(
        FontConfig::new()
            .fonts(&[INTER, PLEX])
            .families("Inter", "IBM Plex Mono")
            .system_fonts(false),
    );
    let mut det = Runtime::with_text(
        State {
            label: "i".repeat(32),
            views: Cell::new(0),
            seen_size: Cell::new(None),
        },
        view,
        (480.0, 120.0),
        Env::new(true, 1.0),
        deterministic_ts,
    );
    det.frame(0.0);
    let det_before = det
        .state
        .seen_size
        .get()
        .expect("layout_size must settle on Frame 0");
    assert!(det.core_mut().text.set_families("IBM Plex Mono", "Inter"));
    { let core = det.core_mut(); core.commit.clear_memo(&mut core.tree, &mut core.scene); }
    det.core_mut().commit.layout.mark_all_dirty();
    assert!(
        !det.core().commit.dirty,
        "relayout-only epoch advance must leave commit.dirty false"
    );
    let det_views_before = det.state.views.get();
    let det_rebuilds_before = det.stats.rebuilds;

    det.frame(1.0 / 60.0);
    let det_after = target_size(&det);
    assert!(
        (det_after[0] - det_before[0]).abs() > 10.0,
        "bundled Inter -> IBM Plex Mono on 32 'i' glyphs must widen label box: {det_before:?} -> {det_after:?}"
    );
    assert_eq!(
        det.state.views.get(),
        det_views_before + 1,
        "changed Cx::layout_size during relayout-only font epoch commit must re-run view() in Pass 2"
    );
    assert_eq!(
        det.stats.rebuilds,
        det_rebuilds_before + 1,
        "Pass 2 layout-read settle must commit as Rebuild"
    );
    assert_eq!(det.state.seen_size.get(), Some(det_after));

    // 2. Live async system-fallback arrival path: when host system fonts are enabled and an
    //    async fallback arrives for `"に".repeat(20)`, verify `follow_font_families` drains the
    //    inbox cleanly and re-runs `view()` in Pass 2 whenever the host fallback alters the box
    //    (or stays cleanly on Relayout / no-op if the host lacks CJK or has identical metrics).
    if !system_fonts_enabled() {
        return;
    }
    let async_ts = TextSystem::with_config(
        FontConfig::new()
            .families("Inter", "ui-monospace")
            .system_fonts(true),
    );
    let mut rt = Runtime::with_text(
        State {
            label: "A\u{E000}".to_owned(),
            views: Cell::new(0),
            seen_size: Cell::new(None),
        },
        view,
        (480.0, 120.0),
        Env::new(true, 1.0),
        async_ts,
    );
    let (tx, rx) = mpsc::channel();
    rt.set_live_waker(Arc::new(move || {
        tx.send(()).ok();
    }));
    rt.core_mut().enable_async_system_fallbacks();

    rt.frame(0.0);
    let epoch0 = rt.text.text_epoch();
    rt.update(|s, _| s.label = "に".repeat(20));
    rt.frame(1.0 / 60.0);

    if rt.text.text_epoch() == epoch0 {
        rx.recv_timeout(Duration::from_secs(5))
            .expect("async CJK fallback worker must wake the runtime");
        assert!(rt.text.async_fallbacks_ready());
        let size_before = rt
            .state
            .seen_size
            .get()
            .expect("layout_size must settle on Frame 1");
        let views_before = rt.state.views.get();
        let rebuilds_before = rt.stats.rebuilds;

        rt.frame(2.0 / 60.0);
        assert!(!rt.text.async_fallbacks_ready());
        let size_after = target_size(&rt);
        let box_moved = (size_after[0] - size_before[0]).abs() > 0.5
            || (size_after[1] - size_before[1]).abs() > 0.5;
        if box_moved {
            assert_eq!(
                rt.state.views.get(),
                views_before + 1,
                "changed Cx::layout_size during async fallback Relayout must re-run view() in Pass 2"
            );
            assert_eq!(
                rt.stats.rebuilds,
                rebuilds_before + 1,
                "Pass 2 layout-read settle must commit as Rebuild"
            );
            assert_eq!(rt.state.seen_size.get(), Some(size_after));
        } else {
            assert_eq!(
                rt.state.views.get(),
                views_before,
                "unchanged Cx::layout_size during async fallback arrival must not rebuild view()"
            );
            assert_eq!(rt.stats.rebuilds, rebuilds_before);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn view_measured_unresolved_fallback_rebuilds_once_and_preserves_layout_only_relayout() {
    use std::cell::Cell;
    use std::path::PathBuf;

    use crate::text::{FontBlob, FontConfig, TextSystem, advance, system_fonts_enabled};
    use crate::tok::{Family, TextStyle};
    use crate::{Cx, El, el, memo};

    if !system_fonts_enabled() {
        return;
    }

    const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
    const INTER_MEDIUM: &[u8] = include_bytes!("../../assets/Inter-Medium.ttf");
    const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
    const FAMILY: &str = "RuneAsyncViewMeasureRebuildProbe";

    struct State {
        measure_in_view: bool,
        label: String,
        tick: u32,
        views: Cell<usize>,
        memo_builds: Cell<usize>,
        measured_w: Cell<f32>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let probe_style = TextStyle { family: Family::Named(FAMILY), ..TextStyle::new(14.0, 400.0) };
        let measured = memo("view-measured-box", 0u64, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            if s.measure_in_view {
                s.measured_w.set(advance("iiiiiiii", probe_style));
            }
            el().key("box").size(s.measured_w.get().max(1.0), 16.0)
        });
        col()
            .size(320.0, 120.0)
            .child(measured)
            .child(text(format!("{} {}", s.label, s.tick)).key("lbl").font(TextStyle::new(14.0, 400.0)))
    }

    let ts = TextSystem::with_config(
        FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(true),
    );
    let mut rt = Runtime::with_text(
        State {
            measure_in_view: true,
            label: "ok".to_owned(),
            tick: 0,
            views: Cell::new(0),
            memo_builds: Cell::new(0),
            measured_w: Cell::new(0.0),
        },
        view,
        (320.0, 120.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.set_live_waker(Arc::new(|| {}));
    rt.core_mut().enable_async_system_fallbacks();
    rt.text.set_defer_async_fallbacks_for_test(true);

    // Frame 0: view() measures while FAMILY is held pending in flight.
    rt.frame(0.0);
    let w_before = rt.state.measured_w.get();
    assert!(w_before > 0.0);
    assert_eq!(rt.state.memo_builds.get(), 1);

    // Frame 1: intermediate memo-hit frame while FAMILY is still pending must keep the latch.
    rt.update(|s, _| s.tick = 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.memo_builds.get(), 1, "memoized probe must hit before fallback arrives");

    // Frame 2: fallback arrival with zero user input must rebuild view() once and invalidate memo.
    let (views_before, rebuilds_before, epoch_before) =
        (rt.state.views.get(), rt.stats.rebuilds, rt.text.text_epoch());
    rt.text.push_installed_family_for_test(
        FAMILY.to_owned(),
        vec![(PathBuf::from("rune-async-view-measure-probe.ttf"), FontBlob::from_static(PLEX))],
    );
    assert!(rt.text.async_fallbacks_ready());
    rt.frame(2.0 / 60.0);
    assert!(!rt.text.async_fallbacks_ready());
    assert!(rt.text.text_epoch() > epoch_before);
    assert_eq!(rt.state.views.get(), views_before + 1, "arrival must rebuild view() once");
    assert_eq!(rt.stats.rebuilds, rebuilds_before + 1);
    assert_eq!(rt.state.memo_builds.get(), 2, "arrival must clear memoized view-measured subtree");
    assert!(
        rt.state.measured_w.get() > w_before + 10.0,
        "view measurement must widen after IBM Plex Mono arrives: {} -> {}",
        w_before,
        rt.state.measured_w.get(),
    );

    // Frame 3-4: once resolved, a later layout-only unresolved fallback must keep relayout-only.
    rt.update(|s, _| {
        s.measure_in_view = false;
        s.label = "A\u{E000}".to_owned();
        s.tick = 2;
    });
    rt.frame(3.0 / 60.0);
    let (views2, rebuilds2, relayouts2, epoch2) =
        (rt.state.views.get(), rt.stats.rebuilds, rt.stats.relayouts, rt.text.text_epoch());
    rt.text.push_installed_family_for_test(
        "RuneAsyncUnrelatedLayoutProbe".to_owned(),
        vec![(PathBuf::from("rune-async-unrelated-probe.ttf"), FontBlob::from_static(INTER_MEDIUM))],
    );
    rt.frame(4.0 / 60.0);
    assert!(rt.text.text_epoch() > epoch2, "unrelated fallback arrival must advance text_epoch");
    assert_eq!(rt.state.views.get(), views2, "layout-only fallback must not rebuild view()");
    assert_eq!(rt.stats.rebuilds, rebuilds2);
    assert_eq!(rt.stats.relayouts, relayouts2 + 1);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn staggered_pending_named_families_rearm_and_clear_on_empty() {
    use std::cell::Cell;
    use std::path::PathBuf;

    use crate::text::{FontBlob, FontConfig, TextSystem, advance, lend, metrics_stamp, system_fonts_enabled};
    use crate::tok::{Family, TextStyle};
    use crate::{Cx, El, el};

    if !system_fonts_enabled() { return; }
    const INTER: &[u8] = include_bytes!("../../assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../assets/IBMPlexMono-Regular.ttf");
    const FAM_A: &str = "RuneStaggeredAsyncFamA";
    const FAM_B: &str = "RuneStaggeredAsyncFamB";
    const FAM_C: &str = "RuneStaggeredAsyncMissingC";

    struct S { with_c: bool, views: Cell<usize>, wa: Cell<f32>, wb: Cell<f32>, stamp: Cell<Option<(u64, u64)>> }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        s.stamp.set(metrics_stamp());
        s.wa.set(advance("iiiiiiii", TextStyle { family: Family::Named(FAM_A), ..TextStyle::new(14.0, 400.0) }));
        s.wb.set(advance("iiiiiiii", TextStyle { family: Family::Named(FAM_B), ..TextStyle::new(14.0, 400.0) }));
        if s.with_c {
            let _ = advance("iiiiiiii", TextStyle { family: Family::Named(FAM_C), ..TextStyle::new(14.0, 400.0) });
        }
        el().size(s.wa.get() + s.wb.get(), 16.0)
    }

    let ts = TextSystem::with_config(FontConfig::new().fonts(&[INTER]).families("Inter", "Inter").system_fonts(true));
    let mut rt = Runtime::with_text(
        S { with_c: false, views: Cell::new(0), wa: Cell::new(0.0), wb: Cell::new(0.0), stamp: Cell::new(None) },
        view, (400.0, 100.0), Env::new(true, 1.0), ts,
    );
    rt.set_live_waker(Arc::new(|| {}));
    rt.core_mut().enable_async_system_fallbacks();
    rt.text.set_defer_async_fallbacks_for_test(true);

    // Frame 0: both A and B are held pending (Inter covers ASCII so no .notdef is produced).
    rt.frame(0.0);
    let (wa0, wb0, v0) = (rt.state.wa.get(), rt.state.wb.get(), rt.state.views.get());
    let (plex_path, plex_blob) = (PathBuf::from("stagger-plex.ttf"), FontBlob::from_static(PLEX));

    // Frame 1: A arrives while B stays pending; view() rebuilds once, metrics_stamp stays None, latch re-arms.
    rt.text.push_installed_family_for_test(FAM_A.into(), vec![(plex_path.clone(), plex_blob.clone())]);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), v0 + 1, "arrival A must rebuild view()");
    assert_eq!(rt.state.stamp.get(), None, "metrics_stamp must stay None while B is pending");
    assert!(rt.state.wa.get() > wa0 + 10.0);
    assert!((rt.state.wb.get() - wb0).abs() <= 0.5);

    // Frame 2: B arrives later with zero user input; view() rebuilds again and metrics_stamp settles.
    rt.text.push_installed_family_for_test(FAM_B.into(), vec![(plex_path, plex_blob)]);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.views.get(), v0 + 2, "arrival B must trigger a second view() rebuild");
    assert!(rt.state.stamp.get().is_some(), "metrics_stamp must settle once all pending families land");
    assert!(rt.state.wb.get() > wb0 + 10.0);

    // Frame 3-4: a permanently missing family (empty result) clears pending state without trapping stamp=None.
    rt.update(|s, _| s.with_c = true);
    rt.frame(3.0 / 60.0);
    assert_eq!(lend(&mut rt.text, metrics_stamp), None, "metrics_stamp must be None while C is pending");
    rt.text.push_installed_family_for_test(FAM_C.into(), Vec::new());
    rt.frame(4.0 / 60.0);
    assert!(lend(&mut rt.text, metrics_stamp).is_some(), "empty result must not trap metrics_stamp at None");
    assert!(!rt.text.take_measured_unresolved_fallback(), "empty result must clear rebuild latch");
}
