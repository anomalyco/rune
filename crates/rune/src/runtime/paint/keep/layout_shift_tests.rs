//! Deterministic parity and fail-closed unit tests for rigid horizontal layout-translation
//! `PaintKeep` reuse (`RUNE-2`):
//! 1. 62-frame horizontal spring side-panel slide + multi-paragraph Markdown preview across
//!    `1.0x`, `1.25x`, `1.5x`, and `2.0x` (strict/copied/fresh bit-exact parity, hit picking, `shifted_hits > 0`).
//! 2. `.motion_snaps()` & discrete splitter drag 100% reuse across integer steps.
//! 3. Gliding `snap_parent` retention past `KEEP = 120` frames (`>= 140` frames) + mid-flight reverse retarget (`260 -> 80 pt`).
//! 4. Fail-closed counterexamples: sub-pixel `HAS_ATLAS_GLYPH`, fractional target `0.0 -> 240.37 pt`,
//!    40 px child moving off-center inside stationary 101 px parent (`39 -> 40 px`), `press_fill`
//!    instantaneous release, outer clip/viewport/soft-fade/rounded-corner crossings, offscreen
//!    siblings, and child with concurrent own hover/opacity/offset spring while sibling cards reuse.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use crate::render::Instance;
use crate::text::outline::Support;
use crate::{Color, Cx, El, Env, FontSmoothing, Runtime, Spring, TextStyle, col, el, row, text};

pub(super) fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .find_slot(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

#[inline(never)] pub(super) fn make_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    vp: (f32, f32),
    scale: f32,
    outline_gliding: bool,
) -> [Box<Runtime<S>>; 3] {
    let mut rts = [(); 3].map(|_| Box::new(Runtime::new(state.clone(), view, vp, Env::new(true, scale))));
    for r in &mut rts {
        r.set_system_reduced_motion(false);
        r.set_font_smoothing(FontSmoothing::WindfoilChromium);
        r.text.atlas.outlines.set_support(Support::Drawn);
        if !outline_gliding {
            r.set_outline_gliding(false);
        }
        r.frame(0.0);
    }
    rts[0].set_paint_keep_strict(true);
    rts[1].set_paint_keep_copies(true);
    rts
}

pub(super) fn step_triple<S: 'static>(rts: &mut [Box<Runtime<S>>; 3], dt: f64) -> bool {
    rts[0].frame(dt);
    let moving = rts[1].frame(dt);
    rts[2].paint.keep.or_insert().off_once = true;
    rts[2].frame(dt);
    moving
}

fn rect_bits_eq(a: [f32; 4], b: [f32; 4]) -> bool {
    a.map(f32::to_bits) == b.map(f32::to_bits)
}

pub(super) fn assert_triple_parity<S: 'static>(rts: &[Box<Runtime<S>>; 3], label: &str) {
    let [strict, copied, fresh] = rts;
    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(copied.instances.len(), fresh.instances.len(), "{label}: instance count differs");
    assert_eq!(a, b, "{label}: copied instances are not byte-identical to fresh");

    assert_eq!(copied.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, (h1, h2)) in copied.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(h1.0, h2.0, "{label}: hit[{idx}] id differs");
        assert!(rect_bits_eq(h1.1, h2.1), "{label}: hit[{idx}] rect differs: {:?} vs {:?}", h1.1, h2.1);
    }
    assert_eq!(copied.hit.wheel_hits.len(), fresh.hit.wheel_hits.len(), "{label}: wheel hit count differs");
    for (idx, (w1, w2)) in copied.hit.wheel_hits.iter().zip(&fresh.hit.wheel_hits).enumerate() {
        assert_eq!(w1.0, w2.0, "{label}: wheel[{idx}] id differs");
        assert!(rect_bits_eq(w1.1, w2.1), "{label}: wheel[{idx}] rect differs: {:?} vs {:?}", w1.1, w2.1);
    }
    assert_eq!(copied.hit.overlay_hits.len(), fresh.hit.overlay_hits.len(), "{label}: overlay hit count differs");
    for (idx, (&o1, &o2)) in copied.hit.overlay_hits.iter().zip(&fresh.hit.overlay_hits).enumerate() {
        assert!(rect_bits_eq(o1, o2), "{label}: overlay[{idx}] differs: {o1:?} vs {o2:?}");
    }
    assert_eq!(copied.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(copied.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in copied.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert!(rect_bits_eq(d1, d2), "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}");
    }
    for idx in 0..copied.paint.inh_scratch.len() {
        let c1 = copied.paint.inh_cold_of(&copied.paint.inh_scratch[idx]);
        let c2 = fresh.paint.inh_cold_of(&fresh.paint.inh_scratch[idx]);
        let sp_eq = match (c1.snap_parent, c2.snap_parent) {
            (Some(x), Some(y)) => x.eq_bits(&y),
            (None, None) => true,
            _ => false,
        };
        assert!(sp_eq, "{label}: node {idx} snap_parent diverged");
        assert_eq!(c1.rounded, c2.rounded, "{label}: node {idx} rounded clip diverged");
    }
}

