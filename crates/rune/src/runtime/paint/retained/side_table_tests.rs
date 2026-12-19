//! Deterministic unit tests covering retained-layer offscreen effect side-table alignment across
//! splicing/re-composition (#7307), fallback translation/opacity/truncation (#7308), and
//! chrome `LayerMotionBlurDraw` pose-gate disjointness (#7309).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use rune_motion::Vec2;
use rune_paint::Kind;

use crate::present::{
    PopulatedRange, PoseRejectReason, PropertyUpdate, RetainedLayerId, RetainedLayerSpec,
    ScrollConfig,
};
use crate::render::{
    BACKDROP_FILTER_PARAM, LAYER_DROP_SHADOW_PARAM, LAYER_MASK_PARAM, LAYER_MOTION_BLUR_PARAM,
    LAYER_SCROLL_FADE_BLUR_PARAM, LAYER_SHADER_PARAM, LayerMotionBlurDraw, pack_u64_f32,
};
use crate::{
    BackdropBlur, Color, Cx, El, ElementShader, Env, MotionBlur, Runtime, ScrollFade, ScrollSpec,
    ShaderSpec, WheelEvent, col, el,
};

const BG: Color = Color { r: 0.08, g: 0.10, b: 0.14, a: 1.0 };
const FG_A: Color = Color { r: 0.25, g: 0.35, b: 0.50, a: 1.0 };
const FG_B: Color = Color { r: 0.40, g: 0.50, b: 0.65, a: 1.0 };
const PASS_WGSL: &str =
    "@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4<f32>(1.0, 1.0, 1.0, 1.0); }";

fn scroll_fade_blur_box(key: &'static str, x: f32, y: f32) -> El {
    col()
        .key(key)
        .absolute(x, y)
        .size(120.0, 80.0)
        .scroll(ScrollSpec::default())
        .scroll_fade(ScrollFade::strength(24.0).blur(4.0))
        .child(
            col()
                .w_full()
                .child(el().w_full().h(20.0).fill(FG_A).sticky_top(0.0))
                .children((0..12).map(|_| el().w_full().h(24.0).fill(FG_B))),
        )
}

#[test]
fn retained_splice_and_recomposite_keep_side_table_markers_and_exempt_ranges_aligned() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(7307)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 600.0), 0.0),
        );
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("retained-first")
                    .absolute(8.0, 8.0)
                    .size(120.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .children((0..16).map(|_| el().size(100.0, 28.0).fill(FG_A)))
                    .retained_layer(spec),
            )
            .child(
                el().absolute(140.0, 8.0)
                    .size(48.0, 24.0)
                    .fill(Color::WHITE)
                    .motion_blur(MotionBlur::shutter(16.0, 0.0)),
            )
            .child(scroll_fade_blur_box("after-sfb", 140.0, 40.0))
            .child(
                el().absolute(140.0, 130.0)
                    .size(48.0, 24.0)
                    .backdrop_blur(BackdropBlur::new(8.0).saturate(1.5)),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 220.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    let _ = rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("after-sfb", 0.0, 90.0));
    let _ = rt.frame(1.0 / 60.0);

    let assert_aligned = |rt: &Runtime<()>| {
        let core = rt.core();
        assert!(rt.present_layer_content(RetainedLayerId(7307)).is_some());
        let bridge = core.paint.present.as_deref().expect("present bridge");
        assert!(!bridge.shifts.entries.is_empty(), "retained layer must splice instances");
        assert!(core.paint.has_untracked_recomposite_effects());

        assert_eq!(core.layer_motion_blurs().len(), 1);
        let mb = &core.layer_motion_blurs()[0];
        let mb_inst = core.instances[mb.layer_instance as usize];
        assert_eq!(mb_inst.kind(), Some(Kind::Layer));
        assert_eq!(mb_inst.params[3], LAYER_MOTION_BLUR_PARAM);
        assert_eq!(mb_inst.uv, pack_u64_f32(mb.state_hash));

        assert_eq!(core.layer_scroll_fade_blurs().len(), 1);
        let sfb = &core.layer_scroll_fade_blurs()[0];
        let sfb_inst = core.instances[sfb.layer_instance as usize];
        assert_eq!(sfb_inst.kind(), Some(Kind::Layer));
        assert_eq!(sfb_inst.params[3], LAYER_SCROLL_FADE_BLUR_PARAM);
        assert_eq!(sfb_inst.uv, pack_u64_f32(sfb.state_hash));
        assert_eq!(sfb.exempt_ranges.len(), 1);
        let r = sfb.exempt_ranges[0];
        assert!(r.start > sfb.layer_instance && r.start < r.end);
        assert!((r.end as usize) < core.instances.len());

        assert_eq!(core.backdrop_filters().len(), 1);
        let bf = &core.backdrop_filters()[0];
        let bf_inst = core.instances[bf.instance as usize];
        assert_eq!(bf_inst.kind(), Some(Kind::BackdropBlur));
        assert_eq!(bf_inst.params[2], BACKDROP_FILTER_PARAM);
        assert_eq!(bf_inst.uv, pack_u64_f32(bf.state_hash));
    };

    assert_aligned(&rt);

    // Advance presenter frame and exercise sync_retained_present_for_upload (must rebuild cleanly).
    {
        let now_s = rt.core().clock + 0.016;
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("bridge");
        let _ = bridge.send_property(
            PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(7307),
                delta: Vec2::new(0.0, 24.0),
            },
            now_s,
        );
    }
    assert!(rt.core_mut().sync_retained_present_for_upload());
    assert_aligned(&rt);

    // Advance presenter frame again and exercise step_retained_present_after_motion.
    {
        let now_s = rt.core().clock + 0.032;
        let bridge = rt.core_mut().paint.present.as_deref_mut().expect("bridge");
        let _ = bridge.take_built_this_frame();
        let _ = bridge.send_property(
            PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(7307),
                delta: Vec2::new(0.0, 24.0),
            },
            now_s,
        );
    }
    let _ = rt.core_mut().step_retained_present_after_motion();
    assert_aligned(&rt);

    // Verify each untracked side table individually triggers has_untracked_recomposite_effects.
    let mb_saved = std::mem::take(&mut rt.core_mut().paint.layer_motion_blurs);
    let sfb_saved = std::mem::take(&mut rt.core_mut().paint.layer_scroll_fade_blurs);
    let bf_saved = std::mem::take(&mut rt.core_mut().paint.backdrop_filters);
    assert!(!rt.core().paint.has_untracked_recomposite_effects());

    rt.core_mut().paint.layer_motion_blurs = mb_saved;
    assert!(rt.core().paint.has_untracked_recomposite_effects());
    rt.core_mut().paint.layer_motion_blurs.clear();

    rt.core_mut().paint.layer_scroll_fade_blurs = sfb_saved;
    assert!(rt.core().paint.has_untracked_recomposite_effects());
    rt.core_mut().paint.layer_scroll_fade_blurs.clear();

    rt.core_mut().paint.backdrop_filters = bf_saved;
    assert!(rt.core().paint.has_untracked_recomposite_effects());
    rt.present_shutdown();
}

