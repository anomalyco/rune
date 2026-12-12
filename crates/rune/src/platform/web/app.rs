//! Non-generic boundary between the web host (`Browser`, `Running`) and the typed `App<S>`,
//! `Runtime<S>`, `Shared<S>` and `Compositor<S>`.

use std::sync::Arc;

use wasm_bindgen::JsValue;

use crate::app::{OnWindow, Shared, SharedCore};
use crate::compose::Compositor;
use crate::frame::clock::FrameClock;
use crate::runtime::{AppDriver, Runtime, RuntimeCore};
use crate::time::Instant;
use crate::{App, Env, Waker};

/// Non-generic arguments passed to [`WebApp::render_compositor`], which constructs
/// [`crate::compose::Frame<'_, S>`] in place through [`crate::frame::compositor::render`].
pub(super) type CompositorFrame<'a> = crate::frame::compositor::CompositorArgs<'a>;

/// What [`PendingApp::start`] produces once fonts (and any initial GPU) are ready.
pub(super) struct StartedWebApp {
    pub(super) app: Box<dyn WebApp>,
    pub(super) menus: crate::native_menu::MenuGuard,
    pub(super) shortcuts: crate::shortcuts::Guard,
    pub(super) fonts: &'static [&'static [u8]],
    pub(super) observability: crate::frame::stage::HostObservability,
    pub(super) prewarm_shaders: Vec<crate::ShaderSpec>,
}

pub(super) type StartFn = Box<dyn FnOnce(Vec<Vec<u8>>, (f32, f32), Env, Waker, Waker) -> StartedWebApp>;

/// Everything `Browser` holds of an `App<S>` before `start_app` constructs its `Runtime<S>`.
pub(super) struct PendingApp {
    pub(super) title: &'static str,
    pub(super) size: (f32, f32),
    pub(super) canvas_id: Option<String>,
    pub(super) embedded: bool,
    pub(super) document: bool,
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) srgb_blend: bool,
    pub(super) whole_frames: bool,
    pub(super) keep_awake: bool,
    pub(super) confirm_leave: bool,
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) font_urls: Vec<String>,
    pub(super) late_font_urls: Vec<String>,
    pub(super) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(super) on_ready: Option<OnWindow>,
    /// `App::on_frame_encoded`, told about each frame the page draws.
    pub(super) on_frame_encoded: Option<crate::frame::encoded::OnFrameEncoded>,
    pub(super) same_tab_router: Option<Box<dyn Fn(&str) -> bool>>,
    pub(super) on_gpu_fallback: Option<crate::app::OnGpuFallback>,
    pub(super) gpu: Option<crate::render::Gpu>,
    pub(super) compositor_features: wgpu::Features,
    pub(super) shared: Arc<SharedCore>,
    pub(super) initial_windows: Vec<super::islands::PendingIsland>,
    pub(super) initial_in_canvas: Vec<crate::AnyWindowSpec>,
    pub(super) initial_overlays: Vec<super::web_math::in_canvas::PendingWebOverlay>,
    pub(super) overlay_defaults: super::web_math::in_canvas::WebOverlayDefaults,
    #[cfg(debug_assertions)]
    pub(super) dev_state_key: Option<String>,
    start: StartFn,
}

impl PendingApp {
    pub(super) fn check(
        unsupported_window_mode: bool,
        shared_islands_unsupported: bool,
    ) -> Result<(), String> {
        if unsupported_window_mode {
            return Err("web does not support windowless apps or native window hooks".into());
        }
        if shared_islands_unsupported {
            return Err("web shared-state islands do not support custom compositors, on_frame_drawn, or playground".into());
        }
        Ok(())
    }

    pub(super) fn start(self, fonts: Vec<Vec<u8>>, viewport: (f32, f32), env: Env, wake: Waker, live_wake: Waker) -> StartedWebApp {
        (self.start)(fonts, viewport, env, wake, live_wake)
    }
}

