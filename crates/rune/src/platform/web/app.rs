//! Non-generic browser-side wrapper over `crate::platform::target_hooks::web::app::WebApp`.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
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
    pub(super) prewarm_effects: crate::PrewarmEffects,
    pub(super) keep_awake: bool,
    pub(super) inhibit_shortcuts: bool,
    pub(super) confirm_leave: bool,
    pub(super) ambient_period: Option<std::time::Duration>,
    pub(super) unfocused_period: Option<std::time::Duration>,
    pub(super) rest_after: std::time::Duration,
    pub(super) web_idle_surface_reconfigure: Option<std::time::Duration>,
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
    pub(super) fn from_erased(mut app: ErasedWebApp) -> Result<PendingApp, String> {
        app.check()?;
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
            windows: raw_windows,
            web_overlays: initial_overlays,
            overlay_defaults,
            #[cfg(debug_assertions)]
            has_dev_state,
            launcher,
            ..
        } = app;
        let mut initial_windows = Vec::new();
        let mut initial_in_canvas = Vec::new();
        for window in raw_windows {
            if window.has_canvas_id() {
                let (cid, wkey, child_app, control) = window.into_web_island()?;
                initial_windows.push(super::islands::pending_from_erased(
                    cid, wkey, child_app, control, false,
                )?);
            } else {
                initial_in_canvas.push(window);
            }
        }
        let automation = resolve_web_automation(web_automation);
        let embedded = web_inline && !document;
        #[cfg(debug_assertions)]
        let dev_state_key =
            has_dev_state.then(|| super::dev_state::storage_key(title, canvas_id.as_deref()));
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
        event: &rune_json::Value,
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
        event: &rune_json::Value,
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
        event: &rune_json::Value,
    ) -> super::web_math::platform_events::VisibilityAction {
        self.driver(|rt, app| super::web_math::platform_events::apply_visibility(rt, app, shared, event))
    }

    pub(super) fn apply_url_change(&mut self, url: &str) -> bool {
        self.driver(|rt, app| rt.notify_url_change(app, url))
    }

    pub(super) fn apply_clock_change(&mut self, event: &rune_json::Value) -> bool {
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

    pub(super) fn web_key(&mut self, event: &rune_json::Value) -> bool {
        self.driver(|rt, app| rt.web_key(app, event))
    }

    pub(super) fn web_tab_enter(&mut self, backward: bool) -> bool {
        self.driver(|rt, app| rt.web_tab_enter(app, backward))
    }

    pub(super) fn web_ime(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) -> bool {
        self.driver(|rt, app| rt.web_ime(app, event, mirror))
    }

    pub(super) fn web_edit(&mut self, event: &rune_json::Value, mirror: &mut crate::runtime::web_runtime::Mirror) {
        self.driver(|rt, app| rt.web_edit(app, event, mirror));
    }

    pub(super) fn web_secure_replace(&mut self, key: &str, text: String) {
        self.driver(|rt, app| rt.web_secure_replace(app, key, text));
    }

    pub(super) fn web_autofill(&mut self, key: &str, text: String, secure: bool) {
        self.driver(|rt, app| rt.web_autofill(app, key, text, secure));
    }

    pub(super) fn paste_event(
        &mut self,
        clipboard: &crate::clipboard::Client,
        content: crate::ClipboardContent,
        image: Option<&JsValue>,
    ) {
        clipboard.paste_event_core(self.rt_mut(), content, image.map(pasted_image_fn));
    }

    pub(super) fn take_queued_web_islands(&mut self) -> Vec<super::islands::PendingIsland> {
        self.take_queued_erased_web_islands()
            .into_iter()
            .map(super::islands::PendingIsland::from_queued)
            .collect()
    }
}

fn pasted_image_fn(handle: &JsValue) -> impl FnOnce() -> js_sys::Promise + '_ {
    move || super::input::pasted_image_promise(handle)
}
