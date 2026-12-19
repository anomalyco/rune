//! Regression tests verifying whole-pixel scroll snapping, visible `PaintKeep` shift-reuse,
//! and `loop_step_checked` parity under atlas-only font smoothing (`FontSmoothing::On`) vs
//! continuous sub-pixel outline gliding under `FontSmoothing::WindfoilChromium`.

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use super::TEST_SCROLL_PIXEL_SNAP;
use crate::render::{KIND_GLYPH, KIND_RECT};
use crate::text::outline::Support;
use crate::{
    Color, Cx, El, Env, FontSmoothing, GesturePhase, Runtime, ScrollSpec, TextStyle, WheelCurve,
    WheelEvent, col, el, text,
};

struct ScopedScrollPixelSnap(Option<Option<bool>>);

impl ScopedScrollPixelSnap {
    fn set(val: Option<bool>) -> Self {
        let prev = TEST_SCROLL_PIXEL_SNAP.with(|c| c.replace(Some(val)));
        Self(prev)
    }
}

impl Drop for ScopedScrollPixelSnap {
    fn drop(&mut self) {
        TEST_SCROLL_PIXEL_SNAP.with(|c| c.set(self.0));
    }
}

fn whole(v: f32) -> bool {
    v.fract() == 0.0
}

fn fill_y_by_alpha<S: 'static>(rt: &Runtime<S>, alpha: f32) -> f32 {
    rt.instances
        .iter()
        .find(|i| i.params[1] == KIND_RECT && (i.fill[3] - alpha).abs() < 0.02)
        .unwrap_or_else(|| panic!("missing KIND_RECT with alpha ~ {alpha}"))
        .rect[1]
}

#[test]
fn atlas_smoothing_snaps_scroll_pose_while_windfoil_keeps_subpixel_outlines() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("scroll")
            .size(280.0, 220.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .children((0..10).map(|i| {
                let alpha = if i == 4 { 0.85 } else { 0.25 };
                el().key(format!("row-{i}"))
                    .size(260.0, 26.0)
                    .fill(Color { r: 0.2, g: 0.3, b: 0.4, a: alpha })
                    .child(
                        text(format!("Atlas snap row {i:02}"))
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    )
            }))
    }

    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut atlas_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    atlas_rt.set_system_reduced_motion(false);
    atlas_rt.set_font_smoothing(FontSmoothing::On);
    atlas_rt.text.atlas.outlines.set_support(Support::Drawn);
    atlas_rt.set_paint_keep_strict(true);
    atlas_rt.frame(0.0);
    atlas_rt.pointer_move(120.0, 110.0);
    atlas_rt.frame(1.0 / 60.0);

    let atlas_idx = atlas_rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let mut prev_y = fill_y_by_alpha(&atlas_rt, 0.85);
    let mut visible_shift_frames = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        atlas_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        atlas_rt.frame(1.0 / 60.0);
        assert!(
            !atlas_rt.paint.inh_cold_of(&atlas_rt.paint.inh_scratch[atlas_idx]).rigid_gliding[1],
            "FontSmoothing::On step={step} must stay snapped (rigid_gliding == false)"
        );
        let y = fill_y_by_alpha(&atlas_rt, 0.85);
        assert!(whole(y), "FontSmoothing::On step={step} must snap to whole px (got {y})");
        let glyphs: Vec<_> = atlas_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "FontSmoothing::On step={step} must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "FontSmoothing::On step={step} must stay on Emit::Atlas"
        );
        let shifted = atlas_rt.paint_keep_last_kept().saturating_sub(atlas_rt.paint.keep.or_init().unshifted_kept);
        // Only 1 of the 10 rows (2 nodes) starts offscreen, so >= 4 shifted nodes proves visible
        // text rows shift-copied cleanly under strict self-check.
        if y != prev_y && shifted >= 4 {
            visible_shift_frames += 1;
        }
        assert_eq!(atlas_rt.paint_keep_mismatches(), 0, "FontSmoothing::On step={step}");
        prev_y = y;
    }
    assert!(
        visible_shift_frames >= 5,
        "FontSmoothing::On snapped scroll must shift-copy visible rows (got {visible_shift_frames})"
    );
    assert!(
        atlas_rt.paint.keep.or_init().stats.shifted_hits > 0,
        "FontSmoothing::On snapped scroll must record PaintKeep shifted_hits"
    );

    let mut wf_rt = Runtime::new((), view, (280.0, 220.0), Env::new(true, 1.5));
    wf_rt.set_system_reduced_motion(false);
    wf_rt.set_font_smoothing(FontSmoothing::WindfoilChromium);
    wf_rt.text.atlas.outlines.set_support(Support::Drawn);
    wf_rt.set_paint_keep_strict(true);
    wf_rt.frame(0.0);
    wf_rt.pointer_move(120.0, 110.0);
    wf_rt.frame(1.0 / 60.0);

    let wf_idx = wf_rt.tree.nodes.iter().position(|n| n.named("scroll")).unwrap();
    let mut frac_outlines = 0usize;
    for step in 0..10 {
        let phase = if step == 0 { GesturePhase::Began } else { GesturePhase::Moved };
        wf_rt.wheel_event(WheelEvent::new(0.0, -0.5).at(120.0, 110.0).precise(true).phase(phase));
        wf_rt.frame(1.0 / 60.0);
        assert!(wf_rt.paint.inh_cold_of(&wf_rt.paint.inh_scratch[wf_idx]).rigid_gliding[1]);
        let glyphs: Vec<_> = wf_rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "WindfoilChromium step={step} must emit glyphs");
        if !whole(fill_y_by_alpha(&wf_rt, 0.85)) && glyphs.iter().all(|g| g.radii[3] == 1.0) {
            frac_outlines += 1;
        }
        assert_eq!(wf_rt.paint_keep_mismatches(), 0, "WindfoilChromium step={step}");
    }
    assert!(
        frac_outlines >= 4,
        "WindfoilChromium slow scroll must keep subpixel outline gliding (got {frac_outlines})"
    );
}

