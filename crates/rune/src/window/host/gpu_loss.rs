//! Host-side `GpuLossPolicy::Terminal` state, guard points, same-device surface recreation,
//! frozen-window teardown, and one-shot `AppSpec::poll` wake handling.

use std::sync::{Arc, Weak};

use winit::event::{ElementState, KeyEvent, WindowEvent};
use winit::event_loop::ActiveEventLoop;
use winit::keyboard::ModifiersState;

use super::Host;
use super::create::set_window_alpha;
use crate::window::DriverBridge;
use crate::app::{Activation, WindowRequest};
use crate::render::loss_latch::{GpuFailureKind, GpuLossPolicy, TerminalLoss};
use crate::render::SurfaceSetupError;
use crate::window::chrome;
use crate::window::file_drop::FileDrop;
use crate::window::keys::map_key_event;
use crate::window::state::MinimizeEvent;
use crate::window::surface::{
    BackoffEvent, SurfaceParams, alpha_pass, configure_surface, drawable_size, effective_srgb_blend_for_config, max_surface_dim,
};

/// Field-split helper clearing cached per-window GPU residency when another `Host` field is borrowed.
pub(in crate::window) fn clear_gpu_residency_fields(
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
    lost_epoch: Option<u64>,
) {
    let wid = rt.residency_window_id();
    rt.set_gpu_residency(None);
    rt.set_gpu_resource_usage(None);
    handle.sync_gpu_snapshots(None, None);
    crate::render::residency::remove_window_residency(wid);
    if let Some(epoch) = lost_epoch {
        crate::render::residency::purge_lost_device_epoch(epoch);
    }
}

/// Publishes both [`crate::render::WindowResidency`] and [`crate::render::GpuResourceUsage`]
/// snapshots into `rt`, `handle`, and the process-wide residency ledger, with the window's
/// `LayerSurfaces` breakdown from the same walk when it asked for one.
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
pub(in crate::window) fn publish_gpu_snapshots(
    renderer: &crate::render::Renderer,
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
) {
    let wid = rt.residency_window_id();
    let sample = renderer.residency_sample(
        wid,
        Some(&rt.text.atlas),
        Some(&rt.images),
        handle.residency_detail(),
    );
    let usage = renderer.gpu_resource_usage_for(wid);
    rt.set_gpu_residency(Some(sample.residency()));
    rt.set_gpu_resource_usage(Some(usage));
    handle.sync_gpu_snapshots(Some(sample), Some(usage));
    crate::render::residency::publish_window_residency(sample.residency());
}

/// Publishes per-frame residency and GPU resource snapshots when opt-in tracking is enabled, with
/// the window's `LayerSurfaces` breakdown from the same walk when it asked for one.
pub(in crate::window) fn publish_frame_gpu_snapshots_if_enabled(
    renderer: &crate::render::Renderer,
    rt: &crate::runtime::RuntimeCore,
    handle: &crate::window::handle::WindowHandle,
) {
    let wid = rt.residency_window_id();
    if let Some(sample) = crate::render::residency::publish_frame_residency_if_enabled(
        renderer,
        wid,
        &rt.text.atlas,
        &rt.images,
        handle.residency_detail(),
    ) {
        let usage = renderer.gpu_resource_usage_for(wid);
        rt.set_gpu_residency(Some(sample.residency()));
        rt.set_gpu_resource_usage(Some(usage));
        handle.sync_gpu_snapshots(Some(sample), Some(usage));
    }
}

/// The wake hook a window registers on its terminal latch: publishes the first failure reason
/// into `SharedCore::window_error` before waking the event loop, so `AppHandle::window_error()` is
/// already populated when `AppSpec::poll` runs.
pub(in crate::window) fn publish_and_wake(
    shared: Arc<crate::app::SharedCore>,
    waker: crate::runtime::Waker,
) -> impl Fn(&str) + Send + Sync + 'static {
    let shared = Arc::downgrade(&shared);
    move |reason| {
        if let Some(shared) = shared.upgrade() {
            shared.set_window_error(Some(reason.to_owned()));
        }
        waker();
    }
}