// ---------------------------------------------------------------------------
// Suite 1: 62-frame horizontal spring side-panel slide + Markdown preview
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct PanelState {
    sidebar_w: f32,
    clicks: Vec<usize>,
}

fn panel_markdown_view(s: &PanelState, _: &mut Cx<PanelState>) -> El {
    let mut doc = col().key("md-doc").w(640.0).gap(10.0);
    doc = doc.child(
        col()
            .key("md-header")
            .w(640.0)
            .px(12.0).py(12.0)
            .radius(8.0)
            .fill(rgb(0.16, 0.19, 0.24))
            .border(1.0, rgb(0.28, 0.32, 0.40))
            .gap(6.0)
            .child(
                text("Architecture Notes — Rigid Horizontal PaintKeep Reuse")
                    .font(TextStyle::new(16.0, 600.0))
                    .color(Color::WHITE),
            )
            .child(
                row()
                    .key("md-action-btn")
                    .size(140.0, 32.0)
                    .radius(6.0)
                    .fill(rgb(0.22, 0.46, 0.86))
                    .on_press(|st: &mut PanelState| st.clicks.push(1))
                    .child(text("Run Action").font(TextStyle::new(13.0, 500.0)).color(Color::WHITE)),
            ),
    );
    for p in 0..4 {
        doc = doc.child(
            col()
                .key(format!("md-para-{p}"))
                .w(640.0)
                .px(10.0).py(10.0)
                .radius(6.0)
                .fill(rgb(0.13, 0.15, 0.19))
                .child(
                    text(format!(
                        "Paragraph {p}: Sliding side panels translate nested multi-paragraph Markdown \
                         previews horizontally without changing content layout width, enabling rigid \
                         PaintKeep subtree reuse across every spring animation frame."
                    ))
                    .font(TextStyle::new(13.0, 400.0))
                    .color(rgb(0.90, 0.92, 0.96)),
                ),
        );
    }
    row()
        .w(1200.0)
        .h(700.0)
        .fill(rgb(0.08, 0.09, 0.11))
        .child(
            el().key("sidebar")
                .w(s.sidebar_w)
                .h(700.0)
                .motion(Spring::new(0.42, 0.0))
                .fill(rgb(0.12, 0.14, 0.18)),
        )
        .child(
            col()
                .key("preview-pane")
                .w(680.0)
                .h(700.0)
                .px(20.0).py(20.0)
                .motion(Spring::new(0.42, 0.0))
                .fill(rgb(0.10, 0.11, 0.14))
                .child(doc),
        )
}

#[test]
fn suite1_horizontal_spring_panel_slide_markdown_parity_and_picking() {
    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut rts = make_triple(
            PanelState { sidebar_w: 0.0, clicks: Vec::new() },
            panel_markdown_view,
            (1200.0, 700.0),
            scale,
            true,
        );
        for r in &mut rts {
            r.update(|s, _| s.sidebar_w = 240.0);
        }
        let mut picked = false;
        for step in 1..=62 {
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("suite1 scale={scale} step={step}");
            assert_triple_parity(&rts, &label);
            if step == 18 {
                let btn = node_idx(&rts[1], "md-action-btn");
                let r = rts[1].paint.drawn[btn];
                assert!(r[0] > 20.0, "{label}: button must have slid right, got {r:?}");
                let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
                for rt in &mut rts {
                    rt.pointer_move(cx, cy);
                    rt.pointer_down(cx, cy);
                    rt.pointer_up(cx, cy);
                }
                step_triple(&mut rts, 0.0);
                assert_triple_parity(&rts, &format!("{label} post-click"));
                assert_eq!(rts[0].state.clicks, vec![1], "{label}: strict hit picking missed sliding button");
                assert_eq!(rts[1].state.clicks, vec![1], "{label}: copied hit picking missed sliding button");
                assert_eq!(rts[2].state.clicks, vec![1], "{label}: fresh hit picking missed sliding button");
                picked = true;
            }
        }
        assert!(picked, "scale={scale}: mid-flight click did not execute");
        assert!(
            rts[1].paint.keep.or_init().stats.shifted_hits > 0,
            "scale={scale}: expected shifted_hits > 0 during 62-frame horizontal spring slide"
        );
    }
}

