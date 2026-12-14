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
pub(super) const fn window_frame_rests(
    hidden: bool,
    async_pending: bool,
    trace_frames: bool,
    surface_swap: u64,
    no_pose_plan: bool,
) -> bool {
    !hidden && !async_pending && !trace_frames && surface_swap != 0 && no_pose_plan
}

/// Evaluates `(idle, keep_active)` for post-present (`settle_window_frame`) and unchanged
/// quiet-frame (`handle_unchanged`) settlement so both paths share identical live, dirty,
/// pending-input, async-fallback, host-window, paint-clock, timer, wheel-gesture, and
/// frame-trace checks.
#[inline]
pub(super) fn evaluate_window_keep_active(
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
    not(any(test, target_os = "windows", target_os = "linux", target_os = "macos")),
    allow(dead_code)
)]
#[inline]
pub(crate) fn emit_fast_paths_if_observed(
    reports: &crate::frame::encoded::FrameReports,
    encoded: Option<Instant>,
    rt: &RuntimeCore,
    renderer: Option<&crate::render::Renderer>,
) {
    emit_fast_paths_full_if_observed(reports, encoded, rt, renderer, None, None);
}

#[inline]
pub(super) fn emit_fast_paths_full_if_observed(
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
    .with_pacing(pacing);
    reports.deliver_fast_paths(&snapshot);
}