#[test]
fn retained_fallback_translates_isolates_and_truncates_all_effect_side_tables() {
    #[derive(Clone, Copy)]
    struct FallbackState {
        translation: Vec2,
        opacity: f32,
    }

    fn build_rt(translation: Vec2, opacity: f32) -> Runtime<FallbackState> {
        let mut rt = Runtime::new(
            FallbackState { translation, opacity },
            |s: &FallbackState, _: &mut Cx<FallbackState>| {
                let spec = RetainedLayerSpec::new(RetainedLayerId(7308))
                    .with_translation(s.translation)
                    .with_opacity(s.opacity);
                el().w_full()
                    .h_full()
                    .fill(BG)
                    .child(
                        el().absolute(4.0, 4.0)
                            .size(32.0, 16.0)
                            .fill(Color::WHITE)
                            .motion_blur(MotionBlur::shutter(12.0, 0.0)),
                    )
                    .child(scroll_fade_blur_box("pre-sfb", 4.0, 26.0))
                    .child(
                        el().key("fb-layer")
                            .absolute(140.0, 20.0)
                            .size(180.0, 280.0)
                            .child(
                                el().absolute(0.0, 0.0)
                                    .size(48.0, 20.0)
                                    .fill(FG_A)
                                    .shader(ElementShader::new(ShaderSpec::new(PASS_WGSL))),
                            )
                            .child(
                                el().absolute(0.0, 24.0)
                                    .size(48.0, 20.0)
                                    .fill(FG_A)
                                    .mask_fade_x(0.2, 0.2),
                            )
                            .child(
                                el().absolute(0.0, 48.0)
                                    .size(48.0, 20.0)
                                    .fill(FG_B)
                                    .motion_blur(MotionBlur::shutter(16.0, 0.0)),
                            )
                            .child(scroll_fade_blur_box("fb-sfb", 0.0, 74.0))
                            .child(
                                el().absolute(0.0, 162.0)
                                    .size(48.0, 20.0)
                                    .fill(FG_B)
                                    .drop_shadow(0.0, 4.0, 8.0, Color::BLACK),
                            )
                            .child(
                                el().absolute(0.0, 190.0)
                                    .size(48.0, 20.0)
                                    .backdrop_blur(BackdropBlur::new(8.0).saturate(1.5)),
                            )
                            .retained_layer(spec),
                    )
            },
            (360.0, 360.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        let _ = rt.frame(0.0);
        rt.update(|_, tx| {
            tx.scroll_to_instant("pre-sfb", 0.0, 90.0);
            tx.scroll_to_instant("fb-sfb", 0.0, 90.0);
        });
        let _ = rt.frame(1.0 / 60.0);
        rt
    }

    let base = build_rt(Vec2::ZERO, 1.0);
    let moved = build_rt(Vec2::new(14.0, 22.0), 0.5);

    let bc = base.core();
    let mc = moved.core();
    assert_eq!(mc.element_shaders().len(), 1);
    assert_eq!(mc.layer_masks().len(), 1);
    assert_eq!(mc.layer_motion_blurs().len(), 2);
    assert_eq!(mc.layer_scroll_fade_blurs().len(), 2);
    assert_eq!(mc.layer_drop_shadows().len(), 1);
    assert_eq!(mc.backdrop_filters().len(), 1);

    // Every translated + isolated-opacity entry must shift geometry, state_hash, layer_instance,
    // exempt_ranges, and opening marker uv consistently.
    let (sh0, sh1) = (&bc.element_shaders()[0], &mc.element_shaders()[0]);
    assert_eq!(sh1.element_rect[0], sh0.element_rect[0] + 14.0);
    assert_eq!(sh1.element_rect[1], sh0.element_rect[1] + 22.0);
    assert_eq!(sh1.layer_instance, sh0.layer_instance + 1);
    assert_ne!(sh1.state_hash, sh0.state_hash);
    assert_eq!(mc.instances[sh1.layer_instance as usize].params[3], LAYER_SHADER_PARAM);
    assert_eq!(mc.instances[sh1.layer_instance as usize].uv, pack_u64_f32(sh1.state_hash));

    let (mk0, mk1) = (&bc.layer_masks()[0], &mc.layer_masks()[0]);
    assert_eq!(mk1.box_rect[0], mk0.box_rect[0] + 14.0);
    assert_eq!(mk1.box_rect[1], mk0.box_rect[1] + 22.0);
    assert_eq!(mk1.layer_instance, mk0.layer_instance + 1);
    assert_ne!(mk1.state_hash, mk0.state_hash);
    assert_eq!(mc.instances[mk1.layer_instance as usize].params[3], LAYER_MASK_PARAM);
    assert_eq!(mc.instances[mk1.layer_instance as usize].uv, pack_u64_f32(mk1.state_hash));

    let (mb0, mb1) = (&bc.layer_motion_blurs()[1], &mc.layer_motion_blurs()[1]);
    assert_eq!(mb1.box_rect[0], mb0.box_rect[0] + 14.0);
    assert_eq!(mb1.box_rect[1], mb0.box_rect[1] + 22.0);
    assert_eq!(mb1.pivot[0], mb0.pivot[0] + 14.0);
    assert_eq!(mb1.pivot[1], mb0.pivot[1] + 22.0);
    assert_eq!(mb1.layer_instance, mb0.layer_instance + 1);
    assert_ne!(mb1.state_hash, mb0.state_hash);
    assert_eq!(mc.instances[mb1.layer_instance as usize].params[3], LAYER_MOTION_BLUR_PARAM);
    assert_eq!(mc.instances[mb1.layer_instance as usize].uv, pack_u64_f32(mb1.state_hash));

    let (sfb0, sfb1) = (&bc.layer_scroll_fade_blurs()[1], &mc.layer_scroll_fade_blurs()[1]);
    assert_eq!(sfb1.clip_rect[0], sfb0.clip_rect[0] + 14.0);
    assert_eq!(sfb1.clip_rect[1], sfb0.clip_rect[1] + 22.0);
    assert_eq!(sfb1.clip_rect[2], sfb0.clip_rect[2] + 14.0);
    assert_eq!(sfb1.clip_rect[3], sfb0.clip_rect[3] + 22.0);
    assert_eq!(sfb1.layer_instance, sfb0.layer_instance + 1);
    assert_eq!(sfb1.exempt_ranges.len(), 1);
    assert_eq!(sfb1.exempt_ranges[0].start, sfb0.exempt_ranges[0].start + 1);
    assert_eq!(sfb1.exempt_ranges[0].end, sfb0.exempt_ranges[0].end + 1);
    assert_ne!(sfb1.state_hash, sfb0.state_hash);
    assert_eq!(mc.instances[sfb1.layer_instance as usize].params[3], LAYER_SCROLL_FADE_BLUR_PARAM);
    assert_eq!(mc.instances[sfb1.layer_instance as usize].uv, pack_u64_f32(sfb1.state_hash));

    let (ds0, ds1) = (&bc.layer_drop_shadows()[0], &mc.layer_drop_shadows()[0]);
    assert_eq!(ds1.box_rect[0], ds0.box_rect[0] + 14.0);
    assert_eq!(ds1.box_rect[1], ds0.box_rect[1] + 22.0);
    assert_eq!(ds1.layer_instance, ds0.layer_instance + 1);
    assert_eq!(mc.instances[ds1.layer_instance as usize].params[3], LAYER_DROP_SHADOW_PARAM);
    assert_eq!(mc.instances[ds1.layer_instance as usize].uv, pack_u64_f32(ds1.state_hash));

    let (bf0, bf1) = (&bc.backdrop_filters()[0], &mc.backdrop_filters()[0]);
    assert_eq!(bf1.instance, bf0.instance + 1);
    assert_eq!(mc.instances[bf1.instance as usize].kind(), Some(Kind::BackdropBlur));
    assert_eq!(mc.instances[bf1.instance as usize].params[2], BACKDROP_FILTER_PARAM);

    // At opacity == 0.0, inside-layer draws are truncated while pre-layer draws survive intact.
    let zero = build_rt(Vec2::new(14.0, 22.0), 0.0);
    let zc = zero.core();
    assert!(zc.element_shaders().is_empty());
    assert!(zc.layer_masks().is_empty());
    assert!(zc.layer_drop_shadows().is_empty());
    assert!(zc.backdrop_filters().is_empty());
    assert_eq!(zc.layer_motion_blurs().len(), 1, "only pre-layer motion blur survives");
    assert_eq!(zc.layer_scroll_fade_blurs().len(), 1, "only pre-layer scroll fade blur survives");
    assert_eq!(
        zc.instances[zc.layer_motion_blurs()[0].layer_instance as usize].params[3],
        LAYER_MOTION_BLUR_PARAM
    );
    assert_eq!(
        zc.instances[zc.layer_scroll_fade_blurs()[0].layer_instance as usize].params[3],
        LAYER_SCROLL_FADE_BLUR_PARAM
    );
}

#[test]
fn pose_chrome_effect_rects_clear_validates_chrome_motion_blur_reach_and_span() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(7309)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0),
        );
        el().w_full().h_full().fill(BG).child(
            col()
                .key("pose-scroll")
                .absolute(40.0, 40.0)
                .size(160.0, 140.0)
                .scroll(ScrollSpec::default())
                .children((0..24).map(|_| el().size(140.0, 28.0).fill(FG_A)))
                .retained_layer(spec),
        )
    }

    let mut rt = Runtime::new((), view, (260.0, 240.0), Env::new(true, 1.0));
    let _ = rt.frame(0.0);
    let _ = rt.present_arm_pose_headless([260, 240]).expect("arm pose");
    rt.wheel_event(
        WheelEvent::new(0.0, -72.0)
            .at(120.0, 110.0)
            .precise(false)
            .notch(true),
    );
    assert!(rt.core().retained_present_animating());
    let retained_start = rt
        .core()
        .paint
        .present
        .as_deref()
        .and_then(|b| b.armed_pose_layer())
        .expect("armed layer")
        .prefix_end;

    // 1. Disjoint chrome motion blur (box + reach strictly outside [40, 40, 200, 180]) is admitted.
    let disjoint = LayerMotionBlurDraw::new(
        0,
        [0.0, 0.0, 20.0, 20.0],
        [10.0, 10.0],
        [8.0, 0.0],
        [0.0; 4],
        16.0,
        false,
    )
    .expect("disjoint motion blur");
    rt.core_mut().paint.layer_motion_blurs.push(disjoint);
    assert!(rt.core().pose_chrome_effect_rects_clear(None));
    assert!(!rt.core().has_continuous_pose_blocker());
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    rt.core_mut().paint.layer_motion_blurs.clear();

    // 2. Box-overlapping chrome motion blur is rejected.
    let overlapping = LayerMotionBlurDraw::new(
        0,
        [50.0, 50.0, 30.0, 30.0],
        [65.0, 65.0],
        [8.0, 0.0],
        [0.0; 4],
        16.0,
        false,
    )
    .expect("overlapping motion blur");
    rt.core_mut().paint.layer_motion_blurs.push(overlapping);
    assert!(!rt.core().pose_chrome_effect_rects_clear(None));
    assert!(rt.core().has_continuous_pose_blocker());
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass)
    );
    rt.core_mut().paint.layer_motion_blurs.clear();

    // 3. Sharp box outside [40, 40, 200, 180] (x1 = 34) whose reach (+12 px -> 46) overlaps is rejected.
    let reach_overlapping = LayerMotionBlurDraw::new(
        0,
        [10.0, 50.0, 24.0, 30.0],
        [22.0, 65.0],
        [24.0, 0.0],
        [0.0; 4],
        24.0,
        false,
    )
    .expect("reach-overlapping motion blur");
    assert!(reach_overlapping.box_rect[0] + reach_overlapping.box_rect[2] < 40.0);
    assert!(reach_overlapping.smear_bounds()[2] > 40.0);
    rt.core_mut().paint.layer_motion_blurs.push(reach_overlapping);
    assert!(!rt.core().pose_chrome_effect_rects_clear(None));
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass)
    );
    rt.core_mut().paint.layer_motion_blurs.clear();

    // 4. Geometry-disjoint motion blur whose layer_instance sits inside the retained span is rejected.
    let retained_spanning = LayerMotionBlurDraw::new(
        retained_start,
        [0.0, 0.0, 20.0, 20.0],
        [10.0, 10.0],
        [8.0, 0.0],
        [0.0; 4],
        16.0,
        false,
    )
    .expect("retained-spanning motion blur");
    rt.core_mut().paint.layer_motion_blurs.push(retained_spanning);
    assert!(!rt.core().pose_chrome_effect_rects_clear(None));
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::CompositorOrEffectPass)
    );
    rt.core_mut().paint.layer_motion_blurs.clear();
    rt.present_shutdown();
}
#[test]
fn exempt_range_exclusive_end_does_not_absorb_following_sibling_on_splice_or_isolate() {
    use rune_paint::{Blend, ClipCurve, Instance, LayerSpec, NO_CLIP};
    use rune_present::composite::{CompositeShift, CompositeShifts};

    use crate::render::{LayerScrollFadeBlurDraw, ScrollFadeBlurEdge, ScrollFadeExemptRange};

    let make_sfb = |ranges: Vec<ScrollFadeExemptRange>| {
        let mut sfb = LayerScrollFadeBlurDraw::new(
            1,
            [0.0, 0.0, 120.0, 80.0],
            [
                ScrollFadeBlurEdge::default(),
                ScrollFadeBlurEdge { strip_width_px: 24.0, sigma_edge_px: 4.0 },
                ScrollFadeBlurEdge::default(),
                ScrollFadeBlurEdge::default(),
            ],
        )
        .expect("active scroll fade blur");
        sfb.exempt_ranges = ranges;
        sfb.refresh_hash();
        sfb
    };

    // 1. Direct `shift_instances_from`: insertion at exclusive `r.end` must NOT extend `r.end`.
    let mut sfb = make_sfb(vec![
        ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 },
        ScrollFadeExemptRange { start: 5, end: 5, edge_mask: 1 << 1 },
    ]);
    sfb.shift_instances_from(5, 3);
    assert_eq!(sfb.layer_instance, 1);
    assert_eq!(sfb.exempt_ranges[0], ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 });
    assert_eq!(sfb.exempt_ranges[1], ScrollFadeExemptRange { start: 8, end: 8, edge_mask: 1 << 1 });

    // Insertion strictly inside `[2, 5)` extends `end` only; insertion at `start` shifts both.
    let mut sfb_inner = make_sfb(vec![ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 }]);
    sfb_inner.shift_instances_from(4, 2);
    assert_eq!(sfb_inner.exempt_ranges[0], ScrollFadeExemptRange { start: 2, end: 7, edge_mask: 1 << 1 });
    sfb_inner.shift_instances_from(2, 3);
    assert_eq!(sfb_inner.exempt_ranges[0], ScrollFadeExemptRange { start: 5, end: 10, edge_mask: 1 << 1 });

    // 2. `finish_retained_paint` splice helper: retained splice at `z_slot == r.end` must NOT extend `r.end`.
    let mut sfb_splice = make_sfb(vec![
        ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 },
        ScrollFadeExemptRange { start: 5, end: 5, edge_mask: 1 << 1 },
    ]);
    let mut instances = vec![
        Instance::begin_layer(
            [0.0, 0.0, 120.0, 80.0],
            NO_CLIP,
            LayerSpec { opacity: 1.0, blend: Blend::SourceOver, blur: 0.0, clip_radius: 0.0, clip_curve: ClipCurve::Circular },
        );
        12
    ];
    let shifts = CompositeShifts {
        entries: vec![CompositeShift { z_slot: 5, surface_slot: 0, inserted: 4 }],
    };
    super::fallback::shift_scroll_fade_blur_for_splice(&mut sfb_splice, &shifts, &mut instances);
    assert_eq!(sfb_splice.layer_instance, 1);
    assert_eq!(
        sfb_splice.exempt_ranges[0],
        ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 },
        "retained splice at z_slot == exempt_range.end must not absorb following sibling"
    );
    assert_eq!(
        sfb_splice.exempt_ranges[1],
        ScrollFadeExemptRange { start: 9, end: 9, edge_mask: 1 << 1 },
        "empty range at z_slot == start == end stays empty"
    );
    assert_eq!(instances[1].uv, pack_u64_f32(sfb_splice.state_hash));

    // Splice strictly before `start` shifts `[2, 5)` cleanly to `[6, 9)` without changing length.
    let mut sfb_before = make_sfb(vec![ScrollFadeExemptRange { start: 2, end: 5, edge_mask: 1 << 1 }]);
    let shifts_before = CompositeShifts {
        entries: vec![CompositeShift { z_slot: 1, surface_slot: 0, inserted: 4 }],
    };
    super::fallback::shift_scroll_fade_blur_for_splice(&mut sfb_before, &shifts_before, &mut instances);
    assert_eq!(sfb_before.layer_instance, 5);
    assert_eq!(sfb_before.exempt_ranges[0], ScrollFadeExemptRange { start: 6, end: 9, edge_mask: 1 << 1 });
    assert_eq!(instances[5].uv, pack_u64_f32(sfb_before.state_hash));

    // 3. End-to-end `isolate_opacity`: fallback retained sibling right after a section whose
    //    nested sticky header paints last inserts `Kind::Layer` at `inst_start == exempt_range.end`
    //    and must NOT extend `exempt_range.end`.
    fn run_sibling(opacity: f32) -> Runtime<f32> {
        let mut rt = Runtime::new(
            opacity,
            |op: &f32, _: &mut Cx<f32>| {
                let spec = RetainedLayerSpec::new(RetainedLayerId(7310)).with_opacity(*op);
                el().w_full().h_full().fill(BG).child(
                    col()
                        .key("outer-sfb")
                        .size(160.0, 120.0)
                        .scroll(ScrollSpec::default())
                        .scroll_fade(ScrollFade::strength(24.0).blur(4.0))
                        .child(
                            col()
                                .w_full()
                                .child(el().w_full().h(20.0).fill(FG_A).sticky_top(0.0))
                                .child(el().w_full().h(40.0).fill(FG_B)),
                        )
                        .child(
                            el().key("after-sticky")
                                .w_full()
                                .h(80.0)
                                .fill(FG_B)
                                .retained_layer(spec),
                        )
                        .children((0..12).map(|_| el().w_full().h(24.0).fill(FG_B))),
                )
            },
            (200.0, 160.0),
            Env::new(true, 1.0),
        );
        let _ = rt.frame(0.0);
        rt.update(|_, tx| tx.scroll_to_instant("outer-sfb", 0.0, 40.0));
        let _ = rt.frame(1.0 / 60.0);
        rt
    }

    let plain = run_sibling(1.0);
    let isolated = run_sibling(0.5);
    assert_eq!(plain.core().layer_scroll_fade_blurs().len(), 1);
    assert_eq!(isolated.core().layer_scroll_fade_blurs().len(), 1);
    let r_plain = plain.core().layer_scroll_fade_blurs()[0].exempt_ranges[0];
    let r_iso = isolated.core().layer_scroll_fade_blurs()[0].exempt_ranges[0];
    assert_eq!(
        r_iso, r_plain,
        "isolate_opacity on sibling immediately after sticky header must not extend exempt_range.end"
    );
    assert_eq!(
        isolated.core().instances[r_iso.end as usize].kind(),
        Some(Kind::Layer),
        "following isolated sibling's opening Kind::Layer starts at exclusive exempt_range.end"
    );
}
#[test]
fn pose_chrome_effect_rects_clear_scopes_system_materials_and_backdrop_filters() {
    use crate::SystemMaterial;
    use crate::render::BackdropFilterDraw;
    use crate::system_material::{MaterialDraw, MaterialParams};
    use rune_paint::Instance;

    #[derive(Clone, Copy)]
    enum Mode {
        Clean,
        DisjointMaterial,
        EnclosingMaterial,
        OverlappingMaterial,
        ChildMaterial,
        DisjointBlur,
        OverlappingBlur,
        HaloBlur,
    }

    fn view(mode: &Mode, _: &mut Cx<Mode>) -> El {
        let spec = RetainedLayerSpec::new(RetainedLayerId(9623)).with_scroll(
            ScrollConfig::vertical(PopulatedRange::vertical(0.0, 800.0), 0.0),
        );
        let mut list = col()
            .key("pose-scroll")
            .absolute(40.0, 40.0)
            .size(160.0, 140.0)
            .scroll(ScrollSpec::default())
            .children((0..24).map(|_| el().size(140.0, 28.0).fill(FG_A)));
        if matches!(mode, Mode::ChildMaterial) {
            list = list.child(el().size(120.0, 24.0).system_material(SystemMaterial::Sidebar));
        }
        let mut root = el().w_full().h_full().fill(BG);
        if matches!(mode, Mode::EnclosingMaterial) {
            root = root.system_material(SystemMaterial::Sidebar);
        }
        root = match mode {
            Mode::DisjointMaterial => {
                root.child(el().absolute(0.0, 0.0).size(30.0, 240.0).system_material(SystemMaterial::Sidebar))
            }
            Mode::OverlappingMaterial => {
                root.child(el().absolute(10.0, 10.0).size(60.0, 60.0).system_material(SystemMaterial::Sidebar))
            }
            Mode::DisjointBlur => root.child(
                // sigma = 2 -> reach = 3*2 + 2 = 8 (+1 guard = 9): [0..20] -> [-9..29], disjoint from [40, 40, 200, 180].
                el().absolute(0.0, 0.0).size(20.0, 20.0).backdrop_blur(BackdropBlur::new(2.0).saturate(1.4)),
            ),
            Mode::OverlappingBlur => root.child(
                el().absolute(50.0, 50.0).size(30.0, 30.0).backdrop_blur(BackdropBlur::new(2.0).saturate(1.4)),
            ),
            Mode::HaloBlur => root.child(
                // sigma = 10 -> reach = 3*10 + 2 = 32 (+1 guard = 33): [0..20] -> [-33..53], halo overlaps 40.
                el().absolute(0.0, 0.0).size(20.0, 20.0).backdrop_blur(BackdropBlur::new(10.0).saturate(1.4)),
            ),
            Mode::Clean | Mode::EnclosingMaterial | Mode::ChildMaterial => root,
        };
        root.child(list.retained_layer(spec))
    }

    let make_armed = |mode: Mode| {
        let mut rt = Runtime::new(mode, view, (260.0, 240.0), Env::new(true, 1.0));
        let _ = rt.frame(0.0);
        let plan = rt.present_arm_pose_headless([260, 240]).expect("arm pose");
        rt.wheel_event(
            WheelEvent::new(0.0, -72.0).at(120.0, 110.0).precise(false).notch(true),
        );
        assert!(rt.core().retained_present_animating());
        (rt, plan)
    };

    // 1. Disjoint sidebar material and full-window enclosing background material admit PoseOnly.
    for mode in [Mode::DisjointMaterial, Mode::EnclosingMaterial] {
        let (mut rt, _) = make_armed(mode);
        assert!(!rt.core().paint.materials.is_empty());
        assert!(rt.core().pose_chrome_effect_rects_clear(None));
        assert!(!rt.core().has_continuous_pose_blocker());
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        rt.present_shutdown();
    }

    // 2. Partially overlapping chrome material rejects with CompositorOrEffectPass.
    {
        let (mut rt, _) = make_armed(Mode::OverlappingMaterial);
        assert!(!rt.core().paint.materials.is_empty());
        assert!(!rt.core().pose_chrome_effect_rects_clear(None));
        assert!(rt.core().has_continuous_pose_blocker());
        assert_eq!(rt.core().can_pose_only_frame(), Err(PoseRejectReason::CompositorOrEffectPass));
        rt.present_shutdown();
    }

    // 3. Material child inside scrolling retained subtree fails closed (even if geometry-disjoint).
    {
        let mut rt = Runtime::new(Mode::ChildMaterial, view, (260.0, 240.0), Env::new(true, 1.0));
        let _ = rt.frame(0.0);
        assert!(rt.present_arm_pose_headless([260, 240]).is_err());
        rt.present_shutdown();

        let (mut clean, _) = make_armed(Mode::Clean);
        let root_node = clean.core().paint.present.as_deref().and_then(|b| b.armed_pose_layer()).unwrap().root_node;
        let child_idx = clean.core().tree.node_index[&root_node] + 1;
        let child_id = clean.core().tree.nodes[child_idx].id;
        clean.core_mut().paint.materials.push(MaterialDraw::new(
            child_id,
            SystemMaterial::Sidebar,
            [0.0, 0.0, 10.0, 10.0],
            0.0,
            false,
            1.0,
            MaterialParams::default(),
        ));
        assert!(!clean.core().pose_chrome_effect_rects_clear(None));
        assert_eq!(clean.core().can_pose_only_frame(), Err(PoseRejectReason::CompositorOrEffectPass));
        clean.present_shutdown();
    }

    // 4. Disjoint root-pass backdrop_filter admits PoseOnly and passes precheck_pose_arm_stream_for_scissor.
    {
        let (mut rt, plan) = make_armed(Mode::DisjointBlur);
        assert!(!rt.core().paint.backdrop_filters.is_empty());
        assert!(rt.core().pose_chrome_effect_rects_clear(None));
        assert!(!rt.core().has_continuous_pose_blocker());
        assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
        let (prefix, retained, suffix) = {
            let bridge = rt.core().paint.present.as_deref().unwrap();
            let z = bridge.contents[0].z_slot.min(bridge.base_instances.len());
            (
                bridge.base_instances[..z].to_vec(),
                bridge.contents[0].instances.clone(),
                bridge.base_instances[z..].to_vec(),
            )
        };
        assert_eq!(
            crate::compose::precheck_pose_arm_stream_for_scissor(&prefix, &retained, &suffix, Some(plan.scissor_px)),
            Ok(())
        );
        rt.present_shutdown();
    }

    // 5. Box-overlapping and halo-overlapping backdrop_filters reject with CompositorOrEffectPass.
    for mode in [Mode::OverlappingBlur, Mode::HaloBlur] {
        let (mut rt, plan) = make_armed(mode);
        assert!(!rt.core().paint.backdrop_filters.is_empty());
        assert!(!rt.core().pose_chrome_effect_rects_clear(None));
        assert!(rt.core().has_continuous_pose_blocker());
        assert_eq!(rt.core().can_pose_only_frame(), Err(PoseRejectReason::CompositorOrEffectPass));
        let (prefix, retained, suffix) = {
            let bridge = rt.core().paint.present.as_deref().unwrap();
            let z = bridge.contents[0].z_slot.min(bridge.base_instances.len());
            (
                bridge.base_instances[..z].to_vec(),
                bridge.contents[0].instances.clone(),
                bridge.base_instances[z..].to_vec(),
            )
        };
        assert_eq!(
            crate::compose::precheck_pose_arm_stream_for_scissor(&prefix, &retained, &suffix, Some(plan.scissor_px)),
            Err(PoseRejectReason::CompositorOrEffectPass)
        );
        rt.present_shutdown();
    }

    // 6. Backdrop_filter inside retained span or nested inside an isolated Kind::Layer rejects.
    {
        let (mut rt, plan) = make_armed(Mode::Clean);
        let retained_start = plan.retained_start;
        let mut bb: Instance = bytemuck::Zeroable::zeroed();
        bb.rect = [0.0, 0.0, 10.0, 10.0];
        bb.params[0] = 1.0;
        bb.params[1] = rune_paint::KIND_BACKDROP_BLUR;
        rt.core_mut().paint.backdrop_filters.push(BackdropFilterDraw::new(
            retained_start,
            rune_core::ColorMatrix::sepia(0.5),
        ));
        assert!(!rt.core().pose_chrome_effect_rects_clear(None));
        rt.core_mut().paint.backdrop_filters.clear();
        assert_eq!(
            crate::compose::precheck_pose_arm_stream_for_scissor(&[], &[bb], &[], Some(plan.scissor_px)),
            Err(PoseRejectReason::CompositorOrEffectPass)
        );
        rt.present_shutdown();
    }
}

