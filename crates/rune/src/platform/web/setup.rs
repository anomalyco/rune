//! Primary web app startup (`Browser::start_app`), error overlay rendering, and startup diagnostics.

use crate::platform::web::app::WebAppExt as _;
use std::sync::Arc;

use rune_window::{
    event_loop::ActiveEventLoop,
    platform::web::WindowExtWebSys,
};

use crate::{Env, time::Instant};

use super::{
    Browser, Running, Start, Wake, app, cpu_canvas, frame, full_faces, gpu::{self, Draw},
    health, input, islands, lifecycle, location, network, page_fonts, panic_hook, service_worker,
    web_math,
    windows,
};

#[cfg(debug_assertions)]
use super::dev_state;

/// For a measuring harness that sets `globalThis.__runeTextProbe` before the module runs:
/// `globalThis.__runeLines(text, size, weight, width)` gives the UTF-16 offsets where Rune starts
/// each line of `text` in the sans family (points), to compare with the browser's own lines.
pub(super) fn text_probe() {
    let global = js_sys::global();
    if !js_sys::Reflect::get(&global, &"__runeTextProbe".into()).is_ok_and(|v| v.is_truthy()) {
        return;
    }
    let lines = wasm_bindgen::closure::Closure::<dyn Fn(String, f32, f32, f32) -> Vec<u32>>::new(
        |text: String, size: f32, weight: f32, width: f32| {
            crate::text::line_starts(&text, size, weight, width)
                .into_iter()
                .map(|b| text[..b].encode_utf16().count() as u32)
                .collect::<Vec<u32>>()
        },
    );
    js_sys::Reflect::set(&global, &"__runeLines".into(), lines.as_ref()).ok();
    lines.forget();
}

pub(super) fn warn_native_window(requests: &crate::app::WindowRequests) {
    if requests
        .window
        .as_ref()
        .is_some_and(|r| !matches!(r, crate::app::WindowRequest::Open(_) | crate::app::WindowRequest::Show))
        || requests.position.is_some()
        || requests.place.is_some()
        || requests.activation == Some(crate::app::Activation::Minimize)
    {
        web_sys::console::warn_1(&"Native window management is ignored on web.".into());
    }
}

