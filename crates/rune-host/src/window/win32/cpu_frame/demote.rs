//! In-place Windows demotion from a permanently lost GPU surface onto `CpuPainter`.

use super::*;

/// Whether `CpuPainter` already holds a previously painted frame that `KeepPreviousFrame` may
/// safely retain. After [`Host::demote_to_cpu`] installs a fresh empty DIB (`Shown::Nothing`),
/// `Win::first_frame.ready()` remains `true` from the prior GPU frame; requiring
/// `!matches!(shown, Shown::Nothing)` prevents keeping an empty CPU buffer on a blocking
/// `NeedsGpu` frame without disturbing `first_frame` lifecycle or cloak state.
#[doc(hidden)] pub const fn has_previous_cpu_frame(first_frame_ready: bool, shown: Shown) -> bool {
    first_frame_ready && !matches!(shown, Shown::Nothing)
}

impl Host {
    /// Demotes a live opaque GPU window in place onto `CpuPainter` (`GpuJob::Failed`) after
    /// GPU surface recovery is exhausted, keeping the window on screen instead of tearing it down.
    #[doc(hidden)] pub fn demote_to_cpu(&mut self) -> Result<(), String> {
        self.assert_no_live_frame_texture();
        self.release_live_gpu();
        let (size, display, scale) = {
            let Some(w) = self.win.as_mut() else {
                return Err("window already closed".into());
            };
            #[cfg(feature = "windows-system-material")]
            {
                let native = &mut w.native;
                native.materials.teardown(native.mode.handover_mut());
            }
            w.native.compositor_pace.disable();
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            w.native.font_redraw_pending = false;
            w.native.lost_handover_topmost = None;
            drop(w.native.mode.take_handover());
            let phys = w.window.inner_size();
            let size = drawable_size(
                Some((w.config.width, w.config.height)),
                (phys.width, phys.height),
                max_surface_dim(None),
            );
            let display = w
                .window
                .current_monitor()
                .map_or((0, 0), |m| (m.size().width, m.size().height));
            (size, display, w.window.scale_factor() as f32)
        };
        if exceeds_dib_limit(size) {
            return Err(format!("{} x {} window exceeds CPU frame buffer cap", size.0, size.1));
        }
        let Some((prefault, capacity, painter)) = self.cpu_side(size, display) else {
            return Err("no memory for the window's CPU frame buffer".into());
        };
        let cpu = Cpu {
            pacing: CpuPacing::default(),
            grid: RefreshGrid::default(),
            buffer: Buffer::Touching(prefault, capacity),
            presenter: AsyncPresenter::with_wake({
                let h = self.native_handle.clone();
                Arc::new(move || h.send(WakeEvent::App))
            }),
            painter,
            shown: Shown::Nothing,
            shown_scale_bits: scale.to_bits(),
            backing_lost: true,
            show: None,
            last_frame: CpuLastFrame::None,
            needs_gpu_log: NeedsGpuLogGate::default(),
        };
        let Some(w) = self.win.as_mut() else {
            let _ = cpu.into_dib();
            return Err("window already closed".into());
        };
        w.surface = None;
        w.alpha = None;
        w.corners = None;
        w.surface_ok = true;
        w.swap_generation = 0;
        w.presented = None;
        w.damage.reset();
        w.backoff_step(BackoffEvent::Lapsed);
        w.config = rune_gpu::SurfaceConfiguration {
            usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_DST,
            format: rune_gpu::TextureFormat::Bgra8Unorm,
            width: size.0,
            height: size.1,
            present_mode: rune_gpu::PresentMode::AutoVsync,
            desired_maximum_frame_latency: crate::window::surface::FRAME_LATENCY,
            alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
            view_formats: vec![],
            color_space: Default::default(),
        };
        w.native.mode = SurfaceMode::Cpu { cpu, job: GpuJob::Failed };
        w.timer_frame.no_longer_quiet();
        w.loop_frame.touched();
        crate::window::cpu_takes_atlases_back(self.app.rt_mut());
        {
            let rt = self.app.rt_mut();
            crate::window::cpu_first::frame_host::clear_stale_resident_caches(rt);
            rt.set_transparent(false);
            rt.set_viewport((size.0 as f32 / scale, size.1 as f32 / scale), scale);
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            rt.reset_shader_statuses();
            rt.invalidate();
        }
        crate::window::host::create::apply_reattach_failure_render_tier(self.app.rt_mut(), true);
        self.sync_gpu_adapter_info(None);
        self.clear_backdrop_runtime_state();
        self.idle = false;
        if self.life.covered_by(crate::window::state::Cover::Surface) {
            self.life.cover(crate::window::state::Cover::Surface, false);
        }
        if let Some(w) = self.win.as_ref() {
            w.request_redraw();
        }
        Ok(())
    }

    /// Releases a failed GPU surface on a transparent Windows window and schedules a one-shot
    /// recreation without `WS_EX_NOREDIRECTIONBITMAP` onto `CpuPainter` once an `ActiveEventLoop`
    /// is available.
    #[doc(hidden)] pub fn schedule_transparent_cpu_fallback(&mut self, reason: String) {
        self.assert_no_live_frame_texture();
        self.release_live_gpu();
        if let Some(w) = self.win.as_mut() {
            #[cfg(feature = "windows-system-material")]
            {
                let native = &mut w.native;
                native.materials.teardown(native.mode.handover_mut());
            }
            w.native.compositor_pace.disable();
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            w.native.font_redraw_pending = false;
            w.native.lost_handover_topmost = None;
            drop(w.native.mode.take_handover());
            w.surface = None;
            w.surface_ok = false;
            w.backoff_step(BackoffEvent::Lapsed);
        }
        self.transparent_cpu_fallback =
            crate::window::host::create::recovery::TransparentCpuFallback::PendingRecreate {
                reason,
            };
        self.idle = false;
        self.native_handle.send(WakeEvent::App);
    }

    /// Completes a pending transparent-window fallback onto `CpuPainter` by recreating the native
    /// `HWND` without `WS_EX_NOREDIRECTIONBITMAP` (preserving placement, focus/cloak activation,
    /// minimized, and concealed state). Returns `true` when a pending fallback was consumed.
    #[doc(hidden)] pub fn flush_transparent_cpu_fallback(
        &mut self,
        event_loop: &ActiveEventLoop,
    ) -> bool {
        let Some(reason) = self.transparent_cpu_fallback.take_pending() else {
            return false;
        };
        if self.life.finished() || self.retired_app_owner || self.poll_gpu_loss() || event_loop.exiting() {
            return false;
        }
        self.record_live_window_state();
        let was_minimized = self.win.as_ref().is_some_and(Win::is_minimized_native);
        let focus = self.win.as_ref().is_some_and(|w| {
            transparent_fallback_focus(was_minimized, w.window.has_focus(), w.native.cloak.state.get())
        });
        let was_concealed = self.native_handle.is_concealed();
        let was_shown = self.life.shown();

        self.release_live_gpu();
        self.teardown_native_window_keeping_gpu(was_shown);
        crate::window::cpu_takes_atlases_back(self.app.rt_mut());
        {
            let rt = self.app.rt_mut();
            rt.reset_shader_statuses();
            rt.invalidate();
        }

        self.recreating_for_transparency = true;
        let result = self.try_create(event_loop, None, focus);
        self.recreating_for_transparency = false;

        match result {
            Ok(()) => {
                self.finish_create(Ok(()));
                emit_transparent_cpu_fallback(
                    self.app.rt().window_key(),
                    &format!("{reason}; falling back to the CPU renderer"),
                );
                if let Some(w) = &self.win {
                    if was_minimized {
                        w.window.set_minimized(true);
                    }
                    if was_concealed && !self.native_handle.set_concealed(true) {
                        eprintln!(
                            "rune: could not restore concealed state for {}",
                            self.native_handle.key()
                        );
                    }
                }
            }
            Err(err) => {
                if !self.life.finished() {
                    self.give_up_surface(format!(
                        "{reason}; could not fall back to the CPU renderer: {err}"
                    ));
                }
            }
        }
        self.publish();
        true
    }

    /// Retries a failed initial `try_create` for an eligible transparent Windows window once on
    /// `CpuPainter` (without `WS_EX_NOREDIRECTIONBITMAP`). Returns the original GPU error if
    /// ineligible or if the CPU retry also fails.
    #[doc(hidden)] pub fn retry_create_transparent_on_cpu(
        &mut self,
        event_loop: &ActiveEventLoop,
        focus: bool,
        err: String,
    ) -> Result<(), String> {
        use crate::window::host::create::recovery::{
            TransparentCpuFallback, can_fallback_transparent_to_cpu,
        };
        if !cfg!(feature = "dx12-backend")
            || self.win.is_some()
            || !can_fallback_transparent_to_cpu(
                self.demote_cpu_input(),
                &self.transparent_cpu_fallback,
                self.windows_window.composition_topmost,
            )
        {
            return Err(err);
        }
        self.menus.detach_window();
        self.app.rt_mut().set_has_native_menubar(false);
        self.release_live_gpu();
        crate::window::cpu_takes_atlases_back(self.app.rt_mut());
        {
            let rt = self.app.rt_mut();
            rt.reset_shader_statuses();
            rt.invalidate();
        }
        self.transparent_cpu_fallback = TransparentCpuFallback::Active;
        match self.try_create(event_loop, None, focus) {
            Ok(()) => {
                emit_transparent_cpu_fallback(
                    self.app.rt().window_key(),
                    &format!(
                        "GPU setup failed for this window ({err}); falling back to the CPU renderer"
                    ),
                );
                Ok(())
            }
            Err(cpu_err) => {
                eprintln!("rune: could not fall back to the CPU renderer: {cpu_err}");
                Err(err)
            }
        }
    }
}

