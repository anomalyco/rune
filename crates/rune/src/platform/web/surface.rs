//! Document band sizing, canvas physical-pixel resize, surface reconfiguration, and resize redraw
//! microtask scheduling for `platform::web`.

use std::{cell::Cell, rc::Rc};
use wasm_bindgen::JsCast;
use winit::{event_loop::EventLoopProxy, platform::web::WindowExtWebSys, window::Window};
use super::{Running, Wake, gpu, large_viewport, web_math};

/// The overscan a page's canvas carries above and below the window, in CSS points: the distance
/// the browser's compositor can scroll before Rune has to draw a new band.
const SKIRT: f32 = 256.0;

/// The largest texture side a canvas may have before a GPU says: WebGPU's default limit.
pub(super) const CPU_MAX_DIM: u32 = 8192;

/// The frame a resize owes, drawn in a microtask (`web_math::step_resize_redraw`).
#[derive(Clone)]
pub(super) struct ResizeRedraw {
    proxy: EventLoopProxy<Wake>,
    event: Wake,
    state: Rc<Cell<web_math::ResizeRedraw>>,
}

impl ResizeRedraw {
    pub(super) fn new(proxy: EventLoopProxy<Wake>) -> Self {
        Self::new_event(proxy, Wake::ResizeRedraw)
    }

    pub(super) fn new_event(proxy: EventLoopProxy<Wake>, event: Wake) -> Self {
        Self { proxy, event, state: Rc::default() }
    }

    pub(super) fn step(&self, event: web_math::ResizeRedrawEvent) -> Option<web_math::ResizeRedrawEffect> {
        let mut state = self.state.get();
        let effect = web_math::step_resize_redraw(&mut state, event).into_iter().next();
        self.state.set(state);
        effect
    }

    pub(super) fn resized(&self) {
        if self.step(web_math::ResizeRedrawEvent::Resized) != Some(web_math::ResizeRedrawEffect::QueueMicrotask) { return; }
        let proxy = std::panic::AssertUnwindSafe(self.proxy.clone());
        let event = self.event;
        let callback = wasm_bindgen::closure::Closure::once_into_js(move || {
            let std::panic::AssertUnwindSafe(proxy) = proxy;
            if !super::panic_hook::is_panicked() {
                proxy.send_event(event).ok();
            }
        });
        match web_sys::window() {
            Some(window) => window.queue_microtask(callback.unchecked_ref()),
            None => { self.step(web_math::ResizeRedrawEvent::Drawing); }
        }
    }

    /// The microtask ran: whether the frame is still owed.
    pub(super) fn fired(&self) -> bool {
        self.step(web_math::ResizeRedrawEvent::Fired) == Some(web_math::ResizeRedrawEffect::Draw)
    }
}

impl Running {
    fn max_dim(&self) -> u32 {
        self.draw.gpu().map_or(CPU_MAX_DIM, |side| side.gpu.device.limits().max_texture_dimension_2d.max(1))
    }

    pub(super) fn resize_surface(&mut self, window: &Window, size: winit::dpi::PhysicalSize<u32>, scale: f32) {
        let max_dim = self.max_dim();
        if self.document {
            // The canvas covers a band of the page: size it before the box is measured.
            let (view, band) = band_css(window, scale, max_dim);
            set_band_height(window, band);
            self.app.rt_mut().set_band(band, view);
        }
        let size = window.canvas().map_or(size, |c| canvas_physical(&c, size, scale));
        self.suspended = size.width == 0 || size.height == 0;
        if self.suspended {
            self.frame_reports.clear_input();
            self.last_presented = None;
            if let Some(side) = self.draw.gpu_mut() {
                side.damage.reset();
                side.renderer.disarm_pose();
                let _ = gpu::unconfigure_surface(side);
            }
            if let Some(cpu) = self.draw.cpu_mut() { cpu.on_host_resized(); }
            return;
        }
        let next = (size.width.min(max_dim), size.height.min(max_dim));
        let document = self.document;
        let hidden = !self.shared.is_visible();
        let occluded = self.raf_wake.is_occluded();
        if let Some(side) = self.draw.gpu_mut() {
            match web_math::plan_web_surface_resize(
                side.backend,
                (side.config.width, side.config.height),
                next,
                document,
                hidden,
                occluded,
                gpu::surface_health(side),
            ) {
                web_math::WebResizeSurfaceAction::Configure { size: kept } => {
                    gpu::on_resized(side);
                    side.config.width = kept.0;
                    side.config.height = kept.1;
                    side.damage.reset();
                    side.renderer.disarm_pose();
                    gpu::configure_surface(side);
                    self.last_presented = None;
                }
                web_math::WebResizeSurfaceAction::DeferConfigureWhileCovered { size: kept } => {
                    side.config.width = kept.0;
                    side.config.height = kept.1;
                    side.damage.reset();
                    side.renderer.disarm_pose();
                    gpu::on_covered_resized(side);
                    self.last_presented = None;
                }
                web_math::WebResizeSurfaceAction::Keep => {}
            }
            self.size = (side.config.width, side.config.height);
        } else {
            if self.size != next { self.last_presented = None; }
            if let Some(cpu) = self.draw.cpu_mut() { cpu.on_host_resized(); }
            self.size = next;
        }
        self.set_surface_viewport((next.0 as f32 / scale, next.1 as f32 / scale), scale);
    }

