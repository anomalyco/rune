//! Web canvas surface reconfiguration, blend switching, acquire retry, and external GPU adoption.

use crate::{render::Gpu, runtime::RuntimeCore};

use super::{GpuSide, ReadyGpu};
use super::super::{Wake, web_math};

/// Reconfigures the canvas surface and rebuilds the renderer when `rt.srgb_blend()` differs from
/// the renderer's current blend mode.
pub(in crate::platform::web) fn reblend(side: &mut GpuSide, rt: &mut RuntimeCore) {
    if side.renderer.srgb_blend() == rt.srgb_blend() {
        return;
    }
    let caps = side.surface.get_capabilities(&side.gpu.adapter);
    let backend = side.gpu.adapter.get_info().backend;
    let preferred = web_math::resolve_preferred_surface_format(
        side.config.format,
        &caps.formats,
        backend,
        side.gpu.web_canvas_profile(),
    );
    let chosen = web_math::select_surface_formats(
        preferred,
        &caps.formats,
        backend,
        rt.srgb_blend(),
    );
    let mut reconfigure = side.config.format != chosen.surface;
    side.config.format = chosen.surface;
    if let Some(view) = chosen.view_format {
        if !side.config.view_formats.contains(&view) {
            side.config.view_formats.push(view);
            reconfigure = true;
        }
    } else if !side.config.view_formats.is_empty() {
        side.config.view_formats.clear();
        reconfigure = true;
    }
    if reconfigure {
        side.renderer.disarm_pose();
        if !is_unconfigured(side) {
            configure_surface(side);
        }
    }
    if side.renderer.format() != chosen.render {
        side.renderer.disarm_pose();
        crate::window::rebuild_renderer_core(
            &side.gpu.device,
            &mut side.renderer,
            chosen.render,
            rt,
        );
    }
    side.renderer.set_srgb_blend(chosen.srgb_blend());
}

/// Switches an opaque WebGPU canvas between `Opaque` and `PreMultiplied` while
/// `El::native_view_under` is active without altering `RuntimeCore::transparent`.
pub(in crate::platform::web) fn sync_under_alpha(
    side: &mut GpuSide,
    rt_transparent: bool,
    want_under: bool,
) {
    let Some(target) = web_math::web_under_alpha_target(
        side.backend,
        rt_transparent,
        side.config.alpha_mode,
        want_under,
    ) else {
        return;
    };
    side.config.alpha_mode = target;
    side.damage.reset();
    side.renderer.disarm_pose();
    if !is_unconfigured(side) {
        configure_surface(side);
    }
}

/// Configures `side.surface` through the guarded web helper and updates `side.health` with its
/// outcome (synchronously on WebGL2, asynchronously on WebGPU).
pub(in crate::platform::web) fn configure_surface(side: &GpuSide) {
    use web_math::{CONFIGURE_MAX_FAILURES, SurfaceHealthEffect, SurfaceHealthEvent};
    let attempt = {
        let mut h = side.health.borrow_mut();
        let (seq, state) = &mut *h;
        let attempt = seq.next();
        state.step(seq, SurfaceHealthEvent::Begin(attempt));
        attempt
    };
    side.configure_gen
        .set(side.configure_gen.get().wrapping_add(1));
    let configure_gen = side.configure_gen.clone();
    let health = side.health.clone();
    let retry_due = side.retry_due.clone();
    let proxy = side.proxy.clone();
    let window_key = side.window_key.clone();
    let gpu_lost = side.gpu.lost_flag();
    let lost = side.lost.clone();
    crate::window::configure_then(&side.surface, &side.gpu, &side.config, move |res| {
        let ok = res.is_ok();
        if !ok {
            configure_gen.set(configure_gen.get().wrapping_add(1));
        }
        let effects = {
            let mut h = health.borrow_mut();
            let (seq, state) = &mut *h;
            state.step(
                seq,
                SurfaceHealthEvent::Outcome {
                    attempt,
                    error: res.err(),
                },
            )
        };
        if ok {
            rune_core::diagnostic::reset_code_for_window(
                rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                window_key.as_deref(),
            );
        }
        for effect in effects {
            match effect {
                SurfaceHealthEffect::ReportFirst(err) => {
                    let msg = format!("web canvas surface refused configuration: {err}");
                    web_sys::console::error_1(&format!("rune: {msg}").into());
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        window_key.as_deref(),
                        &msg,
                    );
                }
                SurfaceHealthEffect::ReportGaveUp(err) => {
                    let msg = format!(
                        "web canvas surface gave up after {CONFIGURE_MAX_FAILURES} failures: {err}"
                    );
                    web_sys::console::error_1(&format!("rune: {msg}").into());
                    rune_core::diagnostic::emit(
                        rune_core::diagnostic::DiagnosticSubsystem::Surface,
                        rune_core::diagnostic::DiagnosticSeverity::Error,
                        rune_core::diagnostic::DiagnosticCode::SurfaceConfigureFailed,
                        window_key.as_deref(),
                        &msg,
                    );
                    let is_gpu_lost = gpu_lost.load(std::sync::atomic::Ordering::Acquire);
                    let mut slot = lost.borrow_mut();
                    if web_math::should_report_surface_loss(is_gpu_lost, slot.is_some()) {
                        *slot = Some(super::Loss::SwapchainError(msg));
                        drop(slot);
                        proxy.send_event(Wake::App).ok();
                    }
                }
                SurfaceHealthEffect::ScheduleRetry { attempt, delay } => {
                    let retry_due = retry_due.clone();
                    let proxy = proxy.clone();
                    super::super::after(delay, move || {
                        retry_due.set(Some(attempt));
                        proxy.send_event(Wake::App).ok();
                    });
                }
                SurfaceHealthEffect::Configure | SurfaceHealthEffect::Unconfigure => {}
            }
        }
    });
}

