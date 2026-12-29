//! Cross-scale Pixel Stability Torture Matrix: asserts zero ±1 device-pixel jitter on every
//! single frame (never skipping mid-flight animation frames) across fractional device scales for:
//! 1. Non-overflowing pinned `fold_glide` expand, collapse, and rapid mid-flight reversal.
//! 2. Boundary-crossing pinned `fold_glide` (`max: 0 -> >0` and `>0 -> 0`).
//! 3. Overflowing pinned `fold_glide` (every mid-flight frame, tail held stationary at bottom).
//! 4. Detached `keep_on_screen` fold expand and collapse.
//! 5. `motion_gate`'s `pixel-jitter` rule (zero-finding verification across real fold scenarios).

use rune::motion_gate::{self, Run};
use rune::render::{Instance, Kind};
use rune::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row, text};

const SCALES: [f32; 9] = [1.0, 1.1, 1.25, 1.3333334, 1.5, 1.6666666, 1.75, 1.8, 2.0];

struct FoldState {
    open: bool,
    steps: usize,
    viewport_h: f32,
    above_h: f32,
}

fn fold_view(s: &FoldState, _: &mut Cx<FoldState>) -> El {
    let mut group = col().w_full().child(
        row()
            .key("trigger")
            .h(28.0)
            .w_full()
            .center_y()
            .child(text("Ran 12 commands · Used opencode").key("trig-text").color(Color::WHITE)),
    );
    if s.open {
        for i in 0..s.steps {
            group = group.child(
                row()
                    .key(format!("step-{i}"))
                    .h(28.0)
                    .w_full()
                    .center_y()
                    .child(text(format!("Shell command {i}")).color(Color::WHITE)),
            );
        }
    }
    let fold = col()
        .key("group")
        .w_full()
        .fold_glide(rune_motion::Spring::new(0.20, 0.0))
        .child(group);
    let mut stack = col().key("stack").w_full().whole_rows().growth(GrowthSpec::default());
    if s.above_h > 0.0 {
        stack = stack.child(el().key("above-spacer").w_full().h(s.above_h));
    }
    stack = stack
        .child(
            col()
                .key("bubble")
                .w_full()
                .h(80.0)
                .fill(Color::WHITE)
                .child(text("User prompt above the fold").key("bubble-text").color(Color::BLACK)),
        )
        .child(fold)
        .child(
            row()
                .key("working")
                .h(36.0)
                .w_full()
                .center_y()
                .child(text("Working").key("working-text").color(Color::WHITE)),
        );
    col().size(400.0, s.viewport_h + 40.0).pt(20.25).child(
        col()
            .key("viewport")
            .size(400.0, s.viewport_h)
            .scroll(ScrollSpec::stick_bottom())
            .child(stack),
    )
}

fn resolve_spatial<S: 'static>(rt: &Runtime<S>, mut inst: Instance) -> Instance {
    let sid = inst.spatial_id();
    if sid != 0 {
        let nodes = rt.spatial_nodes();
        if let Some(sn0) = nodes.get(usize::from(sid)) {
            inst.translate(sn0.offset[0], sn0.offset[1]);
            let mut cur = usize::from(sid);
            for _ in 0..4 {
                let Some(sn) = nodes.get(cur) else { break };
                inst.clip = [
                    inst.clip[0].max(sn.clip[0]),
                    inst.clip[1].max(sn.clip[1]),
                    inst.clip[2].min(sn.clip[2]),
                    inst.clip[3].min(sn.clip[3]),
                ];
                let parent = ((sn.meta >> 8) & 0xFF) as usize;
                if parent == 0 { break; }
                cur = parent;
            }
        }
    }
    inst
}

fn rect_for_fill<S: 'static>(rt: &Runtime<S>) -> [f32; 4] {
    rt.instances
        .iter()
        .find(|i| i.kind() == Some(Kind::Rect) && i.fill[3] > 0.5)
        .map(|&i| resolve_spatial(rt, i).rect)
        .expect("expected filled bubble rect")
}

fn glyphs_in_band<S: 'static>(rt: &Runtime<S>, y0: f32, y1: f32) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|i| i.kind() == Some(Kind::Glyph))
        .map(|&i| resolve_spatial(rt, i).rect[1])
        .filter(|&y| y >= y0 && y <= y1)
        .collect()
}

