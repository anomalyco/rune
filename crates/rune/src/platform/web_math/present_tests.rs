#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, RenderPrep, StepInfo};
use crate::platform::web_math::{WebDrawKind, should_record_presented, web_frame_gate};
use crate::present::{
    FrameId, PopulatedRange, PosePlan, PoseRejectReason, RetainedLayerId, RetainedLayerSpec,
    ScrollConfig,
};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;
use crate::{Cx, El, Env, Runtime, el};

#[test]
fn web_frame_touch_preserves_full_priority_over_scroll() {
    let mut touch = WebFrameTouch::default();
    assert!(touch.is_untouched());
    assert!(!touch.is_scroll_only());

    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
    assert!(touch.is_scroll_only());
    assert!(!touch.is_untouched());

    // Full always wins over ScrollOnly and cannot be downgraded back via mark_scroll or mark_wheel.
    touch.mark_full();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_scroll();
    assert_eq!(touch, WebFrameTouch::Full);
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::Full);

    assert_eq!(touch.take(), WebFrameTouch::Full);
    assert!(touch.is_untouched());

    // mark_wheel aliases mark_scroll cleanly.
    touch.mark_wheel();
    assert_eq!(touch, WebFrameTouch::ScrollOnly);
}

#[test]
fn decide_web_frame_path_admits_pose_only_only_on_clean_gpu_frames() {
    let base = WebPoseGate {
        draw: WebDrawKind::Gpu,
        touch: WebFrameTouch::ScrollOnly,
        has_active_retained: true,
        runtime_allows_pose: true,
        checking_gpu: false,
        compositor_draws_own: false,
        compositor_animating: false,
        srgb_matches: true,
        in_canvas_dirty: false,
    };
    assert_eq!(decide_web_frame_path(base), WebFrameDecision::PoseOnly);
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            touch: WebFrameTouch::Untouched,
            ..base
        }),
        WebFrameDecision::PoseOnly,
    );

    // Any non-GPU draw mode (CPU, HandingOver, ContextLost, TerminalFailed, Moving) forces Full.
    for draw in [
        WebDrawKind::Cpu,
        WebDrawKind::HandingOver,
        WebDrawKind::ContextLost,
        WebDrawKind::TerminalFailed,
        WebDrawKind::Moving,
    ] {
        assert_eq!(
            decide_web_frame_path(WebPoseGate { draw, ..base }),
            WebFrameDecision::Full,
            "draw mode {draw:?} must force Full"
        );
    }

    // Any unrelated touch, runtime rejection, shader check, compositor, reblend, or in-canvas work forces Full.
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            touch: WebFrameTouch::Full,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            has_active_retained: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            runtime_allows_pose: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            checking_gpu: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            compositor_draws_own: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            compositor_animating: true,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            srgb_matches: false,
            ..base
        }),
        WebFrameDecision::Full
    );
    assert_eq!(
        decide_web_frame_path(WebPoseGate {
            in_canvas_dirty: true,
            ..base
        }),
        WebFrameDecision::Full
    );
}

#[test]
fn can_attempt_web_pose_arm_rejects_unsafe_host_states() {
    let clean = WebPoseArmGate {
        is_loop_frame: false,
        has_active_retained: true,
        has_dirty_images: false,
        compositor_draws_own: false,
        checking_gpu: false,
        surface_size: (800, 600),
        has_surfaces: false,
        has_element_shaders: false,
        has_layer_masks: false,
        has_materials: false,
        has_continuous_pose_blocker: false,
        has_pending_captures: false,
        has_pending_input_or_stale: false,
    };
    assert!(can_attempt_web_pose_arm(clean));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_pending_input_or_stale: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        is_loop_frame: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_active_retained: false,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_dirty_images: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        compositor_draws_own: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        checking_gpu: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        surface_size: (0, 600),
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        surface_size: (800, 0),
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_surfaces: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_element_shaders: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_layer_masks: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_materials: true,
        ..clean
    }));
    assert!(!can_attempt_web_pose_arm(WebPoseArmGate {
        has_pending_captures: true,
        ..clean
    }));
}

#[test]
fn should_record_presented_with_pose_clears_cache_on_pose_or_busy_retained() {
    assert!(should_record_presented(true, false, false, false));
    assert!(should_record_presented_with_pose(
        true, false, false, false, false, false
    ));
    assert!(!should_record_presented_with_pose(
        true, false, false, false, true, false
    ));
    assert!(!should_record_presented_with_pose(
        true, false, false, false, false, true
    ));
}