/// Resolves opt-in web automation mode from `globalThis.RUNE_AUTOMATION` (when defined)
/// or `default` (`App::web_automation`).
pub(super) fn resolve_web_automation(default: bool) -> bool {
    let Ok(val) = js_sys::Reflect::get(&js_sys::global(), &"RUNE_AUTOMATION".into()) else {
        return default;
    };
    if val.is_undefined() {
        return default;
    }
    if let Some(s) = val.as_string() {
        let trimmed = s.trim();
        !(trimmed.is_empty()
            || trimmed == "0"
            || trimmed.eq_ignore_ascii_case("false")
            || trimmed.eq_ignore_ascii_case("off"))
    } else {
        val.is_truthy()
    }
}

fn with_fonts(mut fonts: &'static [&'static [u8]], extra: Vec<Vec<u8>>) -> &'static [&'static [u8]] {
    for bytes in extra {
        fonts = crate::app::with_font(fonts, bytes);
    }
    fonts
}

/// Everything the non-generic web host needs of its typed app state `S`.
pub(super) trait WebApp {
    fn rt(&self) -> &RuntimeCore;
    fn rt_mut(&mut self) -> &mut RuntimeCore;
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver));

    fn drain_updates(&mut self) -> bool;
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_features(&self) -> wgpu::Features;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool;
    fn release_compositor_gpu(&mut self);
    fn inspect_frame(&mut self);
    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>);
    fn run_on_rest(&mut self) -> bool;
    fn run_on_active_trim(&mut self) -> bool;
    fn state_group(&self) -> Option<u64> { None }
    fn sync_shared_state(&mut self) -> bool { false }
    fn install_state_notify(&mut self, _notify: Box<dyn Fn(u64)>) {}
    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> { Vec::new() }
    fn run_on_quit(&mut self);
    #[cfg(debug_assertions)]
    fn save_dev_state(&self) -> Option<Vec<u8>>;
}

