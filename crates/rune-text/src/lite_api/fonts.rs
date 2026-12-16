//! Font configuration, family/script/feature maps, and inert font-registration submodules.

use std::cmp::Ordering;
use std::collections::BTreeMap;

pub use super::fontdb::{blob, collection, woff2};
pub use super::locales as locale;
use super::locales::Script;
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
    pub fn add_static_font(_bytes: &'static [u8]) -> Vec<String> { Vec::new() }
    pub fn add_static_font_checked(_bytes: &'static [u8]) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn add_font_checked(_bytes: Arc<[u8]>) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn arrive_one(_raw: Vec<u8>) -> (Vec<String>, bool) { (Vec::new(), false) }
    pub fn arrive(_faces: Vec<Vec<u8>>) -> Vec<String> { Vec::new() }
}

pub mod on_demand {
    use std::ops::RangeInclusive;
    use std::sync::Arc;

    pub type FetchHook = Arc<dyn Fn(&str) + Send + Sync>;

    #[derive(Clone, Debug, PartialEq)]
    pub struct LazyFont {
        pub family: Option<String>,
        pub url: String,
        pub weight: Option<RangeInclusive<f32>>,
        pub italic: Option<bool>,
        pub unicode_ranges: Vec<RangeInclusive<u32>>,
    }

    impl LazyFont {
        pub fn for_family(family: impl Into<String>, url: impl Into<String>) -> Self {
            Self {
                family: Some(family.into()),
                url: url.into(),
                weight: None,
                italic: None,
                unicode_ranges: Vec::new(),
            }
        }
        pub fn for_ranges(
            url: impl Into<String>,
            ranges: impl IntoIterator<Item = RangeInclusive<u32>>,
        ) -> Self {
            Self {
                family: None,
                url: url.into(),
                weight: None,
                italic: None,
                unicode_ranges: ranges.into_iter().collect(),
            }
        }
        pub fn with_family(mut self, family: impl Into<String>) -> Self { self.family = Some(family.into()); self }
        pub fn with_weight(mut self, weight: f32) -> Self { self.weight = Some(weight..=weight); self }
        pub fn with_weight_range(mut self, range: RangeInclusive<f32>) -> Self { self.weight = Some(range); self }
        pub fn with_italic(mut self, italic: bool) -> Self { self.italic = Some(italic); self }
        pub fn with_unicode_ranges(mut self, ranges: impl IntoIterator<Item = RangeInclusive<u32>>) -> Self {
            self.unicode_ranges = ranges.into_iter().collect();
            self
        }
        pub fn matches_weight(&self, weight: f32) -> bool {
            self.weight.as_ref().is_none_or(|r| r.contains(&weight))
        }
        pub fn matches_italic(&self, italic: bool) -> bool {
            self.italic.is_none_or(|i| i == italic)
        }
        pub fn matches_char(&self, ch: char) -> bool {
            let cp = ch as u32;
            self.unicode_ranges.is_empty() || self.unicode_ranges.iter().any(|r| r.contains(&cp))
        }
    }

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

#[inline]
pub fn is_keyboard_symbol(ch: char) -> bool {
    matches!(ch, '⌘' | '⌥' | '⌃' | '⇧' | '⇪' | '⌫' | '⌦' | '⏎' | '↩' | '⇥' | '⇤' | '⎋' | '␣')
}

#[inline]
pub fn is_pictographic(ch: char) -> bool {
    matches!(ch as u32, 0x1F300..=0x1FAFF | 0x2600..=0x27BF)
}

pub fn normalize_emoji_family(family: Option<&str>) -> Option<String> {
    family.map(str::trim).filter(|s| !s.is_empty()).map(ToOwned::to_owned)
}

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

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ScriptTag([u8; 4]);

impl ScriptTag {
    pub const fn new(bytes: [u8; 4]) -> Self { Self(bytes) }
    pub fn parse(tag: &str) -> Option<Self> {
        let bytes = tag.trim().as_bytes();
        if bytes.len() != 4 || !bytes.iter().all(u8::is_ascii_alphanumeric) {
            return None;
        }
        Some(Self([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }
    pub const fn as_bytes(self) -> [u8; 4] { self.0 }
    pub fn to_script(self) -> Script { Script(self.0) }
}

impl From<[u8; 4]> for ScriptTag {
    fn from(b: [u8; 4]) -> Self { Self(b) }
}
impl From<&[u8; 4]> for ScriptTag {
    fn from(b: &[u8; 4]) -> Self { Self(*b) }
}
impl From<Script> for ScriptTag {
    fn from(s: Script) -> Self { Self(s.0) }
}

pub type ScriptFallbackMap = BTreeMap<[u8; 4], Vec<String>>;

pub fn parse_script_families(list: &str) -> Vec<String> {
    list.split(',')
        .map(|s| s.trim().trim_matches(|c| c == '"' || c == '\''))
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

pub fn build_script_map<S, F>(entries: impl IntoIterator<Item = (S, F)>) -> ScriptFallbackMap
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{
    let mut map = BTreeMap::new();
    for (script, fam) in entries {
        let list = parse_script_families(fam.as_ref());
        if !list.is_empty() {
            map.insert(script.into().as_bytes(), list);
        }
    }
    map
}

pub fn set_script_fonts<S, F>(_entries: impl IntoIterator<Item = (S, F)>)
where
    S: Into<ScriptTag>,
    F: AsRef<str>,
{}
pub fn clear_script_fonts() {}
pub fn choose_script_fallback(_script: ScriptTag, _family: Option<&str>) {}
pub fn choose_script_fallbacks(_map: ScriptFallbackMap) {}

pub type FamilyFeatureMap = BTreeMap<String, Vec<([u8; 4], u16)>>;

pub fn normalize_family_feature_key(family: &str) -> Option<String> {
    let trimmed = family.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_ascii_lowercase())
}

pub fn normalize_feature_list(features: impl IntoIterator<Item = ([u8; 4], u16)>) -> Vec<([u8; 4], u16)> {
    let mut map = BTreeMap::new();
    for (tag, val) in features {
        map.insert(tag, val);
    }
    map.into_iter().collect()
}

pub fn build_family_feature_map<F, C>(entries: impl IntoIterator<Item = (F, C)>) -> FamilyFeatureMap
where
    F: AsRef<str>,
    C: AsRef<str>,
{
    let mut map = BTreeMap::new();
    for (fam, css) in entries {
        if let Some(key) = normalize_family_feature_key(fam.as_ref()) {
            let feats = super::styles::parse_css_features(css.as_ref());
            if !feats.is_empty() {
                map.insert(key, feats);
            }
        }
    }
    map
}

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
