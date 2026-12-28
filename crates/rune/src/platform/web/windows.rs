//! `wasm32` browser-shell adapter around [`super::web_math::in_canvas::InCanvasManager`].
//!
//! Renders dynamically opened windows (`open_window`, `App::window` without `canvas_id`) and
//! overlays (`App::overlay`, `AppHandle::overlay`) inside the owning canvas on both CPU 2D
//! (`CpuPainter` + BGRA source-over) and GPU (WebGPU / WebGL2 via `Renderer::draw_over`) paths,
//! and routes pointer, wheel, keyboard, and IME events to the topmost / focused in-canvas frame.

use crate::platform::web::app::WebAppExt as _;
#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::cell::RefCell;
use std::sync::{Arc, OnceLock};

use rune_paint::SpatialNode;
use rune_window::event::{ElementState, MouseScrollDelta, WindowEvent};
use rune_window::event_loop::EventLoopProxy;
use rune_window::window::Window;

use crate::render::cpu_boot::{CpuPainter, Scene, Target};
use crate::render::{Instance, Renderer};
use crate::window::{RestEffect, RestEvent};
use crate::Waker;

use super::gpu::GpuSide;
use super::web_math::in_canvas::{
    InCanvasManager, PendingWebOverlay, WebOverlayDefaults,
    compose::{self, build_window_instances, composite_bgra_over, padded_shadow_bounds_px},
    machine::InCanvasRestOutcome,
};
use super::{Running, Wake, input, web_math};

thread_local! {
    static OPENED_WAKE: RefCell<Option<EventLoopProxy<Wake>>> = const { RefCell::new(None) };
}
static NOTIFY_OPENED: OnceLock<fn()> = OnceLock::new();

/// Registers the primary browser event loop proxy so [`crate::open_window`] wakes the loop even
/// when called from timers, `on_ready`, or async tasks.
pub(super) fn install_wake(proxy: &EventLoopProxy<Wake>) {
    NOTIFY_OPENED.set(notify_opened_impl).ok();
    OPENED_WAKE.with(|slot| *slot.borrow_mut() = Some(proxy.clone()));
}

/// Clears the thread-local wake proxy when the browser event loop exits.
pub(super) fn clear_wake() { OPENED_WAKE.with(|slot| *slot.borrow_mut() = None); }

fn notify_opened_impl() {
    OPENED_WAKE.with(|slot| { if let Some(proxy) = slot.borrow().as_ref() { proxy.send_event(Wake::App).ok(); } });
}

/// Wakes the running browser event loop when [`crate::open_window`] queues a window spec.
pub(crate) fn notify_opened() {
    if let Some(&hook) = NOTIFY_OPENED.get() { hook(); }
}

struct SlotGpu {
    renderer: Renderer,
    format: rune_gpu::TextureFormat,
    srgb_blend: bool,
}

impl SlotGpu {
    fn finish_cache_trim(
        rt: &mut crate::runtime::RuntimeCore,
        caches_before: usize,
        tiles_before: usize,
    ) -> bool {
        let atlas = &mut rt.text.atlas;
        let resident = &atlas.resident_caches;
        atlas.resident_cache_tiles.retain(|node, _| resident.contains_key(node));
        let evicted = atlas.resident_caches.len() != caches_before
            || atlas.resident_cache_tiles.len() != tiles_before;
        if evicted {
            rt.invalidate();
        }
        evicted
    }

    fn trim_unused(&mut self, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let (cb, tb) = (rt.text.atlas.resident_caches.len(), rt.text.atlas.resident_cache_tiles.len());
        self.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        self.renderer.trim_unused(&mut rt.text.atlas.resident_caches, &rt.images);
        Self::finish_cache_trim(rt, cb, tb)
    }

    fn give_back(&mut self, all: bool, rt: &mut crate::runtime::RuntimeCore) -> bool {
        let (cb, tb) = (rt.text.atlas.resident_caches.len(), rt.text.atlas.resident_cache_tiles.len());
        self.renderer.core.sync_outline_used_rows(rt.text.atlas.outlines.rows());
        let _ = self.renderer.give_back(all, &mut rt.text.atlas.resident_caches, &rt.images);
        let _ = self.renderer.core.shrink_empty_glyph_atlas(&rt.text.atlas);
        self.renderer.trim_uploads();
        Self::finish_cache_trim(rt, cb, tb)
    }
}

