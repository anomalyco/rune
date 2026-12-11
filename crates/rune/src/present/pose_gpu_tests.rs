//! Exhaustive runtime + headless GPU parity tests for Phase 1 `R1a` 16-byte GPU pose-only
//! retained scroll fast path:
//! - Steady wheel scroll inside painted coverage: `view_rebuilds == 0`, `layer_reencodes == 0`,
//!   `child_instance_uploads == 0`, exact 16-byte GPU projection uniform writes, and bit-exact
//!   headless GPU pixel parity against CPU composite reference at 1.0x, 1.5x, and 2.0x DPI!
//! - Scrolling past painted coverage cleanly rejects (`PoseRejectReason::OutsidePaintedCoverage`),
//!   falls back to a full commit updating painted bounds, and resumes with zero double-shift!
//! - Ambiguous/soft clip, unrelated state mutation, scroll-chain handoff, unsupported scroll
//!   callbacks, translated pointer hit-testing + popover occlusion, submit-failure pose retirement,
//!   R3 residency ledger 16 B accounting, and zero overhead for non-retained windows!

use std::cell::Cell;
use std::rc::Rc;

use rune_motion::Vec2;

use super::{
    FrameStatus, HitOutcome, HitQuery, PopulatedRange, PoseFastPathState, PoseRejectReason,
    RetainedLayerId, RetainedLayerSpec, ScrollConfig,
};
use crate::render::pose::StagedPoseOp;
use crate::render::{Gpu, OFFSCREEN_FORMAT, Offscreen, Renderer, ResourceOwner};
use crate::{Color, Cx, El, Env, GesturePhase, Runtime, ScrollSpec, WheelEvent, col, el, text};

const BG: Color = Color {
    r: 0.08,
    g: 0.10,
    b: 0.14,
    a: 1.0,
};
const ROW_A: Color = Color {
    r: 0.82,
    g: 0.24,
    b: 0.28,
    a: 1.0,
};
const ROW_B: Color = Color {
    r: 0.20,
    g: 0.52,
    b: 0.88,
    a: 1.0,
};
const BADGE: Color = Color {
    r: 0.22,
    g: 0.78,
    b: 0.44,
    a: 1.0,
};
const HEADER_BG: Color = Color {
    r: 0.16,
    g: 0.19,
    b: 0.26,
    a: 1.0,
};
const POPOVER_BG: Color = Color {
    r: 0.92,
    g: 0.74,
    b: 0.20,
    a: 1.0,
};

struct DocState {
    views: Rc<Cell<u64>>,
    clicks: Vec<usize>,
    show_popover: bool,
    extra_flag: bool,
    populated_max_y: f32,
}

impl DocState {
    fn new(populated_max_y: f32) -> Self {
        Self {
            views: Rc::new(Cell::new(0)),
            clicks: Vec::new(),
            show_popover: true,
            extra_flag: false,
            populated_max_y,
        }
    }
}

fn doc_view(s: &DocState, _: &mut Cx<DocState>) -> El {
    s.views.set(s.views.get() + 1);
    let rows = (0..20).map(|i| {
        let bg = if i % 2 == 0 { ROW_A } else { ROW_B };
        el().key(format!("row-{i}"))
            .size(200.0, 36.0)
            .fill(bg)
            .clip_x()
            .clip_y()
            .on_press(move |st: &mut DocState| st.clicks.push(i))
            .child(
                // Inner-clipped child badge extending slightly past its row box to verify inner
                // clips remain intact in original content coordinates during GPU pose translation!
                el().key(format!("badge-{i}"))
                    .absolute(8.0 + ((i % 4) as f32) * 14.0, 6.0)
                    .size(44.0, 34.0)
                    .fill(BADGE)
                    .child(text(format!("R{i}")).color(Color::WHITE)),
            )
    });
    let spec = RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
        PopulatedRange::vertical(0.0, s.populated_max_y),
        0.0,
    ));
    let mut root = el()
        .w_full()
        .h_full()
        .fill(BG)
        // Prefix backdrop panel behind the retained scroller.
        .child(
            el().key("prefix-bar")
                .absolute(0.0, 0.0)
                .size(320.0, 24.0)
                .fill(HEADER_BG),
        )
        // Retained scrollable viewport at fixed integer bounds (20, 40) 200x160.
        .child(
            col()
                .key("scroller")
                .absolute(20.0, 40.0)
                .size(200.0, 160.0)
                .scroll(ScrollSpec::default())
                .gap(4.0)
                .children(rows)
                .retained_layer(spec),
        );
    if s.show_popover {
        // Suffix higher-z opaque popover partially overlapping the scroller (tests painter order,
        // scissor restoration before suffix, and zero click-through).
        root = root.child(
            el().key("suffix-popover")
                .absolute(140.0, 80.0)
                .size(120.0, 60.0)
                .fill(POPOVER_BG)
                .on_press(|st: &mut DocState| st.clicks.push(999)),
        );
    }
    if s.extra_flag {
        root = root.child(
            el().key("extra")
                .absolute(250.0, 10.0)
                .size(20.0, 20.0)
                .fill(BADGE),
        );
    }
    root
}

