//! Deterministic parity and fail-closed unit tests for rigid horizontal layout-translation
//! `PaintKeep` reuse (`RUNE-2`):
//! 1. 62-frame horizontal spring side-panel slide + multi-paragraph Markdown preview across
//!    `1.0x`, `1.25x`, `1.5x`, and `2.0x` (strict/copied/fresh triple parity, hit picking, `shifted_hits > 0`).
//! 2. `.motion_snaps()` & discrete splitter drag 100% reuse across integer steps.
//! 3. Gliding `snap_parent` retention past `KEEP = 120` frames + mid-flight reverse retarget (`260 -> 80 pt`).
//! 4. Fail-closed counterexamples: sub-pixel `HAS_ATLAS_GLYPH`, fractional target `0.0 -> 240.37 pt`,
//!    outer clip/viewport/soft-fade/rounded-corner crossings, offscreen siblings, and child with
//!    concurrent own hover/opacity/offset spring while sibling cards still reuse.

use super::*;
use crate::render::Instance;
use crate::text::outline::Support;
use crate::{Color, Cx, El, Env, FontSmoothing, Runtime, Spring, TextStyle, col, el, row, text};

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn node_idx<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    rt.tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn make_triple<S: Clone + 'static>(
    state: S,
    view: fn(&S, &mut Cx<S>) -> El,
    vp: (f32, f32),
    scale: f32,
    outline_gliding: bool,
) -> [Runtime<S>; 3] {
    let mut rts = [(); 3].map(|_| Runtime::new(state.clone(), view, vp, Env::new(true, scale)));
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

fn step_triple<S: 'static>(rts: &mut [Runtime<S>; 3], dt: f64) -> bool {
    rts[0].frame(dt);
    let moving = rts[1].frame(dt);
    rts[2].paint.keep.off_once = true;
    rts[2].frame(dt);
    moving
}

fn assert_triple_parity<S: 'static>(rts: &[Runtime<S>; 3], label: &str) {
    let [strict, copied, fresh] = rts;
    assert_eq!(strict.paint_keep_mismatches(), 0, "{label}: strict PaintKeep mismatch");
    let a = bytemuck::cast_slice::<Instance, u8>(&copied.instances);
    let b = bytemuck::cast_slice::<Instance, u8>(&fresh.instances);
    assert_eq!(copied.instances.len(), fresh.instances.len(), "{label}: instance count differs");
    assert_eq!(a, b, "{label}: copied instances are not byte-identical to fresh");

    let pow2 = shift::is_pow2_scale(copied.env.scale);
    let eq_rect = |x: [f32; 4], y: [f32; 4]| reclip::near_rect(x, y, x, pow2);
    assert_eq!(copied.hit.hits.len(), fresh.hit.hits.len(), "{label}: hit count differs");
    for (idx, (h1, h2)) in copied.hit.hits.iter().zip(&fresh.hit.hits).enumerate() {
        assert_eq!(h1.0, h2.0, "{label}: hit[{idx}] id differs");
        assert!(eq_rect(h1.1, h2.1), "{label}: hit[{idx}] rect differs: {:?} vs {:?}", h1.1, h2.1);
    }
    assert_eq!(copied.paint.seen, fresh.paint.seen, "{label}: seen differs");
    assert_eq!(copied.paint.drawn.len(), fresh.paint.drawn.len(), "{label}: drawn len differs");
    for (idx, (&d1, &d2)) in copied.paint.drawn.iter().zip(&fresh.paint.drawn).enumerate() {
        assert!(eq_rect(d1, d2), "{label}: drawn[{idx}] differs: {d1:?} vs {d2:?}");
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
            .p(12.0)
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
                .p(10.0)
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
                .p(20.0)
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
                assert_eq!(rts[1].state.clicks, vec![1], "{label}: copied hit picking missed sliding button");
                assert_eq!(rts[2].state.clicks, vec![1], "{label}: fresh hit picking missed sliding button");
                picked = true;
            }
        }
        assert!(picked, "scale={scale}: mid-flight click did not execute");
        assert!(
            rts[1].paint.keep.stats.shifted_hits > 0,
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
                    .p(12.0)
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
        .p(16.0)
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
        // Discrete splitter drag: 8 pt steps are exact integers at 1.0x/1.25x/1.5x/2.0x (8/10/12/16 px).
        let mut rts = make_triple(
            SplitState { left_w: 160.0, use_spring: false },
            splitter_view,
            (1000.0, 480.0),
            scale,
            false,
        );
        for step in 1..=8 {
            let before = rts[1].paint.keep.stats.shifted_hits;
            for r in &mut rts {
                r.update(|s, _| s.left_w += 8.0);
            }
            step_triple(&mut rts, 1.0 / 60.0);
            let label = format!("suite2-discrete scale={scale} step={step}");
            assert_triple_parity(&rts, &label);
            assert!(
                rts[1].paint.keep.stats.shifted_hits > before,
                "{label}: every discrete integer splitter step must reuse via shifted_hits"
            );
        }

        // `.motion_snaps()` with an active spring: strict parity across every frame.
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
    let spr = Spring::new(2.4, 0.0);
    row()
        .w(900.0)
        .h(300.0)
        .child(el().key("spacer").w(s.shift_x).h(300.0).motion(spr))
        .child(
            col()
                .key("carrier")
                .w(420.0)
                .h(260.0)
                .p(16.0)
                .motion(spr)
                .fill(rgb(0.14, 0.16, 0.20))
                .child(
                    // Framing parent (`fill`) with centred inner knob so `snap_parent` is populated.
                    col()
                        .key("framed-parent")
                        .size(200.0, 120.0)
                        .p(20.0)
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
    let parent_id = rts[1].tree.nodes[parent_idx].id;

    // Run 132 frames (past Glides::KEEP = 120) so commit_kept_x_glide must refresh g.seen.
    for step in 1..=132 {
        step_triple(&mut rts, 1.0 / 120.0);
        let label = format!("suite3-forward step={step}");
        assert_triple_parity(&rts, &label);
    }
    assert!(
        rts[1].paint.keep.stats.shifted_hits > 0,
        "suite3: expected layout-shift reuse across >120 frames"
    );
    assert!(
        rts[1].paint.pixel_snap.node_gliding(parent_id),
        "suite3: gliding snap_parent must remain alive past KEEP=120 frames"
    );

    // Mid-flight reverse retarget (260 -> 80 pt).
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
    // (a) Sub-pixel HAS_ATLAS_GLYPH (outline gliding disabled) must fail closed on fractional steps.
    let mut atlas_rts = make_triple(
        PanelState { sidebar_w: 0.0, clicks: Vec::new() },
        panel_markdown_view,
        (1200.0, 700.0),
        1.0,
        false,
    );
    for r in &mut atlas_rts {
        r.update(|s, _| s.sidebar_w = 240.0);
    }
    for step in 1..=25 {
        step_triple(&mut atlas_rts, 1.0 / 60.0);
        assert_triple_parity(&atlas_rts, &format!("suite4a-atlas step={step}"));
    }

    // (b) Fractional target 0.0 -> 240.37 pt changes resting rounding (g.from != g.to) -> fail closed.
    fn frac_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.4, 0.0);
        row()
            .w(900.0)
            .h(240.0)
            .child(el().key("f-spacer").w(s.shift_x).h(240.0).motion(spr))
            .child(
                col()
                    .key("f-pane")
                    .w(400.0)
                    .h(200.0)
                    .p(12.0)
                    .motion(spr)
                    .fill(rgb(0.14, 0.16, 0.20))
                    .child(
                        col()
                            .key("f-card")
                            .size(300.0, 120.0)
                            .fill(rgb(0.22, 0.26, 0.34))
                            .child(el().key("f-inner").size(120.0, 40.0).fill(rgb(0.4, 0.7, 0.9))),
                    ),
            )
    }
    let mut frac_rts = make_triple(
        LongGlideState { shift_x: 0.0 },
        frac_view,
        (900.0, 240.0),
        1.0,
        true,
    );
    for r in &mut frac_rts {
        r.update(|s, _| s.shift_x = 240.37);
    }
    for step in 1..=30 {
        step_triple(&mut frac_rts, 1.0 / 60.0);
        assert_triple_parity(&frac_rts, &format!("suite4b-frac step={step}"));
    }
    assert_eq!(
        frac_rts[1].paint.keep.stats.shifted_hits, 0,
        "suite4b: fractional 0.0 -> 240.37 pt target must fail closed with 0 shifted_hits"
    );
}