#[test]
fn atlas_smoothing_wheel_ease_keeps_snapped_loop_step_checked_parity() {
    const DT: f64 = 1.0 / 120.0;

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col()
            .w_full()
            .pt(130.0)
            .gap(12.0)
            .child(
                el().key("card-a")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.25, g: 0.45, b: 0.75, a: 0.85 })
                    .child(
                        text("Atlas card A")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
            .child(
                el().key("card-b")
                    .size(260.0, 36.0)
                    .fill(Color { r: 0.35, g: 0.55, b: 0.45, a: 0.65 })
                    .child(
                        text("Atlas card B")
                            .font(TextStyle::new(13.0, 500.0))
                            .color(Color::WHITE),
                    ),
            )
            .child(el().key("spacer").size(10.0, 320.0))
            .child(el().key("off-1").size(260.0, 48.0).fill(Color::WHITE.alpha(0.3)))
            .child(el().key("off-2").size(260.0, 120.0).fill(Color::WHITE.alpha(0.3)));
        col().size(340.0, 360.0).child(
            col().key("vp")
                .size(300.0, 340.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let _default_env = ScopedScrollPixelSnap::set(None);
    let mut rt = Runtime::new((), view, (340.0, 360.0), Env::new(true, 1.5));
    rt.set_system_reduced_motion(false);
    rt.set_wheel_glide(true);
    rt.set_wheel_curve(WheelCurve::Chromium);
    rt.set_font_smoothing(FontSmoothing::On);
    rt.text.atlas.outlines.set_support(Support::Drawn);
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    rt.pointer_move(150.0, 150.0);
    rt.frame(DT);

    let vp_idx = rt.tree.nodes.iter().position(|n| n.named("vp")).unwrap();
    rt.wheel_event(WheelEvent::new(0.0, -60.0).at(150.0, 150.0).notch(true));
    rt.frame(DT);
    assert!(
        !rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1],
        "FontSmoothing::On Chromium t=0 frame must start snapped"
    );

    let mut checked_hits = 0usize;
    for step in 1..=36 {
        let res = rt.core_mut().loop_step_checked(DT);
        let moving = rt.frame(DT);
        let cur_gliding = rt.paint.inh_cold_of(&rt.paint.inh_scratch[vp_idx]).rigid_gliding[1];
        assert!(
            !cur_gliding,
            "step={step}: FontSmoothing::On WheelEase must stay snapped across slow and fast speeds"
        );
        assert!(
            whole(fill_y_by_alpha(&rt, 0.85)),
            "step={step}: FontSmoothing::On WheelEase card must stay on whole device pixel"
        );
        let glyphs: Vec<_> = rt.instances.iter().filter(|q| q.params[1] == KIND_GLYPH).collect();
        assert!(!glyphs.is_empty(), "step={step}: FontSmoothing::On WheelEase must emit glyphs");
        assert!(
            glyphs.iter().all(|g| g.radii[3] == 0.0),
            "step={step}: FontSmoothing::On WheelEase must stay on Emit::Atlas"
        );
        if res == Err("checked against an ordinary frame") {
            assert_eq!(
                rt.core_mut().loop_checked(),
                Some((0, 0.0)),
                "step={step}: atlas-mode loop_step_checked diverged from ordinary build"
            );
            checked_hits += 1;
        }
        assert_eq!(rt.paint_keep_mismatches(), 0, "step={step}: PaintKeep mismatch");
        if !moving {
            break;
        }
    }
    assert!(
        checked_hits >= 10,
        "expected FontSmoothing::On loop_step_checked hits across WheelEase (got {checked_hits})"
    );
}