/// Whether a recreated transparent CPU-fallback window should request focus when shown.
///
/// While a window is still cloaked awaiting its first frame, `Window::has_focus()` is `false`
/// because activation is deferred until the cloak lifts; `CloakState::Held { activate: true, .. }`
/// preserves that pending activation without overriding `App::open_inactive` or `no_activate`.
#[doc(hidden)] pub const fn transparent_fallback_focus(
    was_minimized: bool,
    has_focus: bool,
    cloak_state: crate::platform::win32::cloak::CloakState,
) -> bool {
    !was_minimized
        && (has_focus
            || matches!(
                cloak_state,
                crate::platform::win32::cloak::CloakState::Held { activate: true, .. }
            ))
}

fn emit_transparent_cpu_fallback(window: Option<&str>, msg: &str) {
    crate::marks::mark("cpu_first.transparent_fallback");
    eprintln!("rune: {msg}");
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Surface,
        rune_core::diagnostic::DiagnosticSeverity::Degraded,
        rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
        window,
        msg,
    );
}

#[cfg(test)]
mod tests {
    use super::{has_previous_cpu_frame, transparent_fallback_focus};
    use crate::CpuFirst;
    use crate::gpu::fallback::Policy;
    use crate::platform::win32::cloak::CloakState;
    use crate::render::cpu_boot::NeedsGpu;
    use crate::window::cpu_first::{CpuGpuState, NeedsGpuEscalation, NeedsGpuPaint};
    use crate::window::win32::cpu_frame::Shown;