#[test]
fn suite4_fail_closed_clips_fades_rounded_offscreen_and_concurrent_child_spring() {
    // (c) Outer clip, viewport, soft-fade, rounded-corner crossings & (d) offscreen siblings.
    fn clip_cross_view(s: &LongGlideState, _: &mut Cx<LongGlideState>) -> El {
        let spr = Spring::new(0.35, 0.0);
        col()
            .key("outer-clip")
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
                            .p(32.0)
                            .gap(16.0)
                            .motion(spr)
                            .child(
                                // Strictly interior card: stays clear of fade/rounded/clip edges.
                                col()
                                    .key("interior-card")
                                    .size(200.0, 80.0)
                                    .fill(rgb(0.20, 0.30, 0.45))
                                    .child(el().size(80.0, 30.0).fill(rgb(0.5, 0.7, 0.9))),
                            )
                            .child(
                                // Wide card straddling right soft-fade / rounded / clip edge.
                                col()
                                    .key("crossing-card")
                                    .size(560.0, 80.0)
                                    .fill(rgb(0.35, 0.22, 0.25))
                                    .child(el().size(500.0, 30.0).fill(rgb(0.8, 0.4, 0.4))),
                            )
                            .child(
                                // Offscreen sibling pushed past clip right edge.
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
    let mut clip_rts = make_triple(
        LongGlideState { shift_x: 20.0 },
        clip_cross_view,
        (600.0, 420.0),
        1.0,
        true,
    );
    for r in &mut clip_rts {
        r.update(|s, _| s.shift_x = 120.0);
    }
    for step in 1..=30 {
        step_triple(&mut clip_rts, 1.0 / 60.0);
        assert_triple_parity(&clip_rts, &format!("suite4cd-clips step={step}"));
    }

    // (e) Child with concurrent own opacity + offset spring while sibling cards still reuse.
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
                    .p(16.0)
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
        conc_rts[1].paint.keep.stats.shifted_hits > 0,
        "suite4e: sibling cards must still reuse via layout_shift while anim-child runs its own spring"
    );
}
