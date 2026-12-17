//! Runtime-level settings, lifecycle/event hook callbacks, [`TurnScope`], and
//! [`Runtime::configure`].
//!
//! Shared across every `App` and `OverlaySpec` bootstrap site (native window, overlay, web,
//! headless, virtual desktop, playground tests, hot reload, and HTML export).

use rune_core::runtime_pods::clock::ClockChangeKind;

use super::*;

/// [`App::on_clock_change`](crate::App::on_clock_change)'s UI-thread hook signature.
pub(crate) type OnClockChange<S> = fn(&mut S, ClockChangeKind, &mut Tx);

pub(crate) type OnFileDrag<S> = std::rc::Rc<dyn Fn(&mut S, bool, &mut Tx)>;
pub(crate) type OnFrameLanded<S> = std::rc::Rc<dyn Fn(&mut S, crate::FrameLanded, &mut Tx)>;

/// Stored hooks for [`App::turn_scope`](crate::App::turn_scope) or
/// [`App::turn_scope_with_key`](crate::App::turn_scope_with_key).
pub(crate) enum TurnScope<S> {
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
    pub(crate) fn enter(self, state: &mut S, key: Option<&str>) {
        match self {
            Self::Simple { enter, .. } => app_call!(enter, state),
            Self::WithKey { enter, .. } => app_call!(enter, state, key),
        }
    }

    #[inline]
    pub(crate) fn leave(self, state: &mut S, key: Option<&str>) {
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
pub(crate) struct RuntimeConfig<S: 'static> {
    pub(crate) map_pointer: Option<crate::runtime::PointerMap<S>>,
    pub(crate) on_focus: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_focus_exit: Option<fn(&mut S, crate::FocusExit, &mut Tx)>,
    pub(crate) on_key_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_key_up_capture: Option<fn(&mut S, &crate::KeyEvent, &mut Tx) -> bool>,
    pub(crate) on_mods: Option<fn(&mut S, crate::Mods, &mut Tx)>,
    pub(crate) on_visibility: Option<fn(&mut S, bool, &mut Tx)>,
    pub(crate) on_url_change: Option<fn(&mut S, &str, &mut Tx)>,
    pub(crate) on_network_change: Option<fn(&mut S, crate::NetworkStatus, &mut Tx)>,
    pub(crate) on_clock_change: Option<OnClockChange<S>>,
    pub(crate) on_file_drag: Option<OnFileDrag<S>>,
    pub(crate) on_frame_landed: Option<OnFrameLanded<S>>,
    pub(crate) on_ime: Option<fn(&mut S, &crate::Ime, &mut Tx) -> bool>,
    pub(crate) on_magic_tap: Option<fn(&mut S, &mut Tx) -> bool>,
    pub(crate) on_back_gesture: Option<fn(&mut S, crate::BackGestureEvent, &mut Tx) -> bool>,
    pub(crate) on_field_menu: Option<fn(&mut S, crate::FieldMenuRequest, &mut Tx)>,
    pub(crate) on_popup_menu: Option<fn(&mut S, crate::PopupMenuRequest, &mut Tx)>,
    pub(crate) turn_scope: Option<TurnScope<S>>,
    pub(crate) reveal_fps: f32,
    pub(crate) core: CoreConfig,
    #[allow(clippy::type_complexity)]
    pub(crate) panic_fallback:
        Option<std::rc::Rc<dyn Fn(&S, &crate::PanicReport, &mut crate::Cx<S>) -> crate::El>>,
    #[allow(clippy::type_complexity)]
    pub(crate) on_panic: Option<std::rc::Rc<dyn Fn(&mut S, &crate::PanicReport, &mut Tx)>>,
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
    pub(crate) fn normalize_reveal_fps(fps: f32) -> f32 {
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
            on_network_change: self.on_network_change,
            on_clock_change: self.on_clock_change,
            on_file_drag: self.on_file_drag.clone(),
            on_frame_landed: self.on_frame_landed.clone(),
            on_ime: self.on_ime,
            on_magic_tap: self.on_magic_tap,
            on_back_gesture: self.on_back_gesture,
            on_field_menu: self.on_field_menu,
            on_popup_menu: self.on_popup_menu,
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
            on_network_change: None,
            on_clock_change: None,
            on_file_drag: None,
            on_frame_landed: None,
            on_ime: None,
            on_magic_tap: None,
            on_back_gesture: None,
            on_field_menu: None,
            on_popup_menu: None,
            turn_scope: None,
            reveal_fps: 0.0,
            core: default_core_config(),
            panic_fallback: None,
            on_panic: None,
        }
    }
}