/// Current [`web_math::SurfaceHealth`] of `side`.
pub(in crate::platform::web) fn surface_health(side: &GpuSide) -> web_math::SurfaceHealth {
    side.health.borrow().1
}

/// Whether `side` was intentionally unconfigured while hidden, occluded, or zero-sized.
pub(in crate::platform::web) fn is_unconfigured(side: &GpuSide) -> bool {
    side.health.borrow().1.is_unconfigured()
}

/// Releases Chromium's WebGPU swap-buffer pool (`GPUCanvasContext.unconfigure()`) when `side` is a
/// configured WebGPU surface. No-op on WebGL2 or when already `Unconfigured` / `GaveUp`.
/// Returns `true` when the surface transitioned to `Unconfigured`.
pub(in crate::platform::web) fn unconfigure_surface(side: &mut GpuSide) -> bool {
    if !web_math::should_unconfigure_web_surface(side.backend) {
        return false;
    }
    let should_unconfigure = {
        let mut h = side.health.borrow_mut();
        let (seq, state) = &mut *h;
        state
            .step(seq, web_math::SurfaceHealthEvent::Unconfigure)
            .into_iter()
            .any(|e| matches!(e, web_math::SurfaceHealthEffect::Unconfigure))
    };
    if !should_unconfigure {
        return false;
    }
    side.configure_gen
        .set(side.configure_gen.get().wrapping_add(1));
    side.retry_due.set(None);
    side.damage.reset();
    side.renderer.disarm_pose();
    side.surface.unconfigure();
    true
}

/// Whether a scheduled surface-configure retry is ready to run on the next frame.
pub(in crate::platform::web) fn has_configure_retry_due(side: &GpuSide) -> bool {
    side.retry_due.get().is_some() && !is_unconfigured(side)
}

/// Runs a due configure retry if the surface is not suspended. Returns `true` when it
/// reconfigured the surface (which clears the canvas and invalidates the last presented frame).
pub(in crate::platform::web) fn drain_configure_retry(side: &GpuSide, suspended: bool) -> bool {
    let mut due = side.retry_due.take();
    let should_configure = {
        let mut h = side.health.borrow_mut();
        let (seq, state) = &mut *h;
        state.drain_retry(seq, &mut due, suspended)
    };
    side.retry_due.set(due);
    if should_configure {
        configure_surface(side);
    }
    should_configure
}

fn can_draw(side: &GpuSide) -> bool {
    side.health.borrow().1.can_draw()
}

pub(in crate::platform::web) fn on_presented(side: &GpuSide) {
    let mut h = side.health.borrow_mut();
    let (seq, state) = &mut *h;
    state.step(seq, web_math::SurfaceHealthEvent::Presented);
}

/// Wakes a surface that was unconfigured, retrying, or had given up so a resize can reconfigure it.
pub(in crate::platform::web) fn on_resized(side: &GpuSide) {
    let mut h = side.health.borrow_mut();
    let (seq, state) = &mut *h;
    state.step(seq, web_math::SurfaceHealthEvent::Resized);
}

