use std::cell::Cell;
use std::rc::Rc;

use crate::{Cx, El, Env, Runtime, ScrollSpec, TextEdit, TextStyle, col, el, text_input};

use super::*;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Snapshot {
    window_size: (f32, f32),
    visible: [f32; 4],
    unoccluded: (f32, f32),
    keyboard_inset: f32,
    keyboard_resizes: bool,
}

fn mobile_runtime(size: (f32, f32)) -> (Runtime<ViewState>, Rc<Cell<Snapshot>>, Rc<Cell<u32>>) {
    let snap = Rc::new(Cell::new(Snapshot::default()));
    let builds = Rc::new(Cell::new(0));
    let state = ViewState {
        snap: snap.clone(),
        builds: builds.clone(),
        read_metrics: true,
    };
    let rt = Runtime::new(state, view, size, Env::default());
    (rt, snap, builds)
}

struct ViewState {
    snap: Rc<Cell<Snapshot>>,
    builds: Rc<Cell<u32>>,
    read_metrics: bool,
}

fn view(s: &ViewState, cx: &mut Cx<ViewState>) -> El {
    s.builds.set(s.builds.get() + 1);
    if s.read_metrics {
        s.snap.set(Snapshot {
            window_size: cx.window_size(),
            visible: cx.visible_viewport(),
            unoccluded: cx.unoccluded_viewport_size(),
            keyboard_inset: cx.keyboard_inset(),
            keyboard_resizes: cx.keyboard_resizes_viewport(),
        });
    }
    col().w_full().h_full().child(el().size(10.0, 10.0))
}

fn sample(
    layout_w: f32,
    layout_h: f32,
    large_h: f32,
    visual: Option<[f32; 3]>,
    hover_none: bool,
    text_focused: bool,
) -> WebViewportSample {
    WebViewportSample {
        layout_w,
        layout_h,
        large_h,
        visual,
        embedded: false,
        hover_none,
        text_focused,
    }
}

#[test]
fn desktop_default_and_vertical_resize_never_latch_keyboard_mode() {
    let mut kb = WebViewportKeyboard::default();

    let init = kb.step(sample(1280.0, 900.0, 900.0, Some([0.0, 900.0, 900.0]), false, false));
    assert_eq!(init, WebViewportResolution::default());

    // Dragging a desktop window much shorter even while a text input has focus updates baseline
    // cleanly without latching a stale pre-keyboard reference height.
    let shrunk = kb.step(sample(1280.0, 480.0, 480.0, Some([0.0, 480.0, 480.0]), false, true));
    assert_eq!(shrunk.keyboard_inset, 0.0);
    assert_eq!(shrunk.unoccluded_size, None);
    assert!(!shrunk.keyboard_resizes_viewport);
    assert_eq!(shrunk.visual_viewport_y, None);
    assert_eq!(kb, WebViewportKeyboard::Baseline { width: 1280.0, height: 480.0 });
}

#[test]
fn overlay_web_keyboard_tracks_visual_viewport_offset_top_resize_and_close() {
    let (mut rt, snap, builds) = mobile_runtime((390.0, 699.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);
    assert_eq!(builds.get(), 1);
    assert_eq!(
        snap.get(),
        Snapshot {
            window_size: (390.0, 699.0),
            visible: [0.0, 0.0, 390.0, 699.0],
            unoccluded: (390.0, 699.0),
            keyboard_inset: 0.0,
            keyboard_resizes: false,
        }
    );

    // Cold-boot init snapshot with no keyboard is a no-op (does not force a rebuild).
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 699.0, 699.0]), true, false),
    );
    assert!(!applied.needs_frame);
    assert!(!applied.has_visual_band);

    // iOS Safari opens soft keyboard (310 pt then 337 pt with suggestion bar).
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 389.0, 699.0]), true, true),
    );
    assert!(applied.needs_frame);
    assert!(applied.has_visual_band);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 310.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 389.0]);
    assert_eq!(snap.get().unoccluded, (390.0, 699.0));
    assert!(!snap.get().keyboard_resizes);

    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 362.0, 699.0]), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 337.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 362.0]);

    // Safari pans visualViewport downward (offsetTop = 24, height = 362 -> bottom = 386).
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([24.0, 386.0, 699.0]), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 313.0);
    assert_eq!(snap.get().visible, [0.0, 24.0, 390.0, 362.0]);
    assert_eq!(snap.get().unoccluded, (390.0, 699.0));
    assert!(!snap.get().keyboard_resizes);

    // Top-only pan keeping bottom fixed still dirties readers of `visible_viewport()`.
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([40.0, 386.0, 699.0]), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 313.0);
    assert_eq!(snap.get().visible, [0.0, 40.0, 390.0, 346.0]);

    // Dismissing keyboard AFTER input blur still requests a frame to restore zero inset.
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 699.0, 699.0]), true, false),
    );
    assert!(applied.needs_frame);
    assert!(!applied.has_visual_band);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 0.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 699.0]);
    assert_eq!(snap.get().unoccluded, (390.0, 699.0));
    assert!(!snap.get().keyboard_resizes);
}

