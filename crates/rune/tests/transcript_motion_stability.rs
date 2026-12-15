//! Bottom-pinned transcript motion regression suite (#7202):
//! - Target A: zero-time (`dt = 0`) collapse & mid-flight reversal jump immunity across fractional
//!   viewport heights and scales (`1.98x`, `1.8125x` x `60/120 Hz`).
//! - Target B: nested fold stationary `28 pt` button sibling invariance across plain,
//!   `.whole_rows()`, outer padding, outer `fold_glide`, and two-child-tool variants (`0.000 px`
//!   shift, zero clipping, `element_at` hit invariance, `0` `PaintKeep` mismatches).
//! - Target C: eager inner `.growth()` tail visibility inside bottom-pinned outer `virtual_rows`
//!   at `1.0x / 60 Hz` growing `1 -> 479` markers of `22.40625 pt` across 13 updates without late
//!   `0.4375 pt` clip dips under both default `PaintKeep` and `set_paint_keep_copies(false)`.
//! - Non-regression controls: `Tx::keep_on_screen` sticky-header collapse, mid-fold `rt.wheel`
//!   detach takeover, and concurrent unrelated fold during `El::streaming(true)`.

use std::borrow::Cow;

use rune::render::{KIND_GLYPH, KIND_RECT};
use rune::{
    Color, Cx, El, Env, FontSmoothing, GrowthSpec, Runtime, ScrollSpec, Spring, col, el, row, text,
};

const UPPER_COLOR: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
const BTN_FILL: Color = Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
const BTN_TEXT: Color = Color { r: 0.0, g: 1.0, b: 0.0, a: 1.0 };
const FOLD_COLOR: Color = Color { r: 1.0, g: 1.0, b: 0.0, a: 1.0 };
const TAIL_COLOR: Color = Color { r: 0.0, g: 1.0, b: 1.0, a: 1.0 };
const STREAM_COLOR: Color = Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 };
const MARKER_COLOR: Color = Color { r: 0.25, g: 0.25, b: 0.25, a: 1.0 };

fn is_upper(f: [f32; 4]) -> bool { f[0] > 0.95 && f[1] < 0.05 && f[2] < 0.05 }
fn is_btn_fill(f: [f32; 4]) -> bool { f[2] > 0.95 && f[0] < 0.05 && f[1] < 0.05 }
fn is_btn_text(f: [f32; 4]) -> bool { f[1] > 0.95 && f[0] < 0.05 && f[2] < 0.05 }
fn is_tail(f: [f32; 4]) -> bool { f[1] > 0.95 && f[2] > 0.95 && f[0] < 0.05 }

fn glyph_ys<S: 'static>(rt: &Runtime<S>, pred: fn([f32; 4]) -> bool) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_GLYPH && pred(i.fill))
        .map(|i| i.rect[1])
        .collect()
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_exact_eq(ys: &[f32], expected: &[f32], tol: f32, ctx: &str) {
    assert_eq!(ys.len(), expected.len(), "{ctx}: glyph count mismatch ({} vs {})", ys.len(), expected.len());
    for (k, (&a, &b)) in ys.iter().zip(expected).enumerate() {
        assert!((a - b).abs() <= tol, "{ctx}: glyph {k} drifted {b} -> {a} (diff={})", a - b);
    }
}

fn assert_rect_eq(a: [f32; 4], b: [f32; 4], tol: f32, ctx: &str) {
    for k in 0..4 {
        assert!((a[k] - b[k]).abs() <= tol, "{ctx}: rect[{k}] drifted {} -> {}", b[k], a[k]);
    }
}

fn make_runtime<S: 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    size: (f32, f32),
    scale: f32,
    smoothing: FontSmoothing,
) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, scale));
    rt.set_system_reduced_motion(false);
    rt.set_font_smoothing(smoothing);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
    }
    rt
}

// ---------------------------------------------------------------------------
// Target A: dt = 0 collapse & mid-flight reversal across 1.98x & 1.8125x
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TargetAState {
    open: bool,
    vp_h: f32,
}