// ---------------------------------------------------------------------------
// Suite 2: `.motion_snaps()` & discrete splitter drag across integer steps
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct SplitState {
    left_w: f32,
    use_spring: bool,
}

fn splitter_view(s: &SplitState, _: &mut Cx<SplitState>) -> El {
    let spr = if s.use_spring { Spring::new(0.35, 0.0) } else { Spring::NONE };
    let cards = crate::memo("split-cards", (), || {
        let mut stack = col().key("split-cards").w(480.0).gap(10.0);
        for c in 0..4 {
            stack = stack.child(
                col()
                    .key(format!("split-card-{c}"))
                    .w(480.0)
                    .px(12.0).py(12.0)
                    .radius(6.0)
                    .fill(rgb(0.18, 0.21, 0.27))
                    .border(1.0, rgb(0.30, 0.34, 0.42))
                    .child(
                        text(format!("Splitter Card {c} — crisp integer-pixel step reuse"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
            );
        }
        stack
    });
    let pane = col()
        .key("split-right")
        .w(520.0)
        .h(480.0)
        .px(16.0).py(16.0)
        .motion(spr)
        .motion_snaps()
        .fill(rgb(0.11, 0.13, 0.17))
        .child(cards);
    row()
        .w(1000.0)
        .h(480.0)
        .child(el().key("split-left").w(s.left_w).h(480.0).motion(spr).fill(rgb(0.15, 0.17, 0.21)))
        .child(pane)
}

#[test]
fn suite2_motion_snaps_and_discrete_splitter_integer_steps() {
    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let mut rts = make_triple(
            SplitState { left_w: 160.0, use_spring: false },
            splitter_view,
            (1000.0, 480.0),
            scale,
            false,
        );
        for step in 1..=8 {
            let before = rts[1].paint.keep.or_init().stats.shifted_hits;
            for r in &mut rts {
                r.update(|s, _| s.left_w += 8.0);
            }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("suite2-discrete scale={scale} step={step}");
            assert_triple_parity(&rts, &label);
            assert!(
                rts[1].paint.keep.or_init().stats.shifted_hits > before,
                "{label}: every discrete integer splitter step must reuse via shifted_hits"
            );
        }
        let mut spr_rts = make_triple(
            SplitState { left_w: 160.0, use_spring: true },
            splitter_view,
            (1000.0, 480.0),
            scale,
            false,
        );
        for r in &mut spr_rts {
            r.update(|s, _| s.left_w = 320.0);
        }
        for step in 1..=40 {
            step_triple(&mut spr_rts, 1.0 / 60.0);
            assert_triple_parity(&spr_rts, &format!("suite2-motion-snaps scale={scale} step={step}"));
        }
    }
}

// ---------------------------------------------------------------------------
// Suite 3: Gliding `snap_parent` past KEEP = 120 frames + mid-flight retarget
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct LongGlideState {
    shift_x: f32,
}

fn long_glide_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
    let spr = Spring::new(2.8, 0.0);
    row()
        .w(900.0)
        .h(300.0)
        .child(el().key("spacer").w(s.shift_x).h(300.0).motion(spr))
        .child(
            col()
                .key("carrier")
                .w(420.0)
                .h(260.0)
                .px(16.0).py(16.0)
                .motion(spr)
                .fill(rgb(0.14, 0.16, 0.20))
                .child(
                    col()
                        .key("framed-parent")
                        .size(200.0, 120.0)
                        .px(20.0).py(20.0)
                        .radius(8.0)
                        .fill(rgb(0.20, 0.25, 0.34))
                        .border(1.0, rgb(0.36, 0.42, 0.54))
                        .child(
                            el().key("centred-child")
                                .size(160.0, 80.0)
                                .radius(4.0)
                                .fill(rgb(0.32, 0.58, 0.88)),
                        ),
                ),
        )
}

#[test]
fn suite3_gliding_snap_parent_retention_past_keep_120_and_reverse_retarget() {
    let mut rts = make_triple(
        LongGlideState { shift_x: 0.0 },
        long_glide_view,
        (900.0, 300.0),
        1.25,
        true,
    );
    for r in &mut rts {
        r.update(|s, _| s.shift_x = 260.0);
    }
    let parent_idx = node_idx(&rts[1], "framed-parent");
    let parent_id = rts[1].tree.node(parent_idx).id;

    // Run 145 forward frames (>= 140, well past Glides::KEEP = 120).
    for step in 1..=145 {
        step_triple(&mut rts, 1.0 / 120.0);
        assert_triple_parity(&rts, &format!("suite3-forward step={step}"));
    }
    assert!(rts[1].paint.keep.or_init().stats.shifted_hits > 0, "suite3: expected layout-shift reuse past 140 frames");
    assert!(
        rts[1].paint.pixel_snap.or_init().node_gliding(parent_id),
        "suite3: gliding snap_parent must remain alive past KEEP=120 frames"
    );

    for r in &mut rts {
        r.update(|s, _| s.shift_x = 80.0);
    }
    for step in 1..=65 {
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("suite3-reverse step={step}"));
    }
}

