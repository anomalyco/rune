//! App-level defaults inherited by shared secondary windows from the primary [`App<S>`](crate::App).

/// App-level defaults inherited by shared secondary windows from the primary [`App<S>`](crate::App).
#[derive(Clone)]
#[doc(hidden)] pub struct SharedWindowDefaults {
    #[doc(hidden)] pub fonts: &'static [&'static [u8]],
    #[doc(hidden)] pub families: (&'static str, &'static str),
    #[doc(hidden)] pub emoji_family: Option<String>,
    #[doc(hidden)] pub font_smoothing: crate::FontSmoothing,
    #[doc(hidden)] pub text_tuning: crate::text::TextTuning,
    #[doc(hidden)] pub srgb_blend: bool,
    #[doc(hidden)] pub dither: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub vsync: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub present_mode: Option<rune_gpu::PresentMode>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub retain_large_damage: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub layer_cache_budget: Option<u64>,
    #[doc(hidden)] pub wheel_glide: bool,
    #[doc(hidden)] pub wheel_curve: crate::WheelCurve,
    #[doc(hidden)] pub wheel_line: Option<f32>,
    #[doc(hidden)] pub trackpad_scroll_multiplier: f32,
    #[doc(hidden)] pub trackpad_momentum: Option<bool>,
    #[doc(hidden)] pub scroll_physics: Option<crate::SharedScrollPhysics>,
    #[doc(hidden)] pub key_scroll: crate::KeyScroll,
    #[doc(hidden)] pub focus_reveal: crate::FocusReveal,
    #[doc(hidden)] pub in_window_popup_menus: bool,
    #[doc(hidden)] pub tab_visits_controls: bool,
    #[doc(hidden)] pub text_drag_and_drop: bool,
    #[doc(hidden)] pub max_native_materials: usize,
    #[doc(hidden)] pub blur_policy: crate::BlurPolicy,
    #[doc(hidden)] pub backdrop_blur_batching: crate::BackdropBlurBatching,
    #[doc(hidden)] pub virtual_row_cold_budget: (u64, usize),
    #[doc(hidden)] pub reveal_fps: f32,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub ambient_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub unfocused_period: Option<std::time::Duration>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub rest_after: std::time::Duration,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub prewarm_effects: crate::PrewarmEffects,
    #[cfg_attr(not(any(target_os = "android", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub prewarm_effects_explicit: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub prewarm_shaders: Vec<crate::ShaderSpec>,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub gpu_loss_policy: crate::GpuLossPolicy,
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub gpu_loss_latch: Option<std::sync::Arc<crate::render::loss_latch::GpuLossLatch>>,
    #[doc(hidden)] pub recover_panics: bool,
    #[doc(hidden)] pub capture_panic_location: bool,
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub owner_app_id: u64,
    #[doc(hidden)] pub color_scheme: crate::ColorScheme,
    #[doc(hidden)] pub modifier_keys: bool,
    #[doc(hidden)] pub media_keys: bool,
    #[doc(hidden)] pub keymap: Option<crate::Keymap>,
    #[doc(hidden)] pub app_id: Option<String>,
    #[doc(hidden)] pub live_peer_count: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    #[doc(hidden)] pub owner_shared: Option<std::sync::Arc<dyn std::any::Any + Send + Sync>>,
}