impl dyn WebApp + '_ {
    fn driver<R>(&mut self, f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R) -> R {
        let mut f = Some(f);
        let mut out = None;
        self.with_driver(&mut |core, app| {
            out = Some(f.take().unwrap()(core, app));
        });
        out.unwrap()
    }

    pub(super) fn frame(&mut self, dt: f64) -> bool {
        self.driver(|rt, app| rt.frame(app, dt))
    }

    pub(super) fn covered_wake(&mut self) {
        self.driver(|rt, app| { rt.covered_wake(app); });
    }

    pub(super) fn poll_hidden(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden(app))
    }

    pub(super) fn clock_advance(&mut self, clock: &mut FrameClock, at: Instant, compositing: bool) -> (bool, f64) {
        self.driver(|rt, app| clock.advance_core(rt, app, at, compositing))
    }

    pub(super) fn content_height(&mut self) -> f32 {
        self.driver(|rt, app| rt.content_height(app))
    }

    pub(super) fn copy_text(&mut self) -> Option<String> {
        self.driver(|rt, app| rt.copy_text(app))
    }

    pub(super) fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        self.driver(|rt, app| rt.cancel_frame_captures(app, error));
    }

    pub(super) fn cancel_after_presented(&mut self) {
        self.driver(|rt, app| rt.cancel_after_presented(app));
    }

    pub(super) fn apply_init(
        &mut self,
        shared: &SharedCore,
        event: &serde_json::Value,
        viewport_changed: bool,
        pointer_changed: bool,
    ) -> super::web_math::platform_events::InitOutcome {
        self.driver(|rt, app| {
            super::web_math::platform_events::apply_init(rt, app, shared, event, viewport_changed, pointer_changed)
        })
    }

    pub(super) fn set_window_focus(&mut self, focused: bool) {
        self.driver(|rt, app| { let _ = rt.window_focus(app, focused); });
    }

    pub(super) fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        self.driver(|rt, app| rt.set_network_status(app, status))
    }

    pub(super) fn apply_focus(
        &mut self,
        event: &serde_json::Value,
    ) -> super::web_math::platform_events::FocusChange {
        self.driver(|rt, app| super::web_math::platform_events::apply_focus(rt, app, event))
    }

    pub(super) fn apply_native_view_focus_events(
        &mut self,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool {
        self.driver(|rt, app| rt.apply_native_view_focus_events(app, events))
    }

    pub(super) fn apply_visibility(
        &mut self,
        shared: &SharedCore,
        event: &serde_json::Value,
    ) -> super::web_math::platform_events::VisibilityAction {
        self.driver(|rt, app| super::web_math::platform_events::apply_visibility(rt, app, shared, event))
    }

    pub(super) fn apply_url_change(&mut self, url: &str) -> bool {
        self.driver(|rt, app| rt.notify_url_change(app, url))
    }

    pub(super) fn apply_clock_change(&mut self, event: &serde_json::Value) -> bool {
        self.driver(|rt, app| super::web_math::platform_events::apply_clock_change(rt, app, event))
    }

    pub(super) fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), crate::PopupMenuError> {
        self.driver(|rt, app| rt.resolve_popup(app, picked))
    }

    pub(super) fn pointer_move(&mut self, x: f32, y: f32) {
        self.driver(|rt, app| rt.pointer_move(app, x, y));
    }

    pub(super) fn map_window_point(&mut self, x: f32, y: f32) -> Option<(f32, f32)> {
        self.driver(|rt, app| rt.map_window_point(app, x, y))
    }

    pub(super) fn observe_pointer(&mut self, x: f32, y: f32) -> bool {
        self.driver(|rt, app| rt.observe_pointer(app, x, y))
    }

    pub(super) fn observe_physical_pointer(&mut self, x: f64, y: f64) -> bool {
        self.driver(|rt, app| rt.observe_physical_pointer(app, x, y))
    }

    pub(super) fn has_pointer_map(&mut self) -> bool {
        self.driver(|_, app| app.has_pointer_map())
    }

    pub(super) fn release_off_plane(&mut self, button: crate::PointerButton) -> bool {
        self.driver(|rt, app| rt.release_off_plane(app, button))
    }

    pub(super) fn mouse_button(
        &mut self,
        input: crate::input::host_events::MouseButtonInput,
        control_click: &mut bool,
    ) -> crate::input::host_events::ButtonAction {
        self.driver(|rt, app| crate::input::host_events::mouse_button_core(rt, app, input, control_click))
    }

    pub(super) fn sync_modifiers(&mut self, mods: &mut winit::keyboard::ModifiersState, next: winit::keyboard::ModifiersState) -> bool {
        self.driver(|rt, app| crate::input::host_events::sync_modifiers(rt, app, mods, next))
    }

    pub(super) fn keyboard(
        &mut self,
        event: &winit::event::KeyEvent,
        mods: winit::keyboard::ModifiersState,
    ) -> bool {
        self.driver(|rt, app| crate::input::host_events::keyboard(rt, app, event, mods, None, false))
    }

    pub(super) fn touch_at_with(
        &mut self,
        touch: &winit::event::Touch,
        time: f64,
        telemetry: Option<crate::el::PointerTelemetry>,
    ) {
        self.driver(|rt, app| {
            let prev = rt.replace_pointer_telemetry(telemetry);
            crate::window::touch_core_at(rt, app, touch, time);
            let _ = rt.replace_pointer_telemetry(prev);
        });
    }

    pub(super) fn confirm_touch_hold(&mut self, attempt: crate::machine::Attempt) -> bool {
        self.driver(|rt, app| rt.confirm_touch_hold(app, attempt))
    }

    pub(super) fn host_touch_hold(&mut self, id: u64) -> bool {
        self.driver(|rt, app| rt.host_touch_hold(app, id))
    }

    pub(super) fn web_focus_field(&mut self) -> bool {
        self.driver(|rt, app| rt.web_focus_field(app))
    }

    pub(super) fn web_edit_context(&mut self, mirror: &mut crate::runtime::web_runtime::Mirror) -> Option<bool> {
        self.driver(|rt, app| rt.web_edit_context(app, mirror))
    }

    pub(super) fn web_key(&mut self, event: &serde_json::Value) -> bool {
        self.driver(|rt, app| rt.web_key(app, event))
    }

    pub(super) fn web_ime(&mut self, event: &serde_json::Value) -> bool {
        self.driver(|rt, app| rt.web_ime(app, event))
    }

    pub(super) fn web_edit(&mut self, event: &serde_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) {
        self.driver(|rt, app| rt.web_edit(app, event, mirror));
    }

    pub(super) fn web_secure_replace(&mut self, key: &str, text: String) {
        self.driver(|rt, app| rt.web_secure_replace(app, key, text));
    }

    pub(super) fn web_autofill(&mut self, key: &str, text: String, secure: bool) {
        self.driver(|rt, app| rt.web_autofill(app, key, text, secure));
    }
}