// ---------------------------------------------------------------------------
// Suite 4: Fail-closed counterexamples
// ---------------------------------------------------------------------------

#[derive(Clone)]
struct CounterState {
    offset_w: f32,
    card_alpha: f32,
    card_off: f32,
}

#[test]
fn suite4_fail_closed_subpixel_atlas_and_fractional_target() {
    // (a) Sub-pixel HAS_ATLAS_GLYPH (outline gliding disabled) must decline reuse on fractional steps.
    fn atlas_text_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.42, 0.0);
        row()
            .w(900.0)
            .h(200.0)
            .child(el().key("a-spacer").w(s.shift_x).h(200.0).motion(spr))
            .child(
                col()
                    .key("a-pane")
                    .w(420.0)
                    .h(160.0)
                    .px(12.0).py(12.0)
                    .motion(spr)
                    .fill(rgb(0.12, 0.14, 0.18))
                    .child(
                        text("Subpixel atlas text must fail closed during fractional spring slides.")
                            .key("a-text")
                            .font(TextStyle::new(14.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
    }
    let mut atlas_rts = make_triple(
        LongGlideState { shift_x: 0.0 },
        atlas_text_view,
        (900.0, 200.0),
        1.0,
        false,
    );
    for r in &mut atlas_rts {
        r.update(|s, _| s.shift_x = 240.0);
    }
    let text_idx = node_idx(&atlas_rts[1], "a-text");
    let mut frac_steps = 0usize;
    for step in 1..=25 {
        let prev_x = atlas_rts[1].paint.drawn[text_idx][0];
        let before_hits = atlas_rts[1].paint.keep.or_init().stats.shifted_hits;
        step_triple(&mut atlas_rts, 1.0 / 60.0);
        let label = format!("suite4a-atlas step={step}");
        assert_triple_parity(&atlas_rts, &label);
        let ddx = atlas_rts[1].paint.drawn[text_idx][0] - prev_x;
        if ddx != ddx.trunc() {
            frac_steps += 1;
            assert_eq!(
                atlas_rts[1].paint.keep.or_init().stats.shifted_hits, before_hits,
                "{label}: fractional HAS_ATLAS_GLYPH step must fail closed (shifted_hits delta == 0)"
            );
        }
    }
    assert!(frac_steps >= 10, "suite4a: expected >= 10 fractional steps, got {frac_steps}");

    // (b) Fractional target width change 300.0 -> 300.37 pt diverges edge spans -> 0 shifted_hits.
    fn frac_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.4, 0.0);
        row()
            .w(900.0)
            .h(240.0)
            .child(el().key("f-spacer").w(if s.shift_x > 300.0 { 240.0 } else { 0.0 }).h(240.0).motion(spr))
            .child(
                col()
                    .key("f-pane")
                    .w(s.shift_x + 24.0)
                    .h(200.0)
                    .px(12.0).py(12.0)
                    .motion(spr)
                    .fill(rgb(0.14, 0.16, 0.20))
                    .child(
                        col()
                            .key("f-card")
                            .w_full()
                            .h(120.0)
                            .motion(spr)
                            .fill(rgb(0.22, 0.26, 0.34))
                            .child(el().key("f-inner").w_full().h(40.0).motion(spr).fill(rgb(0.4, 0.7, 0.9))),
                    ),
            )
    }
    let mut frac_rts = make_triple(
        LongGlideState { shift_x: 300.0 },
        frac_view,
        (900.0, 240.0),
        1.0,
        true,
    );
    for r in &mut frac_rts {
        r.update(|s, _| s.shift_x = 300.37);
    }
    for step in 1..=30 {
        step_triple(&mut frac_rts, 1.0 / 60.0);
        assert_triple_parity(&frac_rts, &format!("suite4b-frac step={step}"));
    }
    assert_eq!(
        frac_rts[1].paint.keep.or_init().stats.shifted_hits, 0,
        "suite4b: fractional 300.0 -> 300.37 pt width change must fail closed with 0 shifted_hits"
    );
}