/// Per-window one-shot device-loss wake registration under [`GpuLossPolicy::Recover`].
///
/// Under [`GpuLossPolicy::Terminal`], the window's [`TerminalLoss`] latch already wakes the event
/// loop, so `RecoverLossWake` registers nothing. Binding a new device, hiding or closing the
/// window, releasing or parking the GPU, or dropping the host drops the prior [`RecoverWake`]
/// guard so closed, hidden, or dropped windows never receive spurious wakes from a shared pooled
/// [`Gpu`](crate::render::Gpu).
pub(in crate::window) struct RecoverLossWake {
    shared: Weak<crate::app::SharedCore>,
    hook: Option<crate::render::RecoverWake>,
}

impl RecoverLossWake {
    pub(in crate::window) fn new(shared: &Arc<crate::app::SharedCore>) -> Self {
        Self {
            shared: Arc::downgrade(shared),
            hook: None,
        }
    }

    /// Replaces any prior hook: registers a one-shot `SharedCore::wake_app` hook on `gpu` when
    /// `active` (the window is shown) and the policy is [`GpuLossPolicy::Recover`].
    pub(in crate::window) fn bind(
        &mut self,
        active: bool,
        terminal_loss: &TerminalLoss,
        gpu: &crate::render::Gpu,
    ) {
        self.hook = None;
        if !active || terminal_loss.is_terminal() {
            return;
        }
        let shared = self.shared.clone();
        self.hook = Some(gpu.add_recover_wake(Arc::new(move || {
            if let Some(shared) = shared.upgrade() {
                shared.wake_app();
            }
        })));
    }

    /// Unregisters any active wake hook from the previously bound device.
    pub(in crate::window) fn disconnect(&mut self) {
        self.hook = None;
    }

    #[cfg(test)]
    pub(in crate::window) fn is_armed(&self) -> bool {
        self.hook.is_some()
    }
}

impl Host {
    /// Synchronizes this window's `Recover` device-loss wake hook with its current visibility and
    /// installed GPU: registered only while shown under `Recover` with a live `self.gpu`.
    pub(in crate::window) fn sync_recover_wake(&mut self) {
        match self.gpu.as_ref() {
            Some((gpu, _)) if self.life.shown() => {
                self.recover_wake.bind(true, &self.terminal_loss, gpu);
            }
            _ => self.recover_wake.disconnect(),
        }
    }
    #[inline]
    pub(in crate::window) fn is_terminal_gpu_policy(&self) -> bool {
        self.terminal_loss.is_terminal()
    }

    #[inline]
    pub(in crate::window) fn gpu_loss_failed(&self) -> bool {
        self.terminal_loss.is_failed()
    }

    /// Samples the active GPU (including Windows D3D12 removal) and ensures terminal GPU teardown
    /// has run if the latch tripped. Returns `true` when this host is permanently latched.
    ///
    /// Fast path for `GpuLossPolicy::Recover`: single branch, zero atomics, returns `false`.
    /// Marks that the frame's `wgpu::SurfaceTexture` has been consumed by `queue.present` or
    /// dropped, running any deferred terminal GPU teardown now that no texture is outstanding.
    #[inline]
    pub(in crate::window) fn note_frame_texture_released(&mut self) {
        if self.terminal_loss.texture_released() {
            self.enter_terminal_gpu_loss();
        }
    }

    /// Debug self-check at every surface teardown or reconfiguration point: no `SurfaceTexture`
    /// acquired from this window's surface may still be alive.
    #[inline]
    pub(in crate::window) fn assert_no_live_frame_texture(&self) {
        debug_assert!(
            std::thread::panicking() || !self.terminal_loss.has_live_texture(),
            "surface teardown or reconfiguration while a SurfaceTexture is still alive",
        );
    }

    pub(in crate::window) fn poll_gpu_loss(&mut self) -> bool {
        if self.terminal_loss.sample(self.gpu.as_ref().map(|(gpu, _)| &**gpu)) {
            self.request_terminal_teardown();
            return true;
        }
        false
    }

    /// Records terminal teardown in the frame-teardown state machine: tears down immediately when
    /// `Idle`, or defers teardown until `note_frame_texture_released()` when a `SurfaceTexture`
    /// is currently alive on the stack.
    fn request_terminal_teardown(&mut self) {
        if let Some(reason) = self.terminal_loss.reason() {
            self.shared.set_window_error(Some(reason));
        }
        if self.terminal_loss.loss_noticed() {
            self.enter_terminal_gpu_loss();
        }
    }

