//! Runtime-level settings, lifecycle/event hook callbacks, [`TurnScope`], and
//! [`Runtime::configure`].
//!
//! Shared across every `App` and `OverlaySpec` bootstrap site (native window, overlay, web,
//! headless, virtual desktop, playground tests, hot reload, and HTML export).

use rune_core::runtime_pods::clock::ClockChangeKind;

use super::*;

/// [`App::on_clock_change`](crate::App::on_clock_change)'s UI-thread hook signature.
#[doc(hidden)] pub type OnClockChange<S> = fn(&mut S, ClockChangeKind, &mut Tx);

#[doc(hidden)] pub type OnFileDrag<S> = std::rc::Rc<dyn Fn(&mut S, bool, &mut Tx)>;
#[doc(hidden)] pub type OnFrameLanded<S> = std::rc::Rc<dyn Fn(&mut S, crate::FrameLanded, &mut Tx)>;

/// Stored hooks for [`App::turn_scope`](crate::App::turn_scope) or
/// [`App::turn_scope_with_key`](crate::App::turn_scope_with_key).
#[doc(hidden)] pub enum TurnScope<S> {
    Simple {
        enter: fn(&mut S),
        leave: fn(&mut S),
    },
    WithKey {
        enter: fn(&mut S, Option<&str>),
        leave: fn(&mut S, Option<&str>),
    },
}

impl<S> Clone for TurnScope<S> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<S> Copy for TurnScope<S> {}

impl<S> TurnScope<S> {
    #[inline]
    #[doc(hidden)] pub fn enter(self, state: &mut S, key: Option<&str>) {
        match self {
            Self::Simple { enter, .. } => app_call!(enter, state),
            Self::WithKey { enter, .. } => app_call!(enter, state, key),
        }
    }

    #[inline]
    #[doc(hidden)] pub fn leave(self, state: &mut S, key: Option<&str>) {
        match self {
            Self::Simple { leave, .. } => app_call!(leave, state),
            Self::WithKey { leave, .. } => app_call!(leave, state, key),
        }
    }
}

/// Settings and callbacks copied from an `App` or `OverlaySpec` into its `Runtime`.
///
/// Exhaustively destructured in [`Runtime::configure`] so adding a field updates every host
/// together instead of drifting across bootstrap sites.
/// Callback synchronizing an app-owned `PopupHost`'s shared-state popups against `&mut S`.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub type SharedPopupSync<S> = std::sync::Arc<
    dyn Fn(&mut S, super::shared_popup::SharedPopupOp, &mut Tx) -> super::shared_popup::SharedPopupOutcome
        + Send
        + Sync,
>;

#[doc(hidden)] pub struct RuntimeConfig<S: 'static> {
    #[doc(hidden)] pub map_pointer: Option<crate::runtime::PointerMap<S>>,
    #[doc(hidden)] pub on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_focus_exit: Option<fn(&mut S, crate::FocusExit, &mut Tx)>,
    #[doc(hidden)] pub on_key_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_key_up_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_mods: Option<fn(&mut S, crate::Mods, &mut Tx)>,
    #[doc(hidden)] pub on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    #[doc(hidden)] pub on_url_change: Option<fn(&mut S, &str, &mut Tx)>,
    #[doc(hidden)] pub on_service_worker_update: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_network_change: Option<fn(&mut S, crate::NetworkStatus, &mut Tx)>,
    #[doc(hidden)] pub on_input_source_change: Option<fn(&mut S, crate::InputSource, &mut Tx)>,
    #[doc(hidden)] pub on_clock_change: Option<OnClockChange<S>>,
    #[doc(hidden)] pub on_file_drag: Option<OnFileDrag<S>>,
    #[doc(hidden)] pub on_frame_landed: Option<OnFrameLanded<S>>,
    #[doc(hidden)] pub on_ime: Option<fn(&mut S, &crate::Ime, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_magic_tap: Option<fn(&mut S, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_back_gesture: Option<fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool>,
    #[doc(hidden)] pub on_shake: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_screenshot: Option<fn(&mut S, &mut Tx)>,
    #[doc(hidden)] pub on_field_menu: Option<fn(&mut S, crate::FieldMenuRequest, &mut Tx)>,
    #[doc(hidden)] pub on_popup_menu: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub shared_popup_sync: Option<SharedPopupSync<S>>,
    #[doc(hidden)] pub turn_scope: Option<TurnScope<S>>,
    #[doc(hidden)] pub reveal_fps: f32,
    #[doc(hidden)] pub core: CoreConfig,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub panic_fallback:
        Option<std::rc::Rc<dyn Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El>>,
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub on_panic: Option<std::rc::Rc<dyn Fn(&mut S, &crate::PanicReport, &mut Tx)>>,
}