#[test]
fn pinch_zoom_null_visual_viewport_is_ignored_and_recovers() {
    let (mut rt, snap, _) = mobile_runtime((390.0, 699.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);

    apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 362.0, 699.0]), true, true),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 337.0);

    // platform.js reports `visual: null` whenever `visualViewport.scale > 1.01`.
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, None, true, true),
    );
    assert!(applied.needs_frame);
    assert!(!applied.has_visual_band);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 0.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 699.0]);
    assert!(!snap.get().keyboard_resizes);

    // Returning to scale = 1.0 restores live overlay occlusion.
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 362.0, 699.0]), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 337.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 362.0]);
}

#[test]
fn resizes_content_prevents_double_padding_and_keeps_stable_pre_keyboard_height() {
    let (mut rt, snap, _) = mobile_runtime((390.0, 780.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);

    apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, false),
    );

    // Firefox Android / Chrome Android `interactive-widget=resizes-content`: both `innerHeight`
    // and `visualViewport.height` shrink from 780 to 460 when the 320 pt keyboard opens.
    rt.set_viewport((390.0, 460.0), 1.0);
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().window_size, (390.0, 460.0));
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 460.0]);
    assert_eq!(snap.get().unoccluded, (390.0, 780.0));
    assert_eq!(snap.get().keyboard_inset, 0.0, "resizes-content must NOT report overlay inset (zero double-padding)");
    assert!(snap.get().keyboard_resizes);

    // Emoji panel grows the keyboard (460 -> 410): baseline stays pinned at 780.
    rt.set_viewport((390.0, 410.0), 1.0);
    apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 410.0, 410.0, Some([0.0, 410.0, 410.0]), true, true),
    );
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().window_size, (390.0, 410.0));
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 410.0]);
    assert_eq!(snap.get().unoccluded, (390.0, 780.0));
    assert_eq!(snap.get().keyboard_inset, 0.0);
    assert!(snap.get().keyboard_resizes);

    // Mid-dismiss blur before the keyboard finishes closing keeps the stable baseline.
    apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 520.0, 520.0, Some([0.0, 520.0, 520.0]), true, false),
    );
    rt.set_viewport((390.0, 520.0), 1.0);
    rt.frame(1.0 / 60.0);
    assert!(snap.get().keyboard_resizes);
    assert_eq!(snap.get().unoccluded, (390.0, 780.0));

    // Keyboard finishes closing (even with a 64 pt URL bar reappearing: 780 -> 720, delta 60 < 80).
    rt.set_viewport((390.0, 720.0), 1.0);
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 720.0, 844.0, Some([0.0, 720.0, 720.0]), true, false),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert!(!snap.get().keyboard_resizes);
    assert_eq!(snap.get().unoccluded, (390.0, 720.0));
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 720.0]);
    assert_eq!(snap.get().keyboard_inset, 0.0);
}

