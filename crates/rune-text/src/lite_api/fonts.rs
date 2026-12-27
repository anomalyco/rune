//! Font configuration, family/script/feature maps, and inert font-registration submodules.

use std::cmp::Ordering;

pub use super::fontdb::{blob, collection, woff2};
pub use super::locales as locale;
pub use rune_text_types::font_types::TextEmojiFallback;
use super::paragraphs::TextLayout;

pub mod face_weights {
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct FaceWeights {
        pub family: &'static str,
        pub weight: f32,
        pub range: (f32, f32),
    }

    pub fn set_face_weights(_faces: &'static [FaceWeights]) {}

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn declared(_family: &str, _weight: f32) -> Option<(f32, f32)> {
        None
    }

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn warm_default_fonts() {}

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn warm_fonts(_fonts: &'static [&'static [u8]]) {}

    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    pub fn with_boot_async_system_fallbacks<R>(
        _waker: std::sync::Arc<dyn Fn() + Send + Sync>,
        f: impl FnOnce() -> R,
    ) -> R {
        f()
    }
}

pub mod full_faces {
    use std::sync::Arc;

    pub type EmbeddedInterFetcher = Arc<dyn Fn() + Send + Sync>;

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub const FILES: &[&str] = &["Inter-Regular.ttf", "Inter-Medium.ttf", "Inter-SemiBold.ttf"];

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn set_embedded_inter_fetcher(_hook: EmbeddedInterFetcher) {}

    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    pub fn embedded_inter() -> bool {
        false
    }

    pub fn add_font(_bytes: impl Into<Arc<[u8]>>) -> Vec<String> { Vec::new() }
    pub fn add_font_with(_bytes: impl Into<Arc<[u8]>>, _face: rune_text_types::font_types::FontFace) -> Vec<String> { Vec::new() }
    pub fn add_static_font(_bytes: &'static [u8]) -> Vec<String> { Vec::new() }
    pub fn add_static_font_with(_bytes: &'static [u8], _face: rune_text_types::font_types::FontFace) -> Vec<String> { Vec::new() }
    pub fn add_static_font_checked(_bytes: &'static [u8]) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn add_static_font_with_checked(_bytes: &'static [u8], _face: rune_text_types::font_types::FontFace) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn add_font_checked(_bytes: Arc<[u8]>) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn add_font_with_checked(_bytes: Arc<[u8]>, _face: rune_text_types::font_types::FontFace) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn arrive_one(_raw: Vec<u8>) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn arrive(_faces: Vec<Vec<u8>>) -> Vec<String> { Vec::new() }
}

pub mod on_demand {
    use std::ops::RangeInclusive;
    use std::sync::Arc;

    pub type FetchHook = Arc<dyn Fn(&str) + Send + Sync>;

    pub use rune_text_types::font_types::LazyFont;

    pub fn register_lazy_font(_family: impl Into<String>, _url: impl Into<String>) -> bool { false }
    pub fn register_lazy_font_for(
        _url: impl Into<String>,
        _ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
    ) -> bool {
        false
    }
    pub fn register_lazy_font_with(_font: LazyFont) -> bool { false }
    pub fn set_fetcher(_hook: FetchHook) {}
    pub fn complete_load(_url: &str, _bytes: Vec<u8>) -> bool { false }
    pub fn fail_load(_url: &str) {}
}

#[doc(hidden)]
pub mod platform_face {
    pub fn bump_generation() {}
}

pub mod system_fonts {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};

    static SYSTEM_FONTS: AtomicBool = AtomicBool::new(true);

    #[derive(Clone, Debug, PartialEq, Eq)]
    pub struct InstalledFamily {
        name: String,
    }

    impl InstalledFamily {
        pub fn name(&self) -> &str { &self.name }
        pub fn monospace(&self) -> bool { false }
        pub fn weights(&self) -> &[u16] { &[] }
        pub fn coverage(&self, _chars: &[char]) -> Option<usize> { None }
        pub fn maps(&self, _ch: char) -> Option<bool> { None }
    }

    pub fn installed_families() -> &'static [InstalledFamily] { &[] }
    pub fn family_coverage(_family: &str, _chars: &[char]) -> Option<usize> { None }
    pub fn family_maps(_family: &str, _ch: char) -> Option<bool> { None }
    pub fn prewarm_system_fonts() {}
    pub fn set_system_fonts(enabled: bool) { SYSTEM_FONTS.store(enabled, Ordering::Relaxed); }
    pub fn system_fonts_enabled() -> bool { SYSTEM_FONTS.load(Ordering::Relaxed) }
    pub fn system_font_files(_fragments: &[&str]) -> Vec<PathBuf> { Vec::new() }
}

pub fn compare_names(a: &str, b: &str) -> Ordering {
    a.to_ascii_lowercase().cmp(&b.to_ascii_lowercase()).then_with(|| a.cmp(b))
}

pub use rune_text_types::font_types::{is_keyboard_symbol, is_pictographic, normalize_emoji_family};

pub fn choose_families(_sans: &str, _mono: &str) {}
pub fn choose_emoji_family(_family: Option<&str>) {}
pub fn resolved_family_of(_layout: &TextLayout) -> Option<String> { None }
pub fn register_lazy_pua_fonts(_fonts: &'static [&'static [u8]]) {}
pub fn set_language(_tag: Option<&str>) {}

#[derive(Default)]
pub struct ThreadLanguageGuard;
impl ThreadLanguageGuard {
    pub fn new() -> Self { Self }
    pub fn set(&self, _tag: Option<&str>) {}
}
impl Drop for ThreadLanguageGuard {
    fn drop(&mut self) {}
}

pub use rune_text_types::font_types::{
    FamilyFeatureMap, FamilySizeAdjustMap, FontFace, ScriptFallbackMap, ScriptTag,
    build_family_feature_map, build_script_map, normalize_family_feature_key,
    normalize_family_size_adjust, normalize_feature_list, parse_script_families,
};

pub fn set_script_fonts<S, F>(_entries: impl IntoIterator<Item = (S, F)>)
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{}
pub fn clear_script_fonts() {}
pub fn choose_script_fallback(_script: ScriptTag, _family: Option<&str>) {}
pub fn choose_script_fallbacks(_map: ScriptFallbackMap) {}

pub fn set_family_features(_family: impl AsRef<str>, _css: impl AsRef<str>) {}
pub fn set_all_family_features<F, C>(_entries: impl IntoIterator<Item = (F, C)>)
where
    F: AsRef<str>,
    C: AsRef<str>,
{}
pub fn clear_family_features() {}
pub fn choose_family_features(_family: &str, _css: Option<&str>) {}
pub fn choose_family_feature_list(_family: &str, _features: &[([u8; 4], u16)]) {}
pub fn choose_all_family_features(_map: FamilyFeatureMap) {}

pub fn set_family_size_adjust(_family: impl AsRef<str>, _factor: f32) {}
pub fn clear_family_size_adjust() {}
pub fn choose_family_size_adjust(_family: &str, _factor: Option<f32>) {}
pub fn choose_all_family_size_adjust(_map: FamilySizeAdjustMap) {}