impl<S: 'static> std::ops::Deref for RuntimeConfig<S> {
    type Target = CoreConfig;

    #[inline]
    fn deref(&self) -> &CoreConfig {
        &self.core
    }
}

impl<S: 'static> std::ops::DerefMut for RuntimeConfig<S> {
    #[inline]
    fn deref_mut(&mut self) -> &mut CoreConfig {
        &mut self.core
    }
}

impl<S: 'static> RuntimeConfig<S> {
    /// Normalizes a wake-rate cap (Hz) for `El::reveal` word fades: finite positive values clamp
    /// to at least `1.0` Hz, while zero, negative, NaN and infinite values normalize to `0.0`
    /// (uncapped display rate).
    #[inline]
    #[doc(hidden)] pub fn normalize_reveal_fps(fps: f32) -> f32 {
        rune_el::runtime_pods::app::normalize_reveal_fps(fps)
    }
}

impl<S: 'static> Clone for RuntimeConfig<S> {
    fn clone(&self) -> Self {
        Self {
            map_pointer: self.map_pointer.clone(),
            on_focus: self.on_focus,
            on_focus_exit: self.on_focus_exit,
            on_key_capture: self.on_key_capture,
            on_key_up_capture: self.on_key_up_capture,
            on_mods: self.on_mods,
            on_visibility: self.on_visibility,
            on_url_change: self.on_url_change,
            on_service_worker_update: self.on_service_worker_update,
            on_network_change: self.on_network_change,
            on_input_source_change: self.on_input_source_change,
            on_clock_change: self.on_clock_change,
            on_file_drag: self.on_file_drag.clone(),
            on_frame_landed: self.on_frame_landed.clone(),
            on_ime: self.on_ime,
            on_magic_tap: self.on_magic_tap,
            on_back_gesture: self.on_back_gesture,
            on_shake: self.on_shake,
            on_screenshot: self.on_screenshot,
            on_field_menu: self.on_field_menu,
            on_popup_menu: self.on_popup_menu,
            #[cfg(not(target_arch = "wasm32"))]
            shared_popup_sync: self.shared_popup_sync.clone(),
            turn_scope: self.turn_scope,
            reveal_fps: self.reveal_fps,
            core: self.core.clone(),
            panic_fallback: self.panic_fallback.clone(),
            on_panic: self.on_panic.clone(),
        }
    }
}

impl<S: 'static> Default for RuntimeConfig<S> {
    fn default() -> Self {
        Self {
            map_pointer: None,
            on_focus: None,
            on_focus_exit: None,
            on_key_capture: None,
            on_key_up_capture: None,
            on_mods: None,
            on_visibility: None,
            on_url_change: None,
            on_service_worker_update: None,
            on_network_change: None,
            on_input_source_change: None,
            on_clock_change: None,
            on_file_drag: None,
            on_frame_landed: None,
            on_ime: None,
            on_magic_tap: None,
            on_back_gesture: None,
            on_shake: None,
            on_screenshot: None,
            on_field_menu: None,
            on_popup_menu: None,
            #[cfg(not(target_arch = "wasm32"))]
            shared_popup_sync: None,
            turn_scope: None,
            reveal_fps: 0.0,
            core: default_core_config(),
            panic_fallback: None,
            on_panic: None,
        }
    }
}