#[test]
fn animated_resizes_content_opening_preserves_original_baseline() {
    let mut kb = WebViewportKeyboard::default();
    kb.step(sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, false));

    // Step 1: 60 pt drop while focused (below 100 pt threshold) holds 780 without flipping mode yet.
    let s1 = kb.step(sample(390.0, 720.0, 720.0, Some([0.0, 720.0, 720.0]), true, true));
    assert!(!s1.keyboard_resizes_viewport);
    assert_eq!(s1.unoccluded_size, None);

    // Step 2: 120 pt cumulative drop crosses threshold and retains original 780 baseline.
    let s2 = kb.step(sample(390.0, 660.0, 660.0, Some([0.0, 660.0, 660.0]), true, true));
    assert!(s2.keyboard_resizes_viewport);
    assert_eq!(s2.unoccluded_size, Some((390.0, 780.0)));
    assert_eq!(s2.keyboard_inset, 0.0);

    // Step 3: final settled height 460 still keeps 780.
    let s3 = kb.step(sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true));
    assert!(s3.keyboard_resizes_viewport);
    assert_eq!(s3.unoccluded_size, Some((390.0, 780.0)));
}

#[test]
fn url_bar_toggle_and_unfocused_split_screen_update_baseline_without_false_keyboard() {
    let (mut rt, snap, builds) = mobile_runtime((390.0, 844.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);
    apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 844.0, 844.0, Some([0.0, 844.0, 844.0]), true, false),
    );
    let initial_builds = builds.get();

    // Unfocused URL bar appears (64 pt drop): no keyboard, no spurious rebuild request.
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, false),
    );
    assert!(!applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), initial_builds);
    assert!(!snap.get().keyboard_resizes);

    // Unfocused vertical split-screen shrinks both innerHeight and 100lvh together: reset baseline.
    let split = kb.step(sample(390.0, 422.0, 422.0, Some([0.0, 422.0, 422.0]), true, false));
    assert!(!split.keyboard_resizes_viewport);
    assert_eq!(split.unoccluded_size, None);
    assert_eq!(kb, WebViewportKeyboard::Baseline { width: 390.0, height: 422.0 });

    // By contrast, when 100lvh stays pinned at 844 and innerHeight drops >= 150 pt while unfocused
    // (e.g. keyboard resize arriving right before proxy focus), detect KeyboardResized.
    kb.step(sample(390.0, 844.0, 844.0, Some([0.0, 844.0, 844.0]), true, false));
    let early = kb.step(sample(390.0, 460.0, 844.0, Some([0.0, 460.0, 460.0]), true, false));
    assert!(early.keyboard_resizes_viewport);
    assert_eq!(early.unoccluded_size, Some((390.0, 844.0)));
    assert_eq!(early.keyboard_inset, 0.0);

    // If 100lvh then catches up and shrinks while still unfocused (split-screen / DevTools height
    // shrink whose 100lvh update trailed innerHeight), recover immediately to Baseline.
    let recovered = kb.step(sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, false));
    assert!(!recovered.keyboard_resizes_viewport);
    assert_eq!(recovered.unoccluded_size, None);
    assert_eq!(kb, WebViewportKeyboard::Baseline { width: 390.0, height: 460.0 });
}

#[test]
fn orientation_change_surface_resize_hover_switch_and_embedded_reset_cleanly() {
    let mut kb = WebViewportKeyboard::default();
    kb.step(sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, false));
    let opened = kb.step(sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true));
    assert!(opened.keyboard_resizes_viewport);

    // Surface resize on rotation (width 390 -> 780) clears immediately before DOM resize arrives.
    assert!(kb.on_surface_resize(780.0, 390.0));
    assert_eq!(kb, WebViewportKeyboard::Baseline { width: 780.0, height: 390.0 });
    assert!(!kb.on_surface_resize(780.0, 390.0));

    // Re-enter KeyboardResized, then verify step() rotation reset.
    kb.step(sample(780.0, 220.0, 220.0, Some([0.0, 220.0, 220.0]), true, true));
    assert!(matches!(kb, WebViewportKeyboard::KeyboardResized { .. }));
    let rotated = kb.step(sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, true));
    assert!(!rotated.keyboard_resizes_viewport);
    assert_eq!(rotated.unoccluded_size, None);

    // Switching primary pointer to Hover clears KeyboardResized.
    kb.step(sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true));
    assert!(kb.reset_for_hover());
    assert_eq!(kb, WebViewportKeyboard::Unset);
    assert!(!kb.reset_for_hover());

    // Embedded / document canvases always clear and report zero occlusion.
    let mut emb = sample(390.0, 699.0, 844.0, Some([0.0, 362.0, 699.0]), true, true);
    emb.embedded = true;
    assert_eq!(kb.step(emb), WebViewportResolution::default());
    assert_eq!(kb, WebViewportKeyboard::Unset);

    // Non-finite and zero dimensions are rejected without NaN or panic.
    let bad = kb.step(sample(f32::NAN, 699.0, 844.0, Some([0.0, f32::INFINITY, 699.0]), true, true));
    assert_eq!(bad, WebViewportResolution::default());
}

