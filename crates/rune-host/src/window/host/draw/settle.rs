//! Post-submit native window frame settlement and gated fast-path observation delivery.

use super::*;

/// Whether a presented or settled window frame is eligible to record or promote a resting
/// [`Presented`] snapshot.
///
/// Excludes hidden windows, in-flight async GPU pipeline builds, active frame-trace captures,
/// unconfigured swap chains (`surface_swap == 0`), and 16-byte GPU pose-only frames
/// (`no_pose_plan == false`, where `rt.instances` remains intentionally un-spliced at the armed
/// base scroll offset).
#[inline]
#[doc(hidden)] pub const fn window_frame_rests(
    hidden: bool,
    async_pending: bool,
    trace_frames: bool,
    surface_swap: u64,
    no_pose_plan: bool,
) -> bool {
    !hidden && !async_pending && !trace_frames && surface_swap != 0 && no_pose_plan
}

/// Animation sources representing pure ambient motion that must not starve visible idle rest.
const AMBIENT_REST_SOURCES: u16 =
    crate::runtime::AnimSource::LOOP | crate::runtime::AnimSource::ICON_ANIM;

/// Whether a visible settled frame is strictly ambient-only (a paced loop or animated icon with no
/// commit, input, scroll, or active non-ambient animation) so it emits [`RestEvent::AmbientDrew`]
/// instead of resetting the [`crate::window::Rest`] idle deadline.
///
/// While [`crate::window::Rest::Idle`], also accepts the single `PaintKeep` / `IdlePaintSkip`
/// repaint when `loop_step` declined after `give_back(false)` invalidated `PaintKeep` or evicted
/// an animated-icon atlas slot, preventing a `REST_AFTER` thrash loop.
#[inline]
#[doc(hidden)]
pub const fn ambient_draw_keeps_rest(
    frame_decision: crate::window::surface::FrameDecision,
    exec_path: crate::frame::stage::FrameExecPath,
    rest: crate::window::Rest,
    anim_sources: u16,
    has_paced_ambient: bool,
) -> bool {
    use crate::frame::stage::FrameExecPath as P;
    use crate::window::surface::FrameDecision as D;
    if !matches!(frame_decision, D::LoopOnly) {
        return false;
    }
    let path_ok = matches!(exec_path, P::LoopOnly)
        || (matches!(rest, crate::window::Rest::Idle)
            && matches!(exec_path, P::PaintKeep | P::IdlePaintSkip));
    path_ok
        && (anim_sources & !AMBIENT_REST_SOURCES) == 0
        && ((anim_sources & AMBIENT_REST_SOURCES) != 0 || has_paced_ambient)
}

/// Resolves `(exec_path, paint_passes)` for a stepped window frame (drawn or unchanged).
#[inline]
#[doc(hidden)] pub fn resolve_stepped_exec_telemetry(pose_only: bool, is_pose_arm: bool, ran_loop_step: bool, rt: &RuntimeCore) -> (crate::frame::stage::FrameExecPath, u8) {
    use crate::frame::stage::FrameExecPath as P;
    let exec = if pose_only { P::PoseOnly } else if is_pose_arm { P::PoseArm } else if ran_loop_step { P::LoopOnly } else { rt.last_frame_exec_path() };
    (exec, if pose_only || ran_loop_step { 0 } else { rt.last_frame_paint_passes() })
}

/// Evaluates `(idle, keep_active)` for post-present (`settle_window_frame`) and unchanged
/// quiet-frame (`handle_unchanged`) settlement so both paths share identical live, dirty,
/// pending-input, async-fallback, host-window, paint-clock, timer, wheel-gesture, and
/// frame-trace checks.
#[inline]
#[doc(hidden)] pub fn evaluate_window_keep_active(
    rt: &RuntimeCore,
    animating: bool,
    window_moving: bool,
    next_tick: Option<Instant>,
    gesture_active: bool,
    trace_frames: bool,
) -> (bool, bool) {
    let moving = animating || window_moving || rt.retained_present_animating();
    let idle = Presented::runtime_idle(rt, moving, next_tick);
    (idle, !idle || gesture_active || trace_frames)
}

/// Snapshots cumulative per-window remount and (when `renderer` is `Some`) GPU upload fast-path
/// counters into a borrowed [`crate::FrameFastPaths`] and delivers it strictly when a gated
/// `FrameObservation` consumer is enabled for this `Drawn` attempt, immediately before the
/// corresponding `FrameObservation::Encoded` report can trigger an armed freeze.
#[cfg_attr(
    not(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
#[inline]
#[doc(hidden)] pub fn emit_fast_paths_if_observed(
    reports: &crate::frame::encoded::FrameReports,
    encoded: Option<Instant>,
    rt: &RuntimeCore,
    renderer: Option<&crate::render::Renderer>,
) {
    emit_fast_paths_full_if_observed(reports, encoded, rt, renderer, None, None);
}

