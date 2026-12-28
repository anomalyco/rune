//! Non-generic browser-side wrapper over `crate::platform::target_hooks::web::app::WebApp`.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use std::borrow::Cow;
use std::sync::Arc;

use wasm_bindgen::JsValue;

use crate::app::{OnWindow, SharedCore};
use crate::frame::clock::FrameClock;
use crate::platform::target_hooks::web::app::{ErasedWebApp, RawStartFn};
use crate::runtime::{AppDriver, RuntimeCore};
use crate::time::Instant;
use crate::{Env, Waker};

mod shared;
#[allow(unused_imports)]
pub(super) use crate::platform::target_hooks::web::app::{CompositorFrame, StartedWebApp, WebApp};

pub(super) type StartFn =
    Box<dyn FnOnce(Vec<Vec<u8>>, (f32, f32), Env, Waker, Waker) -> StartedWebApp>;

pub(super) fn wrap_start_with_startup_drain(raw: RawStartFn) -> StartFn {
    Box::new(move |fonts, viewport, env, wake, live_wake| {
        let mut started = raw(fonts, viewport, env, wake, live_wake);
        // Drain updates queued before launch (matching native `Host::resume::drain_startup`)
        // so initial state `S` and `Tx::wake_after` / `Tx::wake_at` deadlines land before
        // Frame 0 commits for both primary web apps and web islands.
        {
            let _no_island = super::panic_hook::enter_no_island();
            let _phase = super::panic_hook::enter_phase(crate::PanicPhase::Update);
            super::super::web_math::drain_web_startup_updates(
                &started.shortcuts,
                &mut *started.app,
                |app| app.drain_updates(),
                |app| app.rt_mut().schedule_pending_wakes(),
            );
        }
        started
    })
}