struct SlotCpu {
    painter: CpuPainter,
    buffer: Vec<u8>,
    size: (u32, u32),
}

impl SlotCpu {
    fn new() -> Self {
        Self { painter: CpuPainter::new(1), buffer: Vec::new(), size: (0, 0) }
    }
}

/// Per-canvas in-canvas window/overlay host owned by [`Running`].
#[derive(Default)]
pub(super) struct WebWindows {
    pub(super) manager: InCanvasManager,
    pub(super) overlay_defaults: WebOverlayDefaults,
    gpu: Vec<Option<SlotGpu>>,
    cpu: Vec<Option<SlotCpu>>,
    staged: Vec<Instance>,
    spatial_scratch: Vec<SpatialNode>,
    /// True when the last `step_all` reported animating or pending redraw work.
    last_wants_redraw: bool,
    last_live_pending: bool,
    last_deadline: Option<f64>,
    cpu_render_tier: Option<crate::RenderTier>,
    /// True for the primary canvas that drains global [`crate::open_window`] calls.
    pub(super) owns_global_opened: bool,
}

impl WebWindows {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        primary_key: impl Into<String>,
        canvas_size: (f32, f32),
        scale: f32,
        dark: bool,
        waker: Waker,
        live_waker: Waker,
        overlay_defaults: WebOverlayDefaults,
        owns_global_opened: bool,
        initial_windows: Vec<crate::AnyWindowSpec>,
        initial_overlays: Vec<PendingWebOverlay>,
    ) -> Self {
        let mut manager = InCanvasManager::new(primary_key, canvas_size, scale, dark, waker, live_waker);
        for spec in initial_windows {
            manager.open_spec(spec);
        }
        for ov in initial_overlays {
            manager.add_overlay(ov);
        }
        Self {
            manager,
            overlay_defaults,
            gpu: Vec::new(),
            cpu: Vec::new(),
            staged: Vec::new(),
            spatial_scratch: Vec::new(),
            last_wants_redraw: false,
            last_live_pending: false,
            last_deadline: None,
            cpu_render_tier: None,
            owns_global_opened,
        }
    }

    pub(super) fn drop_slot_caches(&mut self, removed: &[usize]) {
        for &idx in removed {
            if let Some(slot) = self.gpu.get_mut(idx) { *slot = None; }
            if let Some(slot) = self.cpu.get_mut(idx) { *slot = None; }
        }
    }

    /// Releases retained CPU painter caches and BGRA buffers across all live slots on tab hide.
    pub(super) fn give_back_cpu(&mut self) {
        let mut resident = Default::default();
        let mut dropped_active = false;
        for slot in self.cpu.iter_mut().flatten() {
            dropped_active |= slot.painter.give_back(true, &mut resident);
            slot.buffer = Vec::new();
            slot.size = (0, 0);
        }
        if dropped_active {
            self.manager.for_each_rt_mut(|rt| {
                rt.text.atlas.resident_caches.clear();
                rt.invalidate();
            });
        }
        self.spatial_scratch = Vec::new();
    }

    fn give_back_slot_renderers(&mut self, idx: usize, all: bool) -> bool {
        let Some(rt) = self.manager.slot_rt_mut(idx) else { return false };
        let mut evicted = false;
        if let Some(cpu) = self.cpu.get_mut(idx).and_then(Option::as_mut) {
            if cpu.painter.give_back(all, &mut rt.text.atlas.resident_caches) {
                rt.invalidate();
                evicted = true;
            }
            if all {
                cpu.buffer = Vec::new();
                cpu.size = (0, 0);
            }
        }
        if let Some(gpu) = self.gpu.get_mut(idx).and_then(Option::as_mut) {
            evicted |= gpu.give_back(all, rt);
        }
        evicted
    }

    fn apply_rest_outcome(&mut self, outcome: InCanvasRestOutcome) -> (bool, bool) {
        let (mut needs_redraw, mut dirty_unseen) = (outcome.needs_redraw, outcome.dirty_unseen);
        for action in outcome.actions {
            let all = matches!(action.effect, RestEffect::GiveBackAll);
            let evicted = match action.effect {
                RestEffect::TrimUnused => self
                    .gpu
                    .get_mut(action.slot)
                    .and_then(Option::as_mut)
                    .zip(self.manager.slot_rt_mut(action.slot))
                    .is_some_and(|(gpu, rt)| gpu.trim_unused(rt)),
                RestEffect::GiveBackUnused | RestEffect::GiveBackAll => {
                    self.give_back_slot_renderers(action.slot, all)
                }
            };
            if evicted {
                if all { dirty_unseen = true; } else { needs_redraw = true; }
            }
        }
        self.refresh_deadline();
        (needs_redraw, dirty_unseen)
    }

    /// Refreshes cached earliest child wake deadline after callbacks or covered wakes.
    pub(super) fn refresh_deadline(&mut self) {
        self.last_deadline = self.manager.earliest_wake_deadline();
    }

    /// Advances due child timers while covered without drawing and refreshes `last_deadline`.
    pub(super) fn covered_wake_due(&mut self, now: crate::time::Instant) -> bool {
        let (dirty, next_deadline) = self.manager.covered_wake_due(now);
        self.last_deadline = next_deadline;
        dirty
    }

    pub(super) fn step_rest(&mut self, event: RestEvent) -> bool {
        let outcome = self.manager.step_rest_windows(event);
        self.apply_rest_outcome(outcome).0
    }

    pub(super) fn step_rest_unseen(&mut self) -> bool {
        let outcome = self.manager.step_rest_windows(RestEvent::Unseen);
        self.apply_rest_outcome(outcome).1
    }

    pub(super) fn trim_unused_covered(&mut self) -> bool {
        let dirty = self.manager.trim_unused_covered();
        self.refresh_deadline();
        dirty
    }

    pub(super) fn give_back_slots(&mut self, slots: &[usize]) {
        for &idx in slots { let _ = self.give_back_slot_renderers(idx, true); }
        self.refresh_deadline();
    }

    /// Releases retained GPU caches on every live in-canvas slot when the browser tab is hidden.
    pub(super) fn give_back_gpu(&mut self) {
        let _ = self.step_rest_unseen();
        if self.gpu.iter().any(Option::is_some) {
            let gpu_slots = &mut self.gpu;
            self.manager.for_each_slot_rt_mut(|idx, rt| {
                let Some(slot) = gpu_slots.get_mut(idx).and_then(Option::as_mut) else { return };
                let had_images = !rt.images.pages.is_empty();
                rt.drop_images();
                rt.rest();
                if had_images | slot.give_back(true, rt) {
                    rt.invalidate();
                }
            });
        }
        self.staged = Vec::new();
        self.spatial_scratch = Vec::new();
    }

    pub(super) fn poll_gpu_checks(&mut self, gpu: &crate::render::Gpu) -> bool {
        let mut settled = false;
        for slot in self.gpu.iter_mut().flatten() {
            settled |= slot.renderer.poll_breaker_checks(&gpu.device);
        }
        settled
    }

    pub(super) fn release_gpu(&mut self, cpu_tier: Option<crate::RenderTier>) {
        self.gpu.clear();
        self.cpu_render_tier = cpu_tier;
        self.manager.for_each_rt_mut(|rt| {
            crate::window::cpu_takes_atlases_back(rt);
            super::draw::sync_rt_cpu(rt, cpu_tier);
            rt.reset_shader_statuses();
        });
        self.manager.sync_window_gpu_adapter_info(None, |_| false);
    }

    pub(super) fn set_cpu_render_tier(&mut self, tier: Option<crate::RenderTier>) -> bool {
        self.cpu_render_tier = tier;
        super::draw::sync_cpu_children(&mut self.manager, tier)
    }

    /// Drops GPU & CPU resources and marks every live window/overlay permanently closed.
    pub(super) fn shutdown(&mut self) {
        self.gpu.clear();
        self.cpu.clear();
        self.staged.clear();
        self.spatial_scratch.clear();
        self.manager.shutdown();
    }

    pub(super) fn wants_redraw(&self) -> bool { self.last_wants_redraw }
    pub(super) fn has_live_pending(&self) -> bool { self.last_live_pending }
    pub(super) fn earliest_deadline(&self) -> Option<f64> { self.last_deadline }
    pub(super) fn has_live_renderer(&self, idx: usize) -> bool { self.gpu.get(idx).is_some_and(Option::is_some) }
    pub(super) fn sync_handover_gpu(&mut self, adapter_info: Option<Arc<rune_gpu::AdapterInfo>>) {
        self.cpu_render_tier = None; if !self.manager.has_visible() { return; }
        let gpu = &self.gpu;
        self.manager.for_each_slot_rt_mut(|idx, child| {
            let live = gpu.get(idx).is_some_and(Option::is_some);
            if child.renderer_kind() != crate::RendererKind::Gpu {
                child.invalidate_text_atlas(); child.set_renderer_kind(crate::RendererKind::Gpu);
            }
            super::draw::sync_rt_gpu(child, live.then(|| adapter_info.clone()).flatten());
        });
        self.manager.sync_window_gpu_adapter_info(adapter_info.as_ref(), |idx| self.has_live_renderer(idx));
    }

    pub(super) fn step(&mut self, dt: f64) -> bool {
        if !self.manager.has_visible() {
            (self.last_wants_redraw, self.last_live_pending, self.last_deadline) = (false, false, None);
            return false;
        }
        let summary = self.manager.step_all(dt);
        self.last_wants_redraw = summary.wants_redraw;
        self.last_live_pending = summary.live_pending;
        self.last_deadline = summary.earliest_deadline;
        summary.animating
    }

    /// Encodes every visible in-canvas window and overlay over `target` in bottom-to-top z-order
    /// using [`Renderer::draw_over`]. Zero overhead when no in-canvas entries are visible.
    pub(super) fn draw_gpu_over(
        &mut self,
        side: &GpuSide,
        encoder: &mut rune_gpu::CommandEncoder,
        target: &rune_gpu::TextureView,
        canvas_px: (u32, u32),
        proxy: &EventLoopProxy<Wake>,
    ) {
        if !self.manager.has_visible() || canvas_px.0 == 0 || canvas_px.1 == 0 { return; }
        let (format, srgb_blend) = (side.renderer.format(), side.renderer.srgb_blend());
        let adapter_info = Arc::new(side.gpu.adapter.get_info());
        let (gpu_slots, staged, spatial) = (&mut self.gpu, &mut self.staged, &mut self.spatial_scratch);
        self.manager.for_each_visible_draw(srgb_blend, |idx, style, rt| {
            if gpu_slots.len() <= idx { gpu_slots.resize_with(idx + 1, || None); }
            let needs_new = gpu_slots[idx]
                .as_ref()
                .is_none_or(|g| g.format != format || g.srgb_blend != srgb_blend);
            if needs_new {
                match Renderer::try_new(&side.gpu.device, format) {
                    Ok(mut renderer) => {
                        renderer.attach_gpu(&side.gpu);
                        let check_proxy = proxy.clone();
                        renderer.set_uber_check_wake(Arc::new(move || {
                            check_proxy.send_event(Wake::GpuCheck).ok();
                        }));
                        renderer.set_srgb_blend(srgb_blend);
                        renderer.attach_text(&mut rt.text.atlas);
                        rt.set_outline_gliding(side.gpu.outline_gliding());
                        rt.invalidate_text_atlas();
                        super::draw::sync_rt_gpu(rt, Some(adapter_info.clone()));
                        gpu_slots[idx] = Some(SlotGpu { renderer, format, srgb_blend });
                    }
                    Err(err) => {
                        gpu_slots[idx] = None; rt.set_render_tier(None); rt.set_gpu_adapter_info(None);
                        let msg = format!("failed to build renderer for in-canvas window: {err}");
                        web_sys::console::warn_1(&format!("rune: {msg}").into());
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Surface,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::SurfaceUnavailable,
                            rt.window_key(),
                            &msg,
                        );
                        return;
                    }
                }
            }
            let Some(slot_gpu) = gpu_slots[idx].as_mut() else { return };
            if rt.renderer_kind() != crate::RendererKind::Gpu {
                slot_gpu.renderer.attach_text(&mut rt.text.atlas);
                rt.set_outline_gliding(side.gpu.outline_gliding());
                rt.invalidate_text_atlas();
                super::draw::sync_rt_gpu(rt, Some(adapter_info.clone()));
            }
            slot_gpu.renderer.upload_images(&side.gpu.device, &side.gpu.queue, &mut rt.images);
            slot_gpu.renderer.set_frame_wake(rt.live_wake());
            for spec in rt.take_prewarm_shaders() { slot_gpu.renderer.prewarm_shader(&side.gpu.device, &spec); }
            crate::frame::host_step::watch_element_shaders(&mut slot_gpu.renderer, &side.gpu, rt);
            build_window_instances(&rt.instances, style, staged);
            if staged.is_empty() { return; }
            slot_gpu.renderer.set_fade_stops(rt.fade_stops());
            slot_gpu.renderer.set_dither(rt.dither());
            slot_gpu.renderer.set_element_shaders(rt.element_shaders());
            slot_gpu.renderer.set_layer_masks(rt.layer_masks());
            slot_gpu.renderer.set_layer_motion_blurs(rt.layer_motion_blurs());
            slot_gpu.renderer.set_layer_scroll_fade_blurs(rt.layer_scroll_fade_blurs());
            slot_gpu.renderer.set_layer_drop_shadows(rt.layer_drop_shadows());
            slot_gpu.renderer.set_layer_render_effects(&compose::shift_window_render_effects(rt.layer_render_effects(), staged.len(), rt.instances.len(), style));
            slot_gpu.renderer.set_backdrop_filters(rt.backdrop_filters()); slot_gpu.renderer.set_backdrop_blur_batching(rt.backdrop_blur_batching());
            slot_gpu.renderer.set_effect_backdrops(rt.effect_backdrops());
            compose::shift_window_spatial_nodes(rt.spatial_nodes(), compose::content_rect_px(style), spatial);
            slot_gpu.renderer.set_spatial_nodes(spatial);
            slot_gpu.renderer.prepare_ui(&side.gpu.device, &side.gpu.queue, &mut rt.text.atlas, staged, canvas_px);
            slot_gpu.renderer.draw_over(encoder, target);
        });
        self.manager.sync_window_gpu_adapter_info(Some(&adapter_info), |idx| self.has_live_renderer(idx));
    }
    pub(super) fn before_submit(&self, enc: &mut rune_gpu::CommandEncoder) { for s in self.gpu.iter().flatten() { s.renderer.before_submit(enc); } }

    /// Paints every visible in-canvas window and overlay onto `dst` (premultiplied BGRA8) in
    /// bottom-to-top z-order and returns the dirty pixel rects that were modified.
    pub(super) fn paint_cpu_over(
        &mut self,
        dst: &mut [u8],
        canvas_px: (u32, u32),
        dirty_out: &mut Vec<[u32; 4]>,
    ) -> bool {
        dirty_out.clear();
        if !self.manager.has_visible() || canvas_px.0 == 0 || canvas_px.1 == 0 { return false; }
        let (cpu_slots, staged, spatial, cpu_tier) = (&mut self.cpu, &mut self.staged, &mut self.spatial_scratch, self.cpu_render_tier);
        let (mut any, mut tier_changed) = (false, false);
        self.manager.for_each_visible_draw(true, |idx, mut style, rt| {
            let Some(bounds) = padded_shadow_bounds_px(style.outer, style.shadow, style.focused, style.scale, canvas_px) else {
                return;
            };
            let bw = bounds[2].saturating_sub(bounds[0]);
            let bh = bounds[3].saturating_sub(bounds[1]);
            if bw == 0 || bh == 0 { return; }
            if cpu_slots.len() <= idx { cpu_slots.resize_with(idx + 1, || None); }
            let slot_cpu = cpu_slots[idx].get_or_insert_with(SlotCpu::new);
            if rt.renderer_kind() != crate::RendererKind::Cpu {
                crate::window::cpu_takes_atlases_back(rt);
                tier_changed |= super::draw::sync_rt_cpu(rt, cpu_tier);
            } else { tier_changed |= rt.set_render_tier(cpu_tier); }
            if slot_cpu.size != (bw, bh) {
                slot_cpu.buffer.clear();
                slot_cpu.buffer.resize(bw as usize * bh as usize * 4, 0);
                slot_cpu.painter.forget();
                slot_cpu.size = (bw, bh);
            }
            let s = if style.scale.is_finite() && style.scale > 0.0 { style.scale } else { 1.0 };
            let ox_pt = bounds[0] as f32 / s;
            let oy_pt = bounds[1] as f32 / s;
            style.outer[0] -= ox_pt;
            style.outer[1] -= oy_pt;
            style.content[0] -= ox_pt;
            style.content[1] -= oy_pt;
            slot_cpu.painter.fill_masks(&mut rt.text.atlas);
            build_window_instances(&rt.instances, style, staged);
            compose::shift_window_spatial_nodes(rt.spatial_nodes(), compose::content_rect_px(style), spatial); let win_re = compose::shift_window_render_effects(rt.layer_render_effects(), staged.len(), rt.instances.len(), style);
            let mut scene = Scene::new(staged, &rt.text.atlas, &rt.images, (bw, bh), [0.0; 4])
                .srgb_blend(rt.srgb_blend())
                .dither(rt.dither())
                .fade_stops(rt.fade_stops())
                .backdrop_filters(rt.backdrop_filters()).layer_render_effects(&win_re)
                .lcd(false)
                .font_smoothing(rt.font_smoothing());
            if !spatial.is_empty() { scene = scene.spatial_nodes(spatial); }
            let painted_ok = slot_cpu.painter.paint(&scene, &mut Target::new(&mut slot_cpu.buffer, bw, bh)).is_ok()
                || slot_cpu.painter.paint(&scene.degraded(true), &mut Target::new(&mut slot_cpu.buffer, bw, bh)).is_ok();
            if painted_ok {
                composite_bgra_over(dst, canvas_px, &slot_cpu.buffer, (bw, bh), (bounds[0], bounds[1]));
                dirty_out.push(bounds);
                any = true;
            }
        });
        self.manager.sync_window_gpu_adapter_info(None, |_| false);
        self.last_wants_redraw |= tier_changed;
        any
    }
}