#[test]
fn non_overflowing_fold_glide_stays_pixel_locked_every_frame_across_scales() {
    for scale in SCALES {
        let mut rt = Runtime::new(
            FoldState { open: false, steps: 8, viewport_h: 660.0, above_h: 0.0 },
            fold_view,
            (400.0, 700.0),
            Env::new(true, scale),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        let base_rect = rect_for_fill(&rt);
        let base_bubble_glyphs = glyphs_in_band(&rt, base_rect[1] - 2.0, base_rect[1] + base_rect[3] + 2.0);
        let trig_y0 = base_rect[1] + base_rect[3];
        let base_trig_glyphs = glyphs_in_band(&rt, trig_y0 - 2.0, trig_y0 + 30.0 * scale);
        assert!(!base_bubble_glyphs.is_empty());
        assert!(!base_trig_glyphs.is_empty());

        // Full expand, full collapse, and rapid mid-flight toggle back and forth.
        for (cycle, (open, frames)) in [(true, 45), (false, 45), (true, 7), (false, 7), (true, 45), (false, 45)].into_iter().enumerate() {
            rt.update(move |s, _| s.open = open);
            for f in 0..frames {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
                assert_eq!(rt.paint_keep_mismatches(), 0, "scale={scale} cycle={cycle} f={f}: PaintKeep mismatch");
                let r = rect_for_fill(&rt);
                let bg = glyphs_in_band(&rt, base_rect[1] - 2.0, base_rect[1] + base_rect[3] + 2.0);
                let tg = glyphs_in_band(&rt, trig_y0 - 2.0, trig_y0 + 30.0 * scale);
                assert_eq!(r, base_rect, "scale={scale} cycle={cycle} open={open} f={f}: bubble rect jittered");
                assert_eq!(bg, base_bubble_glyphs, "scale={scale} cycle={cycle} open={open} f={f}: bubble glyphs jittered");
                assert_eq!(tg, base_trig_glyphs, "scale={scale} cycle={cycle} open={open} f={f}: trigger glyphs jittered");
            }
        }
    }
}

#[test]
fn boundary_crossing_fold_glide_has_zero_pixel_jitter_in_motion_gate() {
    // Collapsed: 80 + 28 + 36 = 144 pt < 320 pt viewport (non-overflowing).
    // Expanded:  80 + 28 + 16*28 + 36 = 592 pt > 320 pt viewport (overflowing).
    for scale in [1.25f32, 1.5, 1.6666666, 1.8] {
        let rt = Runtime::new(
            FoldState { open: false, steps: 16, viewport_h: 320.0, above_h: 0.0 },
            fold_view,
            (400.0, 360.0),
            Env::new(true, scale),
        );
        let mut r = Run::new(rt, 60.0);
        r.idle(0.2);
        r.step();
        r.act("open fold", |rt| rt.update(|s, _| s.open = true));
        r.play(0.6);
        r.act("close fold", |rt| rt.update(|s, _| s.open = false));
        r.play(0.6);
        let jitter: Vec<_> = motion_gate::check(&r.rec)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert!(jitter.is_empty(), "scale={scale}: boundary-crossing fold produced pixel-jitter: {jitter:?}");
    }
}

#[test]
fn overflowing_pinned_fold_keeps_tail_glyphs_locked_every_frame() {
    // Already overflowing before and after opening/closing the fold: Working sits pinned at the
    // bottom and must stay pixel-locked on EVERY mid-flight frame, not only at settle.
    for scale in [1.25f32, 1.5, 1.6666666, 1.8] {
        let rt = Runtime::new(
            FoldState { open: false, steps: 6, viewport_h: 260.0, above_h: 320.0 },
            fold_view,
            (400.0, 300.0),
            Env::new(true, scale),
        );
        let mut r = Run::new(rt, 60.0);
        r.idle(0.2);
        r.step();
        r.act("open fold", |rt| rt.update(|s, _| s.open = true));
        r.play(0.6);
        r.act("close fold", |rt| rt.update(|s, _| s.open = false));
        r.play(0.6);
        let jitter: Vec<_> = motion_gate::check(&r.rec)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert!(jitter.is_empty(), "scale={scale}: overflowing pinned fold produced pixel-jitter: {jitter:?}");
    }
}

#[test]
fn detached_keep_on_screen_fold_has_zero_pixel_jitter() {
    for scale in [1.25f32, 1.5, 1.6666666, 1.8] {
        let rt = Runtime::new(
            FoldState { open: false, steps: 14, viewport_h: 320.0, above_h: 280.0 },
            fold_view,
            (400.0, 360.0),
            Env::new(true, scale),
        );
        let mut r = Run::new(rt, 60.0);
        r.idle(0.2);
        r.act("scroll up", |rt| rt.update(|_, tx| tx.scroll_to_y("viewport", 180.0)));
        r.play(0.5);
        r.act("open fold", |rt| rt.update(|s, tx| { s.open = true; tx.keep_on_screen("group"); }));
        r.play(0.6);
        r.act("close fold", |rt| rt.update(|s, tx| { s.open = false; tx.keep_on_screen("trigger"); }));
        r.play(0.6);
        let jitter: Vec<_> = motion_gate::check(&r.rec)
            .into_iter()
            .filter(|f| f.kind == "pixel-jitter")
            .collect();
        assert!(jitter.is_empty(), "scale={scale}: detached keep_on_screen fold produced pixel-jitter: {jitter:?}");
    }
}

#[test]
fn boundary_and_overflow_collapse_pass_paint_keep_strict_every_frame() {
    // Tests both boundary crossing (0 -> overflowing -> 0) and overflowing collapse where in-flight
    // row_dy exceeds remaining overflow, with PaintKeep strict parity enabled (not via motion_gate,
    // which disables PaintKeep).
    for (scale, viewport_h, above_h, steps) in [
        (1.5f32, 320.0, 0.0, 16usize),   // 0 -> overflowing -> 0
        (1.6666666, 320.0, 0.0, 16),     // fractional scale boundary cross
        (1.5, 260.0, 180.0, 12),         // overflowing collapse where row_dy > remaining overflow
        (1.8, 260.0, 180.0, 12),
    ] {
        let mut rt = Runtime::new(
            FoldState { open: false, steps, viewport_h, above_h },
            fold_view,
            (400.0, viewport_h + 40.0),
            Env::new(true, scale),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        for open in [true, false, true, false] {
            rt.update(move |s, _| s.open = open);
            for f in 0..45 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
                assert_eq!(
                    rt.paint_keep_mismatches(),
                    0,
                    "scale={scale} vh={viewport_h} open={open} f={f}: PaintKeep mismatch"
                );
            }
        }
    }
}

#[test]
fn shorter_folding_column_beside_taller_sibling_stays_pixel_locked() {
    // A shorter folding growth stack beside a taller fixed sibling column that holds viewport
    // overflow: scroll does not track the shorter column's row_dy, so stationary rows must not
    // jitter and SnapPhase's debug invariant must not panic.
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let mut group = col().w_full().child(row().key("trig").h(28.0).w_full().child(text("Fold").color(Color::WHITE)));
        if *open {
            for i in 0..6 {
                group = group.child(row().key(format!("s{i}")).h(20.0).w_full().child(text("Row").color(Color::WHITE)));
            }
        }
        let short_stack = col()
            .key("short")
            .w(180.0)
            .growth(GrowthSpec::default())
            .child(col().key("top-card").w_full().h(40.0).fill(Color::WHITE).child(text("Top").color(Color::BLACK)))
            .child(col().key("fold").w_full().fold_glide(rune_motion::Spring::new(0.20, 0.0)).child(group))
            .child(row().key("tail").h(24.0).w_full().child(text("Tail").color(Color::WHITE)));
        let tall_sibling = el().key("tall").w(180.0).h(500.0);
        col().size(400.0, 340.0).pt(10.25).child(
            col()
                .key("vp")
                .size(400.0, 300.0)
                .scroll(ScrollSpec::stick_bottom())
                .child(row().w_full().child(short_stack).child(tall_sibling)),
        )
    }

    for scale in [1.0f32, 1.5, 1.8] {
        let mut rt = Runtime::new(false, view, (400.0, 340.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        for open in [true, false] {
            rt.update(move |s, _| *s = open);
            for f in 0..45 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 60.0 });
                assert_eq!(rt.paint_keep_mismatches(), 0);
            }
        }
    }
}

