//! App-level defaults inherited by shared secondary windows from the primary [`App<S>`](crate::App).

/// App-level defaults inherited by shared secondary windows from the primary [`App<S>`](crate::App).
#[derive(Clone)]
pub(crate) struct SharedWindowDefaults {
    pub(crate) fonts: &'static [&'static [u8]],
    pub(crate) families: (&'static str, &'static str),
    pub(crate) emoji_family: Option<String>,
    pub(crate) font_smoothing: crate::FontSmoothing,
    pub(crate) srgb_blend: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) vsync: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) present_mode: Option<rune_gpu::PresentMode>,
    pub(crate) wheel_glide: bool,
    pub(crate) wheel_curve: crate::WheelCurve,
    pub(crate) wheel_line: Option<f32>,
    pub(crate) trackpad_momentum: Option<bool>,
    pub(crate) in_window_popup_menus: bool,
    pub(crate) tab_visits_controls: bool,
    pub(crate) max_native_materials: usize,
    pub(crate) reveal_fps: f32,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) ambient_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) unfocused_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) rest_after: std::time::Duration,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) prewarm_effects_explicit: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) prewarm_shaders: Vec<crate::ShaderSpec>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub(crate) gpu_loss_policy: crate::GpuLossPolicy,
    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) gpu_loss_latch: Option<std::sync::Arc<crate::render::loss_latch::GpuLossLatch>>,
    pub(crate) recover_panics: bool,
    pub(crate) capture_panic_location: bool,
}

impl Default for SharedWindowDefaults {
    fn default() -> Self {
        Self {
            fonts: &[],
            families: ("", ""),
            emoji_family: None,
            font_smoothing: crate::FontSmoothing::default(),
            srgb_blend: true,
            vsync: true,
            present_mode: None,
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_momentum: None,
            in_window_popup_menus: false,
            tab_visits_controls: false,
            max_native_materials: rune_el::system_material::MAX_NATIVE_MATERIALS,
            reveal_fps: 0.0,
            ambient_period: None,
            unfocused_period: None,
            rest_after: crate::window::rest::REST_AFTER,
            prewarm_effects: crate::PrewarmEffects::NONE,
            prewarm_effects_explicit: false,
            prewarm_shaders: Vec::new(),
            gpu_loss_policy: crate::GpuLossPolicy::Recover,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_loss_latch: None,
            recover_panics: false,
            capture_panic_location: false,
        }
    }
}

impl SharedWindowDefaults {
    pub(crate) fn from_app<S: 'static>(app: &crate::App<S>) -> Self {
        Self {
            fonts: app.spec.fonts,
            families: app.spec.families,
            emoji_family: app.runtime.emoji_family.clone(),
            font_smoothing: app.runtime.font_smoothing,
            srgb_blend: app.runtime.srgb_blend,
            vsync: app.vsync,
            present_mode: app.present_mode,
            wheel_glide: app.runtime.wheel_glide,
            wheel_curve: app.runtime.wheel_curve,
            wheel_line: app.runtime.wheel_line,
            trackpad_momentum: app.runtime.trackpad_momentum,
            in_window_popup_menus: app.runtime.in_window_popup_menus,
            tab_visits_controls: app.runtime.tab_visits_controls,
            max_native_materials: app.runtime.max_native_materials,
            reveal_fps: app.runtime.reveal_fps,
            ambient_period: app.ambient_period,
            unfocused_period: app.unfocused_period,
            rest_after: app.rest_after,
            prewarm_effects: app.prewarm_effects,
            prewarm_effects_explicit: app.prewarm_effects_explicit,
            prewarm_shaders: app.prewarm_shaders.clone(),
            gpu_loss_policy: app.gpu_loss_policy,
            #[cfg(not(target_arch = "wasm32"))]
            gpu_loss_latch: app.gpu_loss_latch.clone(),
            recover_panics: app.runtime.recover_panics,
            capture_panic_location: app.runtime.capture_panic_location,
        }
    }
}