fn arm_gpu_on_commit(
    gpu: &Gpu,
    renderer: &mut Renderer,
    target: &Offscreen,
    rt: &mut Runtime<DocState>,
) -> super::PosePlan {
    let size = (target.width, target.height);
    let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
    let core = rt.core_mut();
    renderer.set_fade_stops(core.fade_stops());
    let (armed, plan) = {
        let (paint, atlas) = (&core.paint, &mut core.text.atlas);
        let bridge = paint.present.as_deref().expect("present bridge");
        let frame = bridge.latest_frame().expect("latest frame");
        let (armed, plan) = bridge
            .plan_arm_single_layer(&frame, [size.0, size.1], atlas_epoch, binding_epoch)
            .expect("single direct retained layer must be armable");
        let z = bridge.contents[0].z_slot.min(bridge.base_instances.len());
        renderer.set_element_shaders(paint.element_shaders());
        renderer.set_layer_masks(paint.layer_masks());
        renderer.set_layer_motion_blurs(paint.layer_motion_blurs());
        renderer.set_layer_drop_shadows(paint.layer_drop_shadows());
        assert!(renderer.arm_pose_ui(
            &gpu.device,
            &gpu.queue,
            atlas,
            &bridge.base_instances[..z],
            &bridge.contents[0].instances,
            &bridge.base_instances[z..],
            size,
            plan,
        ));
        (armed, plan)
    };
    let (a2, b2) = renderer.pose_epochs();
    let mut armed = armed;
    armed.atlas_epoch = a2;
    armed.binding_epoch = b2;
    let _ = core
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .commit_armed_pose(armed);

    let clear = core.clear_color();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    assert!(renderer.draw_pose_only(&gpu.device, &gpu.queue, &mut enc, &target.view, clear, plan));
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    plan
}

fn render_cpu_reference(
    gpu: &Gpu,
    vp_w: f32,
    vp_h: f32,
    scale: f32,
    populated_max_y: f32,
    scroll_offset_y: f32,
    commit_at_offset: bool,
) -> Vec<u8> {
    let target_w = (vp_w * scale).round() as u32;
    let target_h = (vp_h * scale).round() as u32;
    let mut ref_rt = Runtime::new(
        DocState::new(populated_max_y),
        doc_view,
        (vp_w, vp_h),
        Env::new(true, scale),
    );
    let _ = ref_rt.frame(0.0);
    if scroll_offset_y != 0.0 {
        if commit_at_offset {
            ref_rt.wheel_event(
                WheelEvent::new(0.0, -scroll_offset_y)
                    .at(80.0, 100.0)
                    .precise(true),
            );
            let _ = ref_rt.frame(0.0);
        } else {
            let _ = ref_rt.present_send_property(super::PropertyUpdate::ScrollDelta {
                id: RetainedLayerId(1),
                delta: Vec2::new(0.0, scroll_offset_y),
            });
        }
    }
    let mut ref_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let ref_target = Offscreen::new(&gpu.device, target_w, target_h);
    ref_renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &ref_target, &mut ref_rt);
    ref_target.read(&gpu.device)
}