fn pasted_image_fn(handle: &JsValue) -> impl FnOnce() -> js_sys::Promise + '_ {
    move || super::input::pasted_image_promise(handle)
}

/// The only per-state-type structure owned by a running web host.
pub(super) struct TypedWebApp<S: 'static> {
    rt: Runtime<S>,
    shared: Arc<Shared<S>>,
    compositor: Option<Box<dyn Compositor<S>>>,
    on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
    on_quit: Option<fn(&mut S, &mut crate::Tx)>,
    on_rest: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    on_active_trim: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    #[cfg(debug_assertions)]
    dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> TypedWebApp<S> {
    pub(super) fn build_start(
        mut app: App<S>,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> StartFn {
        let use_shared = app.compositor.is_none() && app.on_frame_drawn.is_none() && app.playground.is_none();
        let initial_shared = std::mem::take(&mut app.web_islands);
        let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
        let families = app.spec.families;
        let srgb_blend = app.runtime.srgb_blend;
        let whole_frames = app.whole_frames;
        let test_id_attribute = app.runtime.test_id_attribute.clone();
        let on_quit = app.on_quit;
        let on_rest = app.on_rest;
        let on_active_trim = app.on_active_trim;
        Box::new(move |fonts, viewport, env, wake, live_wake| {
            app.spec.fonts = with_fonts(app.spec.fonts, fonts);
            let observability = crate::frame::stage::new_host_observability(app.observability.take(), window_key.as_deref());
            #[cfg(debug_assertions)]
            let restored = restore_key.as_deref().and_then(super::dev_state::take_stored);
            #[cfg(debug_assertions)]
            let ((mut rt, shared, compositor, on_frame_drawn, spec_fonts), dev_state) = {
                let _startup = observability.scope_stages(None);
                super::super::web_math::start_web_runtime_with_dev_state(
                    app, viewport, env, wake.clone(), live_wake, restored,
                )
            };
            #[cfg(not(debug_assertions))]
            let (mut rt, shared, compositor, on_frame_drawn, spec_fonts) = {
                let _startup = observability.scope_stages(None);
                super::super::web_math::start_web_runtime(app, viewport, env, wake.clone(), live_wake)
            };
            rt.core_mut().set_window_key(window_key.as_deref());
            rt.core_mut().set_subtree_capture_hosted(true);
            rt.core_mut().host.keep_awake = keep_awake;
            rt.core_mut().host.web_automation = automation;
            let menus = crate::native_menu::MenuGuard::attach(&shared, false);
            let shortcuts = crate::shortcuts::Guard::attach(&shared, wake, false, false);
            let boxed: Box<dyn WebApp> = if use_shared {
                let shared_core = shared.core.clone();
                let defaults = super::web_math::islands::SharedIslandDefaults {
                    fonts: spec_fonts,
                    families,
                    srgb_blend,
                    test_id_attribute,
                    web_automation: automation,
                    keep_awake,
                    whole_frames,
                };
                let shared_rt = super::web_math::islands::SharedIslandRuntime::from_primary(
                    rt,
                    shared,
                    defaults,
                    #[cfg(debug_assertions)]
                    dev_state,
                )
                .with_on_quit(on_quit)
                .with_on_rest(on_rest)
                .with_on_active_trim(on_active_trim);
                Box::new(SharedWebApp {
                    rt: shared_rt,
                    shared_core,
                    initial_shared,
                })
            } else {
                Box::new(TypedWebApp {
                    rt,
                    shared,
                    compositor,
                    on_frame_drawn,
                    on_quit,
                    on_rest,
                    on_active_trim,
                    #[cfg(debug_assertions)]
                    dev_state,
                })
            };
            StartedWebApp {
                app: boxed,
                menus,
                shortcuts,
                fonts: spec_fonts,
                observability,
                prewarm_shaders,
            }
        })
    }

    pub(super) fn pending(mut app: App<S>) -> Result<PendingApp, String> {
        let shared_islands_unsupported = !app.web_islands.is_empty()
            && (app.compositor.is_some() || app.on_frame_drawn.is_some() || app.playground.is_some());
        PendingApp::check(
            !app.open || app.on_window.is_some() || app.on_window_released.is_some(),
            shared_islands_unsupported,
        )?;
        let overlay_defaults = app.web_overlay_defaults();
        let initial_overlays = std::mem::take(&mut app.web_overlays);
        let raw_windows = std::mem::take(&mut app.windows);
        let mut initial_windows = Vec::new();
        let mut initial_in_canvas = Vec::new();
        for window in raw_windows {
            if window.has_canvas_id() {
                initial_windows.push(window.into_web_island()?);
            } else {
                initial_in_canvas.push(window);
            }
        }
        let document = app.web_document;
        let automation = resolve_web_automation(app.web_automation);
        let embedded = app.web_inline() && !document;
        let title = app.spec.title;
        let size = app.spec.size;
        let canvas_id = app.canvas_id.take();
        let fit_height = app.fit_content_height;
        let transparent = app.window_options.transparent;
        let click_through_empty = app.click_through_empty;
        let preserve_host_focus = app.preserve_host_focus;
        let srgb_blend = app.runtime.srgb_blend;
        let whole_frames = app.whole_frames;
        let keep_awake = app.keep_awake;
        let confirm_leave = app.confirm_leave;
        let cpu_first = app.cpu_first;
        let gpu_loss_policy = app.gpu_loss_policy;
        let font_urls = std::mem::take(&mut app.font_urls);
        let late_font_urls = std::mem::take(&mut app.late_font_urls);
        let on_demand_fonts = std::mem::take(&mut app.on_demand_fonts);
        let on_ready = app.on_ready.take();
        let on_frame_encoded = app.on_frame_encoded.take();
        let same_tab_router = app.same_tab_router.take();
        let on_gpu_fallback = app.on_gpu_fallback.take();
        let gpu = app.gpu.take();
        let compositor_features = app.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features());
        let shared = app.shared.core.clone();
        #[cfg(debug_assertions)]
        let dev_state_key = app
            .dev_state
            .is_some()
            .then(|| super::dev_state::storage_key(title, canvas_id.as_deref()));
        #[cfg(debug_assertions)]
        let restore_key = dev_state_key.clone();
        let start = Self::build_start(
            app,
            Some("main".into()),
            automation,
            keep_awake,
            #[cfg(debug_assertions)]
            restore_key,
        );
        Ok(PendingApp {
            title,
            size,
            canvas_id,
            embedded,
            document,
            fit_height,
            transparent,
            click_through_empty,
            preserve_host_focus,
            srgb_blend,
            whole_frames,
            keep_awake,
            confirm_leave,
            cpu_first,
            gpu_loss_policy,
            font_urls,
            late_font_urls,
            on_demand_fonts,
            on_ready,
            on_frame_encoded,
            same_tab_router,
            on_gpu_fallback,
            gpu,
            compositor_features,
            shared,
            initial_windows,
            initial_in_canvas,
            initial_overlays,
            overlay_defaults,
            #[cfg(debug_assertions)]
            dev_state_key,
            start,
        })
    }
}

