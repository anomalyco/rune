//! Per-window offscreen GPU surface management and rendering for headless `--inspect-socket`.

use std::sync::Arc;

use crate::desktop::displays::VirtualDesktop;
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{draw_ui, prepare_gpu_resources};
use crate::render::surface_alpha::AlphaSurface;
use crate::render::{Gpu, Offscreen, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::tooling::StartError;
use crate::tooling::record::{DEPTH, InFlight};

use super::super::app::HeadlessRenderArgs;
use super::super::capture::clamped_dims_px;
use super::super::frame::{step_window_frame, take_window_frame};
use super::super::gpu_sink::{make_headless_target, resolve_capture_format};
use super::super::windows::HostedWindow;

/// Offscreen GPU renderer and target texture owned per visible window in a headless inspect run.
#[doc(hidden)] pub struct WindowSurface {
    renderer: Renderer,
    target: Offscreen,
    alpha: Option<AlphaSurface>,
    target_format: rune_gpu::TextureFormat,
    in_flight: InFlight,
    wp: u32,
    hp: u32,
    size: (f32, f32),
}

impl WindowSurface {
    fn resize_if_needed(&mut self, gpu: &Gpu, size: (f32, f32), transparent: bool, scale: f32) {
        if size == self.size {
            return;
        }
        let max_dim = gpu.device.limits().max_texture_dimension_2d;
        let (new_wp, new_hp) = clamped_dims_px(size, scale, max_dim);
        self.size = size;
        if (new_wp, new_hp) == (self.wp, self.hp) {
            return;
        }
        self.wp = new_wp;
        self.hp = new_hp;
        self.target = make_headless_target(
            &gpu.device,
            new_wp,
            new_hp,
            self.target_format,
            false,
            false,
        );
        self.alpha = transparent
            .then(|| AlphaSurface::new(&gpu.device, self.target_format, (new_wp, new_hp)));
    }

    fn reblend_if_needed(&mut self, gpu: &Gpu, rt: &mut RuntimeCore, transparent: bool) {
        if self.renderer.srgb_blend() == rt.srgb_blend() {
            return;
        }
        let (new_format, new_srgb) = resolve_capture_format(None, rt.srgb_blend());
        rt.set_srgb_blend(new_srgb);
        if self.target_format != new_format {
            self.target_format = new_format;
            crate::window::rebuild_renderer_core(
                &gpu.device,
                &mut self.renderer,
                new_format,
                rt,
            );
            self.target = make_headless_target(
                &gpu.device,
                self.wp,
                self.hp,
                new_format,
                false,
                false,
            );
            self.alpha = transparent
                .then(|| AlphaSurface::new(&gpu.device, new_format, (self.wp, self.hp)));
        }
        self.renderer.set_srgb_blend(new_srgb);
    }
}

fn ensure_surface(
    gpu: &Arc<Gpu>,
    initial_renderer: &mut Option<(rune_gpu::TextureFormat, Renderer)>,
    slot: &mut Option<WindowSurface>,
    win: &mut HostedWindow,
    scale: f32,
) -> Result<(), StartError> {
    if let Some(surf) = slot.as_mut() {
        surf.resize_if_needed(gpu, win.size, win.transparent, scale);
        surf.reblend_if_needed(gpu, win.app.rt_mut(), win.transparent);
        return Ok(());
    }
    let max_dim = gpu.device.limits().max_texture_dimension_2d;
    let (wp, hp) = clamped_dims_px(win.size, scale, max_dim);
    let (target_format, srgb_blend) = resolve_capture_format(None, win.app.rt().srgb_blend());
    let mut renderer = match initial_renderer.take() {
        Some((fmt, r)) if fmt == target_format => r,
        other => {
            *initial_renderer = other;
            Renderer::try_new_classified(&gpu.device, target_format)
                .map_err(|e| StartError::Headless(e.message))?
        }
    };
    renderer.attach_gpu(gpu);
    renderer.set_srgb_blend(srgb_blend);
    {
        let rt = win.app.rt_mut();
        rt.set_srgb_blend(srgb_blend);
        renderer.attach_text(&mut rt.text.atlas);
    }
    let target = make_headless_target(&gpu.device, wp, hp, target_format, false, false);
    let alpha = win
        .transparent
        .then(|| AlphaSurface::new(&gpu.device, target_format, (wp, hp)));
    *slot = Some(WindowSurface {
        renderer,
        target,
        alpha,
        target_format,
        in_flight: InFlight::new(DEPTH),
        wp,
        hp,
        size: win.size,
    });
    Ok(())
}