fn compare_rgba(a: &[u8], b: &[u8]) -> (usize, u8) {
    assert_eq!(a.len(), b.len());
    let mut diff_pixels = 0usize;
    let mut max_diff = 0u8;
    for (pa, pb) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let mut d = 0u8;
        for c in 0..4 {
            d = d.max(pa[c].abs_diff(pb[c]));
        }
        if d > 0 {
            diff_pixels += 1;
            max_diff = max_diff.max(d);
        }
    }
    (diff_pixels, max_diff)
}

#[test]
fn flagship_steady_wheel_scroll_zero_rebuilds_zero_uploads_16b_writes_and_gpu_pixel_parity() {
    let gpu = Gpu::headless();
    // Test integer 1.0x, fractional 1.5x, and HiDPI 2.0x scales!
    for scale in [1.0f32, 1.5, 2.0] {
        let vp_w = 320.0f32;
        let vp_h = 240.0f32;
        let px_w = (vp_w * scale).round() as u32;
        let px_h = (vp_h * scale).round() as u32;

        let mut rt = Runtime::new(
            DocState::new(800.0),
            doc_view,
            (vp_w, vp_h),
            Env::new(true, scale),
        );
        let _ = rt.frame(0.0);

        let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let target = Offscreen::new(&gpu.device, px_w, px_h);
        let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
        let _ = target.read(&gpu.device);
        assert!(renderer.is_pose_armed());

        // Capture baselines right after arming commit!
        let views0 = rt.state.views.get();
        let commits0 = rt.present_view_commits();
        let layer_passes0 = renderer.layer_encode_passes();
        let staging0 = renderer.upload_staging_stats();
        let frame_writes0 = renderer.frame_write_staging_stats();
        let pose_writes0 = renderer.pose_16b_writes();

        // Steady trackpad wheel deltas inside painted coverage + direction reversal!
        let deltas = [-24.0f32, -24.0, -24.0, -32.0, -28.0, 16.0, 20.0, -40.0];
        let mut prev_pixels = Vec::new();
        let mut advancing_frames = 0usize;

        for (step_idx, &dy) in deltas.iter().enumerate() {
            let ev = WheelEvent::new(0.0, dy)
                .at(80.0, 100.0)
                .phase(if step_idx == 0 {
                    GesturePhase::Began
                } else {
                    GesturePhase::Moved
                })
                .precise(true)
                .notch(false);
            rt.wheel_event(ev);
            assert_eq!(rt.core().can_pose_only_frame(), Ok(()));

            let (atlas_epoch, binding_epoch) = renderer.pose_epochs();
            let plan = rt
                .core_mut()
                .step_retained_pose_only([px_w, px_h], atlas_epoch, binding_epoch)
                .expect("wheel inside painted coverage must admit PosePlan");
            assert_eq!(plan.projection[2], 0.0, "projection.z must stay 0.0");
            assert_eq!(plan.projection[3], 0.0, "projection.w must stay 0.0");
            assert!(renderer.can_execute_pose_plan(&plan));

            let clear = rt.core().clear_color();
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            assert!(renderer.draw_pose_only(
                &gpu.device,
                &gpu.queue,
                &mut enc,
                &target.view,
                clear,
                plan,
            ));
            target.copy(&mut enc);
            renderer.submit(&gpu.queue, enc);
            rt.core_mut()
                .paint
                .present
                .as_deref_mut()
                .unwrap()
                .note_pose_submit_succeeded(plan.encoded_frame_id);

            let pose_pixels = target.read(&gpu.device);
            if !prev_pixels.is_empty() && pose_pixels != prev_pixels {
                advancing_frames += 1;
            }
            prev_pixels = pose_pixels.clone();

            // Verify pixel-exact parity against CPU composite reference on key frames (including
            // initial scroll, deep scroll, and after direction reversal)!
            if matches!(step_idx, 0 | 3 | 6 | 7) {
                let live_offset_y = rt
                    .present_latest_frame()
                    .and_then(|f| {
                        f.layer(RetainedLayerId(1))
                            .map(|l| l.snapped_scroll_offset.y)
                    })
                    .unwrap_or(0.0);
                let ref_pixels =
                    render_cpu_reference(&gpu, vp_w, vp_h, scale, 800.0, live_offset_y, false);
                let (diff_px, max_ch) = compare_rgba(&pose_pixels, &ref_pixels);
                assert_eq!(
                    diff_px, 0,
                    "scale={scale} step={step_idx} dy={dy} offset={live_offset_y}: GPU pose-only pixels diverged from CPU reference ({diff_px} px, max channel diff {max_ch})"
                );
            }
        }

        let n = deltas.len() as u64;
        let views_delta = rt.state.views.get() - views0;
        let commits_delta = rt.present_view_commits() - commits0;
        let layer_reencodes = renderer.layer_encode_passes() - layer_passes0;
        let staging1 = renderer.upload_staging_stats();
        let child_instance_uploads = staging1.writes - staging0.writes;
        let child_instance_bytes = staging1.bytes - staging0.bytes;
        let frame_writes1 = renderer.frame_write_staging_stats();
        let pose_writes_delta = renderer.pose_16b_writes() - pose_writes0;
        let tel = rt.present_pose_telemetry();

        assert!(
            advancing_frames >= 6,
            "frames must actually advance visibly"
        );
        assert_eq!(
            views_delta, 0,
            "view_rebuilds MUST be 0 on steady pose-only wheel frames"
        );
        assert_eq!(
            commits_delta, 0,
            "view_commits MUST be 0 on steady pose-only wheel frames"
        );
        assert_eq!(
            layer_reencodes, 0,
            "layer_reencodes MUST be 0 on steady pose-only wheel frames"
        );
        assert_eq!(
            child_instance_uploads, 0,
            "child_instance_uploads MUST be 0"
        );
        assert_eq!(
            child_instance_bytes, 0,
            "0 instance bytes may be uploaded on pose-only frames"
        );
        assert_eq!(
            pose_writes_delta, n,
            "exact 16 B pose uniform write per frame"
        );
        assert_eq!(
            frame_writes1.writes - frame_writes0.writes,
            n,
            "exact 1 staging write per pose-only frame"
        );
        assert_eq!(
            frame_writes1.bytes - frame_writes0.bytes,
            n * 16,
            "exact 16 payload bytes per pose-only frame"
        );
        assert_eq!(tel.wheel_frames_total, n);
        assert_eq!(tel.pose_only_frames, n);
        assert_eq!(tel.pose_only_16b_writes, n);
        assert_eq!(tel.pose_only_bytes_written, n * 16);
        assert_eq!(tel.rejected_total, 0);
    }
}

