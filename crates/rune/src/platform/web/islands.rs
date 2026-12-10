//! Multi-canvas web island lifecycle: shared WebGPU device reuse across sibling canvases,
//! per-canvas input/resize/redraw routing, shared-state dirty fan-out, and clean single-island
//! `IslandHandle::unmount()`.

use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use wasm_bindgen::JsCast;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoopProxy};
use winit::platform::web::{WindowAttributesExtWebSys, WindowExtWebSys};
use winit::window::{Window, WindowId};

use crate::app::{IslandControl, SharedCore};
use crate::time::Instant;
use crate::Env;

use super::app::StartedWebApp;
use super::gpu::Draw;
use super::web_math::islands::IslandRegistry;
use super::{Running, Wake, error, error_with_options, frame, gpu, health, input, page, platform, web_math};

mod pending;

pub use pending::mount_island;
pub(crate) use pending::{PendingIsland, pending_from_app};
pub(super) use pending::pending_from_shared;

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
    lost: Rc<RefCell<Option<gpu::Loss>>>,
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
        IslandRegistry::validate_canvas_id(&island.canvas_id)?;
        let dup = self.registry.borrow().has_canvas(&island.canvas_id)
            || self.queued.borrow().iter().any(|p| p.canvas_id == island.canvas_id);
        if dup {
            return Err(format!("canvas #{} is already mounted by a Rune island", island.canvas_id));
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
                IslandRegistry::validate_canvas_id(&island.canvas_id)?;
                let dup = registry.borrow().has_canvas(&island.canvas_id)
                    || queued.borrow().iter().any(|p| p.canvas_id == island.canvas_id);
                if dup {
                    return Err(format!("canvas #{} is already mounted by a Rune island", island.canvas_id));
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

    /// Creates `winit::window::Window`s and kicks off async font/GPU setup for every queued island.
    pub(super) fn drain_queued(
        &mut self,
        event_loop: &ActiveEventLoop,
        proxy: &EventLoopProxy<Wake>,
        shared_webgpu: &mut Option<crate::render::Gpu>,
    ) {
        let batch = std::mem::take(&mut *self.queued.borrow_mut());
        for mut pending in batch {
            if pending.control.unmount_requested() {
                pending.control.mark_mounted(false);
                continue;
            }
            let extra = std::mem::take(&mut pending.extra_windows);
            if let Err(err) = self.registry.borrow_mut().register(pending.id, &pending.canvas_id) {
                error(&err, None, true, false);
                pending.control.mark_mounted(false);
                continue;
            }
            let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
                self.registry.borrow_mut().unregister(pending.id);
                continue;
            };
            let Some(el) = doc.get_element_by_id(&pending.canvas_id) else {
                error(&format!("canvas #{} not found in document", pending.canvas_id), None, true, false);
                self.registry.borrow_mut().unregister(pending.id);
                pending.control.mark_mounted(false);
                continue;
            };
            let Ok(canvas) = el.dyn_into::<web_sys::HtmlCanvasElement>() else {
                error(&format!("element #{} is not a <canvas>", pending.canvas_id), None, true, false);
                self.registry.borrow_mut().unregister(pending.id);
                pending.control.mark_mounted(false);
                continue;
            };
            let mut borrowed = page::Borrowed::default();
            borrowed.canvas(&canvas);
            let attrs = Window::default_attributes()
                .with_title(pending.title)
                .with_prevent_default(false)
                .with_active(false)
                .with_canvas(Some(canvas.clone()))
                .with_append(false);
            let window = match event_loop.create_window(attrs) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    error(&e.to_string(), Some(&canvas), true, false);
                    borrowed.give_back();
                    self.registry.borrow_mut().unregister(pending.id);
                    pending.control.mark_mounted(false);
                    continue;
                }
            };
            canvas.set_attribute("data-rune-canvas", "").ok();
            if !canvas.has_attribute("tabindex") {
                canvas.set_attribute("tabindex", "0").ok();
            }
            platform::style_inline_canvas(&canvas, pending.size.1, pending.fit_height);
            let wake_proxy = proxy.clone();
            let wake: crate::Waker = Arc::new(move || { wake_proxy.send_event(Wake::Islands).ok(); });
            pending.control.connect(wake.clone());
            pending.control.mark_mounted(true);
            if pending.independent_shared {
                pending.shared.connect(wake);
            }
            let fonts: Rc<RefCell<Option<Vec<Vec<u8>>>>> = Rc::default();
            if pending.font_urls.is_empty() {
                *fonts.borrow_mut() = Some(Vec::new());
            } else {
                let fetches: Vec<_> = pending
                    .font_urls
                    .iter()
                    .map(|url| (url.clone(), platform::fetch_bytes(url)))
                    .collect();
                let (slot, font_proxy) = (fonts.clone(), proxy.clone());
                wasm_bindgen_futures::spawn_local(async move {
                    let mut loaded = Vec::new();
                    for (url, fut) in fetches {
                        match wasm_bindgen_futures::JsFuture::from(fut).await {
                            Ok(bytes) => loaded.extend(super::page_fonts::decode_fetched_font(&url, js_sys::Uint8Array::new(&bytes).to_vec())),
                            Err(e) => web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e),
                        }
                    }
                    *slot.borrow_mut() = Some(loaded);
                    font_proxy.send_event(Wake::Islands).ok();
                });
            }
            let pending_gpu: Rc<RefCell<Option<Result<gpu::ReadyGpu, String>>>> = Rc::default();
            if let Some(shared_gpu) = shared_webgpu.as_ref()
                && crate::gpu::experimental::filter(pending.compositor_features).is_empty()
            {
                *pending_gpu.borrow_mut() = Some(share_webgpu_canvas(shared_gpu, &canvas));
            } else {
                let (gpu_slot, gpu_proxy, features, shared_core) = (
                    pending_gpu.clone(),
                    proxy.clone(),
                    pending.compositor_features,
                    pending.shared.clone(),
                );
                wasm_bindgen_futures::spawn_local(async move {
                    let res = gpu::gpu(canvas, features, &shared_core.quitting, false)
                        .await
                        .map(|(gpu, surface)| gpu::ReadyGpu { gpu, surface, renderer: None });
                    *gpu_slot.borrow_mut() = Some(res);
                    gpu_proxy.send_event(Wake::Islands).ok();
                });
            }
            let window_id = window.id();
            let resize_redraw = frame::ResizeRedraw::new_event(proxy.clone(), Wake::IslandResizeRedraw(window_id));
            self.slots.push(IslandSlot {
                id: pending.id,
                control: pending.control.clone(),
                window_id,
                window,
                borrowed,
                shared: pending.shared.clone(),
                independent_shared: pending.independent_shared,
                independent_quit_unmounts: pending.independent_quit_unmounts,
                running: Rc::default(),
                resize_redraw,
                fonts,
                pending_gpu,
                pending: Some(pending),
                lost: Rc::default(),
            });
            for sub in extra {
                if let Err(err) = self.enqueue(sub) {
                    error(&err, None, true, false);
                }
            }
        }
        self.try_start_ready(proxy, shared_webgpu);
    }

    /// Starts any island whose fonts and GPU surface are ready.
    pub(super) fn try_start_ready(
        &mut self,
        proxy: &EventLoopProxy<Wake>,
        shared_webgpu: &mut Option<crate::render::Gpu>,
    ) {
        let mut failed_ids = Vec::new();
        let mut spawned_sub_islands = Vec::new();
        for slot in &mut self.slots {
            if slot.running.borrow().is_some() || slot.pending.is_none() {
                continue;
            }
            if slot.fonts.borrow().is_none() || slot.pending_gpu.borrow().is_none() {
                continue;
            }
            let fonts = slot.fonts.borrow_mut().take().unwrap_or_default();
            let taken = slot.pending_gpu.borrow_mut().take();
            let ready = match taken {
                Some(Ok(ready)) => ready,
                Some(Err(e)) => {
                    let on_gpu_fallback = slot.pending.as_mut().and_then(|p| p.on_gpu_fallback.take());
                    slot.fail_gpu_init(&e, on_gpu_fallback);
                    failed_ids.push(slot.id);
                    continue;
                }
                None => continue,
            };
            let is_webgpu = ready.gpu.adapter.get_info().backend == wgpu::Backend::BrowserWebGpu;
            if is_webgpu && shared_webgpu.is_none() {
                *shared_webgpu = clone_shared_webgpu(&ready.gpu);
            }
            let owns_gpu_device = !is_webgpu;
            let mut pending = slot.pending.take().expect("pending island");
            #[cfg(debug_assertions)]
            let dev_state_key = pending.dev_state_key.take();
            let fit_height = pending.fit_height;
            let keep_awake = pending.keep_awake;
            let (transparent, click_through_empty, preserve_host_focus) = (pending.transparent, pending.click_through_empty, pending.preserve_host_focus);
            let gpu_loss_policy = pending.gpu_loss_policy;
            let spec_size = pending.size;
            let window_key = pending.window_key.clone();
            let on_ready = pending.on_ready.take();
            let on_frame_encoded = pending.on_frame_encoded.take();
            let on_gpu_fallback = pending.on_gpu_fallback.take();
            let late_fonts = std::mem::take(&mut pending.late_font_urls);
            let scale = slot.window.scale_factor() as f32;
            let max_dim = ready.gpu.device.limits().max_texture_dimension_2d.max(1);
            let inner = slot.window.inner_size();
            let css = slot.window.canvas().map_or((0.0, 0.0), |c| (c.client_width().max(0) as f32, c.client_height().max(0) as f32));
            let fixed = web_math::fix_canvas_size(css, (inner.width, inner.height), spec_size, scale, fit_height);
            let mut size = winit::dpi::PhysicalSize::new(fixed.0, fixed.1);
            let dark = web_sys::window().and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten()).is_some_and(|q| q.matches());
            let wake_proxy = proxy.clone();
            let wake: crate::Waker = Arc::new(move || { wake_proxy.send_event(Wake::Islands).ok(); });
            let live_proxy = proxy.clone();
            let live_wake: crate::Waker = Arc::new(move || { live_proxy.send_event(Wake::Live).ok(); });
            let StartedWebApp { mut app, menus, shortcuts, fonts: spec_fonts, observability } = pending.start(
                fonts,
                (size.width as f32 / scale, size.height as f32 / scale),
                Env::new(dark, scale),
                wake.clone(),
                live_wake,
            );
            let frame_reports = crate::frame::encoded::FrameReports::with_observability(
                on_frame_encoded,
                observability.wants_stages(),
                observability.observation_slot(),
                Some(&window_key),
            );
            let sync_proxy = proxy.clone();
            app.install_state_notify(Box::new(move |group_id| {
                sync_proxy.send_event(Wake::SyncGroup(group_id)).ok();
            }));
            spawned_sub_islands.extend(app.take_queued_web_islands());
            if fit_height {
                let w = (size.width as f32 / scale).max(1.0);
                {
                    let rt = app.rt_mut();
                    rt.host.set_fit_height(true);
                    rt.set_viewport((w, spec_size.1), scale);
                }
                let h = app.content_height();
                app.rt_mut().set_viewport((w, h), scale);
                size.height = (h * scale).round().max(1.0) as u32;
                if let Some(canvas) = slot.window.canvas() {
                    canvas.style().set_property("height", &format!("{h}px")).ok();
                }
            }
            let now = Instant::now();
            {
                let rt = app.rt_mut();
                rt.set_os_drag(false);
                rt.set_pointer_lock_policy(crate::runtime::LockPolicy::Async);
                rt.wall_start = Some(now);
                rt.host.open_urls_natively = true;
                rt.frame.set_record_events(false);
            }
            let mut clipboard = crate::clipboard::Client::default();
            clipboard.connect(wake.clone());
            let mut frame_capture = crate::frame::capture::CaptureClient::default();
            frame_capture.connect(wake);
            slot.shared.set_visible(true);
            let physical = (size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
            let side = match gpu::gpu_side(
                ready,
                physical,
                app.rt_mut(),
                transparent,
                gpu_loss_policy,
                slot.lost.clone(),
                proxy.clone(),
            ) {
                Ok(side) => side,
                Err(e) => {
                    slot.fail_gpu_init(&e, on_gpu_fallback);
                    failed_ids.push(slot.id);
                    continue;
                }
            };
            app.rt_mut().set_renderer_kind(crate::RendererKind::Gpu);
            let cursor = crate::cursor::os::OsCursor::new();
            input::configure_runtime_policies(app.rt_mut());
            let Some(canvas) = slot.window.canvas() else { failed_ids.push(slot.id); continue; };
            let input = input::Bridge::new(&canvas, Rc::downgrade(&slot.running), slot.window.clone(), input::Mode {
                embedded: true, fit_height, document: false, test_id_attr: app.rt().test_id_attribute(),
                automation: app.rt().host.web_automation, click_through_empty, preserve_host_focus,
            });
            if keep_awake {
                input::sync_keep_awake(&input.handle, true);
            }
            #[cfg(debug_assertions)]
            let _dev_state = dev_state_key.map(|key| super::dev_state::install(key, Rc::downgrade(&slot.running)));
            let (font_running, font_window) = (Rc::downgrade(&slot.running), slot.window.clone());
            let _font_watch = super::page_fonts::FontWatch::start(move || {
                if let Some(rc) = font_running.upgrade() && let Ok(mut guard) = rc.try_borrow_mut() && let Some(r) = &mut *guard {
                    r.frame_touch.mark_full();
                    r.app.rt_mut().invalidate();
                }
                font_window.request_redraw();
            });
            *slot.running.borrow_mut() = Some(Running {
                draw: Draw::Gpu(side), app, shared: slot.shared.clone(),
                clock: crate::frame::clock::FrameClock::new(now),
                suspended: false, frame_touch: web_math::present::WebFrameTouch::Full, embedded: true, document: false,
                presented: false, cpu_blocked_on_gpu: false, last_presented: None,
                window_key, owns_gpu_device, on_ready, frame_reports, observability,
                late_fonts, fonts: spec_fonts, band: None, size: physical, cursor,
                #[cfg(debug_assertions)]
                _dev_state,
                _font_watch, _menus: menus, shortcuts, input,
                web_images: Default::default(), clipboard, frame_capture, in_canvas: Default::default(),
            });
            slot.window.request_redraw();
        }
        for id in failed_ids {
            self.unmount_island(id);
        }
        if !spawned_sub_islands.is_empty() {
            for sub in spawned_sub_islands {
                if let Err(err) = self.enqueue(sub) {
                    error(&err, None, true, false);
                }
            }
            proxy.send_event(Wake::Islands).ok();
        }
    }

    /// Processes `IslandHandle::unmount()`, `IslandHandle::request_redraw()`, and independent
    /// `AppHandle` updates/closes across all islands.
    pub(super) fn process_controls(&mut self, proxy: &EventLoopProxy<Wake>) {
        let mut to_unmount = Vec::new();
        let mut newly_queued = Vec::new();
        for slot in &mut self.slots {
            if slot.control.unmount_requested() {
                to_unmount.push(slot.id);
                continue;
            }
            if slot.independent_quit_unmounts && slot.shared.quitting.load(Ordering::Acquire) {
                to_unmount.push(slot.id);
                continue;
            }
            if slot.control.take_redraw_requested() {
                if let Some(r) = &mut *slot.running.borrow_mut() {
                    r.frame_touch.mark_full();
                }
                slot.window.request_redraw();
            }
            if let Some(r) = &mut *slot.running.borrow_mut() {
                newly_queued.extend(r.app.take_queued_web_islands());
                if slot.independent_shared {
                    r.shortcuts.drain();
                    r.clipboard.receive_core(r.app.rt_mut());
                    r.frame_capture.receive_core(r.app.rt_mut());
                    let requests = slot.shared.take_window();
                    if let Some(scheme) = requests.color_scheme {
                        crate::window::set_app_color_scheme_state(scheme);
                    }
                    if requests.quit.is_some() || matches!(requests.window, Some(crate::app::WindowRequest::Close)) {
                        to_unmount.push(slot.id);
                        continue;
                    }
                    let had_updates = {
                        let _receiving = r.shortcuts.receiving();
                        r.app.drain_updates()
                    };
                    if had_updates || requests.woken {
                        r.frame_touch.mark_full();
                        if !had_updates {
                            r.app.rt_mut().invalidate();
                        }
                        if web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended) {
                            r.app.covered_wake();
                            r.commit_requests(&slot.window);
                            if r.app.rt_mut().shell_request.take().is_some() {
                                to_unmount.push(slot.id);
                            }
                        } else {
                            slot.window.request_redraw();
                        }
                    }
                }
            }
        }
        for id in to_unmount {
            self.unmount_island(id);
        }
        if !newly_queued.is_empty() {
            for sub in newly_queued {
                if let Err(err) = self.enqueue(sub) {
                    error(&err, None, true, false);
                }
            }
            proxy.send_event(Wake::Islands).ok();
        }
    }

    /// Marks every island belonging to shared-state `group_id` dirty and schedules its redraw.
    pub(super) fn sync_shared_group(&mut self, group_id: u64) {
        for slot in &mut self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && r.app.state_group() == Some(group_id)
                && r.app.sync_shared_state()
            {
                r.frame_touch.mark_full();
                if web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended) {
                    r.app.covered_wake();
                    r.commit_requests(&slot.window);
                } else {
                    slot.window.request_redraw();
                }
            }
        }
    }

    /// Unmounts one island cleanly, releasing its listeners, `ResizeObserver`, surface, and
    /// `[data-rune-a11y]` mirror without affecting sibling islands.
    pub(super) fn unmount_island(&mut self, id: u64) {
        if let Some(pos) = self.slots.iter().position(|s| s.id == id) {
            let slot = self.slots.swap_remove(pos);
            self.registry.borrow_mut().unregister(slot.id);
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
        if matches!(event, WindowEvent::RedrawRequested) {
            self.redraw_slot(idx, proxy);
            return true;
        }
        let slot = &mut self.slots[idx];
        let mut running = slot.running.borrow_mut();
        let Some(r) = &mut *running else { return true };
        let _input = crate::input::time::arrived(&event);
        if _input.is_some() { r.frame_reports.note_input_now(); }
        if r.window_input(&event, &slot.window) {
            slot.window.request_redraw();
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
                slot.window.request_redraw();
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
                slot.window.request_redraw();
            }
        }
    }

    pub(super) fn poll_gpu_checks(&mut self) {
        for slot in &self.slots {
            if let Some(r) = &mut *slot.running.borrow_mut()
                && let Some(side) = r.draw.gpu_mut()
            {
                if side.renderer.poll_breaker_checks(&side.gpu.device) {
                    r.frame_touch.mark_full();
                    slot.window.request_redraw();
                }
                let completed = side.subtree_readbacks.poll(Some(&side.gpu.device), side.gpu.is_lost());
                if r.app.rt_mut().resolve_subtree_captures(completed) {
                    r.frame_touch.mark_full();
                    slot.window.request_redraw();
                }
            }
        }
    }

    /// Returns the earliest pending timer wake across all mounted islands, requesting immediate
    /// redraws for any visible island whose deadline has already arrived.
    pub(super) fn earliest_deadline(&self) -> Option<(Instant, f64)> {
        let mut earliest: Option<(Instant, f64)> = None;
        for slot in &self.slots {
            let Ok(running) = slot.running.try_borrow() else { continue };
            let Some(r) = &*running else { continue };
            let rt = r.app.rt();
            let Some(wall_start) = rt.wall_start else { continue };
            let Some(deadline) = r.merged_wake_deadline() else { continue };
            let covered = web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended);
            if !covered && deadline <= wall_start.elapsed().as_secs_f64() {
                slot.window.request_redraw();
                continue;
            }
            let target = if covered {
                web_math::web_hidden_timer_target(deadline, rt.polled_at())
            } else {
                deadline
            };
            let at = wall_start + Duration::from_secs_f64(target.max(0.0));
            if earliest.is_none_or(|(best, _)| at < best) {
                earliest = Some((at, target));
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
            let covered = web_math::web_wake_covered(!slot.shared.is_visible(), r.suspended);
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
                slot.window.request_redraw();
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
            slot.close();
        }
    }
}