impl Default for SharedWindowDefaults {
    fn default() -> Self {
        Self {
            fonts: &[],
            families: ("", ""),
            emoji_family: None,
            font_smoothing: crate::FontSmoothing::default(),
            text_tuning: crate::text::TextTuning::DEFAULT,
            srgb_blend: true,
            dither: true,
            vsync: true,
            present_mode: None,
            retain_large_damage: false,
            layer_cache_budget: None,
            wheel_glide: true,
            wheel_curve: crate::WheelCurve::Chromium,
            wheel_line: None,
            trackpad_scroll_multiplier: 1.0,
            trackpad_momentum: None,
            scroll_physics: None,
            key_scroll: crate::KeyScroll::new(),
            focus_reveal: crate::FocusReveal::new(),
            in_window_popup_menus: false,
            tab_visits_controls: false,
            text_drag_and_drop: true,
            max_native_materials: rune_el::system_material::MAX_NATIVE_MATERIALS,
            blur_policy: crate::BlurPolicy::default(),
            backdrop_blur_batching: crate::BackdropBlurBatching::default(),
            virtual_row_cold_budget: (
                rune_el::memo::VIRTUAL_ROW_COLD_MAX_BYTES,
                rune_el::memo::VIRTUAL_ROW_COLD_MAX_ENTRIES,
            ),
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
            owner_app_id: 0,
            color_scheme: crate::ColorScheme::System,
            modifier_keys: false,
            media_keys: false,
            keymap: None,
            app_id: None,
            live_peer_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            owner_shared: None,
        }
    }
}

impl SharedWindowDefaults {
    #[doc(hidden)] pub fn from_app<S: 'static>(app: &crate::App<S>) -> Self {
        Self {
            fonts: app.spec.fonts,
            families: app.spec.families,
            emoji_family: app.runtime.emoji_family.clone(),
            font_smoothing: app.runtime.font_smoothing,
            text_tuning: app.runtime.text_tuning,
            srgb_blend: app.runtime.srgb_blend,
            dither: app.runtime.dither,
            vsync: app.vsync,
            present_mode: app.present_mode,
            retain_large_damage: app.retain_large_damage,
            layer_cache_budget: app.layer_cache_budget,
            wheel_glide: app.runtime.wheel_glide,
            wheel_curve: app.runtime.wheel_curve,
            wheel_line: app.runtime.wheel_line,
            trackpad_scroll_multiplier: app.runtime.trackpad_scroll_multiplier,
            trackpad_momentum: app.runtime.trackpad_momentum,
            scroll_physics: app.runtime.scroll_physics.clone(),
            key_scroll: app.runtime.key_scroll,
            focus_reveal: app.runtime.focus_reveal,
            in_window_popup_menus: app.runtime.in_window_popup_menus,
            tab_visits_controls: app.runtime.tab_visits_controls,
            text_drag_and_drop: app.runtime.text_drag_and_drop,
            max_native_materials: app.runtime.max_native_materials,
            blur_policy: app.runtime.blur_policy,
            backdrop_blur_batching: app.runtime.backdrop_blur_batching,
            virtual_row_cold_budget: app.runtime.virtual_row_cold_budget,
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
            owner_app_id: app.shared.core.id(),
            color_scheme: app.color_scheme,
            modifier_keys: app.runtime.modifier_keys,
            media_keys: app.runtime.media_keys,
            keymap: app.runtime.keymap.clone(),
            app_id: app.app_id.clone(),
            live_peer_count: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            owner_shared: Some(std::sync::Arc::new(std::sync::Arc::downgrade(&app.shared))),
        }
    }

    #[doc(hidden)]
    pub fn owner_shared_weak<S: 'static>(&self) -> Option<std::sync::Weak<crate::app::Shared<S>>> {
        let any: &dyn std::any::Any = self.owner_shared.as_deref()?;
        any.downcast_ref::<std::sync::Weak<crate::app::Shared<S>>>().cloned()
    }

    #[doc(hidden)]
    pub fn has_live_peers(&self) -> bool {
        self.live_peer_count.load(std::sync::atomic::Ordering::Acquire) > 0
    }
}

/// Keeps the shared live peer count incremented for its lifetime.
#[doc(hidden)]
pub struct SharedPeerGuard(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl SharedPeerGuard {
    #[doc(hidden)]
    pub fn new(count: &std::sync::Arc<std::sync::atomic::AtomicUsize>) -> Self {
        count.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self(std::sync::Arc::clone(count))
    }
}

impl Drop for SharedPeerGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}
