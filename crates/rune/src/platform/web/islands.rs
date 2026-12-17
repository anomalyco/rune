//! Multi-canvas web island lifecycle: shared WebGPU device reuse across sibling canvases,
//! per-canvas input/resize/redraw routing, shared-state dirty fan-out, and clean single-island
//! `IslandHandle::unmount()`.

use crate::platform::web::app::WebAppExt as _;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use rune_window::event::WindowEvent;
use rune_window::event_loop::{ActiveEventLoop, EventLoopProxy};
use rune_window::platform::web::WindowExtWebSys;
use rune_window::window::{Window, WindowId};

use crate::app::{IslandControl, SharedCore, WebWindowEventTarget, classify_web_window_event};
use crate::time::Instant;

use super::web_math::islands::IslandRegistry;
use super::{Running, Wake, error, error_with_options, frame, gpu, health, page, web_math};

mod control;
mod pending;
mod start;

pub use pending::mount_island;
#[allow(unused_imports)]
pub(crate) use pending::{PendingIsland, pending_from_app, pending_from_erased};

/// Shares an already-acquired WebGPU device with another `<canvas>` by creating a new
/// `wgpu::Surface` from the same `wgpu::Instance` and reusing the same adapter, device, and queue
/// with the target-sized `profile` negotiated by `health::probe_webgpu_canvas`.
fn share_webgpu_canvas(
    instance: rune_gpu::Instance,
    adapter: rune_gpu::Adapter,
    device: rune_gpu::Device,
    queue: rune_gpu::Queue,
    profile: web_math::WebGpuCanvasProfile,
    canvas: &web_sys::HtmlCanvasElement,
) -> Result<gpu::ReadyGpu, String> {
    let surface = instance
        .create_surface(rune_gpu::SurfaceTarget::Canvas(canvas.clone()))
        .map_err(|e| e.to_string())?;
    let gpu = crate::render::Gpu::from_device(instance, adapter, device, queue);
    gpu.set_web_canvas_profile(profile);
    Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
}

/// Clones the WebGPU handles from `gpu` when its backend is `BrowserWebGpu` so sibling islands
/// can create surfaces on the same device without requesting a second adapter or device.
pub(super) fn clone_shared_webgpu(gpu: &crate::render::Gpu) -> Option<super::SharedWebGpu> {
    if gpu.adapter.get_info().backend != rune_gpu::Backend::BrowserWebGpu {
        return None;
    }
    let cloned = crate::render::Gpu::from_device(
        gpu.instance.clone(),
        gpu.adapter.clone(),
        gpu.device.clone(),
        gpu.queue.clone(),
    );
    cloned.set_web_canvas_profile(gpu.web_canvas_profile());
    Some(super::SharedWebGpu::new(cloned))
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
    start: super::Start,
    adopted_gpu: bool,
    shared_gpu_device: bool,
    fonts: Rc<RefCell<Option<Vec<Vec<u8>>>>>,
    pending_gpu: Rc<RefCell<Option<Result<gpu::ReadyGpu, String>>>>,
    pending: Option<PendingIsland>,
    on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    occluded: bool,
    lost: Rc<RefCell<Option<gpu::Loss>>>,
    panic_target: super::panic_hook::TargetGuard,
}

impl IslandSlot {
    fn fail_gpu_init(&mut self, message: &str, mut on_gpu_fallback: Option<crate::app::OnGpuFallback>) {
        self.control.fail(message);
        let canvas = self.window.html_canvas();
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

    fn close(self, mark_invisible: bool) {
        self.control.mark_mounted(false);
        let running = self.running.borrow_mut().take();
        if let Some(mut r) = running {
            r.app.cancel_frame_captures(crate::CaptureError::WindowClosed);
            r.app.cancel_after_presented();
            r.close(mark_invisible);
        }
        let pending = self.pending_gpu.borrow_mut().take();
        if let Some(Ok(ready)) = pending {
            let own_device = !self.adopted_gpu
                && ready.gpu.adapter.get_info().backend != rune_gpu::Backend::BrowserWebGpu;
            drop(ready.renderer);
            if own_device {
                ready.gpu.device.destroy();
            }
        }
        drop(self.window);
        self.borrowed.give_back();
    }
}

/// Manages all mounted web canvas islands sharing `Browser`'s event loop.
pub(super) struct IslandManager {
    pub(super) registry: Rc<RefCell<IslandRegistry>>,
    pub(super) queued: Rc<RefCell<Vec<PendingIsland>>>,
    slots: Vec<IslandSlot>,
}

impl IslandManager {
    pub(super) fn new(primary_canvas: Option<String>, primary_alive: bool, primary_inline: bool) -> Self {
        Self {
            registry: Rc::new(RefCell::new(IslandRegistry::new(primary_canvas, primary_alive, primary_inline))),
            queued: Rc::new(RefCell::new(Vec::new())),
            slots: Vec::new(),
        }
    }