impl WindowFrame<'_> {
    pub(super) fn settle_window_frame(&mut self, submitted: Instant, info: &StepInfo) {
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
                l.native.slot_wake.detach_surface(l.surface.as_ref());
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
        if let Some(l) = self.host.win.as_mut() {
            l.native.copy_src.note_presented(self.state.used_copy_src);
            l.native.metal_alpha.note_presented(self.state.used_metal_alpha);
            l.redraw_step(RedrawEvent::DrewOutsidePaint);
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
        let exec_path = if self.state.pose_plan.is_some() {
            crate::frame::stage::FrameExecPath::PoseOnly
        } else if is_pose_arm {
            crate::frame::stage::FrameExecPath::PoseArm
        } else if self.state.ran_loop_step {
            crate::frame::stage::FrameExecPath::LoopOnly
        } else {
            self.host.app.rt().last_frame_exec_path()
        };
        let paint_passes = if self.state.ran_loop_step || self.state.pose_plan.is_some() {
            0
        } else {
            self.host.app.rt().last_frame_paint_passes()
        };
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
        let after_ids = if self.state.hidden {
            Vec::new()
        } else {
            self.host.app.rt_mut().take_after_presented()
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
                    drawable
                        .filter(|_| {
                            self.host
                                .win
                                .as_ref()
                                .is_some_and(|l| l.native.present.is_some())
                        })
                        .map_or(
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
            self.host.record_window_presented(after_ids, Some(wait));
        }
        if let (Some(frame_seq), Some(drawable_seq)) = (frame_seq, drawable) {
            #[cfg(target_os = "macos")]
            {
                let mut comps = Vec::new();
                self.host.frame_presented.push_and_drain_with(
                    drawable_seq,
                    frame_seq,
                    |seq, at| {
                        comps.push((seq, crate::frame::present_time::metal_drawable_outcome(at)));
                    },
                );
                self.host.apply_drawable_after_presented(&comps);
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
        #[cfg(feature = "media")]
        let surfaces_advanced = Presented::surface_revisions_advanced(
            self.host.app.rt(),
            &self.state.pre_prepare_surface_revs,
        );
        #[cfg(not(feature = "media"))]
        let surfaces_advanced = false;
        self.host.idle = Presented::settle_with_policy(
            &mut l.presented,
            self.host.app.rt(),
            &l.config,
            surface,
            info.animating
                || window_moving
                || self.host.app.rt().retained_present_animating()
                || surfaces_advanced,
            next_tick,
            rests && !surfaces_advanced,
            self.host.app.compositor_draws_own(),
            record_moving,
        );
        if !self.state.hidden {
            #[cfg(target_os = "macos")]
            rest::note_active_frame_at(now);
            let _ = rest::step(
                &mut self.host.rest,
                RestEvent::Drew {
                    now,
                    low: rest::low_memory(),
                },
            );
        }
        #[cfg(target_os = "macos")]
        self.settle_launch_drawables(now);
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        let gesture_active = self.host.app.rt().wheel_gesture_active();
        #[cfg(not(target_os = "macos"))]
        let gesture_active = false;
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
    }
}

#[cfg(target_os = "macos")]
impl Host {
    /// Reconciles `desired_maximum_frame_latency` against the macOS target (`FRAME_LATENCY`, 3
    /// drawables across all refresh rates) without calling `configure`, returning `Some(next)`
    /// when the caller must configure the surface (unless an upcoming `resize_surface` already
    /// does). Skips hidden, shrunk (`1×1`), minimized, zero-sized, or unconfigured surfaces so
    /// hidden drawables are never expanded.
    pub(in crate::window) fn stage_display_frame_latency(&mut self) -> Option<u32> {
        if self.frame_latency.is_some() || !self.life.shown() {
            return None;
        }
        let l = self.win.as_mut()?;
        if !l.surface_ok
            || l.surface.is_none()
            || self.gpu.is_none()
            || l.minimized()
            || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk
            || l.config.width == 0
            || l.config.height == 0
        {
            return None;
        }
        let target = crate::window::window_frame_latency_if_known(&l.window)?;
        let next = l
            .native
            .launch_drawables
            .sync_target(target, l.config.desired_maximum_frame_latency)?;
        l.config.desired_maximum_frame_latency = next;
        Some(next)
    }

    pub(in crate::window) fn apply_frame_latency(&mut self, latency: u32) {
        let Some(l) = self.win.as_mut() else { return };
        l.config.desired_maximum_frame_latency = latency;
        if !l.surface_ok
            || l.native.hidden_drawable == crate::window::surface::HiddenDrawable::Shrunk
            || l.config.width == 0
            || l.config.height == 0
        {
            return;
        }
        let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) else {
            return;
        };
        match configure(surface, gpu, &l.config) {
            Ok(()) => {
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                );
                l.bump_swap_generation();
                l.note_surface_configured();
                self.meter.configured();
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
            }
        }
    }

    /// Reconciles `desired_maximum_frame_latency` for an auto-latency window against the macOS
    /// target (`FRAME_LATENCY`, 3 drawables across all display refresh rates, including 60 Hz).
    /// No-ops while hidden/shrunk/minimized/zero-sized, when an explicit `.frame_latency(...)` is
    /// set, while `LaunchDrawables` holds the launch cap, or when the latency is unchanged.
    pub(in crate::window) fn sync_display_frame_latency(&mut self) {
        if let Some(next) = self.stage_display_frame_latency() {
            self.apply_frame_latency(next);
        }
    }
}

/// Polls any in-flight non-blocking GPU subtree captures and requests a redraw once any complete.
pub(in crate::window) fn poll_subtree_captures(host: &mut Host) -> bool {
    if host.subtree_readbacks.is_empty() {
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
pub(in crate::window) fn submit_gpu_subtree_captures(host: &mut Host) {
    let _ = poll_subtree_captures(host);
    if !host.app.rt().has_pending_subtree_captures() {
        return;
    }
    let Some((gpu, renderer)) = host.gpu.as_mut() else {
        return;
    };
    let handle = host.native_handle.clone();
    let resolved_now = host.app.rt_mut().submit_gpu_subtree_captures(
        &mut host.subtree_readbacks,
        gpu,
        renderer,
        move || {
            handle.send(crate::window::WakeEvent::App);
        },
    );
    if resolved_now && let Some(w) = host.win.as_ref() {
        w.request_redraw();
    }
}

/// Per-frame memo of a synchronous `PollType::wait_indefinitely()` drain after submit/present so
/// sequential post-present gates poll the device at most once in the same frame.
#[derive(Default)]
pub(in crate::window::host) struct FrameIdleWait {
    polled_ok: Option<bool>,
}

impl FrameIdleWait {
    pub(in crate::window::host) fn wait_live(
        &mut self,
        poll: impl FnOnce() -> Result<wgpu::PollStatus, rune_gpu::health::PollFailed>,
        is_lost: impl FnOnce() -> bool,
    ) -> bool {
        let ok = *self
            .polled_ok
            .get_or_insert_with(|| should_commit_rebind(&poll(), false));
        ok && !is_lost()
    }
}

/// Whether a rebinding DirectComposition swap chain's first frame finished on a live device and
/// may be committed over the window's previous content.
pub(in crate::window::host) fn should_commit_rebind(
    polled: &Result<wgpu::PollStatus, rune_gpu::health::PollFailed>,
    lost: bool,
) -> bool {
    polled.is_ok() && !lost
}

/// Finalizes post-present status after submission, presentation, and any synchronous GPU wait.
/// Clears any owed Wayland recovery present on success (`note_presented`) or marks one owed on
/// loss (`note_lost`). A single healthy frame never resets `surface_retries` — earlier losses
/// decay only through `FORGIVE_LOSS` (1 per 5 minutes).
pub(in crate::window::host) fn finalize_present_retries(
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
