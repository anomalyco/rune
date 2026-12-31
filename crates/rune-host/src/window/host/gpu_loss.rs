//! Host-side `GpuLossPolicy::Terminal` state, guard points, same-device surface recreation,
//! frozen-window teardown, and one-shot `AppSpec::poll` wake handling.

use std::sync::{Arc, Weak};

use winit::keyboard::ModifiersState;

use super::Host;
use super::create::set_window_alpha;
use crate::render::SurfaceSetupError;
use crate::render::loss_latch::{GpuFailureKind, GpuLossPolicy};
use crate::window::DriverBridge;
use crate::window::file_drop::FileDrop;
use crate::window::surface::{
    BackoffEvent, SurfaceParams, alpha_pass, configure_surface, drawable_size, effective_srgb_blend_for_config, max_surface_dim,
};

#[doc(hidden)] pub mod latched;
#[doc(hidden)] pub mod recovery;
mod residency;

#[doc(hidden)] pub use latched::{
    LatchedEvent, LatchedWakeAction, classify_latched_wake_event, classify_latched_window_event,
    publish_and_wake,
};
#[doc(hidden)] pub use recovery::RecoverLossWake;
#[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
#[doc(hidden)] pub use residency::publish_gpu_snapshots;
#[doc(hidden)] pub use residency::{clear_gpu_residency_fields, publish_frame_gpu_snapshots_if_enabled};

