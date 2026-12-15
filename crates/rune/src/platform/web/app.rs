//! Non-generic boundary between the web host (`Browser`, `Running`) and the typed `App<S>`,
//! `Runtime<S>`, `Shared<S>` and `Compositor<S>`.

use std::sync::Arc;

use wasm_bindgen::{JsCast, JsValue};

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
    pub(super) window_key: String,
    pub(super) canvas_id: Option<String>,
    pub(super) embedded: bool,
    pub(super) document: bool,
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) srgb_blend: bool,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) confirm_leave: bool,
    pub(super) ambient_period: Option<std::time::Duration>,
    pub(super) unfocused_period: Option<std::time::Duration>,
    pub(super) rest_after: std::time::Duration,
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
    pub(super) compositor_features: rune_gpu::Features,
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
    pub(super) fn check<S: 'static>(app: &mut App<S>) -> Result<(), String> {
        super::web_math::islands::check_pending_web_app(app)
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

    fn drain_updates(&mut self) -> bool { self.drain_updates_checked().0 }
    fn drain_updates_checked(&mut self) -> (bool, bool);
    fn drain_island_updates_checked(&mut self, island_id: u64, is_alive: &dyn Fn() -> bool) -> (bool, bool) {
        let _ = (island_id, is_alive);
        (false, false)
    }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool;
    fn has_compositor(&self) -> bool;
    fn compositor_supports_cpu(&self) -> bool { false }
    fn compositor_features(&self) -> rune_gpu::Features;
    fn compositor_animating(&self) -> bool;
    fn compositor_draws_own(&self) -> bool;
    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool;
    fn render_cpu_compositor(
        &mut self,
        _args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        crate::frame::compositor::CpuCompositorOutcome {
            painted: Err(crate::render::cpu_boot::NeedsGpu::Effect),
            animating: false,
        }
    }
    fn release_compositor_gpu(&mut self);
    fn inspect_frame(&mut self);
    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>);
    fn state_group(&self) -> Option<u64> { None }
    fn sync_shared_state(&mut self) -> bool { false }
    fn install_state_notify(&mut self, _notify: Box<dyn Fn(u64)>) {}
    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> { Vec::new() }
    fn has_quit_request(&self) -> bool { false }
    fn run_on_quit_request(&mut self, _reason: crate::QuitReason) -> Option<crate::QuitResponse> { None }
    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason);
    fn run_on_rest(&mut self) -> bool { false }
    fn run_on_active_trim(&mut self) -> bool { false }
    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>>;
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

    pub(super) fn covered_wake(&mut self) -> bool {
        self.driver(|rt, app| rt.covered_wake(app))
    }

    pub(super) fn poll_hidden(&mut self) -> bool {
        self.driver(|rt, app| rt.poll_hidden(app))
    }

    pub(super) fn resting_wake(&mut self) -> Option<bool> {
        self.driver(|rt, app| rt.resting_wake(app))
    }

    pub(super) fn apply_app_wake(
        &mut self,
        input: super::web_math::raf_wake::WebAppWakeInput,
        poll_scope: impl FnOnce(&mut dyn FnMut() -> Option<bool>) -> Option<bool>,
    ) -> super::web_math::raf_wake::WebAppWakeOutcome {
        self.driver(|rt, app| super::web_math::raf_wake::apply_web_app_wake_with(rt, app, input, poll_scope))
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

    pub(super) fn deliver_gpu_resource_reads(
        &mut self,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool {
        self.driver(|rt, app| rt.deliver_gpu_resource_reads(app, usage))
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

    pub(super) fn sync_modifiers(&mut self, mods: &mut rune_window::keyboard::ModifiersState, next: rune_window::keyboard::ModifiersState) -> bool {
        self.driver(|rt, app| crate::input::host_events::sync_modifiers(rt, app, mods, next))
    }

    pub(super) fn keyboard(
        &mut self,
        event: &rune_window::event::KeyEvent,
        mods: rune_window::keyboard::ModifiersState,
    ) -> bool {
        self.driver(|rt, app| crate::input::host_events::keyboard(rt, app, event, mods, None, false))
    }

    pub(super) fn touch_at_with(
        &mut self,
        touch: &rune_window::event::Touch,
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

    pub(super) fn touch_handle_grab(&mut self, handle: crate::TouchSelectionHandle, x: f32, y: f32) -> bool {
        self.rt_mut().touch_handle_grab(handle, x, y)
    }

    pub(super) fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool {
        self.driver(|rt, app| rt.touch_handle_drag(app, x, y))
    }

    pub(super) fn touch_handle_release(&mut self) {
        self.rt_mut().touch_handle_release();
    }

    pub(super) fn open_selection_text_menu_at(&mut self, anchor: (f32, f32)) -> bool {
        self.driver(|rt, app| rt.open_selection_text_menu_at(app, anchor))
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

    pub(super) fn web_tab_enter(&mut self, backward: bool) -> bool {
        self.driver(|rt, app| rt.web_tab_enter(app, backward))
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
    on_quit_request: Option<crate::app::QuitRequestHook<S>>,
    on_quit: Option<fn(&mut S, &mut crate::Tx)>,
    on_rest: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    on_active_trim: Option<fn(&mut S, &mut crate::Tx) -> bool>,
    unsupported_islands_reason: &'static str,
    #[cfg(debug_assertions)]
    dev_state: Option<crate::app::DevState<S>>,
}

impl<S: 'static> TypedWebApp<S> {
    pub(super) fn build_start(
        mut app: App<S>,
        window_key: Option<String>,
        automation: bool,
        keep_awake: bool,
        inhibit_shortcuts: bool,
        #[cfg(debug_assertions)] restore_key: Option<String>,
    ) -> StartFn {
        let use_shared = super::web_math::islands::app_uses_shared_islands(&app);
        let unsupported_islands_reason = super::web_math::islands::unsupported_islands_reason(&app);
        let initial_shared = std::mem::take(&mut app.web_islands);
        let prewarm_shaders = std::mem::take(&mut app.prewarm_shaders);
        let families = app.spec.families;
        let srgb_blend = app.runtime.srgb_blend;
        let cpu_first = app.cpu_first;
        let test_id_attribute = app.runtime.test_id_attribute.clone();
        let on_quit_request = app.on_quit_request;
        let on_quit = app.on_quit;
        let on_rest = app.on_rest;
        let on_active_trim = app.on_active_trim;
        let redraw_key = app.redraw_key.take();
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
            rt.core_mut().host.inhibit_shortcuts = inhibit_shortcuts;
            rt.core_mut().host.web_automation = automation;
            let mut menus = crate::native_menu::MenuGuard::attach(&shared, false);
            menus.sync_app_menu_title(rt.core_mut());
            let shortcuts = crate::shortcuts::Guard::attach(&shared, wake, false, false);
            let mut boxed: Box<dyn WebApp> = if use_shared {
                let shared_core = shared.core.clone();
                let defaults = super::web_math::islands::SharedIslandDefaults {
                    fonts: spec_fonts,
                    families,
                    srgb_blend,
                    test_id_attribute,
                    web_automation: automation,
                    keep_awake,
                    inhibit_shortcuts,
                    cpu_first,
                };
                let shared_rt = super::web_math::islands::SharedIslandRuntime::from_primary(
                    rt,
                    shared,
                    defaults,
                    #[cfg(debug_assertions)]
                    dev_state,
                )
                .with_on_quit_request(on_quit_request)
                .with_on_quit(on_quit)
                .with_on_rest(on_rest)
                .with_on_active_trim(on_active_trim)
                .with_redraw_key(redraw_key);
                Box::new(SharedWebApp {
                    rt: shared_rt,
                    shared_core,
                    initial_shared,
                    on_frame_drawn,
                })
            } else {
                Box::new(TypedWebApp {
                    rt,
                    shared,
                    compositor,
                    on_frame_drawn,
                    on_quit_request,
                    on_quit,
                    on_rest,
                    on_active_trim,
                    unsupported_islands_reason,
                    #[cfg(debug_assertions)]
                    dev_state,
                })
            };
            // Drain updates queued before launch (matching native `Host::resume::drain_startup`)
            // so initial state `S` and `Tx::wake_after` / `Tx::wake_at` deadlines land before
            // Frame 0 commits for both primary web apps and web islands.
            {
                let _no_island = super::panic_hook::enter_no_island();
                let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Update);
                super::super::web_math::drain_web_startup_updates(
                    &shortcuts,
                    &mut *boxed,
                    |app| app.drain_updates(),
                    |app| app.rt_mut().schedule_pending_wakes(),
                );
            }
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
        PendingApp::check(&mut app)?;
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
        let window_key = app.primary_window_key().to_owned();
        let canvas_id = app.canvas_id.take();
        let fit_height = app.fit_content_height;
        let transparent = app.window_options.transparent;
        let click_through_empty = app.click_through_empty;
        let preserve_host_focus = app.preserve_host_focus;
        let srgb_blend = app.runtime.srgb_blend;
        let keep_awake = app.keep_awake;
        let inhibit_shortcuts = app.inhibit_shortcuts;
        let confirm_leave = app.confirm_leave;
        let ambient_period = app.ambient_period;
        let unfocused_period = app.unfocused_period;
        let rest_after = app.window_options.rest_after_override().unwrap_or(app.rest_after);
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
        let compositor_features = app.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features());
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
            Some(window_key.clone()),
            automation,
            keep_awake,
            inhibit_shortcuts,
            #[cfg(debug_assertions)]
            restore_key,
        );
        Ok(PendingApp {
            title,
            size,
            window_key,
            canvas_id,
            embedded,
            document,
            fit_height,
            transparent,
            click_through_empty,
            preserve_host_focus,
            srgb_blend,
            keep_awake,
            inhibit_shortcuts,
            confirm_leave,
            ambient_period,
            unfocused_period,
            rest_after,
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
        self.rt.with_scoped_driver(|core, driver| f(core, driver));
    }

    fn drain_updates_checked(&mut self) -> (bool, bool) {
        super::super::web_math::drain_runtime_updates_checked(&mut self.rt, &self.shared)
    }

    fn drain_island_updates_checked(&mut self, island_id: u64, is_alive: &dyn Fn() -> bool) -> (bool, bool) {
        super::web_math::islands::drain_runtime_island_updates_checked(&mut self.rt, &self.shared, island_id, is_alive)
    }

    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool {
        self.rt.with_scoped_driver(|core, driver| {
            if !driver.has_on_panic() {
                return false;
            }
            core.invoke_on_panic(driver, report);
            true
        })
    }

    fn has_compositor(&self) -> bool { self.compositor.is_some() }

    fn compositor_supports_cpu(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.supports_cpu())
    }

    fn compositor_features(&self) -> rune_gpu::Features {
        self.compositor.as_ref().map_or(rune_gpu::Features::empty(), |c| c.features())
    }

    fn compositor_animating(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.animating()) || self.rt.frame.compositor_redraw_requested()
    }

    fn compositor_draws_own(&self) -> bool {
        self.compositor.as_ref().is_some_and(|c| c.draws_own())
    }

    fn render_compositor(&mut self, args: CompositorFrame<'_>) -> bool {
        let compositor = self.compositor.as_deref_mut();
        self.rt.in_turn_scope(|rt| crate::frame::compositor::render(compositor, rt, args))
    }

    fn render_cpu_compositor(
        &mut self,
        args: crate::frame::compositor::CpuCompositorArgs<'_>,
    ) -> crate::frame::compositor::CpuCompositorOutcome {
        let compositor = self.compositor.as_deref_mut();
        self.rt
            .in_turn_scope(|rt| crate::frame::compositor::render_cpu(compositor, rt, args))
    }

    fn release_compositor_gpu(&mut self) {
        if let Some(c) = self.compositor.as_mut() {
            c.release_gpu();
        }
    }

    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.in_turn_scope(|rt| hook(rt));
        }
    }

    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>) {
        clipboard.paste_event(&mut self.rt, content, image.map(pasted_image_fn));
    }

    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> {
        super::web_math::islands::reject_queued_web_islands(
            &self.shared,
            self.unsupported_islands_reason,
            |canvas_id, msg| {
                let target_canvas = web_sys::window()
                    .and_then(|w| w.document())
                    .and_then(|d| d.get_element_by_id(canvas_id))
                    .and_then(|el| el.dyn_into::<web_sys::HtmlCanvasElement>().ok());
                super::error(msg, target_canvas.as_ref(), true, false);
            },
        );
        Vec::new()
    }

    fn has_quit_request(&self) -> bool { self.on_quit_request.is_some() }

    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> {
        let hook = self.on_quit_request?;
        let mut resp = crate::QuitResponse::Quit;
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Request(reason), || {
            self.rt.update(|s, tx| { resp = hook.call(s, reason, tx); });
        });
        Some(resp)
    }

    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) {
        let Some(f) = self.on_quit else { return };
        crate::quit::with_scoped_quit(crate::quit::ScopedQuit::Quitting(reason), || {
            self.rt.update(f);
        });
    }

    fn run_on_rest(&mut self) -> bool {
        let Some(f) = self.on_rest else { return false };
        self.rt.update_if(f)
    }

    fn run_on_active_trim(&mut self) -> bool {
        let Some(f) = self.on_active_trim else { return false };
        self.rt.update_if(f)
    }

    #[cfg(debug_assertions)]
    fn save_dev_state(&mut self) -> Option<Vec<u8>> {
        let ds = self.dev_state.as_ref()?;
        self.rt.in_turn_scope(|rt| Some(ds.save(&rt.state)))
    }
}