#[test]
fn retained_local_rect_is_invariant_across_1_25x_scroll_offsets() {
    use crate::present::PresentRect;

    let scale = 1.25_f32;
    let base_bounds = PresentRect::new(12.0, 48.0, 400.0, 600.0);
    for &(local_x, local_y, w, h) in &[
        (0.0_f32, 0.0_f32, 80.0_f32, 24.0_f32),
        (16.0, 48.0, 200.0, 36.0),
        (24.0, 1_234.0, 180.0, 44.0),
        (8.0, 12_345.0, 120.0, 28.0),
    ] {
        let expected = PresentRect::new(local_x, local_y, w, h);
        for px in 0..=400 {
            let offset = Vec2::new((px as f32) * 0.8, (px as f32) / scale);
            let round_dpi = |v: f32| (v * scale) / scale;
            let rect = [
                round_dpi(base_bounds.x + local_x - offset.x),
                round_dpi(base_bounds.y + local_y - offset.y),
                round_dpi(base_bounds.x + local_x + w - offset.x),
                round_dpi(base_bounds.y + local_y + h - offset.y),
            ];
            assert_eq!(
                super::retained_local_rect(rect, base_bounds, offset),
                expected,
                "px={px} local=({local_x}, {local_y}) offset={offset:?}"
            );
        }
    }
}