#[test]
fn parse_visual_viewport_rejects_non_finite_overflow() {
    let huge = serde_json::json!([0.0, 1e300, 1e300]);
    assert_eq!(super::super::platform_events::parse_visual_viewport(&huge), None);
}

#[test]
fn pinch_zoom_during_resizes_content_keeps_pre_keyboard_baseline_and_zero_inset() {
    let mut kb = WebViewportKeyboard::default();
    kb.step(sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, false));
    kb.step(sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true));
    let pure_zoom = parse_web_visual_viewport(&serde_json::json!([0.0, 230.0, 460.0, 2.0]));
    assert_eq!(pure_zoom, None);
    let zoomed = kb.step(sample(390.0, 460.0, 460.0, pure_zoom.map(|v| v.band), true, true));
    assert!(zoomed.keyboard_resizes_viewport);
    assert_eq!(zoomed.unoccluded_size, Some((390.0, 780.0)));
    assert_eq!(zoomed.keyboard_inset, 0.0);
    assert_eq!(zoomed.visual_viewport_y, None);
}

#[test]
fn accessibility_pinch_zoom_detects_open_keyboard_and_ignores_pure_zoom() {
    let (mut rt, snap, _) = mobile_runtime((390.0, 699.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);

    // Pure 2x pinch-zoom (no keyboard), including bottom rubber-band overscroll (offsetTop = 400,
    // unclamped bottom = 749.5): vh * scale = 349.5 * 2 = 699 >= layout_h - EPS -> None.
    for offset_top in [0.0, 100.0, 400.0] {
        assert_eq!(
            parse_web_visual_viewport(&serde_json::json!([offset_top, offset_top + 349.5, 699.0, 2.0])),
            None,
            "pure 2x pinch-zoom at offsetTop={offset_top} must not report a keyboard",
        );
    }

    // 2x accessibility pinch-zoom with a 337 pt virtual keyboard open (vh = 362 / 2 = 181):
    // exact keyboard_inset = 337 across offsetTop = 0, 200, and 350, with zoomed = true so
    // legacy canvas keyboardShift stays suppressed while zoomed.
    for offset_top in [0.0_f32, 200.0, 350.0] {
        let zoomed_kb = parse_web_visual_viewport(&serde_json::json!([
            offset_top,
            offset_top + 181.0,
            699.0,
            2.0
        ]));
        assert_eq!(
            zoomed_kb,
            Some(WebVisualViewport { band: [0.0, 362.0, 699.0], zoomed: true, displaced: false }),
            "2x zoom + keyboard at offsetTop={offset_top} must resolve to [0, 362, 699]",
        );
        let applied = apply_web_viewport(
            rt.core_mut(),
            &mut kb,
            sample(390.0, 699.0, 844.0, zoomed_kb.map(|v| v.band), true, true),
        );
        assert!(applied.has_visual_band);
        rt.frame(1.0 / 60.0);
        assert_eq!(snap.get().keyboard_inset, 337.0);
        assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 362.0]);
        assert!(!snap.get().keyboard_resizes);
    }

    // Slight pinch-zoom (scale = 1.02) with vh = 362 at offsetTop = 24 reports unscaled_h = 369.24
    // (keyboard_inset = 329.76, pan-invariant).
    let slight_zoom =
        parse_web_visual_viewport(&serde_json::json!([24.0, 386.0, 699.0, 1.02])).unwrap();
    assert!(slight_zoom.zoomed);
    assert_eq!(slight_zoom.band[0], 0.0);
    assert!((slight_zoom.band[1] - 369.24).abs() < 0.01);
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, Some(slight_zoom.band), true, true),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert!((snap.get().keyboard_inset - 329.76).abs() < 0.02);

    // Dismissing the keyboard while still 2x pinch-zoomed clears keyboard_inset back to 0.
    let pure_zoom = parse_web_visual_viewport(&serde_json::json!([0.0, 349.5, 699.0, 2.0]));
    assert_eq!(pure_zoom, None);
    let applied = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 699.0, 844.0, pure_zoom.map(|v| v.band), true, false),
    );
    assert!(applied.needs_frame);
    rt.frame(1.0 / 60.0);
    assert_eq!(snap.get().keyboard_inset, 0.0);
    assert_eq!(snap.get().visible, [0.0, 0.0, 390.0, 699.0]);

    // Unzoomed 3-element payload still parses with zoomed = false; invalid/overflow scales reject.
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([24.0, 386.0, 699.0])),
        Some(WebVisualViewport { band: [24.0, 386.0, 699.0], zoomed: false, displaced: false })
    );
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([0.0, 100.0, 699.0, 1e300])),
        None
    );
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([0.0, 100.0, 699.0, 0.0])),
        None
    );
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([0.0, 100.0, 699.0, -2.0])),
        None
    );
}