    #[test]
    fn give_up_demoted_cpu_buffer_does_not_keep_previous_frame() {
        assert!(!has_previous_cpu_frame(false, Shown::Nothing));
        assert!(!has_previous_cpu_frame(true, Shown::Nothing));
        assert!(!has_previous_cpu_frame(false, Shown::Waiting));
        assert!(has_previous_cpu_frame(true, Shown::Waiting));
        assert!(!has_previous_cpu_frame(false, Shown::Copied((800, 600))));
        assert!(has_previous_cpu_frame(true, Shown::Copied((800, 600))));
        assert!(has_previous_cpu_frame(true, Shown::PendingFull((800, 600))));

        let empty = CpuFirst::Auto.needs_gpu_policy(
            Policy::Automatic,
            CpuGpuState::Failed,
            has_previous_cpu_frame(true, Shown::Nothing),
            NeedsGpu::NativeSurface,
        );
        assert_eq!(empty.paint, NeedsGpuPaint::Unavailable);
        assert_eq!(empty.escalation, NeedsGpuEscalation::GpuUnavailable);

        let painted = CpuFirst::Auto.needs_gpu_policy(
            Policy::Automatic,
            CpuGpuState::Failed,
            has_previous_cpu_frame(true, Shown::Copied((800, 600))),
            NeedsGpu::NativeSurface,
        );
        assert_eq!(painted.paint, NeedsGpuPaint::KeepPreviousFrame);
        assert_eq!(painted.escalation, NeedsGpuEscalation::GpuUnavailable);
    }

    #[test]
    fn transparent_fallback_focus_preserves_pending_cloak_activation() {
        let now = std::time::Instant::now();
        let held_activate = CloakState::Held {
            until: now,
            activate: true,
            suppress_transitions: false,
            sync_fullscreen: false,
        };
        let held_inactive = CloakState::Held {
            until: now,
            activate: false,
            suppress_transitions: false,
            sync_fullscreen: false,
        };
        assert!(transparent_fallback_focus(false, true, CloakState::Lifted));
        assert!(!transparent_fallback_focus(false, false, CloakState::Lifted));
        assert!(transparent_fallback_focus(false, false, held_activate));
        assert!(!transparent_fallback_focus(false, false, held_inactive));
        assert!(!transparent_fallback_focus(true, true, held_activate));
    }

    #[test]
    fn transparent_fallback_window_attrs_clear_no_redirection_bitmap_and_keep_alpha() {
        use winit::platform::windows::WindowAttributesExtWindows;
        let opts = crate::WindowOptions::default().transparent(true);
        let attrs = opts.attributes("Hello", (320.0, 200.0), None, false);
        assert!(attrs.transparent);
        let fallback_attrs = attrs.with_no_redirection_bitmap(false);
        assert!(fallback_attrs.transparent);
        assert!(!fallback_attrs.windows.no_redirection_bitmap);
        assert_eq!(
            crate::window::cpu_first::frame_host::initial_cpu_render_tier(
                CpuFirst::Auto,
                true,
                false,
            ),
            Some(crate::RenderTier::SoftwareCpu),
        );
    }
}