#[test]
fn suite4_fail_closed_offcenter_snap_parent_and_press_fill_release() {
    // Counterexample 1: 40 px child moving off-center inside a stationary 101 px framing parent
    // changes its snapped width from 39 px (centered) to 40 px (off-center) -> must fail closed.
    fn offcenter_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let child = crate::memo("c40", (), || {
            el().key("c40").size(40.0, 20.0).fill(rgb(0.30, 0.60, 0.90))
        });
        el().w_full().h_full().child(
            row()
                .key("p101")
                .size(101.0, 60.0)
                .fill(rgb(0.16, 0.18, 0.22))
                .child(el().key("pad").w(s.shift_x).h(20.0))
                .child(child),
        )
    }
    let mut oc_rts = make_triple(
        LongGlideState { shift_x: 30.5 },
        offcenter_view,
        (200.0, 100.0),
        1.0,
        false,
    );
    assert_eq!(oc_rts[1].instances.last().unwrap().rect[2], 39.0, "centered 40 px child in 101 px parent must snap to 39 px");
    for r in &mut oc_rts {
        r.update(|s, tx| { tx.instant(); s.shift_x = 40.5; });
    }
    step_triple(&mut oc_rts, 1.0 / 60.0);
    assert_triple_parity(&oc_rts, "suite4-offcenter-snap-parent");
    assert_eq!(oc_rts[1].instances.last().unwrap().rect[2], 40.0, "off-center 40 px child must repaint at 40 px width");
    assert_eq!(
        oc_rts[1].paint.keep.or_init().stats.shifted_hits, 0,
        "child moving relative to stationary framing parent must fail closed with 0 shifted_hits"
    );

    // Counterexample 2: previously pressed `press_fill` (without `press_color`) instantaneously
    // released while shifting must fail closed and never replay the stale pressed fill.
    fn press_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let btn = crate::memo("press-btn", (), || {
            el().key("press-btn")
                .size(120.0, 40.0)
                .fill(rgb(0.20, 0.35, 0.75))
                .press_fill(rgb(0.90, 0.20, 0.20))
                .press_motion(Spring::NONE, Spring::NONE)
                .on_press(|_: &mut LongGlideState| {})
        });
        row()
            .w(400.0)
            .h(120.0)
            .child(el().key("p-pad").w(s.shift_x).h(120.0).motion(Spring::NONE))
            .child(col().key("p-wrap").w(200.0).h(120.0).px(10.0).py(10.0).motion(Spring::NONE).child(btn))
    }
    let mut pr_rts = make_triple(
        LongGlideState { shift_x: 20.0 },
        press_view,
        (400.0, 120.0),
        1.0,
        false,
    );
    let btn_idx = node_idx(&pr_rts[1], "press-btn");
    let r = pr_rts[1].paint.drawn[btn_idx];
    let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
    for rt in &mut pr_rts {
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
    }
    step_triple(&mut pr_rts, 0.0);
    assert_triple_parity(&pr_rts, "suite4-press-down");

    // Release pointer AND shift by +8 pt in the same frame: must fail closed (no stale red fill).
    let hits_before_release = pr_rts[1].paint.keep.or_init().stats.shifted_hits;
    for rt in &mut pr_rts {
        rt.pointer_up(cx, cy);
        rt.update(|s, _| s.shift_x += 8.0);
    }
    step_triple(&mut pr_rts, 1.0 / 60.0);
    assert_triple_parity(&pr_rts, "suite4-press-release-shift");
    assert_eq!(
        pr_rts[1].paint.keep.or_init().stats.shifted_hits, hits_before_release,
        "instantaneous press_fill release while shifting must fail closed (shifted_hits delta == 0)"
    );

    // Subsequent unpressed +8 pt step resumes reuse cleanly.
    for rt in &mut pr_rts {
        rt.update(|s, _| s.shift_x += 8.0);
    }
    step_triple(&mut pr_rts, 1.0 / 60.0);
    assert_triple_parity(&pr_rts, "suite4-post-release-shift");
    assert!(
        pr_rts[1].paint.keep.or_init().stats.shifted_hits > hits_before_release,
        "unpressed shift after release must resume layout-shift reuse"
    );
}

