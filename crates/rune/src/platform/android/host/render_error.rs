//! Android GPU-to-CPU fallback orchestration and `RuneView.onRenderErrorReported(String)` JNI
//! dispatch.

#![allow(unsafe_code)]

use std::ffi::c_void;

use rune_core::android_ffi::{JNIEnv, jclass, jmethodID};

use crate::platform::android::bridge::{self, LocalRef};
use crate::platform::android::machine::Surface;
#[cfg(feature = "cpu-boot")]
use crate::platform::android::stack::DrawTopOutcome;
use crate::platform::android::stack::render_error::{
    AndroidRenderMode, AttachBackend, GpuFailureAction, flatten_and_resolve_android_render_mode,
    resolve_android_render_policy,
};
use crate::platform::android::surface::{AndroidSurface, ChoreographerTarget};
use crate::platform::target_hooks::AndroidRenderPolicy;

use super::Host;

pub(super) fn resolve_render_mode(policy: AndroidRenderPolicy) -> AndroidRenderMode {
    resolve_android_render_policy(
        policy,
        super::cached_cpu_first_env(),
        cfg!(feature = "cpu-boot"),
        matches!(
            crate::gpu::pick::env_policy(),
            crate::gpu::fallback::Policy::Pinned
        ),
    )
}

pub(super) fn resolve_render_mode_for_initial_specs(
    specs: Vec<crate::windows::AnyWindowSpec>,
    render_policy: Option<AndroidRenderPolicy>,
) -> (Vec<crate::windows::AnyWindowSpec>, AndroidRenderMode) {
    flatten_and_resolve_android_render_mode(
        specs,
        render_policy,
        super::cached_cpu_first_env(),
        cfg!(feature = "cpu-boot"),
        matches!(
            crate::gpu::pick::env_policy(),
            crate::gpu::fallback::Policy::Pinned
        ),
    )
}

pub(super) fn default_render_mode() -> AndroidRenderMode {
    resolve_render_mode(AndroidRenderPolicy::default())
}

/// Looks up the optional `RuneView.onRenderErrorReported(Ljava/lang/String;)V` method ID during
/// `ViewBridge::bind`.
pub(super) unsafe fn lookup_method(env: *mut JNIEnv, cls: jclass) -> jmethodID {
    // SAFETY: `env` and `cls` are valid JNI handles passed from `ViewBridge::bind`.
    unsafe { bridge::method_id(env, cls, c"onRenderErrorReported", c"(Ljava/lang/String;)V") }
}

impl Host {
    fn current_viewport_and_scale(&self) -> ((f32, f32), f32) {
        match self.state.surface {
            Surface::Attached {
                width_px,
                height_px,
                scale,
                ..
            } => {
                let s = if scale.is_finite() && scale > 0.0 {
                    scale
                } else {
                    1.0
                };
                ((width_px as f32 / s, height_px as f32 / s), s)
            }
            Surface::Detached => ((0.0, 0.0), 1.0),
        }
    }

    #[cfg(feature = "cpu-boot")]
    pub(super) fn has_cpu_surface(&self) -> bool {
        self.cpu_surface
            .as_ref()
            .is_some_and(crate::platform::android::surface::cpu::CpuSurface::is_attached)
    }

    #[cfg(not(feature = "cpu-boot"))]
    pub(super) fn has_cpu_surface(&self) -> bool {
        false
    }

    #[cfg(feature = "cpu-boot")]
    pub(super) fn detach_cpu_surface(&mut self) {
        if let Some(cpu) = &mut self.cpu_surface {
            cpu.detach_surface();
        }
        #[cfg(feature = "media")]
        rune_media_av::video::android_bridge::set_android_cpu_renderer_active(false);
    }

    #[cfg(not(feature = "cpu-boot"))]
    pub(super) fn detach_cpu_surface(&mut self) {}

    #[cfg(feature = "cpu-boot")]
    pub(super) fn resize_cpu_surface(
        &mut self,
        viewport: (f32, f32),
        scale: f32,
    ) -> Option<((f32, f32), f32)> {
        self.cpu_surface
            .as_mut()
            .and_then(|cpu| cpu.resize(viewport, scale))
    }

    #[cfg(not(feature = "cpu-boot"))]
    pub(super) fn resize_cpu_surface(
        &mut self,
        _viewport: (f32, f32),
        _scale: f32,
    ) -> Option<((f32, f32), f32)> {
        None
    }

    #[cfg(feature = "cpu-boot")]
    pub(super) fn trim_cpu_surface(&mut self, release_all: bool) {
        if let Some(cpu) = &mut self.cpu_surface {
            cpu.trim_memory(release_all);
        }
    }

    #[cfg(not(feature = "cpu-boot"))]
    pub(super) fn trim_cpu_surface(&mut self, _release_all: bool) {}