#[derive(Clone)]
pub(crate) struct CoreConfig {
    pub(crate) in_window_popup_menus: bool,
    pub(crate) modifier_keys: bool,
    pub(crate) media_keys: bool,
    pub(crate) keymap: Option<crate::Keymap>,
    pub(crate) tab_visits_controls: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) respect_user_font_smoothing: bool,
    pub(crate) emoji_family: Option<String>,
    pub(crate) script_fallbacks: crate::text::ScriptFallbackMap,
    pub(crate) family_features: crate::text::FamilyFeatureMap,
    pub(crate) lazy_pua_fonts: Vec<&'static [&'static [u8]]>,
    pub(crate) max_native_materials: usize,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) test_id_attribute: Option<String>,
    pub(crate) dev_stats: Option<fn() -> String>,
    pub(crate) scene_setup: Option<crate::SceneSetup>,
    pub(crate) recover_panics: bool,
    pub(crate) capture_panic_location: bool,
    pub(crate) strict_keys: Option<bool>,
}

impl<S: 'static> Runtime<S> {
    /// Applies every runtime-level setting and callback collected by `App` or `OverlaySpec`.
    pub(crate) fn configure(&mut self, config: RuntimeConfig<S>) {
        let RuntimeConfig {
            map_pointer,
            on_focus,
            on_focus_exit,
            on_key_capture,
            on_key_up_capture,
            on_mods,
            on_visibility,
            on_url_change,
            on_network_change,
            on_clock_change,
            on_file_drag,
            on_frame_landed,
            on_ime,
            on_magic_tap,
            on_back_gesture,
            on_field_menu,
            on_popup_menu,
            turn_scope,
            reveal_fps,
            core,
            panic_fallback,
            on_panic,
        } = config;
        let flags = HookPresenceFlags {
            has_on_key_up_capture: on_key_up_capture.is_some(),
            has_on_file_drag: on_file_drag.is_some(),
            has_on_frame_landed: on_frame_landed.is_some(),
            has_on_network_change: on_network_change.is_some(),
            has_on_clock_change: on_clock_change.is_some(),
        };
        self.hooks.map_pointer = map_pointer;
        self.hooks.on_focus = on_focus;
        self.hooks.on_focus_exit = on_focus_exit;
        self.hooks.on_key_capture = on_key_capture;
        self.hooks.on_key_up_capture = on_key_up_capture;
        self.hooks.on_mods = on_mods;
        self.hooks.on_visibility = on_visibility;
        self.hooks.on_url_change = on_url_change;
        self.hooks.on_network_change = on_network_change;
        self.hooks.on_clock_change = on_clock_change;
        self.hooks.on_file_drag = on_file_drag;
        self.hooks.on_frame_landed = on_frame_landed;
        self.hooks.on_ime = on_ime;
        self.hooks.on_magic_tap = on_magic_tap;
        self.hooks.on_back_gesture = on_back_gesture;
        self.hooks.on_field_menu = on_field_menu;
        self.hooks.on_popup_menu = on_popup_menu;
        self.hooks.turn_scope = turn_scope;
        self.hooks.panic_fallback = panic_fallback;
        self.hooks.on_panic = on_panic;
        apply_runtime_core_config(self.core_mut(), reveal_fps, flags, core);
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
        srgb_blend: true,
        font_smoothing: crate::FontSmoothing::default(),
        respect_user_font_smoothing: true,
        emoji_family: None,
        script_fallbacks: crate::text::ScriptFallbackMap::new(),
        family_features: crate::text::FamilyFeatureMap::new(),
        lazy_pua_fonts: Vec::new(),
        max_native_materials: crate::MAX_NATIVE_MATERIALS,
        wheel_glide: true,
        wheel_curve: crate::WheelCurve::Chromium,
        wheel_line: None,
        trackpad_momentum: None,
        test_id_attribute: None,
        dev_stats: None,
        scene_setup: None,
        recover_panics: false,
        capture_panic_location: false,
        strict_keys: None,
    }
}

struct HookPresenceFlags {
    has_on_key_up_capture: bool,
    has_on_file_drag: bool,
    has_on_frame_landed: bool,
    has_on_network_change: bool,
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
    core.host.has_on_clock_change = flags.has_on_clock_change;
    core.configure_core(config);
}