#[derive(Clone)]
#[doc(hidden)] pub struct CoreConfig {
    #[doc(hidden)] pub in_window_popup_menus: bool,
    #[doc(hidden)] pub modifier_keys: bool,
    #[doc(hidden)] pub media_keys: bool,
    #[doc(hidden)] pub keymap: Option<crate::Keymap>,
    #[doc(hidden)] pub tab_visits_controls: bool,
    #[doc(hidden)] pub text_drag_and_drop: bool,
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub dither: bool,
    #[doc(hidden)] pub font_smoothing: crate::FontSmoothing,
    #[doc(hidden)] pub text_tuning: crate::text::TextTuning,
    #[doc(hidden)] pub respect_user_font_smoothing: bool,
    #[doc(hidden)] pub emoji_family: Option<String>,
    #[doc(hidden)] pub script_fallbacks: crate::text::ScriptFallbackMap,
    #[doc(hidden)] pub family_features: crate::text::FamilyFeatureMap,
    #[doc(hidden)] pub family_size_adjust: crate::text::FamilySizeAdjustMap,
    #[doc(hidden)] pub lazy_pua_fonts: Vec<&'static [&'static [u8]]>,
    #[doc(hidden)] pub max_native_materials: usize,
    #[doc(hidden)] pub blur_policy: crate::BlurPolicy,
    #[doc(hidden)] pub backdrop_blur_batching: crate::BackdropBlurBatching,
    #[doc(hidden)] pub virtual_row_cold_budget: (u64, usize),
    #[doc(hidden)] pub wheel_glide: bool,
    #[doc(hidden)] pub wheel_curve: crate::WheelCurve,
    #[doc(hidden)] pub wheel_line: Option<f32>,
    #[doc(hidden)] pub trackpad_scroll_multiplier: f32,
    #[doc(hidden)] pub trackpad_momentum: Option<bool>,
    #[doc(hidden)] pub scroll_physics: Option<crate::SharedScrollPhysics>,
    #[doc(hidden)] pub web_trackpad_bounce: bool,
    #[doc(hidden)] pub key_scroll: crate::KeyScroll,
    #[doc(hidden)] pub focus_reveal: crate::FocusReveal,
    #[doc(hidden)] pub test_id_attribute: Option<String>,
    #[doc(hidden)] pub dev_stats: Option<fn() -> String>,
    #[doc(hidden)] pub scene_setup: Option<crate::SceneSetup>,
    #[doc(hidden)] pub recover_panics: bool,
    #[doc(hidden)] pub capture_panic_location: bool,
    #[doc(hidden)] pub strict_keys: Option<bool>,
    #[doc(hidden)] pub on_window_pointer: Option<rune_present::timing::stage::SharedWindowPointer>,
}

pub(crate) fn configure_parts<S: 'static>(
    core: &mut RuntimeCore,
    hooks: &mut RuntimeHooks<S>,
    config: RuntimeConfig<S>,
) {
    let RuntimeConfig {
        map_pointer,
        on_focus,
        on_focus_exit,
        on_key_capture,
        on_key_up_capture,
        on_mods,
        on_visibility,
        on_url_change,
        on_service_worker_update,
        on_network_change,
        on_input_source_change,
        on_clock_change,
        on_file_drag,
        on_frame_landed,
        on_ime,
        on_magic_tap,
        on_back_gesture,
        on_shake,
        on_screenshot,
        on_field_menu,
        on_popup_menu,
        #[cfg(not(target_arch = "wasm32"))]
        shared_popup_sync,
        turn_scope,
        reveal_fps,
        core: core_config,
        panic_fallback,
        on_panic,
    } = config;
    let flags = HookPresenceFlags {
        has_on_key_up_capture: on_key_up_capture.is_some(),
        has_on_file_drag: on_file_drag.is_some(),
        has_on_frame_landed: on_frame_landed.is_some(),
        has_on_network_change: on_network_change.is_some(),
        has_on_input_source_change: on_input_source_change.is_some(),
        has_on_clock_change: on_clock_change.is_some(),
    };
    hooks.map_pointer = map_pointer;
    hooks.on_focus = on_focus;
    hooks.on_focus_exit = on_focus_exit;
    hooks.on_key_capture = on_key_capture;
    hooks.on_key_up_capture = on_key_up_capture;
    hooks.on_mods = on_mods;
    hooks.on_visibility = on_visibility;
    hooks.on_url_change = on_url_change;
    hooks.on_service_worker_update = on_service_worker_update;
    hooks.on_network_change = on_network_change;
    hooks.on_input_source_change = on_input_source_change;
    hooks.on_clock_change = on_clock_change;
    hooks.on_file_drag = on_file_drag;
    hooks.on_frame_landed = on_frame_landed;
    hooks.on_ime = on_ime;
    hooks.on_magic_tap = on_magic_tap;
    hooks.on_back_gesture = on_back_gesture;
    hooks.on_shake = on_shake;
    hooks.on_screenshot = on_screenshot;
    hooks.on_field_menu = on_field_menu;
    hooks.on_popup_menu = on_popup_menu;
    #[cfg(not(target_arch = "wasm32"))]
    {
        if shared_popup_sync.is_some() {
            core.enable_shared_popup_focus();
        }
        hooks.shared_popup_sync = shared_popup_sync;
    }
    hooks.turn_scope = turn_scope;
    hooks.panic_fallback = panic_fallback;
    hooks.on_panic = on_panic;
    apply_runtime_core_config(core, reveal_fps, flags, core_config);
}

