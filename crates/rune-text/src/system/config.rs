//! Per-instance [`FontConfig`] for isolated [`TextSystem`] construction without mutating
//! process-wide font, system-font, family, language, or measurement state.

use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use parley::fontique::{Collection as ParleyCollection, CollectionOptions, Language, SourceCache};

use crate::fonts::blob::FontBlob as Blob;
use crate::fonts::collection::FontCollection as Collection;

use crate::fonts::aliases::FamilyAliases;
use crate::fonts::default_fonts;
use crate::fonts::face_weights;
use crate::fonts::families::normalize_emoji_family;
use crate::fonts::family_features::{FamilyFeatureMap, normalize_family_feature_key, normalize_feature_list};
use crate::fonts::script_fonts::{ScriptFallbackMap, ScriptTag, parse_script_families};
use crate::fonts::system_fonts::LoadedFiles;
use crate::{TextMeasurer, TextSystem};

#[derive(Clone)]
enum FontData {
    Static(&'static [u8]),
    Owned(Arc<[u8]>),
}

/// Per-instance font and measurement configuration passed to [`TextSystem::with_config`].
///
/// A [`TextSystem`] created via [`TextSystem::with_config`] is **isolated**:
/// - It owns a private font collection (never shares the process-wide default collection).
/// - Constructing it or mutating its families, emoji family, script fallbacks, language, or
///   measurer never writes to process-wide or thread-local measurement defaults (`FONTS`,
///   `THREAD_FONTS`, or [`crate::set_system_fonts`]).
/// - It does not adopt later process-wide `add_font`, `set_language`, `set_script_fonts`, or
///   `Tx::set_font_families` broadcasts from other runtimes.
/// - Disabling OS font discovery with [`Self::system_fonts`]`(false)` applies strictly to this
///   instance, allowing concurrent runtimes or parallel tests with different font policies in one
///   process.
///
/// ```
/// use rune_text::{FontConfig, TextSystem};
///
/// let isolated = TextSystem::with_config(
///     FontConfig::new()
///         .families("Inter", "ui-monospace")
///         .system_fonts(false),
/// );
/// assert!(isolated.is_isolated());
/// assert!(!isolated.system_fonts_allowed());
/// ```
#[derive(Clone)]
pub struct FontConfig {
    fonts: Vec<FontData>,
    lazy_pua_fonts: Vec<&'static [u8]>,
    bundled_fonts: Option<bool>,
    sans: String,
    mono: String,
    system_fonts: Option<bool>,
    emoji_family: Option<String>,
    script_fallbacks: ScriptFallbackMap,
    family_features: FamilyFeatureMap,
    language: Option<Language>,
    measurer: Option<Rc<dyn TextMeasurer>>,
}

impl Default for FontConfig {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Debug for FontConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontConfig")
            .field("font_count", &self.fonts.len())
            .field("lazy_pua_font_count", &self.lazy_pua_fonts.len())
            .field("bundled_fonts", &self.bundled_fonts)
            .field("sans", &self.sans)
            .field("mono", &self.mono)
            .field("system_fonts", &self.system_fonts)
            .field("emoji_family", &self.emoji_family)
            .field("script_fallbacks", &self.script_fallbacks)
            .field("family_features", &self.family_features)
            .field("language", &self.language)
            .field("has_measurer", &self.measurer.is_some())
            .finish()
    }
}

impl FontConfig {
    /// Creates a default per-instance configuration (`sans = "Inter"`, `mono = "ui-monospace"`,
    /// bundled default fonts enabled when no custom fonts are added, system fonts inheriting
    /// [`crate::system_fonts_enabled`]).
    pub fn new() -> Self {
        Self {
            fonts: Vec::new(),
            lazy_pua_fonts: Vec::new(),
            bundled_fonts: None,
            sans: "Inter".to_owned(),
            mono: "ui-monospace".to_owned(),
            system_fonts: None,
            emoji_family: None,
            script_fallbacks: ScriptFallbackMap::new(),
            family_features: FamilyFeatureMap::new(),
            language: None,
            measurer: None,
        }
    }

