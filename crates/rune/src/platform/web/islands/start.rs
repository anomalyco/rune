use crate::platform::web::app::WebAppExt as _;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;

use rune_window::event_loop::{ActiveEventLoop, EventLoopProxy};
use rune_window::platform::web::{WindowAttributesExtWebSys, WindowExtWebSys};
use rune_window::window::Window;

use crate::Env;
use crate::time::Instant;

use super::super::app::StartedWebApp;
use super::super::gpu::Draw;
use super::super::{Running, Wake, error, frame, gpu, input, page, platform, web_math};
use super::{IslandManager, IslandSlot, clone_shared_webgpu, share_webgpu_canvas};

impl IslandManager {
    /// Creates `rune_window::window::Window`s and kicks off async font/GPU setup for every queued island.
    pub(in crate::platform::web) fn drain_queued(
        &mut self,
        event_loop: &ActiveEventLoop,
        proxy: &EventLoopProxy<Wake>,
        shared_webgpu: &mut Option<super::super::SharedWebGpu>,
    ) {
        let batch = std::mem::take(&mut *self.queued.borrow_mut());
        for mut pending in batch {
            if pending.control.unmount_requested() {
                pending.control.mark_mounted(false);
                if let Some(popup) = pending.popup.take() { popup.handle.mark_closed(None); }
                continue;
            }
            let extra = std::mem::take(&mut pending.extra_windows);
            let (mut popup, canvas) = if let Some(popup_spec) = pending.popup.take() {
                let Some((host, c)) = self.open_pending_popup(&mut pending, popup_spec, proxy) else { continue };
                (Some(host), c)
            } else {
                let c = match pending.canvas.take() {
                    Some(c) => match super::super::canvas::validate_direct(&c) {
                        Ok(()) => c,
                        Err(msg) => { error(&msg, Some(&c), true, false); pending.control.fail(msg); continue; }
                    },
                    None => match super::super::canvas::resolve_by_id(&pending.canvas_id) {
                        Ok(c) => c,
                        Err(msg) => { error(&msg, None, true, false); pending.control.fail(msg); continue; }
                    },
                };
                (None, c)
            };
            let is_popup = popup.is_some();
            if self.has_active_canvas(&pending.registry_key, &canvas) {
                let msg = super::super::canvas::already_mounted(&pending.canvas_id);
                if let Some(mut p) = popup.take() { p.note_open_failed(&msg); p.close(false); }
                else { error(&msg, Some(&canvas), true, false); }
                pending.control.fail(msg);
                continue;
            }
            if let Err(err) = self.registry.borrow_mut().register(pending.id, &pending.registry_key) {
                if let Some(mut p) = popup.take() { p.note_open_failed(&err); p.close(false); }
                else { error(&err, Some(&canvas), true, false); }
                pending.control.fail(err);
                continue;
            }
            self.active_canvases.borrow_mut().push((pending.id, canvas.clone()));
            let mut borrowed = page::Borrowed::default();
            if !is_popup { borrowed.canvas(&canvas); }
            let attrs = Window::default_attributes()
                .with_title(pending.title.as_ref())
                .with_prevent_default(false)
                .with_active(false)
                .with_html_canvas(Some(canvas.clone()))
                .with_append(false);
            let window = match event_loop.create_window(attrs) {
                Ok(w) => Arc::new(w),
                Err(e) => {
                    let msg = e.to_string();
                    borrowed.give_back();
                    self.active_canvases.borrow_mut().retain(|(sid, _)| *sid != pending.id);
                    self.registry.borrow_mut().unregister(pending.id);
                    if let Some(mut p) = popup.take() { p.note_open_failed(&msg); p.close(false); }
                    else { error(&msg, Some(&canvas), true, false); }
                    pending.control.fail(msg);
                    continue;
                }
            };
            canvas.remove_attribute(web_math::panic::PANIC_DOM_ATTR).ok();
            canvas.remove_attribute(web_math::panic::PANIC_SOURCE_DOM_ATTR).ok();
            canvas.set_attribute("data-rune-canvas", "").ok();
            if !canvas.has_attribute("tabindex") {
                canvas.set_attribute("tabindex", "0").ok();
            }
            if !is_popup {
                platform::style_inline_canvas(&canvas, pending.size.1, pending.fit_height);
            }
            let wake_proxy = proxy.clone();
            let wake: crate::Waker = Arc::new(move || { wake_proxy.send_event(Wake::Islands).ok(); });
            pending.control.connect(wake.clone());
            pending.control.mark_mounted(true);
            if pending.independent_shared {
                pending.shared.connect(wake);
            }
            super::super::page_fonts::register_css_font_urls(&pending.css_font_urls);
            let fonts: Rc<RefCell<Option<Vec<Vec<u8>>>>> = Rc::default();
            if pending.font_urls.is_empty() {
                *fonts.borrow_mut() = Some(Vec::new());
            } else {
                let fetches: Vec<_> = pending
                    .font_urls
                    .iter()
                    .map(|url| (url.clone(), platform::fetch_bytes(url)))
                    .collect();
                let (slot, font_proxy, font_key, font_shared, font_control) = (fonts.clone(), proxy.clone(), pending.window_key.clone(), pending.shared.clone(), pending.control.clone());
                rune_core::web_promise::spawn_local(async move {
                    let cancelled = || font_control.is_closed() || font_control.unmount_requested() || font_shared.quitting.load(std::sync::atomic::Ordering::Acquire);
                    let mut loaded = Vec::new();
                    for (url, fut) in fetches {
                        if cancelled() { return; }
                        match rune_core::web_promise::JsFuture::from(fut).await {
                            Ok(bytes) => {
                                if cancelled() { return; }
                                if let Some(decoded) = super::super::page_fonts::decode_fetched_font_keep_wire(&url, js_sys::Uint8Array::new(&bytes).to_vec(), Some(font_key.as_str())) {
                                    if !cancelled() { super::super::page_fonts::share_with_meta(decoded.wire_bytes(), &decoded.sfnt); }
                                    if !cfg!(feature = "web-platform-text") {
                                        loaded.push(decoded.into_sfnt());
                                    }
                                }
                            }
                            Err(e) => {
                                if cancelled() { return; }
                                web_sys::console::warn_2(&format!("rune: font {url} did not load:").into(), &e);
                                rune_core::diagnostic::emit(rune_core::diagnostic::DiagnosticSubsystem::Image, rune_core::diagnostic::DiagnosticSeverity::Degraded, rune_core::diagnostic::DiagnosticCode::ImageFontLoadFailed, Some(font_key.as_str()), format!("font {url} did not load: {e:?}"));
                            }
                        }
                    }
                    if cancelled() { return; }
                    *slot.borrow_mut() = Some(loaded);
                    font_proxy.send_event(Wake::Islands).ok();
                });
            }
            let adopted_gpu = pending.gpu.is_some();
            let asked = super::super::cpu_first_asked();
            let (island_cpu_first, island_asked) = if cfg!(feature = "cpu-boot") {
                (pending.cpu_first, asked.as_deref())
            } else {
                if let Some(msg) = crate::window::cpu_first::warn_missing_cpu_boot(
                    pending.cpu_first,
                    "globalThis.RUNE_CPU_FIRST",
                    asked.as_deref(),
                ) {
                    web_sys::console::warn_1(&format!("rune: {msg}").into());
                }
                (crate::CpuFirst::Off, None)
            };
            let start = web_math::cpu_canvas::resolve_web_start(
                island_cpu_first,
                island_asked,
                false,
                true,
                pending.gpu_loss_policy,
                adopted_gpu,
            );
            let pending_gpu: Rc<RefCell<Option<Result<gpu::ReadyGpu, String>>>> = Rc::default();
            let mut shared_gpu_device = false;
            if let Some(adopted) = pending.gpu.take() {
                *pending_gpu.borrow_mut() = Some(gpu::adopt_canvas_gpu(adopted, &canvas));
            } else if start != super::super::Start::CpuOnly {
                let probe_target = super::super::surface::ProbeTarget::from_window(
                    &window,
                    None,
                    pending.size,
                    !is_popup,
                    pending.fit_height,
                    false,
                    pending.srgb_blend,
                    pending.transparent,
                );
                if let Some(shared_gpu) = shared_webgpu.as_ref()
                    && crate::gpu::experimental::filter(pending.compositor_features).is_empty()
                {
                    let shared_handles = (
                        shared_gpu.instance.clone(),
                        shared_gpu.adapter.clone(),
                        shared_gpu.device.clone(),
                        shared_gpu.queue.clone(),
                    );
                    let (gpu_slot, gpu_proxy, features, srgb_blend, prewarm_effects, shared_core, control) = (
                        pending_gpu.clone(),
                        proxy.clone(),
                        pending.compositor_features,
                        pending.srgb_blend,
                        pending.prewarm_effects,
                        pending.shared.clone(),
                        pending.control.clone(),
                    );
                    let gpu_canvas = canvas.clone();
                    shared_gpu_device = true;
                    rune_core::web_promise::spawn_local(async move {
                        let (instance, adapter, device, queue) = shared_handles;
                        let max_dim = device.limits().max_texture_dimension_2d.max(1);
                        let probe_size = probe_target.resolve_size(&gpu_canvas, max_dim);
                        let res = match super::super::health::probe_webgpu_canvas(
                            &device,
                            &gpu_canvas,
                            probe_size,
                            probe_target.srgb_blend,
                            probe_target.transparent,
                        )
                        .await
                        {
                            Ok(profile) => {
                                if shared_core.quitting.load(std::sync::atomic::Ordering::Acquire)
                                    || control.unmount_requested()
                                {
                                    crate::app::IslandHandle { inner: control }.unmount();
                                    gpu_proxy.send_event(Wake::Islands).ok();
                                    return;
                                }
                                match share_webgpu_canvas(instance, adapter, device, queue, profile, &gpu_canvas) {
                                    Ok(mut ready) => {
                                        if !prewarm_effects.is_empty()
                                            && let Some(format) = super::super::pipelines::surface_render_format(
                                                &ready.gpu,
                                                &ready.surface,
                                                srgb_blend,
                                            )
                                            && let Ok(renderer) =
                                                crate::render::Renderer::try_new(&ready.gpu.device, format)
                                        {
                                            let ctx = renderer.web_effect_warm_context();
                                            let bg_device = ready.gpu.device.clone();
                                            let bg_shared = shared_core.clone();
                                            rune_core::web_promise::spawn_local(async move {
                                                super::super::pipelines::warm_effects_after_core(
                                                    bg_device,
                                                    ctx,
                                                    prewarm_effects,
                                                    bg_shared,
                                                );
                                            });
                                            ready.renderer = Some(renderer);
                                        }
                                        Ok(ready)
                                    }
                                    Err(err) => Err(err),
                                }
                            }
                            Err(why) => {
                                let summary = super::super::health::summary(&device);
                                let webgpu_err = format!(
                                    "WebGPU canvas swapchain probe failed at {}x{} ({summary}): {why}",
                                    probe_size.0, probe_size.1
                                );
                                #[cfg(feature = "webgl")]
                                {
                                    super::super::yield_turn().await;
                                    if shared_core.quitting.load(std::sync::atomic::Ordering::Acquire)
                                        || control.unmount_requested()
                                    {
                                        crate::app::IslandHandle { inner: control }.unmount();
                                        gpu_proxy.send_event(Wake::Islands).ok();
                                        return;
                                    }
                                    match gpu::try_webgl2(&gpu_canvas, features, &shared_core.quitting, false).await {
                                        Ok((gpu, surface)) => {
                                            if shared_core.quitting.load(std::sync::atomic::Ordering::Acquire)
                                                || control.unmount_requested()
                                            {
                                                gpu.device.destroy();
                                                crate::app::IslandHandle { inner: control }.unmount();
                                                gpu_proxy.send_event(Wake::Islands).ok();
                                                return;
                                            }
                                            Ok(gpu::ReadyGpu { gpu, surface, renderer: None })
                                        }
                                        Err(gl_err) => Err(format!(
                                            "WebGPU ({webgpu_err}) and WebGL2 ({gl_err}) unavailable"
                                        )),
                                    }
                                }
                                #[cfg(not(feature = "webgl"))]
                                {
                                    let _ = features;
                                    Err(webgpu_err)
                                }
                            }
                        };
                        *gpu_slot.borrow_mut() = Some(res);
                        gpu_proxy.send_event(Wake::Islands).ok();
                    });
                } else {
                    let (gpu_slot, gpu_proxy, features, srgb_blend, prewarm_effects, shared_core, control) = (
                        pending_gpu.clone(),
                        proxy.clone(),
                        pending.compositor_features,
                        pending.srgb_blend,
                        pending.prewarm_effects,
                        pending.shared.clone(),
                        pending.control.clone(),
                    );
                    let gpu_canvas = canvas.clone();
                    rune_core::web_promise::spawn_local(async move {
                        let res = match gpu::gpu(gpu_canvas, features, &shared_core.quitting, false, probe_target).await {
                            Ok((gpu, surface)) => {
                                let backend = gpu.adapter.get_info().backend;
                                let renderer = if backend == rune_gpu::Backend::BrowserWebGpu
                                    && let Some(format) = super::super::pipelines::surface_render_format(&gpu, &surface, srgb_blend)
                                {
                                    let warmed = super::super::pipelines::warm(&gpu.device, format, prewarm_effects, &shared_core).await;
                                    if warmed.is_some() {
                                        crate::marks::mark("web.gpu.warmed");
                                    }
                                    warmed
                                } else {
                                    None
                                };
                                if shared_core.quitting.load(std::sync::atomic::Ordering::Acquire)
                                    || control.unmount_requested()
                                {
                                    drop(renderer);
                                    gpu.device.destroy();
                                    // Mark the cancelled slot unmounted and wake `Wake::Islands` so
                                    // `IslandManager` removes the slot, unregisters its canvas ID from
                                    // `IslandRegistry`, and restores borrowed canvas styles.
                                    crate::app::IslandHandle { inner: control }.unmount();
                                    gpu_proxy.send_event(Wake::Islands).ok();
                                    return;
                                }
                                Ok(gpu::ReadyGpu { gpu, surface, renderer })
                            }
                            Err(err) => Err(err),
                        };
                        *gpu_slot.borrow_mut() = Some(res);
                        gpu_proxy.send_event(Wake::Islands).ok();
                    });
                }
            }
            let window_id = window.id();
            let resize_redraw = frame::ResizeRedraw::new_event(proxy.clone(), Wake::IslandResizeRedraw(window_id));
            let running: Rc<RefCell<Option<Running>>> = Rc::default();
            let panic_target = super::super::panic_hook::register_target(
                Some(pending.canvas_id.clone()),
                Some(canvas.clone()),
                pending.shared.clone(),
                Rc::downgrade(&running),
            );
            let on_gpu_fallback = pending.on_gpu_fallback.take();
            self.slots.push(IslandSlot {
                id: pending.id,
                control: pending.control.clone(),
                window_id,
                window,
                borrowed,
                shared: pending.shared.clone(),
                independent_shared: pending.independent_shared,
                independent_quit_unmounts: pending.independent_quit_unmounts,
                running,
                resize_redraw,
                start,
                adopted_gpu,
                shared_gpu_device,
                fonts,
                pending_gpu,
                on_gpu_fallback,
                pending: Some(pending),
                occluded: false,
                lost: Rc::default(),
                panic_target,
                popup,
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
    pub(in crate::platform::web) fn try_start_ready(
        &mut self,
        proxy: &EventLoopProxy<Wake>,
        shared_webgpu: &mut Option<super::super::SharedWebGpu>,
    ) {
        let mut failed_ids = Vec::new();
        let mut spawned_sub_islands = Vec::new();
        for slot in &mut self.slots {
            if slot.running.borrow().is_some() || slot.pending.is_none() {
                continue;
            }
            if slot.control.unmount_requested()
                || slot.shared.quitting.load(std::sync::atomic::Ordering::Acquire)
            {
                failed_ids.push(slot.id);
                continue;
            }
            let cpu_only = slot.start == super::super::Start::CpuOnly;
            if slot.fonts.borrow().is_none() || (!cpu_only && slot.pending_gpu.borrow().is_none()) {
                continue;
            }
            let fonts = slot.fonts.borrow_mut().take().unwrap_or_default();
            let ready = if cpu_only {
                None
            } else {
                let taken = slot.pending_gpu.borrow_mut().take();
                match taken {
                    Some(Ok(ready)) => Some(ready),
                    Some(Err(e)) => {
                        let on_gpu_fallback = slot.on_gpu_fallback.take();
                        slot.fail_gpu_init(&e, on_gpu_fallback);
                        failed_ids.push(slot.id);
                        continue;
                    }
                    None => continue,
                }
            };
            let (owns_gpu_device, shares_gpu_device) = if let Some(ready) = ready.as_ref() {
                let is_webgpu = ready.gpu.adapter.get_info().backend == rune_gpu::Backend::BrowserWebGpu;
                let shares_device = if slot.adopted_gpu || !is_webgpu {
                    false
                } else if slot.shared_gpu_device {
                    true
                } else if shared_webgpu.is_none() {
                    *shared_webgpu = clone_shared_webgpu(&ready.gpu);
                    true
                } else {
                    shared_webgpu
                        .as_ref()
                        .is_some_and(|shared| ready.gpu.device == shared.device)
                };
                (!slot.adopted_gpu && !shares_device, shares_device)
            } else {
                (false, false)
            };
            let mut pending = slot.pending.take().expect("pending island");
            #[cfg(debug_assertions)]
            let dev_state_key = pending.dev_state_key.take();
            let fit_height = pending.fit_height;
            let keep_awake = pending.keep_awake;
            let inhibit_shortcuts = pending.inhibit_shortcuts;
            let confirm_leave = pending.confirm_leave;
            let ambient_period = pending.ambient_period;
            let unfocused_period = pending.unfocused_period;
            let rest_after = pending.rest_after;
            let (idle_surface_after, whole_frames) = (pending.web_idle_surface_reconfigure, pending.whole_frames);
            let (transparent, click_through_empty, preserve_host_focus) = (pending.transparent, pending.click_through_empty, pending.preserve_host_focus);
            let gpu_loss_policy = pending.gpu_loss_policy;
            let spec_size = pending.size;
            let window_key = pending.window_key.clone();
            let on_ready = pending.on_ready.take();
            let on_frame_encoded = pending.on_frame_encoded.take();
            let late_fonts = std::mem::take(&mut pending.late_font_urls);
            for font in std::mem::take(&mut pending.on_demand_fonts) {
                super::super::full_faces::register_lazy_font_with(font);
            }
            let on_demand_proxy = proxy.clone();
            super::super::full_faces::install_on_demand(true, Some(window_key.clone()), move || {
                on_demand_proxy.send_event(Wake::App).ok();
                on_demand_proxy.send_event(Wake::Islands).ok();
            });
            let scale = slot.window.scale_factor() as f32;
            let max_dim = ready.as_ref().map_or(frame::CPU_MAX_DIM, |ready| {
                ready.gpu.device.limits().max_texture_dimension_2d.max(1)
            });
            let inner = slot.window.inner_size();
            let css = slot.window.html_canvas().map_or((0.0, 0.0), |c| (c.client_width().max(0) as f32, c.client_height().max(0) as f32));
            let fixed = web_math::fix_canvas_size(css, (inner.width, inner.height), spec_size, scale, fit_height);
            let mut size = rune_window::dpi::PhysicalSize::new(fixed.0, fixed.1);
            let (realm_win, realm_doc) = super::popup::canvas_realm(slot.window.html_canvas().as_ref());
            let dark = realm_win.as_ref().and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten()).is_some_and(|q| q.matches());
            let wake_proxy = proxy.clone();
            let wake: crate::Waker = Arc::new(move || { wake_proxy.send_event(Wake::Islands).ok(); });
            let live_proxy = proxy.clone();
            let live_wake: crate::Waker = Arc::new(move || { live_proxy.send_event(Wake::Live).ok(); });
            let target_ref = slot.panic_target.target_ref();
            let StartedWebApp { mut app, menus, shortcuts, fonts: spec_fonts, observability, prewarm_shaders } = {
                let _island = target_ref.enter();
                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::View);
                pending.start(
                    fonts,
                    (size.width as f32 / scale, size.height as f32 / scale),
                    Env::new(dark, scale),
                    wake.clone(),
                    live_wake,
                )
            };
            if let Some(href) = super::super::current_url() {
                crate::platform::web_history::set_live_page_url(Some(&href));
            }
            app.rt_mut().enable_live_page_url();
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
                let h = {
                    let _island = target_ref.enter();
                    let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::View);
                    let _startup = observability.scope_stages(None);
                    app.content_height()
                };
                app.rt_mut().set_viewport((w, h), scale);
                size.height = (h * scale).round().max(1.0) as u32;
                if let Some(canvas) = slot.window.html_canvas() {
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
            let doc_visible = realm_doc.as_ref().is_none_or(|d| !d.hidden());
            let physical = (size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
            let Some(canvas) = slot.window.html_canvas() else {
                if let Some(ready) = ready {
                    drop(ready.renderer);
                    if owns_gpu_device {
                        ready.gpu.device.destroy();
                    }
                }
                if let Some(p) = &mut slot.popup { p.note_open_failed("canvas unavailable before mount"); }
                slot.control.fail("canvas unavailable before mount");
                failed_ids.push(slot.id);
                continue;
            };
            let embedded = slot.popup.is_none();
            let doc_scope = super::DocScope::for_canvas(&canvas, doc_visible, slot.popup.as_ref().map(|p| p.js.clone()));
            if !doc_scope.is_foreign() {
                slot.shared.set_visible(doc_visible);
            }
            let initial_suspended = web_math::initial_web_suspended(
                super::super::health::canvas_hidden_or_detached(&canvas),
                css,
                fit_height,
            );
            let start_covered = web_math::web_surface_covered(
                !doc_visible,
                initial_suspended,
                slot.occluded,
            );
            let draw = match ready {
                Some(ready) => {
                    let side = match gpu::gpu_side(
                        ready,
                        gpu::GpuSideConfig {
                            size: physical,
                            start_covered,
                            transparent,
                            policy: gpu_loss_policy,
                        },
                        app.rt_mut(),
                        slot.lost.clone(),
                        proxy.clone(),
                    ) {
                        Ok(side) => side,
                        Err(e) => {
                            let on_gpu_fallback = slot.on_gpu_fallback.take();
                            slot.fail_gpu_init(&e, on_gpu_fallback);
                            failed_ids.push(slot.id);
                            continue;
                        }
                    };
                    let adapter_info = std::sync::Arc::new(side.gpu.adapter.get_info());
                    if slot.independent_shared {
                        slot.shared.set_gpu_adapter_info(Some(adapter_info.clone()));
                    }
                    super::super::draw::sync_rt_gpu(app.rt_mut(), Some(adapter_info));
                    Draw::Gpu(side)
                }
                None => {
                    let cpu = match super::super::cpu_canvas::CpuCanvas::on(&canvas, transparent) {
                        Ok(cpu) => cpu,
                        Err(msg) => {
                            if let Some(p) = &mut slot.popup { p.note_open_failed(msg); }
                            slot.control.fail(msg);
                            slot.borrowed.give_back_styles();
                            if slot.independent_shared {
                                slot.shared.set_window_error(Some(msg.to_owned()));
                            }
                            error(msg, Some(&canvas), true, false);
                            failed_ids.push(slot.id);
                            continue;
                        }
                    };
                    crate::render::cpu_boot::attach_text(&mut app.rt_mut().text.atlas);
                    let reason = web_math::draw_mode::CpuReason::for_start(slot.start);
                    if slot.independent_shared {
                        slot.shared.set_gpu_adapter_info(None);
                    }
                    super::super::draw::sync_rt_cpu(app.rt_mut(), reason.render_tier());
                    let cpu = cpu.with_cap(web_math::cpu_canvas::CpuBackingCap::for_reason(reason));
                    Draw::Cpu { cpu, reason }
                }
            };
            let cursor = crate::cursor::os::OsCursor::new();
            input::configure_runtime_policies(app.rt_mut());
            let input = input::Bridge::new(&canvas, Rc::downgrade(&slot.running), slot.window.clone(), input::Mode {
                embedded, fit_height, document: false, test_id_attr: app.rt().test_id_attribute(),
                automation: app.rt().host.web_automation, click_through_empty, preserve_host_focus,
            });
            app.rt_mut().set_preserve_host_focus(input.preserve_host_focus);
            let native_views = crate::native_view::web::NativeViews::new(input.handle.clone());
            let nv_window = slot.window.clone();
            native_views.set_wake(Rc::new(move || { nv_window.request_redraw(); }));
            if keep_awake {
                input::sync_keep_awake(&input.handle, true);
            }
            if inhibit_shortcuts {
                input::sync_inhibit_shortcuts(&input.handle, true);
            }
            _ = app.set_network_status(super::super::network::current_status());
            let lifecycle = super::super::lifecycle::Guard::install(confirm_leave, Rc::downgrade(&slot.running));
            let net_window = slot.window.clone();
            let _network = super::super::network::Guard::install(Rc::downgrade(&slot.running), move || {
                net_window.request_redraw();
            });
            #[cfg(debug_assertions)]
            let _dev_state = dev_state_key.map(|key| super::super::dev_state::install(key, Rc::downgrade(&slot.running)));
            let (font_running, font_window) = (Rc::downgrade(&slot.running), slot.window.clone());
            let _font_watch = super::super::page_fonts::FontWatch::start(move || {
                if let Some(rc) = font_running.upgrade() && let Ok(mut guard) = rc.try_borrow_mut() && let Some(r) = &mut *guard {
                    r.frame_touch.mark_full();
                    r.app.rt_mut().invalidate();
                    r.note_redraw_requested();
                }
                font_window.request_redraw();
            });
            let _location_watch = super::super::location::LocationWatch::start(Rc::downgrade(&slot.running), slot.window.clone());
            let _service_worker_watch = app.has_on_service_worker_update().then(|| super::super::service_worker::ServiceWorkerWatch::start(Rc::downgrade(&slot.running), slot.window.clone()));
            let doc_focused = realm_doc.as_ref().is_none_or(|d| d.has_focus().unwrap_or(true));
            app.rt_mut().set_gpu_resources_hosted(true);
            let window_handle = slot.popup.as_ref().map_or_else(|| crate::WindowHandle::new(&window_key), |p| p.handle.clone());
            let primary_id = slot.independent_shared.then(|| slot.shared.id());
            let _memory = super::super::memory::Registration::register(
                primary_id,
                Some(slot.id),
                Rc::downgrade(&slot.running),
            );
            let mut run = Running {
                draw, app, shared: slot.shared.clone(), proxy: proxy.clone(),
                resize_redraw: slot.resize_redraw.clone(),
                clock: crate::frame::clock::FrameClock::new(now),
                frame_cap: rune_present::pacing::frame_cap::FrameCap::new(ambient_period, unfocused_period, doc_focused),
                rest: crate::window::Rest::default(),
                rest_after,
                idle_surface_after, whole_frames,
                idle_surface_config: Default::default(),
                idle_surface: Default::default(),
                suspended: initial_suspended, frame_touch: web_math::present::WebFrameTouch::Full, raf_wake: web_math::raf_wake::initial_web_raf_state(slot.occluded, !doc_visible), embedded, document: false,
                presented: false, cpu_blocked_on_gpu: false, last_presented: None,
                window_key, window_handle, owns_gpu_device, shares_gpu_device, gpu_device_lost: false, on_ready,
                first_ready: web_math::ready::WebFirstReady::default(), ready_alive: Rc::new(std::cell::Cell::new(true)), initial_covered_polled: false,
                frame_reports, observability,
                late_fonts, fonts: spec_fonts, band: None, size: physical, cursor,
                lifecycle,
                quit_consent: Default::default(),
                doc_scope,
                _network,
                #[cfg(debug_assertions)]
                _dev_state,
                _font_watch, _location_watch, _service_worker_watch, panic_target: target_ref, _gpu_panic_cleanup: None, _menus: menus, shortcuts, input,
                web_images: Default::default(), native_views, clipboard, frame_capture, in_canvas: Default::default(), prewarm_shaders,
                _memory,
            };
            run.sync_gpu_panic_state();
            // Drain pre-mount targeted updates only after canvas, GPU/CPU, and input setup have
            // all succeeded so a failed mount never executes callbacks against shared state.
            let is_alive = || !slot.control.is_closed();
            let (had_targeted, mut should_unmount) = {
                let _island = run.panic_target.enter();
                let _phase = super::super::panic_hook::enter_phase(crate::PanicPhase::Update);
                let _receiving = run.shortcuts.receiving();
                let (had, _) = run.app.drain_island_updates_checked(slot.id, &is_alive);
                if had {
                    run.app.rt_mut().schedule_pending_wakes();
                }
                (had, slot.control.is_closed() || run.take_quit_or_consent())
            };
            spawned_sub_islands.extend(run.app.take_queued_web_islands());
            if had_targeted && !should_unmount && initial_suspended {
                let _island = run.panic_target.enter();
                run.initial_covered_polled = true;
                if run.app.covered_wake() || run.app.rt().needs_commit() {
                    run.note_covered_dirty();
                }
                run.commit_requests(&slot.window);
                run.sync_input(false);
                should_unmount |= slot.control.is_closed() || run.take_quit_or_consent();
            }
            if should_unmount {
                run.disarm_first_ready();
            } else {
                should_unmount |= run.init_first_ready(now, start_covered, &slot.window)
                    || slot.control.is_closed();
                if should_unmount {
                    run.disarm_first_ready();
                }
            }
            if !should_unmount && !start_covered {
                run.note_redraw_requested();
            }
            *slot.running.borrow_mut() = Some(run);
            if should_unmount {
                failed_ids.push(slot.id);
            } else {
                if let Some(p) = &mut slot.popup { p.mark_started(f64::from(scale)); }
                match web_math::web_startup_wake(start_covered, initial_suspended) {
                    web_math::WebStartupWake::RequestRedraw => slot.window.request_redraw(),
                    web_math::WebStartupWake::ResetCachedSize => slot.window.reset_cached_size(),
                    web_math::WebStartupWake::WaitForReveal => {}
                }
            }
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
}
