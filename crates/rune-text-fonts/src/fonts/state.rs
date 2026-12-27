//! Encapsulated font state for [`crate::TextSystem`]: font collection, family slots, aliases,
//! loaded files, shared store handles, per-script fallbacks, per-family OpenType features,
//! tracking/hidden-axis caches, deferred PUA/on-demand font tracking, and pending invalidation
//! effects consumed by [`crate::TextSystem`].

use std::collections::HashSet;
use std::{rc::Rc, sync::Arc};

use rune_core::HashMap as FxHashMap;
use rune_core::tok::Family;
use rune_text_types::engine_types::Variation;

pub use super::active_ids::ActiveFamilyIdCache;
use super::aliases::FamilyAliases;
use super::blob::FontBlob as Blob;
use super::collection::{FamilyId, FontCollection as Collection, MatchedFace};
use super::css::FontFamilyName;
use super::face_weights;
use super::family_features::FamilyFeatureMap;
use super::hidden_axes::hidden_axes;
use super::lazy_pua::LazyPuaState;
use super::locale::{
    Attributes, FontStyle as RuneFontStyle, FontWeight as RuneFontWeight,
    FontWidth as RuneFontWidth, Language,
};
#[cfg(all(
    all(target_arch = "wasm32", target_os = "unknown"),
    feature = "web-browser"
))]
use super::platform_face;
use super::script_fonts::ScriptFallbackMap;
use super::shared_fonts::SharedCollectionState;
use super::system_fonts::{self, LoadedFiles, family_list, named_list};
use super::system_weight;
use super::trak::{Trak, Traks, font_trak};

type PrimaryExtentsStamp = ((u64, u64), u64, usize, usize, u64, u64, u32);

fn insert_primary<V>(map: &mut FxHashMap<(Family, u32, bool), V>, key: (Family, u32, bool), val: V) {
    let at_cap = map.len() >= 256;
    match map.entry(key) {
        std::collections::hash_map::Entry::Occupied(occ) => *occ.into_mut() = val,
        std::collections::hash_map::Entry::Vacant(vac) if !at_cap => { vac.insert(val); }
        std::collections::hash_map::Entry::Vacant(_) => { map.clear(); map.insert(key, val); }
    }
}

/// Shaped-layout invalidation requested by a [`FontState`] mutation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FontInvalidation {
    #[default]
    None,
    /// Additive system fallback registration: clear non-paragraph shaped caches and extend
    /// `fallback_chain` while retaining `paragraphs`.
    SystemFallback,
    /// Full font, family, feature, script, or language change: clear every shaped cache including
    /// `paragraphs`.
    DropAll,
}

impl FontInvalidation {
    #[inline]
    fn merge(&mut self, next: Self) {
        *self = match (*self, next) {
            (Self::DropAll, _) | (_, Self::DropAll) => Self::DropAll,
            (Self::SystemFallback, _) | (_, Self::SystemFallback) => Self::SystemFallback,
            (Self::None, Self::None) => Self::None,
        };
    }
}

/// Deferred side effects recorded by [`FontState`] mutators for [`crate::TextSystem`] to apply.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[must_use]
pub struct FontEffects {
    pub invalidation: FontInvalidation,
    pub sync_gauge: bool,
}

impl FontEffects {
    #[inline]
    pub fn is_empty(self) -> bool {
        self.invalidation == FontInvalidation::None && !self.sync_gauge
    }
}

