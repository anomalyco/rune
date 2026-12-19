//! Headless GPU pixel-parity tests for single settled vertical `virtual_rows` `PoseOnly`
//! scrolling across multiple band refills, direction reversals, fractional DPI scales (`1.0x`,
//! `1.5x`, `2.0x`), and deep `VirtualList::scene_origin() >= 4,096` spans.

use super::virtual_pose_tests::{
    ACCENT, BAND_A, BAND_B, CodeBandsState, SCROLLER_BG, SCROLLER_BORDER, WIN_BG, band_height,
    code_bands_view, scroll_y_of, settle_initial,
};
use crate::present::PosePlan;
use crate::render::pose::StagedPoseOp;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer};
use crate::{
    Color, Cx, El, Env, GesturePhase, GrowthSpec, Runtime, ScrollSpec, TextStyle, WheelEvent, col,
    el, text,
};

fn plain_code_bands_view(s: &CodeBandsState, _: &mut Cx<CodeBandsState>) -> El {
    let bump = s.height_bump;
    let list = col()
        .key("bands")
        .w_full()
        .gap(4.0)
        .growth(GrowthSpec::default())
        .virtual_overscan(2.0, 1.75)
        .virtual_rows(
            s.band_count,
            36.0,
            |_: &CodeBandsState, i| format!("band-{i}").into(),
            move |_: &CodeBandsState, i| {
                let h = band_height(i, bump);
                let bg = if i % 2 == 0 { BAND_A } else { BAND_B };
                el().size(184.0, h)
                    .fill(bg)
                    .clip_x()
                    .clip_y()
                    .child(
                        el().absolute(6.0 + ((i % 4) as f32) * 10.0, 4.0)
                            .size(36.0, h - 4.0)
                            .fill(ACCENT),
                    )
                    .child(
                        text(format!("fn band_{i:04}() {{ wrap_line({i}); }}"))
                            .font(TextStyle::new(12.0, 400.0))
                            .color(Color::WHITE),
                    )
            },
        );
    el().w_full().h_full().fill(WIN_BG).child(
        col()
            .key("code-scroller")
            .absolute(20.0, 20.0)
            .size(200.0, 160.0)
            .fill(SCROLLER_BG)
            .border(2.0, SCROLLER_BORDER)
            .scroll(ScrollSpec {
                stick_bottom: false,
            })
            .child(list),
    )
}

fn stage_arm_and_draw(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    rt: &mut Runtime<CodeBandsState>,
) -> PosePlan {
    let size = (target.width, target.height);
    let (a0, b0) = renderer.pose_epochs();
    let (plan, rev) = {
        let bridge = rt.core().paint.present.as_deref().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (_, plan) = bridge
            .plan_arm_single_layer(&frame, [size.0, size.1], a0, b0)
            .expect("settled virtual_rows frame must plan ArmAndDraw");
        (plan, bridge.base_stream_rev())
    };
    renderer.stage_pose_op(
        &gpu.device,
        StagedPoseOp::ArmAndDraw {
            plan,
            base_stream_rev: rev,
        },
    );
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .mark_arm_attempted_for_current_rev();
    let clear = rt.core().clear_color();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    crate::frame::host_step::draw_ui(
        renderer,
        gpu,
        &mut enc,
        &target.view,
        rt.core_mut(),
        size,
        clear,
    );
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    assert!(renderer.is_pose_armed());
    plan
}

fn draw_pose_step(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    rt: &mut Runtime<CodeBandsState>,
) -> Vec<u8> {
    let (px_w, px_h) = (target.width, target.height);
    let (a, b) = renderer.pose_epochs();
    let plan = rt
        .core_mut()
        .step_retained_pose_only([px_w, px_h], a, b)
        .expect("admitted virtual_rows PoseOnly step");
    renderer.stage_pose_op(&gpu.device, StagedPoseOp::PoseOnly(plan));
    let clear = rt.core().clear_color();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    crate::frame::host_step::draw_ui(
        renderer,
        gpu,
        &mut enc,
        &target.view,
        rt.core_mut(),
        (px_w, px_h),
        clear,
    );
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);
    target.read(&gpu.device)
}

