//! Platform hooks for CPU-rendered Windows frames.

use super::*;

impl CpuFrameBackend for Win32CpuFrame {
    fn gate(&mut self, host: &mut Host, state: &mut CpuFrameState) -> Gate {
        // The system threw away what the window showed (it was covered whole, then came back) and
        // asks for it again: the window is in sight, whatever the occlusion tracker said last, so
        // this frame is drawn and copied whole. Skipped, the system would count it painted, and the
        // window would show what's behind it until something changed.
        let owed = host
            .win
            .as_ref()
            .is_some_and(|w| crate::platform::win32::repaint_owed(&w.window));
        // Handing over: pending input or arrived async font fallbacks interrupt an in-flight GPU
        // hand-over frame so typing, scrolling and newly loaded glyphs never wait behind it. The
        // CPU draws them now and the GPU retries the updated scene once that work is drained;
        // otherwise, while waiting for the GPU frame, nothing new draws until it finishes (a
        // repaint the system asks for meanwhile gets the last frame).
        let mut copy_last_failed = false;
        let minimized = host.win.as_ref().is_some_and(Win::minimized);
        if let Some(w) = host.win.as_mut()
            && let SurfaceMode::HandingOver {
                cpu,
                done,
                paused,
                since,
                readback,
                ..
            } = &mut w.native.mode
        {
            let rt = host.app.rt();
            if crate::window::win32::handover::waiting::should_pause_handover(
                rt.has_pending_input(),
                rt.text.async_fallbacks_ready(),
                w.native.font_redraw_pending,
                done.is_some(),
            ) {
                if !*paused {
                    crate::marks::mark("gpu.window.paused");
                }
                (*done, *readback, *paused, *since) = (None, None, true, crate::time::now());
            } else if done.is_some() {
                match copy_last(cpu, &w.window, owed) {
                    PresentOutcome::Blitted => {
                        note_copy_last_rest_with_delay(
                            &mut host.rest,
                            host.life,
                            minimized,
                            host.native_handle.is_concealed(),
                            w.native.cloak.held(),
                            true,
                            crate::time::now(),
                            rest::low_memory(),
                            host.rest_after,
                        );
                        return Gate::Skip;
                    }
                    PresentOutcome::Empty => return Gate::Skip,
                    PresentOutcome::Failed => copy_last_failed = true,
                }
            }
        }
        if copy_last_failed {
            schedule_present_retry(host);
            return Gate::Skip;
        }
        let launcher = host.launcher();
        let Some(l) = host.win.as_ref() else {
            return Gate::Skip;
        };
        let hidden = launcher && !host.life.shown();
        // The frame both renderers draw to hand over draws in sight or not: covered, the window
        // would stay on the CPU until it showed again.
        let handing = matches!(l.native.mode, SurfaceMode::HandingOver { done: None, .. });
        // A covered window's owed frame (`CoveredDraw`) draws, settled.
        let cover_owed = !minimized && l.covered_draw.drawing();
        let covered = !owed
            && !handing
            && !cover_owed
            && ((!launcher && !host.life.uncovered()) || minimized);
        if covered {
            return state.skip_covered(host);
        }
        if cover_owed {
            host.app.rt_mut().settle_reveal();
            if let Some(w) = host.win.as_mut() {
                w.covered_draw = w.covered_draw.step(CoveredDrawEvent::Drawn);
            }
        }
        let Some(l) = host.win.as_mut() else {
            return Gate::Skip;
        };
        let now = crate::time::now();
        if !owed && !handing && !cover_owed && !state.resizing && l.backing_off(now) {
            return Gate::Skip;
        }
        if !owed
            && !handing
            && !cover_owed
            && !state.resizing
            && !hidden
            && let SurfaceMode::Cpu { cpu, .. } = &mut l.native.mode
            && cpu.pacing.step(Event::Redraw(now)) != Effect::Draw
        {
            return Gate::Skip;
        }
        l.timer_frame.drawn();
        let meter_paced = l.paced_for_stats();
        let force_full = cover_owed
            || !matches!(&l.native.mode, SurfaceMode::Cpu { cpu, .. } if !cpu.backing_lost && cpu.shown == Shown::Copied((l.config.width, l.config.height)) && cpu.shown_scale_bits == (l.window.scale_factor() as f32).to_bits());
        state.finish_gate(host, hidden, owed, meter_paced, force_full)
    }