#[test]
fn scaled_scroll_uses_the_layer_grid_for_both_columns() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let stripe = || el().size(44.0, 14.0).fill(Color::WHITE);
        let inner = col().key("inner").size(60.0, 40.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().child(stripe()).child(el().h(80.0)));
        let outer = col().key("outer").size(160.0, 100.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().pt(30.0).child(row().w_full().h(40.0).child(stripe()).child(inner)).child(el().h(120.0)));
        col().size(200.0, 200.0).origin(0.0, 0.0).scale(0.5).child(outer)
    }
    let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 2.0));
    rt.set_font_smoothing(rune::FontSmoothing::On);
    rt.frame(0.0);
    for y in [12.25, 13.25] {
        rt.update(move |_, tx| tx.scroll_to_instant("outer", 0.0, y));
        rt.frame(0.0);
        let mut stripes = rt.instances.iter()
            .filter(|i| i.kind() == Some(Kind::Rect) && i.fill[3] > 0.5)
            .map(|&i| resolve_spatial(&rt, i));
        let first = stripes.next().unwrap();
        let second = stripes.next().unwrap();
        assert_eq!(first.rect[1], second.rect[1], "offset={y}");
    }
}

#[test]
fn pinned_inner_fold_does_not_move_the_line_below_it() {
    fn view(open: &bool, _: &mut Cx<bool>) -> El {
        let fold = col().key("inner-fold").instant_changes().w_full()
            .fold_glide(rune::Spring::new(0.55, 0.0))
            .child(el().instant_changes().w_full().h(if *open { 40.0 } else { 20.0 }));
        let inner = col().key("inner").size(240.0, 100.0).scroll(ScrollSpec::stick_bottom()).child(
            col().key("inner-stack").w_full().whole_rows().growth(GrowthSpec::default())
                .child(el().w_full().h(62.0)).child(fold)
                .child(col().key("line").w_full().h(28.0).clip_soft(0.0).child(text("Pinned").color(Color::WHITE))),
        );
        col().key("outer").size(240.0, 180.0).scroll(ScrollSpec { stick_bottom: false })
            .child(col().w_full().pt(20.0).child(inner).child(el().h(180.0)))
    }

    for (outlines, offset) in [false, true].into_iter().flat_map(|outlines| {
        [12.25, 12.125, 12.375].map(|offset| (outlines, offset))
    }) {
        let mut rt = Runtime::new(false, view, (240.0, 180.0), Env::new(true, 2.0));
        if outlines {
            rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
            rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
        } else {
            rt.set_font_smoothing(rune::FontSmoothing::On);
        }
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.update(move |_, tx| tx.scroll_to_instant("outer", 0.0, offset));
        rt.frame(0.0);
        assert_eq!(rt.scroll_offset_f64("outer"), Some((0.0, f64::from(offset))));
        assert_eq!(rt.scroll_offset_f64("inner"), Some((0.0, 10.0)));
        // The outer viewport stopped this frame. Its pixel must survive both
        // the next repaint and every frame of the child's independent fold.
        let line = |rt: &Runtime<bool>| rt.instances.iter()
            .filter(|i| i.kind() == Some(Kind::Glyph))
            .map(|&i| resolve_spatial(rt, i))
            .map(|i| (i.rect[1], i.clip[1], i.clip[3])).collect::<Vec<_>>();
        let rest = line(&rt);
        assert!(!rest.is_empty());
        for open in [true, false] {
            rt.update(move |s, _| *s = open);
            let mut moving = 0;
            for f in 0..145 {
                rt.frame(if f == 0 { 0.0 } else { 1.0 / 120.0 });
                let y = rt.scroll_offset_f64("inner").unwrap().1;
                if y > 10.01 && y < 29.99 { moving += 1; }
                assert_eq!(rest, line(&rt), "outlines={outlines} offset={offset} open={open} frame={f} inner={y}");
                assert_eq!(rt.paint_keep_mismatches(), 0);
            }
            assert!(moving >= 10, "expected an animated fold, open={open} moving={moving}");
        }
    }
}