/// Owned font collection, slot configuration, fallback discovery, and font-side metadata state.
///
/// The public `sans` and `mono` slot strings stay directly on [`crate::TextSystem`] as the single
/// source of truth and are passed by reference into the methods that read or update them.
#[doc(hidden)]
pub struct FontState {
    pub fonts: Collection,
    /// The slots' families as named; `sans` and `mono` are the lists text asks for.
    pub families: (String, String),
    /// The `choose_families` change these slots follow.
    pub chosen: u64,
    /// The language text shapes in, and the `set_language` change it follows.
    pub language: Option<Language>,
    pub language_epoch: u64,
    /// How many of the faces a web app adds after its first frame it registered (`full_faces`).
    pub faces_taken: usize,
    /// Whether this text system has the bundled cut-Inter fallback faces registered (cleared once
    /// full or app-supplied `"Inter"` faces replace them via `full_faces`).
    pub has_embedded_inter: bool,
    /// Optional per-instance embedded-Inter demand latch for parallel native unit tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub local_embedded_inter: Option<Arc<super::full_faces::EmbeddedInterDemand>>,
    /// Browser `document.fonts` generation last observed on `wasm32` (`platform_face`).
    #[cfg(all(
        all(target_arch = "wasm32", target_os = "unknown"),
        feature = "web-browser"
    ))]
    pub platform_font_gen: u32,
    pub symbol_families: Vec<&'static str>,
    /// The colour emoji family among `symbol_families`.
    pub emoji: Option<&'static str>,
    /// Opt-in app-preferred emoji family (`set_emoji_family`), tried ahead of selected
    /// active-stack colour fonts and the lazily loaded system `emoji` family on `Route::Emoji`.
    pub preferred_emoji: Option<String>,
    pub text_emoji_fallback: super::fallback::TextEmojiFallback,
    /// Opt-in per-script fallback families (`set_script_fallback`, `set_script_fonts`),
    /// tried after a run's own families and before mono-script, symbol, math, and system fallbacks.
    pub script_fallbacks: ScriptFallbackMap,
    /// The `set_script_fonts` / `choose_script_fallback` epoch this text system last followed.
    pub script_fonts_epoch: u64,
    /// Per-font-family default OpenType features (`set_family_features`),
    /// scoped strictly to runs resolved to each matching family.
    pub family_features: FamilyFeatureMap,
    /// Precomputed 64-bit hash of `family_features` (`0` when empty, keeping plain keys unchanged).
    pub family_features_hash: u64,
    /// The `set_family_features` / `choose_family_features` epoch this text system last followed.
    pub family_features_epoch: u64,
    /// Predicted primary font's per-family default OpenType features per `(Family, weight, italic)`.
    pub primary_family_features:
        FxHashMap<(Family, u32, bool), Option<Rc<[([u8; 4], u16)]>>>,
    /// Resolved font face `(blob_id, face_index)` -> per-family default OpenType features cache.
    pub family_feature_blobs: FxHashMap<(u64, u32), Option<Rc<[([u8; 4], u16)]>>>,
    /// The installed math families, once a text has needed them.
    pub math: Option<Vec<&'static str>>,
    /// The installed monospace families with Arabic and Hebrew (`fallback::MONO_SCRIPT_FAMILIES`),
    /// once a text has needed them: code keeps its columns in those scripts too.
    pub mono_scripts: Option<Vec<&'static str>>,
    /// The installed `Family::SystemMono` families, once a text has needed them.
    pub system_mono: Option<Vec<String>>,
    /// Monotonic counter bumped whenever `system_mono` is updated (including sync-primary fallback).
    pub system_mono_epoch: u64,
    /// Whether the sans (`[0]`) or mono (`[1]`) slot names `ui-monospace` (see `family_list`).
    pub slot_system_mono: [bool; 2],
    /// Bit `i` is set once `fallback::SCRIPT_FONTS[i]` has been looked up.
    pub scripts: u64,
    pub font_files: LoadedFiles,
    /// Per-instance lock-free snapshot cache for [`LoadedFiles::family_ids_cached`].
    loaded_family_ids: (u64, usize, Option<Arc<[FamilyId]>>),
    /// Shared mutation coordinator when this text system shares the default font collection.
    pub shared_fonts: Option<Arc<SharedCollectionState>>,
    /// The system fonts looked up so far, and the app's own (`load_fallbacks`).
    pub fallbacks: system_fonts::Fallbacks,
    /// The loaded system faces' families, for the face DirectWrite picks (`system_weight`).
    pub system_faces: system_weight::Faces,
    /// Localized and alternate family-name aliases mapping into `self.fonts`.
    pub family_aliases: FamilyAliases,
    /// Installed families looked up by name (`load_installed`), lowercase.
    pub installed: HashSet<String>,
    /// Lowercase named families with an in-flight async `InstalledFamily` worker lookup.
    pub pending_installed: HashSet<String>,
    /// Raw CSS family lists already resolved by `load_installed` (non-emoji mode).
    pub installed_lists: HashSet<String>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub installed_list_parses: u32,
    pub fonts_gauge: procwatch::Lease,
    pub traks: Traks,
    /// The `trak` table of the first font of a family slot at a weight, upright or italic.
    pub primary_traks: FxHashMap<(Family, u32, bool), Option<Rc<Trak>>>,
    /// The hidden-axis coordinates (`hidden_axes`) of the same first font.
    pub primary_axes: FxHashMap<(Family, u32, bool), Rc<[Variation]>>,
    /// The ascent and descent per em of the same first font, validated against collection & slot state.
    pub primary_extents: FxHashMap<(Family, u32, bool), Option<(f32, f32)>>,
    primary_extents_stamp: PrimaryExtentsStamp,
    primary_extents_slots: (String, String),
    primary_extents_sys_mono: Vec<String>,
    #[cfg(any(test, feature = "test-hooks"))]
    pub primary_extents_hits: u32,
    #[cfg(any(test, feature = "test-hooks"))]
    pub primary_extents_misses: u32,
    /// When `true` (`TextSystem::with_config`), never reads or mutates global font/measurement state.
    pub isolated: bool,
    /// Optional per-instance deferred PUA font state (`FontConfig::lazy_pua_fonts`).
    pub local_lazy_pua: Option<Box<LazyPuaState>>,
    /// The `register_lazy_pua_fonts` epoch this text system last observed.
    pub lazy_pua_reg_epoch: u64,
    /// Optional per-instance on-demand font state for isolated unit tests.
    #[cfg(any(test, feature = "test-hooks"))]
    pub local_on_demand: Option<Box<super::on_demand::LocalOnDemand>>,
    /// The `on_demand::reg_epoch` this text system last observed.
    pub on_demand_reg_epoch: u64,
    /// The `on_demand::fallback_epoch` this text system last observed.
    pub on_demand_fallback_epoch: u64,
    /// Optional per-instance OS system-font discovery override (`None` inherits process switch).
    pub system_fonts: Option<bool>,
    /// Whether any layout shaped in the current `shaped_epoch` produced a `.notdef` glyph or
    /// deferred an async fallback lookup. Synchronous fallback registration only invalidates
    /// earlier shaped caches and advances `shaped_epoch` when this is set.
    pub has_unresolved_fallback: bool,
    /// Whether any lent view/setup `measure::with_text` call observed an unresolved fallback.
    /// Intentionally kept across `drop_shaped` and `invalidate_for_system_fallback` so the runtime
    /// still rebuilds `view()` after `follow_async_fallbacks()` drains arrived faces.
    pub measured_unresolved_fallback: bool,
    /// Cached resolved active `FamilyId` slices for fallback coverage checks.
    pub active_ids: ActiveFamilyIdCache,
    /// Monotonic counter bumped on every font invalidation so `active_ids` drops stale entries.
    pub invalidation_epoch: u64,
    pending_effects: FontEffects,
}