    fn advance_runtime(
        &mut self,
        host: &mut Host,
        state: &CpuFrameState,
        now: Instant,
    ) -> (bool, f64) {
        // CPU-boot / GDI frames cannot composite DirectComposition under-visuals beneath the
        // window; suppress `DstOut` hole punches so `El::native_view_under` paints its normal fill
        // with zero black-hole flash while still registering its draw to trigger hardware GPU
        // handover.
        host.app.rt_mut().paint.set_suppress_under_punch(true);
        if state.hidden {
            if host.win.as_ref().is_some_and(|l| l.first_frame.settles()) {
                host.app.rt_mut().settle_reveal();
            }
            host.clock.hold(now);
            let animating = host.app.frame(0.0);
            if let Some(l) = host.win.as_mut() {
                l.hidden_pace.rendered(now);
            }
            (animating, 0.0)
        } else {
            host.app.clock_advance(&mut host.clock, now, false)
        }
    }

    fn before_sync_platform(&mut self, host: &mut Host, state: &mut CpuFrameState, _info: &mut StepInfo) {
        if let Some(l) = host.win.as_mut() {
            crate::window::win32::handover::waiting::clear_font_redraw_after_step(
                &mut l.native.font_redraw_pending,
                state.ran_loop_step,
            );
        }
    }

    fn after_sync_platform(&mut self, host: &mut Host, info: &StepInfo) {
        let Some(l) = host.win.as_mut() else { return };
        let rt = host.app.rt_mut();
        let mut quiet_now = false;
        if let SurfaceMode::Cpu {
            job:
                GpuJob::Building {
                    latest,
                    animating: moving,
                    ready,
                    ..
                },
            ..
        } = &mut l.native.mode
        {
            let next = warm_instances(&rt.instances);
            let prev =
                std::mem::replace(&mut *latest.lock().unwrap_or_else(|e| e.into_inner()), next);
            drop(prev);
            *moving = info.animating;
            // The GPU waited for this: a frame at rest, which the hand-over frame draws again.
            quiet_now = !info.animating && ready.is_some();
        }
        if quiet_now {
            host.native_handle.send(WakeEvent::GpuReady);
        }
    }