    /// Polls `gpu.device` once under `Terminal` so any synchronous validation or device-lost
    /// callback produced by encoding or submission runs before the next GPU boundary.
    /// Treats `PollFailed::Lost` (including wgpu 30's caught `Error in Device::poll` panic) as a
    /// real device loss rather than silently discarding it.
    pub(in crate::window) fn poll_device_for_terminal_loss(&mut self) -> bool {
        if !self.terminal_loss.is_terminal() {
            return false;
        }
        self.terminal_loss.poll_device(self.gpu.as_ref().map(|(gpu, _)| &**gpu));
        self.poll_gpu_loss()
    }

    /// Latches a terminal GPU failure (preserving any earlier first reason) and runs terminal
    /// teardown immediately. Only real `DeviceLost`/`DeviceRemoved` marks the shared `Gpu` lost;
    /// window-local `SurfaceFailed`/`InitFailed`/`UncapturedError` leave a healthy shared `Gpu`
    /// usable by sibling `Recover` windows.
    pub(in crate::window) fn latch_loss_latch(&mut self, kind: GpuFailureKind, reason: impl Into<String>) {
        if !self.terminal_loss.is_terminal() {
            return;
        }
        self.terminal_loss.record(self.gpu.as_ref().map(|(gpu, _)| &**gpu), kind, reason);
        self.request_terminal_teardown();
    }

    /// Single place carrying out the after-latch transition on a `GpuLossPolicy::Terminal` window:
    /// keeps an already-open window open and closable on its last presented picture (`self.win`
    /// stays `Some`, `self.life` stays `Shown`), drops its surface, GPU, and compositor GPU
    /// resources (`release_compositor_gpu`), clears `gpu_pool` if pointing at the failed GPU,
    /// stops pacing/timers/redraws, and cancels active input state without hiding the window.
    pub(in crate::window) fn enter_terminal_gpu_loss(&mut self) {
        self.assert_no_live_frame_texture();
        if let Some(reason) = self.terminal_loss.reason() {
            self.shared.set_window_error(Some(reason));
        }
        if self.terminal_loss.enter() {
            return;
        }
        if let Some((gpu, _)) = self.gpu.as_ref() {
            self.terminal_loss.detach_gpu(gpu);
            if gpu.is_lost() && self.gpu_pool.borrow().upgrade().is_some_and(|p| Arc::ptr_eq(&p, gpu)) {
                *self.gpu_pool.borrow_mut() = Weak::default();
            }
        } else if self.gpu_pool.borrow().upgrade().is_some_and(|p| p.is_lost()) {
            *self.gpu_pool.borrow_mut() = Weak::default();
        }
        #[cfg(target_os = "windows")]
        self.on_resize_sync_event(crate::window::win32::resize_sync::Event::DeviceLost);
        if let Some(w) = self.win.as_mut() {
            w.stop_pacing();
            w.backoff_step(BackoffEvent::Lapsed);
            w.alpha = None;
            w.corners = None;
            w.presented = None;
            w.damage.reset();
            w.surface_ok = false;
            #[cfg(target_os = "macos")]
            { w.native.prime.stop(); w.reset_launch_display(); w.native.slot_wake.detach_surface(w.surface.as_ref()); }
            #[cfg(target_os = "windows")]
            {
                #[cfg(feature = "windows-system-material")]
                {
                    let native = &mut w.native;
                    native.materials.on_device_loss(native.mode.handover_mut());
                }
                w.native.video_layers.release(w.native.mode.handover());
                w.native.slot.reset();
                let _ = w.native.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            }
            #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
            let _ = w.native.poll_pace.step(crate::window::poll_pace::PollPaceEvent::Reset);
            drop(w.surface.take());
        }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        {
            self.cancel_wayland_activation();
            self.flush_wayland_external_links(None);
        }
        self.reset_frame_presented();
        self.recover_wake.disconnect();
        let lost_epoch = self.gpu.as_ref().map(|(_, r)| r.device_key().as_u64());
        self.clear_gpu_residency(lost_epoch);
        self.gpu = None;
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
        }
        self.retire.clear();
        self.app.release_compositor_gpu();
        #[cfg(any(test, target_os = "macos"))]
        { self.app.rt_mut().paint.set_native_materials(false); self.app.rt_mut().paint.set_native_dot_cycles(false); }
        #[cfg(target_os = "macos")]
        if let Some(w) = &mut self.win { w.native.dot_cycles.detach_all(); }
        #[cfg(any(test, all(target_os = "windows", feature = "windows-system-material")))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);