#[test]
fn resizes_content_keyboard_open_and_shrink_request_caret_follow_and_reveal_field() {
    let mut rt = Runtime::new(
        TextEdit::new("hello"),
        |e: &TextEdit, _: &mut Cx<TextEdit>| {
            col()
                .key("vp")
                .w_full()
                .h_full()
                .scroll(ScrollSpec::default())
                .child(el().w_full().h(500.0))
                .child(
                    text_input(e, TextStyle::new(14.0, 400.0).lh(20.0))
                        .key("lower")
                        .label("Lower")
                        .w_full()
                        .h(48.0)
                        .on_edit(|s: &mut TextEdit| s),
                )
                .child(el().w_full().h(400.0))
        },
        (390.0, 780.0),
        Env::default(),
    );
    rt.window_focus(true);
    rt.frame(0.0);
    let (fx, fy) = rt.find("lower").expect("lower field visible before keyboard opens");
    rt.pointer_down(fx, fy);
    rt.pointer_up(fx, fy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.focused);
    assert_eq!(rt.scroll_offset_f64("vp").unwrap().1, 0.0);

    let mut kb = WebViewportKeyboard::default();
    let init = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, true),
    );
    assert!(!init.caret_follow);

    // Android `resizes-content` keyboard opens (780 -> 460) while `100lvh` also shrinks (844 -> 460):
    // `apply_web_viewport` must request `caret_follow` even though `keyboard_inset == 0` and
    // `has_visual_band == false`.
    rt.set_viewport((390.0, 460.0), 1.0);
    let opened = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 460.0, 460.0, Some([0.0, 460.0, 460.0]), true, true),
    );
    assert!(opened.caret_follow, "resizes-content activation must request caret_follow");
    assert!(opened.needs_frame);
    assert!(!opened.has_visual_band);
    rt.frame(1.0 / 60.0);
    let y_after_open = rt.scroll_offset_f64("vp").unwrap().1;
    let caret_open = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("lower"))
        .and_then(|e| e.caret)
        .expect("focused lower field caret rect after keyboard open");
    assert!(caret_open[3] >= 14.0, "caret height must be non-trivial, got {caret_open:?}");
    assert!(
        caret_open[1] >= 0.0 && caret_open[1] + caret_open[3] <= 460.5,
        "focused lower field caret {caret_open:?} must sit strictly inside 460 pt viewport above keyboard (y={y_after_open})"
    );
    assert!(
        y_after_open >= f64::from(500.0 + caret_open[3] - 460.0) - 0.5,
        "focused lower field caret must scroll to reveal its bottom above 460 pt viewport, got y={y_after_open} for caret={caret_open:?}"
    );

    // Emoji panel grows the `resizes-content` keyboard further (460 -> 410): must follow caret again.
    rt.set_viewport((390.0, 410.0), 1.0);
    let emoji = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 410.0, 410.0, Some([0.0, 410.0, 410.0]), true, true),
    );
    assert!(emoji.caret_follow, "further resizes-content shrink must request caret_follow");
    rt.frame(1.0 / 60.0);
    let y_after_emoji = rt.scroll_offset_f64("vp").unwrap().1;
    let caret_emoji = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("lower"))
        .and_then(|e| e.caret)
        .expect("focused lower field caret rect after emoji shrink");
    assert!(
        caret_emoji[1] >= 0.0 && caret_emoji[1] + caret_emoji[3] <= 410.5,
        "focused lower field caret {caret_emoji:?} must sit strictly inside 410 pt viewport after emoji shrink (y={y_after_emoji})"
    );
    assert!(
        y_after_emoji > y_after_open + 30.0,
        "emoji panel shrink must scroll caret further into view: {y_after_open} -> {y_after_emoji}"
    );

    // Steady tick at 410 and keyboard close (410 -> 780) must NOT spuriously request caret_follow.
    let steady = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 410.0, 410.0, Some([0.0, 410.0, 410.0]), true, true),
    );
    assert!(!steady.caret_follow);

    rt.set_viewport((390.0, 780.0), 1.0);
    let closed = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, true),
    );
    assert!(!closed.caret_follow);
}