#[inline]
#[doc(hidden)] pub fn emit_fast_paths_full_if_observed(
    reports: &crate::frame::encoded::FrameReports,
    encoded: Option<Instant>,
    rt: &RuntimeCore,
    renderer: Option<&crate::render::Renderer>,
    damage: Option<crate::DamageFastPathSnapshot>,
    pacing: Option<crate::frame::stage::PacingFastPathSnapshot>,
) {
    if encoded.is_none() {
        return;
    }
    let Some((gate_epoch, seq)) = reports.obs_fast_path_target() else {
        return;
    };
    let snapshot = crate::FrameFastPaths::new(
        gate_epoch,
        seq,
        rt.fast_path_remount_snapshot(),
        renderer.map(crate::render::Renderer::fast_path_upload_snapshot),
    )
    .with_damage(damage)
    .with_paint_keep(Some(rt.fast_path_paint_keep_snapshot()))
    .with_pose(Some(rt.fast_path_pose_snapshot()))
    .with_pacing(pacing)
    .with_spatial(renderer.map(|r| r.fast_path_spatial_snapshot(rt.spatial_nodes().len())));
    reports.deliver_fast_paths(&snapshot);
}

impl WindowFrame<'_> {
    #[doc(hidden)] pub fn settle_window_frame(&mut self, submitted: Instant, info: &StepInfo) {
        if self.host.poll_gpu_loss() {
            gpu_telemetry::on_gpu_submit_aborted(self.host);
            return;
        }
        let now = self.state.now.unwrap_or(submitted);
        if self.host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost()) {
            self.state.frame_scope.end();
            gpu_telemetry::on_gpu_submit_aborted(self.host);
            #[cfg(target_os = "windows")]
            self.host
                .on_resize_sync_event(crate::window::win32::resize_sync::Event::DeviceLost);
            if let Some(fid) = self.state.encoded_present_frame_id.take() {
                self.host.retire_failed_retained_frame(
                    fid,
                    self.state.frame_decision == crate::window::surface::FrameDecision::PoseOnly,
                    crate::present::PoseRejectReason::SurfaceOrDeviceLost,
                );
            }
            self.host.reset_frame_presented();
            self.host.note_retained_present_device_lost();
            self.host.cancel_window_after_presented();
            let outcome = if let Some(l) = self.host.win.as_mut() {
                #[cfg(target_os = "windows")]
                l.native.slot.reset();
                #[cfg(target_os = "macos")]
                {
                    l.native.slot_wake.detach_surface(l.surface.as_ref());
                    l.native.materials.reset_tx_flush();
                }
                l.stop_pacing();
                self.host.meter.set_pacing(l.pacing_state(false));
                apply_lost_present_core(
                    &mut l.surface_retries,
                    crate::render::Gpu::env_fallback_policy(),
                    crate::gpu::fallback::software_fallback_available(),
                    &mut l.surface_ok,
                    &mut l.presented,
                    &mut l.backoff,
                    &mut self.host.frame_reports,
                    &mut self.host.idle,
                    now,
                )
            } else {
                self.host.idle = true;
                self.host.frame_reports.skipped(crate::FrameSkip::Surface);
                LostPresent::Retry
            };
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            if outcome == LostPresent::GiveUp {
                let _ = self.host.replace_lost_surface();
            }
            return;
        }
        crate::haptics::flush_live(self.host.app.rt_mut(), !self.state.hidden);
        self.host.meter.presented();
        if !self.state.hidden {
            self.host.note_desktop_frame_presented(now, submitted);
            crate::platform::ready_signal::note_ready(
                crate::platform::ready_signal::ReadySource::Presented,
            );
        }
        #[cfg(target_os = "windows")]
        if self.from_display_tick
            && let Some(l) = self.host.win.as_mut()
        {
            l.redraw_step(RedrawEvent::DrewOutsidePaint);
        }
        #[cfg(target_os = "macos")]
        let redraw_ev = crate::window::surface::redraw::macos_draw_redraw_event(self.host.in_paint(), self.host.ime_waits);
        #[cfg(target_os = "macos")]
        if let Some(l) = self.host.win.as_mut() {
            l.native.copy_src.note_presented(self.state.used_copy_src);
            l.native.metal_alpha.note_presented(self.state.used_metal_alpha);
            l.native.materials.note_frame_presented(self.state.transactional, self.resizing, self.host.ime_waits);
            l.redraw_step(redraw_ev);
            if let Some(pacing) = &mut l.native.pacing {
                pacing.presented(submitted);
            }
            l.note_frame_submitted(
                self.state.drawable,
                self.state.target,
                submitted.saturating_duration_since(self.state.report_started.unwrap_or(now)),
                self.state.hidden,
                self.state.live_resize,
                self.state.transactional,
            );
            // A display link that couldn't be made while the displays slept: they're back.
            if !self.state.hidden && l.native.pacing.is_none() && !self.host.pacing_waits {
                l.native.pacing = crate::platform::display_link::DisplayLink::retry(
                    &l.window,
                    self.host.frame_wake.clone(),
                )
                .map(|p| self.host.pacing_config.apply(p));
            }
        }
        self.state.frame_scope.end();
        gpu_telemetry::drain_display_link_gate_skips(self.host);
        #[cfg(target_os = "macos")]
        if let (Some(frame_seq), Some(drawable_seq)) =
            (self.host.frame_reports.next_seq(), self.state.drawable)
        {
            gpu_telemetry::record_macos_submitted_present(
                self.host,
                drawable_seq,
                frame_seq,
                info.presents_at,
            );
        }
        let is_pose_arm = gpu_telemetry::pending_whole_why(self.host) == Some("retained pose arm");
        gpu_telemetry::deliver_post_frame_telemetry(self.host, self.state.encoded);
        let cache = if self.state.ran_loop_step {
            crate::FrameCacheCounts::default()
        } else {
            self.host.app.rt().cache_counts()
        };
        self.host.frame_reports.set_cache_counts(cache);
        let (exec_path, paint_passes) = resolve_stepped_exec_telemetry(
            self.state.pose_plan.is_some(),
            is_pose_arm,
            self.state.ran_loop_step,
            self.host.app.rt(),
        );
        let pacing_code = self.current_pacing_code();
        self.host.frame_reports.set_exec_path(exec_path);
        self.host.frame_reports.set_pacing_code(pacing_code);
        self.host.frame_reports.set_paint_passes(paint_passes);
        let pacing_snap = gpu_telemetry::sync_and_snapshot_pacing(self.host, submitted);
        emit_fast_paths_full_if_observed(
            &self.host.frame_reports,
            self.state.encoded,
            self.host.app.rt(),
            self.host.gpu.as_ref().map(|(_, renderer)| renderer),
            self.host
                .gpu_telemetry
                .as_deref()
                .map(gpu_telemetry::WindowGpuTelemetry::damage_snapshot),
            pacing_snap,
        );
        let present_tx = self.host.retained_present_translation(self.state.encoded_present_frame_id);
        self.host.frame_reports.set_present_meta(self.state.encoded_present_frame_id, self.state.drawable, present_tx);
        let report_started = self.state.report_started.unwrap_or(now);
        let frame_seq = self.host.frame_reports.drawn_with_present(
            self.state.encoded,
            self.state.present_returned,
            info.presents_at,
            report_started,
            info.update_ms,
            self.state.urgent_admitted,
        );
        self.host.a11y_turn.note_drawn(frame_seq);
        if crate::render::residency_tracking_enabled()
            && let Some((_, renderer)) = &self.host.gpu
        {
            super::super::gpu_loss::publish_frame_gpu_snapshots_if_enabled(
                renderer,
                self.host.app.rt(),
                &self.host.native_handle,
            );
        }
        self.host.app.inspect_frame();
        let drawable = self.state.drawable;
        self.host.note_retained_frame_encoded_id(
            self.state.encoded_present_frame_id.take(),
            frame_seq,
            drawable,
            info.presents_at,
        );
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if !self.state.hidden
            && self.host.wayland
            && let Some(seq) = drawable
        {
            self.host.rearm_window_wayland_presentation(seq);
        }
        #[cfg(target_os = "macos")]
        let macos_hook = self.host.win.as_ref().is_some_and(|l| l.native.present.is_some());
        #[cfg(target_os = "macos")]
        if !self.state.hidden && macos_hook && let Some(seq) = drawable {
            self.host.after_presented.rearm_drawable(seq);
        }
        let after_ids = if self.state.hidden {
            crate::frame::after_presented::InlineU64s::new()
        } else {
            self.host.app.rt_mut().take_after_presented_inline()
        };
        if !after_ids.is_empty() {
            let wait = {
                #[cfg(all(
                    unix,
                    not(target_os = "macos"),
                    not(target_os = "ios"),
                    not(target_os = "android")
                ))]
                {
                    drawable.filter(|_| self.host.wayland).map_or(
                        crate::frame::after_presented::WaitKind::NextTurn { ready: false },
                        crate::frame::after_presented::WaitKind::WaylandPresentation,
                    )
                }
                #[cfg(target_os = "macos")]
                {
                    drawable.filter(|_| macos_hook).map_or(
                        crate::frame::after_presented::WaitKind::NextTurn { ready: false },
                        crate::frame::after_presented::WaitKind::Drawable,
                    )
                }
                #[cfg(target_os = "windows")]
                {
                    drawable.map_or(
                        crate::frame::after_presented::WaitKind::NextTurn { ready: false },
                        crate::frame::after_presented::WaitKind::Drawable,
                    )
                }
                #[cfg(not(any(
                    target_os = "macos",
                    target_os = "windows",
                    all(unix, not(target_os = "ios"), not(target_os = "android"))
                )))]
                {
                    crate::frame::after_presented::WaitKind::NextTurn { ready: false }
                }
            };
            self.host.record_window_presented_inline(after_ids, Some(wait));
        }
        if let (Some(frame_seq), Some(drawable_seq)) = (frame_seq, drawable) {
            #[cfg(target_os = "macos")]
            {
                let mut comps = self.host.after_presented.take_outcomes_scratch();
                self.host.frame_presented.push_and_drain_with(
                    drawable_seq,
                    frame_seq,
                    |seq, at| {
                        comps.push((seq, crate::frame::present_time::metal_drawable_outcome(at)));
                    },
                );
                self.host.apply_drawable_after_presented(&comps);
                self.host.after_presented.recycle_outcomes_scratch(comps);
            }
            #[cfg(target_os = "windows")]
            self.host
                .frame_presented
                .push_pending(drawable_seq, frame_seq);
            #[cfg(all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            ))]
            self.host
                .frame_presented
                .push_pending(drawable_seq, frame_seq);
            #[cfg(not(any(
                target_os = "macos",
                target_os = "windows",
                all(unix, not(target_os = "ios"), not(target_os = "android"))
            )))]
            let _ = (frame_seq, drawable_seq);
        }
        #[cfg(target_os = "macos")]
        if (self.host.after_presented.has_pending_drawable()
            || self.host.app.rt().has_pending_present_confirmations())
            && !self.host.frame_presented.has_pending()
        {
            self.host.drain_macos_after_presented_only();
        }
        #[cfg(target_os = "windows")]
        if self.host.frame_presented.has_pending()
            || self.host.after_presented.has_pending_drawable()
            || self.host.app.rt().has_pending_present_confirmations()
        {
            self.host.poll_dxgi_present();
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if self.host.frame_presented.has_pending()
            || self
                .host
                .after_presented
                .has_in_flight_wayland_presentation()
            || self.host.app.rt().has_pending_present_confirmations()
        {
            self.host.poll_wayland_present();
        }
        let trace_drawable = if cfg!(target_os = "macos") {
            drawable
        } else {
            None
        };
        if self
            .host
            .record_trace_frame(now, submitted, self.state.target, trace_drawable)
        {
            return;
        }
        let window_moving = self.host.window_motion_moving();
        let trace_frames = self.host.has_trace_frames();
        let record_moving = Presented::records_active_ticks(self.host.is_x11_window());
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        let next_tick = l.next_tick(now).filter(|_| !self.state.hidden);
        let async_pending = self
            .host
            .gpu
            .as_ref()
            .is_some_and(|(_, r)| r.async_pipelines_pending());
        let surface = quiet_app::presented_surface(l, self.state.corners);
        let rests = window_frame_rests(
            self.state.hidden,
            async_pending,
            trace_frames,
            surface.swap,
            self.state.pose_plan.is_none(),
        );
        #[cfg(feature = "native-surface")]
        let surfaces_advanced = Presented::surface_revisions_advanced(
            self.host.app.rt(),
            &self.state.pre_prepare_surface_revs,
        );
        #[cfg(not(feature = "native-surface"))]
        let surfaces_advanced = false;
        let moving = info.animating || window_moving
            || self.host.app.rt().retained_present_animating() || surfaces_advanced;
        self.host.idle = Presented::settle_with_policy(
            &mut l.presented, self.host.app.rt(), &l.config, surface, moving, next_tick,
            rests && !surfaces_advanced, self.host.app.compositor_draws_own(), record_moving,
        );
        let gesture_active = self.gesture_keeps_pacing_active(submitted);
        if !self.state.hidden {
            let ambient = self.is_ambient_only_draw(
                info,
                exec_path,
                window_moving,
                surfaces_advanced,
                trace_frames,
                gesture_active,
            );
            #[cfg(target_os = "macos")]
            if !ambient {
                rest::note_active_frame_at(now);
            }
            let low = rest::low_memory();
            let event = if ambient {
                RestEvent::AmbientDrew { now, low }
            } else {
                RestEvent::Drew { now, low }
            };
            let effects = rest::step_with_delay(&mut self.host.rest, event, self.host.rest_after);
            debug_assert!(
                effects.is_empty(),
                "post-draw rest event must not emit effects"
            );
        }
        #[cfg(target_os = "macos")]
        {
            let scroll_active = scroll_promotes_drawables(self.host.app.rt(), self.host.app.rt().input_gesture_active() || gesture_active);
            let ext = window_moving || surfaces_advanced
                || (info.animating && !info.runtime_animating) || self.host.app.compositor_animating();
            let active = frame_promotes_drawables(self.host.app.rt(), self.host.idle, trace_frames, ext, next_tick);
            self.settle_drawable_count(active, scroll_active);
        }
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        if !self.state.hidden && (!self.host.idle || gesture_active || trace_frames) {
            self.schedule_non_idle_redraw(now, submitted);
            if let Some(l) = self.host.win.as_ref() {
                self.host.meter.set_pacing(l.pacing_state(true));
            }
        } else if self.state.hidden {
            l.stop_pacing();
            self.host.meter.set_pacing(l.pacing_state(false));
        } else {
            l.coast_pacing();
            self.host.meter.set_pacing(l.pacing_state(false));
            if let Some((_, renderer)) = self.host.gpu.as_mut() {
                renderer.core.trim_unused_surfaces();
            }
        }
        self.state
            .profile
            .flush(self.host, info.animating, next_tick);
        if !self.state.hidden && !self.state.live_resize {
            #[cfg(target_os = "macos")]
            let frame_time = self.state.frame_time.unwrap_or(now);
            #[cfg(not(target_os = "macos"))]
            let frame_time = self.state.target.unwrap_or(now);
            self.host.latch_post_frame_requests(frame_time);
        }
        self.host.apply_post_frame_cold_trim();
        #[cfg(target_os = "macos")]
        self.host.maybe_grant_metal_pose_lease(self.state.corners, self.state.transactional, self.state.live_resize);
    }

    fn is_ambient_only_draw(
        &self,
        info: &StepInfo,
        exec_path: crate::frame::stage::FrameExecPath,
        window_moving: bool,
        surfaces_advanced: bool,
        trace_frames: bool,
        gesture_active: bool,
    ) -> bool {
        if self.state.pose_plan.is_some()
            || self.resizing
            || self.state.live_resize
            || self.state.urgent_admitted
            || window_moving
            || self.host.window_motion_pending()
            || surfaces_advanced
            || trace_frames
            || gesture_active
            || (info.animating && !info.runtime_animating)
            || self.host.app.compositor_animating()
            || self.host.app_woken.is_pending()
            || self
                .host
                .win
                .as_ref()
                .is_none_or(|w| !w.loop_frame.is_untouched())
        {
            return false;
        }
        let rt = self.host.app.rt();
        let has_paced_ambient = rt.ambient.is_some() || rt.paint.icon_anim_wake().is_some();
        ambient_draw_keeps_rest(
            self.state.frame_decision,
            exec_path,
            self.host.rest,
            rt.anim_sources(),
            has_paced_ambient,
        ) && !rt.scene.store().running()
            && !rt.retained_present_animating()
            && !rt.scrolling()
            && !rt.has_active_scroll_coast()
            && !rt.wheel_gesture_active()
            && !rt.input_gesture_active()
            && !rt.any_button_down()
            && !rt.has_active_pointer_interaction()
            && !rt.touching()
            && !rt.has_pending_input()
            && !rt.keys_queued()
            && !rt.drag_ends_pending()
            && !rt.live_pending()
            && !rt.needs_commit()
            && !rt.stale()
            && !rt.paint.videos_active()
            && !rt.paint.shader_clocks_active()
            && !rt.text.async_fallbacks_ready()
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn settle_drawable_count(&mut self, active: bool, scroll_active: bool) {
        if self.state.hidden { return; }
        if self.host.frame_latency.is_some_and(|n| n <= 1) {
            let next = self.host.win.as_mut().and_then(|l| {
                l.native.launch_drawables.sync_target(1, l.config.desired_maximum_frame_latency)
            });
            if let Some(latency) = next { self.host.apply_frame_latency(latency); }
            return;
        }
        let next = self.host.win.as_mut().and_then(|l| l.native.launch_drawables.settle_frame(active, scroll_active));
        if let Some(latency) = next { self.host.apply_frame_latency(latency); }
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn settle_drawable_count_idle(&mut self) {
        if !self.state.hidden && let Some(l) = self.host.win.as_mut() {
            drop(l.native.launch_drawables.step(
                crate::window::surface::launch_drawables::DrawableCountEvent::SettledIdle,
            ));
        }
    }
}

/// True when an active input gesture (trackpad scroll or pointer drag), scroll coasting, or
/// unphased wheel scrolling should promote `DrawableCountPolicy` immediately to 3 drawables.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[inline]
#[doc(hidden)] pub fn scroll_promotes_drawables(rt: &RuntimeCore, gesture_active: bool) -> bool {
    gesture_active || rt.has_active_scroll_coast() || rt.scrolling()
}