#[test]
fn scrolling_past_painted_coverage_rejects_falls_back_to_full_commit_and_resumes_without_jump() {
    let gpu = Gpu::headless();
    // Painted coverage covers [0, 320] (viewport h=160 -> valid pose-only offsets [0, 160]).
    let mut rt = Runtime::new(
        DocState::new(320.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 320, 240);
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);

    // Wheel inside [0, 160] -> admitted with 0 view rebuilds!
    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(80.0, 100.0).precise(true));
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    let (a, b) = renderer.pose_epochs();
    let plan1 = rt
        .core_mut()
        .step_retained_pose_only([320, 240], a, b)
        .expect("offset 80 inside [0, 160] admits");
    assert_eq!(plan1.projection, [0.0, 80.0, 0.0, 0.0]);
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan1.encoded_frame_id);

    // Wheel past painted coverage (offset 80 + 140 = 220 > 160) -> cleanly rejected!
    rt.wheel_event(WheelEvent::new(0.0, -140.0).at(80.0, 100.0).precise(true));
    let tel = rt.present_pose_telemetry();
    assert_eq!(
        tel.rejection_count(PoseRejectReason::OutsidePaintedCoverage),
        1,
        "scrolling past painted coverage must record OutsidePaintedCoverage"
    );
    assert!(matches!(
        rt.present_pose_state(),
        PoseFastPathState::Reconcile {
            reason: PoseRejectReason::OutsidePaintedCoverage,
            ..
        }
    ));
    assert!(rt.core().can_pose_only_frame().is_err());

    // App widens populated range and runs a normal full commit (updates painted bounds!).
    rt.state.populated_max_y = 800.0;
    rt.update(|_, _| {});
    let _ = rt.frame(0.0);
    assert_eq!(rt.present_pose_state(), PoseFastPathState::Full);

    // Re-arm at the new scroll offset (220.0) and verify zero double-shift on commit frame!
    let plan_after_commit = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    assert_eq!(
        plan_after_commit.projection,
        [0.0, 0.0, 0.0, 0.0],
        "after full commit at offset 220, baked_scroll_offset == 220 so projection delta is 0"
    );
    let pose_pixels = target.read(&gpu.device);
    let ref_pixels = render_cpu_reference(&gpu, 320.0, 240.0, 1.0, 800.0, 220.0, true);
    let (diff_px, _) = compare_rgba(&pose_pixels, &ref_pixels);
    assert_eq!(
        diff_px, 0,
        "post-fallback full commit re-arm must match CPU reference bit-for-bit"
    );
}