impl FontState {
    /// Builds an unallocated placeholder [`FontState`] matching `TextSystem::empty()`.
    pub fn empty() -> Self {
        Self {
            fonts: Collection::new(),
            families: (String::new(), String::new()),
            chosen: 0,
            language: None,
            language_epoch: 0,
            faces_taken: 0,
            has_embedded_inter: false,
            #[cfg(any(test, feature = "test-hooks"))]
            local_embedded_inter: None,
            #[cfg(all(
                all(target_arch = "wasm32", target_os = "unknown"),
                feature = "web-browser"
            ))]
            platform_font_gen: platform_face::generation(),
            symbol_families: Vec::new(),
            emoji: None,
            preferred_emoji: None,
            text_emoji_fallback: super::fallback::TextEmojiFallback::Text,
            script_fallbacks: std::collections::BTreeMap::new(),
            script_fonts_epoch: 0,
            family_features: std::collections::BTreeMap::new(),
            family_features_hash: 0,
            family_features_epoch: 0,
            primary_family_features: Default::default(),
            family_feature_blobs: Default::default(),
            math: None,
            mono_scripts: None,
            system_mono: None,
            system_mono_epoch: 0,
            slot_system_mono: [false; 2],
            scripts: 0,
            font_files: LoadedFiles::new(),
            loaded_family_ids: (0, 0, None),
            shared_fonts: None,
            fallbacks: system_fonts::Fallbacks::default(),
            system_faces: Default::default(),
            family_aliases: Default::default(),
            installed: Default::default(),
            pending_installed: Default::default(),
            installed_lists: Default::default(),
            #[cfg(any(test, feature = "test-hooks"))]
            installed_list_parses: 0,
            fonts_gauge: procwatch::Lease::empty(&super::FONTS_GAUGE),
            traks: Traks::new(),
            primary_traks: Default::default(),
            primary_axes: Default::default(),
            primary_extents: Default::default(),
            primary_extents_stamp: ((0, 0), 0, 0, 0, 0, 0, 0),
            primary_extents_slots: (String::new(), String::new()),
            primary_extents_sys_mono: Vec::new(),
            #[cfg(any(test, feature = "test-hooks"))]
            primary_extents_hits: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            primary_extents_misses: 0,
            isolated: false,
            local_lazy_pua: None,
            lazy_pua_reg_epoch: 0,
            #[cfg(any(test, feature = "test-hooks"))]
            local_on_demand: None,
            on_demand_reg_epoch: 0,
            on_demand_fallback_epoch: 0,
            system_fonts: None,
            has_unresolved_fallback: false,
            measured_unresolved_fallback: false,
            active_ids: ActiveFamilyIdCache::default(),
            invalidation_epoch: 0,
            pending_effects: FontEffects::default(),
        }
    }

    #[inline]
    pub fn take_effects(&mut self) -> FontEffects {
        std::mem::take(&mut self.pending_effects)
    }

    #[inline]
    pub fn clear_pending_invalidation(&mut self) {
        self.pending_effects.invalidation = FontInvalidation::None;
    }

    #[inline]
    pub fn clear_primary_caches(&mut self) {
        self.primary_traks.clear();
        self.primary_axes.clear();
        self.primary_extents.clear();
        self.primary_family_features.clear();
        self.family_feature_blobs.clear();
    }

    pub fn release_primary_caches(&mut self) {
        self.primary_traks = Default::default();
        self.primary_axes = Default::default();
        self.primary_extents = Default::default();
        self.primary_extents_slots = (String::new(), String::new());
        self.primary_extents_sys_mono = Vec::new();
        self.primary_family_features = Default::default();
        self.family_feature_blobs = Default::default();
        self.active_ids.clear();
        self.loaded_family_ids = (0, 0, None);
        self.sync_fonts_gauge();
    }

    /// Borrows the font collection alongside the cached sorted, deduplicated system-font
    /// `FamilyId` slice without locking or allocating in the steady state.
    #[inline]
    pub fn fonts_and_loaded_family_ids(&mut self) -> (&Collection, &[FamilyId]) {
        (&self.fonts, self.font_files.family_ids_cached(&mut self.loaded_family_ids))
    }

    pub fn drop_shaped(&mut self) {
        self.has_unresolved_fallback = false;
        self.fallbacks.clear_unresolved_chars();
        self.clear_primary_caches();
        self.invalidation_epoch = self.invalidation_epoch.wrapping_add(1);
        self.pending_effects
            .invalidation
            .merge(FontInvalidation::DropAll);
    }

    pub fn invalidate_for_system_fallback(&mut self) {
        self.note_sync_fallback_resolved();
        self.clear_for_system_fallback();
    }

    fn clear_for_system_fallback(&mut self) {
        self.has_unresolved_fallback = false;
        self.clear_primary_caches();
        self.invalidation_epoch = self.invalidation_epoch.wrapping_add(1);
        self.pending_effects
            .invalidation
            .merge(FontInvalidation::SystemFallback);
    }

    /// Whether any layout still has an unresolved fallback or an in-flight async named-family
    /// lookup.
    #[inline]
    pub fn has_unresolved_or_pending_fallback(&self) -> bool {
        self.has_unresolved_fallback || !self.pending_installed.is_empty()
    }

    /// Removes `name` (lowercased) from [`Self::pending_installed`] once its async
    /// `InstalledFamily` lookup finishes (with faces, empty, or aborted).
    pub fn clear_pending_installed(&mut self, name: &str) {
        if !self.pending_installed.is_empty() {
            super::aliases::with_lowercase(name, |lower| {
                self.pending_installed.remove(lower);
            });
        }
    }

    /// Holds newly enqueued async fallback jobs in flight without spawning the background worker
    /// so tests can inject staggered or empty results deterministically.
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn set_defer_async_fallbacks_for_test(&mut self, defer: bool) {
        #[cfg(not(target_arch = "wasm32"))]
        { self.fallbacks.async_load.defer_jobs_for_test = defer; }
        #[cfg(target_arch = "wasm32")]
        let _ = defer;
    }

    pub fn drop_shaped_if_unresolved(&mut self) {
        self.note_sync_fallback_resolved();
        if self.has_unresolved_or_pending_fallback() {
            self.clear_for_system_fallback();
        }
        self.sync_fonts_gauge();
    }

    #[inline]
    pub fn sync_fonts_gauge(&mut self) {
        self.pending_effects.sync_gauge = true;
    }

    #[inline]
    pub fn allows_system_fonts(&self) -> bool {
        match self.system_fonts {
            Some(false) => false,
            Some(true) | None => system_fonts::system_fonts_enabled(),
        }
    }

    /// Loads the installed families CSS family list `list` names that aren't registered, by name.
    pub fn load_installed(&mut self, slot: (&str, &str), list: &str) {
        self.load_installed_maybe_async(slot, list, false);
    }

    /// Loads any installed system font families named by `list` for preferred emoji resolution.
    pub fn load_installed_emoji(&mut self, slot: (&str, &str), list: &str) {
        self.load_installed_maybe_async(slot, list, true);
    }

    /// The installed `Family::SystemMono` families, loading them the first time.
    pub fn system_mono(&mut self) -> &[String] {
        self.load_system_mono_maybe_async()
    }

    pub fn sync_active_ids(&mut self, slot: (&str, &str)) {
        let collection_identity = self.fonts.cache_identity();
        let collection_families = self.fonts.family_count();
        let full_faces_count = if self.isolated {
            self.faces_taken
        } else {
            super::full_faces::count()
        };
        let math = self.math.as_deref().unwrap_or(&[]);
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        let lazy_pua_key = (
            self.faces_taken,
            if self.isolated {
                self.local_lazy_pua
                    .as_deref()
                    .map_or(0, |s| s.families().len() as u64)
            } else {
                super::lazy_pua::materialized_epoch()
            },
        );
        let shared_epoch = self
            .shared_fonts
            .as_deref()
            .map_or(0, |s| s.mutation_epoch());
        self.active_ids.sync(
            slot.0,
            slot.1,
            system,
            &self.symbol_families,
            math,
            mono_scripts,
            self.family_aliases.len(),
            self.invalidation_epoch,
            shared_epoch,
            self.font_files.len(),
            collection_identity,
            collection_families,
            full_faces_count,
            self.emoji,
            lazy_pua_key,
        );
    }

    #[inline]
    fn ensure_bundled_inter_for_weight(&mut self, weight: f32) {
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
        ))]
        {
            let has_overrides = face_weights::has_declared();
            self.ensure_bundled_inter_for_weight_with(
                weight,
                has_overrides,
                face_weights::declared_snapshot,
            );
        }
        #[cfg(not(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
        )))]
        let _ = weight;
    }

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(any(test, feature = "test-hooks"), feature = "embedded-sans"),
    ))]
    #[inline]
    pub fn ensure_bundled_inter_for_weight_with(
        &mut self,
        weight: f32,
        has_overrides: bool,
        faces: impl FnOnce() -> &'static [face_weights::FaceWeights],
    ) {
        if !has_overrides && (!weight.is_finite() || weight <= 400.0) {
            return;
        }
        let Some(shared) = self.shared_fonts.as_ref() else {
            return;
        };
        let needed = super::default_fonts::BundledInterMask::for_weight(weight, has_overrides);
        if shared.ensure_bundled_inter_with_faces(&mut self.fonts, needed, faces) {
            self.primary_traks.clear();
            self.primary_axes.clear();
            self.primary_extents.clear();
            self.sync_fonts_gauge();
        }
    }

    /// The `trak` table of the font text in `family` at `weight` shapes with first.
    pub fn primary_trak(
        &mut self,
        slot: (&str, &str),
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<Rc<Trak>> {
        self.ensure_bundled_inter_for_weight(weight);
        let key = (family, weight.to_bits(), italic);
        if let Some(trak) = self.primary_traks.get(&key) {
            return trak.clone();
        }
        let font = self.primary_font(slot, family, weight, italic);
        let trak = font.and_then(|f| font_trak(&mut self.traks, f.face.blob(), f.face.index()));
        insert_primary(&mut self.primary_traks, key, trak.clone());
        trak
    }

    /// The hidden-axis coordinates (`hidden_axes`) of the font text in `family` at `weight`
    /// shapes with first.
    pub fn primary_axes(
        &mut self,
        slot: (&str, &str),
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Rc<[Variation]> {
        self.ensure_bundled_inter_for_weight(weight);
        let key = (family, weight.to_bits(), italic);
        if let Some(axes) = self.primary_axes.get(&key) {
            return axes.clone();
        }
        let font = self.primary_font(slot, family, weight, italic);
        let axes: Rc<[Variation]> = font
            .and_then(|f| {
                rune_font::FontRef::from_index(f.face.blob().as_ref(), f.face.index())
                    .ok()
                    .map(|r| hidden_axes(&r, weight))
            })
            .unwrap_or_default()
            .into();
        insert_primary(&mut self.primary_axes, key, axes.clone());
        axes
    }

    #[inline]
    fn primary_extents_stamp(&self, identity: (u64, u64)) -> PrimaryExtentsStamp {
        let shared = self.shared_fonts.as_deref().map_or(0, |s| s.mutation_epoch());
        #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
        let platform_gen = platform_face::generation();
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
        let platform_gen = 0;
        (identity, self.invalidation_epoch, self.family_aliases.len(), self.font_files.len(), self.system_mono_epoch, shared, platform_gen)
    }

    /// The ascent and descent per em of the font text in `family` at `weight` shapes with first.
    pub fn primary_extents(&mut self, slot: (&str, &str), family: Family, weight: f32, italic: bool) -> Option<(f32, f32)> {
        self.primary_extents_inner(slot, family, weight, italic, || {})
    }

    #[cfg(test)]
    pub(crate) fn primary_extents_with_probe_hook(&mut self, slot: (&str, &str), family: Family, weight: f32, italic: bool, after_probe: impl FnOnce()) -> Option<(f32, f32)> {
        self.primary_extents_inner(slot, family, weight, italic, after_probe)
    }

    fn primary_extents_inner(&mut self, slot: (&str, &str), family: Family, weight: f32, italic: bool, after_probe: impl FnOnce()) -> Option<(f32, f32)> {
        self.ensure_bundled_inter_for_weight(weight);
        if self.needs_system_mono(family, false) && self.system_mono.is_none() { self.system_mono(); }
        if let Family::Named(list) = family { self.load_installed(slot, list); }
        let identity = self.fonts.cache_identity();
        let stamp = self.primary_extents_stamp(identity);
        let sys_mono = self.system_mono.as_deref().unwrap_or_default();
        if stamp != self.primary_extents_stamp
            || self.primary_extents_slots.0 != slot.0
            || self.primary_extents_slots.1 != slot.1
            || self.primary_extents_sys_mono.as_slice() != sys_mono
        {
            self.primary_extents.clear();
            self.primary_extents_stamp = stamp;
            let prev_bytes = self.primary_extents_bytes();
            let sys_mono = self.system_mono.as_deref().unwrap_or_default();
            self.primary_extents_slots.0.replace_range(.., slot.0);
            self.primary_extents_slots.1.replace_range(.., slot.1);
            self.primary_extents_sys_mono.clear(); self.primary_extents_sys_mono.extend_from_slice(sys_mono);
            if self.primary_extents_bytes() != prev_bytes { self.sync_fonts_gauge(); }
        }
        let weight_bits = if weight == 0.0 { 0.0_f32.to_bits() } else { weight.to_bits() };
        let key = (family, weight_bits, italic);
        if let Some(&extents) = self.primary_extents.get(&key) {
            #[cfg(any(test, feature = "test-hooks"))]
            { self.primary_extents_hits = self.primary_extents_hits.saturating_add(1); }
            return extents;
        }
        #[cfg(any(test, feature = "test-hooks"))]
        { self.primary_extents_misses = self.primary_extents_misses.saturating_add(1); }
        let extents = self.primary_font(slot, family, weight, italic).and_then(|font| {
            let face = rune_font::FontRef::from_index(font.face.blob().as_ref(), font.face.index()).ok()?;
            let m = face.scaled_metrics(None, &[]);
            Some((m.ascent / f32::from(m.units_per_em.max(1)), -m.descent / f32::from(m.units_per_em.max(1))))
        });
        after_probe();
        if self.fonts.cache_identity() == identity
            && self.primary_extents_stamp(identity) == stamp
            && self.primary_extents_sys_mono.as_slice() == self.system_mono.as_deref().unwrap_or_default()
            && !(matches!(family, Family::Named(_)) && !self.pending_installed.is_empty())
        {
            let prev_cap = self.primary_extents.capacity();
            insert_primary(&mut self.primary_extents, key, extents);
            if self.primary_extents.capacity() != prev_cap { self.sync_fonts_gauge(); }
        }
        extents
    }

    /// The font text in `family` at `weight` shapes with first.
    pub fn primary_font(
        &mut self,
        slot: (&str, &str),
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<MatchedFace> {
        self.ensure_bundled_inter_for_weight(weight);
        if self.needs_system_mono(family, false) {
            self.system_mono();
        }
        if let Family::Named(list) = family {
            self.load_installed(slot, list);
        }
        let system = self.system_mono.as_deref().unwrap_or_default();
        let named = |list: &str| -> Vec<String> {
            family_list(list, system, slot.0)
                .into_iter()
                .filter_map(|f| match f {
                    FontFamilyName::Named(name) => Some(name.into_owned()),
                    _ => None,
                })
                .collect()
        };
        let names = match family {
            Family::Sans => named(slot.0),
            Family::Mono => named(slot.1),
            Family::Named(list) => named_list(list, system)
                .into_iter()
                .filter_map(|f| match f {
                    FontFamilyName::Named(name) => Some(name.into_owned()),
                    _ => None,
                })
                .chain(named(slot.0))
                .collect(),
            Family::SystemMono => system.iter().cloned().chain(named(slot.1)).collect(),
        };
        let ids: Vec<FamilyId> = names
            .iter()
            .filter_map(|name| self.family_aliases.resolve_id(&self.fonts, name))
            .collect();
        let style = if italic {
            RuneFontStyle::Italic
        } else {
            RuneFontStyle::Normal
        };
        let attrs = Attributes::new(RuneFontWidth::NORMAL, style, RuneFontWeight::new(weight));
        let first = self.fonts.first_matching_face(&ids, attrs);
        #[cfg(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            feature = "web-browser"
        ))]
        if first.is_none() {
            let fallback_ids: Vec<FamilyId> = platform_face::FAMILY
                .iter()
                .filter_map(|name| self.fonts.family_id(name))
                .collect();
            return self.fonts.first_matching_face(&fallback_ids, attrs);
        }
        first
    }

    pub fn add_static_font_bytes(
        &mut self,
        slot: (&str, &str),
        bytes: &'static [u8],
    ) -> Vec<String> {
        let Some(blob) = super::woff2::normalize_static_font(bytes) else {
            return Vec::new();
        };
        self.register_local_blob(slot, blob)
    }

    pub fn add_font_bytes_inner(
        &mut self,
        slot: (&str, &str),
        bytes: Arc<[u8]>,
    ) -> Vec<String> {
        let Some(arc) = super::woff2::decode_if_woff2(bytes, super::full_faces::MAX_FONT_BYTES)
        else {
            return Vec::new();
        };
        self.register_local_blob(slot, Blob::from_arc_slice(arc))
    }

    fn register_local_blob(&mut self, slot: (&str, &str), blob: Blob) -> Vec<String> {
        let ids =
            face_weights::register_blob_normalized(&mut self.fonts, &mut self.family_aliases, blob);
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
            self.sync_cjk_fallbacks(slot);
            self.drop_shaped();
            self.sync_fonts_gauge();
        }
        names
    }

    fn primary_extents_bytes(&self) -> usize {
        let map = self.primary_extents.capacity().saturating_mul(
            std::mem::size_of::<((Family, u32, bool), Option<(f32, f32)>)>().saturating_add(1),
        );
        let sys = self.primary_extents_sys_mono.capacity()
            .saturating_mul(std::mem::size_of::<String>())
            .saturating_add(self.primary_extents_sys_mono.iter().map(String::capacity).sum::<usize>());
        map.saturating_add(self.primary_extents_slots.0.capacity())
            .saturating_add(self.primary_extents_slots.1.capacity())
            .saturating_add(sys)
    }

    pub fn private_font_metadata_bytes(&self, color_faces_bytes: usize) -> usize {
        let set_bytes = |s: &HashSet<String>| {
            s.capacity()
                .saturating_mul(std::mem::size_of::<String>().saturating_add(1))
                .saturating_add(s.iter().map(String::capacity).sum::<usize>())
        };
        let installed_bytes = set_bytes(&self.installed)
            .saturating_add(set_bytes(&self.installed_lists))
            .saturating_add(set_bytes(&self.pending_installed));
        super::trak::traks_heap_bytes(&self.traks)
            .saturating_add(self.system_faces.heap_bytes())
            .saturating_add(color_faces_bytes)
            .saturating_add(self.family_aliases.private_heap_bytes())
            .saturating_add(self.font_files.private_heap_bytes())
            .saturating_add(installed_bytes)
            .saturating_add(self.primary_extents_bytes())
    }

    pub fn shared_font_collection_bytes(&mut self) -> u64 {
        if self.shared_fonts.is_none() {
            return 0;
        }
        super::collection_heap_bytes(&self.fonts)
            .saturating_add(self.family_aliases.shared_heap_bytes())
            .saturating_add(self.font_files.shared_heap_bytes()) as u64
    }

    pub fn flush_fonts_gauge(&mut self, color_faces_bytes: usize) {
        self.pending_effects.sync_gauge = false;
        if !procwatch::gauges_enabled() {
            return;
        }
        let mut bytes = self.private_font_metadata_bytes(color_faces_bytes);
        if let Some(shared) = self.shared_fonts.as_ref() {
            shared.set_collection_gauge(super::collection_heap_bytes(&self.fonts));
        } else {
            bytes = bytes.saturating_add(super::collection_heap_bytes(&self.fonts));
        }
        self.fonts_gauge.set(bytes);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    pub fn fonts_gauge_bytes(&self) -> usize {
        self.fonts_gauge
            .bytes()
            .saturating_add(self.active_ids.gauge_bytes())
    }
}