        // Cancel active input state (`wind_down` without hiding the window or changing `life`).
        self.app.rt_mut().keys_lost();
        self.secure_input.set(false);
        self.ime.clear();
        if let Some(w) = &self.win { w.window.set_ime_allowed(false); }
        self.app.set_live_visible(false);
        self.app.rt_mut().cancel_timer_frame();
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.share_cancel();
        self.app.user_presence_cancel();
        self.app.frame_capture_cancel(crate::CaptureError::DeviceLost);
        self.cancel_window_after_presented();
        self.app.rt_mut().cancel_pointer();
        self.files = FileDrop::default();
        if let Some(w) = &mut self.win {
            w.apply_pointer_lock_core(self.app.rt_mut(), false);
            w.reset_cursor_core(self.app.rt());
        }
        self.mods = ModifiersState::empty();
        self.idle = true;
        self.reset_frame_hold();
    }

    /// Clears cached per-window GPU residency across `rt`, `native_handle`, and the global ledger,
    /// purging `lost_epoch` when the torn-down GPU device was lost.
    pub(in crate::window) fn clear_gpu_residency(&self, lost_epoch: Option<u64>) {
        clear_gpu_residency_fields(self.app.rt(), &self.native_handle, lost_epoch);
    }

    /// Applies queued [`crate::Tx::release_damage_copy`] requests and fulfills on-demand
    /// [`crate::Tx::read_gpu_resources`] callbacks against this host's live renderer.
    pub(in crate::window) fn apply_gpu_resource_requests(&mut self) {
        if self.app.rt_mut().take_release_damage_copy()
            && let Some((_, renderer)) = &mut self.gpu
        {
            renderer.release_damage_copy();
        }
        if !self.app.rt().has_pending_gpu_resource_reads() {
            return;
        }
        let usage = self.gpu.as_ref().map(|(_, renderer)| {
            renderer.gpu_resource_usage_for(self.app.rt().residency_window_id())
        });
        self.app.rt().set_gpu_resource_usage(usage);
        self.native_handle.set_gpu_resource_usage(usage);
        if self.app.driver(|rt, app| rt.deliver_gpu_resource_reads(app, usage))
            && let Some(w) = self.shown_win()
        {
            w.request_redraw();
        }
    }

    /// Drains updates, runs one `AppSpec::poll` (`poll_hidden`, no view rebuild/layout/draw) when
    /// woken, and applies non-GPU shell requests (`Tx::set_title`, `close_window`, `quit`,
    /// `set_color_scheme`, clipboard) while latched—never requesting a redraw or creating a GPU.
    pub(in crate::window) fn drain_terminal(&mut self, event_loop: &ActiveEventLoop, wake: bool) {
        let _ = self.clipboard.receive_core(self.app.rt_mut());
        let _ = self.frame_capture.receive_core(self.app.rt_mut());
        let _ = self.app.popup_answer(&mut self.popup) | self.file_dialog.answer_core(self.app.rt_mut());
        let (requests, _, _) = self.app.drain_window(&self.shortcuts, &mut self.menus);
        if self.app.rt().has_pending_frame_captures() {
            self.app.frame_capture_cancel(crate::CaptureError::DeviceLost);
        }
        if self.app.rt().has_pending_after_presented() || !self.after_presented.is_empty() {
            self.cancel_window_after_presented();
        }
        self.apply_gpu_resource_requests();
        let _ = self.app.rt_mut().take_hold_frame();
        self.reset_frame_hold();
        self.clipboard.flush_core(self.app.rt_mut());
        if let Some(after) = requests.quit {
            self.quit_from(event_loop, after);
            return;
        }
        #[cfg(target_os = "macos")]
        if let Some(visible) = requests.dock {
            crate::platform::macos::set_dock_icon(visible);
        }
        if let Some(scheme) = requests.color_scheme {
            self.set_app_color_scheme(scheme);
        }
        if wake && !event_loop.exiting() {
            // Run `AppSpec::poll` even while `self.shown_win().is_some()` so the app can read
            // `AppHandle::window_error()`, update the window title, or quit with zero drawing.
            let _ = self.app.poll_hidden();
            self.clipboard.flush_core(self.app.rt_mut());
        }
        if let Some(position) = requests.position { self.set_position(event_loop, position); }
        if let Some(position) = requests.logical_position { self.set_logical_position(event_loop, position); }
        if let Some(place) = requests.place { self.place(event_loop, place); }
        if let Some(request) = requests.window {
            match request {
                WindowRequest::Close | WindowRequest::Hide => self.window_request(event_loop, request),
                // Refused permanently once latched.
                WindowRequest::Show | WindowRequest::Open(_) => {}
            }
        }
        if requests.activation == Some(Activation::Focus) { self.focus(event_loop); }
        if requests.activation == Some(Activation::Minimize) {
            self.app.rt_mut().minimize_step(MinimizeEvent::Asked);
        }
        self.shell(event_loop);
        self.idle = true;
    }

    /// Handles `WindowEvent::KeyboardInput` while latched: never delivers keys to app view
    /// handlers, while preserving platform close/window-menu shortcuts (`Cmd+W` / `performClose:`
    /// via `native_menu::take_unhandled`, `Alt+F4` close on Windows, and `Alt+Space` window menu).
    pub(in crate::window) fn handle_latched_keyboard(&mut self, event_loop: &ActiveEventLoop, event: &KeyEvent) {
        if event.state != ElementState::Pressed {
            return;
        }
        let Some(l) = self.win.as_ref() else { return };
        let logical = map_key_event(event, self.mods);
        let unhandled = crate::native_menu::take_unhandled(logical.as_ref())
            .or_else(|| super::events::window_key_fallback(logical.as_ref(), &l.window))
            .filter(|u| u.fires_on(event.repeat));
        match unhandled {
            Some(crate::runtime::Unhandled::Close) => self.close_requested(event_loop),
            Some(crate::runtime::Unhandled::Minimize) => self.minimize(),
            Some(crate::runtime::Unhandled::Menu(run)) => run(),
            Some(crate::runtime::Unhandled::WindowMenu) => {
                if let Some(w) = self.shown_win() {
                    chrome::window_menu(&w.window, crate::runtime::WindowMenu::Keyboard, None);
                }
            }
            None => {}
        }
    }

    /// Same-device surface recreation under `GpuLossPolicy::Terminal` when the GPU device itself
    /// is still healthy (`!gpu.is_lost() && !latch.is_failed()`) and only the surface failed.
    /// Keeps the exact same `Gpu`, `DeviceKey`, and `Renderer` without calling
    /// `release_compositor_gpu()`. Latches permanently if recreation or `configure_checked` fails.
    #[allow(unsafe_code)]
    pub(in crate::window) fn recreate_surface_same_device(&mut self) -> bool {
        self.assert_no_live_frame_texture();
        if self.poll_gpu_loss() {
            return false;
        }
        let (minimized, raw_inner) = self.win.as_ref().map_or((false, (0, 0)), |w| {
            let s = w.window.inner_size();
            (w.minimized(), (s.width, s.height))
        });
        match crate::window::host::create::recovery_gate(self.life.finished(), self.win.is_some(), minimized, raw_inner) {
            crate::window::host::create::RecoveryGate::Cancelled => return false,
            crate::window::host::create::RecoveryGate::Suspended => {
                if let Some(w) = self.win.as_mut() { w.surface_ok = false; w.backoff_step(BackoffEvent::Lapsed); }
                return false;
            }
            crate::window::host::create::RecoveryGate::Proceed => {}
        }
        let (Some(w), Some((gpu, _))) = (self.win.as_mut(), self.gpu.as_ref()) else {
            self.latch_loss_latch(GpuFailureKind::DeviceLost, "the GPU device is gone");
            return false;
        };
        if gpu.is_lost() {
            self.latch_loss_latch(GpuFailureKind::DeviceLost, "the GPU device was lost");
            return false;
        }
        let window = w.window.clone();
        w.alpha = None;
        w.corners = None;
        w.presented = None;
        w.damage.reset();
        #[cfg(target_os = "windows")]
        let lost_topmost = {
            let invalid = !w.native.mode.is_handover_valid();
            if invalid {
                #[cfg(feature = "windows-system-material")]
                { let native = &mut w.native; native.materials.on_device_loss(native.mode.handover_mut()); }
                { let native = &mut w.native; native.video_layers.release(native.mode.handover()); }
            }
            w.native.slot.reset();
            invalid.then(|| w.native.mode.handover().map(crate::platform::win32::dcomp_handover::Handover::topmost)).flatten()
        };
        #[cfg(target_os = "macos")]
        w.native.slot_wake.detach_surface(w.surface.as_ref());
        drop(w.surface.take());
        #[cfg(target_os = "windows")]
        let visual_res: Result<Option<*mut std::ffi::c_void>, String> = if let Some(topmost) = lost_topmost {
            drop(w.native.mode.take_handover());
            crate::platform::win32::hwnd(&window)
                .ok_or_else(|| "window has no Win32 HWND".to_owned())
                .and_then(|hwnd| crate::platform::win32::dcomp_handover::Handover::new_with_topmost(hwnd as isize, topmost))
                .map(|handover| { let v = handover.visual(); w.native.mode.install_rebinding(handover); Some(v) })
        } else {
            Ok(w.native.mode.visual())
        };
        let surface_res = {
            #[cfg(target_os = "windows")]
            match visual_res {
                Ok(Some(visual)) => {
                    // SAFETY: `w.native.mode` keeps the visual's `Handover` alive with this surface.
                    unsafe { gpu.instance.create_surface_unsafe(wgpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }
                        .map_err(|e| e.to_string())
                }
                Ok(None) => gpu.instance.create_surface(window.clone()).map_err(|e| e.to_string()),
                Err(err) => Err(err),
            }
            #[cfg(not(target_os = "windows"))]
            gpu.instance.create_surface(window.clone()).map_err(|e| e.to_string())
        };
        let surface = match surface_res {
            Ok(s) => s,
            Err(err) => {
                self.latch_loss_latch(GpuFailureKind::SurfaceFailed, format!("could not recreate surface: {err}"));
                return false;
            }
        };
        let raw_size = window.inner_size();
        let prev = self.win.as_ref().map(|w| (w.config.width, w.config.height));
        let srgb_blend = self.app.rt().srgb_blend();
        let params = SurfaceParams {
            srgb_blend,
            frame_callback_paced: self.wayland,
            wide_color: self.wide_color,
            wide_color_blend: self.wide_color_blend,
            vsync: self.vsync,
            frame_latency: crate::window::window_frame_latency(self.frame_latency, &window),
            prewarm_effects: self.prewarm_effects,
        };
        let transparent = self.options.transparent;
        let client_frame = self.client_frame(&window);
        let setup = || -> Result<wgpu::SurfaceConfiguration, SurfaceSetupError> {
            let Some((gpu, _)) = self.gpu.as_ref() else {
                return Err(SurfaceSetupError::unsupported("the GPU device is gone"));
            };
            let size = drawable_size(prev, (raw_size.width, raw_size.height), max_surface_dim(Some(gpu)));
            let (config, ()) = configure_surface(
                gpu, &surface, size, &params, "the GPU adapter can't present to this window",
                |config, translucent| {
                    set_window_alpha(config, gpu, transparent, client_frame, translucent);
                    Ok(())
                },
                || "the window's GPU surface refused its configuration".to_owned(),
            )?;
            Ok(config)
        };
        let config = match setup() {
            Ok(cfg) => {
                self.meter.configured();
                cfg
            }
            Err(err) => {
                drop(surface);
                let kind = if err.kind == crate::gpu::fallback::Failure::DeviceLost {
                    GpuFailureKind::DeviceLost
                } else {
                    GpuFailureKind::SurfaceFailed
                };
                self.latch_loss_latch(kind, err.message);
                return false;
            }
        };
        if self.poll_gpu_loss() {
            drop(surface);
            return false;
        }
        let effective_srgb_blend = effective_srgb_blend_for_config(&config, srgb_blend);
        if effective_srgb_blend != srgb_blend {
            self.app.rt_mut().set_srgb_blend(effective_srgb_blend);
        }
        if let Some((_, renderer)) = self.gpu.as_mut() {
            renderer.set_srgb_blend(effective_srgb_blend);
        }
        let target_format = crate::window::blend_target(config.format, effective_srgb_blend);
        let alpha = self.gpu.as_ref().and_then(|(gpu, _)| alpha_pass(gpu, transparent, &config, target_format));
        #[cfg(target_os = "macos")]
        crate::platform::macos::pin_contents(&surface, self.macos_window.color_space, crate::window::wide_color_space_of(&config), self.resize_anchor);
        #[cfg(target_os = "macos")]
        let present = self.win.as_ref()
            .and_then(|w| w.native.present_log.clone())
            .and_then(|log| crate::frame::present_time::metal::LayerHook::attach(&surface, log));
        let Some(w) = self.win.as_mut() else { return false };
        w.surface = Some(surface);
        w.config = config;
        #[cfg(x11)]
        w.clear_pending_surface_resize();
        w.surface_ok = true;
        w.bump_swap_generation();
        w.alpha = alpha;
        w.backoff_step(BackoffEvent::Lapsed);
        w.damage.reset();
        #[cfg(target_os = "windows")]
        {
            let vendor = self.gpu.as_ref().map_or(0, |(gpu, _)| gpu.adapter.get_info().vendor);
            w.native.video_layers.hold_premultiplied(
                crate::window::win32::handover::hold_premultiplied(transparent, vendor, w.config.alpha_mode),
            );
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            w.native.mode.rebind();
        }
        #[cfg(target_os = "macos")]
        { w.native.present = present; w.native.prime.stop(); w.native.launch_drawables = crate::window::surface::LaunchDrawables::Steady; w.reset_launch_display(); w.reset_present_drain(); w.native.copy_src.reset(); w.note_surface_configured(); }
        self.sync_window_backdrop(true);
        true
    }
}