#[test]
fn idle_nested_scroll_follows_pinned_fold() {
    // Atlas text snaps scrolls to pixels. Also exercise the fractional path
    // that exposes a second, independently settling scrollport.
    for (outlines, reduced) in [(true, false), (false, false), (true, true)] {
        check_idle_nested_scroll(outlines, reduced);
    }
}

fn check_idle_nested_scroll(outlines: bool, reduced: bool) {
    // The two lines ride the same pinned scroll. Only the second sits in an idle
    // scrollport. An unrelated fade ends while the fold is still moving.
    fn view((open, pad): &(bool, f32), _: &mut Cx<(bool, f32)>) -> El {
        let line = || col().size(180.0, 28.0).clip_soft(0.0).child(text("Shell command").color(Color::WHITE));
        let pair = row().key("pair").w_full().h(40.0).child(line()).child(
            col().key("inner").size(180.0, 40.0).scroll(ScrollSpec { stick_bottom: false })
                .child(col().w_full().pt(*pad).child(line()).child(el().h(80.0))),
        );
        let fold = col().key("fold").instant_changes().w_full().fold_glide(rune::Spring::new(0.55, 0.0))
            .child(el().instant_changes().w_full().h(if *open { 152.0 } else { 32.0 }));
        let fade = el().key("fade").animated_changes().size(12.0, 12.0).fill(Color::WHITE)
            .opacity(if *open { 1.0 } else { 0.1 })
            .opacity_motion(rune::Anim::new(rune::Curve::linear(0.66)));
        col().size(400.0, 360.0).scroll(ScrollSpec::stick_bottom()).child(
            col().key("stack").w_full().whole_rows().growth(GrowthSpec::default())
                .child(el().w_full().h(500.0)).child(pair).child(fold).child(fade),
        )
    }

    for (scale, pad) in [(1.25, 0.0), (1.5, 0.0), (2.0, 0.0), (2.0, 12.0), (1.5, 13.0), (2.0, 12.25), (2.0, 12.125)] {
        let mut rt = Runtime::new((false, pad), view, (400.0, 360.0), Env::new(true, scale));
        rt.set_system_reduced_motion(reduced);
        if outlines {
            rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
            rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
        } else {
            rt.set_font_smoothing(rune::FontSmoothing::On);
        }
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        if pad > 0.0 {
            rt.update(move |_, tx| tx.scroll_to_instant("inner", 0.0, pad));
            rt.frame(0.0);
        }
        assert_eq!(rt.scroll_offset_f64("inner"), Some((0.0, f64::from(pad))));
        let mut fractional = false;
        for (open, frames) in [(true, 145), (false, 145), (true, 20), (false, 145)] {
            rt.update(move |s, _| s.0 = open);
            for f in 0..frames {
                rt.frame(1.0 / 120.0);
                assert_eq!(rt.paint_keep_mismatches(), 0);
                // With atlas text the rect alone misses quarter-pixel turns: compare
                // mask page and UV as well as placement and both clip edges.
                let mut lines = [vec![], vec![]];
                for i in rt.instances.iter().filter(|i| i.kind() == Some(Kind::Glyph)).map(|&i| resolve_spatial(&rt, i)) {
                    // Outline padding can extend left of the column boundary.
                    let side = usize::from(i.clip[0] > 90.0 * scale);
                    // Padding and negative scroll both round half up at rest. The
                    // resulting one-pixel separation must stay constant in flight.
                    let dy = if side == 1 && (pad * scale).fract() == 0.5 { 1.0 } else { 0.0 };
                    lines[side].push((i.rect[1] - dy, i.params[2], i.uv, i.clip[1] - dy, i.clip[3] - dy));
                    fractional |= i.clip[1].fract() != 0.0;
                }
                assert!(!lines[0].is_empty());
                assert_eq!(lines[0], lines[1], "outlines={outlines} reduced={reduced} scale={scale} pad={pad} open={open} frame={f}");
            }
        }
        assert_eq!(fractional, outlines && !reduced, "unexpected scroll mode at {scale}x, pad={pad}");
    }
}