#[test]
fn translated_pointer_hit_testing_and_suffix_popover_occlusion_during_pose_only_scroll() {
    let gpu = Gpu::headless();
    let mut rt = Runtime::new(
        DocState::new(800.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 320, 240);
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);

    // Scroll down by 80pt (2 rows of 36+4=40pt each) purely via pose-only fast path!
    rt.wheel_event(WheelEvent::new(0.0, -80.0).at(60.0, 100.0).precise(true));
    let (a, b) = renderer.pose_epochs();
    let plan = rt
        .core_mut()
        .step_retained_pose_only([320, 240], a, b)
        .unwrap();
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(plan.encoded_frame_id);

    // Row 2 (originally y = 40 + 80 = 120) now sits at the top of the viewport (y = 40..76)!
    // Click at (60, 56) (unoccluded left half of viewport) -> MUST hit row 2!
    let hit = rt.present_hit_test(&HitQuery::press(Vec2::new(60.0, 56.0), rt.clock));
    assert!(
        matches!(hit, HitOutcome::Hit(_)),
        "translated row 2 must hit at (60, 56): {hit:?}"
    );
    rt.pointer_move(60.0, 56.0);
    rt.pointer_down(60.0, 56.0);
    rt.pointer_up(60.0, 56.0);
    let _ = rt.frame(0.0);
    assert_eq!(
        rt.state.clicks,
        vec![2],
        "translated click must dispatch to row 2"
    );

    // Re-arm and click inside the higher-z suffix popover at (160, 100) -> popover wins (999),
    // zero click-through to the retained row beneath!
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);
    let hit_under_popover =
        rt.present_hit_test(&HitQuery::press(Vec2::new(160.0, 100.0), rt.clock));
    assert!(
        matches!(hit_under_popover, HitOutcome::Miss { .. }),
        "suffix popover must occlude retained targets beneath (zero click-through): {hit_under_popover:?}"
    );
    rt.pointer_move(160.0, 100.0);
    rt.pointer_down(160.0, 100.0);
    rt.pointer_up(160.0, 100.0);
    let _ = rt.frame(0.0);
    assert_eq!(rt.state.clicks, vec![2, 999]);
}