#[test]
fn should_follow_caret_on_surface_resize_tracks_mobile_keyboard_shrinks_only() {
    // Ordinary desktop resizes (`hover_none == false`) and embedded canvases never trigger.
    assert!(!should_follow_caret_on_surface_resize(780.0, 460.0, false, false, true, true));
    assert!(!should_follow_caret_on_surface_resize(780.0, 460.0, false, false, true, false));
    assert!(!should_follow_caret_on_surface_resize(780.0, 460.0, true, true, true, true));

    // Mobile (`!embedded && hover_none`) requires both text focus and active keyboard resize.
    assert!(!should_follow_caret_on_surface_resize(780.0, 460.0, false, true, false, true));
    assert!(!should_follow_caret_on_surface_resize(780.0, 460.0, false, true, true, false));
    assert!(should_follow_caret_on_surface_resize(780.0, 460.0, false, true, true, true));
    assert!(!should_follow_caret_on_surface_resize(780.0, 779.5, false, true, true, true));
    assert!(!should_follow_caret_on_surface_resize(460.0, 780.0, false, true, true, true));
    assert!(!should_follow_caret_on_surface_resize(460.0, 460.0, false, true, true, true));
    assert!(should_follow_caret_on_surface_resize(0.0, 460.0, false, true, true, true));
    assert!(!should_follow_caret_on_surface_resize(0.0, 460.0, false, true, true, false));
    assert!(!should_follow_caret_on_surface_resize(780.0, 0.0, false, true, true, true));
    assert!(!should_follow_caret_on_surface_resize(f32::NAN, 460.0, false, true, true, true));
}