/// Pure policy decision for `Host::replace_lost_surface` (testable without a window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum LostSurfaceAction {
    /// Everything is healthy and configured: proceed to draw.
    Healthy,
    /// Default `GpuLossPolicy::Recover`: run bounded Chromium-style `SurfaceRetries` / `reattach`.
    Recover,
    /// `GpuLossPolicy::Terminal`, device healthy, surface missing/unconfigured: recreate surface
    /// on the exact same `Gpu`/`DeviceKey`/`Renderer` without calling `release_compositor_gpu`.
    RecreateSurfaceSameDevice,
    /// `GpuLossPolicy::Terminal`, device lost or latch already tripped: latch permanently and stop.
    LatchTerminal,
}

pub(in crate::window) const fn decide_lost_surface(
    policy: GpuLossPolicy,
    latch_failed: bool,
    gpu_lost: bool,
    surface_missing: bool,
) -> LostSurfaceAction {
    match policy {
        GpuLossPolicy::Recover => {
            if !gpu_lost && !surface_missing {
                LostSurfaceAction::Healthy
            } else {
                LostSurfaceAction::Recover
            }
        }
        GpuLossPolicy::Terminal => {
            if latch_failed || gpu_lost {
                LostSurfaceAction::LatchTerminal
            } else if surface_missing {
                LostSurfaceAction::RecreateSurfaceSameDevice
            } else {
                LostSurfaceAction::Healthy
            }
        }
    }
}