    #[cfg(feature = "cpu-boot")]
    fn attach_cpu_surface(
        &mut self,
        viewport: (f32, f32),
        scale: f32,
    ) -> Result<((f32, f32), f32), String> {
        if self.native_window.is_null() {
            return Err("null ANativeWindow pointer".to_owned());
        }
        let cpu = self
            .cpu_surface
            .get_or_insert_with(crate::platform::android::surface::cpu::CpuSurface::new);
        // SAFETY: `self.native_window` stays alive until `release_native_window`, which always
        // calls `detach_cpu_surface()` first.
        let res = unsafe { cpu.attach_native_window(self.native_window, viewport, scale) };
        #[cfg(feature = "media")]
        if res.is_ok() {
            rune_media_av::video::android_bridge::set_android_cpu_renderer_active(true);
        }
        res
    }

    #[cfg(not(feature = "cpu-boot"))]
    fn attach_cpu_surface(
        &mut self,
        _viewport: (f32, f32),
        _scale: f32,
    ) -> Result<((f32, f32), f32), String> {
        Err("CPU rendering fallback is disabled (`cpu-boot` feature is not enabled)".to_owned())
    }

    #[cfg(feature = "cpu-boot")]
    fn report_cpu_fallback_once(&mut self, gpu_error: &str, window_key: Option<&str>) {
        if !self.stack.render_fallback.take_cpu_fallback_report() {
            return;
        }
        let msg = format!("GPU setup failed for Android ({gpu_error}); using the CPU renderer");
        rune_core::eprintln_lossy!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Degraded,
            rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
            window_key,
            &msg,
        );
    }

    pub(super) fn report_terminal_render_error(
        newly_latched: bool,
        message: &str,
        window_key: Option<&str>,
    ) {
        if !newly_latched {
            return;
        }
        let msg = format!("android render failed: {message}");
        rune_core::eprintln_lossy!("rune: {msg}");
        rune_core::diagnostic::emit(
            rune_core::diagnostic::DiagnosticSubsystem::Surface,
            rune_core::diagnostic::DiagnosticSeverity::Error,
            rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
            window_key,
            &msg,
        );
    }

    fn teardown_failed_gpu(&mut self) {
        if let Some(surface) = &mut self.surface {
            surface.detach_surface();
            surface.invalidate_cached_gpu();
        }
        self.stack.drop_renderers();
        self.surface = None;
    }

    fn try_fallback_to_cpu(
        &mut self,
        gpu_error: String,
        viewport: (f32, f32),
        scale: f32,
        window_key: Option<&str>,
    ) -> Option<((f32, f32), f32)> {
        match self.stack.render_fallback.on_gpu_failure(gpu_error) {
            GpuFailureAction::FallbackToCpu(reason) => {
                // Disconnect any Vulkan swapchain from `ANativeWindow` before locking it for CPU.
                self.teardown_failed_gpu();
                match self.attach_cpu_surface(viewport, scale) {
                    Ok(applied) => {
                        #[cfg(feature = "cpu-boot")]
                        self.report_cpu_fallback_once(&reason, window_key);
                        #[cfg(not(feature = "cpu-boot"))]
                        let _ = &reason;
                        Some(applied)
                    }
                    Err(cpu_err) => {
                        self.detach_cpu_surface();
                        let outcome = self.stack.render_fallback.on_cpu_failure(cpu_err);
                        Self::report_terminal_render_error(
                            outcome.newly_latched,
                            &outcome.message,
                            window_key,
                        );
                        None
                    }
                }
            }
            GpuFailureAction::Latched {
                newly_latched,
                message,
            } => {
                self.teardown_failed_gpu();
                Self::report_terminal_render_error(newly_latched, &message, window_key);
                None
            }
        }
    }

    /// Attaches the current `self.native_window` using the backend selected by `render_fallback`,
    /// falling back to CPU or latching a terminal render error when Vulkan fails.
    pub(super) fn attach_active_surface(
        &mut self,
        viewport: (f32, f32),
        scale: f32,
    ) -> Option<((f32, f32), f32)> {
        match self.stack.render_fallback.attach_backend() {
            AttachBackend::SkipFailed => None,
            AttachBackend::Cpu => match self.attach_cpu_surface(viewport, scale) {
                Ok(applied) => Some(applied),
                Err(cpu_err) => {
                    self.detach_cpu_surface();
                    let outcome = self.stack.render_fallback.on_cpu_failure(cpu_err);
                    Self::report_terminal_render_error(
                        outcome.newly_latched,
                        &outcome.message,
                        None,
                    );
                    None
                }
            },
            AttachBackend::Gpu => {
                let srgb_blend = self.stack.top_srgb_blend();
                let transparent = self.stack.top_transparent();
                let present_mode = self.stack.top_present_mode();
                let features = self.stack.compositor_features();
                let (res, gpu_replaced) = if let Some(surface) = &mut self.surface {
                    let prev_gpu_gen = surface.gpu_generation();
                    // SAFETY: `self.native_window` is live until `detach_surface` / drop.
                    let res = unsafe {
                        surface.attach_native_window(
                            self.native_window.cast::<c_void>(),
                            viewport,
                            scale,
                            srgb_blend,
                            transparent,
                            present_mode,
                            features,
                        )
                    };
                    (res, surface.gpu_generation() != prev_gpu_gen)
                } else {
                    let initial_gpu = self.stack.take_initial_gpu();
                    // SAFETY: `self.native_window` is live until `detach_surface` / drop.
                    let res = unsafe {
                        AndroidSurface::from_native_window(
                            self.native_window.cast::<c_void>(),
                            viewport,
                            scale,
                            srgb_blend,
                            transparent,
                            present_mode,
                            features,
                            initial_gpu,
                        )
                    }
                    .map(|(surface, size, applied_scale)| {
                        self.surface = Some(surface);
                        (size, applied_scale)
                    });
                    (res, false)
                };
                match res {
                    Ok(applied) => {
                        if gpu_replaced {
                            self.stack.drop_renderers();
                        }
                        Some(applied)
                    }
                    Err(err) => self.try_fallback_to_cpu(err, viewport, scale, None),
                }
            }
        }
    }

    /// Handles a GPU renderer or draw failure by falling back to `CpuPainter` on the current frame
    /// when permitted, or latching the terminal render error otherwise. Returns `None` without
    /// drawing when the fallback fails/latches or when a post-`pump()` capture-exclusion change
    /// still awaits `RuneView.setExcludeFromCapture`.
    pub(super) fn handle_gpu_draw_error(
        &mut self,
        window_key: Option<&str>,
        message: String,
        frame_target: ChoreographerTarget,
    ) -> Option<crate::platform::android::stack::DrawnTopFrame> {
        let (viewport, scale) = self.current_viewport_and_scale();
        let (size, applied_scale) =
            self.try_fallback_to_cpu(message, viewport, scale, window_key)?;
        self.stack.set_viewport(size, applied_scale);
        _ = self.stack.pump();
        // Fail closed: `pump()` above may have surfaced a secure page or enabled
        // `exclude_from_capture`; defer CPU drawing until Kotlin confirms the flag.
        if self.stack.exclude_from_capture() && !self.exclude_from_capture {
            return None;
        }
        self.draw_top_cpu(frame_target)
    }

    #[cfg(feature = "cpu-boot")]
    pub(super) fn draw_top_cpu(
        &mut self,
        frame_target: ChoreographerTarget,
    ) -> Option<crate::platform::android::stack::DrawnTopFrame> {
        let cpu = self.cpu_surface.as_mut()?;
        match self.stack.draw_top_cpu(cpu, frame_target) {
            DrawTopOutcome::Ready(drawn) => Some(drawn),
            DrawTopOutcome::None => None,
            DrawTopOutcome::Error {
                window_key,
                message,
            } => {
                self.detach_cpu_surface();
                let outcome = self.stack.render_fallback.on_cpu_failure(message);
                Self::report_terminal_render_error(
                    outcome.newly_latched,
                    &outcome.message,
                    window_key.as_deref(),
                );
                None
            }
        }
    }

    #[cfg(not(feature = "cpu-boot"))]
    pub(super) fn draw_top_cpu(
        &mut self,
        _frame_target: ChoreographerTarget,
    ) -> Option<crate::platform::android::stack::DrawnTopFrame> {
        None
    }

    /// Returns a promoted `(LocalRef, jmethodID, String)` to invoke
    /// `RuneView.onRenderErrorReported(String)` strictly AFTER releasing the `HOST` borrow.
    pub(super) fn take_render_error_notify(
        &mut self,
        env: *mut JNIEnv,
    ) -> Option<(LocalRef, jmethodID, String)> {
        if !self.stack.render_fallback.has_pending_view_notification() {
            return None;
        }
        let (obj, method) = {
            let guard = self.bridge.lock().unwrap_or_else(|e| e.into_inner());
            let view = guard.as_ref()?;
            if view.on_render_error_reported.is_null() {
                drop(guard);
                _ = self.stack.render_fallback.take_view_notification();
                return None;
            }
            // SAFETY: `env` is the UI thread's `JNIEnv*` and `view.obj` is live under `guard`.
            let obj = unsafe { LocalRef::promote(env, view.obj) }?;
            (obj, view.on_render_error_reported)
        };
        let message = self
            .stack
            .render_fallback
            .take_view_notification()?
            .to_owned();
        Some((obj, method, message))
    }
}

/// Invokes `RuneView.onRenderErrorReported(String)` strictly AFTER releasing the `HOST` borrow so
/// Kotlin `onRenderError` observers can safely touch views or re-enter `RuneView`.
pub(super) unsafe fn invoke_render_error(
    env: *mut JNIEnv,
    notify: Option<(LocalRef, jmethodID, String)>,
) {
    if let Some((obj, method, message)) = notify {
        // SAFETY: `env` is the UI thread's `JNIEnv*`, `obj` is an owned local ref, `method` is
        // `RuneView.onRenderErrorReported(Ljava/lang/String;)V`, and `HOST` is not borrowed.
        unsafe { bridge::call_void_string(env, obj.obj(), method, &message) };
    }
}