/// The inner viewport just stopped at a fractional offset. Starting a fold
/// should finish its correction on the same line as the stationary sibling.
#[test]
fn a_fold_carries_an_inner_scroll_that_is_still_settling() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    enum Stack { Pinned, AboveFold, BelowFold, Standalone, Collapse }
    use Stack::*;
    fn view(&(open, kind): &(bool, Stack), _: &mut Cx<(bool, Stack)>) -> El {
        let line = || col().size(180.0, 28.0).clip_soft(0.0).child(text("Shell command").color(Color::WHITE));
        let pair = row().key("pair").w_full().h(40.0).child(line()).child(
            col().key("inner").size(180.0, 40.0).scroll(ScrollSpec::default())
                .child(col().w_full().pt(12.25).child(line()).child(el().h(80.0))),
        );
        let height = match kind {
            Collapse => if open { 600.0 } else { 0.0 },
            _ => if open { 124.0 } else { 4.25 },
        };
        let fold = col().key("fold").instant_changes().w_full().fold_glide(rune::Spring::new(0.55, 0.0))
            .child(el().key("hdr").w_full().h(28.0).sticky_top(0.0))
            .child(el().instant_changes().w_full().h(height));
        let stack = col().key("stack").w_full().whole_rows().growth(GrowthSpec::default());
        let content = match kind {
            Pinned => stack.child(el().h(500.0)).child(pair).child(fold).child(el().h(12.0)),
            AboveFold => stack.child(el().h(52.0)).child(pair).child(fold).child(el().h(500.0)),
            BelowFold => stack.child(el().h(52.0)).child(fold).child(pair).child(el().h(500.0)),
            Standalone => stack.child(el().h(52.0)).child(fold).child(pair).child(el().h(50.0)),
            Collapse => stack.child(el().h(500.0)).child(fold).child(pair).child(el().h(40.0)),
        };
        let outer = col().key("outer").size(400.0, 360.0);
        if kind == Standalone { return outer.child(content); }
        outer.scroll(ScrollSpec { stick_bottom: matches!(kind, Pinned | Collapse) }).child(content)
    }

    let check = |kind: Stack, moving: bool, pan: bool| {
        let mut rt = Runtime::new((kind == Collapse, kind), view, (400.0, 360.0), Env::new(true, 2.0));
        rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        let dt = 1.0 / 120.0;
        if kind == Collapse {
            rt.update(|_, tx| tx.scroll_to_y("outer", 828.0));
            for _ in 0..12 { rt.frame(dt); }
        }
        rt.update(|_, tx| tx.scroll_to("inner", 0.0, 12.25));
        for _ in 0..180 {
            rt.frame(dt);
            if moving || rt.scroll_offset_f64("inner") == Some((0.0, 12.25)) { break; }
        }
        if !moving { for _ in 0..3 { rt.frame(dt); } }
        let lines = |rt: &Runtime<(bool, Stack)>| [false, true].map(|right| {
            rt.instances.iter()
                .filter(|i| i.kind() == Some(Kind::Glyph))
                .map(|&i| resolve_spatial(rt, i))
                .find(|i| (i.clip[0] > 180.0) == right)
                .unwrap().rect[1] - if right { 1.0 } else { 0.0 }
        });
        if !moving {
            let [a, b] = lines(&rt);
            assert!((a - b).abs() > 0.1, "not settling: {a} vs {b}");
        }
        rt.update(|s, tx| {
            s.0 = !s.0;
            if kind == Collapse { tx.keep_on_screen("hdr"); tx.animated(); }
        });
        let mut checked = 0;
        for k in 0..145 {
            if pan && (7..12).contains(&k) { rt.wheel(60.0, 50.0, 0.3); }
            rt.frame(dt);
            if rt.scroll_offset_f64("inner") != Some((0.0, 12.25)) { continue; }
            checked += 1;
            let [a, b] = lines(&rt);
            assert!((a - b).abs() <= 0.01, "stack={kind:?} pan={pan} frame={k}: {a} vs {b}");
            assert_eq!(rt.paint_keep_mismatches(), 0);
        }
        assert!(checked >= 90, "inner failed to land during the fold");
    };
    for kind in [Pinned, AboveFold, BelowFold, Standalone, Collapse] {
        check(kind, false, false);
    }
    for kind in [AboveFold, BelowFold] { check(kind, true, false); }
    // A slow wheel interrupts a pinned opening or a held collapse. Both
    // strings should move together, including when the shrinking end
    // catches up with the viewport and when the hand lets go.
    for kind in [Pinned, Collapse] { check(kind, false, true); }
}

