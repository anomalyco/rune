//! Post-step material/reblend reacquisition, missed-frame accounting, and GPU render/submit steps
//! for [`WindowFrame`].

use super::*;

#[cfg(target_os = "windows")]
mod ime;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use ime::DeferredIme;

#[cfg(any(test, target_os = "windows", target_os = "macos"))]
mod unchanged;

impl WindowFrame<'_> {
    #[doc(hidden)] pub fn post_step_check_inner(&mut self, info: &mut StepInfo) -> PostStepCheck {
        self.latch_post_acquire_live_if_needed(info);
        // frame-profile, `RUNE_MISS_LOOP_FRAMES=<n>`: every nth loop-only frame ends here as if its
        // drawable never came, after the step: what the next frame redraws (with
        // `RUNE_LOOP_CHECK=2`, whether its picture is right).
        #[cfg(feature = "frame-profile")]
        if !self.state.profile.forced_miss_checked {
            self.state.profile.forced_miss_checked = true;
            if self.state.looped.is_some() && crate::window::surface::loop_frame::forced_miss() {
                return PostStepCheck::Missed(Missed::Timeout);
            }
        }
        #[cfg(target_os = "macos")]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            self.ensure_dot_cycles_for_capture(info);
            let rt = self.host.app.rt();
            let (draws, scale) = crate::window::shell_hooks::system_material_present_draws(rt);
            let (nv_draws, _) = crate::window::shell_hooks::native_view_present_draws(rt);
            let dc_draws = rt.paint.host_dot_cycles();
            let caret_draws = rt.paint.host_carets();
            let transparent = rt.transparent;
            let color_space = self.host.macos_window.color_space;
            let mut need_reacquire = false;
            let mut caret_failed = false;
            if let Some(l) = self.host.win.as_mut()
                && let Some(surface) = l.surface.as_ref()
            {
                let dc_color = crate::platform::macos::dot_cycle::DotCycleColorConfig {
                    color_space,
                    wide_color: crate::window::is_wide_color_config(&l.config),
                };
                let caret_was_failed = l.native.carets.setup_failed();
                need_reacquire = l.native
                    .materials
                    .update_draws(transparent, draws, scale, &l.window, surface)
                    | l.native
                        .native_views
                        .update_draws(nv_draws, scale, &l.window, surface)
                    | l.native
                        .dot_cycles
                        .update_draws(dc_draws, scale, dc_color, &l.window, surface)
                    | l.native
                        .carets
                        .update_draws(caret_draws, scale, dc_color, &l.window, surface);
                caret_failed = !caret_was_failed && l.native.carets.setup_failed();
            }
            if caret_failed {
                let rt = self.host.app.rt_mut();
                rt.paint.set_native_carets(false);
                if !rt.paint.host_carets().is_empty() {
                    self.state.ran_loop_step = false;
                    self.state.clear_looped();
                    let more = self.host.app.frame(0.0);
                    info.runtime_animating |= more;
                    info.animating |= more;
                    if let Some(l) = self.host.win.as_mut()
                        && let Some(surface) = l.surface.as_ref()
                    {
                        let dc_color = crate::platform::macos::dot_cycle::DotCycleColorConfig {
                            color_space,
                            wide_color: crate::window::is_wide_color_config(&l.config),
                        };
                        need_reacquire |= l.native.dot_cycles.update_draws(self.host.app.rt().paint.host_dot_cycles(), scale, dc_color, &l.window, surface);
                    }
                }
            }
            if need_reacquire {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
        }
        #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
        if !self.state.materials_checked {
            self.state.materials_checked = true;
            let device_type = self
                .host
                .gpu
                .as_ref()
                .map(|(gpu, _)| gpu.device_type());
            let transparent = self.host.options.transparent;
            let window_backdrop = self.host.app.rt().window_backdrop();
            let found = !self.host.app.rt().paint.windows_material_draws().is_empty();
            let has_native_views = !self.host.app.rt().native_views().is_empty();
            let high_contrast = self.host.app.rt().system_contrast().is_some();
            if let Some(l) = self.host.win.as_mut()
                && (found || l.native.materials.native())
            {
                let hwnd = crate::platform::win32::hwnd(&l.window).map(|h| h as isize);
                let frame = crate::window::shell_hooks::WindowsMaterialFrame {
                    transparent,
                    build: crate::platform::win32::dark_mode::windows_build(),
                    swapchain: crate::render::Gpu::dx12_swapchain_kind(),
                    alpha_mode: l.surface.is_some().then_some(l.config.alpha_mode),
                    cpu_painter: l.native.mode.cpu_draws(),
                    renderer_kind: self.host.app.rt().renderer_kind(),
                    device_type,
                    window_backdrop,
                    has_handover: l.native.mode.handover().is_some(),
                    composition_topmost: self.host.windows_window.composition_topmost,
                    has_native_views,
                    high_contrast,
                };
                let native = &mut l.native;
                if crate::window::shell_hooks::system_material_windows_update(
                    &mut native.materials,
                    hwnd,
                    frame,
                    found,
                    native.mode.handover_mut(),
                ) {
                    return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
                }
            }
        }
        #[cfg(target_os = "windows")]
        if !self.state.under_alpha_checked {
            self.state.under_alpha_checked = true;
            let has_under = crate::window::win32::alpha::draws_need_under_alpha(
                self.host.app.rt().native_views(),
            );
            let vendor = self.host.gpu.as_ref().map_or(0, |(g, _)| g.vendor());
            let transparent = self.host.options.transparent;
            let now = self.state.now.unwrap_or_else(crate::time::now);
            if let Some(l) = self.host.win.as_mut() {
                let inputs = crate::window::win32::alpha::UnderAlphaInputs {
                    has_under,
                    has_handover: l.native.mode.handover().is_some(),
                    rebinding: matches!(
                        l.native.mode,
                        crate::window::win32::handover::SurfaceMode::Rebinding { .. }
                    ),
                    is_premultiplied: l.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied,
                    fixed_premultiplied: crate::window::win32::handover::hold_premultiplied(
                        transparent,
                        vendor,
                        l.config.alpha_mode,
                    ),
                    #[cfg(feature = "media")]
                    external_premultiplied: l.native.video_layers.wants_premultiplied(),
                    #[cfg(not(feature = "media"))]
                    external_premultiplied: false,
                    now,
                };
                let action = l.native.under_alpha.observe(inputs);
                #[cfg(feature = "media")]
                l.native.video_layers.hold_premultiplied(
                    inputs.fixed_premultiplied || l.native.under_alpha.is_holding_premultiplied(),
                );
                match action {
                    crate::window::win32::alpha::UnderAlphaAction::UpgradeToPremultiplied => {
                        return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
                    }
                    crate::window::win32::alpha::UnderAlphaAction::DeferUntilHanded
                    | crate::window::win32::alpha::UnderAlphaAction::RestoreOpaque => {
                        l.request_redraw();
                    }
                    crate::window::win32::alpha::UnderAlphaAction::None => {}
                }
            }
        }
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        if self.host.prepare_wayland_material_blur() {
            self.state.ran_loop_step = false;
            if let Some(buf) = self.state.looped.take() {
                super::quiet::recycle_loop_patched_scratch(buf);
            }
            let more = self.host.app.frame(0.0);
            info.runtime_animating |= more;
            info.animating |= more;
        }
        if self.needs_reblend() {
            return PostStepCheck::Reacquire(ReacquireReason::Reblend);
        }
        #[cfg(target_os = "macos")]
        if self.needs_copy_src_upgrade() || self.needs_metal_alpha_upgrade() {
            return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        if self.host.wayland_under_alpha_post_step() {
            return PostStepCheck::Reacquire(ReacquireReason::SurfaceUsage);
        }
        // Windows DX12 and macOS Metal: dropping an unpresented drawable preserves the displayed
        // front buffer without presenting (`Dx12SurfaceTexture` calls `on_drop_unpresented` without
        // rotating the swapchain; `MetalOutput::drop` releases the `CAMetalDrawable` back to its
        // `CAMetalLayer` pool and decrements `acquired_drawables`).
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        if self.can_drop_unchanged_post_step() {
            if let Some(l) = self.host.win.as_mut() { l.unclaim_pacing(); }
            return PostStepCheck::Unchanged;
        }
        PostStepCheck::Keep
    }

    #[doc(hidden)] pub fn prepare_reacquire_inner(
        &mut self,
        reason: ReacquireReason,
        info: &mut StepInfo,
    ) -> bool {
        match reason {
            #[cfg(any(test, feature = "test-hooks", target_os = "macos", target_os = "windows"))]
            ReacquireReason::NativeMaterials => {
                // Rebuild with the updated native-materials / under-alpha state before acquiring the replacement drawable.
                #[cfg(target_os = "macos")]
                {
                    let native = self
                        .host
                        .win
                        .as_ref()
                        .is_some_and(|l| l.native.materials.native());
                    if self.host.app.rt().paint.native_materials() == native {
                        return true;
                    }
                    self.host.app.rt_mut().paint.set_native_materials(native);
                }
                #[cfg(all(target_os = "windows", feature = "windows-system-material"))]
                {
                    let native = self
                        .host
                        .win
                        .as_ref()
                        .is_some_and(|l| l.native.materials.native());
                    self.host
                        .app
                        .rt_mut()
                        .paint
                        .set_windows_acrylic_materials(native);
                }
                #[cfg(target_os = "windows")]
                {
                    let needs_upgrade = self.host.win.as_ref().is_some_and(|l| {
                        matches!(
                            l.native.under_alpha,
                            crate::window::win32::alpha::WinUnderAlpha::Active
                        ) && l.config.alpha_mode != rune_gpu::CompositeAlphaMode::PreMultiplied
                            && l.native.mode.handover().is_some()
                    });
                    if needs_upgrade && let Err(error) = self.host.rebind_alpha(true) {
                        if let Some(w) = self.host.win.as_mut() {
                            w.native.under_alpha.on_rebind_failed(true);
                        }
                        let msg = format!(
                            "the window's swap chain couldn't change its alpha for native_view_under: {error}"
                        );
                        eprintln!("rune: {msg}");
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Degraded,
                            rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                            Some(self.host.native_handle.key()),
                            &msg,
                        );
                    }
                    if let Some(l) = self.host.win.as_mut() {
                        #[cfg(feature = "media")]
                        {
                            let vendor = self.host.gpu.as_ref().map_or(0, |(g, _)| g.vendor());
                            let base = crate::window::win32::handover::hold_premultiplied(
                                self.host.options.transparent,
                                vendor,
                                l.config.alpha_mode,
                            );
                            l.native.video_layers.hold_premultiplied(
                                base || l.native.under_alpha.is_holding_premultiplied(),
                            );
                        }
                        let suppress = crate::window::win32::alpha::should_suppress_under_punch(
                            l.native.mode.handover().is_some(),
                            l.config.alpha_mode == rune_gpu::CompositeAlphaMode::PreMultiplied,
                            l.native.under_alpha.is_refused(),
                        );
                        self.host.app.rt_mut().paint.set_suppress_under_punch(suppress);
                    }
                }
                #[cfg(not(any(target_os = "macos", target_os = "windows")))]
                self.host.app.rt_mut().paint.set_native_materials(true);
                self.state.ran_loop_step = false;
                self.state.clear_looped();
                let more = self.host.app.frame(0.0);
                info.runtime_animating |= more;
                info.animating |= more;
                true
            }
            ReacquireReason::Reblend => self.reblend_surface_after_step(info),
            #[cfg(not(target_arch = "wasm32"))]
            ReacquireReason::ContentResize => true,
            #[cfg(target_os = "macos")]
            ReacquireReason::SurfaceUsage => self.upgrade_surface_usage(),
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            ReacquireReason::SurfaceUsage => {
                let (ok, needs_reframe) = self.host.apply_wayland_under_alpha_reacquire();
                if needs_reframe {
                    self.state.ran_loop_step = false;
                    self.state.clear_looped();
                    let more = self.host.app.frame(0.0);
                    info.runtime_animating |= more;
                    info.animating |= more;
                }
                ok
            }
            #[cfg(all(
                any(all(any(test, feature = "test-hooks"), not(target_arch = "wasm32")), target_vendor = "apple"),
                not(target_os = "macos"),
                not(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))),
            ))]
            ReacquireReason::SurfaceUsage => true,
        }
    }

    #[doc(hidden)] pub fn on_drawable_dropped_inner(&mut self) {
        self.host.note_frame_texture_released();
    }

    #[doc(hidden)] pub fn on_missed_inner(&mut self, missed: Missed, stepped: bool) {
        self.state.frame_scope.end();
        gpu_telemetry::drain_display_link_gate_skips(self.host);
        let pacing_code = self.current_pacing_code();
        self.host.frame_reports.set_pacing_code(pacing_code);
        self.host.frame_reports.set_paint_passes(0);
        if missed == Missed::Unconfigured {
            gpu_telemetry::record_acquire_miss(self.host, gpu_telemetry::AcquireMissKind::Surface);
            self.host
                .frame_reports
                .set_exec_path(crate::frame::stage::FrameExecPath::SkippedSurface);
            self.host.missed_frame(Missed::Unconfigured, stepped);
            return;
        }
        if self.state.hidden {
            let (miss_kind, exec_path) = match missed {
                Missed::Timeout => (
                    Some(gpu_telemetry::AcquireMissKind::Timeout),
                    crate::frame::stage::FrameExecPath::SkippedTimeout,
                ),
                Missed::Occluded => (None, crate::frame::stage::FrameExecPath::SkippedCovered),
                Missed::Outdated | Missed::Unconfigured => (
                    Some(gpu_telemetry::AcquireMissKind::Surface),
                    crate::frame::stage::FrameExecPath::SkippedSurface,
                ),
            };
            if let Some(kind) = miss_kind {
                gpu_telemetry::record_acquire_miss(self.host, kind);
            }
            self.host.frame_reports.set_exec_path(exec_path);
            if let Some(l) = self.host.win.as_mut() {
                l.first_frame.missed();
                l.backoff_step(BackoffEvent::HiddenMissed {
                    preparing: l.first_frame.deadline().is_some(),
                    now: crate::time::now(),
                });
            }
            crate::haptics::flush_live(self.host.app.rt_mut(), false);
            self.host
                .frame_reports
                .skipped(crate::frame::encoded::skip_from_missed(missed));
            return;
        }
        #[cfg(target_os = "macos")]
        if missed == Missed::Timeout {
            match self.state.timeout_cause.take() {
                Some(TimeoutCause::SlotBusy) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::slot_busy();
                    gpu_telemetry::record_acquire_miss(
                        self.host,
                        gpu_telemetry::AcquireMissKind::SlotBusy,
                    );
                    self.host
                        .frame_reports
                        .set_exec_path(crate::frame::stage::FrameExecPath::SkippedSlotBusy);
                    self.host.handle_macos_slot_pressure(
                        self.state.target,
                        self.state.urgent_admitted,
                        stepped,
                    );
                    return;
                }
                Some(TimeoutCause::NextDrawableNil) => {
                    #[cfg(feature = "frame-profile")]
                    crate::frame::live_log::next_drawable_nil();
                    gpu_telemetry::record_acquire_miss(
                        self.host,
                        gpu_telemetry::AcquireMissKind::DrawableNil,
                    );
                    self.host
                        .frame_reports
                        .set_exec_path(crate::frame::stage::FrameExecPath::SkippedDrawableNil);
                    if let Some(l) = self.host.win.as_mut() {
                        l.native
                            .slot_wake
                            .note_slot_busy(self.state.target, self.state.urgent_admitted);
                    }
                    self.host.missed_frame_with_log(missed, stepped, false);
                    return;
                }
                Some(TimeoutCause::Other) | None => {
                    gpu_telemetry::record_acquire_miss(
                        self.host,
                        gpu_telemetry::AcquireMissKind::Timeout,
                    );
                    self.host
                        .frame_reports
                        .set_exec_path(crate::frame::stage::FrameExecPath::SkippedTimeout);
                    self.host.missed_frame(missed, stepped);
                    return;
                }
            }
        }
        match missed {
            Missed::Timeout => {
                gpu_telemetry::record_acquire_miss(
                    self.host,
                    gpu_telemetry::AcquireMissKind::Timeout,
                );
                self.host
                    .frame_reports
                    .set_exec_path(crate::frame::stage::FrameExecPath::SkippedTimeout);
            }
            Missed::Occluded => {
                self.host
                    .frame_reports
                    .set_exec_path(crate::frame::stage::FrameExecPath::SkippedCovered);
            }
            Missed::Outdated | Missed::Unconfigured => {
                gpu_telemetry::record_acquire_miss(
                    self.host,
                    gpu_telemetry::AcquireMissKind::Surface,
                );
                self.host
                    .frame_reports
                    .set_exec_path(crate::frame::stage::FrameExecPath::SkippedSurface);
            }
        }
        self.host.missed_frame(missed, stepped);
    }

    #[doc(hidden)] pub fn current_pacing_code(&self) -> crate::frame::stage::FramePacingCode {
        #[cfg(target_os = "macos")]
        {
            if self.state.deferred {
                return crate::frame::stage::FramePacingCode::UnpacedDeferred;
            }
            if let Some(code) = self
                .host
                .win
                .as_ref()
                .and_then(|l| l.native.pacing.as_ref())
                .map(|p| p.last_pacing_code())
                .filter(|&c| c != crate::frame::stage::FramePacingCode::Unknown)
            {
                return code;
            }
            if self.state.urgent_admitted {
                return crate::frame::stage::FramePacingCode::UrgentNow;
            }
            crate::frame::stage::FramePacingCode::UnpacedAuth
        }
        #[cfg(any(
            target_os = "windows",
            all(
                unix,
                not(target_os = "macos"),
                not(target_os = "ios"),
                not(target_os = "android")
            )
        ))]
        {
            if self
                .host
                .win
                .as_ref()
                .is_some_and(|l| l.native.settle_pace.get().current_wake_deferred())
            {
                crate::frame::stage::FramePacingCode::UnpacedDeferred
            } else {
                crate::frame::stage::FramePacingCode::UnpacedAuth
            }
        }
        #[cfg(not(any(
            target_os = "macos",
            target_os = "windows",
            all(unix, not(target_os = "ios"), not(target_os = "android"))
        )))]
        {
            crate::frame::stage::FramePacingCode::Unknown
        }
    }

    #[doc(hidden)] pub fn sync_after_step_inner(&mut self, info: &mut StepInfo) {
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"), feature = "wayland-hdr10"))]
        self.clear_wayland_hdr10_unavailable_if_idle();
        #[cfg(target_os = "macos")]
        self.state.shown.take();
        let now = self.state.now.unwrap_or_else(crate::time::now);
        let menu_scheme = self.host.effective_menu_scheme();
        let Some(l) = self.host.win.as_mut() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if !self.state.hidden
            && self.state.drawable.is_some()
            && self.host.app.rt().has_pending_after_presented()
            && l.native.present.is_some()
            && let Some(log) = l.native.present_log.as_ref()
        {
            log.set_after_presented_active(true);
        }
        l.backoff_step(BackoffEvent::Presented);
        if self.state.hidden {
            l.hidden_pace.rendered(now);
        }
        let (update_ms, report_started) =
            quiet_adjusted_timing(now, crate::time::now(), self.state.quiet_step);
        info.update_ms = update_ms;
        self.state.report_started = Some(report_started);
        self.state.profile.mark_built();
        // On Windows, defer non-secure `sync_ime` until post-present (`WindowFrame::settle`)
        // after the DX12 `SurfaceTexture` is released and `FrameStage::Redraw` has ended so
        // IMM32/TSF ALPC calls never stall rendering or presentation on the first keystroke.
        // Password / `secure_focus` transitions NEVER defer and detach IME immediately here.
        #[cfg(target_os = "windows")]
        let defer_win32_ime = !self.host.ime_waits && !self.host.app.rt().has_secure_focus();
        #[cfg(not(target_os = "windows"))]
        let defer_win32_ime = false;
        #[cfg(target_os = "windows")]
        {
            self.state.win32_ime = if defer_win32_ime {
                DeferredIme::Pending
            } else {
                DeferredIme::None
            };
        }
        sync_platform_core(
            l,
            self.host.app.rt_mut(),
            &mut self.host.secure_input,
            &mut self.host.ime,
            self.host.ime_waits || defer_win32_ime,
            &self.host.clipboard,
            menu_scheme,
        );
        #[cfg(all(
            unix,
            not(target_os = "macos"),
            not(target_os = "ios"),
            not(target_os = "android")
        ))]
        self.host.sync_wayland_drop();
        #[cfg(target_os = "macos")]
        {
            self.host.sync_macos_window_background();
            self.record_copy_src_usage();
            self.record_metal_alpha_usage();
        }
    }

    #[doc(hidden)] pub fn prepare_render_inner(
        &mut self,
        drawable: rune_gpu::SurfaceTexture,
        info: &mut StepInfo,
    ) -> RenderPrep<PreparedWindowFrame> {
        #[cfg(feature = "native-surface")]
        Presented::capture_surface_revisions(
            self.host.app.rt(),
            &mut self.state.pre_prepare_surface_revs,
        );
        prepare_window_render(
            self.host,
            drawable,
            self.state.corners,
            self.state.looped.as_ref(),
            &mut self.state.profile,
            info,
        )
    }

    #[doc(hidden)] pub fn render_inner(
        &mut self,
        prepared: &mut PreparedWindowFrame,
        info: &StepInfo,
    ) -> bool {
        let out = render_window_frame(
            self.host,
            prepared,
            self.state.corners,
            &mut self.state.profile,
            info,
        );
        out.comp_animating
    }

    #[doc(hidden)] pub fn submit_and_present_inner(
        &mut self,
        prepared: PreparedWindowFrame,
        info: &StepInfo,
    ) -> Instant {
        submit_and_present_window(
            self.host,
            prepared,
            self.state.looped.as_ref(),
            &mut self.state.profile,
            &mut self.state.encoded,
            &mut self.state.drawable,
            &mut self.state.present_returned,
            #[cfg(target_os = "macos")]
            self.state.transactional,
            info,
        )
    }

    #[cfg(target_os = "macos")]
    fn frame_needs_metal_alpha(&self) -> bool {
        crate::window::frame_needs_under_alpha(
            self.host.options.transparent,
            self.host.app.rt().native_views(),
        )
    }

    #[cfg(target_os = "macos")]
    #[doc(hidden)] pub fn sync_metal_alpha_pre_acquire(&mut self) -> bool {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return true;
        };
        if self.host.options.transparent {
            l.native.metal_alpha.reset();
            return true;
        }
        if !l.surface_ok {
            return true;
        }
        let Some(surface) = l.surface.as_ref() else {
            return true;
        };
        let rt = self.host.app.rt();
        let transparent = self.host.options.transparent;
        match crate::window::sync_metal_alpha_before_acquire(
            surface,
            gpu,
            &mut l.config,
            &mut l.native.metal_alpha,
            || crate::window::frame_needs_under_alpha(transparent, rt.native_views()),
            Some(&mut self.host.meter),
        ) {
            Ok(true) => {
                l.bump_swap_generation();
                l.damage.reset();
                l.note_surface_configured();
                true
            }
            Ok(false) => true,
            Err(error) => {
                let msg = format!("could not reconfigure a Metal surface alpha mode: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                    Some(self.host.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                self.host
                    .meter
                    .failed(crate::frame::surface_stats::failure_from_missed(
                        Missed::Unconfigured,
                    ));
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn needs_metal_alpha_upgrade(&self) -> bool {
        self.host
            .gpu
            .as_ref()
            .is_some_and(|(gpu, _)| gpu.backend() == rune_gpu::Backend::Metal)
            && self
                .host
                .win
                .as_ref()
                .is_some_and(|l| l.native.metal_alpha.needs_post_step_check())
            && self.frame_needs_metal_alpha()
    }

    #[cfg(target_os = "macos")]
    fn upgrade_metal_alpha(&mut self) -> bool {
        let (Some(l), Some((gpu, _))) = (self.host.win.as_mut(), self.host.gpu.as_ref()) else {
            return false;
        };
        let Some(surface) = l.surface.as_ref() else {
            return false;
        };
        match crate::window::upgrade_metal_alpha(
            surface,
            gpu,
            &mut l.config,
            &mut l.native.metal_alpha,
            Some(&mut self.host.meter),
        ) {
            Ok(true) => {
                l.bump_swap_generation();
                l.damage.reset();
                l.note_surface_configured();
                true
            }
            Ok(false) => true,
            Err(error) => {
                let msg = format!("could not upgrade a Metal surface for native_view_under: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceFeatureFallback,
                    Some(self.host.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
                false
            }
        }
    }

    #[cfg(target_os = "macos")]
    fn upgrade_surface_usage(&mut self) -> bool {
        let mut ok = true;
        if self.needs_copy_src_upgrade() {
            ok &= self.upgrade_copy_src();
        }
        if ok && self.needs_metal_alpha_upgrade() {
            ok &= self.upgrade_metal_alpha();
        }
        ok
    }

    #[cfg(target_os = "macos")]
    fn record_copy_src_usage(&mut self) {
        self.state.used_copy_src = self
            .host
            .win
            .as_ref()
            .is_some_and(|l| l.native.copy_src.tracks_presented())
            && self.frame_needs_copy_src();
    }

    #[cfg(target_os = "macos")]
    fn record_metal_alpha_usage(&mut self) {
        self.state.used_metal_alpha = self
            .host
            .win
            .as_ref()
            .is_some_and(|l| l.native.metal_alpha.tracks_presented())
            && self.frame_needs_metal_alpha();
    }
}