#[test]
fn suite4_fail_closed_clips_fades_rounded_offscreen_and_concurrent_child_spring() {
    // Dedicated clip/soft-fade/rounded-corner straddling card -> strictly 0 shifted_hits.
    fn straddle_only_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.35, 0.0);
        col()
            .key("outer-clip")
            .size(600.0, 220.0)
            .radius(24.0)
            .clip_rounded(24.0)
            .clip_soft(24.0)
            .fill(rgb(0.09, 0.10, 0.13))
            .child(
                row()
                    .w(1200.0)
                    .h(220.0)
                    .child(el().key("s-spacer").w(s.shift_x).h(220.0).motion(spr))
                    .child(
                        col()
                            .key("s-track")
                            .w(600.0)
                            .h(180.0)
                            .px(16.0).py(16.0)
                            .motion(spr)
                            .child(
                                col()
                                    .key("straddling-card")
                                    .size(560.0, 120.0)
                                    .fill(rgb(0.35, 0.22, 0.25))
                                    .child(el().size(560.0, 40.0).fill(rgb(0.8, 0.4, 0.4))),
                            ),
                    ),
            )
    }
    let mut straddle_rts = make_triple(
        LongGlideState { shift_x: 20.0 },
        straddle_only_view,
        (600.0, 220.0),
        1.0,
        true,
    );
    for r in &mut straddle_rts {
        r.update(|s, _| s.shift_x = 120.0);
    }
    for step in 1..=30 {
        step_triple(&mut straddle_rts, 1.0 / 60.0);
        assert_triple_parity(&straddle_rts, &format!("suite4c-straddle step={step}"));
    }
    assert_eq!(
        straddle_rts[1].paint.keep.or_init().stats.shifted_hits, 0,
        "suite4c: card straddling outer clip/soft-fade/rounded corner must fail closed with 0 shifted_hits"
    );

    // Mixed interior + crossing + offscreen siblings under outer clip/fade/rounded corners.
    fn mixed_clip_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.35, 0.0);
        col()
            .key("outer-mixed")
            .size(600.0, 420.0)
            .radius(24.0)
            .clip_rounded(24.0)
            .clip_soft(24.0)
            .fill(rgb(0.09, 0.10, 0.13))
            .child(
                row()
                    .w(1200.0)
                    .h(420.0)
                    .child(el().key("c-spacer").w(s.shift_x).h(420.0).motion(spr))
                    .child(
                        col()
                            .key("c-track")
                            .w(900.0)
                            .h(400.0)
                            .px(32.0).py(32.0)
                            .gap(16.0)
                            .motion(spr)
                            .child(
                                col()
                                    .key("interior-card")
                                    .size(200.0, 80.0)
                                    .fill(rgb(0.20, 0.30, 0.45))
                                    .child(el().size(80.0, 30.0).fill(rgb(0.5, 0.7, 0.9))),
                            )
                            .child(
                                col()
                                    .key("crossing-card")
                                    .size(560.0, 80.0)
                                    .fill(rgb(0.35, 0.22, 0.25))
                                    .child(el().size(500.0, 30.0).fill(rgb(0.8, 0.4, 0.4))),
                            )
                            .child(
                                row()
                                    .w(840.0)
                                    .h(80.0)
                                    .child(el().size(660.0, 80.0))
                                    .child(
                                        col()
                                            .key("offscreen-card")
                                            .size(120.0, 60.0)
                                            .fill(rgb(0.25, 0.35, 0.25)),
                                    ),
                            ),
                    ),
            )
    }
    let mut mixed_rts = make_triple(
        LongGlideState { shift_x: 20.0 },
        mixed_clip_view,
        (600.0, 420.0),
        1.0,
        true,
    );
    for r in &mut mixed_rts {
        r.update(|s, _| s.shift_x = 120.0);
    }
    for step in 1..=30 {
        step_triple(&mut mixed_rts, 1.0 / 60.0);
        assert_triple_parity(&mixed_rts, &format!("suite4cd-mixed step={step}"));
    }

    // Child with concurrent own hover + opacity + offset spring while sibling cards still reuse.
    fn concurrent_view(s: &CounterState, _: &mut Cx<CounterState>) -> El {
        let spr = Spring::new(0.4, 0.0);
        let child_spr = Spring::new(0.35, 0.0);
        row()
            .w(1000.0)
            .h(420.0)
            .child(el().key("m-spacer").w(s.offset_w).h(420.0).motion(spr))
            .child(
                col()
                    .key("m-pane")
                    .w(480.0)
                    .h(400.0)
                    .px(16.0).py(16.0)
                    .gap(12.0)
                    .motion(spr)
                    .fill(rgb(0.11, 0.13, 0.16))
                    .child(
                        col()
                            .key("sib-0")
                            .size(360.0, 80.0)
                            .radius(6.0)
                            .fill(rgb(0.18, 0.22, 0.28))
                            .child(el().size(120.0, 24.0).fill(rgb(0.4, 0.6, 0.8))),
                    )
                    .child(
                        col()
                            .key("anim-child")
                            .size(360.0, 80.0)
                            .radius(6.0)
                            .motion(child_spr)
                            .opacity(s.card_alpha)
                            .offset(s.card_off, 0.0)
                            .offset_motion(child_spr)
                            .hover(rgb(0.30, 0.34, 0.42))
                            .hover_motion(child_spr, child_spr)
                            .fill(rgb(0.28, 0.22, 0.30))
                            .child(el().size(120.0, 24.0).fill(rgb(0.9, 0.5, 0.6))),
                    )
                    .child(
                        col()
                            .key("sib-2")
                            .size(360.0, 80.0)
                            .radius(6.0)
                            .fill(rgb(0.18, 0.24, 0.22))
                            .child(el().size(120.0, 24.0).fill(rgb(0.4, 0.8, 0.6))),
                    ),
            )
    }
    let mut conc_rts = make_triple(
        CounterState { offset_w: 0.0, card_alpha: 1.0, card_off: 0.0 },
        concurrent_view,
        (1000.0, 420.0),
        1.0,
        true,
    );
    for r in &mut conc_rts {
        r.update(|s, _| {
            s.offset_w = 240.0;
            s.card_alpha = 0.45;
            s.card_off = 18.0;
        });
    }
    for step in 1..=35 {
        step_triple(&mut conc_rts, 1.0 / 60.0);
        assert_triple_parity(&conc_rts, &format!("suite4e-concurrent step={step}"));
    }
    assert!(
        conc_rts[1].paint.keep.or_init().stats.shifted_hits > 0,
        "suite4e: sibling cards must still reuse via layout_shift while anim-child runs its own spring"
    );
}