#[test]
fn a_nested_scroll_can_finish_settling_before_its_parent() {
    let mut rt = Runtime::new((), nested_xy_view, (360.0, 300.0), Env::new(true, 2.0));
    rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let dt = 1.0 / 120.0;
    rt.update(|_, tx| tx.scroll_to("outer", 0.0, 12.25));
    for _ in 0..180 { rt.frame(dt); }
    rt.update(|_, tx| tx.scroll_to("inner", 0.0, 13.0));
    for _ in 0..180 {
        rt.frame(dt);
        if rt.scroll_offset_f64("inner") == Some((0.0, 13.0)) { break; }
    }
    for _ in 0..3 { rt.frame(dt); }
    rt.wheel(300.0, 160.0, 0.21875);
    let mut last = f32::INFINITY;
    for frame in 0..30 {
        rt.frame(dt);
        let error = (rect_for_fill(&rt)[1] - 250.0).abs();
        assert!(error <= last + 0.001, "frame {frame}: left the resting pixel: {last} -> {error}");
        assert_eq!(rt.paint_keep_mismatches(), 0);
        last = error;
    }
    assert_eq!(last, 0.0);
}

fn nested_xy_view(_: &(), _: &mut Cx<()>) -> El {
    let content = col().size(420.0, 420.0).pt(150.0).pl(80.0)
        .child(el().size(16.0, 16.0).fill(Color::WHITE));
    let inner = col().key("inner").size(200.0, 200.0).scroll_xy().child(content);
    col().key("outer").size(360.0, 300.0).scroll(ScrollSpec { stick_bottom: false })
        .child(col().w_full().child(inner).child(el().h(500.0)))
}