/// Classification of a `WindowEvent` while a `GpuLossPolicy::Terminal` window is latched and open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum LatchedEvent {
    Close,
    ModifiersChanged(ModifiersState),
    Keyboard,
    Drop,
}

pub(in crate::window) fn classify_latched_window_event(event: &WindowEvent) -> LatchedEvent {
    match event {
        WindowEvent::CloseRequested => LatchedEvent::Close,
        WindowEvent::ModifiersChanged(m) => LatchedEvent::ModifiersChanged(m.state()),
        WindowEvent::KeyboardInput { is_synthetic: false, .. } => LatchedEvent::Keyboard,
        _ => LatchedEvent::Drop,
    }
}

/// Pure policy decision for a `WakeEvent` while a `GpuLossPolicy::Terminal` window is latched.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::window) enum LatchedWakeAction {
    DrainApp,
    CloseOrHide,
    NonGpuShell,
    Drop,
}

pub(in crate::window) fn classify_latched_wake_event(event: &crate::window::WakeEvent) -> LatchedWakeAction {
    use crate::window::WakeEvent;
    match event {
        WakeEvent::App(_) => LatchedWakeAction::DrainApp,
        WakeEvent::Window(_, WindowRequest::Close | WindowRequest::Hide) => LatchedWakeAction::CloseOrHide,
        WakeEvent::Focus(_)
        | WakeEvent::Flash(_, _)
        | WakeEvent::Position(_, _)
        | WakeEvent::LogicalPosition(_, _)
        | WakeEvent::OuterFrame(_, _, _)
        | WakeEvent::Zoom(_)
        | WakeEvent::Place(_, _)
        | WakeEvent::Level(_, _)
        | WakeEvent::ExcludeFromCapture(_, _)
        | WakeEvent::ColorScheme(_, _)
        | WakeEvent::ResizeAnchor(_, _)
        | WakeEvent::SizeLimits(_, _)
        | WakeEvent::AspectRatio(_, _)
        | WakeEvent::KeepAwake(_, _)
        | WakeEvent::Opacity(_, _) => LatchedWakeAction::NonGpuShell,
        _ => LatchedWakeAction::Drop,
    }
}