/// True when a settled frame represents active motion for `DrawableCountPolicy`, excluding
/// background-only `AnimSource::VIRTUAL_FILL` overscan hydration from promoting `TwoWarm -> Three`.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[inline]
#[doc(hidden)] pub fn frame_promotes_drawables(
    rt: &RuntimeCore, idle: bool, trace_frames: bool, external_moving: bool, next_tick: Option<Instant>,
) -> bool {
    if trace_frames { return true; }
    if idle { return false; }
    if rt.anim_sources() == crate::runtime::AnimSource::VIRTUAL_FILL
        && !external_moving && !rt.retained_present_animating() && !scroll_promotes_drawables(rt, false)
    { return !Presented::runtime_idle(rt, false, next_tick); }
    true
}

/// Demote only on actual idle/unseen rest (`GiveBackUnused`/`GiveBackAll`), never on active memory warnings.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[inline]
#[doc(hidden)] pub const fn can_demote_on_rest(rest: crate::window::Rest, memory_warning: bool) -> bool {
    !memory_warning && matches!(rest, crate::window::Rest::Idle | crate::window::Rest::Rested)
}

#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum DemoteOp { ApplyLatency(u32), RetireNowIsIdle }

/// Resolves deferred `Demoting -> Two` after `Retire::retire_now`, immediately stepping
/// `GpuDrained` if `retire_now` drained synchronously so `Demoting` never stalls.
#[cfg(all(not(target_arch = "wasm32"), any(test, feature = "test-hooks", target_os = "macos")))]
#[doc(hidden)] pub fn finish_demote_step(
    policy: &mut crate::window::surface::launch_drawables::DrawableCountPolicy,
    demote_to: Option<u32>,
    mut needs_retire: bool,
    can_demote: bool,
    mut run: impl FnMut(DemoteOp) -> bool,
) {
    use crate::window::surface::launch_drawables::{
        DrawableCountEffect, DrawableCountEvent, DrawableCountPolicy,
    };
    if let Some(latency) = demote_to && !run(DemoteOp::ApplyLatency(latency)) {
        drop(policy.step(DrawableCountEvent::DemoteDeferred));
        needs_retire = true;
    }
    if needs_retire && run(DemoteOp::RetireNowIsIdle) && *policy == DrawableCountPolicy::Demoting {
        let retry = policy.step(DrawableCountEvent::GpuDrained { can_demote })
            .into_iter().next().map(|DrawableCountEffect::SetLatency(n)| n);
        if let Some(latency) = retry && !run(DemoteOp::ApplyLatency(latency)) {
            drop(policy.step(DrawableCountEvent::DemoteDeferred));
        }
    }
}