    /// Appends static embedded font slices (TTF, OTF, TTC, WOFF2, or variable fonts).
    ///
    /// Unless [`Self::bundled_fonts`] is explicitly set to `true`, supplying one or more custom
    /// fonts replaces the built-in default faces (matching [`TextSystem::new`]).
    pub fn fonts(mut self, fonts: &[&'static [u8]]) -> Self {
        self.fonts.extend(fonts.iter().copied().map(FontData::Static));
        self
    }

    /// Appends owned or shared font bytes (TTF, OTF, TTC, WOFF2, or variable font).
    pub fn with_font(mut self, bytes: impl Into<Arc<[u8]>>) -> Self {
        let arc = bytes.into();
        if !arc.is_empty() {
            self.fonts.push(FontData::Owned(arc));
        }
        self
    }

    /// Defers static embedded Private Use Area (PUA) font slices (such as Nerd Font icon faces)
    /// until shaping first encounters a PUA codepoint (`U+E000..=U+F8FF`, `U+F0000..=U+FFFFD`, or
    /// `U+100000..=U+10FFFD`), keeping them unloaded and zero-copy until needed.
    pub fn lazy_pua_fonts(mut self, fonts: &[&'static [u8]]) -> Self {
        self.lazy_pua_fonts.extend(fonts.iter().copied().filter(|b| !b.is_empty()));
        self
    }

    /// Explicitly enables (`true`) or disables (`false`) registering Rune's bundled default faces.
    ///
    /// When unset (default), bundled faces are registered only if no custom fonts were added.
    pub fn bundled_fonts(mut self, enabled: bool) -> Self {
        self.bundled_fonts = Some(enabled);
        self
    }

    /// Sets the CSS family lists for the `Family::Sans` and `Family::Mono` slots.
    pub fn families(mut self, sans: impl Into<String>, mono: impl Into<String>) -> Self {
        self.sans = sans.into();
        self.mono = mono.into();
        self
    }

    /// Overrides OS system-font discovery for this instance without mutating process-wide
    /// [`crate::set_system_fonts`].
    ///
    /// Note: if the process has already disabled system fonts globally via
    /// `set_system_fonts(false)` or `RUNE_SYSTEM_FONTS=off`, platform discovery helpers remain
    /// gated off.
    pub fn system_fonts(mut self, enabled: bool) -> Self {
        self.system_fonts = Some(enabled);
        self
    }

    /// Sets an opt-in preferred emoji font family (or CSS family list) for this instance.
    pub fn emoji_family(mut self, family: impl AsRef<str>) -> Self {
        self.emoji_family = normalize_emoji_family(Some(family.as_ref()));
        self
    }

    /// Registers a per-script fallback family list (ISO 15924 tag) for this instance.
    pub fn script_fallback(mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> Self {
        let key = script.into().as_bytes();
        let names = parse_script_families(family.as_ref());
        if names.is_empty() {
            self.script_fallbacks.remove(&key);
        } else {
            self.script_fallbacks.insert(key, names);
        }
        self
    }

    /// Registers default OpenType features (CSS `font-feature-settings`) for `family` on this
    /// instance. Features apply only to runs shaped with a face of `family` and layer under
    /// explicit style, element, and span features.
    pub fn family_features(self, family: impl AsRef<str>, css: impl AsRef<str>) -> Self {
        let feats = crate::layout::span::parse_css_features(css.as_ref());
        self.family_feature_list(family, feats)
    }

    /// Registers default OpenType `(tag, value)` features for `family` on this instance.
    pub fn family_feature_list(
        mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> Self {
        if let Some(key) = normalize_family_feature_key(family.as_ref()) {
            let feats = normalize_feature_list(features);
            if feats.is_empty() {
                self.family_features.remove(&key);
            } else {
                self.family_features.insert(key, feats);
            }
        }
        self
    }

    /// Sets the BCP 47 shaping/fallback language tag for this instance (e.g. `"ja"`, `"zh-Hans"`).
    /// Unparseable tags are ignored.
    pub fn language(mut self, tag: impl AsRef<str>) -> Self {
        self.language = Language::parse(tag.as_ref()).ok();
        self
    }

    /// Attaches a pluggable [`TextMeasurer`] to the constructed [`TextSystem`].
    pub fn measurer(mut self, measurer: Rc<dyn TextMeasurer>) -> Self {
        self.measurer = Some(measurer);
        self
    }

    /// Configured `Family::Sans` family list.
    #[inline]
    pub fn sans(&self) -> &str {
        &self.sans
    }

    /// Configured `Family::Mono` family list.
    #[inline]
    pub fn mono(&self) -> &str {
        &self.mono
    }

    /// Explicit per-instance system-font override, if set.
    #[inline]
    pub fn system_fonts_override(&self) -> Option<bool> {
        self.system_fonts
    }

    /// Whether a pluggable [`TextMeasurer`] is attached to this configuration.
    #[inline]
    pub fn has_measurer(&self) -> bool {
        self.measurer.is_some()
    }
}

impl TextSystem {
    /// Builds an isolated [`TextSystem`] configured strictly by `config`, with its own private
    /// font collection and zero mutation of process-wide or thread-local font/measurement state.
    pub fn with_config(config: FontConfig) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);
        #[cfg(all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries")))]
        crate::segmenter::install();

        let mut collection = Collection::new_for_parley_sync();
        let mut family_aliases = FamilyAliases::default();
        let mut registered = Vec::new();
        let include_bundled = config.bundled_fonts.unwrap_or(config.fonts.is_empty());

        for font in &config.fonts {
            let mut added = match font {
                FontData::Static(bytes) => face_weights::register(&mut collection, &mut family_aliases, bytes),
                FontData::Owned(arc) => {
                    let blob = Blob::from_arc_slice(Arc::clone(arc));
                    face_weights::register_blob(&mut collection, &mut family_aliases, blob, arc.as_ref())
                }
            };
            added.sort_unstable();
            registered.extend(added);
        }

        if include_bundled {
            registered.extend(default_fonts::register_bundled_fonts(
                &mut collection,
                &mut family_aliases,
            ));
        }

        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        crate::fonts::platform_face::register(&mut collection);

        let mut parley_collection =
            ParleyCollection::new(CollectionOptions { shared: false, system_fonts: false });
        super::fonts::apply_ops_to_parley(&mut parley_collection, collection.take_pending_ops());
        let is_default_fonts = config.fonts.is_empty() && include_bundled && config.sans == "Inter" && config.mono == "ui-monospace";
        let mut text = Self::finish_new_configured(
            collection,
            parley_collection,
            SourceCache::default(),
            registered,
            family_aliases,
            LoadedFiles::new(),
            None,
            (&config.sans, &config.mono),
            is_default_fonts,
            true,
            config.system_fonts,
            config.script_fallbacks,
            config.family_features,
            config.language,
            config.emoji_family,
            config.measurer,
        );
        if !config.lazy_pua_fonts.is_empty() {
            let mut state = crate::fonts::lazy_pua::LazyPuaState::Idle;
            let _effect = crate::fonts::lazy_pua::step(
                &mut state,
                crate::fonts::lazy_pua::LazyPuaEvent::Register(&config.lazy_pua_fonts),
            );
            text.local_lazy_pua = Some(Box::new(state));
        }
        text.load_installed(&config.sans);
        text.load_installed(&config.mono);
        text.sync_cjk_fallbacks();
        text.load_slot_fallbacks();
        text.sync_fonts_gauge();
        text
    }

    /// Registers font bytes (TTF, OTF, TTC, WOFF2, or variable font) into this `TextSystem`'s collection,
    /// returning the registered family names in registration order without mutating process-wide
    /// measurement or epoch state. On an isolated instance built via [`Self::with_config`], the
    /// collection is private; on a [`Self::new`] instance backed by a shared default or cached
    /// custom font store, the registered faces are visible to sibling `TextSystem`s sharing that
    /// same collection.
    #[inline]
    pub fn add_font_bytes(&mut self, bytes: impl Into<Arc<[u8]>>) -> Vec<String> {
        self.add_font_bytes_inner(bytes.into())
    }

    /// Registers static embedded font bytes (`&'static [u8]`) into this `TextSystem`'s collection
    /// with zero heap copy for raw SFNT (TTF, OTF, TTC, or variable font) slices, returning the
    /// registered family names in registration order without mutating process-wide measurement or
    /// epoch state.
    pub fn add_static_font_bytes(&mut self, bytes: &'static [u8]) -> Vec<String> {
        let Some(blob) = crate::fonts::woff2::normalize_static_font(bytes) else {
            return Vec::new();
        };
        self.register_local_blob(blob)
    }

    fn add_font_bytes_inner(&mut self, bytes: Arc<[u8]>) -> Vec<String> {
        let Some(arc) =
            crate::fonts::woff2::decode_if_woff2(bytes, crate::fonts::full_faces::MAX_FONT_BYTES)
        else {
            return Vec::new();
        };
        self.register_local_blob(Blob::from_arc_slice(arc))
    }

    fn register_local_blob(&mut self, blob: Blob) -> Vec<String> {
        let ids = face_weights::register_blob_normalized(
            &mut self.fonts,
            &mut self.family_aliases,
            blob,
        );
        let mut names = Vec::with_capacity(ids.len());
        for id in ids {
            if !self.fallbacks.own_families.contains(&id) {
                self.fallbacks.own_families.push(id);
            }
            if let Some(name) = self.fonts.family_name(id) {
                let owned = name.to_string();
                if !names.contains(&owned) {
                    names.push(owned);
                }
            }
        }
        if !names.is_empty() {
            if let Some(shared) = &self.shared_fonts {
                shared.bump_mutation_epoch();
            }
            self.fallbacks.clear_color_family_cache();
            self.sync_cjk_fallbacks();
            self.drop_shaped();
            self.sync_fonts_gauge();
        }
        names
    }

    /// Whether this `TextSystem` was built isolated via [`Self::with_config`].
    #[inline]
    pub fn is_isolated(&self) -> bool {
        self.isolated
    }

    /// Whether OS system-font discovery is permitted for this `TextSystem` instance.
    #[inline]
    pub fn system_fonts_allowed(&self) -> bool {
        self.allows_system_fonts()
    }

    #[inline]
    pub(crate) fn allows_system_fonts(&self) -> bool {
        match self.system_fonts {
            Some(false) => false,
            Some(true) | None => crate::system_fonts_enabled(),
        }
    }
}