fn render_plain_reference_at(
    gpu: &Gpu,
    scale: f32,
    band_count: usize,
    target_offset_y: f64,
    outline_support: crate::text::outline::Support,
) -> Vec<u8> {
    let (vp_w, vp_h) = (260.0f32, 220.0f32);
    let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);
    let mut ref_rt = Runtime::new(
        CodeBandsState::new(band_count),
        plain_code_bands_view,
        (vp_w, vp_h),
        Env::new(true, scale),
    );
    ref_rt.core_mut().text.atlas.outlines.set_support(outline_support);
    settle_initial(&mut ref_rt);
    if target_offset_y > 0.0 {
        let mut cur = 0.0f64;
        while (target_offset_y - cur).abs() > 1e-4 {
            let step = (target_offset_y - cur).clamp(-60.0, 60.0);
            ref_rt.wheel_event(
                WheelEvent::new(0.0, -(step as f32))
                    .at(100.0, 100.0)
                    .precise(true),
            );
            for _ in 0..8 {
                if !ref_rt.frame(1.0 / 120.0) {
                    break;
                }
            }
            let actual = scroll_y_of(&ref_rt, "code-scroller");
            if (actual - cur).abs() < 1e-5 {
                break;
            }
            cur = actual;
        }
    }
    let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let ref_target = Offscreen::new(&gpu.device, px_w, px_h);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
    ref_target.read(&gpu.device)
}

fn diff_rgba(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    let mut count = 0usize;
    let mut worst = 0u8;
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let d = (0..4).map(|c| pa[c].abs_diff(pb[c])).max().unwrap_or(0);
        if d > 0 {
            count += 1;
            worst = worst.max(d);
        }
    }
    (count, worst)
}