fn target_a_view(s: &TargetAState, _: &mut Cx<TargetAState>) -> El {
    let mut fold = col()
        .key("tail-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(
            row()
                .key("fold-hdr")
                .w_full()
                .h(32.0)
                .center_y()
                .child(text("Tool output").color(FOLD_COLOR)),
        );
    if s.open {
        fold = fold.child(el().key("fold-body").w_full().h(72.0).fill(MARKER_COLOR));
    }
    let mut stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(400.0));
    for i in 0..6 {
        stack = stack.child(
            row()
                .key(format!("u-{i}"))
                .w_full()
                .h(40.0)
                .center_y()
                .child(text(format!("Transcript line {i}")).color(UPPER_COLOR)),
        );
    }
    stack = stack.child(fold);
    col()
        .key("vp")
        .size(400.0, s.vp_h)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

#[test]
fn target_a_zero_time_collapse_and_midflight_reversal_stay_jump_free() {
    for scale in [1.98_f32, 1.8125] {
        for hz in [60.0_f64, 120.0] {
            let dt = 1.0 / hz;
            let vp_h = 380.40625_f32;
            let mut rt = make_runtime(
                TargetAState { open: true, vp_h },
                target_a_view,
                (400.0, 400.0),
                scale,
                FontSmoothing::WindfoilChromium,
            );
            assert_eq!(rt.scroll_pinned("vp"), Some(true));

            // 1. Settled open -> dt = 0 collapse must have 0.000 px layout & glyph jump.
            let before_glyphs = glyph_ys(&rt, is_upper);
            let before_hdr = rect_of(&rt, "fold-hdr");
            let before_u5 = rect_of(&rt, "u-5");
            rt.update(|s, tx| {
                s.open = false;
                tx.animated();
            });
            rt.frame(0.0);
            let tag = format!("scale={scale} hz={hz} collapse dt=0");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}");
            assert_exact_eq(&glyph_ys(&rt, is_upper), &before_glyphs, 1e-4, &tag);
            assert_rect_eq(rect_of(&rt, "fold-hdr"), before_hdr, 1e-4, &tag);
            assert_rect_eq(rect_of(&rt, "u-5"), before_u5, 1e-4, &tag);

            // Step 5 frames into collapse, then reverse back open at dt = 0.
            for _ in 0..5 {
                rt.frame(dt);
                assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} hz={hz} mid-collapse");
            }
            let mid_glyphs = glyph_ys(&rt, is_upper);
            let mid_hdr = rect_of(&rt, "fold-hdr");
            let mid_u5 = rect_of(&rt, "u-5");
            rt.update(|s, tx| {
                s.open = true;
                tx.animated();
            });
            rt.frame(0.0);
            let rev_tag = format!("scale={scale} hz={hz} reversal dt=0");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{rev_tag}");
            assert_exact_eq(&glyph_ys(&rt, is_upper), &mid_glyphs, 1e-4, &rev_tag);
            assert_rect_eq(rect_of(&rt, "fold-hdr"), mid_hdr, 1e-4, &rev_tag);
            assert_rect_eq(rect_of(&rt, "u-5"), mid_u5, 1e-4, &rev_tag);

            // Settle cleanly back open.
            for _ in 0..160 {
                rt.frame(dt);
                assert_eq!(rt.paint_keep_mismatches(), 0);
                if !rt.animating {
                    break;
                }
            }
            assert!(!rt.animating, "scale={scale} hz={hz}: did not settle after reversal");
        }
    }
}

// ---------------------------------------------------------------------------
// Target B: nested fold stationary 28 pt button sibling across 5 variants
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TargetBConfig {
    name: &'static str,
    whole_rows: bool,
    outer_pad_y: f32,
    outer_fold_glide: bool,
    two_tools: bool,
}

#[derive(Clone, Copy)]
struct TargetBState {
    cfg: TargetBConfig,
    open: bool,
    clicks: usize,
}