#[test]
fn retained_local_rect_preserves_narrow_positive_extents() {
    use crate::present::PresentRect;

    let zero_base = PresentRect::ZERO;
    let narrow_x = super::retained_local_rect([0.0, 0.0, 0.005, 10.0], zero_base, Vec2::ZERO);
    assert_eq!(narrow_x, PresentRect::new(0.0, 0.0, 0.005, 10.0));
    assert!(!narrow_x.is_empty());

    let narrow_y = super::retained_local_rect([0.0, 0.0, 10.0, 0.005], zero_base, Vec2::ZERO);
    assert_eq!(narrow_y, PresentRect::new(0.0, 0.0, 10.0, 0.005));
    assert!(!narrow_y.is_empty());

    for (base, offset) in [
        (PresentRect::new(12.0, 48.0, 400.0, 600.0), Vec2::new(100.8, 250.4)),
        (PresentRect::ZERO, Vec2::new(1_000_000.0, 1_000_000.0)),
    ] {
        let got = super::retained_local_rect([0.0, 0.0, 0.005, 10.0], base, offset);
        assert!(
            got.w > 0.0 && got.h > 0.0 && !got.is_empty(),
            "base={base:?} offset={offset:?} got={got:?}"
        );
    }

    let empty = super::retained_local_rect([4.0, 4.0, 4.0, 10.0], zero_base, Vec2::ZERO);
    assert_eq!(empty.w, 0.0);
    assert!(empty.is_empty());
}