impl Running {
    /// Routes winit window input to visible/focused in-canvas windows before the primary app sees
    /// it. Returns `Some(redraw)` when handled here, or `None` to fall through to the primary app.
    pub(super) fn in_canvas_window_input(
        &mut self,
        event: &WindowEvent,
        window: &Arc<Window>,
        wheel_meta: Option<crate::input::host_events::WebWheelMeta>,
    ) -> Option<bool> {
        if !self.in_canvas.manager.has_visible() && self.in_canvas.manager.focused_slot().is_none() {
            return None;
        }
        let scale = window.scale_factor() as f32;
        match event {
            WindowEvent::CursorMoved { position, .. } if !self.app.rt().touching() => {
                let s = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
                let pos = (position.x as f32 / s, position.y as f32 / s);
                let out = self.in_canvas.manager.pointer_move(pos);
                if out.consumed {
                    if self.app.rt().pointer().is_some() {
                        self.app.rt_mut().pointer_leave();
                    }
                    if let Some(c) = out.cursor {
                        self.cursor.apply(window, c, true);
                    }
                    return Some(out.redraw);
                }
                if out.redraw {
                    self.frame_touch.mark_full();
                }
                None
            }
            WindowEvent::CursorLeft { .. } if !self.app.rt().touching() => {
                if self.in_canvas.manager.pointer_leave() {
                    self.frame_touch.mark_full();
                }
                None
            }
            WindowEvent::MouseInput { button, state, .. } if !self.app.rt().touching() => {
                let pressed = *state == ElementState::Pressed;
                let mapped = crate::window::pointer_button(*button);
                let mods = crate::window::map_mods(self.input.mods);
                let out = self.in_canvas.manager.mouse_button(
                    mapped,
                    pressed,
                    mods,
                    self.input.is_mac,
                    &mut self.input.control_click,
                );
                if out.focus_changed {
                    self.app.set_window_focus(out.primary_focused);
                    self.input.mirror.invalidate();
                }
                let (drained, _) = self.drain_in_canvas();
                if out.consumed {
                    if let Some(c) = out.cursor {
                        self.cursor.apply(window, c, true);
                    }
                    if matches!(out.action, Some(crate::input::host_events::ButtonAction::SecondaryDown))
                        && let Some((rt, _)) = self.in_canvas.manager.focused_rt()
                    {
                        input::sync_secondary(&self.input.handle, rt.secondary_claim_web());
                    }
                    if out.focus_text_field {
                        self.sync_input(true);
                    } else if let Some(act) = out.action {
                        let req = crate::input::host_events::web_mouse_activate(act);
                        let phf = self.input.preserve_host_focus;
                        let should = self
                            .in_canvas
                            .manager
                            .focused_rt()
                            .is_some_and(|(rt, _)| web_math::focus_policy::should_activate_web_for_policy(req, rt, phf));
                        self.sync_input(should);
                    }
                    return Some(out.redraw || drained);
                }
                if out.redraw || drained {
                    self.frame_touch.mark_full();
                }
                None
            }
            WindowEvent::MouseWheel { delta, phase, inverted, .. } => {
                let points = self.input.wheel_line_points(self.app.rt().wheel_line(), matches!(delta, MouseScrollDelta::LineDelta(_, _)));
                let (phase, cancelled) = crate::input::host_events::gesture_step(*phase);
                let wheel = crate::input::host_events::web_mouse_wheel_input_with_meta(
                    *delta,
                    phase,
                    cancelled,
                    scale,
                    crate::window::map_mods(self.input.mods),
                    self.input.is_mac,
                    points,
                    wheel_meta,
                );
                let (redraw, used) = self.in_canvas.manager.mouse_wheel_with_inverted(wheel, self.input.document, self.input.fit_height, *inverted)?;
                if let Some(used) = used {
                    input::sync_wheel(&self.input.handle, used);
                }
                Some(redraw)
            }
            WindowEvent::KeyboardInput { event, is_synthetic: false, .. }
                if self.in_canvas.manager.focused_slot().is_some() =>
            {
                let is_down = event.state == ElementState::Pressed;
                if is_down && let Some((rt, _)) = self.in_canvas.manager.focused_rt_mut() {
                    let _ = rt.take_key_consumed();
                    let _ = rt.take_tab_exit();
                }
                let redraw = self.in_canvas.manager.keyboard(event, self.input.mods)?;
                if is_down && let Some((rt, _)) = self.in_canvas.manager.focused_rt_mut() {
                    input::sync_key(&self.input.handle, rt.take_key_consumed());
                    if rt.take_tab_exit().is_some() {
                        input::sync_tab_exit(&self.input.handle);
                    }
                }
                let (drained, _) = self.drain_in_canvas();
                if redraw || drained {
                    let activate = if is_down {
                        let phf = self.input.preserve_host_focus;
                        self.in_canvas
                            .manager
                            .focused_rt()
                            .is_some_and(|(rt, _)| web_math::focus_policy::should_activate_web_for_policy(
                                crate::input::host_events::WebActivate::Always,
                                rt,
                                phf,
                            ))
                    } else {
                        false
                    };
                    self.sync_input(activate);
                }
                Some(redraw || drained)
            }
            _ => None,
        }
    }