#[test]
fn subpixel_outer_pan_preserves_an_inner_settle_on_the_same_pixel_phase() {
    let mut rt = Runtime::new((), nested_xy_view, (360.0, 300.0), Env::new(true, 2.0));
    rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let dt = 1.0 / 120.0;
    rt.update(|_, tx| tx.scroll_to("outer", 0.0, 12.25));
    for _ in 0..180 { rt.frame(dt); }
    rt.update(|_, tx| tx.scroll_to("inner", 0.0, 13.0));
    for _ in 0..180 {
        rt.frame(dt);
        if rt.scroll_offset_f64("inner") == Some((0.0, 13.0)) { break; }
    }
    for _ in 0..3 { rt.frame(dt); }
    // Same half-pixel rest target for both viewports. The child hasn't got there yet.
    let raw = 300.0 - (12.25 + 13.0) * 2.0;
    let y0 = rect_for_fill(&rt)[1];
    let correction = y0 - raw;
    assert!(correction.abs() < 0.3 && correction.abs() > 0.001, "no settle: {y0}");
    rt.wheel(300.0, 160.0, -0.125);
    rt.frame(dt);
    let y1 = rect_for_fill(&rt)[1];
    // A quarter pixel of travel releases a quarter of the current correction.
    let expected = raw - 0.25 + 0.75 * correction;
    assert!((y1 - expected).abs() < 0.02, "inner snapped: {y0} -> {y1}, expected {expected}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    for _ in 0..30 { rt.frame(dt); }
    assert_eq!(rect_for_fill(&rt)[1], (raw - 0.25).round());
}

#[test]
fn outer_scroll_takes_over_settling_inner_y_only() {
    // Both inner axes land on half pixels. Interrupt their 80 ms settle
    // with an outer pan, an instant notch, or a fast wheel ease.
    for (glide, pan) in [(false, Some(2.0)), (false, Some(2.125)), (false, Some(2.25)), (false, None), (true, None)] {
        let mut rt = Runtime::new((), nested_xy_view, (360.0, 300.0), Env::new(true, 2.0));
        rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
        rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
        rt.set_paint_keep_strict(true);
        rt.set_wheel_glide(glide);
        rt.set_wheel_curve(rune::WheelCurve::Chromium);
        rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to("inner", 13.25, 13.25));
        let dt = 1.0 / 120.0;
        for _ in 0..180 {
            rt.frame(dt);
            if rt.scroll_offset_f64("inner") == Some((13.25, 13.25)) { break; }
        }
        for _ in 0..3 { rt.frame(dt); }
        let [x0, y0, ..] = rect_for_fill(&rt);
        assert!(x0.fract() != 0.0 && y0.fract() != 0.0);
        if let Some(dy) = pan {
            rt.wheel(300.0, 160.0, -dy);
        } else {
            rt.wheel_event(rune::WheelEvent::new(0.0, -100.0).at(300.0, 160.0).notch(true));
        }
        let mut last = y0;
        for f in 0..16 {
            rt.frame(dt);
            let [x, y, ..] = rect_for_fill(&rt);
            assert_eq!(rt.paint_keep_mismatches(), 0);
            assert_eq!(rt.scroll_offset_f64("inner"), Some((13.25, 13.25)));
            if f == 0 { assert!(x > x0 && x < x0.ceil(), "X settle interrupted: {x0} -> {x}"); }
            if let Some(dy) = pan {
                // The outer pan can land exactly while the child is half a pixel
                // out, or vice versa. Only the combined position determines rest.
                let raw = 300.0 - (13.25 + dy) * 2.0;
                let target = raw.round();
                if f == 0 {
                    assert_eq!(y, raw);
                } else {
                    assert!((y - last).abs() < 0.1, "dy={dy} frame={f} y={last} -> {y}");
                    assert!((last.min(target)..=last.max(target)).contains(&y));
                }
                if f == 15 { assert_eq!(y, target); }
            } else {
                // Chromium accelerates through the fast-snap threshold on the third tick.
                if !glide || f >= 2 { assert_eq!(y.fract(), 0.0, "glide={glide} frame={f} y={y}"); }
            }
            last = y;
        }
        if pan.is_none() { assert!(last < y0 - 4.0); }
    }
}