#[test]
fn suite4_non_pow2_hit_right_edge_bit_exact_1_5x() {
    // 1.5x scale, 140 pt button moving from 181 px (120.666664 pt) to 193 px (128.666672 pt):
    // fresh `build.rs:370` computes `x0 + grid(140.0, 1.5) = 268.666687 (0x43865556)`, whereas
    // independently requantizing `old_x1` drifts by 1 ULP to `0x43865555`.
    fn btn_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let btn = crate::memo("btn-140", (), || {
            el().key("btn-140")
                .size(140.0, 32.0)
                .fill(rgb(0.22, 0.46, 0.86))
                .motion(Spring::NONE)
                .on_press(|_: &mut LongGlideState| {})
        });
        row()
            .w(600.0)
            .h(200.0)
            .child(el().key("b-pad").w(s.shift_x).h(200.0).motion(Spring::NONE))
            .child(btn)
    }
    let mut rts = make_triple(
        LongGlideState { shift_x: 181.0 / 1.5 },
        btn_view,
        (600.0, 200.0),
        1.5,
        false,
    );
    for r in &mut rts {
        r.update(|s, tx| {
            tx.instant();
            s.shift_x = 193.0 / 1.5;
        });
    }
    step_triple(&mut rts, 1.0 / 60.0);
    assert_triple_parity(&rts, "suite4-1.5x-140pt-hit-right-edge");
    assert!(
        rts[1].paint.keep.or_init().stats.shifted_hits > 0,
        "1.5x 140pt button integer-pixel move (181px -> 193px) must reuse via layout_shift"
    );
    let btn_idx = node_idx(&rts[1], "btn-140");
    let btn_id = rts[1].tree.node(btn_idx).id;
    let copied_rect = rts[1].hit.hits.iter().find(|&&(id, _)| id == btn_id).expect("copied hit").1;
    let fresh_rect = rts[2].hit.hits.iter().find(|&&(id, _)| id == btn_id).expect("fresh hit").1;
    assert_eq!(copied_rect[2].to_bits(), 0x4386_5556, "copied right edge must be exact 0x43865556");
    assert_eq!(fresh_rect[2].to_bits(), 0x4386_5556, "fresh right edge must be exact 0x43865556");
}