    /// Routes DOM bridge focus, leave, key, IME, edit, paste, and secondary-browser events when an
    /// in-canvas window owns keyboard focus. Returns `Some(redraw)` when handled here.
    pub(super) fn in_canvas_bridge_event(
        &mut self,
        event: &mut rune_json::Value,
        window: &Arc<Window>,
    ) -> Option<bool> {
        let kind = event["kind"].as_str()?;
        if kind == "focus" {
            let focused = event["focused"].as_bool().unwrap_or(false);
            if !self.in_canvas.manager.set_host_focused(focused) {
                self.frame_touch.mark_full();
                return Some(true);
            }
            return None;
        }
        if kind == "leave" && self.in_canvas.manager.pointer_leave() {
            self.frame_touch.mark_full();
        }
        self.in_canvas.manager.focused_slot()?;
        let mut activate_field = false;
        let mut escape_blur = false;
        let is_key = kind == "key";
        match kind {
            "edit" | "selection" | "preedit" => {
                let mirror = &mut self.input.mirror;
                self.in_canvas.manager.with_focused_driver(|rt, app, _| {
                    rt.web_edit(app, event, mirror);
                    let _ = rt.frame(app, 0.0);
                });
            }
            "field_copy" | "field_cut" => {
                let cut = kind == "field_cut";
                let key = event["key"].as_str().unwrap_or_default();
                let mirror = &mut self.input.mirror;
                let text = self.in_canvas.manager.with_focused_driver(|rt, app, _| {
                    let text = rt.web_field_clipboard(app, key, cut, mirror);
                    let _ = rt.frame(app, 0.0);
                    text
                }).flatten();
                if let Some(text) = text { input::sync_field_copy(&self.input.handle, &text); }
            }
            "paste" => if !self.in_canvas_paste(event) { return Some(false); },
            "secondary_browser" => {
                if let Some((rt, _)) = self.in_canvas.manager.focused_rt_mut() { rt.secondary_abandon(); }
                return Some(false);
            }
            "ime" => {
                let mirror = &mut self.input.mirror;
                let changed = self.in_canvas.manager.with_focused_driver(|rt, app, _| {
                    let ok = rt.web_ime(app, event, mirror);
                    if ok { let _ = rt.frame(app, 0.0); }
                    ok
                }).unwrap_or(false);
                if !changed {
                    return Some(false);
                }
            }
            "key" => {
                activate_field = self
                    .in_canvas
                    .manager
                    .with_focused_driver(|rt, app, _| {
                        let _ = rt.take_key_consumed();
                        let _ = rt.take_tab_exit();
                        let act = rt.web_key(app, event);
                        let _ = rt.frame(app, 0.0);
                        act
                    })
                    .unwrap_or(false);
            }
            "field_blur" => {
                let key = event["key"].as_str().unwrap_or_default();
                let escape = event["escape"].as_bool().unwrap_or(false);
                let changed = self
                    .in_canvas
                    .manager
                    .with_focused_driver(|rt, app, _| {
                        if !rt.web_field_blur_with_escape(key, escape) {
                            return false;
                        }
                        let _ = rt.frame(app, 0.0);
                        true
                    })
                    .unwrap_or(false);
                if !changed {
                    return Some(false);
                }
                escape_blur = escape;
            }
            "canvas_blur" => {
                let escape = event["escape"].as_bool().unwrap_or(false);
                let changed = self
                    .in_canvas
                    .manager
                    .with_focused_driver(|rt, app, _| {
                        if !rt.web_canvas_blur_with_escape(escape) {
                            return false;
                        }
                        let _ = rt.frame(app, 0.0);
                        true
                    })
                    .unwrap_or(false);
                if !changed {
                    return Some(false);
                }
                escape_blur = escape;
            }
            _ => return None,
        }
        if is_key && let Some((rt, _)) = self.in_canvas.manager.focused_rt_mut() {
            input::sync_key(&self.input.handle, rt.take_key_consumed());
            if rt.take_tab_exit().is_some() {
                input::sync_tab_exit(&self.input.handle);
            }
        } else if escape_blur
            && self
                .in_canvas
                .manager
                .focused_rt()
                .is_some_and(|(rt, _)| web_math::focus_policy::has_rune_focus(rt))
        {
            input::sync_key(&self.input.handle, true);
            activate_field = true;
        }
        let _ = self.drain_in_canvas();
        if self.input.preserve_host_focus {
            activate_field = activate_field
                && self
                    .in_canvas
                    .manager
                    .focused_rt()
                    .is_some_and(|(rt, _)| web_math::focus_policy::has_rune_focus(rt));
        }
        self.sync_input(activate_field);
        if let Some((rt, _)) = self.in_canvas.manager.focused_rt() {
            self.cursor.apply(window, rt.cursor(), rt.pointer().is_some());
        }
        self.frame_touch.mark_full();
        Some(true)
    }

