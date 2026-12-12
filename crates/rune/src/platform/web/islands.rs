//! Multi-canvas web island lifecycle: shared WebGPU device reuse across sibling canvases,
//! per-canvas input/resize/redraw routing, shared-state dirty fan-out, and clean single-island
//! `IslandHandle::unmount()`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use winit::event::WindowEvent;
use winit::event_loop::EventLoopProxy;
use winit::platform::web::WindowExtWebSys;
use winit::window::{Window, WindowId};

use crate::app::{IslandControl, SharedCore};
use crate::time::Instant;

use super::canvas::{self, MountedCanvases};
use super::web_math::islands::IslandRegistry;
use super::{Running, Wake, error, error_with_options, frame, gpu, health, page, web_math};

mod control;
mod pending;
mod start;

pub use pending::{mount_canvas, mount_island};
pub(crate) use pending::{PendingIsland, pending_from_app};
pub(super) use pending::{pending_from_app_resolved, pending_from_shared};

/// Shares an already-acquired WebGPU device with another `<canvas>` by creating a new
/// `wgpu::Surface` from the same `wgpu::Instance` and reusing the same adapter, device, and queue.
fn share_webgpu_canvas(
    shared: &crate::render::Gpu,
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<gpu::ReadyGpu, String> {
    let surface = shared
        .instance
        .create_surface(wgpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| e.to_string())?;
    let gpu = crate::render::Gpu::from_device(
        shared.instance.clone(),
        shared.adapter.clone(),
        shared.device.clone(),
        shared.queue.clone(),
    );
    Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
}

/// Clones the WebGPU handles from `gpu` when its backend is `BrowserWebGpu` so sibling islands
/// can create surfaces on the same device without requesting a second adapter or device.
pub(super) fn clone_shared_webgpu(gpu: &crate::render::Gpu) -> Option<crate::render::Gpu> {
    if gpu.adapter.get_info().backend != wgpu::Backend::BrowserWebGpu {
        return None;
    }
    Some(crate::render::Gpu::from_device(
        gpu.instance.clone(),
        gpu.adapter.clone(),
        gpu.device.clone(),
        gpu.queue.clone(),
    ))
}

struct IslandSlot {
    id: u64,
    control: Arc<IslandControl>,
    window_id: WindowId,
    window: Arc<Window>,
    borrowed: page::Borrowed,
    shared: Arc<SharedCore>,
    independent_shared: bool,
    independent_quit_unmounts: bool,
    running: Rc<RefCell<Option<Running>>>,
    resize_redraw: frame::ResizeRedraw,
    fonts: Rc<RefCell<Option<Vec<Vec<u8>>>>>,
    pending_gpu: Rc<RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    pending: Option<PendingIsland>,
    occluded: bool,
    lost: Rc<RefCell<Option<gpu::Loss>>>,
    _panic_target: super::panic_hook::TargetGuard,
}

impl IslandSlot {
    fn fail_gpu_init(&mut self, message: &str, mut on_gpu_fallback: Option<crate::app::OnGpuFallback>) {
        let canvas = self.window.canvas();
        self.borrowed.give_back_styles();
        let canvas_hidden_before = canvas.as_ref().is_some_and(health::canvas_hidden_or_detached);
        if self.independent_shared {
            self.shared.set_window_error(Some(message.to_owned()));
        }
        let fallback_prevented = canvas.as_ref().is_some_and(|c| {
            health::dispatch_gpu_fallback(c, crate::GpuFallbackStage::Init.as_str(), message)
        });
        if let Some(hook) = &mut on_gpu_fallback {
            let fallback = crate::GpuFallback::new(crate::GpuFallbackStage::Init, message);
            hook(&fallback);
        }
        let canvas_hidden_after = canvas.as_ref().is_some_and(health::canvas_hidden_or_detached);
        let quitting = self.control.unmount_requested()
            || (self.independent_quit_unmounts && self.shared.quitting.load(Ordering::Acquire));
        error_with_options(
            message,
            canvas.as_ref(),
            true,
            false,
            fallback_prevented,
            canvas_hidden_before,
            canvas_hidden_after,
            quitting,
        );
    }

    fn close(self) {
        self.control.mark_mounted(false);
        let running = self.running.borrow_mut().take();
        if let Some(mut r) = running {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
            r.close();
        }
        let pending = self.pending_gpu.borrow_mut().take();
        if let Some(Ok(ready)) = pending {
            let own_device = ready.gpu.adapter.get_info().backend != wgpu::Backend::BrowserWebGpu;
            drop(ready.renderer);
            if own_device {
                ready.gpu.device.destroy();
            }
        }
        drop(self.window);
        self.borrowed.give_back();
    }
}

type ReservedShared = Vec<(u64, Option<String>, web_sys::HtmlCanvasElement)>;

fn target_conflicts_with_live(
    registry: &IslandRegistry,
    elements: &MountedCanvases,
    queued: &[PendingIsland],
    reserved: &ReservedShared,
    target: canvas::TargetRef<'_>,
) -> Result<(), String> {
    if let Some(id) = target.registry_id {
        IslandRegistry::validate_canvas_id(id)?;
        let mut dup = registry.has_canvas(id)
            || reserved.iter().any(|(_, rid, _)| rid.as_deref() == Some(id));
        if !dup {
            for pending in queued {
                let _ = canvas::visit_island_tree(pending, &mut |existing| {
                    if existing.registry_id == Some(id) {
                        dup = true;
                    }
                    Ok(())
                });
                if dup {
                    break;
                }
            }
        }
        if dup {
            return Err(format!("canvas #{id} is already mounted by a Rune island"));
        }
    }
    if let Some(el) = target.canvas {
        let mut dup = elements.has(el) || reserved.iter().any(|(_, _, c)| c == el);
        if !dup {
            for pending in queued {
                let _ = canvas::visit_island_tree(pending, &mut |existing| {
                    if existing.canvas.is_some_and(|c| c == el) {
                        dup = true;
                    }
                    Ok(())
                });
                if dup {
                    break;
                }
            }
        }
        if dup {
            return Err(canvas::already_mounted_canvas(el));
        }
    }
    Ok(())
}

fn check_enqueue_conflict(
    registry: &IslandRegistry,
    elements: &MountedCanvases,
    queued: &[PendingIsland],
    reserved: &ReservedShared,
    island: &PendingIsland,
) -> Result<(), String> {
    canvas::check_batch_duplicates(None, None, &[], std::slice::from_ref(island))?;
    canvas::visit_island_tree(island, &mut |target| {
        target_conflicts_with_live(registry, elements, queued, reserved, target)
    })
}

/// Manages all mounted web canvas islands sharing `Browser`'s event loop.
pub(super) struct IslandManager {
    pub(super) registry: Rc<RefCell<IslandRegistry>>,
    pub(super) elements: Rc<RefCell<MountedCanvases>>,
    pub(super) reserved_shared: Rc<RefCell<ReservedShared>>,
    pub(super) queued: Rc<RefCell<Vec<PendingIsland>>>,
    slots: Vec<IslandSlot>,
}

impl IslandManager {
    pub(super) fn new(
        primary_canvas: Option<String>,
        primary_element: Option<web_sys::HtmlCanvasElement>,
        primary_alive: bool,
        primary_inline: bool,
    ) -> Self {
        Self {
            registry: Rc::new(RefCell::new(IslandRegistry::new(primary_canvas, primary_alive, primary_inline))),
            elements: Rc::new(RefCell::new(MountedCanvases::new(primary_element))),
            reserved_shared: Rc::new(RefCell::new(Vec::new())),
            queued: Rc::new(RefCell::new(Vec::new())),
            slots: Vec::new(),
        }
    }

    /// Reserves initial shared-state `WebIsland` canvases owned by `owner` (`0` for primary,
    /// `slot.id` for an island) until `start_app` / `try_start_ready` enqueues them or teardown
    /// rolls them back.
    pub(super) fn reserve_shared(&self, owner: u64, targets: Vec<canvas::SharedTarget>) {
        if targets.is_empty() {
            return;
        }
        let mut reserved = self.reserved_shared.borrow_mut();
        for (registry_id, canvas) in targets {
            reserved.push((owner, registry_id, canvas));
        }
    }

    /// Releases every startup shared-island reservation owned by `owner`.
    pub(super) fn release_shared(&self, owner: u64) {
        self.reserved_shared.borrow_mut().retain(|(o, _, _)| *o != owner);
    }

    pub(super) fn enqueue(&self, island: PendingIsland) -> Result<(), String> {
        check_enqueue_conflict(
            &self.registry.borrow(),
            &self.elements.borrow(),
            &self.queued.borrow(),
            &self.reserved_shared.borrow(),
            &island,
        )?;
        self.queued.borrow_mut().push(island);
        Ok(())
    }

    /// Validates an entire batch of incoming islands against live/queued/reserved targets and each
    /// other before enqueuing any of them; leaves `queued` untouched if any target conflicts.
    pub(super) fn enqueue_batch(&self, islands: Vec<PendingIsland>) -> Result<(), String> {
        if islands.is_empty() {
            return Ok(());
        }
        canvas::check_batch_duplicates(None, None, &[], &islands)?;
        {
            let registry = self.registry.borrow();
            let elements = self.elements.borrow();
            let queued = self.queued.borrow();
            let reserved = self.reserved_shared.borrow();
            for island in &islands {
                canvas::visit_island_tree(island, &mut |target| {
                    target_conflicts_with_live(&registry, &elements, &queued, &reserved, target)
                })?;
            }
        }
        self.queued.borrow_mut().extend(islands);
        Ok(())
    }

    pub(super) fn is_empty(&self) -> bool {
        self.slots.is_empty() && self.queued.borrow().is_empty()
    }

    pub(super) fn has_window(&self, id: WindowId) -> bool {
        self.slots.iter().any(|s| s.window_id == id)
    }

    pub(super) fn should_exit_loop(&self) -> bool {
        self.registry.borrow().should_exit_loop() && self.queued.borrow().is_empty()
    }

    /// Registers this manager on `page` so dynamic `mount_island` / `mount_canvas` calls and
    /// sibling inline `App::canvas_id` / `App::canvas` apps attach onto this live event loop.
    pub(super) fn install_page_host(&self, proxy: &EventLoopProxy<Wake>) {
        let queued = self.queued.clone();
        let registry = self.registry.clone();
        let elements = self.elements.clone();
        let reserved = self.reserved_shared.clone();
        let wake_proxy = proxy.clone();
        let check_registry = self.registry.clone();
        let check_elements = self.elements.clone();
        let check_queued = self.queued.clone();
        let check_reserved = self.reserved_shared.clone();
        page::set_host(
            Box::new(move |island| {
                check_enqueue_conflict(
                    &registry.borrow(),
                    &elements.borrow(),
                    &queued.borrow(),
                    &reserved.borrow(),
                    &island,
                )?;
                queued.borrow_mut().push(island);
                wake_proxy.send_event(Wake::Islands).ok();
                Ok(())
            }),
            Box::new(move |canvas_id, el, embedded, document| {
                target_conflicts_with_live(
                    &check_registry.borrow(),
                    &check_elements.borrow(),
                    &check_queued.borrow(),
                    &check_reserved.borrow(),
                    canvas::TargetRef { registry_id: canvas_id, canvas: el },
                )?;
                if let Some(id) = canvas_id {
                    check_registry.borrow().can_attach_inline_app(Some(id), embedded, document)
                } else if el.is_some() {
                    Ok(check_registry.borrow().can_attach_inline_element(embedded, document))
                } else {
                    Ok(false)
                }
            }),
        );
    }

    /// Unmounts every island sharing `group_id` (used when their owning primary app retires).
    pub(super) fn unmount_group(&mut self, group_id: u64) {
        let ids: Vec<u64> = self
            .slots
            .iter()
            .filter_map(|slot| {
                let r = slot.running.borrow();
                r.as_ref()
                    .is_some_and(|run| run.app.state_group() == Some(group_id))
                    .then_some(slot.id)
            })
            .collect();
        for id in ids {
            self.unmount_island(id);
        }
    }

    /// Unmounts one island cleanly, releasing its listeners, `ResizeObserver`, surface, and
    /// `[data-rune-a11y]` mirror without affecting sibling islands.
    pub(super) fn unmount_island(&mut self, id: u64) {
        if let Some(pos) = self.slots.iter().position(|s| s.id == id) {
            let slot = self.slots.swap_remove(pos);
            self.registry.borrow_mut().unregister(slot.id);
            self.elements.borrow_mut().unregister(slot.id);
            self.release_shared(slot.id);
            slot.close();
        }
    }

    pub(super) fn window_event(&mut self, window_id: WindowId, event: WindowEvent, proxy: &EventLoopProxy<Wake>) -> bool {
        let Some(idx) = self.slots.iter().position(|s| s.window_id == window_id) else {
            return false;
        };
        if matches!(event, WindowEvent::Focused(_)) {
            return true;
        }
        if let WindowEvent::Occluded(occluded) = event {
            self.slots[idx].occluded = occluded;
            if let Some(r) = &mut *self.slots[idx].running.borrow_mut() {
                r.note_occluded(occluded);
            }
            return true;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            if let Some(r) = &mut *self.slots[idx].running.borrow_mut() {
                if !self.slots[idx].occluded && self.slots[idx].shared.is_visible() {
                    r.note_occluded(false);
                }
                r.note_redraw_delivered();
            }
            self.redraw_slot(idx, proxy);
            return true;
        }
        let slot = &mut self.slots[idx];
        let mut running = slot.running.borrow_mut();
        let Some(r) = &mut *running else { return true };
        let _input = crate::input::time::arrived(&event);
        if _input.is_some()
            && let Some(at) = crate::input::time::current()
        {
            r.frame_reports.note_input_dispatch(at);
        }
        if r.window_input(&event, &slot.window) {
            r.request_redraw(&slot.window);
            return true;
        }
        match event {
            WindowEvent::Resized(size) => {
                r.frame_touch.mark_full();
                r.resize_surface(&slot.window, size, slot.window.scale_factor() as f32);
                slot.resize_redraw.resized();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                r.frame_touch.mark_full();
                if let Some(side) = r.draw.gpu_mut() { side.damage.reset(); }
                r.resize_surface(&slot.window, slot.window.inner_size(), scale_factor as f32);
                slot.resize_redraw.resized();
            }
            WindowEvent::ThemeChanged(theme) => {
                r.frame_touch.mark_full();
                r.app.rt_mut().set_system_dark(theme == winit::window::Theme::Dark);
                r.request_redraw(&slot.window);
            }
            _ => {}
        }
        true
    }

    pub(super) fn resize_redraw(&mut self, window_id: WindowId, proxy: &EventLoopProxy<Wake>) {
        let Some(idx) = self.slots.iter().position(|s| s.window_id == window_id) else { return };
        if self.slots[idx].resize_redraw.fired() {
            self.redraw_slot(idx, proxy);
        }
    }

    fn redraw_slot(&mut self, idx: usize, proxy: &EventLoopProxy<Wake>) {
        let slot = &self.slots[idx];
        slot.resize_redraw.step(web_math::ResizeRedrawEvent::Drawing);
        let (fatal, should_unmount) = {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            frame::redraw_island(r, &slot.window, proxy)
        };
        if let Some(msg) = fatal {
            error(&msg, slot.window.canvas().as_ref(), true, false);
            let id = slot.id;
            self.unmount_island(id);
        } else if should_unmount {
            let id = slot.id;
            self.unmount_island(id);
        }
    }

    pub(super) fn wake_live(&mut self) {
        for slot in &self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut() && r.app.rt().live_pending() {
                r.frame_touch.mark_full();
                r.request_redraw(&slot.window);
            }
        }
    }

    pub(super) fn poll_gpu_checks(&mut self) {
        for slot in &self.slots {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { continue };
            let mut needs_redraw = false;
            if let Some(side) = r.draw.gpu_mut() {
                let settled = side.renderer.poll_breaker_checks(&side.gpu.device);
                let shaders_changed = crate::frame::host_step::flush_element_shader_statuses(
                    &mut side.renderer,
                    &side.gpu,
                    r.app.rt_mut(),
                );
                if settled || shaders_changed {
                    r.frame_touch.mark_full();
                    needs_redraw = true;
                }
                if !side.subtree_readbacks.is_empty() {
                    let completed = side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost());
                    if r.app.rt_mut().resolve_subtree_captures(completed) {
                        r.frame_touch.mark_full();
                        needs_redraw = true;
                    }
                }
            }
            if needs_redraw {
                r.request_redraw(&slot.window);
            }
        }
    }

    /// Returns the earliest pending timer wake across all mounted islands, requesting immediate
    /// redraws for any visible idle island whose deadline has already arrived while avoiding
    /// `ControlFlow::WaitUntil` churn for visible islands with an armed rAF redraw.
    pub(super) fn earliest_deadline(&self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        for slot in &self.slots {
            let mut needs_redraw = false;
            {
                let Ok(mut running) = slot.running.try_borrow_mut() else { continue };
                let Some(r) = &mut *running else { continue };
                let rt = r.app.rt();
                let Some(wall_start) = rt.wall_start else { continue };
                let action = web_math::raf_wake::plan_canvas_wake(
                    r.raf_wake,
                    !slot.shared.is_visible(),
                    r.suspended,
                    r.merged_wake_deadline(),
                    wall_start.elapsed().as_secs_f64(),
                    rt.polled_at(),
                );
                match action {
                    web_math::raf_wake::CanvasWakeAction::WaitOnly => {}
                    web_math::raf_wake::CanvasWakeAction::RequestRedraw => {
                        r.note_redraw_requested();
                        needs_redraw = true;
                    }
                    web_math::raf_wake::CanvasWakeAction::WaitUntil(target) => {
                        let at = wall_start + Duration::from_secs_f64(target.max(0.0));
                        if earliest.is_none_or(|best| at < best) {
                            earliest = Some(at);
                        }
                    }
                }
            }
            if needs_redraw {
                slot.window.request_redraw();
            }
        }
        earliest
    }

    /// Wakes every island whose timer deadline is due when `ResumeTimeReached` fires.
    pub(super) fn resume_timers(&mut self) {
        let mut to_unmount = Vec::new();
        for slot in &self.slots {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { continue };
            let rt = r.app.rt();
            let Some(wall_start) = rt.wall_start else { continue };
            let Some(deadline) = r.merged_wake_deadline() else { continue };
            let covered = web_math::raf_wake::web_timer_wake_covered(r.raf_wake, !slot.shared.is_visible(), r.suspended);
            let target = if covered {
                web_math::web_hidden_timer_target(deadline, rt.polled_at())
            } else {
                deadline
            };
            if target > wall_start.elapsed().as_secs_f64() + 1e-4 {
                continue;
            }
            if covered {
                r.app.covered_wake();
                r.commit_requests(&slot.window);
                if r.app.rt_mut().shell_request.take().is_some() {
                    to_unmount.push(slot.id);
                }
            } else {
                r.request_redraw(&slot.window);
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
    }

    /// Tears down every remaining island when the shared browser event loop exits.
    pub(super) fn close_all(&mut self) {
        self.queued.borrow_mut().clear();
        for slot in std::mem::take(&mut self.slots) {
            self.registry.borrow_mut().unregister(slot.id);
            self.elements.borrow_mut().unregister(slot.id);
            slot.close();
        }
        self.elements.borrow_mut().clear();
        self.reserved_shared.borrow_mut().clear();
    }
}