#[test]
fn subthreshold_repeat_desktop_resize_and_unfocused_or_retracting_overlay_skip_caret_follow() {
    let (mut rt, _, _) = mobile_runtime((390.0, 780.0));
    let mut kb = WebViewportKeyboard::default();
    rt.frame(0.0);

    // Subthreshold animated `resizes-content` shrink (780 -> 720) follows once, then repeated
    // identical 720 samples do NOT re-trigger while baseline stays retained at 780.
    let init = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 780.0, 844.0, Some([0.0, 780.0, 780.0]), true, true),
    );
    assert!(!init.caret_follow);

    let sub1 = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 720.0, 720.0, Some([0.0, 720.0, 720.0]), true, true),
    );
    assert!(sub1.caret_follow, "first subthreshold mobile keyboard shrink follows caret");

    let sub_repeat = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 720.0, 720.0, Some([0.0, 720.0, 720.0]), true, true),
    );
    assert!(
        !sub_repeat.caret_follow,
        "repeated identical subthreshold sample must not count as additional shrinkage"
    );

    let crossed = apply_web_viewport(
        rt.core_mut(),
        &mut kb,
        sample(390.0, 660.0, 660.0, Some([0.0, 660.0, 660.0]), true, true),
    );
    assert!(crossed.caret_follow);
    assert!(kb.is_keyboard_resized());

    // Desktop (`hover_none == false`) window shrink with focus must NOT trigger caret_follow.
    let mut desktop_kb = WebViewportKeyboard::default();
    apply_web_viewport(
        rt.core_mut(),
        &mut desktop_kb,
        sample(1280.0, 900.0, 900.0, Some([0.0, 900.0, 900.0]), false, true),
    );
    let desktop_shrunk = apply_web_viewport(
        rt.core_mut(),
        &mut desktop_kb,
        sample(1280.0, 480.0, 480.0, Some([0.0, 480.0, 480.0]), false, true),
    );
    assert!(
        !desktop_shrunk.caret_follow,
        "ordinary desktop window resize must not request mobile keyboard caret_follow"
    );

    // Overlay keyboard: unfocused growth never triggers; focused growth triggers; visual-band
    // scrolling and partial retraction do not trigger.
    let (mut overlay_rt, _, _) = mobile_runtime((390.0, 699.0));
    let mut overlay_kb = WebViewportKeyboard::default();
    overlay_rt.frame(0.0);

    let unfocused_open = apply_web_viewport(
        overlay_rt.core_mut(),
        &mut overlay_kb,
        sample(390.0, 699.0, 800.0, Some([0.0, 389.0, 699.0]), true, false),
    );
    assert!(
        !unfocused_open.caret_follow,
        "unfocused overlay growth must not set caret_follow"
    );

    let focused_taller = apply_web_viewport(
        overlay_rt.core_mut(),
        &mut overlay_kb,
        sample(390.0, 699.0, 800.0, Some([0.0, 362.0, 699.0]), true, true),
    );
    assert!(
        focused_taller.caret_follow,
        "focused overlay growth must set caret_follow"
    );
    assert!(focused_taller.has_visual_band);

    let panned = apply_web_viewport(
        overlay_rt.core_mut(),
        &mut overlay_kb,
        sample(390.0, 699.0, 800.0, Some([24.0, 386.0, 699.0]), true, true),
    );
    assert!(
        !panned.caret_follow,
        "visual-band pan/retraction must not re-trigger caret_follow"
    );

    let top_scrolled = apply_web_viewport(
        overlay_rt.core_mut(),
        &mut overlay_kb,
        sample(390.0, 699.0, 800.0, Some([40.0, 386.0, 699.0]), true, true),
    );
    assert!(
        !top_scrolled.caret_follow,
        "visual-band top scroll must not trigger caret_follow"
    );

    let dismissed = apply_web_viewport(
        overlay_rt.core_mut(),
        &mut overlay_kb,
        sample(390.0, 699.0, 844.0, Some([0.0, 699.0, 699.0]), true, false),
    );
    assert!(!dismissed.caret_follow);
}