#[derive(Default)]
struct RetainedMockState {
    views: std::cell::Cell<u32>,
    taps: std::cell::Cell<u32>,
    pressable_rows: bool,
    with_web_image: bool,
}

fn retained_view(s: &RetainedMockState, _: &mut Cx<RetainedMockState>) -> El {
    s.views.set(s.views.get() + 1);
    let pressable = s.pressable_rows;
    let rows = (0..40).map(move |i| {
        let row = el()
            .key(format!("row-{i}"))
            .size(320.0, 28.0)
            .fill(crate::Color {
                r: 0.15,
                g: 0.2 + (i % 5) as f32 * 0.05,
                b: 0.35,
                a: 1.0,
            });
        if pressable {
            row.on_press(|st: &mut RetainedMockState| st.taps.set(st.taps.get() + 1))
        } else {
            row
        }
    });
    let mut host = crate::col()
        .key("scroll-host")
        .size(320.0, 240.0)
        .scroll(crate::ScrollSpec::default())
        .children(rows);
    if s.with_web_image {
        host = host.child(
            el().key("dom-web-image")
                .size(320.0, 28.0)
                .web_image("https://example.com/a.png"),
        );
    }
    el().w_full().h_full().child(host.retained_layer(
        RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
            PopulatedRange::vertical(0.0, 1120.0 - 240.0),
            0.0,
        )),
    ))
}

/// Browser-free host exercising `WebFrameHost`'s `InlinePresenter` + `PoseOnly` lifecycle
/// (lazy arm on wheel, zero-rebuild `PoseOnly` frames, surface reconfigure invalidation,
/// device-loss retirement, and CPU fallback continuity) through `frame::host_step::run`.
struct MockWebPoseHost {
    rt: Runtime<RetainedMockState>,
    clock: FrameClock,
    fake_now: Option<Instant>,
    draw: WebDrawKind,
    frame_touch: WebFrameTouch,
    decision: WebFrameDecision,
    pose_plan: Option<PosePlan>,
    encoded_frame_id: Option<FrameId>,
    last_presented: Option<crate::window::Presented>,
    config: rune_gpu::SurfaceConfiguration,
    configure_gen: u64,
    armed_gpu: bool,
    fail_acquire: Option<Missed>,
    device_lost_mid_submit: bool,
    pose_draws: u32,
    full_draws: u32,
    cpu_draws: u32,
    retired_frames: u32,
}

impl MockWebPoseHost {
    fn new() -> Self {
        Self::with_state(RetainedMockState::default())
    }

    fn new_pressable_deterministic() -> Self {
        let mut host = Self::with_state(RetainedMockState {
            pressable_rows: true,
            ..RetainedMockState::default()
        });
        let start = host.clock.last();
        host.rt.wall_start = None;
        host.fake_now = Some(start);
        host
    }

