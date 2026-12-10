//! Windows opt-in synchronized drag resize (`RUNE_RESIZE_SYNC=1`).
//!
//! Off by default until verified visually on a live Windows 11 display. With `RUNE_RESIZE_SYNC`
//! unset or `0`, every Windows window stays on its normal DirectComposition flip-model path with
//! zero D3D11 devices, zero shared textures, zero second swap chains, and unchanged `Slot`
//! behaviour.
//!
//! When opted in on an opaque app window with a settled Rune-owned DirectComposition `Handover`,
//! resizing inside `WM_ENTERSIZEMOVE..WM_EXITSIZEMOVE` renders drag frames off screen into a
//! capacited 2-slot D3D12 shared texture ring synchronized via shared fences into a D3D11
//! `DXGI_SWAP_EFFECT_DISCARD` copy-model HWND swap chain presented inside `WM_PAINT`
//! (`BeginPaint`/`EndPaint`), with zero presents to the hidden D3D12 composition swap chain
//! during the drag. On `WM_EXITSIZEMOVE`, one normal D3D12 flip-model frame is presented and
//! completed before re-attaching DirectComposition and releasing all drag GPU resources (shared
//! textures, D3D11 copy-model swap chain, shared fences, and the D3D11 device).

use winit::dpi::PhysicalSize;
use winit::event_loop::ActiveEventLoop;
use winit::window::Window;

mod frame;
pub(crate) mod gpu;
pub(crate) mod machine;
mod present;

#[cfg(test)]
mod entry_tests;
#[cfg(test)]
mod preprime_tests;
#[cfg(test)]
mod tests;

use frame::DragFramePhase;
use gpu::{DragDevice, DragSeam, DragSlot, DragTargetRing, SharedDragTarget};
pub(crate) use machine::{DETACH_DWM_FRAMES, Effect, Eligibility, Event, State, step, valid_rects};
use present::{DxgiDragSwapChain, Win32DragSeam};

use crate::machine::Seq;
use crate::render::Gpu;
use crate::time::Instant;
use crate::window::WakeEvent;
use crate::window::host::Host;
use crate::window::host::stepping::FrameMove;
use crate::window::resize_sync::{
    PreprimeInputs, PrimingRedrawAction, preprime_target_size, priming_redraw_action,
};
use crate::window::surface::{Redraw, configure, drawable_size, max_surface_dim};
use crate::window::win32::handover::SurfaceMode;

/// Transient D3D11/shared-texture GPU resources owned strictly for the duration of one resize
/// drag and dropped as a unit once steady-state DirectComposition presentation resumes.
///
/// Fields drop in declaration order: the copy-model swap chain and shared render-target ring drop
/// before the D3D11 device they were opened on, and `DragDevice::drop` flushes and trims DXGI so
/// idle windows retain zero D3D11 memory.
struct ActiveDragGpu {
    swap_chain: Option<DxgiDragSwapChain>,
    ring: DragTargetRing,
    device: DragDevice,
}

/// Per-window synchronized drag resize state and transient active-drag GPU resources.
#[derive(Default)]
pub(in crate::window) struct DragResizeSync {
    state: State,
    seq: Seq,
    gpu: Option<ActiveDragGpu>,
    dcomp_detached: bool,
    /// Hidden D3D12 swap-chain size at the start of the active drag, restored on mid-drag
    /// fallback so `Win::resize_surface` never skips `ResizeBuffers`.
    surface_size_before_drag: Option<(u32, u32)>,
    logged_error: bool,
    #[cfg(test)]
    device_creations: u64,
}

impl DragResizeSync {
    /// Whether the window is currently presenting drag frames through the D3D11 copy-model path.
    pub(in crate::window) fn is_dragging(&self) -> bool {
        self.state.is_dragging()
    }

    /// Whether the window is waiting for DWM to compose enough frames before detaching DComp.
    pub(super) fn is_priming(&self) -> bool {
        self.state.is_priming()
    }

    /// DWM composed frame count recorded at the first drag present while priming.
    fn priming_presented_at(&self) -> Option<u64> {
        self.state.priming_presented_at()
    }

    /// Whether the window is waiting for one completed post-drag D3D12 flip-model frame before
    /// re-attaching DirectComposition.
    pub(in crate::window) fn is_leaving(&self) -> bool {
        self.state.is_leaving()
    }

    /// The `Leaving` safety timer deadline, when armed.
    pub(in crate::window) fn deadline(&self) -> Option<Instant> {
        self.state.deadline()
    }

    /// Whether an existing active drag D3D11 device is stale or mismatched against `device` and
    /// must be replaced (so any swap chain opened on it drops first).
    pub(super) fn has_stale_device(&self, device: &wgpu::Device) -> bool {
        self.gpu.as_ref().is_some_and(|g| !g.device.matches(device))
    }

