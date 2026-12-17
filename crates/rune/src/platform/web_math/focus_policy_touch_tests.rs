#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use super::*;
use crate::{Cx, El, Env, Runtime, col, el};

#[test]
fn deferred_touch_scroll_lift_coasts_via_pose_only_and_syncs_click_through() {
    use std::cell::Cell;
    use std::sync::Arc;
    use std::time::Duration;

    use crate::frame::clock::FrameClock;
    use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, RenderPrep, StepInfo};
    use crate::platform::web_math::click_through::ClickThroughSync;
    use crate::platform::web_math::handover_machine::web_wants_frame;
    use crate::platform::web_math::in_canvas::InCanvasManager;
    use crate::platform::web_math::present::{
        WebFrameDecision, WebFrameTouch, WebPoseGate, decide_web_frame_path,
        should_record_presented_with_pose,
    };
    use crate::platform::web_math::{WebDrawKind, web_frame_gate};
    use crate::present::{
        FrameId, PopulatedRange, PosePlan, PoseRejectReason, PresentBridge, RetainedLayerId,
        RetainedLayerSpec, ScrollConfig,
    };
    use crate::time::Instant;
    use crate::{Color, ScrollSpec, TouchPhase};

    #[derive(Default)]
    struct ListState {
        views: Cell<u32>,
        taps: Cell<u32>,
    }

    fn list_view(s: &ListState, _: &mut Cx<ListState>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = (0..40).map(|i| {
            el().key(format!("row-{i}"))
                .size(320.0, 28.0)
                .fill(Color { r: 0.15, g: 0.2, b: 0.35, a: 1.0 })
                .on_press(|st: &mut ListState| st.taps.set(st.taps.get() + 1))
        });
        let host = col()
            .key("scroll-host")
            .size(320.0, 240.0)
            .scroll(ScrollSpec::default())
            .children(rows);
        el().w_full().h_full().child(host.retained_layer(
            RetainedLayerSpec::new(RetainedLayerId(1)).with_scroll(ScrollConfig::vertical(
                PopulatedRange::vertical(0.0, 1120.0 - 240.0),
                0.0,
            )),
        ))
    }

    struct DeferredHost {
        rt: Runtime<ListState>,
        clock: FrameClock,
        fake_now: Instant,
        frame_touch: WebFrameTouch,
        decision: WebFrameDecision,
        pose_plan: Option<PosePlan>,
        encoded_frame_id: Option<FrameId>,
        last_presented: Option<crate::window::Presented>,
        config: rune_gpu::SurfaceConfiguration,
        armed_gpu: bool,
        pose_draws: u32,
        full_draws: u32,
        click_through: ClickThroughSync,
        in_canvas: InCanvasManager,
        capture_changes: Vec<bool>,
        sync_calls: u32,
        last_immediate: bool,
        last_scroll_only: bool,
        last_animating: bool,
        redraw_requested: bool,
    }

    impl DeferredHost {
        fn new() -> Self {
            let start = crate::time::now();
            let mut rt = Runtime::new(ListState::default(), list_view, (320.0, 240.0), Env::default());
            rt.set_system_reduced_motion(false);
            rt.wall_start = None;
            rt.set_srgb_blend(true);
            rt.window_focus(true);
            let clock = FrameClock::new(start);
            let fake_now = clock.last();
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
            let in_canvas = InCanvasManager::new(
                "main",
                (320.0, 240.0),
                1.0,
                true,
                Arc::new(|| {}),
                Arc::new(|| {}),
            );
            Self {
                rt,
                clock,
                fake_now,
                frame_touch: WebFrameTouch::Full,
                decision: WebFrameDecision::Full,
                pose_plan: None,
                encoded_frame_id: None,
                last_presented: None,
                config,
                armed_gpu: false,
                pose_draws: 0,
                full_draws: 0,
                click_through: ClickThroughSync::new(true),
                in_canvas,
                capture_changes: Vec::new(),
                sync_calls: 0,
                last_immediate: false,
                last_scroll_only: false,
                last_animating: false,
                redraw_requested: false,
            }
        }

        fn sync_meta(&mut self) {
            if let Some(bridge) = self.rt.core_mut().paint.present.as_deref_mut() {
                bridge.sync_surface_swap_gen(1);
            }
        }

        fn sync_click_through(&mut self) {
            self.sync_calls += 1;
            if let Some((capture, _)) = self.click_through.sync(self.rt.core(), &self.in_canvas) {
                self.capture_changes.push(capture);
            }
        }

        fn record_redraw(&mut self, info: &StepInfo) {
            let rt = self.rt.core();
            let wants = web_wants_frame(
                info.animating || rt.tooltip_fading(),
                rt.has_pending_input(),
                rt.live_pending(),
                false,
            );
            self.last_animating = info.animating;
            self.redraw_requested = wants
                || rt.retained_present_animating()
                || rt.has_pending_input()
                || !self.frame_touch.is_untouched();
        }

        fn scroll_y(&self) -> f64 {
            self.rt.scroll_offset_f64("scroll-host").unwrap().1
        }

        fn has_pending_pan(&self) -> bool {
            self.rt
                .core()
                .paint
                .present
                .as_deref()
                .is_some_and(PresentBridge::has_pending_pose_wheel)
        }

        fn step_frame(&mut self, dt_ms: u64) -> Outcome {
            self.redraw_requested = false;
            self.fake_now += Duration::from_millis(dt_ms);
            host_step::run(self)
        }

        fn touch(&mut self, id: u64, phase: TouchPhase, x: f32, y: f32, time: f64) {
            let was_touch_pan = matches!(phase, TouchPhase::Moved | TouchPhase::Ended)
                && self.rt.core().touch_pan_active_for(id);
            let pan_pose_before = matches!(phase, TouchPhase::Moved)
                .then(|| self.rt.core().touch_pan_pose(id))
                .flatten();
            let was_select_drag = self.rt.core().touch_in_select_drag();
            self.rt.touch(id, phase, x, y, time);
            let (immediate, touch_scroll_only) = if matches!(phase, TouchPhase::Ended) {
                let plan = plan_web_touch_end(self.rt.core(), was_touch_pan, true, was_select_drag);
                (
                    plan.immediate,
                    plan.scroll_only && self.rt.core_mut().prepare_deferred_touch_coast_for_pose(),
                )
            } else {
                let touch_select_active = self.rt.core().touch_in_menu() || self.rt.core().touch_in_select_drag();
                if should_skip_noop_web_touch_move(
                    matches!(phase, TouchPhase::Moved),
                    true,
                    pan_pose_before,
                    pan_pose_before.and_then(|_| self.rt.core().touch_pan_pose(id)),
                    was_select_drag,
                    touch_select_active,
                ) {
                    return;
                }
                (false, was_touch_pan && self.rt.core().touch_pan_active_for(id))
            };
            self.last_immediate = immediate;
            self.last_scroll_only = touch_scroll_only;
            if immediate {
                let _ = self.rt.frame(0.0);
                self.sync_click_through();
            } else if should_sync_click_through_on_deferred_touch(
                matches!(phase, TouchPhase::Ended | TouchPhase::Cancelled),
                touch_scroll_only,
            ) {
                self.sync_click_through();
            }
            if touch_scroll_only {
                self.frame_touch.mark_scroll();
            } else {
                self.frame_touch.mark_full();
            }
            self.redraw_requested = true;
        }
    }

    impl FrameHost for DeferredHost {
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
                draw: WebDrawKind::Gpu,
                touch,
                has_active_retained,
                runtime_allows_pose: runtime_pose.is_ok(),
                checking_gpu: false,
                compositor_draws_own: false,
                compositor_animating: false,
                srgb_matches: true,
                in_canvas_dirty: false,
            });
            let quiet_candidate = self.last_presented.is_some()
                && self.decision != WebFrameDecision::PoseOnly
                && !touch.is_scroll_only()
                && !has_busy_retained;
            web_frame_gate(false, WebDrawKind::Gpu, quiet_candidate)
        }

        fn step_quiet(&mut self) -> StepInfo {
            self.step_runtime()
        }

        fn is_unchanged(&mut self, info: &StepInfo) -> bool {
            self.decision != WebFrameDecision::PoseOnly
                && !self.rt.core().has_busy_retained_layers()
                && self.last_presented.as_ref().is_some_and(|p| {
                    p.unchanged_core(self.rt.core(), &self.config, info.animating, None)
                })
        }

        fn on_unchanged(&mut self, info: &StepInfo) {
            self.record_redraw(info);
        }

        fn acquire(&mut self) -> Acquire<u32> {
            Acquire::Ready(1)
        }

        fn step_runtime(&mut self) -> StepInfo {
            let now = self.fake_now;
            if self.decision == WebFrameDecision::PoseOnly {
                self.sync_meta();
                if self.armed_gpu {
                    let gap = now.saturating_duration_since(self.clock.last()).as_secs_f64();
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
            StepInfo { runtime_animating: animating, animating, dt, update_ms: 0.0, presents_at: None }
        }

        fn sync_after_step(&mut self, _info: &mut StepInfo) {
            if self.pose_plan.is_none() {
                self.sync_click_through();
            }
        }

        fn prepare_render(
            &mut self,
            _drawable: u32,
            _info: &mut StepInfo,
        ) -> RenderPrep<(Option<FrameId>, bool)> {
            if let Some(plan) = self.pose_plan.take() {
                self.encoded_frame_id = Some(plan.encoded_frame_id);
                return RenderPrep::Ready((Some(plan.encoded_frame_id), true));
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
            }
            self.armed_gpu = self
                .rt
                .core()
                .paint
                .present
                .as_deref()
                .is_some_and(|b| b.armed_pose_layer().is_some());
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
            self.fake_now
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
            self.record_redraw(info);
        }
    }

    // 1. Final pan delta + fling velocity arriving before the same rAF: deferred lift syncs
    // click-through immediately, advances BOTH the pending pan delta and initial coast on the next
    // `PoseOnly` frame (zero `Full` fallback, zero view rebuilds), keeps scheduling redraws (no
    // stall after consuming the final pan delta), and settles cleanly.
    let mut host = DeferredHost::new();
    assert_eq!(host.step_frame(0), Outcome::Presented);
    assert_eq!(host.capture_changes, vec![false]);

    host.touch(1, TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(host.capture_changes, vec![false, true]);
    assert_eq!(host.step_frame(0), Outcome::Unchanged);
    host.touch(1, TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(host.step_frame(0), Outcome::Presented);
    assert!(host.armed_gpu);

    let syncs_before_mid_pan = host.sync_calls;
    host.touch(1, TouchPhase::Moved, 100.0, 160.0, 0.02);
    assert_eq!(host.step_frame(0), Outcome::Presented);
    assert_eq!(host.decision, WebFrameDecision::PoseOnly);
    host.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.03);
    assert_eq!(host.step_frame(0), Outcome::Presented);
    assert_eq!(host.decision, WebFrameDecision::PoseOnly);

    // Stage a final pan delta without stepping a frame, then lift with fling velocity.
    host.touch(1, TouchPhase::Moved, 100.0, 120.0, 0.04);
    assert!(host.has_pending_pan());
    assert!((host.scroll_y() - 80.0).abs() < 1e-3);
    assert_eq!(host.sync_calls, syncs_before_mid_pan, "mid-pan ScrollOnly moves skip click-through scan");

    let views_before_lift = host.rt.state.views.get();
    let full_before_lift = host.full_draws;
    let pose_before_lift = host.pose_draws;
    host.touch(1, TouchPhase::Ended, 100.0, 120.0, 0.045);
    assert!(!host.last_immediate && host.last_scroll_only);
    assert_eq!(host.frame_touch, WebFrameTouch::ScrollOnly);
    assert!(host.rt.core().touch_coast_animating());
    assert_eq!(host.sync_calls, syncs_before_mid_pan + 1, "deferred release must sync click-through");
    assert_eq!(host.capture_changes, vec![false, true, false]);

    assert_eq!(host.step_frame(16), Outcome::Presented);
    assert_eq!(host.decision, WebFrameDecision::PoseOnly, "deferred lift must not fall back to Full");
    assert_eq!(host.full_draws, full_before_lift);
    assert_eq!(host.pose_draws, pose_before_lift + 1);
    assert!(host.scroll_y() > 90.0, "expected final pan (80) + coast step, got {}", host.scroll_y());
    assert!(host.last_animating && host.redraw_requested, "must keep scheduling rAF after final pan");
    assert_eq!(host.rt.state.views.get(), views_before_lift);

    let mut prev_y = host.scroll_y();
    for _ in 0..3 {
        assert!(host.frame_touch.is_untouched());
        assert_eq!(host.step_frame(16), Outcome::Presented);
        assert_eq!(host.decision, WebFrameDecision::PoseOnly);
        let next_y = host.scroll_y();
        assert!(next_y > prev_y + 1.0, "coast stalled: {prev_y} -> {next_y}");
        assert!(host.redraw_requested);
        prev_y = next_y;
    }
    assert_eq!(host.rt.state.views.get(), views_before_lift);
    assert_eq!(host.capture_changes, vec![false, true, false]);

    let mut settle_frames = 0u32;
    while host.redraw_requested && settle_frames < 400 {
        let _ = host.step_frame(16);
        settle_frames += 1;
    }
    assert!(settle_frames < 400, "deferred fling must settle without spinning");
    assert!(!host.redraw_requested && !host.rt.core().touch_coast_animating());
    assert_eq!(host.rt.state.taps.get(), 0);

    // 2. Deferred fling lift with NO pending final pan delta also enters `PoseOnly` immediately.
    let mut no_pending = DeferredHost::new();
    assert_eq!(no_pending.step_frame(0), Outcome::Presented);
    no_pending.touch(1, TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(no_pending.step_frame(0), Outcome::Unchanged);
    no_pending.touch(1, TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(no_pending.step_frame(0), Outcome::Presented);
    no_pending.touch(1, TouchPhase::Moved, 100.0, 160.0, 0.02);
    assert_eq!(no_pending.step_frame(0), Outcome::Presented);
    no_pending.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.03);
    assert_eq!(no_pending.step_frame(0), Outcome::Presented);
    assert!(!no_pending.has_pending_pan());

    let full_before = no_pending.full_draws;
    no_pending.touch(1, TouchPhase::Ended, 100.0, 140.0, 0.035);
    assert!(!no_pending.last_immediate && no_pending.last_scroll_only);
    assert!(no_pending.rt.core().touch_coast_animating());
    assert_eq!(no_pending.step_frame(16), Outcome::Presented);
    assert_eq!(no_pending.decision, WebFrameDecision::PoseOnly);
    assert_eq!(no_pending.full_draws, full_before);
    assert!(no_pending.scroll_y() > 70.0 && no_pending.redraw_requested);

    // 3. Zero-momentum lift with no pending pan delta (pure settle) finishes cleanly without spinning.
    let mut settle = DeferredHost::new();
    assert_eq!(settle.step_frame(0), Outcome::Presented);
    settle.touch(1, TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(settle.step_frame(0), Outcome::Unchanged);
    settle.touch(1, TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(settle.step_frame(0), Outcome::Presented);
    settle.touch(1, TouchPhase::Moved, 100.0, 160.0, 0.02);
    assert_eq!(settle.step_frame(0), Outcome::Presented);
    assert!(!settle.has_pending_pan());

    settle.touch(1, TouchPhase::Ended, 100.0, 160.0, 0.25);
    assert!(!settle.last_immediate && !settle.last_scroll_only);
    assert_eq!(settle.frame_touch, WebFrameTouch::Full);
    assert!(!settle.rt.core().touch_coast_animating());
    assert_eq!(settle.capture_changes, vec![false, true, false]);
    let _ = settle.step_frame(16);
    assert!(!settle.last_animating && !settle.redraw_requested);
    assert!(!settle.rt.core().touch_coast_animating());

    // 4. Zero-momentum lift WITH a pending final pan delta settles cleanly on `Full` without spinning.
    let mut settle_pending = DeferredHost::new();
    assert_eq!(settle_pending.step_frame(0), Outcome::Presented);
    settle_pending.touch(1, TouchPhase::Started, 100.0, 200.0, 0.00);
    assert_eq!(settle_pending.step_frame(0), Outcome::Unchanged);
    settle_pending.touch(1, TouchPhase::Moved, 100.0, 180.0, 0.01);
    assert_eq!(settle_pending.step_frame(0), Outcome::Presented);
    settle_pending.touch(1, TouchPhase::Moved, 100.0, 160.0, 0.02);
    assert_eq!(settle_pending.step_frame(0), Outcome::Presented);
    settle_pending.touch(1, TouchPhase::Moved, 100.0, 140.0, 0.03);
    assert!(settle_pending.has_pending_pan());
    settle_pending.touch(1, TouchPhase::Ended, 100.0, 140.0, 0.25);
    assert!(!settle_pending.last_immediate && !settle_pending.last_scroll_only);
    assert_eq!(settle_pending.frame_touch, WebFrameTouch::Full);
    assert!(!settle_pending.rt.core().touch_coast_animating());
    assert_eq!(settle_pending.step_frame(16), Outcome::Presented);
    assert_eq!(settle_pending.decision, WebFrameDecision::Full);
    assert!((settle_pending.scroll_y() - 60.0).abs() < 1e-3);
    assert!(!settle_pending.last_animating && !settle_pending.redraw_requested);
}

#[test]
fn noop_off_axis_and_clamped_web_touch_pan_moves_skip_redraw() {
    use crate::platform::web_math::present::WebFrameTouch;
    use crate::{Color, OverscrollBehavior, ScrollSpec, TouchPhase};

    fn make_view<const RUBBER: bool>(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..40).map(|i| el().key(format!("r-{i}")).size(320.0, 28.0).fill(Color::BLACK));
        let ov = if RUBBER { OverscrollBehavior::Auto } else { OverscrollBehavior::None };
        col()
            .key("scroll-host")
            .size(320.0, 240.0)
            .scroll(ScrollSpec::default())
            .overscroll_behavior(ov)
            .children(rows)
    }

    let dispatch_move = |rt: &mut Runtime<()>, ft: &mut WebFrameTouch, x: f32, y: f32, t: f64| -> bool {
        let was_select_drag = rt.core().touch_in_select_drag();
        let before = rt.core().touch_pan_pose(1);
        rt.touch(1, TouchPhase::Moved, x, y, t);
        let touch_select_active = rt.core().touch_in_menu() || rt.core().touch_in_select_drag();
        if should_skip_noop_web_touch_move(
            true,
            true,
            before,
            before.and_then(|_| rt.core().touch_pan_pose(1)),
            was_select_drag,
            touch_select_active,
        ) {
            return false;
        }
        ft.mark_scroll();
        true
    };

    // 1. Sideways drag on a vertical-only list: once in Mode::Pan, pure-X moves skip redraw.
    let mut rt = Runtime::new((), make_view::<true>, (320.0, 240.0), Env::default());
    rt.frame(0.0);
    rt.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt.frame(0.0);
    // Cross slop sideways so Mode::Pan locks onto the vertical scroller.
    rt.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt.frame(0.0);
    assert!(rt.core().touch_pan_pose(1).is_some(), "expected active vertical pan after slop");
    for step in 1..=5 {
        let mut ft = WebFrameTouch::Untouched;
        let redraw = dispatch_move(&mut rt, &mut ft, 124.0 + step as f32 * 8.0, 120.0, 0.01 + step as f64 * 0.016);
        assert!(!redraw && ft == WebFrameTouch::Untouched, "sideways step {step} must skip redraw");
    }

    // 2. Diagonal/vertical move changes offset and requests a redraw.
    let mut ft = WebFrameTouch::Untouched;
    assert!(dispatch_move(&mut rt, &mut ft, 172.0, 100.0, 0.12));
    assert_eq!(ft, WebFrameTouch::ScrollOnly);
    assert!((rt.scroll_offset_f64("scroll-host").unwrap().1 - 20.0).abs() < 1e-3);

    // 3. Rubber-band move at top edge (`OverscrollBehavior::Auto`) changes offset and redraws.
    let mut rt_rb = Runtime::new((), make_view::<true>, (320.0, 240.0), Env::default());
    rt_rb.frame(0.0);
    rt_rb.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt_rb.frame(0.0);
    rt_rb.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt_rb.frame(0.0);
    let mut ft_rb = WebFrameTouch::Untouched;
    assert!(dispatch_move(&mut rt_rb, &mut ft_rb, 124.0, 145.0, 0.03));
    assert_eq!(ft_rb, WebFrameTouch::ScrollOnly);
    assert!(rt_rb.scroll_offset_f64("scroll-host").unwrap().1 < 0.0);
    // Lifting still plans a redraw (touch end is never skipped by `should_skip_noop_web_touch_move`).
    assert!(!should_skip_noop_web_touch_move(false, true, rt_rb.core().touch_pan_pose(1), rt_rb.core().touch_pan_pose(1), false, false));

    // 4. Clamped edge move with `OverscrollBehavior::None` skips redraw while rebasing AnchorShift
    //    so pulling back scrolls immediately on the next opposite-direction move.
    let mut rt_cl = Runtime::new((), make_view::<false>, (320.0, 240.0), Env::default());
    rt_cl.frame(0.0);
    rt_cl.touch(1, TouchPhase::Started, 100.0, 120.0, 0.00);
    rt_cl.frame(0.0);
    rt_cl.touch(1, TouchPhase::Moved, 124.0, 120.0, 0.01);
    rt_cl.frame(0.0);
    let mut ft_cl = WebFrameTouch::Untouched;
    assert!(!dispatch_move(&mut rt_cl, &mut ft_cl, 124.0, 180.0, 0.03));
    assert_eq!(ft_cl, WebFrameTouch::Untouched);
    assert_eq!(rt_cl.scroll_offset_f64("scroll-host").unwrap().1, 0.0);
    assert!(dispatch_move(&mut rt_cl, &mut ft_cl, 124.0, 160.0, 0.05));
    assert_eq!(ft_cl, WebFrameTouch::ScrollOnly);
    assert!((rt_cl.scroll_offset_f64("scroll-host").unwrap().1 - 20.0).abs() < 1e-3);

    // 5. `should_skip_noop_web_touch_move` returns false on any flag or field mismatch.
    let base = rt_cl.core().touch_pan_pose(1).expect("active pan pose");
    assert!(should_skip_noop_web_touch_move(true, true, Some(base), Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, None, Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), None, false, false));
    assert!(!should_skip_noop_web_touch_move(true, false, Some(base), Some(base), false, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(base), true, false));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(base), false, true));
    let mut changed = base;
    changed.offset_bits ^= 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.hover_dirty = !base.hover_dirty;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.needs_commit = !base.needs_commit;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.has_press = !base.has_press;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.keyboard_dismiss = !base.keyboard_dismiss;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scroll_active = !base.scroll_active;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.pending_pose = !base.pending_pose;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scene_mutation_gen += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.touch_seq += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.store_active_len += 1;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.horizontal = !base.horizontal;
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
    let mut changed = base;
    changed.scroll = rune_motion::NodeId(base.scroll.0.wrapping_add(1));
    assert!(!should_skip_noop_web_touch_move(true, true, Some(base), Some(changed), false, false));
}