impl<S: 'static> WebApp for TypedWebApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.core() }

    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.core_mut() }

    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        let (core, mut driver) = self.rt.split_mut();
        f(core, &mut driver);
    }

    fn drain_updates(&mut self) -> bool {
        let updates = self.shared.take_updates();
        let had_updates = !updates.is_empty();
        for update in updates {
            self.rt.update_if(update);
        }
        had_updates
    }

    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        let (core, mut driver) = self.rt.split_mut();
        if !driver.has_on_panic() {
            return false;
        }
        core.invoke_on_panic(&mut driver, report);
        true
    }

    fn has_compositor(&self) -> bool { self.compositor.is_some() }

    fn compositor_features(&self) -> wgpu::Features {
        self.compositor.as_ref().map_or(wgpu::Features::empty(), |c| c.features())
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.frame.compositor_redraw_requested()
    }

    fn compositor_draws_own(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.draws_own())
    }

    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool {
        crate::frame::compositor::render(self.compositor.as_deref_mut(), &mut self.rt, args)
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            hook(&self.rt);
        }
    }

    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>) {
        clipboard.paste_event(&mut self.rt, content, image.map(pasted_image_fn));
    }

    fn run_on_rest(&mut self) -> bool {
        let Some(f) = self.on_rest else { return false };
        self.rt.update_if(f)
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        self.rt.update_if(f)
    }

    fn run_on_quit(&mut self) {
        let Some(f) = self.on_quit else { return };
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(crate::QuitReason::User), || {
            self.rt.update(f);
        });
    }

    #[cfg(debug_assertions)]
    fn save_dev_state(&self) -> Option<Vec<u8>> {
        self.dev_state.as_ref().map(|ds| ds.save(&self.rt.state))
    }
}

