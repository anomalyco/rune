//! The non-generic runtime settings every host shares.
//!
//! Embedded in an app's or overlay's `RuntimeConfig` and in `SharedWindowDefaults`; both deref to
//! it, so a host reads `runtime.wheel_glide` or `defaults.srgb_blend` without knowing which
//! bundle carries it. It lives here, beside `SharedWindowDefaults`, because every child runtime
//! inherits it.

/// The non-generic runtime settings every host shares: an app, an overlay, a shared secondary
/// window, a headless runtime and the web host all configure these the same way.
///
/// Embedded in `RuntimeConfig` (an app's or overlay's bootstrap settings) and
/// [`SharedWindowDefaults`](crate::runtime::SharedWindowDefaults) (what secondary windows and
/// overlay builders inherit). Both deref to it, so a host keeps reading and writing
/// `runtime.wheel_glide` or `defaults.srgb_blend` without knowing which bundle carries it, and
/// copying a whole configuration is one field.
#[derive(Clone, Debug)]
pub(crate) struct CoreSettings {
    pub(crate) in_window_popup_menus: bool,
    pub(crate) modifier_keys: bool,
    pub(crate) media_keys: bool,
    pub(crate) tab_visits_controls: bool,
    pub(crate) srgb_blend: bool,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) respect_user_font_smoothing: bool,
    pub(crate) emoji_family: Option<String>,
    pub(crate) script_fallbacks: crate::text::ScriptFallbackMap,
    pub(crate) max_native_materials: usize,
    pub(crate) reveal_fps: f32,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) test_id_attribute: Option<String>,
    pub(crate) dev_stats: Option<fn() -> String>,
    pub(crate) scene_setup: Option<crate::SceneSetup>,
    pub(crate) recover_panics: bool,
}

// Written out rather than derived: Rune's defaults (sRGB blending on, the user's font smoothing
// respected, the native material budget, Chromium's wheel easing, glide on) are not the field
// types' `Default`, and every host must start from the same values.
impl Default for CoreSettings {
    fn default() -> Self {
        Self {
            in_window_popup_menus: false,
            modifier_keys: false,
            media_keys: false,
            tab_visits_controls: false,
            srgb_blend: true,
            font_smoothing: crate::FontSmoothing::default(),
            respect_user_font_smoothing: true,
            emoji_family: None,
            script_fallbacks: crate::text::ScriptFallbackMap::new(),
            max_native_materials: crate::MAX_NATIVE_MATERIALS,
            reveal_fps: 0.0,
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_momentum: None,
            test_id_attribute: None,
            dev_stats: None,
            scene_setup: None,
            recover_panics: false,
        }
    }
}

// Function pointers have no meaningful identity to compare by value, and comparing them directly
// trips `unpredictable_function_pointer_comparisons`; `dev_stats` therefore compares by address.
impl PartialEq for CoreSettings {
    fn eq(&self, other: &Self) -> bool {
        self.in_window_popup_menus == other.in_window_popup_menus
            && self.modifier_keys == other.modifier_keys
            && self.media_keys == other.media_keys
            && self.tab_visits_controls == other.tab_visits_controls
            && self.srgb_blend == other.srgb_blend
            && self.font_smoothing == other.font_smoothing
            && self.respect_user_font_smoothing == other.respect_user_font_smoothing
            && self.emoji_family == other.emoji_family
            && self.script_fallbacks == other.script_fallbacks
            && self.max_native_materials == other.max_native_materials
            && self.reveal_fps == other.reveal_fps
            && self.wheel_glide == other.wheel_glide
            && self.wheel_curve == other.wheel_curve
            && self.wheel_line == other.wheel_line
            && self.trackpad_momentum == other.trackpad_momentum
            && self.test_id_attribute == other.test_id_attribute
            && match (self.dev_stats, other.dev_stats) {
                (Some(a), Some(b)) => std::ptr::fn_addr_eq(a, b),
                (None, None) => true,
                _ => false,
            }
            && self.scene_setup == other.scene_setup
            && self.recover_panics == other.recover_panics
    }
}

impl CoreSettings {
    /// The settings an app or overlay collected, for a child window or overlay to inherit.
    pub(crate) fn from_runtime<S: 'static>(config: &crate::app::RuntimeConfig<S>) -> Self {
        config.core.clone()
    }
}