#[test]
fn virtual_growth_resize_layout_shift_and_offscreen_overscan_strict_parity() { let _sp = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    use std::borrow::Cow;
    use crate::{GrowthSpec, ScrollSpec};

    #[derive(Clone)]
    struct VirtState {
        items: Vec<String>,
        tick: u32,
        grow_tall: bool,
        sticky: bool,
    }

    fn virt_view(s: &VirtState, _: &mut Cx<VirtState>) -> El {
        let mut list = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.items.len(),
                36.0,
                |s: &VirtState, i| Cow::Borrowed(s.items[i].as_str()),
                |s: &VirtState, i| {
                    let h = if s.grow_tall && i == 2 { 92.0 } else { 36.0 };
                    let badge = text(format!("b-{}", s.tick))
                        .font(TextStyle::new(12.0, 500.0))
                        .color(Color::WHITE);
                    let mut r = row()
                        .w_full()
                        .h(h)
                        .px(10.0)
                        .center_y()
                        .justify_between()
                        .fill(if i % 2 == 0 {
                            rgb(0.10, 0.12, 0.16)
                        } else {
                            rgb(0.13, 0.15, 0.20)
                        })
                        .child(
                            text(s.items[i].as_str())
                                .font(TextStyle::new(13.0, 400.0))
                                .color(Color::WHITE),
                        )
                        .child(badge);
                    if s.sticky && i % 15 == 0 {
                        r = r.sticky_top(0.0);
                    }
                    r
                },
            );
        if s.sticky {
            list = list.virtual_rows_version(0u64);
        }
        col().w_full().h_full().fill(rgb(0.05, 0.06, 0.08)).child(
            col()
                .key("vp")
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let items: Vec<String> = (0..400).map(|i| format!("vrow-{i:04}")).collect();
    let mut rts = make_triple(
        VirtState { items: items.clone(), tick: 0, grow_tall: false, sticky: false },
        virt_view,
        (960.0, 400.0),
        2.0,
        false,
    );
    // Settle initial budgeted overscan & growth tracks.
    for _ in 0..40 {
        if !step_triple(&mut rts, 1.0 / 60.0) {
            break;
        }
    }
    assert_triple_parity(&rts, "virt-initial-settled");

    // 1. Scroll into middle so overscan rows exist both above and below the scrollport, then dirty
    //    every mounted row to exercise scroll-clipped offscreen overscan fast-skip under strict check.
    for r in &mut rts {
        r.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", 3600.0);
        });
    }
    for _ in 0..30 {
        if !step_triple(&mut rts, 1.0 / 60.0) {
            break;
        }
    }
    assert_triple_parity(&rts, "virt-scrolled-settled");
    for tick in 1..=3 {
        for r in &mut rts {
            r.update(|s, _| s.tick = tick);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-offscreen-skip-dirty tick={tick}"));
    }

    // 2. Resize settled `.growth(..)` virtual list: right-aligned badges shift horizontally via LayoutShift.
    let hits_before = rts[1].paint.keep.or_init().stats.shifted_hits;
    for (step, w) in [(0, 1280.0), (1, 960.0)] {
        for r in &mut rts {
            r.set_viewport((w, 400.0), 2.0);
        }
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-growth-resize step={step} w={w}"));
    }
    assert!(
        rts[1].paint.keep.or_init().stats.shifted_hits > hits_before,
        "settled .growth(..) virtual list resize must reuse horizontally shifted badges via LayoutShift"
    );

    // 3. Scroll back to top and settle first, then trigger an animated growth spring (without
    //    `tx.instant()`) on row 2 and verify intermediate animated heights under strict parity.
    for r in &mut rts {
        r.update(|_, tx| {
            tx.instant();
            tx.scroll_to_y("vp", 0.0);
        });
    }
    for _ in 0..20 {
        if !step_triple(&mut rts, 1.0 / 60.0) { break; }
    }
    for r in &mut rts {
        r.update(|s, tx| { s.grow_tall = true; tx.keep_on_screen("vrow-0002"); tx.animated(); });
    }
    let mut saw_intermediate_growth = false;
    for step in 1..=24 {
        step_triple(&mut rts, 1.0 / 60.0);
        assert_triple_parity(&rts, &format!("virt-active-growth-spring step={step}"));
        let rh = rts[1].paint.row_h_at(node_idx(&rts[1], "vrow-0002"));
        if rh > 36.5 && rh < 91.5 { saw_intermediate_growth = true; }
    }
    assert!(saw_intermediate_growth, "growth spring must animate through intermediate heights");

    // 4. Sticky section headers inside scrolled virtual list must fail closed cleanly with zero mismatches.
    let mut sticky_rts = make_triple(
        VirtState { items, tick: 0, grow_tall: false, sticky: true },
        virt_view,
        (960.0, 400.0),
        2.0,
        false,
    );
    for _ in 0..30 {
        if !step_triple(&mut sticky_rts, 1.0 / 60.0) {
            break;
        }
    }
    for y in [400.0, 1100.0, 2200.0] {
        for r in &mut sticky_rts {
            r.update(|_, tx| {
                tx.instant();
                tx.scroll_to_y("vp", y);
            });
        }
        for step in 0..4 {
            step_triple(&mut sticky_rts, 1.0 / 60.0);
            assert_triple_parity(&sticky_rts, &format!("virt-sticky y={y} step={step}"));
        }
    }
}