/// Reports `message` to the console, and on screen in a `<pre data-rune-error>` unless the app is
/// a `web_document` with `--html` static HTML (`[data-rune-static]`). Fatal GPU fallback paths use
/// [`error_with_options`] to also suppress the overlay when the host handles `runegpufallback` or
/// `App::on_gpu_fallback`.
pub(super) fn error(
    message: &str,
    target: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
) {
    error_with_options(message, target, embedded, document, false, false, false, false);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn error_with_options(
    message: &str,
    target: Option<&web_sys::HtmlCanvasElement>,
    embedded: bool,
    document: bool,
    fallback_prevented: bool,
    canvas_hidden_before: bool,
    canvas_hidden_after: bool,
    quitting: bool,
) {
    web_sys::console::error_1(&message.into());
    let Some(doc) = web_sys::window().and_then(|w| w.document()) else {
        return;
    };
    let has_static_html =
        document && doc.query_selector("[data-rune-static]").ok().flatten().is_some();
    if !web_math::gpu_recovery::should_show_error_overlay(web_math::gpu_recovery::ErrorOverlayContext {
        document,
        has_static_html,
        fallback_prevented,
        canvas_hidden_before,
        canvas_hidden_after,
        quitting,
    }) {
        return;
    }
    let parent = target.and_then(|canvas| canvas.parent_node());
    let placement = web_math::gpu_recovery::error_overlay_placement(embedded, parent.is_some());
    if placement == web_math::gpu_recovery::ErrorOverlayPlacement::ConsoleOnly {
        return;
    }
    if let Ok(label) = doc.create_element("pre") {
        label.set_attribute("data-rune-error", "").ok();
        label.set_text_content(Some(message));
        match placement {
            web_math::gpu_recovery::ErrorOverlayPlacement::Inline => {
                if let (Some(canvas), Some(parent)) = (target, parent) {
                    label
                        .set_attribute(
                            "style",
                            "margin:0;padding:16px;white-space:pre-wrap;background:Canvas;color:CanvasText;border:1px solid #444;border-radius:8px",
                        )
                        .ok();
                    parent.insert_before(&label, Some(canvas)).ok();
                }
            }
            web_math::gpu_recovery::ErrorOverlayPlacement::FullPage => {
                if let Some(body) = doc.body() {
                    label
                        .set_attribute(
                            "style",
                            "position:fixed;inset:0;z-index:2147483647;padding:24px;white-space:pre-wrap;background:Canvas;color:CanvasText",
                        )
                        .ok();
                    body.append_child(&label).ok();
                }
            }
            web_math::gpu_recovery::ErrorOverlayPlacement::ConsoleOnly => {}
        }
    }
}

impl Browser {
    /// Makes the running app once its fonts are in, and for a page that starts on the GPU its
    /// GPU too: the runtime, the input bridge and what draws its first frame.
    pub(super) fn start_app(&mut self, event_loop: &ActiveEventLoop) {
        if panic_hook::is_panicked() {
            event_loop.exit();
            return;
        }
        if self.running.borrow().is_some() || self.app.is_none() {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };
        if self.fonts.borrow().is_none() {
            return;
        }
        let gpu_first = self.start == Start::GpuFirst;
        if gpu_first && self.pending.borrow().is_none() {
            return;
        }
        let fonts = self.fonts.borrow_mut().take().unwrap_or_default();
        let mut terminal_init_error = None;
        let mut early_gpu_fallback: Option<String> = None;
        let gpu = if gpu_first {
            let taken = self.pending.borrow_mut().take();
            match taken {
                Some(Ok(gpu)) => Some(gpu),
                Some(Err(e)) => {
                    if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
                        terminal_init_error = Some(e);
                        None
                    } else {
                        self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Init, &e, &e);
                        return;
                    }
                }
                None => return,
            }
        } else if self.start.is_cpu_first() {
            // Only skip CpuCanvas when Pass-2 async pipeline warm produced a ready Renderer; if
            // async warming missed, leave `ready` queued so Frame 0 presents on CpuCanvas first
            // without blocking on synchronous `Renderer::try_new`.
            let taken = if self
                .pending
                .borrow()
                .as_ref()
                .is_some_and(|r| r.as_ref().is_ok_and(|ready| ready.renderer.is_some()))
            {
                self.pending.borrow_mut().take()
            } else {
                None
            };
            match taken {
                Some(Ok(gpu)) => {
                    let (seq, startup) = &mut self.gpu_startup;
                    let _ = startup.step(seq, web_math::GpuStartupEvent::WebGpuSucceeded);
                    Some(gpu)
                }
                _ => None,
            }
        } else {
            None
        };
        let mut pending = self.app.take().expect("one canvas initialization");
        let window_key = std::mem::take(&mut pending.window_key);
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
        let spec_size = pending.size;
        let on_ready = pending.on_ready.take();
        let on_frame_encoded = pending.on_frame_encoded.take();
        let late_fonts = std::mem::take(&mut pending.late_font_urls);
        for font in std::mem::take(&mut pending.on_demand_fonts) {
            full_faces::register_lazy_font_with(font);
        }
        let on_demand_proxy = self.proxy.clone();
        full_faces::install_on_demand(!self.document, Some(window_key.clone()), move || {
            on_demand_proxy.send_event(Wake::App).ok();
            on_demand_proxy.send_event(Wake::Islands).ok();
        });
        let initial_in_canvas = std::mem::take(&mut pending.initial_in_canvas);
        let initial_overlays = std::mem::take(&mut pending.initial_overlays);
        let overlay_defaults = pending.overlay_defaults.clone();
        let scale = window.scale_factor() as f32;
        let document = self.document;
        let max_dim = gpu.as_ref().map_or(frame::CPU_MAX_DIM, |ready| {
            ready.gpu.device.limits().max_texture_dimension_2d.max(1)
        });
        // A page's canvas is its band: the visible height plus a skirt of overscan, sized
        // before the box is measured so the first frame is that tall.
        let band = if document {
            let (view, band) = frame::band_css(&window, scale, max_dim);
            frame::set_band_height(&window, band);
            Some((view, band))
        } else {
            None
        };
        // Both sides from the canvas's own box: a browser that reports the box in CSS pixels
        // (Chromium's emulated device scale) would otherwise leave the height at the CSS
        // height, which its style stretches back over the screen: a 2× vertical stretch.
        let inner = window.inner_size();
        let css = window.html_canvas().map_or((0.0, 0.0), |c| {
            (c.client_width().max(0) as f32, c.client_height().max(0) as f32)
        });
        let fixed =
            web_math::fix_canvas_size(css, (inner.width, inner.height), spec_size, scale, fit_height);
        let mut size = rune_window::dpi::PhysicalSize::new(fixed.0, fixed.1);
        let dark = web_sys::window()
            .and_then(|w| w.match_media("(prefers-color-scheme: dark)").ok().flatten())
            .is_some_and(|q| q.matches());
        let proxy = self.proxy.clone();
        let wake = self.app_woken.waker(move || proxy.send_event(Wake::App).is_ok());
        let live_proxy = self.proxy.clone();
        let live_wake: crate::Waker = Arc::new(move || {
            live_proxy.send_event(Wake::Live).ok();
        });
        let target_ref = self
            .panic_target
            .as_ref()
            .expect("primary panic target registered before start_app")
            .target_ref();
        let app::StartedWebApp {
            mut app,
            menus,
            shortcuts,
            fonts: spec_fonts,
            observability,
            prewarm_shaders,
        } = {
            let _island = target_ref.enter();
            let _phase = panic_hook::enter_phase(crate::PanicPhase::View);
            pending.start(
                fonts,
                (size.width as f32 / scale, size.height as f32 / scale),
                Env::new(dark, scale),
                wake.clone(),
                live_wake.clone(),
            )
        };
        if let Some(href) = super::current_url() {
            crate::platform::web_history::set_live_page_url(Some(&href));
        }
        app.rt_mut().enable_live_page_url();
        let frame_reports = crate::frame::encoded::FrameReports::with_observability(
            on_frame_encoded,
            observability.wants_stages(),
            observability.observation_slot(),
            Some(&window_key),
        );
        // A page brings its own fonts for its mirror; an app's are the page's (`page_fonts`).
        let page_fonts = if document { &[][..] } else { spec_fonts };
        if let Some((view, band)) = band {
            let rt = app.rt_mut();
            rt.page_mode();
            rt.set_band(band, view);
            rt.set_viewport((size.width as f32 / scale, band), scale);
        } else if fit_height {
            let w = (size.width as f32 / scale).max(1.0);
            {
                let rt = app.rt_mut();
                rt.host.set_fit_height(true);
                rt.set_viewport((w, spec_size.1), scale);
            }
            let h = {
                let _island = target_ref.enter();
                let _phase = panic_hook::enter_phase(crate::PanicPhase::View);
                let _startup = observability.scope_stages(None);
                app.content_height()
            };
            app.rt_mut().set_viewport((w, h), scale);
            size.height = (h * scale).round().max(1.0) as u32;
            if let Some(canvas) = window.html_canvas() {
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
        frame_capture.connect(wake.clone());
        let doc_visible =
            web_sys::window().and_then(|w| w.document()).is_none_or(|d| !d.hidden());
        self.shared.set_visible(doc_visible);
        let doc_focused = web_sys::window()
            .and_then(|w| w.document())
            .is_none_or(|d| d.has_focus().unwrap_or(true));
        let physical = (size.width.clamp(1, max_dim), size.height.clamp(1, max_dim));
        let sync_proxy = self.proxy.clone();
        app.install_state_notify(Box::new(move |group_id| {
            sync_proxy.send_event(Wake::SyncGroup(group_id)).ok();
        }));
        let queued_shared = app.take_queued_web_islands();
        let mut started_webgl = false;
        let mut owns_gpu_device = true;
        let mut shares_gpu_device = false;
        let initial_suspended = window.html_canvas().as_ref().is_some_and(|c| {
            web_math::initial_web_suspended(health::canvas_hidden_or_detached(c), css, fit_height)
        });
        let start_covered = web_math::web_surface_covered(
            !doc_visible,
            initial_suspended,
            self.occluded,
        );
        let draw = match gpu {
            Some(ready) => match gpu::gpu_side(
                ready,
                gpu::GpuSideConfig {
                    size: physical,
                    start_covered,
                    transparent: self.transparent,
                    policy: self.gpu_loss_policy,
                },
                app.rt_mut(),
                self.lost.clone(),
                self.proxy.clone(),
            ) {
                Ok(side) => {
                    if !gpu_first
                        && let Some(c) = window.html_canvas()
                    {
                        c.style().remove_property("opacity").ok();
                    }
                    started_webgl = side.backend == rune_gpu::Backend::Gl;
                    if let Some(shared) = islands::clone_shared_webgpu(&side.gpu) {
                        if self.shared_webgpu.is_none() {
                            self.shared_webgpu = Some(shared);
                        }
                        shares_gpu_device = self
                            .shared_webgpu
                            .as_ref()
                            .is_some_and(|s| side.gpu.device == s.device);
                        owns_gpu_device = !shares_gpu_device;
                    }
                    let adapter_info = std::sync::Arc::new(side.gpu.adapter.get_info());
                    self.shared.set_gpu_adapter_info(Some(adapter_info.clone()));
                    super::draw::sync_rt_gpu(app.rt_mut(), Some(adapter_info));
                    Draw::Gpu(side)
                }
                Err(e) if !gpu_first => {
                    web_sys::console::warn_1(
                        &format!("rune: the page draws on the CPU ({e})").into(),
                    );
                    crate::marks::mark("web.gpu.failed");
                    let Some(canvas) = window.html_canvas() else {
                        return;
                    };
                    let Some(mut cpu) = cpu_canvas::CpuCanvas::under(&canvas, self.transparent) else {
                        error(
                            "This page couldn't make a canvas to draw in.",
                            Some(&canvas),
                            self.embedded,
                            self.document,
                        );
                        self.end(event_loop);
                        return;
                    };
                    cpu.set_wake(&self.proxy);
                    crate::render::cpu_boot::attach_text(&mut app.rt_mut().text.atlas);
                    let reason = web_math::draw_mode::CpuReason::InitFailed;
                    self.shared.set_gpu_adapter_info(None);
                    super::draw::sync_rt_cpu(app.rt_mut(), reason.render_tier());
                    early_gpu_fallback = Some(e);
                    Draw::Cpu { cpu, reason }
                }
                Err(e) => {
                    if self.gpu_loss_policy == crate::GpuLossPolicy::Terminal {
                        terminal_init_error = Some(e);
                        Draw::TerminalFailed
                    } else {
                        self.fail_gpu_fatal(event_loop, crate::GpuFallbackStage::Init, &e, &e);
                        return;
                    }
                }
            },
            None if terminal_init_error.is_some() => Draw::TerminalFailed,
            None => {
                let Some(canvas) = window.html_canvas() else {
                    return;
                };
                let cpu = if web_math::cpu_canvas::cpu_canvas_in_place(self.start, self.embedded) {
                    cpu_canvas::CpuCanvas::on(&canvas, self.transparent)
                } else {
                    cpu_canvas::CpuCanvas::under(&canvas, self.transparent)
                        .ok_or("This page couldn't make a canvas to draw in.")
                };
                let mut cpu = match cpu {
                    Ok(cpu) => cpu,
                    Err(msg) => {
                        error(msg, Some(&canvas), self.embedded, self.document);
                        self.end(event_loop);
                        return;
                    }
                };
                // The first frame's glyphs queue fills for the CPU painter.
                crate::render::cpu_boot::attach_text(&mut app.rt_mut().text.atlas);
                let reason = web_math::draw_mode::CpuReason::for_start(self.start);
                self.shared.set_gpu_adapter_info(None);
                super::draw::sync_rt_cpu(app.rt_mut(), reason.render_tier());
                cpu.set_wake(&self.proxy);
                if reason == web_math::draw_mode::CpuReason::CpuOnly {
                    cpu.disable_gl();
                }
                let cpu = cpu.with_cap(web_math::cpu_canvas::CpuBackingCap::for_reason(reason));
                Draw::Cpu { cpu, reason }
            }
        };
        if started_webgl {
            self.ensure_webgl_watch();
        }
        let cursor = crate::cursor::os::OsCursor::new();
        input::configure_runtime_policies(app.rt_mut());
        let input = input::Bridge::new(
            &window.html_canvas().unwrap(),
            std::rc::Rc::downgrade(&self.running),
            window.clone(),
            input::Mode {
                embedded: self.embedded,
                fit_height,
                document,
                test_id_attr: app.rt().test_id_attribute(),
                automation: app.rt().host.web_automation,
                click_through_empty: self.click_through_empty,
                preserve_host_focus: self.preserve_host_focus,
            },
        );
        app.rt_mut().apply_web_trackpad_bounce(
            !self.embedded && !fit_height && !document,
            input.is_mac,
        );
        let native_views = crate::native_view::web::NativeViews::new(input.handle.clone());
        let nv_proxy = self.proxy.clone();
        native_views.set_wake(std::rc::Rc::new(move || {
            nv_proxy.send_event(Wake::App).ok();
        }));
        if keep_awake {
            input::sync_keep_awake(&input.handle, true);
        }
        if inhibit_shortcuts {
            input::sync_inhibit_shortcuts(&input.handle, true);
        }
        _ = app.set_network_status(network::current_status());
        let lifecycle =
            lifecycle::Guard::install(confirm_leave, std::rc::Rc::downgrade(&self.running));
        let net_window = window.clone();
        let _network = network::Guard::install(std::rc::Rc::downgrade(&self.running), move || {
            net_window.request_redraw();
        });
        #[cfg(debug_assertions)]
        let _dev_state =
            dev_state_key.map(|key| dev_state::install(key, std::rc::Rc::downgrade(&self.running)));
        let font_proxy = self.proxy.clone();
        let _font_watch = page_fonts::FontWatch::start(move || {
            font_proxy.send_event(Wake::App).ok();
        });
        let _location_watch =
            location::LocationWatch::start(std::rc::Rc::downgrade(&self.running), window.clone());
        let _service_worker_watch = app.has_on_service_worker_update().then(|| {
            service_worker::ServiceWorkerWatch::start(std::rc::Rc::downgrade(&self.running), window.clone())
        });
        let mut in_canvas = windows::WebWindows::new(
            &window_key,
            (physical.0 as f32 / scale, physical.1 as f32 / scale),
            scale,
            dark,
            wake,
            live_wake,
            overlay_defaults,
            true,
            initial_in_canvas,
            initial_overlays,
        );
        in_canvas.manager.set_wall_start(now);
        in_canvas.set_cpu_render_tier(draw.cpu_render_tier());
        app.rt_mut().set_gpu_resources_hosted(true);
        self.islands.primary_window_key = Some(window_key.clone());
        let window_handle = crate::WindowHandle::new(&window_key);
        let _memory = super::memory::Registration::register(
            Some(self.shared.id()),
            None,
            std::rc::Rc::downgrade(&self.running),
        );
        let mut run = Running {
            draw,
            app,
            shared: self.shared.clone(),
            proxy: self.proxy.clone(),
            resize_redraw: self.resize_redraw.clone(),
            input,
            web_images: Default::default(),
            native_views,
            clipboard,
            frame_capture,
            in_canvas,
            clock: crate::frame::clock::FrameClock::new(now),
            frame_cap: rune_present::pacing::frame_cap::FrameCap::new(
                ambient_period,
                unfocused_period,
                doc_focused,
            ),
            rest: crate::window::Rest::default(),
            rest_after,
            idle_surface_after, whole_frames,
            idle_surface_config: Default::default(),
            idle_surface: Default::default(),
            suspended: initial_suspended,
            frame_touch: web_math::present::WebFrameTouch::Full,
            raf_wake: web_math::raf_wake::initial_web_raf_state(self.occluded, !doc_visible),
            embedded: self.embedded,
            document,
            presented: false,
            cpu_blocked_on_gpu: false,
            last_presented: None,
            window_key: window_key.clone(),
            window_handle,
            owns_gpu_device,
            shares_gpu_device,
            gpu_device_lost: false,
            band: None,
            size: physical,
            on_ready,
            first_ready: web_math::ready::WebFirstReady::default(),
            ready_alive: std::rc::Rc::new(std::cell::Cell::new(true)),
            initial_covered_polled: false,
            frame_reports,
            observability,
            late_fonts,
            fonts: page_fonts,
            cursor,
            lifecycle,
            quit_consent: Default::default(),
            doc_scope: Default::default(),
            _network,
            #[cfg(debug_assertions)]
            _dev_state,
            _font_watch,
            _location_watch,
            _service_worker_watch,
            panic_target: target_ref,
            _gpu_panic_cleanup: None,
            _menus: menus,
            shortcuts,
            prewarm_shaders,
            _memory,
        };
        run.sync_gpu_panic_state();
        if run.pinch_zoom_eligible() && run.input.pinch_scale > 1.0 {
            let _ = run.sync_surface_scale(&window);
        }
        let is_quitting = self.shared.quitting.load(std::sync::atomic::Ordering::Acquire);
        let should_end = if terminal_init_error.is_some() || is_quitting {
            run.disarm_first_ready();
            false
        } else {
            run.init_first_ready(now, start_covered, &window)
        };
        *self.running.borrow_mut() = Some(run);
        if !queued_shared.is_empty() {
            for island in queued_shared {
                if let Err(err) = self.islands.enqueue(island) {
                    error(&err, None, true, false);
                }
            }
            self.proxy.send_event(Wake::Islands).ok();
        }
        crate::marks::mark("web.started");
        if let Some(why) = early_gpu_fallback {
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Surface,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::SurfaceCpuFallback,
                Some(window_key.as_str()),
                format!("the page draws on the CPU ({why})"),
            );
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, &why);
        }
        if let Some(reason) = terminal_init_error {
            self.enter_terminal_gpu_loss(reason.clone());
            let _ = self.notify_gpu_fallback(crate::GpuFallbackStage::Init, &reason);
        } else if should_end || is_quitting {
            self.retire_primary_or_end(event_loop);
        } else {
            match web_math::web_startup_wake(start_covered, initial_suspended) {
                web_math::WebStartupWake::RequestRedraw => self.request_primary_redraw(),
                web_math::WebStartupWake::ResetCachedSize => {
                    if let Some(window) = &self.window {
                        window.reset_cached_size();
                    }
                }
                web_math::WebStartupWake::WaitForReveal => {}
            }
        }
    }
}