impl Host {
    #[inline]
    #[doc(hidden)] pub fn is_terminal_gpu_policy(&self) -> bool {
        self.terminal_loss.is_terminal()
    }

    #[inline]
    #[doc(hidden)] pub fn gpu_loss_failed(&self) -> bool {
        self.terminal_loss.is_failed()
    }

    /// Samples the active GPU (including Windows D3D12 removal) and ensures terminal GPU teardown
    /// has run if the latch tripped. Returns `true` when this host is permanently latched.
    ///
    /// Fast path for `GpuLossPolicy::Recover`: single branch, zero atomics, returns `false`.
    /// Marks that the frame's `wgpu::SurfaceTexture` has been consumed by `queue.present` or
    /// dropped, running any deferred terminal GPU teardown now that no texture is outstanding.
    #[inline]
    #[doc(hidden)] pub fn note_frame_texture_released(&mut self) {
        if self.terminal_loss.texture_released() {
            self.enter_terminal_gpu_loss();
        }
    }

    /// Debug self-check at every surface teardown or reconfiguration point: no `SurfaceTexture`
    /// acquired from this window's surface may still be alive.
    #[inline]
    #[doc(hidden)] pub fn assert_no_live_frame_texture(&self) {
        debug_assert!(
            std::thread::panicking() || !self.terminal_loss.has_live_texture(),
            "surface teardown or reconfiguration while a SurfaceTexture is still alive",
        );
    }

    #[doc(hidden)] pub fn poll_gpu_loss(&mut self) -> bool {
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
    #[doc(hidden)] pub fn poll_device_for_terminal_loss(&mut self) -> bool {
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
    #[doc(hidden)] pub fn latch_loss_latch(&mut self, kind: GpuFailureKind, reason: impl Into<String>) {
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
    #[doc(hidden)] pub fn enter_terminal_gpu_loss(&mut self) {
        self.revoke_stall_present();
        self.assert_no_live_frame_texture();
        self.reset_minimized_gpu();
        self.reset_hidden_surface();
        if let Some(reason) = self.terminal_loss.reason() {
            self.shared.set_window_error(Some(reason));
        }
        if self.terminal_loss.enter() {
            return;
        }
        self.release_shortcuts_inhibit();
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
            w.reset_wayland_hdr10(self.app.rt_mut());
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
                {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                #[cfg(feature = "media")]
                w.native.video_layers.release(w.native.mode.handover());
                w.wait_present_worker();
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
        self.app.rt_mut().set_render_tier(None);
        self.sync_gpu_adapter_info(None);
        #[cfg(not(any(target_os = "macos", target_arch = "wasm32")))]
        {
            self.parked_gpu = None;
            self.parked_gpu_policy_epoch = 0;
        }
        self.retire.clear();
        self.app.release_compositor_gpu();
        #[cfg(any(test, feature = "test-hooks", target_os = "macos"))]
        { self.app.rt_mut().paint.set_native_materials(false); self.app.rt_mut().paint.set_native_dot_cycles(false); self.app.rt_mut().paint.set_native_carets(false); }
        #[cfg(target_os = "macos")]
        if let Some(w) = &mut self.win { w.native.dot_cycles.detach_all(); w.native.carets.detach_all(); }
        #[cfg(any(test, feature = "test-hooks", all(target_os = "windows", feature = "windows-system-material")))]
        self.app.rt_mut().paint.set_windows_acrylic_materials(false);

        // Cancel active input state (`wind_down` without hiding the window or changing `life`).
        self.app.keys_lost();
        self.secure_input.set(false);
        self.ime.clear();
        if let Some(w) = &self.win { w.window.set_ime_allowed(false); }
        self.app.set_live_visible(false);
        self.app.rt_mut().cancel_timer_frame();
        self.app.popup_cancel(&mut self.popup);
        self.app.file_dialog_cancel(&mut self.file_dialog);
        self.app.share_cancel();
        self.app.auth_session_cancel();
        self.app.user_presence_cancel();
        self.app.payment_cancel();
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

    /// Same-device surface recreation under `GpuLossPolicy::Terminal` when the GPU device itself
    /// is still healthy (`!gpu.is_lost() && !latch.is_failed()`) and only the surface failed.
    /// Keeps the exact same `Gpu`, `DeviceKey`, and `Renderer` without calling
    /// `release_compositor_gpu()`. Latches permanently if recreation or `configure_checked` fails.
    #[doc(hidden)] pub fn recreate_surface_same_device(&mut self) -> bool {
        match self.try_recreate_surface_same_device(false) {
            SameDeviceRecreate::Recreated => true,
            SameDeviceRecreate::Cancelled | SameDeviceRecreate::Suspended => false,
            SameDeviceRecreate::Failed(kind, msg) => {
                self.latch_loss_latch(kind, msg);
                false
            }
        }
    }

    /// Recreates `Win::surface` on the existing `Gpu` and `Renderer` without latching terminal
    /// failure, so both `GpuLossPolicy::Terminal` recovery and intentional macOS
    /// `release_surface_when_hidden` restores share one path.
    #[allow(unsafe_code)]
    pub(super) fn try_recreate_surface_same_device(&mut self, preserve_prime: bool) -> SameDeviceRecreate {
        #[cfg(not(target_os = "macos"))]
        let _ = preserve_prime;
        self.revoke_stall_present();
        self.assert_no_live_frame_texture();
        if self.poll_gpu_loss() {
            return SameDeviceRecreate::Cancelled;
        }
        let (minimized, raw_inner) = self.win.as_ref().map_or((false, (0, 0)), |w| {
            let s = w.window.inner_size();
            (w.minimized(), (s.width, s.height))
        });
        match crate::window::host::create::recovery_gate(self.life.finished(), self.win.is_some(), minimized, raw_inner) {
            crate::window::host::create::RecoveryGate::Cancelled => return SameDeviceRecreate::Cancelled,
            crate::window::host::create::RecoveryGate::Suspended => {
                if let Some(w) = self.win.as_mut() { w.surface_ok = false; w.backoff_step(BackoffEvent::Lapsed); }
                return SameDeviceRecreate::Suspended;
            }
            crate::window::host::create::RecoveryGate::Proceed => {}
        }
        let (Some(w), Some((gpu, _))) = (self.win.as_mut(), self.gpu.as_ref()) else {
            return SameDeviceRecreate::Failed(GpuFailureKind::DeviceLost, "the GPU device is gone".to_owned());
        };
        if gpu.is_lost() {
            return SameDeviceRecreate::Failed(GpuFailureKind::DeviceLost, "the GPU device was lost".to_owned());
        }
        let window = w.window.clone();
        w.reset_wayland_hdr10(self.app.rt_mut());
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
                {
                    let native = &mut w.native;
                    native.native_views.clear_under_visuals(native.mode.handover());
                    native.under_alpha.reset();
                }
                #[cfg(feature = "media")]
                { let native = &mut w.native; native.video_layers.release(native.mode.handover()); }
            }
            w.wait_present_worker();
            w.native.slot.reset();
            invalid.then(|| w.native.mode.handover().map(crate::platform::win32::dcomp_handover::Handover::topmost)).flatten()
        };
        #[cfg(target_os = "macos")]
        {
            w.native.slot_wake.detach_surface(w.surface.as_ref());
            w.native.present = None;
        }
        drop(w.surface.take());
        self.frame_presented.reset();
        let mut discarded_after_presented = Vec::new();
        self.after_presented.on_surface_replaced(&mut discarded_after_presented);
        #[cfg(target_os = "macos")]
        if let Some(log) = w.native.present_log.as_ref() {
            log.clear_callbacks();
        }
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
                    unsafe { gpu.instance.create_surface_unsafe(rune_gpu::SurfaceTargetUnsafe::CompositionVisual(visual)) }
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
                w.surface_ok = false;
                if !discarded_after_presented.is_empty() {
                    self.deliver_window_after_presented(discarded_after_presented);
                }
                return SameDeviceRecreate::Failed(GpuFailureKind::SurfaceFailed, format!("could not recreate surface: {err}"));
            }
        };
        if !discarded_after_presented.is_empty() {
            self.deliver_window_after_presented(discarded_after_presented);
        }
        let raw_size = window.inner_size();
        let prev = self.win.as_ref().map(|w| (w.config.width, w.config.height));
        let srgb_blend = self.app.rt().srgb_blend();
        let prewarm_shaders = self.prewarm_shaders.clone();
        let params = SurfaceParams {
            srgb_blend,
            frame_callback_paced: self.wayland,
            wide_color: self.wide_color,
            wide_color_blend: self.wide_color_blend,
            wide_color_depth: self.wide_color_depth,
            vsync: self.vsync,
            present_mode: self.present_mode,
            retain_large_damage: self.retain_large_damage,
            layer_cache_budget: self.layer_cache_budget,
            frame_latency: crate::window::window_frame_latency(self.frame_latency, &window),
            prewarm_effects: self.prewarm_effects,
            prewarm_shaders: &prewarm_shaders,
        };
        let transparent = self.options.transparent;
        let client_frame = self.client_frame(&window);
        let setup = || -> Result<_, SurfaceSetupError> {
            let Some((gpu, _)) = self.gpu.as_ref() else {
                return Err(SurfaceSetupError::unsupported("the GPU device is gone"));
            };
            let size = drawable_size(prev, (raw_size.width, raw_size.height), max_surface_dim(Some(gpu)));
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            let mut wl_color = None;
            let (config, launch_drawables) = configure_surface(
                gpu, &surface, size, &params, "the GPU adapter can't present to this window",
                |config, translucent| {
                    #[cfg(target_os = "macos")]
                    let launch_drawables = crate::window::surface::LaunchDrawables::cap(config);
                    set_window_alpha(config, gpu, transparent, client_frame, translucent);
                    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
                    { wl_color = crate::window::surface::wayland_color::prepare_surface_color(&window, &surface, &gpu.adapter, config); }
                    #[cfg(target_os = "macos")]
                    return Ok(launch_drawables);
                    #[cfg(not(target_os = "macos"))]
                    Ok(())
                },
                || "the window's GPU surface refused its configuration".to_owned(),
            )?;
            #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android"))))]
            crate::window::surface::wayland_color::finish_surface_color(&window, wl_color);
            Ok((config, launch_drawables))
        };
        let configured = match setup() {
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
                if let Some(w) = self.win.as_mut() { w.surface_ok = false; }
                return SameDeviceRecreate::Failed(kind, err.message);
            }
        };
        #[cfg(target_os = "macos")]
        let (config, launch_drawables) = configured;
        #[cfg(not(target_os = "macos"))]
        let (config, ()) = configured;
        if self.poll_gpu_loss() {
            drop(surface);
            return SameDeviceRecreate::Cancelled;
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
        let Some(w) = self.win.as_mut() else { return SameDeviceRecreate::Cancelled };
        w.surface = Some(surface);
        w.config = config;
        #[cfg(any(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"), target_os = "windows"))]
        w.clear_pending_surface_resize();
        w.surface_ok = true;
        w.bump_swap_generation();
        w.alpha = alpha;
        w.backoff_step(BackoffEvent::Lapsed);
        w.damage.reset();
        #[cfg(target_os = "windows")]
        {
            #[cfg(feature = "media")]
            {
                let vendor = self.gpu.as_ref().map_or(0, |(gpu, _)| gpu.adapter.get_info().vendor);
                w.native.video_layers.hold_premultiplied(
                    crate::window::win32::handover::hold_premultiplied(transparent, vendor, w.config.alpha_mode),
                );
            }
            w.native.under_alpha.reset();
            w.native.slot.reset();
            w.native.dxgi_present.reset();
            if let Some((gpu, _)) = self.gpu.as_ref() {
                w.configure_compositor_pace(gpu.backend());
            }
            w.native.mode.rebind();
        }
        #[cfg(target_os = "macos")]
        { w.native.present = present; if !preserve_prime { w.native.prime.stop(); } w.native.launch_drawables = launch_drawables; w.native.demote_expose.clear(); w.reset_launch_display(); w.reset_present_drain(); w.native.copy_src.reset(); w.native.metal_alpha.reset(); w.note_surface_configured(); }
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        Self::reset_wayland_under_alpha_on(w, transparent);
        self.reset_hidden_surface();
        self.sync_window_backdrop(true);
        SameDeviceRecreate::Recreated
    }
}