    pub(super) fn enqueue(&self, island: PendingIsland) -> Result<(), String> {
        if let Err(err) = IslandRegistry::validate_canvas_id(&island.canvas_id) {
            island.control.fail(err.clone());
            return Err(err);
        }
        let dup = self.registry.borrow().has_canvas(&island.canvas_id)
            || self.queued.borrow().iter().any(|p| p.canvas_id == island.canvas_id);
        if dup {
            let err = format!("canvas #{} is already mounted by a Rune island", island.canvas_id);
            island.control.fail(err.clone());
            return Err(err);
        }
        self.queued.borrow_mut().push(island);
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

    /// Registers this manager on `page` so dynamic `mount_island` calls and sibling inline
    /// `App::canvas_id` apps attach onto this live event loop.
    pub(super) fn install_page_host(&self, proxy: &EventLoopProxy<Wake>) {
        let queued = self.queued.clone();
        let registry = self.registry.clone();
        let wake_proxy = proxy.clone();
        let check_registry = self.registry.clone();
        let check_queued = self.queued.clone();
        page::set_host(
            Box::new(move |island| {
                if let Err(err) = IslandRegistry::validate_canvas_id(&island.canvas_id) {
                    island.control.fail(err.clone());
                    return Err(err);
                }
                let dup = registry.borrow().has_canvas(&island.canvas_id)
                    || queued.borrow().iter().any(|p| p.canvas_id == island.canvas_id);
                if dup {
                    let err = format!("canvas #{} is already mounted by a Rune island", island.canvas_id);
                    island.control.fail(err.clone());
                    return Err(err);
                }
                queued.borrow_mut().push(island);
                wake_proxy.send_event(Wake::Islands).ok();
                Ok(())
            }),
            Box::new(move |canvas_id, embedded, document| {
                if let Some(id) = canvas_id
                    && check_queued.borrow().iter().any(|p| p.canvas_id == id)
                {
                    return Err(format!("canvas #{id} is already mounted by a Rune island"));
                }
                check_registry.borrow().can_attach_inline_app(canvas_id, embedded, document)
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
            let other_slots_sharing_core = self
                .slots
                .iter()
                .any(|other| Arc::ptr_eq(&other.shared, &slot.shared));
            let mark_invisible = web_math::islands::should_mark_shared_invisible_on_close(
                other_slots_sharing_core,
                !slot.independent_shared,
                self.registry.borrow().primary_alive(),
            );
            slot.close(mark_invisible);
        }
    }

    /// Routes `event` for `window_id`: dispatches live sibling-island events (exiting the loop if
    /// the last island unmounts with no live primary), drops stale events from closed islands or
    /// retired primary windows, and returns `Some(event)` only when `window_id` matches the active
    /// primary window.
    pub(super) fn filter_primary_window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        primary_window_id: Option<WindowId>,
        window_id: WindowId,
        event: WindowEvent,
        proxy: &EventLoopProxy<Wake>,
        shared_webgpu: &mut Option<super::SharedWebGpu>,
    ) -> Option<WindowEvent> {
        match classify_web_window_event(self.has_window(window_id), primary_window_id, window_id) {
            WebWindowEventTarget::Island => {
                self.drain_lost_devices(shared_webgpu);
                self.window_event(window_id, event, proxy);
                if self.should_exit_loop() {
                    event_loop.exit();
                }
                None
            }
            WebWindowEventTarget::Stale => None,
            WebWindowEventTarget::Primary => Some(event),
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
            let should_unmount = if let Some(r) = &mut *self.slots[idx].running.borrow_mut() {
                let (reveal_redraw, should_end) = r.handle_occluded(
                    occluded,
                    !self.slots[idx].shared.is_visible(),
                    &self.slots[idx].window,
                );
                if reveal_redraw && !should_end {
                    r.request_redraw_uncapped(&self.slots[idx].window);
                }
                should_end
            } else {
                false
            };
            if should_unmount {
                let id = self.slots[idx].id;
                self.unmount_island(id);
            }
            return true;
        }
        if matches!(event, WindowEvent::RedrawRequested) {
            if let Some(r) = &mut *self.slots[idx].running.borrow_mut() {
                if !self.slots[idx].occluded && self.slots[idx].shared.is_visible() {
                    let _ = r.note_occluded(false);
                }
                r.note_redraw_delivered();
            }
            self.redraw_slot(idx, proxy, true);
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
            r.note_frame_cap_input(&slot.window, at);
        }
        if frame::run_with_island_recovery(r, &slot.window, crate::PanicPhase::Handler, |r| {
            r.window_input(&event, &slot.window)
        }) == Some(true)
        {
            r.request_redraw(&slot.window);
            return true;
        }
        match event {
            WindowEvent::Resized(size) => {
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                r.resize_surface(&slot.window, size, slot.window.scale_factor() as f32);
                slot.resize_redraw.resized();
            }
            WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                if let Some(side) = r.draw.gpu_mut() { side.damage.reset(); }
                r.resize_surface(&slot.window, slot.window.inner_size(), scale_factor as f32);
                slot.resize_redraw.resized();
            }
            WindowEvent::ThemeChanged(theme) => {
                r.frame_touch.mark_full();
                r.frame_cap.arm_urgent();
                r.app.rt_mut().set_system_dark(theme == rune_window::window::Theme::Dark);
                r.request_redraw_uncapped(&slot.window);
            }
            _ => {}
        }
        true
    }

    pub(super) fn resize_redraw(&mut self, window_id: WindowId, proxy: &EventLoopProxy<Wake>) {
        let Some(idx) = self.slots.iter().position(|s| s.window_id == window_id) else { return };
        if self.slots[idx].resize_redraw.fired() {
            self.redraw_slot(idx, proxy, false);
        }
    }

    fn redraw_slot(&mut self, idx: usize, proxy: &EventLoopProxy<Wake>, in_raf: bool) {
        let slot = &self.slots[idx];
        slot.resize_redraw.step(web_math::ResizeRedrawEvent::Drawing);
        let (fatal, should_unmount) = {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { return };
            if let Some(why) = r.draw.gpu_mut().and_then(|side| side.renderer.poll_uber_check()) {
                (Some(format!("The GPU rejected Rune's shader ({why}).")), false)
            } else {
                frame::redraw_island(r, &slot.window, proxy, in_raf)
            }
        };
        if let Some(msg) = fatal {
            error(&msg, slot.window.html_canvas().as_ref(), true, false);
            let id = slot.id;
            self.unmount_island(id);
        } else if should_unmount {
            let id = slot.id;
            self.unmount_island(id);
        }
    }

    pub(super) fn wake_live(&mut self) {
        let now = Instant::now();
        for slot in &self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut() && r.app.rt().live_pending() {
                r.frame_touch.mark_full();
                r.request_redraw_capped(&slot.window, now);
            }
        }
    }