/// Steps one visible [`HostedWindow`], renders its UI or custom [`crate::Compositor`] onto its
/// offscreen GPU surface, and completes any queued frame captures (`snap` / `Tx::capture_frame`).
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn render_window(
    gpu: &Arc<Gpu>,
    initial_renderer: &mut Option<(rune_gpu::TextureFormat, Renderer)>,
    win: &mut HostedWindow,
    slot: &mut Option<WindowSurface>,
    clock: &mut FrameClock,
    desktop: &VirtualDesktop,
    scale: f32,
    now: Instant,
    now_t: f64,
) -> Result<(), StartError> {
    ensure_surface(gpu, initial_renderer, slot, win, scale)?;
    win.inspect.redraw = false;

    take_window_frame(win.app.rt_mut(), &mut win.frame_anim, now_t, &mut win.limits);
    if !win.idle {
        step_window_frame(win.app.rt_mut(), &mut win.frame_anim, now_t, scale);
    }
    {
        let rt = win.app.rt_mut();
        rt.host.window_resting = win.frame_anim.is_none() && rt.host.window_frame.is_none();
    }
    win.app.tick_overlay(now_t);

    let frame_start = crate::time::now();
    let first_frame = win.inspect.presented_frame == 0;
    let (runtime_animating, dt) = if first_frame {
        clock.hold(now);
        (win.app.frame(0.0), 0.0)
    } else if let Some(vdt) = win.inspect.host.take_virtual_dt() {
        clock.hold(now);
        (
            win.app.frame(vdt) && win.inspect.host.has_pending_virtual_dt(),
            vdt,
        )
    } else {
        let compositing = win.app.compositor_animating() || win.inspect.compositor_animating;
        let gap = now.saturating_duration_since(clock.last()).as_secs_f64();
        let running = win.app.rt().animating || compositing;
        let step = crate::frame::clock::split(gap, running);
        let extra_clock = (gap - step.total()).max(0.0);
        if extra_clock > 0.0 {
            win.app.rt_mut().clock += extra_clock;
        }
        win.app.clock_advance(clock, now, compositing)
    };

    win.app.open_popup_headless();
    if let Some(limits) = win.app.rt_mut().host.window_size_limits.take() {
        win.limits = limits.as_tuple();
    }
    if win.app.rt().host.window_frame.is_some() {
        let shown = if win.app.rt_mut().host.fit.take_held() {
            0.0
        } else {
            dt
        };
        take_window_frame(
            win.app.rt_mut(),
            &mut win.frame_anim,
            now_t - shown,
            &mut win.limits,
        );
    }
    win.idle = !runtime_animating && win.frame_anim.is_none();
    win.size = win.app.rt().window_viewport();
    if let Some(place) = win.shared_core.take_place().or(win.early_place.take()) {
        win.apply_place(desktop, &place, now_t);
    }

    ensure_surface(gpu, initial_renderer, slot, win, scale)?;
    let surf = slot.as_mut().expect("window surface initialized");
    let update_ms = frame_start.elapsed().as_secs_f64() * 1000.0;
    prepare_gpu_resources(
        &mut surf.renderer,
        gpu,
        win.app.rt_mut(),
        (surf.wp, surf.hp),
        false,
    );
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let view = surf.alpha.as_ref().map_or(&surf.target.view, |a| &a.view);
    let comp_animating = if win.app.has_compositor() {
        win.app.render_compositor(HeadlessRenderArgs {
            device: &gpu.device,
            queue: &gpu.queue,
            encoder: &mut encoder,
            target: view,
            format: surf.target_format,
            size: (surf.wp, surf.hp),
            dt,
            update_ms,
            ui: &mut surf.renderer,
        })
    } else {
        let opacity = win.app.overlay_opacity();
        let rt = win.app.rt_mut();
        let clear = rt.clear_color_for([surf.wp as f32, surf.hp as f32]);
        #[cfg(not(any(target_os = "ios", target_os = "android")))]
        if opacity < 1.0 - 1e-4 {
            crate::overlay::headless::draw_ui_faded(
                &mut surf.renderer,
                gpu,
                &mut encoder,
                view,
                rt,
                (surf.wp, surf.hp),
                clear,
                opacity,
            );
        } else {
            draw_ui(
                &mut surf.renderer,
                gpu,
                &mut encoder,
                view,
                rt,
                (surf.wp, surf.hp),
                clear,
            );
        }
        #[cfg(any(target_os = "ios", target_os = "android"))]
        {
            let _ = opacity;
            draw_ui(
                &mut surf.renderer,
                gpu,
                &mut encoder,
                view,
                rt,
                (surf.wp, surf.hp),
                clear,
            );
        }
        false
    };
    win.inspect.compositor_animating = comp_animating;
    win.idle &= !comp_animating;

    let captures = win.app.rt_mut().take_frame_captures();
    let capture_batch = if !captures.is_empty() {
        let src_texture = surf
            .alpha
            .as_ref()
            .map_or(surf.target.texture(), |a| a.texture());
        let can_copy = src_texture.usage().contains(rune_gpu::TextureUsages::COPY_SRC);
        crate::frame::capture::encode_gpu_captures(
            &gpu.device,
            &mut encoder,
            src_texture,
            can_copy,
            surf.target_format,
            win.app.rt().srgb_blend(),
            (surf.wp, surf.hp),
            scale,
            captures,
            &mut |id, res| win.app.rt_mut().answer_frame_capture(id, res),
        )
    } else {
        None
    };

    if let Some(alpha) = &surf.alpha {
        alpha.draw(&mut encoder, &surf.target.view);
    }

    let submission = surf.renderer.submit(&gpu.queue, encoder);
    surf.in_flight.push(submission);
    win.inspect.record_present();
    clock.presented_core(win.app.rt_mut(), crate::time::now());

    let mut queued_post_actions = false;
    let had_capture_batch = capture_batch.is_some();
    if let Some(batch) = capture_batch {
        for (id, res) in batch.finish_blocking(&gpu.device) {
            win.app.rt_mut().answer_frame_capture(id, res);
            queued_post_actions = true;
        }
    } else if win.app.has_compositor() {
        rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).ok();
    }
    if had_capture_batch || win.app.has_compositor() {
        surf.in_flight.clear();
    } else {
        surf.in_flight.pace(&gpu.device);
    }
    {
        let rt = win.app.rt_mut();
        for id in rt.take_after_presented() {
            rt.answer_after_presented(id, crate::PresentedOutcome::Presented(None));
            queued_post_actions = true;
        }
    }
    if queued_post_actions && win.app.rt().has_pending_input() {
        let extra_animating = win.app.frame(0.0);
        win.app.open_popup_headless();
        if extra_animating {
            win.idle = false;
        }
    }
    Ok(())
}