impl<S: 'static> Runtime<S> {
    /// Applies every runtime-level setting and callback collected by `App` or `OverlaySpec`.
    #[doc(hidden)] pub fn configure(&mut self, config: RuntimeConfig<S>) {
        let (core, app) = self.split_mut();
        configure_parts(core, app.hooks, config);
    }

    /// Delivers a Service Worker update-ready notification in headless tests, invoking
    /// [`App::on_service_worker_update`](crate::App::on_service_worker_update) when registered.
    /// Returns `true` when a handler was invoked, `false` otherwise.
    pub fn notify_service_worker_update(&mut self) -> bool {
        self.with_scoped_driver(|core, app| core.notify_service_worker_update(app))
    }
}

#[inline(never)]
fn default_core_config() -> CoreConfig {
    CoreConfig {
        in_window_popup_menus: false,
        modifier_keys: false,
        media_keys: false,
        keymap: None,
        tab_visits_controls: false,
        text_drag_and_drop: true,
        srgb_blend: true,
        dither: true,
        font_smoothing: crate::FontSmoothing::default(),
        text_tuning: crate::text::TextTuning::DEFAULT,
        respect_user_font_smoothing: true,
        emoji_family: None,
        script_fallbacks: crate::text::ScriptFallbackMap::new(),
        family_features: crate::text::FamilyFeatureMap::new(),
        family_size_adjust: crate::text::FamilySizeAdjustMap::new(),
        lazy_pua_fonts: Vec::new(),
        max_native_materials: crate::MAX_NATIVE_MATERIALS,
        blur_policy: crate::BlurPolicy::default(),
        backdrop_blur_batching: crate::BackdropBlurBatching::default(),
        virtual_row_cold_budget: (
            crate::memo::VIRTUAL_ROW_COLD_MAX_BYTES,
            crate::memo::VIRTUAL_ROW_COLD_MAX_ENTRIES,
        ),
        wheel_glide: true,
        wheel_curve: crate::WheelCurve::Chromium,
        wheel_line: None,
        trackpad_scroll_multiplier: 1.0,
        trackpad_momentum: None,
        scroll_physics: None,
        web_trackpad_bounce: false,
        key_scroll: crate::KeyScroll::new(),
        focus_reveal: crate::FocusReveal::new(),
        test_id_attribute: None,
        dev_stats: None,
        scene_setup: None,
        recover_panics: false,
        capture_panic_location: false,
        strict_keys: None,
        on_window_pointer: None,
    }
}

struct HookPresenceFlags {
    has_on_key_up_capture: bool,
    has_on_file_drag: bool,
    has_on_frame_landed: bool,
    has_on_network_change: bool,
    has_on_input_source_change: bool,
    has_on_clock_change: bool,
}

#[inline(never)]
fn apply_runtime_core_config(
    core: &mut crate::runtime::RuntimeCore,
    reveal_fps: f32,
    flags: HookPresenceFlags,
    config: CoreConfig,
) {
    core.set_reveal_fps(reveal_fps);
    core.set_has_on_key_up_capture(flags.has_on_key_up_capture);
    core.set_has_on_file_drag(flags.has_on_file_drag);
    core.host.has_on_frame_landed = flags.has_on_frame_landed;
    core.host.has_on_network_change = flags.has_on_network_change;
    core.host.has_on_input_source_change = flags.has_on_input_source_change;
    core.host.has_on_clock_change = flags.has_on_clock_change;
    core.configure_core(config);
}
