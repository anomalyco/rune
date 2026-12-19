//! Executes resize transitions against the drag swap chain and the normal window surface.

use super::frame::DragFramePhase;
use super::gpu::DragSeam;
use super::present::Win32DragSeam;
use super::{Effect, Event, commit_or_rollback_config, step};
use crate::window::host::Host;
use crate::window::host::stepping::FrameMove;
use crate::window::surface::configure;

impl Host {
    #[doc(hidden)] pub fn drive_resize_sync(&mut self, event: Event) {
        let Some(w) = self.win.as_mut() else { return };
        let effects = step(&mut w.native.resize_sync.seq, &mut w.native.resize_sync.state, event);
        for effect in effects {
            self.apply_resize_sync_effect(effect);
        }
    }

    #[doc(hidden)] pub fn drive_resize_sync_preprime(&mut self, event: Event) -> bool {
        let Some(w) = self.win.as_mut() else { return false };
        let effects = step(&mut w.native.resize_sync.seq, &mut w.native.resize_sync.state, event);
        let mut began = false;
        for effect in effects {
            match effect {
                Effect::BeginDrag { size } => {
                    began |= self.execute_begin_drag(size);
                }
                other => self.apply_resize_sync_effect(other),
            }
        }
        began
    }

    #[doc(hidden)] pub fn apply_resize_sync_effect(&mut self, effect: Effect) {
        match effect {
            Effect::BeginDrag { size } => {
                let _ = self.execute_begin_drag(size);
            }
            Effect::RenderDragFrame { size } => {
                let _ = self.execute_render_drag_frame(size);
            }
            Effect::DetachDcomp => {
                if let Err(err) = self.try_detach_dcomp() {
                    if let Some(w) = self.win.as_mut() {
                        w.native.resize_sync.log_error_once(&err);
                    }
                    self.drive_resize_sync(Event::DragFailed);
                }
            }
            Effect::RequestExitFrame => {
                self.prepare_exit_frame();
            }
            Effect::WakeAt(_) => {
                // `AnyHost::wake_deadline` polls `Win::native.resize_sync.deadline()` directly.
            }
            Effect::AttachDcomp => {
                if let Some(w) = self.win.as_mut()
                    && let Some(hwnd) = crate::platform::win32::hwnd(&w.window)
                {
                    let mut swap_chain = w.native.resize_sync.take_swap_chain();
                    let mut seam = Win32DragSeam {
                        hwnd,
                        handover: w.native.mode.handover(),
                        swap_chain: &mut swap_chain,
                        dcomp_detached: &mut w.native.resize_sync.dcomp_detached,
                    };
                    let res = seam.attach_dcomp();
                    w.native.resize_sync.put_swap_chain(swap_chain);
                    if let Err(err) = res {
                        w.native.resize_sync.log_error_once(&err);
                    }
                }
            }
            Effect::ReleaseDragResources => {
                if let Some(w) = self.win.as_mut() {
                    if let Some(hwnd) = crate::platform::win32::hwnd(&w.window) {
                        let mut swap_chain = w.native.resize_sync.take_swap_chain();
                        let mut seam = Win32DragSeam {
                            hwnd,
                            handover: w.native.mode.handover(),
                            swap_chain: &mut swap_chain,
                            dcomp_detached: &mut w.native.resize_sync.dcomp_detached,
                        };
                        seam.set_valid_rects_active(false);
                        seam.release_swap_chain();
                    }
                    w.native.resize_sync.release_drag_resources();
                }
                if let Some((gpu, _)) = self.gpu.as_ref()
                    && !gpu.is_lost()
                {
                    // Reclaim dropped shared D3D12 textures immediately instead of retaining them
                    // in wgpu's deferred-destroy queue while the window sits idle.
                    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
                }
                self.sync_modal_tick();
            }
        }
    }

    /// Applies the drag step viewport, executes `BeginDrag` or `RenderDragFrame`, and rolls back
    /// `l.config` to the hidden D3D12 swap chain's true size if the drag step fails so the normal
    /// fallback path in `Win::resize_surface` always runs `ResizeBuffers`.
    #[doc(hidden)] pub fn try_drag_step_with_rollback(&mut self, size: (u32, u32), scale: f32, begin: bool) -> bool {
        let Some(l) = self.win.as_mut() else {
            if begin {
                self.drive_resize_sync(Event::DragFailed);
            }
            return false;
        };
        let surface_size = *l
            .native
            .resize_sync
            .surface_size_before_drag
            .get_or_insert((l.config.width, l.config.height));
        let viewport = (size.0 as f32 / scale, size.1 as f32 / scale);
        let asked = FrameMove::take_jump(&mut self.frame_move, viewport);
        if asked {
            self.app.rt_mut().step_viewport(viewport, scale);
        } else {
            self.app.rt_mut().set_viewport(viewport, scale);
        }
        let ok = if begin {
            self.execute_begin_drag(size)
        } else {
            self.execute_render_drag_frame(size)
        };
        if let Some(l) = self.win.as_mut() {
            commit_or_rollback_config(&mut l.config, size, surface_size, ok);
        }
        ok
    }

    fn try_detach_dcomp(&mut self) -> Result<(), String> {
        let Some(w) = self.win.as_mut() else {
            return Err("window missing during detach_dcomp".into());
        };
        let Some(hwnd) = crate::platform::win32::hwnd(&w.window) else {
            return Err("window has no Win32 HWND".into());
        };
        w.wait_present_worker();
        let mut swap_chain = w.native.resize_sync.take_swap_chain();
        let mut seam = Win32DragSeam {
            hwnd,
            handover: w.native.mode.handover(),
            swap_chain: &mut swap_chain,
            dcomp_detached: &mut w.native.resize_sync.dcomp_detached,
        };
        let res = seam.detach_dcomp();
        w.native.resize_sync.put_swap_chain(swap_chain);
        res
    }

    #[doc(hidden)] pub fn reconfigure_surface_after_redraw_fallback(&mut self, prev_surface_size: Option<(u32, u32)>) {
        let Some(l) = self.win.as_mut() else { return };
        if prev_surface_size == Some((l.config.width, l.config.height)) {
            return;
        }
        l.presented = None;
        l.damage.reset();
        l.wait_present_worker();
        if let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) {
            let configured = configure(surface, gpu, &l.config);
            l.native.slot.reconfigured(configured.is_ok());
            if let Err(error) = configured {
                let msg = format!("a window's surface refused its fallback drag size: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
            } else {
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                );
                l.bump_swap_generation();
                self.meter.configured();
            }
        }
    }

    /// Releases active video layers, enables `WVR_VALIDRECTS` + `WM_ERASEBKGND` suppression,
    /// renders and presents the first drag frame onto the D3D11 copy-model swap chain inside
    /// `WM_PAINT`, and records DWM's composed frame count while keeping DirectComposition attached
    /// until DWM has composed at least two frames.
    fn execute_begin_drag(&mut self, size: (u32, u32)) -> bool {
        if let Some(w) = self.win.as_mut() {
            let config_size = (w.config.width, w.config.height);
            let native = &mut w.native;
            native.resize_sync.surface_size_before_drag.get_or_insert(config_size);
            #[cfg(feature = "media")]
            native.video_layers.release(native.mode.handover());
        }
        match self.render_and_present_drag(size, DragFramePhase::Begin) {
            Ok(outcome) => {
                let Some(dwm_frame) = outcome.dwm_frame else {
                    if let Some(w) = self.win.as_mut() {
                        w.native.resize_sync.log_error_once("DWM composition frame count unavailable");
                    }
                    self.drive_resize_sync(Event::DragFailed);
                    return false;
                };
                self.drive_resize_sync(Event::DragStarted { size, dwm_frame });
                self.sync_modal_tick();
                true
            }
            Err(err) => {
                if let Some(w) = self.win.as_mut() {
                    w.native.resize_sync.log_error_once(&err);
                }
                self.drive_resize_sync(Event::DragFailed);
                false
            }
        }
    }

    #[doc(hidden)] pub fn execute_render_drag_frame(&mut self, size: (u32, u32)) -> bool {
        let was_priming = self.win.as_ref().is_some_and(|w| w.native.resize_sync.is_priming());
        let phase = if was_priming { DragFramePhase::Priming } else { DragFramePhase::Steady };
        match self.render_and_present_drag(size, phase) {
            Ok(outcome) => {
                if was_priming && !self.step_priming_frame_presented(outcome.dwm_frame) {
                    return false;
                }
                self.sync_modal_tick();
                true
            }
            Err(err) => {
                if let Some(w) = self.win.as_mut() {
                    w.native.resize_sync.log_error_once(&err);
                }
                let lost = self.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost());
                self.drive_resize_sync(if lost { Event::DeviceLost } else { Event::DragFailed });
                false
            }
        }
    }

    /// Steps `Event::DragFramePresented` while priming and executes any resulting detach or
    /// fallback cleanup. Returns `true` if drag sync remains active.
    #[doc(hidden)] pub fn step_priming_frame_presented(&mut self, dwm_frame: Option<u64>) -> bool {
        let effects = {
            let Some(w) = self.win.as_mut() else { return false };
            step(
                &mut w.native.resize_sync.seq,
                &mut w.native.resize_sync.state,
                Event::DragFramePresented { dwm_frame },
            )
        };
        let mut detach_failed = None;
        let mut aborted = false;
        for effect in effects {
            match effect {
                Effect::DetachDcomp => {
                    if let Err(err) = self.try_detach_dcomp() {
                        detach_failed = Some(err);
                    }
                }
                Effect::ReleaseDragResources => {
                    aborted = true;
                    self.apply_resize_sync_effect(Effect::ReleaseDragResources);
                }
                other => self.apply_resize_sync_effect(other),
            }
        }
        if let Some(err) = detach_failed {
            if let Some(w) = self.win.as_mut() {
                w.native.resize_sync.log_error_once(&err);
            }
            self.drive_resize_sync(Event::DragFailed);
            return false;
        }
        if aborted {
            if let Some(w) = self.win.as_mut() {
                w.native.resize_sync.log_error_once("DWM composition frame count unavailable");
            }
            return false;
        }
        true
    }

    /// Reconfigures the hidden D3D12 composition swap chain once to the final drag size and
    /// schedules one normal flip-model frame while DirectComposition stays detached.
    fn prepare_exit_frame(&mut self) {
        let Some(l) = self.win.as_mut() else { return };
        if let Some(hwnd) = crate::platform::win32::hwnd(&l.window) {
            crate::platform::win32::set_resize_sync_active(hwnd, false);
        }
        l.presented = None;
        l.damage.reset();
        l.native.resize_sync.surface_size_before_drag = None;
        l.wait_present_worker();
        if let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) {
            let configured = configure(surface, gpu, &l.config);
            l.native.slot.reconfigured(configured.is_ok());
            if let Err(error) = configured {
                let msg = format!("a window's surface refused its post-drag size: {error}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                    &msg,
                );
                l.surface_ok = false;
            } else {
                rune_core::diagnostic::reset_code_for_window(
                    rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                    Some(self.native_handle.key()),
                );
                l.bump_swap_generation();
                self.meter.configured();
            }
        }
        l.request_redraw();
        self.sync_modal_tick();
    }
}