#[test]
fn virtual_rows_pose_scroll_multi_band_refills_reversal_and_deep_scene_origin_match_gpu() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    for scale in [1.0f32, 1.5, 2.0] {
        let (vp_w, vp_h) = (260.0f32, 220.0f32);
        let (px_w, px_h) = ((vp_w * scale).round() as u32, (vp_h * scale).round() as u32);
        let mut rt = Runtime::new(
            CodeBandsState::new(300),
            code_bands_view,
            (vp_w, vp_h),
            Env::new(true, scale),
        );
        rt.set_paint_keep_strict(true);
        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        renderer.prepare_ui(&gpu.device, &gpu.queue, &mut rt.core_mut().text.atlas, &[], (px_w, px_h));
        let outline_support = rt.core().text.atlas.outlines.support();
        settle_initial(&mut rt);

        let target = Offscreen::new(&gpu.device, px_w, px_h);
        let _ = stage_arm_and_draw(&gpu, &mut renderer, &target, &mut rt);
        let arm0_px = target.read(&gpu.device);
        assert_eq!(
            diff_rgba(&arm0_px, &render_plain_reference_at(&gpu, scale, 300, 0.0, outline_support)),
            (0, 0),
            "scale={scale}: initial armed virtual_rows frame must match plain full render"
        );

        let views0 = rt.state.views.get();
        let gesture = [
            -12.0f32, -12.0, -12.0, // PoseOnly burst #1 (0 -> 36)
            -32.0, // crosses refill #1 (36 -> 68) -> Full remount + re-arm!
            -12.0, -12.0, // PoseOnly burst #2 (68 -> 92)
            -44.0, // crosses refill #2 (92 -> 136) -> Full remount + re-arm!
            -10.0, 14.0, -16.0, // PoseOnly burst #3 with intra-window reversal!
            48.0,  // upward reversal crossing upper refill boundary -> Full remount + re-arm!
            10.0, -12.0, // PoseOnly burst #4 after upward refill!
        ];
        let mut pose_hits = 0usize;
        let mut refill_handoffs = 0usize;

        for (step, &dy) in gesture.iter().enumerate() {
            let before_y = scroll_y_of(&rt, "code-scroller");
            rt.wheel_event(
                WheelEvent::new(0.0, dy)
                    .at(100.0, 100.0)
                    .phase(if step == 0 {
                        GesturePhase::Began
                    } else {
                        GesturePhase::Moved
                    })
                    .precise(true)
                    .notch(false),
            );
            let after_wheel_y = scroll_y_of(&rt, "code-scroller");
            assert!(
                (after_wheel_y - (before_y - f64::from(dy))).abs() < 1e-4,
                "wheel delta must apply once to authoritative offset"
            );

            let px = if rt.core().can_pose_only_frame().is_ok() {
                pose_hits += 1;
                let uploads_before = renderer.upload_staging_stats().writes;
                let writes_before = renderer.pose_16b_writes();
                let out = draw_pose_step(&gpu, &mut renderer, &target, &mut rt);
                assert_eq!(
                    renderer.upload_staging_stats().writes,
                    uploads_before,
                    "0 child instance uploads on PoseOnly virtual_rows frame"
                );
                assert_eq!(renderer.pose_16b_writes(), writes_before + 1);
                out
            } else {
                refill_handoffs += 1;
                assert!(
                    rt.core()
                        .paint
                        .present
                        .as_deref()
                        .unwrap()
                        .wants_lazy_pose_arm(),
                    "scale={scale} step={step}: refill handoff must latch same-gesture re-arm"
                );
                for _ in 0..8 {
                    if !rt.frame(1.0 / 120.0) {
                        break;
                    }
                }
                assert_eq!(rt.paint_keep_mismatches(), 0);
                let _ = stage_arm_and_draw(&gpu, &mut renderer, &target, &mut rt);
                target.read(&gpu.device)
            };

            let live_y = scroll_y_of(&rt, "code-scroller");
            let ref_px = render_plain_reference_at(&gpu, scale, 300, live_y, outline_support);
            let (diff_px, max_ch) = diff_rgba(&px, &ref_px);
            assert_eq!(
                diff_px, 0,
                "scale={scale} step={step} dy={dy} y={live_y}: pixels diverged from plain virtual_rows reference ({diff_px} px, max_ch={max_ch})"
            );
        }

        assert!(
            pose_hits >= 9,
            "expected >= 9 PoseOnly hits across multi-band gesture, got {pose_hits}"
        );
        assert!(
            refill_handoffs >= 2,
            "expected >= 2 clean refill handoffs across gesture, got {refill_handoffs}"
        );
        assert_eq!(
            rt.state.views.get(),
            views0,
            "0 root view() reruns across entire multi-refill PoseOnly + Remount gesture"
        );
    }

    let mut deep_rt = Runtime::new(
        CodeBandsState::new(400),
        code_bands_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    let _ = deep_rt.frame(0.0);
    deep_rt.update(|_, tx| tx.scroll_to_y("code-scroller", 6_400.0));
    for _ in 0..16 {
        if !deep_rt.frame(1.0 / 120.0) {
            break;
        }
    }
    let scene_origin = deep_rt
        .core()
        .commit
        .virtuals
        .values()
        .next()
        .unwrap()
        .scene_origin();
    assert!(
        scene_origin >= 4_096.0,
        "deep virtual list must exercise non-zero scene_origin (got {scene_origin})"
    );
    let mut deep_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let deep_target = Offscreen::new(&gpu.device, 260, 220);
    let _ = stage_arm_and_draw(&gpu, &mut deep_renderer, &deep_target, &mut deep_rt);
    let _ = deep_target.read(&gpu.device);

    deep_rt.wheel_event(
        WheelEvent::new(0.0, -16.0)
            .at(100.0, 100.0)
            .phase(GesturePhase::Began)
            .precise(true),
    );
    let deep_pose_px = draw_pose_step(&gpu, &mut deep_renderer, &deep_target, &mut deep_rt);

    let deep_y = scroll_y_of(&deep_rt, "code-scroller");
    let mut plain_deep = Runtime::new(
        CodeBandsState::new(400),
        plain_code_bands_view,
        (260.0, 220.0),
        Env::new(true, 1.0),
    );
    let _ = plain_deep.frame(0.0);
    plain_deep.update(|_, tx| tx.scroll_to_y("code-scroller", 6_400.0));
    for _ in 0..16 {
        if !plain_deep.frame(1.0 / 120.0) {
            break;
        }
    }
    let delta_from_settled = deep_y - scroll_y_of(&plain_deep, "code-scroller");
    plain_deep.wheel_event(
        WheelEvent::new(0.0, -(delta_from_settled as f32))
            .at(100.0, 100.0)
            .phase(GesturePhase::Ended)
            .precise(true),
    );
    for _ in 0..8 {
        if !plain_deep.frame(1.0 / 120.0) {
            break;
        }
    }
    let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let ref_target = Offscreen::new(&gpu.device, 260, 220);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut plain_deep);
    assert_eq!(
        diff_rgba(&deep_pose_px, &ref_target.read(&gpu.device)),
        (0, 0),
        "deep scene_origin >= 4096 virtual_rows PoseOnly must match plain full render bit-for-bit"
    );
}