/// Records a non-zero resize on a covered WebGPU surface: releases any configured swap buffers
/// and transitions `GaveUp` into `Unconfigured` so reveal reconfigures at the updated size.
pub(in crate::platform::web) fn on_covered_resized(side: &mut GpuSide) {
    let _ = unconfigure_surface(side);
    let mut h = side.health.borrow_mut();
    let (seq, state) = &mut *h;
    let _ = state.step(seq, web_math::SurfaceHealthEvent::CoveredResized);
}

/// Acquires the next canvas texture, reconfiguring and retrying once on `Outdated`/`Lost`.
pub(in crate::platform::web) fn acquire_texture(
    side: &mut GpuSide,
) -> Result<rune_gpu::SurfaceTexture, crate::window::Missed> {
    if !can_draw(side) || side.config.width == 0 || side.config.height == 0 {
        return Err(crate::window::Missed::Occluded);
    }
    use web_math::{WebAcquireAction, WebAcquireStatus, web_acquire_action};
    let mut retries = 1u8;
    loop {
        let cur_gen = side.configure_gen.get();
        let scopes = if side.backend == rune_gpu::Backend::BrowserWebGpu
            && side.checked_acquire_gen.get() != cur_gen
        {
            side.checked_acquire_gen.set(cur_gen);
            super::super::health::Scopes::push(&side.gpu.device)
        } else {
            None
        };
        let current = side.surface.get_current_texture();
        if let Some(scopes) = scopes {
            let error_gen = side.gpu.error_gen_flag();
            let gpu_lost = side.gpu.lost_flag();
            let configure_gen = side.configure_gen.clone();
            let lost = side.lost.clone();
            let proxy = side.proxy.clone();
            scopes.pop(move |err| {
                let Some(err) = err else { return };
                if configure_gen.get() != cur_gen {
                    return;
                }
                error_gen.fetch_add(1, std::sync::atomic::Ordering::Release);
                if !gpu_lost.load(std::sync::atomic::Ordering::Acquire)
                    && lost.borrow().is_none()
                {
                    *lost.borrow_mut() = Some(super::Loss::SwapchainError(err));
                    proxy.send_event(Wake::App).ok();
                }
            });
        }
        let (frame, status) = match current {
            rune_gpu::CurrentSurfaceTexture::Success(frame)
            | rune_gpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                (Some(frame), WebAcquireStatus::Ready)
            }
            rune_gpu::CurrentSurfaceTexture::Timeout => (None, WebAcquireStatus::Timeout),
            rune_gpu::CurrentSurfaceTexture::Occluded => (None, WebAcquireStatus::Occluded),
            rune_gpu::CurrentSurfaceTexture::Outdated | rune_gpu::CurrentSurfaceTexture::Lost => {
                (None, WebAcquireStatus::OutdatedOrLost)
            }
            rune_gpu::CurrentSurfaceTexture::Validation => (None, WebAcquireStatus::Validation),
        };
        match web_acquire_action(status, retries) {
            WebAcquireAction::UseTexture => {
                return Ok(frame.expect("ready acquisition carries texture"));
            }
            WebAcquireAction::ReconfigureAndRetry => {
                configure_surface(side);
                if !can_draw(side) {
                    return Err(crate::window::Missed::Occluded);
                }
                retries -= 1;
            }
            WebAcquireAction::Miss(missed) => return Err(missed),
        }
    }
}

/// Attaches an externally supplied [`Gpu`] (`App::with_gpu`) to `canvas`, verifying the device is
/// live and its adapter can present to the canvas surface.
pub(in crate::platform::web) fn adopt_canvas_gpu(
    gpu: Gpu,
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<ReadyGpu, String> {
    if gpu.is_lost() {
        return Err("the provided GPU device was lost before the canvas opened".into());
    }
    let surface = gpu
        .instance
        .create_surface(rune_gpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| format!("the provided GPU instance could not create a canvas surface: {e}"))?;
    if !gpu.adapter.is_surface_supported(&surface) {
        let info = gpu.adapter.get_info();
        return Err(format!(
            "the provided GPU adapter ({}, {:?}) cannot present to this canvas surface",
            info.name, info.backend
        ));
    }
    Ok(ReadyGpu {
        gpu,
        surface,
        renderer: None,
    })
}