    pub(super) fn poll_gpu_checks(&mut self) {
        let mut failed = Vec::new();
        for slot in &self.slots {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { continue };
            let mut needs_redraw = false;
            if let Some(side) = r.draw.gpu_mut() {
                if let Some(why) = side.renderer.poll_uber_check() {
                    failed.push((slot.id, format!("The GPU rejected Rune's shader ({why}).")));
                    continue;
                }
                let settled = side.renderer.poll_breaker_checks(&side.gpu.device)
                    | r.in_canvas.poll_gpu_checks(&side.gpu);
                let shaders_changed = crate::frame::host_step::flush_element_shader_statuses(
                    &mut side.renderer,
                    &side.gpu,
                    r.app.rt_mut(),
                );
                let mut subtree_resolved = false;
                if !side.subtree_readbacks.is_empty() {
                    let completed = side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost());
                    if r.app.rt_mut().resolve_subtree_captures(completed) {
                        subtree_resolved = true;
                    }
                }
                if settled || shaders_changed || subtree_resolved {
                    r.frame_touch.mark_full();
                }
                needs_redraw = shaders_changed
                    || subtree_resolved
                    || web_math::handover_machine::should_redraw_after_gpu_check(
                        side.renderer.checking_gpu(),
                        settled,
                        r.last_presented.is_some(),
                    );
            }
            if needs_redraw {
                r.request_redraw(&slot.window);
            }
        }
        for (id, msg) in failed {
            if let Some(slot) = self.slots.iter().find(|s| s.id == id) {
                error(&msg, slot.window.html_canvas().as_ref(), true, false);
            }
            self.unmount_island(id);
        }
    }