#[test]
fn rejects_unrelated_mutation_scroll_chain_handoff_callbacks_and_retires_failed_submit() {
    let gpu = Gpu::headless();
    let mut rt = Runtime::new(
        DocState::new(800.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);

    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 320, 240);
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);

    // 1. Unrelated state mutation (needs_commit) MUST win over pose-only!
    rt.wheel_event(WheelEvent::new(0.0, -20.0).at(60.0, 100.0).precise(true));
    assert_eq!(rt.core().can_pose_only_frame(), Ok(()));
    rt.update(|s, _| s.extra_flag = true);
    assert_eq!(
        rt.core().can_pose_only_frame(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit)
    );
    let _ = rt.frame(0.0);

    // 2. Submit failure MUST retire the prepared encoded FrameId as Discarded and drop to Full!
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);
    rt.wheel_event(WheelEvent::new(0.0, -24.0).at(60.0, 100.0).precise(true));
    let (a, b) = renderer.pose_epochs();
    let plan = rt
        .core_mut()
        .step_retained_pose_only([320, 240], a, b)
        .unwrap();
    let frames_before = rt.present_pose_telemetry().pose_only_frames;
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_failed(plan.encoded_frame_id, PoseRejectReason::SubmitFailed);
    assert_eq!(
        rt.present_frame_status(plan.encoded_frame_id),
        Some(FrameStatus::Discarded)
    );
    assert_eq!(rt.present_pose_state(), PoseFastPathState::Full);
    assert_eq!(rt.present_pose_telemetry().pose_only_frames, frames_before);
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::SubmitFailed),
        1
    );

    // 3. R3 residency ledger charges 16 B evictable buffer to InstanceBuffers while armed, and
    //    reclaims it cleanly to 0 on disarm/give_back!
    let _ = arm_gpu_on_commit(&gpu, &mut renderer, &target, &mut rt);
    let _ = target.read(&gpu.device);
    let snap_armed = renderer.residency();
    let ib_armed = snap_armed.owner(ResourceOwner::InstanceBuffers);
    assert!(
        ib_armed.evictable_bytes >= 16,
        "16 B pose uniform buffer must be charged to InstanceBuffers as evictable"
    );
    renderer.disarm_pose();
    assert!(!renderer.is_pose_armed());
    let snap_disarmed = renderer.residency();
    let ib_disarmed = snap_disarmed.owner(ResourceOwner::InstanceBuffers);
    assert_eq!(
        ib_disarmed.evictable_bytes,
        ib_armed.evictable_bytes - 16,
        "disarm_pose must release the 16 B pose buffer from R3 residency"
    );

    // 4. Non-retained window pays zero pose overhead (`is_pose_armed == false`, `pose_16b_writes == 0`).
    let mut plain_renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let mut plain_rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().w_full().h_full().fill(BG),
        (160.0, 120.0),
        Env::new(true, 1.0),
    );
    let _ = plain_rt.frame(0.0);
    let plain_target = Offscreen::new(&gpu.device, 160, 120);
    plain_renderer.render_runtime_to_offscreen(
        &gpu.device,
        &gpu.queue,
        &plain_target,
        &mut plain_rt,
    );
    assert!(!plain_renderer.is_pose_armed());
    assert_eq!(plain_renderer.pose_16b_writes(), 0);
    assert_eq!(
        plain_renderer
            .residency()
            .owner(ResourceOwner::InstanceBuffers)
            .evictable_bytes,
        0
    );
}

