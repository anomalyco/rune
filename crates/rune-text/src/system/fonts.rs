//! `TextSystem` construction and primary font queries.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::fonts::collection::MatchedFace;
use crate::*;

static NEXT_INSTANCE_ID: AtomicU64 = AtomicU64::new(1);

#[inline]
fn next_instance_id() -> u64 {
    NEXT_INSTANCE_ID.fetch_add(1, Ordering::Relaxed)
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new(&[], ("Inter", "ui-monospace"))
    }
}

impl TextSystem {
    /// `fonts` replaces the built-in Inter faces when non-empty on native. Web keeps its
    /// bundled sans and mono fallbacks, since there are no system fonts to discover.
    /// `families` names the sans and mono slots; others are selectable with `Family::Named`.
    pub fn new(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        measure::note_fonts(fonts, families);
        Self::new_local(fonts, families)
    }

    /// A window's or overlay's text system: in the families chosen for every window when the
    /// app has chosen, else in `families`. Opening one after a switch then never sends
    /// [`crate::measure`] back to the launch families.
    #[doc(hidden)]
    pub fn for_window(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        let ((sans, mono), emoji, epoch) = families::chosen_for_window(fonts, families);
        let mut text = TextSystem::new_local(fonts, (&sans, &mono));
        text.apply_emoji_family(emoji.as_deref());
        text.font_state.chosen = epoch;
        text
    }

    /// Builds a child-surface [`TextSystem`] (such as an anchored popup owned by a parent window)
    /// inheriting the app's currently registered fonts, families, and emoji preference without
    /// calling `measure_scope::note_fonts*`, so opening a child surface never overwrites custom
    /// fonts or bumps [`crate::font_epoch`].
    #[doc(hidden)]
    pub fn for_child_surface() -> Self {
        let (fonts, (sans, mono), emoji, epoch) = families::chosen_for_child_surface();
        let mut text = TextSystem::new_local(&fonts, (&sans, &mono));
        text.apply_emoji_family(emoji.as_deref());
        text.font_state.chosen = epoch;
        text
    }