    /// Syncs IME caret (offset by content origin), mirror textarea, and copy text for the
    /// currently focused in-canvas window. Returns `true` when an in-canvas window owns focus.
    pub(super) fn sync_focused_in_canvas_input(&mut self, focus: bool) -> bool {
        let Some((rt, content)) = self.in_canvas.manager.focused_rt_mut() else {
            return false;
        };
        let rune_focused = web_math::focus_policy::has_rune_focus(rt);
        let (reset, caret) = crate::input::host_events::ime_sync_state(rt);
        let shifted = caret.map(|[x, y, w, h]| [x + content[0], y + content[1], w, h]);
        if self.input.caret != shifted {
            self.input.caret = shifted;
            if let Some([x, y, w, h]) = self.input.caret {
                input::sync_caret(&self.input.handle, x, y, w, h);
            }
        }
        self.input.sync_rune_focus_state(rune_focused);
        let step = rt.web_context_step(&mut self.input.mirror, reset);
        if step.cancel_ime { input::cancel_ime(&self.input.handle); }
        if step.sync_mirror { self.input.sync_mirror(); }
        let copy_rev = rt.web_copy_stamp();
        let slot_id = self.in_canvas.manager.focused_slot();
        let next_stamp = match (slot_id, copy_rev) {
            (Some(slot), Some(rev)) => input::CopyStamp::Active { owner: input::CopyOwner::InCanvas(slot), rev },
            _ => input::CopyStamp::Empty,
        };
        if self.input.copy_stamp != next_stamp {
            self.input.copy_stamp = next_stamp;
            let next_copy = match next_stamp {
                input::CopyStamp::Unchecked | input::CopyStamp::Empty => String::new(),
                input::CopyStamp::Active { .. } => self
                    .in_canvas
                    .manager
                    .with_focused_driver(|rt, app, _| rt.copy_text(app))
                    .flatten()
                    .unwrap_or_default(),
            };
            if self.input.copy_cache != next_copy {
                self.input.copy_cache = next_copy;
                input::sync_copy(&self.input.handle, &self.input.copy_cache);
            }
        }
        if focus {
            input::activate(&self.input.handle);
        }
        true
    }
}