/// Web host adapter for apps and sibling islands that share one state `S` via
/// [`super::web_math::islands::SharedIslandRuntime`].
pub(super) struct SharedWebApp<S: 'static> {
    pub(super) rt: super::web_math::islands::SharedIslandRuntime<S>,
    pub(super) shared_core: Arc<SharedCore>,
    pub(super) initial_shared: Vec<(crate::WebIsland<S>, crate::IslandHandle)>,
    pub(super) on_frame_drawn: Option<crate::frame::encoded::OnFrameDrawn<S>>,
}

impl<S: 'static> WebApp for SharedWebApp<S> {
    fn rt(&self) -> &RuntimeCore { self.rt.rt() }
    fn rt_mut(&mut self) -> &mut RuntimeCore { self.rt.rt_mut() }
    fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        self.rt.with_driver(f);
    }
    fn drain_updates_checked(&mut self) -> (bool, bool) { self.rt.drain_updates_checked() }
    fn drain_island_updates_checked(&mut self, island_id: u64, is_alive: &dyn Fn() -> bool) -> (bool, bool) {
        self.rt.drain_island_updates_checked(island_id, is_alive)
    }
    fn try_invoke_on_panic(&mut self, report: &crate::PanicReport) -> bool { self.rt.try_invoke_on_panic(report) }
    fn has_compositor(&self) -> bool { false }
    fn compositor_features(&self) -> rune_gpu::Features { rune_gpu::Features::empty() }
    fn compositor_animating(&self) -> bool { false }
    fn compositor_draws_own(&self) -> bool { false }
    fn render_compositor(&mut self, _args: CompositorFrame<'_>) -> bool { false }
    fn release_compositor_gpu(&mut self) {}
    fn inspect_frame(&mut self) {
        if let Some(hook) = self.on_frame_drawn.as_mut() {
            self.rt.with_runtime_temporarily(|rt| hook(rt));
        }
    }
    fn paste_event(&mut self, clipboard: &crate::clipboard::Client, content: crate::ClipboardContent, image: Option<&JsValue>) {
        clipboard.paste_event_core(self.rt.rt_mut(), content, image.map(pasted_image_fn));
    }
    fn has_quit_request(&self) -> bool { self.rt.has_quit_request() }
    fn run_on_quit_request(&mut self, reason: crate::QuitReason) -> Option<crate::QuitResponse> { self.rt.run_on_quit_request(reason) }
    fn run_on_quit_with_reason(&mut self, reason: crate::QuitReason) { self.rt.run_on_quit_with_reason(reason); }
    fn run_on_rest(&mut self) -> bool { self.rt.run_on_rest() }
    fn run_on_active_trim(&mut self) -> bool { self.rt.run_on_active_trim() }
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
    fn save_dev_state(&mut self) -> Option<Vec<u8>> { self.rt.save_dev_state() }
}