    fn with_state(state: RetainedMockState) -> Self {
        let start = crate::time::now();
        let mut rt = Runtime::new(state, retained_view, (320.0, 240.0), Env::default());
        rt.set_system_reduced_motion(false);
        rt.wall_start = Some(start);
        rt.set_srgb_blend(true);
        let config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: 320,
            height: 240,
            present_mode: rune_gpu::PresentMode::Fifo,
            desired_maximum_frame_latency: 2,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: Vec::new(),
            color_space: Default::default(),
        };
        Self {
            rt,
            clock: FrameClock::new(start),
            fake_now: None,
            draw: WebDrawKind::Gpu,
            frame_touch: WebFrameTouch::Full,
            decision: WebFrameDecision::Full,
            pose_plan: None,
            encoded_frame_id: None,
            last_presented: None,
            config,
            configure_gen: 1,
            armed_gpu: false,
            fail_acquire: None,
            device_lost_mid_submit: false,
            pose_draws: 0,
            full_draws: 0,
            cpu_draws: 0,
            retired_frames: 0,
        }
    }

    fn sync_meta(&mut self) {
        if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut()
            && self.draw == WebDrawKind::Gpu
        {
            bridge.sync_surface_swap_gen(self.configure_gen);
        }
    }

    fn wheel(&mut self, dy: f32) {
        let input = crate::input::host_events::web_mouse_wheel_input_with_cancel(
            winit::event::MouseScrollDelta::PixelDelta(winit::dpi::PhysicalPosition::new(
                0.0,
                f64::from(dy),
            )),
            crate::GesturePhase::Moved,
            false,
            1.0,
            crate::input::key_table::web_mods(false, false, false, false),
            false,
            crate::runtime::LINE_POINTS,
        );
        let (redraw, _) =
            crate::input::host_events::web_wheel(self.rt.core_mut(), input, false, false);
        assert!(
            redraw,
            "wheel over scrollable retained layer must request redraw"
        );
        self.frame_touch.mark_scroll();
    }

    fn touch(&mut self, id: u64, phase: crate::TouchPhase, x: f32, y: f32, time: f64) {
        let was_touch_pan =
            matches!(phase, crate::TouchPhase::Moved) && self.rt.core().touch_pan_active_for(id);
        self.rt.touch(id, phase, x, y, time);
        let touch_scroll_only = was_touch_pan && self.rt.core().touch_pan_active_for(id);
        if matches!(phase, crate::TouchPhase::Ended) {
            let _ = self.rt.frame(0.0);
        }
        if touch_scroll_only {
            self.frame_touch.mark_scroll();
        } else {
            self.frame_touch.mark_full();
        }
    }

    fn scroll_offset_y(&self) -> f64 {
        self.rt
            .scroll_offset_f64("scroll-host")
            .expect("scroll-host")
            .1
    }

    fn now(&self) -> Instant {
        self.fake_now.unwrap_or_else(crate::time::now)
    }

    fn advance_ms(&mut self, ms: u64) {
        if let Some(now) = &mut self.fake_now {
            *now += std::time::Duration::from_millis(ms);
        }
    }

    fn simulate_reconfigure(&mut self) {
        self.configure_gen += 1;
        self.armed_gpu = false;
        self.last_presented = None;
        self.frame_touch.mark_full();
    }

    fn simulate_device_loss_to_cpu(&mut self) {
        self.draw = WebDrawKind::Cpu;
        self.armed_gpu = false;
        self.last_presented = None;
        self.frame_touch.mark_full();
        if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut() {
            bridge.notify_device_lost();
        }
        self.rt
            .core_mut()
            .set_renderer_kind(crate::RendererKind::Cpu);
    }

    fn simulate_gpu_restore(&mut self) {
        self.draw = WebDrawKind::Gpu;
        self.configure_gen += 1;
        self.armed_gpu = false;
        self.last_presented = None;
        self.frame_touch.mark_full();
        self.rt
            .core_mut()
            .set_renderer_kind(crate::RendererKind::Gpu);
        self.rt.core_mut().invalidate();
    }
}

impl FrameHost for MockWebPoseHost {
    type Drawable = u32;
    type Prepared = (Option<FrameId>, bool);

    fn gate(&mut self) -> Gate {
        let touch = self.frame_touch.take();
        let has_active_retained = self.rt.core().has_active_retained_layers();
        let has_busy_retained = self.rt.core().has_busy_retained_layers();
        let runtime_pose = if has_active_retained {
            self.rt.core().can_pose_only_frame_with_touch_coast()
        } else {
            Err(PoseRejectReason::NoArmedLayer)
        };
        self.decision = decide_web_frame_path(WebPoseGate {
            draw: self.draw,
            touch,
            has_active_retained,
            runtime_allows_pose: runtime_pose.is_ok(),
            checking_gpu: false,
            compositor_draws_own: false,
            compositor_animating: false,
            srgb_matches: true,
            in_canvas_dirty: false,
        });
        if has_active_retained && self.decision != WebFrameDecision::PoseOnly {
            self.rt.core_mut().record_pose_gate_rejection(
                touch.is_scroll_only(),
                touch == WebFrameTouch::Full,
                runtime_pose,
                false,
                false,
            );
        }
        let quiet_candidate = self.draw == WebDrawKind::Gpu
            && self.last_presented.is_some()
            && self.decision != WebFrameDecision::PoseOnly
            && !touch.is_scroll_only()
            && !has_busy_retained;
        web_frame_gate(false, self.draw, quiet_candidate)
    }

    fn step_quiet(&mut self) -> StepInfo {
        self.step_runtime()
    }

    fn is_unchanged(&mut self, info: &StepInfo) -> bool {
        self.draw == WebDrawKind::Gpu
            && self.decision != WebFrameDecision::PoseOnly
            && !self.rt.core().has_busy_retained_layers()
            && self.last_presented.as_ref().is_some_and(|p| {
                p.unchanged_core(self.rt.core(), &self.config, info.animating, None)
            })
    }