/// Pure policy decision for a Windows/Linux CPU-first background GPU handover failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code, reason = "the CPU-first handover that reads it is Windows'"))]
pub(in crate::window) enum HandoverFailureAction {
    /// `GpuLossPolicy::Recover`: retry up to `max_tries` times on CPU, then stay on CPU.
    RetryOrStayOnCpu { retry: bool },
    /// `GpuLossPolicy::Terminal`: latch `InitFailed` immediately (no retries, no CPU fallback).
    LatchTerminal,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code, reason = "the CPU-first handover that reads it is Windows'"))]
pub(in crate::window) const fn decide_handover_failure(
    policy: GpuLossPolicy,
    tries: u8,
    max_tries: u8,
) -> HandoverFailureAction {
    match policy {
        GpuLossPolicy::Terminal => HandoverFailureAction::LatchTerminal,
        GpuLossPolicy::Recover => HandoverFailureAction::RetryOrStayOnCpu { retry: tries < max_tries },
    }
}

/// Whether a visible `GpuLossPolicy::Recover` window on Wayland paints at the end of an
/// event-loop turn (`SurfaceRetries::recovery_paint_due`): after a GPU loss following
/// `Window::pre_present_notify`, winit may withhold `RedrawRequested` while waiting for a
/// compositor frame callback that the lost present never commits.
pub(in crate::window) fn recovery_paint_eligible(
    wayland: bool,
    life: crate::window::state::Life,
    recover: bool,
    cpu_draws: bool,
    exiting: impl FnOnce() -> bool,
    due: impl FnOnce() -> bool,
    minimized: impl FnOnce() -> bool,
) -> bool {
    wayland && life.uncovered() && recover && !cpu_draws && !exiting() && due() && !minimized()
}