#[cfg(target_os = "macos")]
impl Host {
    /// Reconciles `desired_maximum_frame_latency` against the macOS steady target ceiling without
    /// calling `configure`, returning `Some(next)` only when the policy lowers the active latency.
    #[doc(hidden)] pub fn stage_display_frame_latency(&mut self) -> Option<u32> {
        if self.frame_latency.is_some() || !self.life.shown() { return None; }
        let l = self.win.as_mut()?;
        if !l.surface_ok || l.surface.is_none() || self.gpu.is_none() || l.minimized()
            || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk
            || l.config.width == 0 || l.config.height == 0
        {
            return None;
        }
        let target = crate::window::window_frame_latency_if_known(&l.window)?;
        let next = l.native.launch_drawables.sync_target(target, l.config.desired_maximum_frame_latency)?;
        l.config.desired_maximum_frame_latency = next;
        Some(next)
    }

    /// Applies `latency` (`1` = 2 drawables, `2` = 3 drawables): fast-path native Metal update
    /// (~2 µs, zero `Surface::configure` or swap-gen bump), falling back to `configure` on wgpu.
    fn try_apply_frame_latency(&mut self, latency: u32) -> bool {
        self.revoke_metal_pose_lease();
        let latency = latency.clamp(1, 2);
        let Some(l) = self.win.as_mut() else { return true };
        if !l.surface_ok || l.config.width == 0 || l.config.height == 0 {
            l.config.desired_maximum_frame_latency = latency;
            return true;
        }
        let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) else {
            l.config.desired_maximum_frame_latency = latency;
            return true;
        };
        if crate::gpu::native(&gpu.queue) {
            if crate::gpu::set_metal_surface_frame_latency(surface, latency) {
                l.config.desired_maximum_frame_latency = latency;
                return true;
            }
            return false;
        }
        l.config.desired_maximum_frame_latency = latency;
        if l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk {
            return true;
        }
        match configure(surface, gpu, &l.config) {
            Ok(()) => {
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                );
                l.bump_swap_generation();
                l.note_surface_configured();
                self.meter.configured();
                true
            }
            Err(error) => {
                let msg = format!("a window's surface refused its frame latency: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                false
            }
        }
    }

    #[doc(hidden)] pub fn apply_frame_latency(&mut self, latency: u32) {
        let _ = self.try_apply_frame_latency(latency);
    }

    #[doc(hidden)] pub fn sync_display_frame_latency(&mut self) {
        if let Some(next) = self.stage_display_frame_latency() { self.apply_frame_latency(next); }
    }

    fn finish_macos_demote(&mut self, demote_to: Option<u32>, needs_retire: bool, can_demote: bool) {
        let Some(mut policy) = self.win.as_ref().map(|l| l.native.launch_drawables) else { return };
        finish_demote_step(&mut policy, demote_to, needs_retire, can_demote, |op| match op {
            DemoteOp::ApplyLatency(latency) => {
                let applied = self.try_apply_frame_latency(latency);
                if applied && latency == 1 && self.rest == crate::window::Rest::Idle
                    && let Some(l) = self.win.as_mut()
                {
                    l.native.demote_expose.arm(crate::time::now());
                }
                applied
            }
            DemoteOp::RetireNowIsIdle => {
                if let Some((gpu, _)) = self.gpu.as_ref() {
                    self.retire.retire_now(gpu, crate::time::now());
                }
                self.retire.deadline().is_none()
            }
        });
        if let Some(l) = self.win.as_mut() { l.native.launch_drawables = policy; }
    }

    /// Demotes `Three -> Two` on actual `GiveBackUnused`/`GiveBackAll` rest once GPU completion
    /// drains, and shrinks `CAMetalLayer.drawableSize` to `1×1` on `GiveBackAll` except transient
    /// `Cover::System` transitions. Never demotes during active drawing on OS memory warnings.
    #[doc(hidden)] pub fn on_macos_drawable_rest(&mut self, all: bool) {
        self.on_macos_drawable_rest_from(all, self.rest);
    }
    pub(crate) fn on_macos_drawable_rest_from(&mut self, all: bool, prev: crate::window::Rest) {
        use crate::window::surface::hidden_drawable::should_shrink_macos_drawable_on_give_back as can_shrink;
        use crate::window::surface::launch_drawables::DrawableCountPolicy;
        if can_demote_on_rest(self.rest, false) {
            let wants_demote = self.win.as_ref().is_some_and(|l| l.native.launch_drawables.wants_idle_demote());
            let can_demote = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost() && crate::gpu::native(&gpu.queue));
            let gpu_drained = wants_demote && can_demote && self.retire.deadline().is_none()
                && self.gpu.as_ref().is_some_and(|(gpu, _)| {
                    matches!(
                        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll),
                        Ok(rune_gpu::PollStatus::QueueEmpty | rune_gpu::PollStatus::WaitSucceeded)
                    )
                });
            let (demote_to, pending) = {
                let Some(l) = self.win.as_mut() else { return };
                let next = l.native.launch_drawables.idle_rest(gpu_drained, can_demote);
                (next, l.native.launch_drawables == DrawableCountPolicy::Demoting)
            };
            self.finish_macos_demote(demote_to, pending, can_demote);
        }
        if all && can_shrink(self.life, self.is_minimized_now(), prev) {
            self.shrink_macos_unseen_drawable();
        }
    }

    /// Completes deferred hidden-drawable purge and `Three -> Two` demotion after `Retire::poll_due`.
    #[doc(hidden)] pub fn on_macos_drawable_retire_due(&mut self) {
        use crate::window::surface::launch_drawables::{DrawableCountEffect, DrawableCountEvent};
        if !can_demote_on_rest(self.rest, false) { return; }
        let can_demote = self.gpu.as_ref().is_some_and(|(gpu, _)| !gpu.is_lost() && crate::gpu::native(&gpu.queue));
        let demote_to = self.win.as_mut().and_then(|l| {
            l.native.launch_drawables.step(DrawableCountEvent::GpuDrained { can_demote })
                .into_iter().next().map(|DrawableCountEffect::SetLatency(n)| n)
        });
        self.finish_macos_demote(demote_to, false, can_demote);
    }

    /// Releases `CAMetalLayer` drawables when a shown macOS window is minimized or fully occluded.
    #[doc(hidden)] pub fn shrink_macos_unseen_drawable(&mut self) {
        self.revoke_metal_pose_lease();
        if !self.life.shown() { return; }
        let (launcher, covered) = (self.launcher(), self.life.covered());
        let Some(l) = self.win.as_mut() else { return };
        l.native.system_cover_shrink_at = None;
        let unseen = covered || l.minimized() || l.is_minimized_native() || (!l.native.prime.presumes() && l.natively_occluded());
        if !crate::window::surface::HiddenDrawable::should_shrink_unseen_window(
            launcher, l.surface_ok, (l.config.width, l.config.height), unseen,
        ) {
            return;
        }
        if l.shrink_hidden_drawable_internal(crate::window::surface::HiddenDrawableEvent::Unseen) {
            self.arm_macos_hidden_drawable_retire(crate::time::now());
        }
    }
}