    fn acquire(&mut self) -> Acquire<u32> {
        if let Some(missed) = self.fail_acquire.take() {
            return Acquire::Missed(missed);
        }
        Acquire::Ready(1)
    }

    fn step_runtime(&mut self) -> StepInfo {
        let now = self.now();
        if self.decision == WebFrameDecision::PoseOnly {
            self.sync_meta();
            if self.draw == WebDrawKind::Gpu && self.armed_gpu {
                let gap = now
                    .saturating_duration_since(self.clock.last())
                    .as_secs_f64();
                let dt_s = crate::frame::clock::split(gap, true).total();
                match self
                    .rt
                    .core_mut()
                    .step_retained_pose_only_with_coast(dt_s, [320, 240], 1, 1)
                {
                    Ok(plan) => {
                        self.clock.hold(now);
                        self.pose_plan = Some(plan);
                        self.encoded_frame_id = Some(plan.encoded_frame_id);
                        let animating = self.rt.core().retained_present_animating()
                            || self.rt.core().touch_coast_animating();
                        return StepInfo {
                            runtime_animating: animating,
                            animating,
                            dt: 0.0,
                            update_ms: 0.0,
                            presents_at: None,
                        };
                    }
                    Err(_) => {
                        self.decision = WebFrameDecision::Full;
                    }
                }
            } else {
                self.decision = WebFrameDecision::Full;
            }
        }
        let (core, mut app) = self.rt.split_mut();
        let (animating, dt) = self.clock.advance_core(core, &mut app, now, false);
        StepInfo {
            runtime_animating: animating,
            animating,
            dt,
            update_ms: 0.0,
            presents_at: None,
        }
    }

    fn on_missed(&mut self, _missed: Missed, _stepped: bool) {
        self.last_presented = None;
        if let Some(fid) = self.encoded_frame_id.take() {
            let was_pose = self.pose_plan.take().is_some();
            self.armed_gpu = false;
            self.retired_frames += 1;
            if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut() {
                if was_pose {
                    bridge.note_pose_submit_failed(fid, PoseRejectReason::SubmitFailed);
                } else {
                    let _ = bridge.mark_discarded(fid);
                    bridge.retire_gpu_frame(fid);
                }
            }
        }
    }

    fn prepare_render(
        &mut self,
        _drawable: u32,
        _info: &mut StepInfo,
    ) -> RenderPrep<(Option<FrameId>, bool)> {
        if self.draw == WebDrawKind::Cpu {
            return RenderPrep::Ready((None, false));
        }
        if let Some(plan) = self.pose_plan.take() {
            if self.armed_gpu {
                self.encoded_frame_id = Some(plan.encoded_frame_id);
                return RenderPrep::Ready((Some(plan.encoded_frame_id), true));
            }
            self.retired_frames += 1;
            if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut() {
                bridge.note_pose_submit_failed(
                    plan.encoded_frame_id,
                    PoseRejectReason::AtlasOrBindingChanged,
                );
            }
            self.rt.core_mut().reconcile_retired_pose_frame();
        }
        self.sync_meta();
        let _ = self.rt.core_mut().sync_retained_present_for_upload();
        let fid = self.rt.core().last_composited_present_frame_id();
        self.encoded_frame_id = fid;
        if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut()
            && bridge.wants_lazy_pose_arm()
            && !bridge.already_attempted_arm_for_current_rev()
            && let Some(frame) = bridge.latest_frame()
            && let Ok((armed, _plan)) = bridge.plan_arm_single_layer(&frame, [320, 240], 1, 1)
        {
            bridge.mark_arm_attempted_for_current_rev();
            let _ = bridge.commit_armed_pose(armed);
            self.armed_gpu = true;
        }
        RenderPrep::Ready((fid, false))
    }

    fn render(&mut self, _prepared: &mut (Option<FrameId>, bool), _info: &StepInfo) -> bool {
        false
    }