    /// Temporarily removes the active copy-model swap chain so `Win32DragSeam` can borrow it
    /// alongside `&mut DragResizeSync`.
    fn take_swap_chain(&mut self) -> Option<DxgiDragSwapChain> {
        self.gpu.as_mut().and_then(|g| g.swap_chain.take())
    }

    /// Returns the copy-model swap chain to the active drag GPU bundle (or drops it if the bundle
    /// was already released).
    fn put_swap_chain(&mut self, swap_chain: Option<DxgiDragSwapChain>) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.swap_chain = swap_chain;
        }
    }

    /// Ensures a live D3D11 device matching `device` and acquires the next capacited shared
    /// texture slot covering `(size, format)`.
    pub(super) fn ensure_gpu_target(
        &mut self,
        device: &wgpu::Device,
        size: (u32, u32),
        format: wgpu::TextureFormat,
        exact: bool,
    ) -> Result<(&mut DragDevice, usize, &DragSlot), String> {
        if self.gpu.as_ref().is_none_or(|g| !g.device.matches(device)) {
            // Drop any prior swap chain, ring, and D3D11 device before creating a replacement.
            self.gpu = None;
            let drag_device = DragDevice::for_wgpu(device)?;
            #[cfg(test)]
            { self.device_creations += 1; }
            self.gpu = Some(ActiveDragGpu {
                swap_chain: None,
                ring: DragTargetRing::default(),
                device: drag_device,
            });
        }
        let gpu = self.gpu.as_mut().ok_or("drag device missing")?;
        let (idx, slot) = gpu.ring.acquire_slot(device, &gpu.device, size, format, exact)?;
        Ok((&mut gpu.device, idx, slot))
    }

    /// Borrows the live D3D11 device and slot `idx` simultaneously for encode/present.
    pub(super) fn borrow_slot(&mut self, idx: usize) -> Result<(&mut DragDevice, &SharedDragTarget), String> {
        let gpu = self.gpu.as_mut().ok_or("drag device missing")?;
        let slot = gpu.ring.slot(idx).ok_or("shared drag target missing")?;
        Ok((&mut gpu.device, &slot.target))
    }

    /// Records the D3D11 release-fence value after presenting slot `idx`.
    pub(super) fn note_slot_release(&mut self, idx: usize, release_value: u64) {
        if let Some(gpu) = self.gpu.as_mut() {
            gpu.ring.note_release(idx, release_value);
        }
    }

    /// Frees all per-drag GPU resources (the copy-model swap chain, shared render-target ring,
    /// shared fences, and lazily created D3D11 device) so idle windows retain zero drag memory.
    pub(super) fn release_drag_resources(&mut self) {
        self.gpu = None;
        self.surface_size_before_drag = None;
    }

    #[cfg(test)]
    pub(super) fn has_device(&self) -> bool {
        self.gpu.is_some()
    }

    #[cfg(test)]
    pub(super) fn ring_is_empty(&self) -> bool {
        self.gpu.as_ref().is_none_or(|g| g.ring.is_empty())
    }

    #[cfg(test)]
    pub(super) fn ring_allocations(&self) -> u64 {
        self.gpu.as_ref().map_or(0, |g| g.ring.allocations)
    }

    #[cfg(test)]
    pub(super) fn ring_capacity(&self) -> Option<(u32, u32)> {
        self.gpu.as_ref().and_then(|g| g.ring.capacity())
    }

    /// Logs the first fallback error once per window so a broken driver never spams stderr.
    fn log_error_once(&mut self, error: &str) {
        if !self.logged_error {
            self.logged_error = true;
            eprintln!("rune: RUNE_RESIZE_SYNC fell back to normal resize: {error}");
        }
    }
}

impl Host {
    /// Registers the `dpi_drag` size-move wake hook on `window` when `RUNE_RESIZE_SYNC` is on
    /// and the window is opaque.
    pub(in crate::window) fn register_resize_sync(&self, window: &Window) {
        if !self.resize_sync_enabled() || self.options.transparent {
            return;
        }
        let handle = self.native_handle.clone();
        crate::platform::win32::register_resize_sync(window, move || {
            handle.send(WakeEvent::ResizeSync);
        });
    }