    /// Unconfigures this canvas's WebGPU `GPUCanvasContext` if configured, invalidating cached
    /// presentation state so the next visible reveal forces a full repaint.
    pub(in crate::platform::web) fn unconfigure_webgpu_surface(&mut self) -> bool {
        if let Some(side) = self.draw.gpu_mut()
            && gpu::unconfigure_surface(side)
        {
            self.frame_touch.mark_full();
            self.last_presented = None;
            return true;
        }
        false
    }

    /// Reconfigures an intentionally unconfigured WebGPU surface and marks a full repaint.
    pub(in crate::platform::web) fn reconfigure_webgpu_surface(&mut self) {
        if let Some(side) = self.draw.gpu_mut()
            && gpu::is_unconfigured(side)
        {
            side.damage.reset();
            side.renderer.disarm_pose();
            gpu::configure_surface(side);
            self.frame_touch.mark_full();
            self.last_presented = None;
        }
    }

    /// Reconfigures an unconfigured WebGPU surface once the canvas is visible and non-zero.
    pub(in crate::platform::web) fn ensure_webgpu_surface_configured(&mut self) {
        let covered = web_math::web_surface_covered(
            !self.shared.is_visible(),
            self.suspended,
            self.raf_wake.is_occluded(),
        );
        if !covered {
            self.reconfigure_webgpu_surface();
        }
    }

    /// Puts a page's canvas where the band it just drew starts in the document. The browser's
    /// compositor scrolls those pixels itself, at its own rate, until the window nears the band's
    /// edge and the next frame draws a new one.
    pub(super) fn sync_band(&mut self, window: &Window) {
        if !self.document { return; }
        let top = self.app.rt().page_offset();
        if self.band == Some(top) { return; }
        self.band = Some(top);
        if let Some(canvas) = window.canvas() {
            canvas.style().set_property("transform", super::page::fmt_translate_y(top).as_str()).ok();
        }
    }
}

/// A page's band in CSS points: `view`, how much of the document the window shows at once, and
/// `band`, the canvas that covers it. The view height is the *largest* viewport (`100lvh`), so a
/// phone's toolbar coming and going never changes the band. The skirt is clamped so the texture
/// stays inside the device's limit; a viewport already at the limit has no skirt.
pub(super) fn band_css(window: &Window, scale: f32, max_dim: u32) -> (f32, f32) {
    let scale = scale.max(1e-3);
    let reported = large_viewport();
    let view = if reported > 0.0 { reported } else { window.inner_size().height as f32 / scale };
    let max = max_dim as f32 / scale;
    let band = (view + 2.0 * SKIRT).min(max.max(view));
    (view, band)
}

/// The canvas's CSS height is its band, in points.
pub(super) fn set_band_height(window: &Window, band: f32) {
    if let Some(canvas) = window.canvas() {
        let height = super::page::fmt_px(band);
        if canvas.style().get_property_value("height").unwrap_or_default() != height.as_str() {
            canvas.style().set_property("height", height.as_str()).ok();
        }
    }
}

/// The canvas's size in device pixels: its CSS box times `scale` when the browser's own
/// `devicePixelContentBoxSize` (what winit reports) disagrees, as Chromium's emulated device
/// scale does by reporting CSS pixels. Trusting it would lay out at a fraction of the box.
fn canvas_physical(canvas: &web_sys::HtmlCanvasElement, reported: winit::dpi::PhysicalSize<u32>, scale: f32) -> winit::dpi::PhysicalSize<u32> {
    let rect = canvas.get_bounding_client_rect();
    let (w, h) = (rect.width() as f32, rect.height() as f32);
    if w <= 0.0 || h <= 0.0 { return reported; }
    let fix = |got: u32, css: f32| { let want = (css * scale).round().max(1.0); if (got as f32 - want).abs() > scale.ceil() + 1.0 { want as u32 } else { got } };
    winit::dpi::PhysicalSize::new(fix(reported.width, w), fix(reported.height, h))
}