impl Host {
    /// Paints a visible Wayland `GpuLossPolicy::Recover` window at turn end while its device is
    /// lost or a replacement has not yet presented and no backoff is pending, so recovery does
    /// not stall behind an unfulfilled `wl_surface.frame` callback armed by `pre_present_notify`.
    pub(super) fn paint_wayland_recovery_if_due(
        &mut self,
        event_loop: &ActiveEventLoop,
        now: crate::time::Instant,
    ) {
        let Some(w) = &self.win else { return };
        #[cfg(target_os = "linux")]
        let cpu_draws = w.native.mode.cpu_draws();
        #[cfg(not(target_os = "linux"))]
        let cpu_draws = false;
        if recovery_paint_eligible(
            self.wayland,
            self.life,
            !self.is_terminal_gpu_policy(),
            cpu_draws,
            || event_loop.exiting(),
            || {
                w.surface_retries.recovery_paint_due(
                    self.gpu.as_ref().is_some_and(|(gpu, _)| gpu.is_lost()),
                    w.backoff.waiting(now),
                )
            },
            || w.minimized(),
        ) {
            self.paint(event_loop);
            self.publish();
        }
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown_retained_present();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        self.notify_window_released();
        self.recover_wake.disconnect();
        self.terminal_loss.disconnect_wake();
        // Drop the surface, compositor holds, readbacks, and renderers before polling any shared
        // device still kept alive by another window or overlay so the window's last submission
        // retires without blocking on the GPU or waiting for another window to submit.
        self.release_gpu_for_drop(|gpu| {
            rune_gpu::health::poll(&gpu.device, wgpu::PollType::Poll).ok();
        });
    }
}

#[cfg(test)]
#[path = "gpu_loss_tests.rs"]
mod tests;