#[test]
fn overlay_occluders_and_drawn_rects_reuse_buffers_across_frames() {
    use std::collections::HashSet;

    use crate::Live;
    #[allow(unused_imports)]
    use crate::runtime::paint::PaintSlotExt as _;

    struct ReuseState {
        tick: u32,
        row_rect: Live<[f32; 4]>,
        show_empty_second: bool,
    }

    const ID_A: RetainedLayerId = RetainedLayerId(95);
    const ID_B: RetainedLayerId = RetainedLayerId(96);
    fn view(s: &ReuseState, _: &mut Cx<ReuseState>) -> El {
        let mut root = el().w_full().h_full().fill(BG).child(
            col()
                .key("ret-a")
                .absolute(0.0, 0.0)
                .size(120.0, 80.0)
                .fill(BG)
                .child(
                    el().key("row-a")
                        .size(100.0, 20.0)
                        .fill(FG_A)
                        .drawn_rect_into(&s.row_rect),
                )
                .child(
                    el().key("tick-a")
                        .size(10.0 + (s.tick % 4) as f32, 4.0)
                        .fill(FG_B),
                )
                .retained_layer(RetainedLayerSpec::new(ID_A)),
        );
        if s.show_empty_second {
            root = root.child(
                col()
                    .key("ret-b")
                    .absolute(0.0, 90.0)
                    .size(120.0, 40.0)
                    .fill(BG)
                    .retained_layer(RetainedLayerSpec::new(ID_B)),
            );
        }
        for i in 0..4usize {
            root = root.child(
                el().key(format!("occ-{i}"))
                    .absolute(200.0, i as f32 * 10.0)
                    .size(10.0, 8.0)
                    .hit(),
            );
        }
        root
    }

    let mut rt = Runtime::new(
        ReuseState {
            tick: 0,
            row_rect: Live::new([0.0; 4]),
            show_empty_second: false,
        },
        view,
        (260.0, 160.0),
        Env::new(true, 1.0),
    );

    let mut occluder_ptrs = HashSet::new();
    let mut drawn_ptrs = HashSet::new();
    for frame in 0..10 {
        if frame > 0 {
            rt.update(|s, _| s.tick += 1);
        }
        let _ = rt.frame(1.0 / 60.0);
        let content = rt.present_layer_content(ID_A).expect("eligible layer A");
        assert_eq!(content.overlay_occluders.len(), 4);
        let keep = rt.core().paint.keep.get().expect("paint keep");
        let groups = keep.retained.drawn_rect_groups();
        assert_eq!(groups.len(), 1);
        let slice = keep.retained.drawn_rect_slice(&groups[0]);
        assert_eq!(slice.len(), 1);
        if frame >= 1 {
            drawn_ptrs.insert(slice.as_ptr() as usize);
        }
        if frame >= 2 {
            occluder_ptrs.insert(content.overlay_occluders.as_ptr() as usize);
        }
    }
    assert_eq!(
        occluder_ptrs.len(),
        2,
        "populate_overlay_occluders must reuse the 2 pooled overlay_occluders buffers"
    );
    assert_eq!(
        drawn_ptrs.len(),
        1,
        "capture_retained_drawn_rects must reuse drawn_rect_entries capacity in place"
    );

    // Closing a second eligible layer with zero drawn_rect descendants preserves layer A's slice.
    let expected_drawn_ptr = *drawn_ptrs.iter().next().unwrap();
    rt.update(|s, _| {
        s.show_empty_second = true;
        s.tick += 1;
    });
    let _ = rt.frame(1.0 / 60.0);
    assert!(rt.present_layer_content(ID_B).is_some());
    let keep = rt.core().paint.keep.get().expect("paint keep");
    let groups = keep.retained.drawn_rect_groups();
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].layer_id, ID_A);
    let slice = keep.retained.drawn_rect_slice(&groups[0]);
    assert_eq!(slice.len(), 1);
    assert_eq!(slice.as_ptr() as usize, expected_drawn_ptr);
    rt.present_shutdown();
}