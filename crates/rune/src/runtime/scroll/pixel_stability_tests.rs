//! Cross-scale Pixel Stability Torture Matrix: asserts zero ±1 device-pixel jitter on every
//! single frame (never skipping mid-flight animation frames) across fractional device scales for:
//! 1. Non-overflowing pinned `fold_glide` expand, collapse, and rapid mid-flight reversal.
//! 2. Boundary-crossing pinned `fold_glide` (`max: 0 -> >0` and `>0 -> 0`).
//! 3. Overflowing pinned `fold_glide` (every mid-flight frame, tail held stationary at bottom).
//! 4. Detached `keep_on_screen` fold expand and collapse.
//! 5. `motion_gate`'s `pixel-jitter` rule (both positive detection and zero-finding verification).

use crate::motion_gate::{self, Run};
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row, text};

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

fn rect_for_fill<S: 'static>(rt: &Runtime<S>) -> [f32; 4] {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && i.fill[3] > 0.5)
        .map(|i| i.rect)
        .expect("expected filled bubble rect")
}

fn glyphs_in_band<S: 'static>(rt: &Runtime<S>, y0: f32, y1: f32) -> Vec<f32> {
    rt.instances
        .iter()
        .filter(|i| i.params[1] == KIND_GLYPH && i.rect[1] >= y0 && i.rect[1] <= y1)
        .map(|i| i.rect[1])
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
fn motion_gate_pixel_jitter_rule_catches_stationary_glyph_and_box_shifts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(400.0, 200.0)
            .child(text("Steady").key("label").color(Color::WHITE))
            .child(el().key("card").size(80.0, 24.0).fill(Color::WHITE))
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.5));
    rt.core_mut().enable_paint_rank();
    rt.frame(0.0);
    let els = rt.elements();
    let label_path = els.iter().find(|e| e.key.as_deref() == Some("label")).unwrap().path.clone();
    let card_path = els.iter().find(|e| e.key.as_deref() == Some("card")).unwrap().path.clone();
    let base_paints = rt.core().paints();

    // 1. Glyph bounds shift, 2. interior glyph hash shift (same outer bounds), 3. box shift.
    let mut rec = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec.start = 0;
    for step in 0..4usize {
        rec.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 2
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some((ref mut g, _, ref mut h)) = p.glyph_px
        {
            g[1] += 1.0;
            g[3] += 1.0;
            *h ^= 0x55AA;
        }
        if step == 2
            && let Some(p) = paints.get_mut(&(card_path.clone(), false))
            && let Some(ref mut b) = p.box_px
        {
            b[1] += 1.0;
            b[3] += 1.0;
        }
        rec.sample_with(&els, Some(&paints));
    }
    let findings: Vec<_> = motion_gate::check(&rec)
        .into_iter()
        .filter(|f| f.kind == "pixel-jitter")
        .collect();
    assert_eq!(findings.len(), 2, "expected glyph + box pixel-jitter findings, got {findings:?}");
    assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("glyph")), "{findings:?}");
    assert!(findings.iter().any(|f| f.frame == 2 && f.detail.contains("box")), "{findings:?}");

    // Interior glyph shift (same outer bounds, different per-glyph hash).
    let mut rec_h = motion_gate::Recording::new((400.0, 200.0), 60.0);
    rec_h.start = 0;
    for step in 0..3usize {
        rec_h.commits(false, 0);
        let mut paints = base_paints.clone();
        if step == 1
            && let Some(p) = paints.get_mut(&(label_path.clone(), false))
            && let Some((_, _, ref mut h)) = p.glyph_px
        {
            *h ^= 0xDEAD_BEEF;
        }
        rec_h.sample_with(&els, Some(&paints));
    }
    let interior: Vec<_> = motion_gate::check(&rec_h)
        .into_iter()
        .filter(|f| f.kind == "pixel-jitter")
        .collect();
    assert_eq!(interior.len(), 1, "expected interior glyph hash finding, got {interior:?}");
    assert!(interior[0].detail.contains("interior glyph"), "{}", interior[0].detail);
}