#[test]
fn closed_keyboard_stuck_pan_marks_displaced_with_zero_inset_and_excludes_open_and_zoom() {
    let mut kb = WebViewportKeyboard::default();

    // Stuck positive pan after flicking the keyboard down (offsetTop = 337, vh = 699 -> [337, 1036, 699]).
    let stuck_pos = parse_web_visual_viewport(&serde_json::json!([337.0, 1036.0, 699.0])).unwrap();
    assert_eq!(
        stuck_pos,
        WebVisualViewport { band: [337.0, 699.0, 699.0], zoomed: false, displaced: true }
    );
    let pos_res = kb.step(sample(390.0, 699.0, 844.0, Some(stuck_pos.band), true, true));
    assert_eq!(pos_res.keyboard_inset, 0.0);

    // Extreme stuck positive pan where offsetTop >= layout_h still resolves as displaced with zero inset.
    let stuck_extreme = parse_web_visual_viewport(&serde_json::json!([720.0, 1419.0, 699.0])).unwrap();
    assert_eq!(
        stuck_extreme,
        WebVisualViewport { band: [0.0, 699.0, 699.0], zoomed: false, displaced: true }
    );
    let extreme_res = kb.step(sample(390.0, 699.0, 844.0, Some(stuck_extreme.band), true, true));
    assert_eq!(extreme_res.keyboard_inset, 0.0);

    // Negative top rubber-band overscroll (offsetTop = -40, vh = 699 -> [-40, 659, 699]) must NOT
    // create a false bottom keyboard inset, and marks displaced = true.
    let stuck_neg = parse_web_visual_viewport(&serde_json::json!([-40.0, 659.0, 699.0])).unwrap();
    assert_eq!(
        stuck_neg,
        WebVisualViewport { band: [0.0, 699.0, 699.0], zoomed: false, displaced: true }
    );
    let neg_res = kb.step(sample(390.0, 699.0, 844.0, Some(stuck_neg.band), true, true));
    assert_eq!(neg_res.keyboard_inset, 0.0);

    // Aligned closed keyboard (offsetTop <= 0.5) is not displaced.
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([0.0, 699.0, 699.0])),
        Some(WebVisualViewport { band: [0.0, 699.0, 699.0], zoomed: false, displaced: false })
    );
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([0.4, 699.4, 699.0])),
        Some(WebVisualViewport { band: [0.4, 699.0, 699.0], zoomed: false, displaced: false })
    );

    // Open keyboard at [337, 699, 699] (vh = 362) is NOT displaced; neither is pinch-zoom + keyboard.
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([337.0, 699.0, 699.0])),
        Some(WebVisualViewport { band: [337.0, 699.0, 699.0], zoomed: false, displaced: false })
    );
    assert_eq!(
        parse_web_visual_viewport(&serde_json::json!([200.0, 381.0, 699.0, 2.0])),
        Some(WebVisualViewport { band: [0.0, 362.0, 699.0], zoomed: true, displaced: false })
    );
}

#[test]
fn pinch_scale_parser_coexists_with_mobile_keyboard_and_pure_zoom_pan() {
    let mut kb = WebViewportKeyboard::default();

    // Unpinched 3-element payload and null/invalid payloads default to pinch_scale 1.0.
    assert_eq!(parse_web_pinch_scale(&serde_json::json!(null)), 1.0);
    assert_eq!(parse_web_pinch_scale(&serde_json::json!([0.0, 699.0, 699.0])), 1.0);
    assert_eq!(parse_web_pinch_scale(&serde_json::json!([0.0, 699.0, 699.0, 1.01])), 1.0);
    assert_eq!(parse_web_pinch_scale(&serde_json::json!([0.0, 699.0, 699.0, -2.0])), 1.0);

    // Pure pinch-zoom (2x) returns `None` from visual-band parsing (not a keyboard) while
    // `parse_web_pinch_scale` still extracts 2.0 for crisp backing-store upscaling.
    let pure_zoom_json = serde_json::json!([120.0, 469.5, 699.0, 2.0]);
    assert_eq!(parse_web_visual_viewport(&pure_zoom_json), None);
    assert_eq!(parse_web_pinch_scale(&pure_zoom_json), 2.0);
    let pure_res = kb.step(sample(390.0, 699.0, 844.0, None, true, true));
    assert_eq!(pure_res.keyboard_inset, 0.0);

    // Pinch-zoom (2x) with an open mobile overlay keyboard reports BOTH keyboard_inset AND pinch scale.
    let zoomed_kb_json = serde_json::json!([180.0, 361.0, 699.0, 2.0]);
    let parsed_kb = parse_web_visual_viewport(&zoomed_kb_json).expect("zoomed keyboard band");
    assert_eq!(parsed_kb, WebVisualViewport { band: [0.0, 362.0, 699.0], zoomed: true, displaced: false });
    assert_eq!(parse_web_pinch_scale(&zoomed_kb_json), 2.0);
    let kb_res = kb.step(sample(390.0, 699.0, 844.0, Some(parsed_kb.band), true, true));
    assert!((kb_res.keyboard_inset - 337.0).abs() < 0.01);

    // Extreme scale clamps at MAX_PINCH_ZOOM while preserving finite math.
    assert_eq!(
        parse_web_pinch_scale(&serde_json::json!([0.0, 100.0, 699.0, 25.0])),
        MAX_PINCH_ZOOM,
    );
}