/// Web host adapter for apps and sibling islands that share one state `S` via
/// [`super::web_math::islands::SharedIslandRuntime`].
pub(super) struct SharedWebApp<S: 'static> {
    pub(super) rt: super::web_math::islands::SharedIslandRuntime<S>,
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) initial_shared: Vec<(crate::WebIsland<S>, crate::IslandHandle)>,
}

impl<S: 'static> WebApp for SharedWebApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.rt() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.rt_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }
    fn drain_updates(&mut self) -> bool { self.rt.drain_updates() }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool { self.rt.try_invoke_on_panic(report) }
    fn has_compositor(&self) -> bool { false }
    fn compositor_features(&self) -> wgpu::Features { wgpu::Features::empty() }
    fn compositor_animating(&self) -> bool { false }
    fn compositor_draws_own(&self) -> bool { false }
    fn render_compositor(&mut self, _args: CompositorFrame<'_>) -> bool { false }
    fn release_compositor_gpu(&mut self) {}
    fn inspect_frame(&mut self) {}
    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>) {
        clipboard.paste_event_core(self.rt.rt_mut(), content, image.map(pasted_image_fn));
    }
    fn run_on_rest(&mut self) -> bool { self.rt.run_on_rest() }
    fn run_on_active_trim(&mut self) -> bool { self.rt.run_on_active_trim() }
    fn run_on_quit(&mut self) { self.rt.run_on_quit(); }
    fn state_group(&self) -> Option<u64> { Some(self.rt.state_group()) }
    fn sync_shared_state(&mut self) -> bool { self.rt.sync_from_shared() }
    fn install_state_notify(&mut self, notify: Box<dyn Fn(u64)>) { self.rt.set_on_mutate(notify); }
    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> {
        let mut queued = std::mem::take(&mut self.initial_shared);
        queued.extend(self.rt.take_queued_islands());
        if queued.is_empty() {
            return Vec::new();
        }
        queued
            .into_iter()
            .map(|(island, handle)| {
                super::islands::pending_from_shared(&self.rt, island, handle, self.shared_core.clone())
            })
            .collect()
    }
    #[cfg(debug_assertions)]
    fn save_dev_state(&self) -> Option<Vec<u8>> { self.rt.save_dev_state() }
}