    fn prepare_render(
        &mut self,
        host: &mut Host,
        state: &mut CpuFrameState,
    ) -> RenderPrep<PreparedFrame> {
        let mode = host.effective_cpu_first();
        let policy = crate::gpu::pick::env_policy();
        let Some(l) = host.win.as_mut() else {
            return RenderPrep::Abort;
        };
        let (width, height) = (l.config.width, l.config.height);
        let cpu_shown = match &l.native.mode {
            SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } => cpu.shown,
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {
                return RenderPrep::Abort;
            }
        };
        let first_frame_ready =
            super::demote::has_previous_cpu_frame(l.first_frame.ready(), cpu_shown);
        let handing_over = matches!(l.native.mode, SurfaceMode::HandingOver { .. });
        let gpu_state = match &l.native.mode {
            SurfaceMode::Cpu {
                job: GpuJob::Waiting { .. },
                ..
            } => CpuGpuState::Waiting,
            SurfaceMode::Cpu {
                job: GpuJob::Building { .. },
                ..
            } => CpuGpuState::Building,
            SurfaceMode::Cpu {
                job: GpuJob::SoftwareDeferred,
                ..
            } => CpuGpuState::SoftwareDeferred,
            SurfaceMode::Cpu {
                job: GpuJob::Failed,
                ..
            } => CpuGpuState::Failed,
            SurfaceMode::HandingOver { .. } => CpuGpuState::HandingOver,
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => {
                return RenderPrep::Abort;
            }
        };
        let gpu_failed = gpu_state == CpuGpuState::Failed;
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) =
            &mut l.native.mode
        else {
            return RenderPrep::Abort;
        };
        fill_cpu_masks(&mut cpu.painter, host.app.rt_mut());
        let Cpu {
            buffer,
            painter,
            backing_lost,
            presenter,
            ..
        } = &mut *cpu;
        let (dib, replaced) = ready(buffer, painter, (width, height));
        if replaced || dib.is_none() {
            *backing_lost = true;
            presenter.reset_front_free_later();
        }
        let Some(dib) = dib else {
            if exceeds_dib_limit((width, height)) {
                cpu.last_frame = CpuLastFrame::Held;
                if handing_over {
                    unpause_handover(host.win.as_mut());
                    return RenderPrep::Ready(None);
                }
                if !gpu_failed {
                    log_and_start_gpu(host, NeedsGpu::Target, None, first_frame_ready);
                }
                if host.win.as_ref().is_some_and(|w| {
                    matches!(
                        w.native.mode,
                        SurfaceMode::Cpu {
                            job: GpuJob::Failed,
                            ..
                        }
                    )
                }) {
                    static LOGGED: AtomicBool = AtomicBool::new(false);
                    let first_log = !LOGGED.swap(true, Ordering::Relaxed);
                    if first_log || rune_core::diagnostic::has_listeners() {
                        let msg = format!(
                            "{width} x {height} window exceeds CPU DIB cap with no usable GPU"
                        );
                        if first_log {
                            eprintln!("rune: {msg}");
                        }
                        emit_surface_unavailable(host.native_handle.key(), &msg);
                    }
                    return RenderPrep::Abort;
                }
                host.idle = false;
                if let Some(l) = host.win.as_mut() {
                    l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                }
                return RenderPrep::Abort;
            }
            let msg = format!("no memory for a {width} x {height} frame buffer");
            eprintln!("rune: {msg}");
            emit_surface_unavailable(host.native_handle.key(), &msg);
            l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
            return RenderPrep::Abort;
        };
        let stride = dib.stride();
        let opts = CpuPaintOpts {
            size: (width, height),
            dt: state.dt,
            update_ms: state.update_ms,
            sync_resident_caches: !handing_over,
            report_degraded_blocker: true,
        };
        let mut decision: Option<(NeedsGpu, Win32NeedsGpuDecision)> = None;
        let outcome = paint_cpu_buffer(
            painter,
            &mut *host.app,
            &host.frame_capture,
            (dib.bytes(), stride),
            opts,
            |why| {
                let d = win32_needs_gpu_decision(
                    mode,
                    policy,
                    gpu_state,
                    first_frame_ready,
                    why,
                    crate::gpu::pick::dxgi_has_hardware_adapter,
                );
                decision = Some((why, d));
                d.policy.paint == NeedsGpuPaint::PaintDegraded
            },
            |_, _, _| {},
        );
        let has_under =
            crate::window::win32::alpha::draws_need_under_alpha(host.app.rt().native_views());
        match outcome {
            CpuPaintOutcome::Exact(plan) => {
                cpu.last_frame = CpuLastFrame::Exact;
                cpu.presenter
                    .note_back_painted(!plan.present_rects.is_empty() || plan.blit.is_some());
                if !handing_over && !matches!(mode, crate::window::CpuFirst::Only) && has_under {
                    host.start_gpu_probe_hardware_only(first_frame_ready);
                }
                RenderPrep::Ready(Some(plan))
            }
            CpuPaintOutcome::Degraded {
                plan,
                why,
                cause_idx,
            } => {
                cpu.last_frame = CpuLastFrame::Degraded;
                cpu.presenter
                    .note_back_painted(!plan.present_rects.is_empty() || plan.blit.is_some());
                let d = decision
                    .and_then(|(prev, d)| (prev == why).then_some(d))
                    .unwrap_or_else(|| {
                        win32_needs_gpu_decision(
                            mode,
                            policy,
                            gpu_state,
                            first_frame_ready,
                            why,
                            crate::gpu::pick::dxgi_has_hardware_adapter,
                        )
                    });
                if d.defer_software_now
                    && let Some(w) = host.win.as_mut()
                    && let SurfaceMode::Cpu { job, .. } = &mut w.native.mode
                {
                    *job = GpuJob::SoftwareDeferred;
                    crate::marks::mark("gpu.window.software_deferred");
                    if host
                        .app
                        .rt_mut()
                        .set_render_tier(Some(crate::RenderTier::SoftwareCpu))
                    {
                        w.request_redraw();
                    }
                }
                mark_first_paint();
                crate::marks::mark("cpu_first.degraded_paint");
                match d.policy.escalation {
                    NeedsGpuEscalation::StayOnCpu => {}
                    NeedsGpuEscalation::GpuUnavailable => {
                        log_needs_gpu_once(
                            host,
                            why,
                            cause_idx,
                            first_frame_ready,
                            false,
                            d.policy.escalation,
                        );
                    }
                    NeedsGpuEscalation::ProbeHardwareOnly => {
                        host.start_gpu_probe_hardware_only(first_frame_ready);
                    }
                    NeedsGpuEscalation::EscalateAllowSoftware => {
                        log_and_start_gpu(host, why, cause_idx, first_frame_ready);
                    }
                }
                RenderPrep::Ready(Some(plan))
            }
            CpuPaintOutcome::NeedsGpu { why, cause_idx } => {
                cpu.last_frame = CpuLastFrame::Held;
                if !handing_over {
                    let escalation = super::super::handover::resolve_win32_needs_gpu_escalation(
                        decision, mode, policy, gpu_state, first_frame_ready, why,
                    );
                    let gpu_unavailable =
                        gpu_failed || matches!(escalation, NeedsGpuEscalation::GpuUnavailable);
                    let waits_for_gpu = matches!(
                        escalation,
                        NeedsGpuEscalation::ProbeHardwareOnly
                            | NeedsGpuEscalation::EscalateAllowSoftware
                    );
                    match escalation {
                        NeedsGpuEscalation::StayOnCpu | NeedsGpuEscalation::GpuUnavailable => {
                            log_needs_gpu_once(host, why, cause_idx, first_frame_ready, false, escalation);
                        }
                        NeedsGpuEscalation::ProbeHardwareOnly => {
                            log_needs_gpu_once(host, why, cause_idx, first_frame_ready, true, escalation);
                            host.start_gpu_probe_hardware_only(first_frame_ready);
                        }
                        NeedsGpuEscalation::EscalateAllowSoftware => {
                            log_and_start_gpu(host, why, cause_idx, first_frame_ready);
                        }
                    }
                    if gpu_unavailable && !first_frame_ready {
                        let msg = if !cfg!(feature = "dx12-backend") {
                            format!(
                                "the window needs a GPU to draw ({}), and Rune's `dx12-backend` feature is disabled",
                                why.name()
                            )
                        } else if gpu_failed {
                            "the window needs a GPU to draw, and none could be made".into()
                        } else {
                            "the window needs a GPU to draw, and GPU handover is disabled".into()
                        };
                        host.give_up_surface(msg);
                        return RenderPrep::Abort;
                    }
                    if !gpu_unavailable && waits_for_gpu {
                        host.idle = false;
                        if let Some(l) = host.win.as_mut() {
                            l.backoff_step(BackoffEvent::At(crate::time::now() + TIMER_FRAME));
                        }
                    }
                    return RenderPrep::Abort;
                }
                // The CPU held its previous frame for this handover turn, so drain any in-flight
                // async GDI present before `gpu_draws_same_frame` / handover commit runs.
                cpu.presenter.shutdown_free_later();
                unpause_handover(host.win.as_mut());
                RenderPrep::Ready(None)
            }
        }
    }

    fn render(
        &mut self,
        host: &mut Host,
        state: &mut CpuFrameState,
        prepared: &mut PreparedFrame,
    ) -> bool {
        let Some(plan) = prepared.as_ref() else {
            return false;
        };
        let Some(l) = host.win.as_mut() else {
            return false;
        };
        let (width, height) = (l.config.width, l.config.height);
        let scale_bits = (l.window.scale_factor() as f32).to_bits();
        let minimized = l.minimized();
        let on_cpu = matches!(l.native.mode, SurfaceMode::Cpu { .. });
        let needs_present = host.app.rt().has_pending_after_presented();
        let allow_async = !state.resizing && !needs_present && on_cpu;
        let (SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. }) =
            &mut l.native.mode
        else {
            return false;
        };
        let _present =
            crate::frame::stage::StageGuard::enter(crate::frame::stage::FrameStage::Present);
        let _present_wd = crate::watchdog::enter_present();
        if cpu.presenter.collect_completed() {
            cpu.backing_lost = true;
        }
        let mut present_failed = false;
        let mut sent = false;
        if let Buffer::Ready(dib) = &mut cpu.buffer {
            let upload = plan.upload_plan((width, height), dib.stride());
            let presenter = &mut cpu.presenter;
            let mut full_copied_hwnd = None;
            let (next, outcome) = cpu.shown.advance_render(
                (width, height),
                state.owed || needs_present,
                cpu.shown_scale_bits != scale_bits,
                cpu.backing_lost,
                upload.present_rects,
                |blit| {
                    let Some(hwnd) = crate::platform::win32::hwnd(&l.window) else {
                        return PresentOutcome::Failed;
                    };
                    let (out, full_blitted) = presenter.present_frame(
                        dib,
                        hwnd,
                        (width, height),
                        blit,
                        &upload,
                        allow_async,
                    );
                    if full_blitted {
                        full_copied_hwnd = Some(hwnd);
                    }
                    out
                },
            );
            if cpu.shown == Shown::Copied((width, height))
                && !state.owed
                && !needs_present
                && !cpu.backing_lost
                && cpu.shown_scale_bits == scale_bits
                && outcome == PresentOutcome::Empty
                && on_cpu
            {
                self.outcome = CpuRender::Unchanged;
            }
            cpu.shown = next;
            sent |= outcome == PresentOutcome::Blitted;
            if outcome == PresentOutcome::Failed {
                cpu.backing_lost = true;
                present_failed = true;
            } else {
                if let Some(hwnd) = full_copied_hwnd {
                    acknowledge_os_expose(hwnd);
                    cpu.backing_lost = false;
                }
                if matches!(cpu.shown, Shown::Copied(_)) {
                    cpu.shown_scale_bits = scale_bits;
                }
            }
        }
        if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) {
            let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(host.app.rt());
            l.native.native_views.sync(hwnd, nv_draws);
        }
        if let Some(focus) = cpu.show.take() {
            // The window shows with its first frame, before the frame's hooks run
            // (`App::on_frame_drawn`). GDI draws nothing into a hidden window, and DWM
            // composes a window that just showed with whatever its surface holds (white):
            // it shows cloaked, takes the frame, then comes on screen, activating as the
            // cloak lifts.
            if !l.native.cloak.held() {
                let until = crate::time::now() + win::READY_FALLBACK;
                if crate::platform::win32::handover::is_incoming_window(&l.window) {
                    l.native.cloak.hold_without_transitions(&l.window, until, false);
                } else {
                    l.native.cloak.hold(&l.window, until, focus);
                }
                crate::marks::mark("window.cloaked");
                if !crate::platform::win32::handover::show_incoming_underneath(&l.window) {
                    l.window.set_visible(true);
                }
                crate::platform::win32::apply_window_skip_taskbar(&l.window, &host.windows_window);
                crate::marks::mark("window.visible");
            }
            let first = copy_first(cpu, &l.window, (width, height));
            sent |= first == FirstCopy::Copied;
            if should_lift_show_cloak(first) {
                l.native
                    .cloak
                    .lift(&l.window, host.native_handle.is_concealed());
                crate::marks::mark("window.shown");
            } else {
                present_failed = true;
            }
        } else if l.window.is_visible() == Some(true) {
            // A frame after the show that came before the first copy.
            let first = copy_first(cpu, &l.window, (width, height));
            sent |= first == FirstCopy::Copied;
            present_failed |= first == FirstCopy::Failed;
            if l.native.cloak.held() && should_lift_held_cloak(cpu.shown) {
                let inner = l.window.inner_size();
                if crate::platform::win32::Cloak::size_matches(
                    (width, height),
                    (inner.width, inner.height),
                    max_surface_dim(None),
                ) {
                    l.native
                        .cloak
                        .lift(&l.window, host.native_handle.is_concealed());
                    if first == FirstCopy::Copied {
                        crate::marks::mark("window.shown");
                    }
                }
            }
        }
        if present_failed {
            self.outcome = CpuRender::Failed;
        }
        state.presented = sent
            && win32_cpu_rest_visible(
                host.life,
                minimized,
                state.hidden,
                host.native_handle.is_concealed(),
                l.native.cloak.held(),
            );
        false
    }

    fn unchanged(&self) -> bool {
        self.outcome == CpuRender::Unchanged
    }

    fn after_presented_ready(&self, state: &CpuFrameState) -> bool {
        state.presented
    }

    fn painter_of(win: &mut Win) -> Option<&mut CpuPainter> {
        match &mut win.native.mode {
            SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } => {
                Some(&mut cpu.painter)
            }
            SurfaceMode::Gpu | SurfaceMode::Handed { .. } | SurfaceMode::Rebinding { .. } => None,
        }
    }

    fn after_submit(&mut self, host: &mut Host, _info: &StepInfo) {
        // Once this CPU frame has drained the input or async font fallbacks that interrupted an
        // in-flight submission, unpause before the GPU draws so it can immediately mirror this
        // coherent frame even while an animation (such as smooth scrolling) continues.
        let unpause = {
            let rt = host.app.rt();
            let font_pending = host.win.as_ref().is_some_and(|l| l.native.font_redraw_pending);
            crate::window::win32::handover::waiting::should_unpause_handover(
                rt.has_pending_input(),
                rt.text.async_fallbacks_ready(),
                font_pending,
            )
        };
        if unpause {
            unpause_handover(host.win.as_mut());
        }
        // Startup spans: the first frame both renderers draw, timed on the GPU's side
        // (`startup.gpu.handover_frame`): drawn, submitted and presented, before the commit.
        let owed = crate::marks::spans_on() && handover_frame_owed(host.win.as_ref());
        let begin = owed.then(crate::time::now);
        host.gpu_draws_same_frame();
        if begin.is_some() && handover_frame_drawn(host.win.as_ref()) {
            crate::marks::span_end(begin, HANDOVER_FRAME);
        }
    }

    fn settle_flags(&self, host: &Host, state: &CpuFrameState, info: &StepInfo) -> (bool, bool) {
        let async_pending = host
            .gpu
            .as_ref()
            .is_some_and(|(_, r)| r.async_pipelines_pending());
        settle_flags_for(
            info.animating || host.window_motion_moving(),
            !state.hidden && !async_pending,
            self.outcome == CpuRender::Failed,
        )
    }

    fn after_settle(&mut self, host: &mut Host, state: &CpuFrameState, _now: Instant) {
        let Some(l) = host.win.as_mut() else { return };
        let active = !state.hidden && !host.idle;
        let pace_frame = active
            || state.presented
            || (self.unchanged()
                && win32_cpu_rest_visible(
                    host.life,
                    l.minimized(),
                    state.hidden,
                    host.native_handle.is_concealed(),
                    l.native.cloak.held(),
                ));
        let mhz = pace_frame
            .then(|| l.cached_display_hz())
            .flatten()
            .map(|hz| (hz * 1000.0).round() as u32);
        if let SurfaceMode::Cpu { cpu, .. } | SurfaceMode::HandingOver { cpu, .. } =
            &mut l.native.mode
        {
            let event = if pace_frame {
                Event::Settled {
                    until: cpu.grid.next(crate::time::now(), mhz),
                    idle: !active,
                }
            } else {
                Event::Stop
            };
            cpu.pacing.step(event);
        }
        if !active {
            l.clear_frame_cap_deferred();
        }
        host.meter.set_pacing(l.pacing_state(active));
    }
}