    /// Builds a [`TextSystem`] without updating the process-wide measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn new_local(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);
        // Platform word/line dictionaries for complex scripts (Windows `icu.dll`, Apple `libicucore`, Linux `libicuuc`).
        #[cfg(any(
            any(
                target_os = "windows",
                target_vendor = "apple",
                target_os = "linux",
                target_os = "android",
                target_os = "freebsd",
                target_os = "openbsd",
                target_os = "netbsd"
            ),
            all(target_arch = "wasm32", target_os = "unknown"),
        ))]
        crate::segmenter::install();

        #[cfg(not(test))]
        if fonts.is_empty() {
            return Self::finish_new_shared(
                super::shared_fonts::SharedDefaultFonts::global(),
                families,
                true,
            );
        } else if let Some(shared) = super::shared_fonts::SharedDefaultFonts::for_custom(fonts) {
            return Self::finish_new_shared(&shared, families, false);
        }
        Self::new_isolated(fonts, families)
    }

    /// Builds a [`TextSystem`] backed by an explicit [`super::shared_fonts::SharedDefaultFonts`]
    /// store so unit tests can exercise multi-window sharing without cross-test interference.
    #[cfg(test)]
    pub(crate) fn new_with_shared_default(
        shared: &super::shared_fonts::SharedDefaultFonts,
        families: (&str, &str),
    ) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);

        Self::finish_new_shared(shared, families, true)
    }

    /// Builds a custom-font [`TextSystem`] backed by an explicit shared font store for unit tests.
    #[cfg(test)]
    pub(crate) fn new_with_shared_custom(
        shared: &super::shared_fonts::SharedDefaultFonts,
        families: (&str, &str),
    ) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);

        Self::finish_new_shared(shared, families, false)
    }

    fn finish_new_shared(
        shared: &super::shared_fonts::SharedDefaultFonts,
        families: (&str, &str),
        is_default: bool,
    ) -> Self {
        let parts = shared.clone_parts();
        Self::finish_new(
            parts.collection,
            parts.registered,
            parts.family_aliases,
            parts.font_files,
            Some(parts.state),
            families,
            is_default,
            parts.has_embedded_inter,
        )
    }

    fn new_isolated(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        let mut collection = Collection::new();
        let mut family_aliases = fonts::aliases::FamilyAliases::default();
        let (registered, has_embedded_inter) =
            fonts::default_fonts::register_boot_fonts(&mut collection, &mut family_aliases, fonts);
        // In a browser, the face the page draws what no other font has (`platform_face`).
        #[cfg(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            feature = "web-browser"
        ))]
        platform_face::register(&mut collection);
        Self::finish_new(
            collection,
            registered,
            family_aliases,
            LoadedFiles::new(),
            None,
            families,
            fonts.is_empty(),
            has_embedded_inter,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_new(
        collection: Collection,
        registered: Vec<FamilyId>,
        family_aliases: fonts::aliases::FamilyAliases,
        font_files: LoadedFiles,
        shared_fonts: Option<std::sync::Arc<super::shared_fonts::SharedCollectionState>>,
        families: (&str, &str),
        is_default: bool,
        has_embedded_inter: bool,
    ) -> Self {
        let (script_fonts_epoch, script_fallbacks) = fonts::script_fonts::chosen_snapshot();
        let (family_features_epoch, family_features) = fonts::family_features::chosen_snapshot();
        let (family_size_adjust_epoch, family_size_adjust) = fonts::family_size_adjust::chosen_snapshot();
        let mut text = Self::finish_new_configured(
            collection,
            registered,
            family_aliases,
            font_files,
            shared_fonts,
            families,
            is_default,
            false,
            None,
            script_fallbacks,
            family_features,
            family_size_adjust,
            None,
            None,
            None,
        );
        text.font_state.has_embedded_inter = has_embedded_inter;
        text.font_state.script_fonts_epoch = script_fonts_epoch;
        text.font_state.family_features_epoch = family_features_epoch;
        text.font_state.family_size_adjust_epoch = family_size_adjust_epoch;
        text.font_state.lazy_pua_reg_epoch = fonts::lazy_pua::reg_epoch();
        text.font_state.on_demand_reg_epoch = fonts::on_demand::reg_epoch();
        text.font_state.on_demand_fallback_epoch = fonts::on_demand::fallback_epoch();
        text.follow_full_faces();
        if !text.font_state.slot_system_mono[0] || families.0.contains(',') {
            text.load_installed(families.0);
        }
        if !text.font_state.slot_system_mono[1] || families.1.contains(',') {
            text.load_installed(families.1);
        }
        text.sync_cjk_fallbacks();
        text.load_slot_fallbacks();
        text.sync_fonts_gauge();
        text
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn finish_new_configured(
        collection: Collection,
        registered: Vec<FamilyId>,
        family_aliases: fonts::aliases::FamilyAliases,
        font_files: LoadedFiles,
        shared_fonts: Option<std::sync::Arc<super::shared_fonts::SharedCollectionState>>,
        families: (&str, &str),
        is_default: bool,
        isolated: bool,
        system_fonts: Option<bool>,
        script_fallbacks: fonts::script_fonts::ScriptFallbackMap,
        family_features: fonts::family_features::FamilyFeatureMap,
        family_size_adjust: fonts::family_size_adjust::FamilySizeAdjustMap,
        language: Option<crate::fonts::locale::Language>,
        preferred_emoji: Option<String>,
        measurer: Option<Rc<dyn TextMeasurer>>,
    ) -> Self {
        // No system font loads here: each comes the first time a text needs it (`load_fallbacks`).
        #[cfg(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            feature = "web-browser"
        ))]
        let families = if is_default && families == ("Inter", "ui-monospace") {
            fonts::web_fallback::web_default_families(
                cfg!(feature = "embedded-sans"),
                cfg!(feature = "embedded-mono"),
            )
        } else {
            families
        };
        #[cfg(not(all(
            all(target_arch = "wasm32", target_os = "unknown"),
            feature = "web-browser"
        )))]
        let _ = is_default;
        let (sans, mono) = families::slots(families.0, families.1);
        let family_features_hash =
            fonts::family_size_adjust::combine_family_settings_hash(&family_features, &family_size_adjust);
        let layout_tracker = layout::cache::LayoutTracker::shared();
        let mut text = Self::empty();
        text.font_state.script_fallbacks = script_fallbacks;
        text.font_state.family_features = family_features;
        text.font_state.family_size_adjust = family_size_adjust;
        text.font_state.family_features_hash = family_features_hash;
        text.font_state.language = language;
        text.font_state.preferred_emoji = preferred_emoji;
        text.font_state.isolated = isolated;
        text.font_state.system_fonts = system_fonts;
        text.font_state.fonts = collection;
        text.font_state.families = (families.0.to_owned(), families.1.to_owned());
        text.font_state.slot_system_mono =
            [names_system_mono(families.0), names_system_mono(families.1)];
        text.font_state.font_files = font_files;
        text.font_state.shared_fonts = shared_fonts;
        text.font_state.fallbacks = system_fonts::Fallbacks::new(&registered);
        text.font_state.family_aliases = family_aliases;
        text.measurer = measurer;
        text.layouts = Cache::with_tracker(layout_tracker.clone());
        text.grid_layouts = layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone());
        text.elisions = Cache::with_tracker(layout_tracker.clone());
        text.paragraphs = Cache::with_tracker(layout_tracker.clone());
        text.runs = Cache::with_tracker(layout_tracker);
        text.sans = sans;
        text.mono = mono;
        text.atlas = Atlas::new();
        text
    }

    /// An unallocated placeholder swapped into a caller's slot while [`measure::lend`] holds the
    /// live [`TextSystem`] in thread-local storage.
    pub(crate) fn empty() -> Self {
        crate::install_text_type_hooks();
        let layout_tracker = layout::cache::LayoutTracker::empty();
        TextSystem {
            font_state: fonts::FontState::empty(),
            engine_scratch: layout::shaper_gauge::TrackedEngineScratch::new(),
            layouts: Cache::with_tracker(layout_tracker.clone()),
            grid_layouts: layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone()),
            shape_index: Default::default(),
            superseded: Default::default(),
            elisions: Cache::with_tracker(layout_tracker.clone()),
            paragraphs: Cache::with_tracker(layout_tracker.clone()),
            last_paragraphs: None,
            last_diff: None,
            line_scan: None,
            ascii: FxHashMap::default(),
            tabular: Default::default(),
            incremental_edit: Default::default(),
            stream_append: Default::default(),
            runs: Cache::with_tracker(layout_tracker),
            generation: 0,
            shaped_epoch: 0,
            fallback_chain: (0, 0),
            last_plain_hit: None,
            sans: String::new(),
            mono: String::new(),
            family_stacks: Default::default(),
            feature_cache: Default::default(),
            atlas: Atlas::empty(),
            raster: raster::RasterState::empty(),
            shaped: 0,
            rebroken: 0,
            cluster_scratch: Vec::new(),
            coords_scratch: Vec::new(),
            slru_scratch: Default::default(),
            smoothing: FontSmoothing::default(),
            zoom_masks: Default::default(),
            frame_counter: 0,
            last_unicode_line_breaks: crate::engine::break_table::unicode_line_breaks(),
            calibrate_baseline: false,
            platform_window_scale: 0.0,
            platform_zoom: 1.0,
            instance_id: next_instance_id(),
            measurer: None,
            measure_config: std::cell::Cell::new(None),
        }
    }

    #[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
    #[inline]
    pub(crate) fn ensure_bundled_inter_for_weight_with(
        &mut self,
        weight: f32,
        has_overrides: bool,
        faces: impl FnOnce() -> &'static [fonts::face_weights::FaceWeights],
    ) {
        self.font_state
            .ensure_bundled_inter_for_weight_with(weight, has_overrides, faces);
        self.flush_font_effects();
    }

    /// The `trak` table of the font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_trak(&mut self, family: Family, weight: f32, italic: bool) -> Option<Rc<Trak>> {
        let out = self.font_state.primary_trak((&self.sans, &self.mono), family, weight, italic);
        self.flush_font_effects();
        out
    }

    /// The hidden-axis coordinates (`hidden_axes`) of the font text in `family` at `weight`
    /// shapes with first.
    pub(crate) fn primary_axes(
        &mut self,
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Rc<[crate::engine::Variation]> {
        let out = self.font_state.primary_axes((&self.sans, &self.mono), family, weight, italic);
        self.flush_font_effects();
        out
    }

    /// The ascent and descent per em of the font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_extents(
        &mut self,
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<(f32, f32)> {
        let out = self.font_state.primary_extents((&self.sans, &self.mono), family, weight, italic);
        self.flush_font_effects();
        out
    }

    /// The font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_font(
        &mut self,
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<MatchedFace> {
        let out = self.font_state.primary_font((&self.sans, &self.mono), family, weight, italic);
        self.flush_font_effects();
        out
    }

    /// Loads the installed families CSS family list `list` names that aren't registered, by
    /// name, so a slot or `Family::Named` can be any font on the system.
    #[doc(hidden)]
    pub fn load_installed(&mut self, list: &str) {
        self.font_state.load_installed((&self.sans, &self.mono), list);
        self.flush_font_effects();
    }

    /// The installed `Family::SystemMono` families, loading them the first time.
    pub(crate) fn system_mono(&mut self) -> &[String] {
        let _ = self.font_state.system_mono();
        self.flush_font_effects();
        self.font_state.system_mono.as_deref().unwrap_or(&[])
    }

    /// Whether this `TextSystem` shares its font collection, alias map, and loaded-file table
    /// with other windows/islands in the same process.
    #[doc(hidden)]
    #[inline]
    pub fn shares_fonts(&self) -> bool {
        self.font_state.shared_fonts.is_some()
    }

    /// Estimated CPU heap bytes of the shared font collection, alias map, and loaded-file table
    /// (`0` when this `TextSystem` owns a private collection).
    #[doc(hidden)]
    pub fn shared_font_collection_bytes(&mut self) -> u64 {
        self.font_state.shared_font_collection_bytes()
    }

    /// Estimated per-instance CPU heap bytes retained by shaped text caches, glyph/icon caches,
    /// and private font metadata (excluding shared font collections and CPU glyph atlas pages).
    #[doc(hidden)]
    pub fn private_cache_bytes(&mut self) -> u64 {
        let platform_faces_bytes = self
            .raster
            .color_faces
            .heap_bytes()
            .saturating_add(self.raster.hvgl_faces.heap_bytes());
        let mut bytes = self
            .layouts
            .heap_bytes()
            .saturating_add(self.layouts.recycled_bytes())
            .saturating_add(self.grid_layouts.heap_bytes())
            .saturating_add(self.paragraphs.heap_bytes())
            .saturating_add(self.paragraphs.wrap_cache_heap_bytes())
            .saturating_add(self.elisions.heap_bytes())
            .saturating_add(self.runs.heap_bytes())
            .saturating_add(self.shape_index.map_bytes())
            .saturating_add(self.tabular.bytes())
            .saturating_add(self.family_stacks.heap_bytes())
            .saturating_add(self.feature_cache.heap_bytes())
            .saturating_add(self.raster.color_bytes)
            .saturating_add(self.raster.color_icons.estimated_bytes())
            .saturating_add(self.raster.animated_icons.estimated_bytes())
            .saturating_add(self.raster.dynamic_icons.bytes())
            .saturating_add(self.raster.apple.heap_bytes())
            .saturating_add(self.font_state.active_ids.heap_bytes())
            .saturating_add(self.font_state.private_font_metadata_bytes(platform_faces_bytes));
        if self.font_state.shared_fonts.is_none() {
            bytes = bytes.saturating_add(fonts::collection_heap_bytes(&self.font_state.fonts));
        }
        bytes as u64
    }

    /// Updates the `rune.text.fonts` heap gauge for this `TextSystem`'s font metadata without
    /// counting OS-mapped font bytes or double-counting shared collections/aliases/file tables.
    pub(crate) fn sync_fonts_gauge(&mut self) {
        let platform_faces_bytes = self
            .raster
            .color_faces
            .heap_bytes()
            .saturating_add(self.raster.hvgl_faces.heap_bytes());
        self.font_state.flush_fonts_gauge(platform_faces_bytes);
    }

    #[cfg(test)]
    pub(crate) fn fonts_gauge_bytes(&self) -> usize {
        self.font_state.fonts_gauge_bytes()
    }
}