/// Polls any in-flight non-blocking GPU subtree captures and requests a redraw once any complete.
#[doc(hidden)] pub fn poll_subtree_captures(host: &mut Host) -> bool {
    // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
    if (!cfg!(feature = "hot") && !crate::el::used::subtree_capture_used())
        || host.subtree_readbacks.is_empty()
    {
        return false;
    }
    let device = host.gpu.as_ref().map(|(g, _)| &g.device);
    let lost = host.gpu.as_ref().is_none_or(|(g, _)| g.is_lost());
    let completed = host.subtree_readbacks.poll(device, lost);
    let done = host.app.rt_mut().resolve_subtree_captures(completed);
    if done && let Some(w) = host.win.as_ref() {
        w.request_redraw();
    }
    done
}

/// Submits any pending `Tx::capture_subtree` requests against the live GPU device/renderer without
/// blocking the UI thread, waking the host via `WakeEvent::App` when readback completes.
#[doc(hidden)] pub fn submit_gpu_subtree_captures(host: &mut Host) {
    // `hot` reloads a separate cdylib with its own latch static (`hot/slot.rs`).
    if !cfg!(feature = "hot") && !crate::el::used::subtree_capture_used() {
        return;
    }
    let _ = poll_subtree_captures(host);
    if !host.app.rt().has_pending_subtree_captures() {
        return;
    }
    let Some((gpu, renderer)) = host.gpu.as_mut() else {
        return;
    };
    let handle = host.native_handle.clone();
    let resolved_now = crate::render::runtime_hooks::submit_gpu_subtree_captures(
        host.app.rt_mut(),
        &mut host.subtree_readbacks,
        gpu,
        renderer,
        move || handle.send(crate::window::WakeEvent::App),
    );
    if resolved_now && let Some(w) = host.win.as_ref() {
        w.request_redraw();
    }
}

/// Whether a rebinding DirectComposition swap chain's first frame finished on a live device and
/// may be committed over the window's previous content.
#[doc(hidden)] pub fn should_commit_rebind(
    polled: &Result<rune_gpu::PollStatus, rune_gpu::health::PollFailed>,
    lost: bool,
) -> bool {
    polled.is_ok() && !lost
}

/// Finalizes post-present status after submission, presentation, and any synchronous GPU wait.
/// Clears any owed Wayland recovery present on success (`note_presented`) or marks one owed on
/// loss (`note_lost`). A single healthy frame never resets `surface_retries` — earlier losses
/// decay only through `FORGIVE_LOSS` (1 per 5 minutes).
#[doc(hidden)] pub fn finalize_present_retries(
    lost: bool,
    surface_retries: &mut crate::window::surface::SurfaceRetries,
) -> bool {
    if lost {
        surface_retries.note_lost();
    } else {
        surface_retries.note_presented();
    }
    !lost
}