/// Outcome of [`Host::try_recreate_surface_same_device`].
pub(super) enum SameDeviceRecreate {
    Recreated,
    Cancelled,
    Suspended,
    Failed(GpuFailureKind, String),
}

/// Pure policy decision for `Host::replace_lost_surface` (testable without a window).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum LostSurfaceAction {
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

#[doc(hidden)] pub const fn decide_lost_surface(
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

/// Pure policy decision for a Windows/Linux CPU-first background GPU handover failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "windows"), allow(dead_code, reason = "the CPU-first handover that reads it is Windows'"))]
#[doc(hidden)] pub enum HandoverFailureAction {
    /// `GpuLossPolicy::Recover`: retry up to `max_tries` times on CPU, then stay on CPU.
    RetryOrStayOnCpu { retry: bool },
    /// `GpuLossPolicy::Terminal`: latch `InitFailed` immediately (no retries, no CPU fallback).
    LatchTerminal,
}

#[cfg_attr(not(target_os = "windows"), allow(dead_code, reason = "the CPU-first handover that reads it is Windows'"))]
#[doc(hidden)] pub const fn decide_handover_failure(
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
#[doc(hidden)] pub fn recovery_paint_eligible(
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

impl Drop for Host {
    fn drop(&mut self) {
        self.shutdown_stall_present();
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        self.flush_wayland_external_links(None);
        self.notify_window_released();
        self.recover_wake.disconnect();
        self.terminal_loss.disconnect_wake();
        // Drop the surface, compositor holds, readbacks, and renderers before polling any shared
        // device still kept alive by another window or overlay so the window's last submission
        // retires without blocking on the GPU or waiting for another window to submit.
        self.release_gpu_for_drop(|gpu| {
            rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll).ok();
        });
    }
}