fn target_b_view(s: &TargetBState, _: &mut Cx<TargetBState>) -> El {
    let make_tool = |key: &str, open: bool, body_h: f32| {
        let mut tool = col()
            .key(key)
            .w_full()
            .fold_glide(Spring::new(0.20, 0.0))
            .child(
                row()
                    .w_full()
                    .h(24.0)
                    .center_y()
                    .child(text(format!("Tool {key}")).color(FOLD_COLOR)),
            );
        if open {
            tool = tool.child(el().w_full().h(body_h).fill(MARKER_COLOR));
        }
        tool
    };

    let mut inner = col()
        .key("inner-stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(make_tool("tool-0", s.open, 64.5));
    if s.cfg.two_tools {
        inner = inner.child(make_tool("tool-1", s.open, 48.25));
    }
    inner = inner.child(
        row()
            .key("action-btn")
            .w_full()
            .h(28.0)
            .fill(BTN_FILL)
            .center_y()
            .on_press(|s: &mut TargetBState| s.clicks += 1)
            .child(text("Approve").color(BTN_TEXT)),
    );

    let mut outer_row = col().key("outer-row").w_full();
    if s.cfg.outer_pad_y > 0.0 {
        outer_row = outer_row.py(s.cfg.outer_pad_y);
    }
    if s.cfg.outer_fold_glide {
        outer_row = outer_row.fold_glide(Spring::new(0.20, 0.0));
    }
    outer_row = outer_row.child(inner);

    let mut outer = col()
        .key("outer-stack")
        .w_full()
        .growth(GrowthSpec::default());
    if s.cfg.whole_rows {
        outer = outer.whole_rows();
    }
    outer = outer.child(el().key("spacer").w_full().h(360.0));
    for i in 0..4 {
        outer = outer.child(
            row()
                .key(format!("u-{i}"))
                .w_full()
                .h(36.0)
                .center_y()
                .child(text(format!("Upper {i}")).color(UPPER_COLOR)),
        );
    }
    outer = outer.child(outer_row);

    col()
        .key("vp")
        .size(400.0, 380.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(outer)
}

#[test]
fn target_b_nested_fold_keeps_stationary_button_sibling_unmoved_unclipped_and_hittable() {
    let variants = [
        TargetBConfig { name: "plain", whole_rows: false, outer_pad_y: 0.0, outer_fold_glide: false, two_tools: false },
        TargetBConfig { name: "whole_rows", whole_rows: true, outer_pad_y: 0.0, outer_fold_glide: false, two_tools: false },
        TargetBConfig { name: "outer_padding", whole_rows: false, outer_pad_y: 8.0, outer_fold_glide: false, two_tools: false },
        TargetBConfig { name: "outer_fold_glide", whole_rows: true, outer_pad_y: 6.0, outer_fold_glide: true, two_tools: false },
        TargetBConfig { name: "two_child_tools", whole_rows: true, outer_pad_y: 4.0, outer_fold_glide: true, two_tools: true },
    ];

    for cfg in variants {
        for scale in [1.0_f32, 1.5, 1.8125] {
            let mut rt = make_runtime(
                TargetBState { cfg, open: false, clicks: 0 },
                target_b_view,
                (400.0, 380.0),
                scale,
                FontSmoothing::WindfoilChromium,
            );
            assert_eq!(rt.scroll_pinned("vp"), Some(true));
            let base_btn_rect = rect_of(&rt, "action-btn");
            let base_btn_glyphs = glyph_ys(&rt, is_btn_text);
            assert!(!base_btn_glyphs.is_empty(), "{}: expected button glyphs", cfg.name);
            let orig_cx = base_btn_rect[0] + base_btn_rect[2] * 0.75;
            let orig_cy = base_btn_rect[1] + base_btn_rect[3] * 0.5;
            let mut expected_clicks = 0usize;
            let mut click_at_origin = |rt: &mut Runtime<TargetBState>, tag: &str| {
                rt.pointer_move(orig_cx, orig_cy);
                rt.pointer_down(orig_cx, orig_cy);
                rt.pointer_up(orig_cx, orig_cy);
                rt.frame(0.0);
                expected_clicks += 1;
                assert_eq!(
                    rt.state.clicks, expected_clicks,
                    "{tag}: clicking at ({orig_cx}, {orig_cy}) did not invoke action-btn on_press"
                );
                assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch after click");
                assert_rect_eq(rect_of(rt, "action-btn"), base_btn_rect, 1e-3, tag);
            };

            for (cycle, target_open) in [true, false, true, false].into_iter().enumerate() {
                rt.update(move |s, tx| {
                    s.open = target_open;
                    tx.animated();
                });
                for f in 0..120 {
                    rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
                    let tag = format!("variant={} scale={scale} cycle={cycle} open={target_open} f={f}", cfg.name);
                    assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
                    assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin");

                    // 1. Button rect & glyphs stay 0.000 px invariant.
                    assert_rect_eq(rect_of(&rt, "action-btn"), base_btn_rect, 1e-3, &tag);
                    assert_exact_eq(&glyph_ys(&rt, is_btn_text), &base_btn_glyphs, 1e-3, &tag);

                    // 2. Button fill rect is never clipped by enclosing row.
                    let btn_inst = rt
                        .instances
                        .iter()
                        .find(|i| i.params[1] == KIND_RECT && is_btn_fill(i.fill))
                        .unwrap_or_else(|| panic!("{tag}: missing button fill instance"));
                    let vis_top = btn_inst.rect[1].max(btn_inst.clip[1]);
                    let vis_bot = (btn_inst.rect[1] + btn_inst.rect[3]).min(btn_inst.clip[3]);
                    let vis_h = (vis_bot - vis_top).max(0.0);
                    assert!(
                        (btn_inst.rect[3] - vis_h).abs() <= 0.05,
                        "{tag}: button clipped (rect_h={}, vis_h={vis_h}, rect={:?}, clip={:?})",
                        btn_inst.rect[3], btn_inst.rect, btn_inst.clip
                    );

                    // 3. Hit testing at original button coordinates hits the button on every frame.
                    let hit = rt.element_at(orig_cx, orig_cy);
                    assert_eq!(
                        hit.as_ref().and_then(|h| h.key()),
                        Some("action-btn"),
                        "{tag}: element_at({orig_cx}, {orig_cy}) missed action-btn: {hit:?}"
                    );

                    // 4. Live interactive click at original coordinates on open/close dt=0 and mid-flight.
                    if matches!(f, 0 | 4) {
                        click_at_origin(&mut rt, &format!("{tag} click"));
                    }

                    if !rt.animating && f > 6 {
                        break;
                    }
                }
                click_at_origin(&mut rt, &format!("variant={} scale={scale} cycle={cycle} idle", cfg.name));
            }

            // Mid-flight reversal interactive press check.
            rt.update(|s, tx| {
                s.open = true;
                tx.animated();
            });
            for f in 0..5 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
            }
            rt.update(|s, tx| {
                s.open = false;
                tx.animated();
            });
            rt.frame(0.0);
            click_at_origin(&mut rt, &format!("variant={} scale={scale} reversal dt=0", cfg.name));
            for _ in 0..120 {
                rt.frame(1.0 / 60.0);
                assert_rect_eq(rect_of(&rt, "action-btn"), base_btn_rect, 1e-3, "reversal settle");
                if !rt.animating {
                    break;
                }
            }
            click_at_origin(&mut rt, &format!("variant={} scale={scale} reversal idle", cfg.name));
        }
    }
}

// ---------------------------------------------------------------------------
// Target C: eager inner Growth tail visibility inside bottom-pinned virtual_rows
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct TargetCState {
    count: usize,
    ver: u32,
}

fn target_c_view(s: &TargetCState, _: &mut Cx<TargetCState>) -> El {
    let count = s.count;
    let vrows = col()
        .key("vrows")
        .w_full()
        .growth(GrowthSpec::default())
        .virtual_rows_version(s.ver)
        .virtual_rows(
            4,
            120.0,
            |_: &TargetCState, i| Cow::Owned(format!("vr-{i}")),
            move |_: &TargetCState, i| match i {
                0..=2 => el().w_full().h(200.0).fill(MARKER_COLOR),
                _ => {
                    let mut inner = col()
                        .key("inner-markers")
                        .w_full()
                        .growth(GrowthSpec::default());
                    for m in 0..count {
                        let color = if m + 1 == count { TAIL_COLOR } else { MARKER_COLOR };
                        inner = inner.child(
                            el().key(format!("m-{m}"))
                                .w_full()
                                .h(22.40625)
                                .fill(color),
                        );
                    }
                    col().key("tail-host").w_full().child(inner)
                }
            },
        );
    col()
        .key("vp")
        .size(400.0, 420.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(vrows)
}

#[test]
fn target_c_eager_inner_growth_tail_has_no_late_clip_dip_under_virtual_rows() {
    let schedule: [usize; 13] = [38, 76, 114, 152, 190, 228, 266, 304, 342, 380, 418, 456, 479];
    for copies in [true, false] {
        let mut rt = Runtime::new(
            TargetCState { count: 1, ver: 0 },
            target_c_view,
            (400.0, 420.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_strict(true);
        rt.set_paint_keep_copies(copies);
        rt.frame(0.0);
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
        assert_eq!(rt.scroll_pinned("vp"), Some(true));

        let mut next_update = 0usize;
        let mut saw_late_full = false;
        for f in 0..=290usize {
            if next_update < schedule.len() && f == (next_update + 1) * 15 {
                let target_count = schedule[next_update];
                next_update += 1;
                rt.update(move |s, tx| {
                    s.count = target_count;
                    s.ver += 1;
                    tx.animated();
                });
            }
            rt.frame(1.0 / 60.0);
            let tag = format!("copies={copies} f={f}");
            assert_eq!(rt.paint_keep_mismatches(), 0, "{tag}: PaintKeep mismatch");
            assert_eq!(rt.scroll_pinned("vp"), Some(true), "{tag}: lost pin");

            if f >= 200 {
                let tail = rt
                    .instances
                    .iter()
                    .find(|i| i.params[1] == KIND_RECT && is_tail(i.fill))
                    .unwrap_or_else(|| panic!("{tag}: missing tail marker instance"));
                let vis_top = tail.rect[1].max(tail.clip[1]);
                let vis_bot = (tail.rect[1] + tail.rect[3]).min(tail.clip[3]);
                let vis_h = (vis_bot - vis_top).max(0.0);
                let clip_dip = (tail.rect[3] - vis_h).max(0.0);
                assert!(
                    clip_dip <= 0.05,
                    "{tag}: late tail clip dip {clip_dip} px (rect={:?}, clip={:?})",
                    tail.rect, tail.clip
                );
                if f >= 230 {
                    assert!(
                        vis_h >= 22.0 - 0.05,
                        "{tag}: late tail marker clipped to {vis_h} px (rect={:?}, clip={:?})",
                        tail.rect, tail.clip
                    );
                    saw_late_full = true;
                }
            }
        }
        assert!(saw_late_full, "copies={copies}: expected late settled tail checks");
        assert!(!rt.animating, "copies={copies}: expected growth to settle by frame 290");
    }
}

// ---------------------------------------------------------------------------
// Non-regression controls: keep_on_screen sticky collapse, wheel detach,
// and concurrent fold during El::streaming(true)
// ---------------------------------------------------------------------------

#[derive(Clone, Copy)]
struct StickyFoldState {
    open: bool,
}

fn sticky_fold_view(s: &StickyFoldState, _: &mut Cx<StickyFoldState>) -> El {
    let mut inner_fold = col()
        .key("inner-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(
            row()
                .key("sticky-hdr")
                .w_full()
                .h(32.0)
                .sticky_top(0.0)
                .fill(BTN_FILL)
                .center_y()
                .child(text("Sticky fold header").color(BTN_TEXT)),
        );
    if s.open {
        inner_fold = inner_fold.child(el().key("tall-body").w_full().h(520.0).fill(MARKER_COLOR));
    }
    let inner = col()
        .key("inner-stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(inner_fold)
        .child(el().key("after-fold").w_full().h(280.0).fill(FOLD_COLOR));
    let outer = col()
        .key("outer-stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("top-spacer").w_full().h(120.0))
        .child(col().key("outer-row").w_full().child(inner));
    col()
        .key("vp")
        .size(400.0, 260.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(outer)
}

#[test]
fn control_keep_on_screen_sticky_header_collapse_and_wheel_detach() {
    // 1. keep_on_screen sticky-header collapse on a tall nested fold.
    let mut rt = make_runtime(
        StickyFoldState { open: true },
        sticky_fold_view,
        (400.0, 260.0),
        1.5,
        FontSmoothing::WindfoilChromium,
    );
    // Scroll up into the tall fold so its sticky header sticks at viewport top.
    rt.wheel(200.0, 130.0, 320.0);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.scroll_pinned("vp"), Some(false));
    rt.update(|s, tx| {
        s.open = false;
        tx.animated();
        tx.keep_on_screen("sticky-hdr");
    });
    for f in 0..120 {
        rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
        assert_eq!(rt.paint_keep_mismatches(), 0, "sticky collapse f={f}");
        let hdr = rect_of(&rt, "sticky-hdr");
        assert!(
            hdr[1] >= -1.0 && hdr[1] + hdr[3] <= 261.0,
            "sticky collapse f={f}: header escaped viewport ({hdr:?})"
        );
        if !rt.animating && f > 6 {
            break;
        }
    }
    assert!(!rt.animating, "sticky collapse did not settle");

    // 2. Mid-fold rt.wheel detach takeover on a pinned nested fold.
    let mut rt_w = make_runtime(
        TargetBState {
            cfg: TargetBConfig {
                name: "wheel",
                whole_rows: true,
                outer_pad_y: 0.0,
                outer_fold_glide: false,
                two_tools: false,
            },
            open: true,
            clicks: 0,
        },
        target_b_view,
        (400.0, 380.0),
        1.5,
        FontSmoothing::WindfoilChromium,
    );
    rt_w.update(|s, tx| {
        s.open = false;
        tx.animated();
    });
    for f in 0..60 {
        if f == 4 {
            rt_w.wheel(200.0, 180.0, 40.0);
        }
        rt_w.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
        assert_eq!(rt_w.paint_keep_mismatches(), 0, "wheel detach f={f}");
        if f >= 4 {
            assert_eq!(rt_w.scroll_pinned("vp"), Some(false), "wheel detach f={f}: must stay unpinned");
        }
        if !rt_w.animating && f > 12 {
            break;
        }
    }
    assert!(!rt_w.animating, "wheel detach did not settle");
}

#[derive(Clone)]
struct StreamFoldState {
    open: bool,
    stream_text: String,
}

fn stream_fold_view(s: &StreamFoldState, _: &mut Cx<StreamFoldState>) -> El {
    let mut fold = col()
        .key("side-fold")
        .w_full()
        .fold_glide(Spring::new(0.20, 0.0))
        .child(el().key("sf-hdr").w_full().h(24.0).fill(FOLD_COLOR));
    if s.open {
        fold = fold.child(el().key("sf-body").w_full().h(64.0).fill(MARKER_COLOR));
    }
    let stack = col()
        .key("stack")
        .w_full()
        .growth(GrowthSpec::default())
        .child(el().key("spacer").w_full().h(360.0))
        .child(fold)
        .child(
            col()
                .key("stream-row")
                .w_full()
                .streaming(true)
                .child(text(s.stream_text.clone()).w(360.0).wrap().color(STREAM_COLOR)),
        );
    col()
        .key("vp")
        .size(400.0, 360.0)
        .scroll(ScrollSpec::stick_bottom())
        .child(stack)
}

#[test]
fn control_concurrent_unrelated_fold_during_streaming_stays_pinned_and_settles() {
    let mut rt = Runtime::new(
        StreamFoldState { open: false, stream_text: "Initial streamed line.".into() },
        stream_fold_view,
        (400.0, 360.0),
        Env::new(true, 1.5),
    );
    rt.set_system_reduced_motion(false);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    for _ in 0..8 {
        rt.frame(1.0 / 60.0);
    }

    for step in 0..8usize {
        rt.update(move |s, tx| {
            s.stream_text.push_str(" More streamed tokens arrive continuously across wrapped lines.");
            if step == 2 {
                s.open = true;
                tx.animated();
            } else if step == 5 {
                s.open = false;
                tx.animated();
            }
        });
        for _ in 0..4 {
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.paint_keep_mismatches(), 0, "streaming step={step}");
            assert_eq!(rt.scroll_pinned("vp"), Some(true), "streaming step={step}: lost pin");
        }
    }
    for _ in 0..180 {
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.paint_keep_mismatches(), 0);
        if !rt.animating {
            break;
        }
    }
    assert!(!rt.animating, "streaming + concurrent fold did not settle");
    let sr = rect_of(&rt, "stream-row");
    assert!(sr[3] > 30.0, "streamed row should remain visible at full height, got {sr:?}");
}