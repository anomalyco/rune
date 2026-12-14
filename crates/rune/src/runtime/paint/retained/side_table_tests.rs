//! Deterministic unit tests covering retained-layer offscreen effect side-table alignment across
//! splicing/re-composition (#7307), fallback translation/opacity/truncation (#7308), and
//! chrome `LayerMotionBlurDraw` pose-gate disjointness (#7309).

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
    ShaderSpec, col, el,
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