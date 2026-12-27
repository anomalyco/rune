//! Routes window events, redraws, and resize deadlines into the drag state machine.

use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

use super::{DETACH_DWM_FRAMES, Effect, Eligibility, Event, State, gpu, step};
use crate::render::Gpu;
use crate::time::Instant;
use crate::window::WakeEvent;
use crate::window::host::Host;
use crate::window::resize_sync::{
    PreprimeInputs, PrimingRedrawAction, preprime_target_size, priming_redraw_action,
};
use crate::window::surface::{Redraw, drawable_size, max_surface_dim};
use crate::window::win32::handover::SurfaceMode;

impl Host {
    /// Registers the `dpi_drag` size-move wake hook on `window` when `RUNE_RESIZE_SYNC` is on
    /// and the window is opaque.
    #[doc(hidden)] pub fn register_resize_sync(&self, window: &Window) {
        if !self.resize_sync_enabled() || self.options.transparent {
            return;
        }
        let handle = self.native_handle.clone();
        crate::platform::win32::register_resize_sync(window, move || {
            handle.send(WakeEvent::ResizeSync);
        });
    }

    /// Computes the current [`Eligibility`] for this window.
    #[doc(hidden)] pub fn resize_sync_eligibility(&self) -> Eligibility {
        let opt_in = self.resize_sync_enabled();
        let opaque = !self.options.transparent;
        let dxgi_from_visual =
            matches!(Gpu::dx12_swapchain_kind(), rune_gpu::Dx12SwapchainKind::DxgiFromVisual);
        let handed_over = self
            .win
            .as_ref()
            .is_some_and(|w| matches!(w.native.mode, SurfaceMode::Handed { .. }));
        let d3d12_live = self.gpu.as_ref().is_some_and(|(gpu, _)| {
            !gpu.is_lost() && rune_gpu::d3d11_interop::d3d12_device_luid(&gpu.device).is_some()
        });
        let hardware_adapter = self
            .gpu
            .as_ref()
            .is_some_and(|(gpu, _)| gpu.adapter.get_info().device_type != rune_gpu::DeviceType::Cpu);
        let srgb_blend = self.app.rt().srgb_blend();
        let supported_format = self.win.as_ref().is_some_and(|w| {
            let fmt = crate::window::blend_target(w.config.format, srgb_blend);
            gpu::dxgi_format_for(fmt).is_ok()
        });
        Eligibility {
            opt_in,
            opaque,
            overlay: false,
            dxgi_from_visual,
            handed_over,
            d3d12_live,
            hardware_adapter,
            supported_format,
        }
    }

    /// Pulls any queued `WM_ENTERSIZEMOVE` / `WM_EXITSIZEMOVE` / `WM_NCDESTROY` signal from
    /// `dpi_drag` and steps the drag state machine. Returns `true` when `WM_SYSCOMMAND(SC_SIZE)`
    /// pre-priming successfully presented the initial copy-model frame during this call so a
    /// `WM_PAINT` caller skips drawing a duplicate frame on the same turn.
    fn sync_resize_signals_with(&mut self, allow_preprime: bool) -> bool {
        if !self.resize_sync_enabled() {
            return false;
        }
        let Some(hwnd) = self.win.as_ref().and_then(|w| crate::platform::win32::hwnd(&w.window)) else {
            return false;
        };
        let signal = crate::platform::win32::take_resize_sync_signal(hwnd);
        if signal.destroyed {
            self.drive_resize_sync(Event::Destroy);
            return false;
        }
        let mut preprimed = false;
        if signal.entered {
            let eligibility = self.resize_sync_eligibility();
            let max_dim = max_surface_dim(self.gpu.as_ref().map(|(gpu, _)| &**gpu));
            let preprime = self.win.as_ref().and_then(|w| {
                let config_size = (w.config.width, w.config.height);
                let inner = w.window.inner_size();
                let client_drawable_size = if inner.width == 0 || inner.height == 0 {
                    (0, 0)
                } else {
                    drawable_size(Some(config_size), (inner.width, inner.height), max_dim)
                };
                preprime_target_size(PreprimeInputs {
                    allow_preprime,
                    size_drag: signal.size_drag,
                    exited: signal.exited,
                    in_size_move: crate::platform::win32::in_size_move(&w.window),
                    drawable: self.life.shown() && self.life.uncovered() && !w.minimized(),
                    config_size,
                    client_drawable_size,
                })
            });
            if let Some(size) = preprime {
                preprimed = self.drive_resize_sync_preprime(Event::PreprimeResize { size, eligibility });
            } else {
                self.drive_resize_sync(Event::EnterSizeMove { eligibility });
            }
        }
        if signal.exited {
            self.drive_resize_sync(Event::ExitSizeMove { now: crate::time::now() });
        }
        preprimed
    }

    /// Handles `WakeEvent::ResizeSync` posted when `WM_ENTERSIZEMOVE` (for `SC_SIZE`) or
    /// `WM_EXITSIZEMOVE` fires.
    #[doc(hidden)] pub fn handle_resize_sync_wake(&mut self) {
        self.sync_resize_signals_with(true);
    }

    /// Checks the `Leaving` safety timer on each event-loop turn.
    #[doc(hidden)] pub fn watch_resize_sync(&mut self, now: Instant) {
        if !self.resize_sync_enabled() {
            return;
        }
        self.sync_resize_signals_with(false);
        let due = self.win.as_ref().and_then(|w| {
            let attempt = w.native.resize_sync.state.leaving_attempt()?;
            let deadline = w.native.resize_sync.state.deadline()?;
            (now >= deadline).then_some(attempt)
        });
        if let Some(attempt) = due {
            self.drive_resize_sync(Event::TimerDue { attempt, now });
        }
    }

    /// Called from `WindowEvent::Resized` on Windows before resizing the normal D3D12 swap chain.
    /// Returns `true` when the resize was handled by the drag-sync path (skipping normal D3D12
    /// `ResizeBuffers` and presentation); returns `false` immediately when `RUNE_RESIZE_SYNC` is
    /// off or the window is not eligible.
    #[doc(hidden)] pub fn try_handle_drag_resize(
        &mut self,
        size: PhysicalSize<u32>,
        scale: f32,
        event_loop: &ActiveEventLoop,
    ) -> bool {
        if !cfg!(feature = "dx12-backend") || !self.resize_sync_enabled() {
            return false;
        }
        // A new size step is already in hand, so skip pre-priming at the old size to avoid
        // rendering two frames back-to-back inside the same `WM_SIZE` callback.
        self.sync_resize_signals_with(false);
        let in_loop = self
            .win
            .as_ref()
            .is_some_and(|w| crate::platform::win32::in_size_move(&w.window));
        if !in_loop && !self.win.as_ref().is_some_and(|w| w.native.resize_sync.is_dragging()) {
            return false;
        }
        let eligibility = self.resize_sync_eligibility();
        let max_dim = max_surface_dim(self.gpu.as_ref().map(|(gpu, _)| &**gpu));
        let prev = self.win.as_ref().map(|w| (w.config.width, w.config.height));
        let target_size = if size.width == 0 || size.height == 0 {
            (0, 0)
        } else {
            drawable_size(prev, (size.width, size.height), max_dim)
        };
        if in_loop && self.win.as_ref().is_some_and(|w| w.native.resize_sync.state == State::Idle) {
            self.drive_resize_sync(Event::EnterSizeMove { eligibility });
        }
        let Some(w) = self.win.as_mut() else { return false };
        let effects = step(
            &mut w.native.resize_sync.seq,
            &mut w.native.resize_sync.state,
            Event::Resize { size: target_size, eligibility },
        );
        let mut handled = false;
        for effect in effects {
            match effect {
                Effect::BeginDrag { size: drag_size } => {
                    handled |= self.try_drag_step_with_rollback(drag_size, scale, true);
                }
                Effect::RenderDragFrame { size: drag_size } => {
                    handled |= self.try_drag_step_with_rollback(drag_size, scale, false);
                }
                other => self.apply_resize_sync_effect(other),
            }
        }
        if handled {
            self.shell(event_loop);
        }
        handled
    }

    /// Called from `Host::draw` on Windows: while actively dragging, draws into the shared D3D12
    /// texture ring and presents on the D3D11 copy-model swap chain with zero presents to the
    /// hidden D3D12 swap chain. Always returns `false` when `RUNE_RESIZE_SYNC` is off.
    #[doc(hidden)] pub fn try_draw_drag_resize(&mut self) -> bool {
        if !cfg!(feature = "dx12-backend") || !self.resize_sync_enabled() {
            return false;
        }
        if self.sync_resize_signals_with(true) {
            return true;
        }
        let (is_dragging, presented_at, prev_surface_size) = match self.win.as_ref() {
            Some(w) => (
                w.native.resize_sync.is_dragging(),
                w.native.resize_sync.priming_presented_at(),
                w.native.resize_sync.surface_size_before_drag,
            ),
            None => return false,
        };
        if !is_dragging {
            return false;
        }
        if let Some(presented_at) = presented_at
            && !self.resize_sync_needs_frame()
        {
            let dwm_frame = crate::platform::win32::dwm_composed_frame();
            match priming_redraw_action(false, presented_at, dwm_frame, DETACH_DWM_FRAMES) {
                PrimingRedrawAction::DetachWithoutRender => {
                    if self.step_priming_frame_presented(dwm_frame) {
                        self.sync_modal_tick();
                        return true;
                    }
                    self.reconfigure_surface_after_redraw_fallback(prev_surface_size);
                    return false;
                }
                PrimingRedrawAction::AbortUnavailable => {
                    self.step_priming_frame_presented(None);
                    self.reconfigure_surface_after_redraw_fallback(prev_surface_size);
                    return false;
                }
                PrimingRedrawAction::RenderAndPoll => {}
            }
        }
        let Some(w) = self.win.as_mut() else { return false };
        let effects = step(
            &mut w.native.resize_sync.seq,
            &mut w.native.resize_sync.state,
            Event::Redraw,
        );
        let mut handled = false;
        for effect in effects {
            if let Effect::RenderDragFrame { size } = effect {
                if self.execute_render_drag_frame(size) {
                    self.a11y_turn.note_drawn(self.frame_reports.last_seq());
                    handled = true;
                } else {
                    self.reconfigure_surface_after_redraw_fallback(prev_surface_size);
                }
            } else {
                self.apply_resize_sync_effect(effect);
            }
        }
        handled
    }

    /// Called from `submit_and_present_window` once a post-drag normal D3D12 flip-model frame has
    /// been presented and waited on.
    #[doc(hidden)] pub fn finish_resize_sync_exit_frame(&mut self, completed: bool) {
        if !self.resize_sync_enabled() || !self.win.as_ref().is_some_and(|w| w.native.resize_sync.is_leaving()) {
            return;
        }
        let event = if completed { Event::ExitFrameCompleted } else { Event::DeviceLost };
        self.drive_resize_sync(event);
    }

    /// Feeds a lifecycle event (`DeviceLost`, `Handover`, `Hide`, `Destroy`) into the drag state
    /// machine and executes its cleanup effects.
    #[doc(hidden)] pub fn on_resize_sync_event(&mut self, event: Event) {
        if !self.resize_sync_enabled() && self.win.as_ref().is_none_or(|w| w.native.resize_sync.state == State::Idle) {
            return;
        }
        self.drive_resize_sync(event);
    }

    fn resize_sync_needs_frame(&self) -> bool {
        let rt = self.app.rt();
        let now = crate::time::now();
        let redraw_again = self
            .win
            .as_ref()
            .is_some_and(|w| matches!(w.redraw.get(), Redraw::Wants | Redraw::PaintingAgain));
        redraw_again
            || !self.idle
            || rt.animating
            || self.app.compositor_animating()
            || rt.stale()
            || rt.live_pending()
            || rt.text.async_fallbacks_ready()
            || rt.has_pending_input()
            || rt.has_pending_frame_captures()
            || rt.has_pending_after_presented()
            || rt.host.window_frame.is_some()
            || self.has_trace_frames()
            || self.poll_deadline().is_some_and(|d| d <= now)
    }
}