    fn submit_and_present(
        &mut self,
        prepared: (Option<FrameId>, bool),
        _info: &StepInfo,
    ) -> Instant {
        let (fid, pose_only) = prepared;
        if self.draw == WebDrawKind::Cpu {
            self.cpu_draws += 1;
            return self.now();
        }
        if self.device_lost_mid_submit {
            self.device_lost_mid_submit = false;
            self.armed_gpu = false;
            self.retired_frames += 1;
            self.encoded_frame_id = None;
            if let Some(fid) = fid
                && let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut()
            {
                if pose_only {
                    bridge.note_pose_submit_failed(fid, PoseRejectReason::SurfaceOrDeviceLost);
                } else {
                    let _ = bridge.mark_discarded(fid);
                    bridge.retire_gpu_frame(fid);
                }
            }
            return self.now();
        }
        if pose_only {
            self.pose_draws += 1;
            if let Some(fid) = fid
                && let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut()
            {
                bridge.note_pose_submit_succeeded(fid);
            }
        } else {
            self.full_draws += 1;
        }
        self.encoded_frame_id = fid;
        self.now()
    }

    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
        (Some(&mut self.clock), self.rt.core_mut())
    }

    fn settle(&mut self, _submitted: Instant, info: &StepInfo) {
        if let Some(fid) = self.encoded_frame_id.take()
            && let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut()
        {
            bridge.retire_gpu_frame(fid);
        }
        let pose_only = self.decision == WebFrameDecision::PoseOnly;
        if self.draw == WebDrawKind::Gpu {
            let rt = self.rt.core();
            if should_record_presented_with_pose(
                true,
                info.animating,
                rt.stale(),
                rt.host.window_frame.is_some(),
                pose_only,
                rt.has_busy_retained_layers(),
            ) {
                crate::window::Presented::record_core(
                    &mut self.last_presented,
                    rt,
                    &self.config,
                    false,
                );
            } else {
                self.last_presented = None;
            }
        } else {
            self.last_presented = None;
        }
    }
}

#[test]
fn mock_web_pose_host_arms_on_wheel_runs_zero_rebuild_pose_only_and_recovers_from_loss() {
    let mut host = MockWebPoseHost::new();

    // 1. Initial full frame builds the retained scroll layer (lazy arm stays idle before any wheel).
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.full_draws, 1);
    assert_eq!(host.pose_draws, 0);
    assert!(!host.armed_gpu);
    assert!(host.rt.core().has_active_retained_layers());
    // Moving the pointer over an idle retained view with no hover change preserves QuietTimer -> Unchanged.
    host.rt.pointer_move(100.0, 100.0);
    host.frame_touch.mark_full();
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);

    // 2. First wheel requests lazy arm and arms GPU pose on that commit frame.
    host.wheel(-24.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(
        host.armed_gpu,
        "first wheel commit must lazily arm GPU pose"
    );

    // 3. Subsequent wheel frames run PoseOnly with 0 view rebuilds!
    let views_before = host.rt.state.views.get();
    for _ in 0..5 {
        host.wheel(-16.0);
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
    }
    assert_eq!(
        host.pose_draws, 5,
        "all 5 subsequent wheel frames must hit PoseOnly"
    );
    assert_eq!(
        host.rt.state.views.get(),
        views_before,
        "PoseOnly must trigger 0 view rebuilds"
    );
    assert!(
        host.last_presented.is_none(),
        "PoseOnly must never leave stale last_presented"
    );

    // 4. Mid-submit GPU loss retires the pending pose frame cleanly without sticking in PosePending.
    host.wheel(-16.0);
    host.device_lost_mid_submit = true;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.retired_frames, 1);
    assert!(!host.armed_gpu);

    // 5. Fallback to CPU canvas draws normally via InlinePresenter without GPU pose.
    host.simulate_device_loss_to_cpu();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.cpu_draws, 1);
    host.wheel(-12.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.cpu_draws, 2);
    assert_eq!(
        host.pose_draws, 5,
        "CPU fallback must never run GPU PoseOnly"
    );

    // 6. GPU recovery + reconfigure re-establishes authoritative snapshot and re-arms on wheel.
    host.simulate_gpu_restore();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    host.wheel(-16.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(host.armed_gpu, "recovered GPU must re-arm on wheel");
    let views_after_restore = host.rt.state.views.get();
    host.wheel(-16.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.pose_draws, 6);
    assert_eq!(host.rt.state.views.get(), views_after_restore);

    // 7. Surface reconfigure invalidates armed pose and forces Full cleanly.
    host.simulate_reconfigure();
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(!host.armed_gpu);
}