    /// Computes the current [`Eligibility`] for this window.
    pub(in crate::window) fn resize_sync_eligibility(&self) -> Eligibility {
        let opt_in = self.resize_sync_enabled();
        let opaque = !self.options.transparent;
        let dxgi_from_visual =
            matches!(Gpu::dx12_swapchain_kind(), wgpu::Dx12SwapchainKind::DxgiFromVisual);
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
            .is_some_and(|(gpu, _)| gpu.adapter.get_info().device_type != wgpu::DeviceType::Cpu);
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
    pub(in crate::window) fn handle_resize_sync_wake(&mut self) {
        self.sync_resize_signals_with(true);
    }

    /// Checks the `Leaving` safety timer on each event-loop turn.
    pub(in crate::window) fn watch_resize_sync(&mut self, now: Instant) {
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
    pub(in crate::window) fn try_handle_drag_resize(
        &mut self,
        size: PhysicalSize<u32>,
        scale: f32,
        event_loop: &ActiveEventLoop,
    ) -> bool {
        if !self.resize_sync_enabled() {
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
    pub(in crate::window) fn try_draw_drag_resize(&mut self) -> bool {
        if !self.resize_sync_enabled() {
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
    pub(in crate::window) fn finish_resize_sync_exit_frame(&mut self, completed: bool) {
        if !self.resize_sync_enabled() || !self.win.as_ref().is_some_and(|w| w.native.resize_sync.is_leaving()) {
            return;
        }
        let event = if completed { Event::ExitFrameCompleted } else { Event::DeviceLost };
        self.drive_resize_sync(event);
    }

    /// Feeds a lifecycle event (`DeviceLost`, `Handover`, `Hide`, `Destroy`) into the drag state
    /// machine and executes its cleanup effects.
    pub(in crate::window) fn on_resize_sync_event(&mut self, event: Event) {
        if !self.resize_sync_enabled() && self.win.as_ref().is_none_or(|w| w.native.resize_sync.state == State::Idle) {
            return;
        }
        self.drive_resize_sync(event);
    }

    fn drive_resize_sync(&mut self, event: Event) {
        let Some(w) = self.win.as_mut() else { return };
        let effects = step(&mut w.native.resize_sync.seq, &mut w.native.resize_sync.state, event);
        for effect in effects {
            self.apply_resize_sync_effect(effect);
        }
    }

    fn drive_resize_sync_preprime(&mut self, event: Event) -> bool {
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

    fn apply_resize_sync_effect(&mut self, effect: Effect) {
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
                    rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
                }
                self.sync_modal_tick();
            }
        }
    }

    /// Applies the drag step viewport, executes `BeginDrag` or `RenderDragFrame`, and rolls back
    /// `l.config` to the hidden D3D12 swap chain's true size if the drag step fails so the normal
    /// fallback path in `Win::resize_surface` always runs `ResizeBuffers`.
    fn try_drag_step_with_rollback(&mut self, size: (u32, u32), scale: f32, begin: bool) -> bool {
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



    fn reconfigure_surface_after_redraw_fallback(&mut self, prev_surface_size: Option<(u32, u32)>) {
        let Some(l) = self.win.as_mut() else { return };
        if prev_surface_size == Some((l.config.width, l.config.height)) {
            return;
        }
        l.presented = None;
        l.damage.reset();
        if let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) {
            let configured = configure(surface, gpu, &l.config);
            l.native.slot.reconfigured(configured.is_ok());
            if let Err(error) = configured {
                eprintln!("rune: a window's surface refused its fallback drag size: {error}");
                l.surface_ok = false;
            } else {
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

    fn execute_render_drag_frame(&mut self, size: (u32, u32)) -> bool {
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
    fn step_priming_frame_presented(&mut self, dwm_frame: Option<u64>) -> bool {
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
        if let (Some(surface), Some((gpu, _))) = (l.surface.as_ref(), self.gpu.as_ref()) {
            let configured = configure(surface, gpu, &l.config);
            l.native.slot.reconfigured(configured.is_ok());
            if let Err(error) = configured {
                eprintln!("rune: a window's surface refused its post-drag size: {error}");
                l.surface_ok = false;
            } else {
                l.bump_swap_generation();
                self.meter.configured();
            }
        }
        l.request_redraw();
        self.sync_modal_tick();
    }
}

/// Commits `drag_size` into `config` only when the drag step succeeded; on failure, restores
/// `config` to `surface_size_before_drag` (the true dimensions of the hidden D3D12 swap chain)
/// so `Win::resize_surface` never mistakes the swap chain as already at `drag_size` and skips
/// `ResizeBuffers`.
pub(super) fn commit_or_rollback_config(
    config: &mut wgpu::SurfaceConfiguration,
    drag_size: (u32, u32),
    surface_size_before_drag: (u32, u32),
    succeeded: bool,
) {
    if succeeded {
        config.width = drag_size.0;
        config.height = drag_size.1;
    } else {
        config.width = surface_size_before_drag.0;
        config.height = surface_size_before_drag.1;
    }
}