/// Everything `Browser` holds of an `App<S>` before `start_app` constructs its `Runtime<S>`.
pub(super) struct PendingApp {
    pub(super) title: Cow<'static, str>,
    pub(super) size: (f32, f32),
    pub(super) window_key: String,
    pub(super) canvas_id: Option<String>,
    pub(super) primary_registry_key: Option<String>,
    pub(super) canvas: Option<web_sys::HtmlCanvasElement>,
    pub(super) embedded: bool,
    pub(super) document: bool,
    pub(super) fit_height: bool,
    pub(super) transparent: bool,
    pub(super) click_through_empty: bool,
    pub(super) preserve_host_focus: bool,
    pub(super) srgb_blend: bool,
    pub(super) prewarm_effects: crate::PrewarmEffects,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) confirm_leave: bool,
    pub(super) ambient_period: Option<std::time::Duration>,
    pub(super) unfocused_period: Option<std::time::Duration>,
    pub(super) rest_after: std::time::Duration,
    pub(super) web_idle_surface_reconfigure: Option<std::time::Duration>,
    pub(super) whole_frames: bool,
    pub(super) cpu_first: crate::CpuFirst,
    pub(super) gpu_loss_policy: crate::GpuLossPolicy,
    pub(super) font_urls: Vec<String>,
    pub(super) late_font_urls: Vec<String>,
    pub(super) on_demand_fonts: Vec<crate::text::LazyFont>,
    pub(super) css_font_urls: Vec<(String, String, String, String)>,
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
    pub(super) fn from_erased(
        mut app: ErasedWebApp,
        primary_registry_key: Option<String>,
        canvas: Option<web_sys::HtmlCanvasElement>,
    ) -> Result<PendingApp, String> {
        app.check()?;
        let shared_targets = app.pending_shared_island_targets();
        let ErasedWebApp {
            title,
            size,
            primary_window_key: window_key,
            canvas_id,
            web_inline,
            document,
            web_automation,
            fit_height,
            transparent,
            click_through_empty,
            preserve_host_focus,
            srgb_blend,
            prewarm_effects,
            keep_awake,
            inhibit_shortcuts,
            confirm_leave,
            ambient_period,
            unfocused_period,
            rest_after,
            web_idle_surface_reconfigure,
            whole_frames,
            cpu_first,
            gpu_loss_policy,
            font_urls,
            late_font_urls,
            on_demand_fonts,
            css_font_urls,
            on_ready,
            on_frame_encoded,
            same_tab_router,
            on_gpu_fallback,
            gpu,
            compositor_features,
            shared,
            windows: raw_windows,
            web_overlays: initial_overlays,
            overlay_defaults,
            #[cfg(debug_assertions)]
            has_dev_state,
            mut launcher,
            ..
        } = app;
        let mut initial_windows = Vec::new();
        let mut initial_in_canvas = Vec::new();
        for window in raw_windows {
            if window.has_canvas_id() {
                let (cid, wkey, child_app, control) = window.into_web_island()?;
                let is_direct = child_app
                    .canvas_id
                    .as_deref()
                    .is_some_and(crate::app::web_island::is_direct_canvas);
                let reg_key = super::canvas::next_registry_key(&cid, is_direct);
                initial_windows.push(super::islands::pending_from_erased(
                    cid, reg_key, wkey, child_app, control, false,
                )?);
            } else {
                initial_in_canvas.push(window);
            }
        }
        let mut seen_keys: Vec<String> = primary_registry_key.iter().cloned().collect();
        let mut seen_canvases: Vec<web_sys::HtmlCanvasElement> = canvas.iter().cloned().collect();
        for extra in &mut initial_windows {
            if let Err(err) =
                super::canvas::validate_pending_tree(extra, &mut seen_keys, &mut seen_canvases, false)
            {
                launcher.fail_pending_islands(&err);
                return Err(err);
            }
        }
        if let Err(err) = super::canvas::validate_shared_targets(
            &shared_targets,
            &mut seen_keys,
            &mut seen_canvases,
            false,
        ) {
            launcher.fail_pending_islands(&err);
            return Err(err);
        }
        let automation = resolve_web_automation(web_automation);
        let embedded = web_inline && !document;
        #[cfg(debug_assertions)]
        let dev_state_key =
            has_dev_state.then(|| super::dev_state::storage_key(&title, canvas_id.as_deref()));
        #[cfg(debug_assertions)]
        let restore_key = dev_state_key.clone();
        let start = wrap_start_with_startup_drain(launcher.into_start(
            Some(window_key.clone()),
            automation,
            keep_awake,
            inhibit_shortcuts,
            #[cfg(debug_assertions)]
            restore_key,
        ));
        Ok(PendingApp {
            title,
            size,
            window_key,
            canvas_id,
            primary_registry_key,
            canvas,
            embedded,
            document,
            fit_height,
            transparent,
            click_through_empty,
            preserve_host_focus,
            srgb_blend,
            prewarm_effects,
            keep_awake,
            inhibit_shortcuts,
            confirm_leave,
            ambient_period,
            unfocused_period,
            rest_after,
            web_idle_surface_reconfigure,
            whole_frames,
            cpu_first,
            gpu_loss_policy,
            font_urls,
            late_font_urls,
            on_demand_fonts,
            css_font_urls,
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

    pub(super) fn start(
        self,
        fonts: Vec<Vec<u8>>,
        viewport: (f32, f32),
        env: Env,
        wake: Waker,
        live_wake: Waker,
    ) -> StartedWebApp {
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

/// Reads `globalThis.RUNE_IDLE_SURFACE_RECONFIGURE` into an `IdleReconfigureJsOverride`.
pub(super) fn read_idle_surface_reconfigure_override(
) -> super::web_math::idle_surface::IdleReconfigureJsOverride {
    use super::web_math::idle_surface::{
        IdleReconfigureJsOverride, parse_idle_reconfigure_override_number,
        parse_idle_reconfigure_override_str,
    };
    let Ok(val) = js_sys::Reflect::get(&js_sys::global(), &"RUNE_IDLE_SURFACE_RECONFIGURE".into()) else {
        return IdleReconfigureJsOverride::Unset;
    };
    if val.is_undefined() || val.is_null() {
        return IdleReconfigureJsOverride::Unset;
    }
    if let Some(b) = val.as_bool() {
        return if b { IdleReconfigureJsOverride::Enable } else { IdleReconfigureJsOverride::Disable };
    }
    if let Some(n) = val.as_f64() {
        return parse_idle_reconfigure_override_number(n);
    }
    if let Some(s) = val.as_string() {
        return parse_idle_reconfigure_override_str(&s);
    }
    IdleReconfigureJsOverride::Unset
}


fn driver<R>(
    web_app: &mut (dyn WebApp + '_),
    f: impl FnOnce(&mut RuntimeCore, &mut dyn AppDriver) -> R,
) -> R {
    let mut f = Some(f);
    let mut out = None;
    web_app.with_driver(&mut |core, app| {
        out = Some(f.take().unwrap()(core, app));
    });
    out.unwrap()
}

/// Extension methods over `rune_host`'s erased [`WebApp`] trait object calling into
/// `crates/rune`'s `web_math`, `clipboard`, and `rune_runtime_a11y` web extension helpers
/// without violating the orphan rule (`E0116`).
pub(super) trait WebAppExt {
    fn frame(&mut self, dt: f64) -> bool;
    fn covered_wake(&mut self) -> bool;
    fn poll_hidden(&mut self) -> bool;
    fn resting_wake(&mut self) -> Option<bool>;
    fn apply_app_wake(
        &mut self,
        input: super::web_math::raf_wake::WebAppWakeInput,
        poll_scope: impl FnOnce(&mut dyn FnMut() -> Option<bool>) -> Option<bool>,
    ) -> super::web_math::raf_wake::WebAppWakeOutcome;
    fn clock_advance(&mut self, clock: &mut FrameClock, at: Instant, compositing: bool) -> (bool, f64);
    fn content_height(&mut self) -> f32;
    fn copy_text(&mut self) -> Option<String>;
    fn cancel_frame_captures(&mut self, error: crate::CaptureError);
    fn cancel_after_presented(&mut self);
    fn apply_init(
        &mut self,
        shared: &SharedCore,
        own_visible: Option<&mut bool>,
        event: &rune_json::Value,
        viewport_changed: bool,
        pointer_changed: bool,
    ) -> super::web_math::platform_events::InitOutcome;
    fn set_window_focus(&mut self, focused: bool);
    fn deliver_gpu_resource_reads(
        &mut self,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool;
    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool;
    fn apply_focus(
        &mut self,
        event: &rune_json::Value,
    ) -> super::web_math::platform_events::FocusChange;
    fn apply_native_view_focus_events(
        &mut self,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool;
    fn apply_visibility(
        &mut self,
        shared: &SharedCore,
        own_visible: Option<&mut bool>,
        event: &rune_json::Value,
    ) -> super::web_math::platform_events::VisibilityAction;
    fn apply_url_change(&mut self, url: &str) -> bool;
    fn has_on_service_worker_update(&mut self) -> bool;
    fn apply_service_worker_update(&mut self) -> bool;
    fn apply_popstate(&mut self, url: &str) -> bool;
    fn apply_clock_change(&mut self, event: &rune_json::Value) -> bool;
    fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), crate::PopupMenuError>;
    fn pointer_move(&mut self, x: f32, y: f32);
    fn map_window_point(&mut self, x: f32, y: f32) -> Option<(f32, f32)>;
    fn observe_pointer(&mut self, x: f32, y: f32) -> bool;
    fn observe_physical_pointer(&mut self, x: f64, y: f64) -> bool;
    fn has_pointer_map(&mut self) -> bool;
    fn release_off_plane(&mut self, button: crate::PointerButton) -> bool;
    fn mouse_button(
        &mut self,
        input: crate::input::host_events::MouseButtonInput,
        control_click: &mut bool,
    ) -> crate::input::host_events::ButtonAction;
    fn sync_modifiers(&mut self, mods: &mut rune_window::keyboard::ModifiersState, next: rune_window::keyboard::ModifiersState) -> bool;
    fn keyboard(
        &mut self,
        event: &rune_window::event::KeyEvent,
        mods: rune_window::keyboard::ModifiersState,
    ) -> bool;
    fn touch_at_with(
        &mut self,
        touch: &rune_window::event::Touch,
        time: f64,
        telemetry: Option<crate::el::PointerTelemetry>,
    );
    fn confirm_touch_hold(&mut self, attempt: crate::machine::Attempt) -> bool;
    fn host_touch_hold(&mut self, id: u64) -> bool;
    fn touch_handle_grab(&mut self, handle: crate::TouchSelectionHandle, x: f32, y: f32) -> bool;
    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool;
    fn touch_handle_release(&mut self);
    fn open_selection_text_menu_at(&mut self, anchor: (f32, f32)) -> bool;
    fn web_focus_field(&mut self) -> bool;
    fn web_edit_context(&mut self, mirror: &mut crate::runtime::web_runtime::Mirror) -> Option<bool>;
    fn web_key(&mut self, event: &rune_json::Value) -> bool;
    fn web_tab_enter(&mut self, backward: bool) -> bool;
    fn web_ime(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) -> bool;
    fn web_edit(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror);
    fn web_field_clipboard(&mut self, key: &str, cut: bool, mirror: &mut crate::runtime::web_runtime::Mirror) -> Option<String>;
    fn web_secure_replace(&mut self, key: &str, text: String);
    fn web_autofill(&mut self, key: &str, text: String, secure: bool);
    fn paste_event(
        &mut self,
        clipboard: &crate::clipboard::Client,
        content: crate::ClipboardContent,
        image: Option<&JsValue>,
    );
    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland>;
}

impl WebAppExt for dyn WebApp + '_ {
    fn frame(&mut self, dt: f64) -> bool {
        driver(self, |rt, app| rt.frame(app, dt))
    }

    fn covered_wake(&mut self) -> bool {
        driver(self, |rt, app| rt.covered_wake(app))
    }

    fn poll_hidden(&mut self) -> bool {
        driver(self, |rt, app| rt.poll_hidden(app))
    }

    fn resting_wake(&mut self) -> Option<bool> {
        driver(self, |rt, app| rt.resting_wake(app))
    }

    fn apply_app_wake(
        &mut self,
        input: super::web_math::raf_wake::WebAppWakeInput,
        poll_scope: impl FnOnce(&mut dyn FnMut() -> Option<bool>) -> Option<bool>,
    ) -> super::web_math::raf_wake::WebAppWakeOutcome {
        driver(self, |rt, app| super::web_math::raf_wake::apply_web_app_wake_with(rt, app, input, poll_scope))
    }

    fn clock_advance(&mut self, clock: &mut FrameClock, at: Instant, compositing: bool) -> (bool, f64) {
        driver(self, |rt, app| clock.advance_core(rt, app, at, compositing))
    }

    fn content_height(&mut self) -> f32 {
        driver(self, |rt, app| rt.content_height(app))
    }

    fn copy_text(&mut self) -> Option<String> {
        driver(self, |rt, app| rt.copy_text(app))
    }

    fn cancel_frame_captures(&mut self, error: crate::CaptureError) {
        driver(self, |rt, app| rt.cancel_frame_captures(app, error));
    }

    fn cancel_after_presented(&mut self) {
        driver(self, |rt, app| rt.cancel_after_presented(app));
    }

    fn apply_init(
        &mut self,
        shared: &SharedCore,
        mut own_visible: Option<&mut bool>,
        event: &rune_json::Value,
        viewport_changed: bool,
        pointer_changed: bool,
    ) -> super::web_math::platform_events::InitOutcome {
        driver(self, |rt, app| {
            super::web_math::platform_events::apply_init_scoped(rt, app, shared, own_visible.as_deref_mut(), event, viewport_changed, pointer_changed)
        })
    }

    fn set_window_focus(&mut self, focused: bool) {
        driver(self, |rt, app| { let _ = rt.window_focus(app, focused); });
    }

    fn deliver_gpu_resource_reads(
        &mut self,
        usage: Option<crate::render::GpuResourceUsage>,
    ) -> bool {
        driver(self, |rt, app| rt.deliver_gpu_resource_reads(app, usage))
    }

    fn set_network_status(&mut self, status: crate::NetworkStatus) -> bool {
        driver(self, |rt, app| rt.set_network_status(app, status))
    }

    fn apply_focus(
        &mut self,
        event: &rune_json::Value,
    ) -> super::web_math::platform_events::FocusChange {
        driver(self, |rt, app| super::web_math::platform_events::apply_focus(rt, app, event))
    }

    fn apply_native_view_focus_events(
        &mut self,
        events: Vec<crate::native_view::focus::PlatformFocusEvent>,
    ) -> bool {
        driver(self, |rt, app| rt.apply_native_view_focus_events(app, events))
    }

    fn apply_visibility(
        &mut self,
        shared: &SharedCore,
        mut own_visible: Option<&mut bool>,
        event: &rune_json::Value,
    ) -> super::web_math::platform_events::VisibilityAction {
        driver(self, |rt, app| super::web_math::platform_events::apply_visibility_scoped(rt, app, shared, own_visible.as_deref_mut(), event))
    }

    fn apply_url_change(&mut self, url: &str) -> bool {
        driver(self, |rt, app| rt.notify_url_change(app, url))
    }

    fn has_on_service_worker_update(&mut self) -> bool {
        driver(self, |_, app| app.has_on_service_worker_update())
    }

    fn apply_service_worker_update(&mut self) -> bool {
        driver(self, |rt, app| rt.notify_service_worker_update(app))
    }

    fn apply_popstate(&mut self, url: &str) -> bool {
        driver(self, |rt, app| rt.notify_popstate(app, url))
    }

    fn apply_clock_change(&mut self, event: &rune_json::Value) -> bool {
        driver(self, |rt, app| super::web_math::platform_events::apply_clock_change(rt, app, event))
    }

    fn resolve_popup(&mut self, picked: Option<&str>) -> Result<(), crate::PopupMenuError> {
        driver(self, |rt, app| rt.resolve_popup(app, picked))
    }

    fn pointer_move(&mut self, x: f32, y: f32) {
        driver(self, |rt, app| rt.pointer_move(app, x, y));
    }

    fn map_window_point(&mut self, x: f32, y: f32) -> Option<(f32, f32)> {
        driver(self, |rt, app| rt.map_window_point(app, x, y))
    }

    fn observe_pointer(&mut self, x: f32, y: f32) -> bool {
        driver(self, |rt, app| rt.observe_pointer(app, x, y))
    }

    fn observe_physical_pointer(&mut self, x: f64, y: f64) -> bool {
        driver(self, |rt, app| rt.observe_physical_pointer(app, x, y))
    }

    fn has_pointer_map(&mut self) -> bool {
        driver(self, |_, app| app.has_pointer_map())
    }

    fn release_off_plane(&mut self, button: crate::PointerButton) -> bool {
        driver(self, |rt, app| rt.release_off_plane(app, button))
    }

    fn mouse_button(
        &mut self,
        input: crate::input::host_events::MouseButtonInput,
        control_click: &mut bool,
    ) -> crate::input::host_events::ButtonAction {
        driver(self, |rt, app| crate::input::host_events::mouse_button_core(rt, app, input, control_click))
    }

    fn sync_modifiers(&mut self, mods: &mut rune_window::keyboard::ModifiersState, next: rune_window::keyboard::ModifiersState) -> bool {
        driver(self, |rt, app| crate::input::host_events::sync_modifiers(rt, app, mods, next))
    }

    fn keyboard(
        &mut self,
        event: &rune_window::event::KeyEvent,
        mods: rune_window::keyboard::ModifiersState,
    ) -> bool {
        driver(self, |rt, app| crate::input::host_events::keyboard(rt, app, event, mods, None, false))
    }

    fn touch_at_with(
        &mut self,
        touch: &rune_window::event::Touch,
        time: f64,
        telemetry: Option<crate::el::PointerTelemetry>,
    ) {
        driver(self, |rt, app| {
            let prev = rt.replace_pointer_telemetry(telemetry);
            crate::window::touch_core_at(rt, app, touch, time);
            let _ = rt.replace_pointer_telemetry(prev);
        });
    }

    fn confirm_touch_hold(&mut self, attempt: crate::machine::Attempt) -> bool {
        driver(self, |rt, app| rt.confirm_touch_hold(app, attempt))
    }

    fn host_touch_hold(&mut self, id: u64) -> bool {
        driver(self, |rt, app| rt.host_touch_hold(app, id))
    }

    fn touch_handle_grab(&mut self, handle: crate::TouchSelectionHandle, x: f32, y: f32) -> bool {
        self.rt_mut().touch_handle_grab(handle, x, y)
    }

    fn touch_handle_drag(&mut self, x: f32, y: f32) -> bool {
        driver(self, |rt, app| rt.touch_handle_drag(app, x, y))
    }

    fn touch_handle_release(&mut self) {
        self.rt_mut().touch_handle_release();
    }

    fn open_selection_text_menu_at(&mut self, anchor: (f32, f32)) -> bool {
        driver(self, |rt, app| rt.open_selection_text_menu_at(app, anchor))
    }

    fn web_focus_field(&mut self) -> bool {
        driver(self, |rt, app| rt.web_focus_field(app))
    }

    fn web_edit_context(&mut self, mirror: &mut crate::runtime::web_runtime::Mirror) -> Option<bool> {
        driver(self, |rt, app| rt.web_edit_context(app, mirror))
    }

    fn web_key(&mut self, event: &rune_json::Value) -> bool {
        driver(self, |rt, app| rt.web_key(app, event))
    }

    fn web_tab_enter(&mut self, backward: bool) -> bool {
        driver(self, |rt, app| rt.web_tab_enter(app, backward))
    }

    fn web_ime(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) -> bool {
        driver(self, |rt, app| rt.web_ime(app, event, mirror))
    }

    fn web_edit(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) {
        driver(self, |rt, app| rt.web_edit(app, event, mirror));
    }

    fn web_field_clipboard(&mut self, key: &str, cut: bool, mirror: &mut crate::runtime::web_runtime::Mirror) -> Option<String> {
        driver(self, |rt, app| rt.web_field_clipboard(app, key, cut, mirror))
    }

    fn web_secure_replace(&mut self, key: &str, text: String) {
        driver(self, |rt, app| rt.web_secure_replace(app, key, text));
    }

    fn web_autofill(&mut self, key: &str, text: String, secure: bool) {
        driver(self, |rt, app| rt.web_autofill(app, key, text, secure));
    }

    fn paste_event(
        &mut self,
        clipboard: &crate::clipboard::Client,
        content: crate::ClipboardContent,
        image: Option<&JsValue>,
    ) {
        clipboard.paste_event_core(self.rt_mut(), content, image.map(pasted_image_fn));
    }

    fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> {
        self.take_queued_erased_web_islands()
            .into_iter()
            .map(super::islands::PendingIsland::from_queued)
            .collect()
    }
}
fn pasted_image_fn(handle: &JsValue) -> impl FnOnce() -> js_sys::Promise + '_ {
    move || super::input::pasted_image_promise(handle)
}