#[test]
fn pinned_viewport_tracks_presented_bottom() {
    fn view(tall: &bool, _: &mut Cx<bool>) -> El {
        let rows = col().w_full().child(el().h(500.0)).child(el().size(24.0, 18.0).fill(Color::WHITE));
        col().size(300.0, 300.0).child(
            col().key("pin").w_full().h(if *tall { 240.0 } else { 160.0 })
                .reflow_motion(rune::Curve::linear(0.25)).scroll(ScrollSpec::stick_bottom()).child(rows),
        )
    }
    let mut rt = Runtime::new(false, view, (300.0, 300.0), Env::new(true, 2.0));
    rt.set_font_smoothing(rune::FontSmoothing::WindfoilChromium);
    rt.text.atlas.outlines.set_support(rune::text::outline::Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.update(|s, _| *s = true);
    for f in 0..42 {
        rt.frame(1.0 / 120.0);
        let [_, y, _, h] = rect_for_fill(&rt);
        // No wheel or growth stack: only the pinned viewport's animated height moves the row.
        let bottom = 320.0 + 160.0 * ((f + 1) as f32 / 30.0).min(1.0);
        assert!((y + h - bottom).abs() < 0.02, "frame={f} bottom={bottom} row={}", y + h);
        assert_eq!(rt.paint_keep_mismatches(), 0);
    }
}

#[test]
fn held_short_stack_is_pixel_snapped_at_rest() {
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let rows = col().w_full().h(199.7).child(el().size(32.0, 16.0).fill(Color::WHITE));
        col().size(300.0, 300.0)
            .child(col().key("short").size(200.0, 200.0).scroll(ScrollSpec::stick_bottom()).child(rows))
            .child(el().key(format!("tick{tick}")).size(2.0, 2.0).transition(rune::Transition::none()))
    }
    for (scale, expected) in [(1.5, 0.0), (2.0, 1.0)] {
        let mut rt = Runtime::new(0, view, (300.0, 300.0), Env::new(true, scale));
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        // Repaint after the first frame arms the bottom hold. The 0.3 pt gap
        // places the rows but is not a running animation.
        for k in 1..=3 {
            rt.update(move |tick, _| *tick = k);
            rt.frame(1.0 / 120.0);
            assert_eq!(rt.paint_keep_mismatches(), 0);
            assert_eq!(rt.scroll_offset_f64("short"), Some((0.0, 0.0)));
            assert_eq!(rect_for_fill(&rt)[1], expected, "scale={scale} frame={k}");
        }
    }
}