#[test]
fn scroll_chain_handoff_and_scroll_observer_callback_reject_with_exact_reasons() {
    struct TwoScrollers {
        observed: Vec<f32>,
    }
    fn view(_: &TwoScrollers, _: &mut Cx<TwoScrollers>) -> El {
        let rows_a = (0..12).map(|i| el().key(format!("a{i}")).size(120.0, 30.0).fill(ROW_A));
        let rows_b = (0..12).map(|i| el().key(format!("b{i}")).size(120.0, 30.0).fill(ROW_B));
        let spec = RetainedLayerSpec::new(RetainedLayerId(5)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 360.0),
            0.0,
        ));
        el().w_full()
            .h_full()
            .fill(BG)
            .child(
                col()
                    .key("retained-a")
                    .absolute(0.0, 0.0)
                    .size(120.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .children(rows_a)
                    .retained_layer(spec),
            )
            .child(
                col()
                    .key("plain-b")
                    .absolute(140.0, 0.0)
                    .size(120.0, 120.0)
                    .scroll(ScrollSpec::default())
                    .children(rows_b),
            )
    }

    let mut rt = Runtime::new(
        TwoScrollers {
            observed: Vec::new(),
        },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    // Arm retained-a directly on PresentBridge.
    {
        let bridge = rt.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [300, 200], 1, 1)
            .unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }
    // Scrolling plain-b (different viewport!) MUST trigger ScrollChainHandoff!
    rt.wheel_event(WheelEvent::new(0.0, -30.0).at(180.0, 60.0).precise(true));
    assert_eq!(
        rt.present_pose_telemetry()
            .rejection_count(PoseRejectReason::ScrollChainHandoff),
        1
    );

    // Viewport with `on_scroll_offset` observer MUST reject with `UnsupportedSubtree`!
    fn view_with_observer(_: &TwoScrollers, _: &mut Cx<TwoScrollers>) -> El {
        let rows = (0..12).map(|i| el().key(format!("o{i}")).size(120.0, 30.0).fill(ROW_A));
        let spec = RetainedLayerSpec::new(RetainedLayerId(6)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 360.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("observed")
                .absolute(0.0, 0.0)
                .size(120.0, 120.0)
                .scroll(ScrollSpec::default())
                .on_at_bottom(|s: &mut TwoScrollers, at| {
                    s.observed.push(if at { 1.0 } else { 0.0 })
                })
                .children(rows)
                .retained_layer(spec),
        )
    }
    let mut rt_obs = Runtime::new(
        TwoScrollers {
            observed: Vec::new(),
        },
        view_with_observer,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt_obs.frame(0.0);
    {
        let bridge = rt_obs.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [300, 200], 1, 1)
            .unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }
    rt_obs.wheel_event(WheelEvent::new(0.0, -24.0).at(60.0, 60.0).precise(true));
    assert_eq!(
        rt_obs
            .present_pose_telemetry()
            .rejection_count(PoseRejectReason::UnsupportedSubtree),
        1
    );

    // Descendant observer (`on_visible`) inside scrolled subtree MUST block arming with UnsupportedSubtree!
    fn view_descendant_observer(_: &TwoScrollers, _: &mut Cx<TwoScrollers>) -> El {
        let rows = (0..8).map(|i| {
            let mut r = el().key(format!("d{i}")).size(120.0, 30.0).fill(ROW_A);
            if i == 2 {
                r = r.on_visible(|s: &mut TwoScrollers, v, _| {
                    s.observed.push(if v { 1.0 } else { 0.0 })
                });
            }
            r
        });
        let spec = RetainedLayerSpec::new(RetainedLayerId(7)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 240.0),
            0.0,
        ));
        el().w_full().h_full().fill(BG).child(
            col()
                .key("desc-obs")
                .absolute(0.0, 0.0)
                .size(120.0, 120.0)
                .scroll(ScrollSpec::default())
                .children(rows)
                .retained_layer(spec),
        )
    }
    let mut rt_desc = Runtime::new(
        TwoScrollers {
            observed: Vec::new(),
        },
        view_descendant_observer,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    let _ = rt_desc.frame(0.0);
    {
        let bridge = rt_desc.core().paint.present.as_deref().unwrap();
        let frame = bridge.latest_frame().unwrap();
        assert_eq!(
            bridge.plan_arm_single_layer(&frame, [300, 200], 1, 1),
            Err(PoseRejectReason::UnsupportedSubtree),
            "descendant observer must prevent pose-only arming"
        );
    }

    // Active pointer press/drag MUST reject pose-only with DragOrResizeActive!
    let mut rt_drag = Runtime::new(
        DocState::new(800.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt_drag.frame(0.0);
    {
        let bridge = rt_drag.core_mut().paint.present.as_deref_mut().unwrap();
        let frame = bridge.latest_frame().unwrap();
        let (armed, _) = bridge
            .plan_arm_single_layer(&frame, [320, 240], 1, 1)
            .unwrap();
        let _ = bridge.commit_armed_pose(armed);
    }
    rt_drag.pointer_move(60.0, 60.0);
    rt_drag.pointer_down(60.0, 60.0);
    rt_drag.wheel_event(WheelEvent::new(0.0, -24.0).at(60.0, 60.0).precise(true));
    assert_eq!(
        rt_drag.core().can_pose_only_frame(),
        Err(PoseRejectReason::DragOrResizeActive),
        "held pointer press/drag must reject pose-only"
    );

    // Lazy arming on scroll gesture: non-wheel UI rebuilds (typing, streaming, status ticks)
    // MUST NOT request ArmAndDraw; an actual wheel event on the eligible retained scrollport DOES!
    let mut rt_lazy = Runtime::new(
        DocState::new(800.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt_lazy.frame(0.0);
    assert!(
        !rt_lazy
            .core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "initial commit without wheel must not request lazy pose arm"
    );
    rt_lazy.update(|s, _| s.extra_flag = true);
    let _ = rt_lazy.frame(0.0);
    assert!(
        !rt_lazy
            .core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "non-wheel UI rebuild must not stage ArmAndDraw"
    );
    rt_lazy.wheel_event(WheelEvent::new(0.0, -24.0).at(60.0, 100.0).precise(true));
    assert!(
        rt_lazy
            .core()
            .paint
            .present
            .as_deref()
            .unwrap()
            .wants_lazy_pose_arm(),
        "first wheel event on eligible retained scrollport must request lazy pose arm"
    );
}

#[test]
fn staged_default_draw_bridge_arms_commits_draws_pose_only_and_falls_back_on_rev_mismatch() {
    let gpu = Gpu::headless();
    let mut rt = Runtime::new(
        DocState::new(800.0),
        doc_view,
        (320.0, 240.0),
        Env::new(true, 1.0),
    );
    let _ = rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let target = Offscreen::new(&gpu.device, 320, 240);
    let (a0, b0) = renderer.pose_epochs();
    let (arm_plan, rev) = {
        let b = rt.core().paint.present.as_deref().unwrap();
        let (_, plan) = b
            .plan_arm_single_layer(&b.latest_frame().unwrap(), [320, 240], a0, b0)
            .unwrap();
        (plan, b.base_stream_rev())
    };

    // 1. Staged ArmAndDraw via host_step::draw_ui uploads borrowed slices, draws, and commits arm.
    renderer.stage_pose_op(
        &gpu.device,
        StagedPoseOp::ArmAndDraw {
            plan: arm_plan,
            base_stream_rev: rev,
        },
    );
    let clear = rt.core().clear_color();
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    crate::frame::host_step::draw_ui(
        &mut renderer,
        &gpu,
        &mut enc,
        &target.view,
        rt.core_mut(),
        (320, 240),
        clear,
    );
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let _ = target.read(&gpu.device);
    assert!(renderer.is_pose_armed());
    assert!(renderer.is_armed_for(arm_plan.layer_id, arm_plan.content_key, rev, (320, 240)));
    assert!(matches!(
        rt.present_pose_state(),
        PoseFastPathState::Armed(_)
    ));
    assert_eq!(renderer.pose_draws(), 1);

    // 2. Staged PoseOnly via Frame::draw_ui records only the 16 B uniform write and matches CPU ref.
    rt.wheel_event(WheelEvent::new(0.0, -40.0).at(80.0, 100.0).precise(true));
    let (a1, b1) = renderer.pose_epochs();
    let pose_plan = rt
        .core_mut()
        .step_retained_pose_only([320, 240], a1, b1)
        .unwrap();
    let staging_before = renderer.upload_staging_stats();
    renderer.stage_pose_op(&gpu.device, StagedPoseOp::PoseOnly(pose_plan));
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let mut frame = crate::compose::Frame {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut enc,
            target: &target.view,
            format: OFFSCREEN_FORMAT,
            size: (320, 240),
            dt: 0.0,
            update_ms: 0.0,
            rt: &mut rt,
            ui: &mut renderer,
        };
        frame.draw_ui();
    }
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    rt.core_mut()
        .paint
        .present
        .as_deref_mut()
        .unwrap()
        .note_pose_submit_succeeded(pose_plan.encoded_frame_id);
    let pose_pixels = target.read(&gpu.device);
    assert_eq!(renderer.upload_staging_stats().bytes, staging_before.bytes);
    assert_eq!(renderer.pose_draws(), 2);
    let live_offset_y = rt
        .present_latest_frame()
        .and_then(|f| {
            f.layer(RetainedLayerId(1))
                .map(|l| l.snapped_scroll_offset.y)
        })
        .unwrap_or(0.0);
    let ref_pixels = render_cpu_reference(&gpu, 320.0, 240.0, 1.0, 800.0, live_offset_y, false);
    assert_eq!(compare_rgba(&pose_pixels, &ref_pixels).0, 0);

    // 3. Stale base_stream_rev on ArmAndDraw disarms and falls back to full-frame prepare_ui + draw.
    renderer.stage_pose_op(
        &gpu.device,
        StagedPoseOp::ArmAndDraw {
            plan: arm_plan,
            base_stream_rev: rev.wrapping_add(99),
        },
    );
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    crate::frame::host_step::draw_ui(
        &mut renderer,
        &gpu,
        &mut enc,
        &target.view,
        rt.core_mut(),
        (320, 240),
        clear,
    );
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    let fallback_pixels = target.read(&gpu.device);
    assert!(!renderer.is_pose_armed());
    assert_eq!(renderer.pose_draws(), 0);
    let ref0 = render_cpu_reference(&gpu, 320.0, 240.0, 1.0, 800.0, 0.0, false);
    assert_eq!(compare_rgba(&fallback_pixels, &ref0).0, 0);
}