    /// Returns the earliest pending timer wake across all mounted islands, requesting immediate
    /// redraws for any visible idle island whose deadline has already arrived while avoiding
    /// `ControlFlow::WaitUntil` churn for visible islands with an armed rAF redraw.
    pub(super) fn earliest_deadline(&mut self) -> Option<Instant> {
        let mut earliest: Option<Instant> = None;
        let mut to_unmount = Vec::new();
        for slot in &self.slots {
            let mut needs_redraw = false;
            {
                let Ok(mut running) = slot.running.try_borrow_mut() else { continue };
                let Some(r) = &mut *running else { continue };
                let _island = r.panic_target.enter();
                let now = Instant::now();
                let hidden = !slot.shared.is_visible();
                if r.poll_first_ready_fallback(&slot.window, now) {
                    to_unmount.push(slot.id);
                    continue;
                }
                let covered = web_math::raf_wake::web_timer_wake_covered(r.raf_wake, hidden, r.suspended);
                let wake_rest = web_math::raf_wake::take_about_to_wait_rest_wake(&mut r.raf_wake);
                if !covered {
                    r.reset_covered_trim();
                    let rest_redraw = wake_rest && r.step_rest(crate::window::RestEvent::Woke { now });
                    let idle_reclaim = r.step_idle_surface_tick(now);
                    if rest_redraw || idle_reclaim {
                        if idle_reclaim { r.frame_cap.clear_deferred(); }
                        r.note_redraw_requested();
                        needs_redraw = true;
                    }
                } else {
                    let _ = r.flush_pending_unseen_rest(&slot.window);
                    if r.step_covered_trim_tick(now) {
                        r.commit_requests(&slot.window);
                    }
                }
                r.fold_first_ready_deadline(&mut earliest);
                let rt = r.app.rt();
                let Some(wall_start) = rt.wall_start else { continue };
                let elapsed = now.saturating_duration_since(wall_start).as_secs_f64();
                let wake_deadline = if covered { r.covered_wake_deadline() } else { r.merged_wake_deadline() };
                let action = web_math::raf_wake::plan_canvas_wake_with_cap(
                    r.raf_wake,
                    hidden,
                    r.suspended,
                    wake_deadline,
                    r.frame_cap_deadline_s(now),
                    r.rest_wake_deadline_s(now),
                    r.covered_trim_deadline_s(),
                    r.frame_cap_next_allowed_s(now),
                    elapsed,
                    rt.polled_at(),
                );
                match action {
                    web_math::raf_wake::CanvasWakeAction::WaitOnly => {}
                    web_math::raf_wake::CanvasWakeAction::RequestRedraw => {
                        let _ = r.frame_cap.take_due(now);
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
        for id in to_unmount {
            self.unmount_island(id);
        }
        earliest
    }

    /// Wakes every island whose timer deadline is due when `ResumeTimeReached` fires.
    pub(super) fn resume_timers(&mut self) {
        let now = Instant::now();
        let mut to_unmount = Vec::new();
        for slot in &self.slots {
            let mut running = slot.running.borrow_mut();
            let Some(r) = &mut *running else { continue };
            let _island = r.panic_target.enter();
            let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Poll);
            if r.poll_first_ready_fallback(&slot.window, now) {
                to_unmount.push(slot.id);
                continue;
            }
            let covered = web_math::raf_wake::web_timer_wake_covered(
                r.raf_wake,
                !slot.shared.is_visible(),
                r.suspended,
            );
            if covered {
                if r.handle_covered_timer_wake(&slot.window, now) {
                    to_unmount.push(slot.id);
                }
            } else if r.handle_visible_timer_wake(&slot.window, now) {
                to_unmount.push(slot.id);
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
    }

    /// Tears down every remaining island when the shared browser event loop exits.
    pub(super) fn close_all(&mut self) {
        fn close_pending(pending: PendingIsland) {
            pending.control.mark_mounted(false);
            for extra in pending.extra_windows {
                close_pending(extra);
            }
        }
        let queued = std::mem::take(&mut *self.queued.borrow_mut());
        for pending in queued {
            close_pending(pending);
        }
        for slot in std::mem::take(&mut self.slots) {
            self.registry.borrow_mut().unregister(slot.id);
            slot.close(true);
        }
    }
}