#[test]
fn focused_window_without_active_caret_and_sustained_scroll_over_hand_hold_keep_pose_only() {
    let mut host = MockWebPoseHost::new();
    // Real browser and desktop windows are focused (`window_focused == Some(true)`): without an
    // active pulsing or due caret, `caret_blink_eligible()` must NOT block `PoseOnly`!
    host.rt.window_focus(true);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    host.rt.pointer_move(100.0, 100.0);

    // First wheel arms GPU pose and schedules `scroll_hold_wake` at `now + HAND_HOLD (0.1 s)`.
    host.wheel(-24.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(
        host.armed_gpu,
        "focused window must arm GPU pose on first wheel"
    );

    // Sustained wheel burst across >120 ms (> HAND_HOLD = 100 ms) must keep hitting PoseOnly
    // without spurious `UnrelatedDirtyOrCommit` rejections while still sliding `scroll_hold_wake`.
    let views_before = host.rt.state.views.get();
    for _ in 0..8 {
        std::thread::sleep(std::time::Duration::from_millis(20));
        host.wheel(-16.0);
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
    }
    assert_eq!(
        host.pose_draws, 8,
        "focused window sustained burst >100 ms must stay on PoseOnly"
    );
    assert_eq!(
        host.rt.state.views.get(),
        views_before,
        "0 view rebuilds during sustained PoseOnly"
    );
    assert!(
        host.rt.core().wake_deadline().is_some(),
        "trailing hover-resolve scroll_hold_wake must stay armed after PoseOnly burst"
    );
}

#[test]
fn touch_scroll_pan_and_fling_hit_pose_only_while_non_pan_and_overscroll_fail_closed() {
    let mut host = MockWebPoseHost::new_pressable_deterministic();
    host.rt.window_focus(true);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(!host.armed_gpu);

    // 1. TouchPhase::Started lands on a pressable row (delayed touch press -> no immediate visual delta) and stays Full.
    host.touch(1, crate::TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(host.frame_touch, WebFrameTouch::Full);
    assert!(!host.rt.core().touch_pan_active_for(1));
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!((host.decision, host.pose_draws), (WebFrameDecision::Full, 0));

    // 2. First Moved crossing TOUCH_SLOP enters Mode::Pan, cancels the held row press, requests
    // lazy pose arming, and runs one Full frame to clear press highlight and arm GPU pose.
    host.touch(1, crate::TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(host.frame_touch, WebFrameTouch::Full);
    assert!(host.rt.core().touch_pan_active_for(1));
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(
        host.armed_gpu,
        "first touch-pan commit must lazily arm GPU pose"
    );
    assert_eq!(host.pose_draws, 0);

    // 3. Subsequent active pan moves mark ScrollOnly and hit zero-rebuild PoseOnly!
    let views_before_pan = host.rt.state.views.get();
    for step in 1..=5u32 {
        let y = 180.0 - step as f32 * 20.0;
        let t = 0.01 + f64::from(step) * 0.01;
        host.touch(1, crate::TouchPhase::Moved, 100.0, y, t);
        assert_eq!(host.frame_touch, WebFrameTouch::ScrollOnly);
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
    }
    assert_eq!(
        host.pose_draws, 5,
        "all 5 active touch-pan moves must hit PoseOnly"
    );
    assert_eq!(
        host.rt.state.views.get(),
        views_before_pan,
        "touch-pan PoseOnly must trigger 0 view rebuilds"
    );
    assert!((host.scroll_offset_y() - 120.0).abs() < 1e-3);
    assert_eq!(
        host.rt.state.taps.get(),
        0,
        "touch pan must cancel row press"
    );

    // 4. TouchPhase::Ended with upward fling velocity stays Full, then re-arms GPU pose on the
    // post-lift frame so subsequent Untouched coast frames hit PoseOnly with 0 view rebuilds!
    host.touch(1, crate::TouchPhase::Ended, 100.0, 80.0, 0.065);
    assert_eq!(host.frame_touch, WebFrameTouch::Full);
    host.advance_ms(16);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(
        host.armed_gpu,
        "post-lift Full frame must re-arm GPU pose for touch coast"
    );
    assert!(host.rt.core().touch_coast_animating());

    let views_before_coast = host.rt.state.views.get();
    let mut prev_y = host.scroll_offset_y();
    for _ in 0..4 {
        host.advance_ms(16);
        assert!(host.frame_touch.is_untouched());
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        let next_y = host.scroll_offset_y();
        assert!(
            next_y > prev_y + 1.0,
            "PoseOnly touch coast must advance ScrollState offset: {prev_y} -> {next_y}"
        );
        prev_y = next_y;
    }
    assert_eq!(
        host.pose_draws, 9,
        "5 pan + 4 coast frames must hit PoseOnly"
    );
    assert_eq!(
        host.rt.state.views.get(),
        views_before_coast,
        "touch-coast PoseOnly must trigger 0 view rebuilds"
    );

    // 5. TouchPhase::Started (tap-to-catch) and TouchPhase::Cancelled fail closed strictly to Full.
    host.touch(2, crate::TouchPhase::Started, 100.0, 120.0, 0.20);
    assert_eq!(host.frame_touch, WebFrameTouch::Full);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.pose_draws, 9);

    host.touch(2, crate::TouchPhase::Cancelled, 100.0, 120.0, 0.21);
    assert_eq!(host.frame_touch, WebFrameTouch::Full);
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!((host.decision, host.pose_draws), (WebFrameDecision::Full, 9));

    // 6. Rubber-band overscroll past y = 0.0 fails closed cleanly to Full.
    let mut over = MockWebPoseHost::new();
    assert_eq!(host_step::run(&mut over), Outcome::Presented);
    over.rt.pointer_move(100.0, 100.0);
    over.wheel(-20.0);
    assert_eq!(host_step::run(&mut over), Outcome::Presented);
    assert!(over.armed_gpu);

    over.touch(3, crate::TouchPhase::Started, 100.0, 50.0, 0.00);
    assert_eq!(host_step::run(&mut over), Outcome::Unchanged);
    over.touch(3, crate::TouchPhase::Moved, 100.0, 65.0, 0.01);
    assert_eq!(host_step::run(&mut over), Outcome::Presented);
    let pose_before_over = over.pose_draws;
    over.touch(3, crate::TouchPhase::Moved, 100.0, 110.0, 0.02);
    assert_eq!(host_step::run(&mut over), Outcome::Presented);
    assert!(
        over.scroll_offset_y() < 0.0,
        "dragging past top edge must enter rubber-band overscroll: {}",
        over.scroll_offset_y()
    );
    assert_eq!(
        over.pose_draws, pose_before_over,
        "rubber-band overscroll must fail closed to Full"
    );
}

#[test]
fn touch_coast_with_ready_presenter_fails_closed_instead_of_freezing_fling() {
    let mut host = MockWebPoseHost::new_pressable_deterministic();
    host.rt.window_focus(true);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);

    host.touch(1, crate::TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    host.touch(1, crate::TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    host.touch(1, crate::TouchPhase::Moved, 100.0, 140.0, 0.02);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    host.touch(1, crate::TouchPhase::Ended, 100.0, 140.0, 0.025);
    host.advance_ms(16);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(host.armed_gpu);
    assert!(host.rt.core().touch_coast_animating());

    // Simulate an independent presenter pending frame alongside active touch coasting:
    // gate and step must fail closed to Full so touch momentum keeps advancing instead of freezing!
    host.rt
        .core_mut()
        .paint
        .present
        .as_deref_mut()
        .expect("present bridge")
        .set_pending_pose_wheel(true);
    assert_eq!(
        host.rt.core().can_pose_only_frame_with_touch_coast(),
        Err(PoseRejectReason::UnrelatedDirtyOrCommit)
    );
    let pose_before = host.pose_draws;
    let y_before = host.scroll_offset_y();
    host.advance_ms(16);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(
        host.pose_draws, pose_before,
        "ready presenter alongside active touch coast must fail closed to Full"
    );
    assert!(
        host.scroll_offset_y() > y_before + 1.0,
        "Full fallback must keep advancing touch fling: {} -> {}",
        y_before,
        host.scroll_offset_y()
    );
}

#[test]
fn retained_layer_containing_web_image_is_excluded_and_never_arms_pose_only() {
    let mut host = MockWebPoseHost::with_state(RetainedMockState {
        with_web_image: true,
        ..RetainedMockState::default()
    });
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(!host.rt.core().has_active_retained_layers(), "El::web_image must fail closed");
    host.rt.pointer_move(100.0, 100.0);
    host.wheel(-24.0);
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert!(!host.armed_gpu, "El::web_image scrollport must never arm GPU pose");
    assert_eq!(host.pose_draws, 0);
}
