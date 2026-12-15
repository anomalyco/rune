//! `TextSystem` construction and primary font queries.

use std::sync::atomic::{AtomicU64, Ordering};

use parley::fontique::{Collection as ParleyCollection, CollectionOptions, SourceCache};

use crate::fonts::collection::{MatchedFace, PendingOp};
use crate::fonts::locale::{Attributes, FontStyle as RuneFontStyle, FontWeight as RuneFontWeight, FontWidth as RuneFontWidth};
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

    /// Builds a [`TextSystem`] without updating the process-wide measurement state, for
    /// [`measure::with_text`]'s thread-local measurer.
    pub(crate) fn new_local(fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);
        // Platform word/line dictionaries for complex scripts (Windows `icu.dll`, Apple `libicucore`, Linux `libicuuc`).
        #[cfg(all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries")))]
        crate::segmenter::install();
        #[cfg(not(test))]
        if fonts.is_empty() {
            return Self::finish_new_shared(super::shared_fonts::SharedDefaultFonts::global(), families, true);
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
        #[cfg(all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries")))]
        crate::segmenter::install();
        Self::finish_new_shared(shared, families, true)
    }

    /// Builds a custom-font [`TextSystem`] backed by an explicit shared font store for unit tests.
    #[cfg(test)]
    pub(crate) fn new_with_shared_custom(
        shared: &super::shared_fonts::SharedDefaultFonts,
        families: (&str, &str),
    ) -> Self {
        let _warm = crate::profile::TextStageScope::enter(crate::profile::TextStage::Warm);
        #[cfg(all(any(target_os = "windows", target_vendor = "apple", target_os = "linux"), not(feature = "segmenter-dictionaries")))]
        crate::segmenter::install();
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
            parts.parley_collection,
            parts.source_cache,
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
        let mut collection = Collection::new_for_parley_sync();
        let mut family_aliases = fonts::aliases::FamilyAliases::default();
        let (registered, has_embedded_inter) =
            fonts::default_fonts::register_boot_fonts(&mut collection, &mut family_aliases, fonts);
        // In a browser, the face the page draws what no other font has (`platform_face`).
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        platform_face::register(&mut collection);
        let mut parley_collection =
            ParleyCollection::new(CollectionOptions { shared: false, system_fonts: false });
        apply_ops_to_parley(&mut parley_collection, collection.take_pending_ops());
        Self::finish_new(
            collection,
            parley_collection,
            SourceCache::default(),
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
        parley_collection: ParleyCollection,
        source_cache: SourceCache,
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
        let mut text = Self::finish_new_configured(
            collection,
            parley_collection,
            source_cache,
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
            None,
            None,
            None,
        );
        text.has_embedded_inter = has_embedded_inter;
        text.script_fonts_epoch = script_fonts_epoch;
        text.family_features_epoch = family_features_epoch;
        text.lazy_pua_reg_epoch = fonts::lazy_pua::reg_epoch();
        text.on_demand_reg_epoch = fonts::on_demand::reg_epoch();
        text.on_demand_fallback_epoch = fonts::on_demand::fallback_epoch();
        text.follow_full_faces();
        if !text.slot_system_mono[0] || families.0.contains(',') {
            text.load_installed(families.0);
        }
        if !text.slot_system_mono[1] || families.1.contains(',') {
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
        parley_collection: ParleyCollection,
        source_cache: SourceCache,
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
        language: Option<parley::fontique::Language>,
        preferred_emoji: Option<String>,
        measurer: Option<Rc<dyn TextMeasurer>>,
    ) -> Self {
        // No system font loads here: each comes the first time a text needs it (`load_fallbacks`).
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        let families = if is_default && families == ("Inter", "ui-monospace") {
            fonts::web_fallback::web_default_families(
                cfg!(feature = "embedded-sans"),
                cfg!(feature = "embedded-mono"),
            )
        } else {
            families
        };
        #[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
        let _ = is_default;
        let (sans, mono) = families::slots(families.0, families.1);
        let family_features_hash = fonts::family_features::family_features_map_hash(&family_features);
        let layout_tracker = layout::cache::LayoutTracker::shared();
        TextSystem {
            script_fallbacks,
            family_features,
            family_features_hash,
            language,
            preferred_emoji,
            isolated,
            system_fonts,
            measurer,
            fonts: collection,
            font_cx: FontContext { collection: parley_collection, source_cache },
            layouts: Cache::with_tracker(layout_tracker.clone()),
            grid_layouts: layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone()),
            elisions: Cache::with_tracker(layout_tracker.clone()),
            paragraphs: Cache::with_tracker(layout_tracker.clone()),
            runs: Cache::with_tracker(layout_tracker),
            families: (families.0.to_owned(), families.1.to_owned()),
            sans,
            mono,
            slot_system_mono: [names_system_mono(families.0), names_system_mono(families.1)],
            font_files,
            shared_fonts,
            fallbacks: system_fonts::Fallbacks::new(&registered),
            family_aliases,
            atlas: Atlas::new(),
            ..Self::empty()
        }
    }

    /// An unallocated placeholder swapped into a caller's slot while [`measure::lend`] holds the
    /// live [`TextSystem`] in thread-local storage.
    pub(crate) fn empty() -> Self {
        let parley_collection = ParleyCollection::new(CollectionOptions { shared: false, system_fonts: false });
        let layout_tracker = layout::cache::LayoutTracker::empty();
        TextSystem {
            fonts: Collection::new_for_parley_sync(),
            font_cx: FontContext { collection: parley_collection, source_cache: SourceCache::default() },
            layout_cx: layout::shaper_gauge::TrackedLayoutCx::new(),
            layout_cx_scratch: layout::cache::LayoutCxScratch::Normal,
            layouts: Cache::with_tracker(layout_tracker.clone()),
            grid_layouts: layout::cache::GridLayoutCache::with_tracker(layout_tracker.clone()),
            shapes: Default::default(),
            superseded: Default::default(),
            elisions: Cache::with_tracker(layout_tracker.clone()),
            paragraphs: Cache::with_tracker(layout_tracker.clone()),
            last_paragraphs: None,
            last_diff: None,
            line_scan: None,
            ascii: FxHashMap::default(),
            tabular: Default::default(),
            runs: Cache::with_tracker(layout_tracker),
            generation: 0,
            shaped_epoch: 0,
            fallback_chain: (0, 0),
            has_unresolved_fallback: false,
            layout_ids: LayoutIds::default(),
            families: (String::new(), String::new()),
            chosen: 0,
            language: None,
            language_epoch: 0,
            faces_taken: 0,
            has_embedded_inter: false,
            #[cfg(test)]
            local_embedded_inter: None,
            #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
            platform_font_gen: platform_face::generation(),
            sans: String::new(),
            mono: String::new(),
            symbol_families: Vec::new(),
            emoji: None,
            preferred_emoji: None,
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
            slot_system_mono: [false; 2],
            scripts: 0,
            font_files: LoadedFiles::new(),
            shared_fonts: None,
            fallbacks: system_fonts::Fallbacks::default(),
            system_faces: Default::default(),
            family_aliases: Default::default(),
            family_stacks: Default::default(),
            feature_cache: Default::default(),
            installed: Default::default(),
            installed_lists: Default::default(),
            #[cfg(test)]
            installed_list_parses: 0,
            atlas: Atlas::empty(),
            color_glyphs: GlyphMap::default(),
            color_faces: Default::default(),
            color_pixels: Vec::new(),
            color_used: Vec::new(),
            color_epoch: 0,
            color_bytes: 0,
            color_gauge: procwatch::Lease::empty(&atlas::ATLAS_GAUGE),
            fonts_gauge: procwatch::Lease::empty(&fonts::FONTS_GAUGE),
            color_placed: 0,
            #[cfg(test)]
            color_lookups: 0,
            #[cfg(test)]
            color_replays: 0,
            color_icons: ColorIcons::default(),
            animated_icons: AnimatedIcons::default(),
            dynamic_icons: DynamicIconCache::default(),
            shaped: 0,
            rebroken: 0,
            cluster_scratch: Vec::new(),
            ink_spans: Vec::new(),
            coords_scratch: Vec::new(),
            traks: Traks::new(),
            smoothing: FontSmoothing::default(),
            requested: FontSmoothing::default(),
            respect_user_smoothing: true,
            subpixel: raster::subpixel::SubpixelState::Auto,
            primary_traks: Default::default(),
            primary_axes: Default::default(),
            apple: Default::default(),
            windows: Default::default(),
            glyph_cache: Default::default(),
            glide: [0.0; 2],
            emit: outline::Emit::Atlas,
            outline_gliding: true,
            glyph_effect: None,
            paths: Default::default(),
            masks: Default::default(),
            face_kinds: Default::default(),
            outline_coords: Default::default(),
            instance_id: next_instance_id(),
            isolated: false,
            local_lazy_pua: None,
            lazy_pua_reg_epoch: 0,
            #[cfg(test)]
            local_on_demand: None,
            on_demand_reg_epoch: 0,
            on_demand_fallback_epoch: 0,
            system_fonts: None,
            measurer: None,
        }
    }

    /// Lazily inflates and registers bundled Inter `Medium500` / `SemiBold600` into a shared
    /// default collection before glyph layout whenever a query or shape requests `weight > 400.0`.
    #[inline]
    fn ensure_bundled_inter_for_weight(&mut self, weight: f32) {
        #[cfg(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(test, feature = "embedded-sans"),
        ))]
        {
            let has_overrides = fonts::face_weights::has_declared();
            self.ensure_bundled_inter_for_weight_with(
                weight,
                has_overrides,
                fonts::face_weights::declared_snapshot,
            );
        }
        #[cfg(not(all(
            not(all(target_arch = "wasm32", target_os = "unknown")),
            any(test, feature = "embedded-sans"),
        )))]
        let _ = weight;
    }

    #[cfg(all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(test, feature = "embedded-sans"),
    ))]
    #[inline]
    pub(crate) fn ensure_bundled_inter_for_weight_with(
        &mut self,
        weight: f32,
        has_overrides: bool,
        faces: impl FnOnce() -> &'static [fonts::face_weights::FaceWeights],
    ) {
        if !has_overrides && (!weight.is_finite() || weight <= 400.0) {
            return;
        }
        let Some(shared) = self.shared_fonts.as_ref() else {
            return;
        };
        let needed = fonts::default_fonts::BundledInterMask::for_weight(weight, has_overrides);
        if shared.ensure_bundled_inter_with_faces(&mut self.fonts, needed, faces) {
            self.primary_traks.clear();
            self.primary_axes.clear();
            self.sync_fonts_gauge();
        }
    }

    /// The `trak` table of the font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_trak(&mut self, family: Family, weight: f32, italic: bool) -> Option<Rc<Trak>> {
        self.ensure_bundled_inter_for_weight(weight);
        let key = (family, weight.to_bits(), italic);
        if let Some(trak) = self.primary_traks.get(&key) {
            return trak.clone();
        }
        let font = self.primary_font(family, weight, italic);
        let trak = font.and_then(|f| font_trak(&mut self.traks, f.face.blob(), f.face.index()));
        let at_cap = self.primary_traks.len() >= 256;
        match self.primary_traks.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = trak.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(trak.clone());
                } else {
                    self.primary_traks.clear();
                    self.primary_traks.insert(key, trak.clone());
                }
            }
        }
        trak
    }

    /// The hidden-axis coordinates (`hidden_axes`) of the font text in `family` at `weight`
    /// shapes with first.
    pub(crate) fn primary_axes(&mut self, family: Family, weight: f32, italic: bool) -> Rc<[parley::FontVariation]> {
        self.ensure_bundled_inter_for_weight(weight);
        let key = (family, weight.to_bits(), italic);
        if let Some(axes) = self.primary_axes.get(&key) {
            return axes.clone();
        }
        let font = self.primary_font(family, weight, italic);
        let axes: Rc<[parley::FontVariation]> = font
            .and_then(|f| FontRef::from_index(f.face.blob().as_ref(), f.face.index()).ok().map(|r| hidden_axes(&r, weight)))
            .unwrap_or_default()
            .into();
        let at_cap = self.primary_axes.len() >= 256;
        match self.primary_axes.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = axes.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(axes.clone());
                } else {
                    self.primary_axes.clear();
                    self.primary_axes.insert(key, axes.clone());
                }
            }
        }
        axes
    }

    /// The ascent and descent per em of the font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_extents(&mut self, family: Family, weight: f32, italic: bool) -> Option<(f32, f32)> {
        use skrifa::MetadataProvider;
        let font = self.primary_font(family, weight, italic)?;
        let face = FontRef::from_index(font.face.blob().as_ref(), font.face.index()).ok()?;
        let m = face.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
        let em = f32::from(m.units_per_em.max(1));
        Some((m.ascent / em, -m.descent / em))
    }

    /// Syncs any pending mutations from Rune's first-party `FontCollection` into Parley's
    /// `FontContext` with zero byte copies (sharing the exact same backing `Arc` and blob ID).
    #[inline]
    pub(crate) fn sync_parley_fonts(&mut self) {
        if !self.fonts.has_pending_ops() {
            return;
        }
        self.sync_parley_fonts_slow();
    }

    #[cold]
    #[inline(never)]
    fn sync_parley_fonts_slow(&mut self) {
        if let Some(shared) = self.shared_fonts.clone() {
            let _guard = shared.parley_sync_lock.lock().unwrap_or_else(|e| e.into_inner());
            let ops = self.fonts.take_pending_ops();
            apply_ops_to_parley(&mut self.font_cx.collection, ops);
            self.fonts.finish_parley_sync();
        } else {
            let ops = self.fonts.take_pending_ops();
            apply_ops_to_parley(&mut self.font_cx.collection, ops);
        }
    }

    /// The font text in `family` at `weight` shapes with first.
    pub(crate) fn primary_font(&mut self, family: Family, weight: f32, italic: bool) -> Option<MatchedFace> {
        self.ensure_bundled_inter_for_weight(weight);
        if self.needs_system_mono(family, false) {
            self.system_mono();
        }
        if let Family::Named(list) = family {
            self.load_installed(list);
        }
        let system = self.system_mono.as_deref().unwrap_or_default();
        let named = |list: &str| -> Vec<String> {
            family_list(list, system, &self.sans)
                .into_iter()
                .filter_map(|f| match f { FontFamilyName::Named(name) => Some(name.into_owned()), _ => None })
                .collect()
        };
        let names = match family {
            Family::Sans => named(&self.sans),
            Family::Mono => named(&self.mono),
            Family::Named(list) => named_list(list, system).into_iter().filter_map(|f| match f { FontFamilyName::Named(name) => Some(name.into_owned()), _ => None }).chain(named(&self.sans)).collect(),
            Family::SystemMono => system.iter().cloned().chain(named(&self.mono)).collect(),
        };
        let ids: Vec<FamilyId> = names
            .iter()
            .filter_map(|name| self.family_aliases.resolve_id(&self.fonts, name))
            .collect();
        let style = if italic { RuneFontStyle::Italic } else { RuneFontStyle::Normal };
        let attrs = Attributes::new(RuneFontWidth::NORMAL, style, RuneFontWeight::new(weight));
        let first = self.fonts.first_matching_face(&ids, attrs);
        #[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
        if first.is_none() {
            let fallback_ids: Vec<FamilyId> = platform_face::FAMILY
                .iter()
                .filter_map(|name| self.fonts.family_id(name))
                .collect();
            return self.fonts.first_matching_face(&fallback_ids, attrs);
        }
        first
    }

    /// Loads the installed families CSS family list `list` names that aren't registered, by
    /// name, so a slot or `Family::Named` can be any font on the system.
    #[doc(hidden)]
    pub fn load_installed(&mut self, list: &str) {
        self.load_installed_maybe_async(list, false);
    }

    /// Loads any installed system font families named by `list` (as configured by
    /// [`Self::set_emoji_family`]) that are not yet registered in this collection.
    pub(crate) fn load_installed_emoji(&mut self, list: &str) {
        self.load_installed_maybe_async(list, true);
    }

    /// The installed `Family::SystemMono` families, loading them the first time.
    pub(crate) fn system_mono(&mut self) -> &[String] {
        self.load_system_mono_maybe_async()
    }

    fn private_font_metadata_bytes(&self) -> usize {
        let installed_bytes = self.installed.capacity()
            .saturating_mul(std::mem::size_of::<String>().saturating_add(1))
            .saturating_add(self.installed.iter().map(String::capacity).sum::<usize>())
            .saturating_add(
                self.installed_lists
                    .capacity()
                    .saturating_mul(std::mem::size_of::<String>().saturating_add(1)),
            )
            .saturating_add(self.installed_lists.iter().map(String::capacity).sum::<usize>());
        fonts::trak::traks_heap_bytes(&self.traks)
            .saturating_add(self.system_faces.heap_bytes())
            .saturating_add(self.color_faces.heap_bytes())
            .saturating_add(self.family_aliases.private_heap_bytes())
            .saturating_add(self.font_files.private_heap_bytes())
            .saturating_add(installed_bytes)
    }

    /// Whether this `TextSystem` shares its font collection, alias map, and loaded-file table
    /// with other windows/islands in the same process.
    #[doc(hidden)]
    #[inline]
    pub fn shares_fonts(&self) -> bool {
        self.shared_fonts.is_some()
    }

    /// Estimated CPU heap bytes of the shared font collection, alias map, and loaded-file table
    /// (`0` when this `TextSystem` owns a private collection).
    #[doc(hidden)]
    pub fn shared_font_collection_bytes(&mut self) -> u64 {
        if self.shared_fonts.is_none() {
            return 0;
        }
        fonts::collection_heap_bytes(&self.fonts)
            .saturating_add(self.family_aliases.shared_heap_bytes())
            .saturating_add(self.font_files.shared_heap_bytes()) as u64
    }

    /// Estimated per-instance CPU heap bytes retained by shaped text caches, glyph/icon caches,
    /// and private font metadata (excluding shared font collections and CPU glyph atlas pages).
    #[doc(hidden)]
    pub fn private_cache_bytes(&mut self) -> u64 {
        let mut bytes = self
            .layouts
            .heap_bytes()
            .saturating_add(self.layouts.recycled_bytes())
            .saturating_add(self.grid_layouts.heap_bytes())
            .saturating_add(self.paragraphs.heap_bytes())
            .saturating_add(self.elisions.heap_bytes())
            .saturating_add(self.runs.heap_bytes())
            .saturating_add(self.shapes.map_bytes())
            .saturating_add(self.tabular.bytes())
            .saturating_add(self.family_stacks.heap_bytes())
            .saturating_add(self.feature_cache.heap_bytes())
            .saturating_add(self.glyph_cache.retained_bytes())
            .saturating_add(self.color_bytes)
            .saturating_add(self.color_icons.estimated_bytes())
            .saturating_add(self.animated_icons.estimated_bytes())
            .saturating_add(self.dynamic_icons.bytes())
            .saturating_add(self.private_font_metadata_bytes());
        if self.shared_fonts.is_none() {
            bytes = bytes.saturating_add(fonts::collection_heap_bytes(&self.fonts));
        }
        bytes as u64
    }

    /// Updates the `rune.text.fonts` heap gauge for this `TextSystem`'s font metadata without
    /// counting OS-mapped font bytes or double-counting shared collections/aliases/file tables.
    pub(crate) fn sync_fonts_gauge(&mut self) {
        if !procwatch::gauges_enabled() {
            return;
        }
        let mut bytes = self.private_font_metadata_bytes();
        if let Some(shared) = self.shared_fonts.as_ref() {
            shared.set_collection_gauge(fonts::collection_heap_bytes(&self.fonts));
        } else {
            bytes = bytes.saturating_add(fonts::collection_heap_bytes(&self.fonts));
        }
        self.fonts_gauge.set(bytes);
    }

    #[cfg(test)]
    pub(crate) fn fonts_gauge_bytes(&self) -> usize {
        self.fonts_gauge.bytes()
    }
}

/// Replays drained first-party `FontCollection` operations into Parley's `fontique::Collection`
/// sharing the exact same backing `Arc` and blob ID with zero byte copies.
pub(super) fn apply_ops_to_parley(parley: &mut ParleyCollection, ops: Vec<PendingOp>) {
    for op in ops {
        match op {
            PendingOp::RegisterBlob { blob, info } => {
                let ov = info.as_ref().map(|i| i.to_fontique());
                parley.register_fonts(blob.into_fontique(), ov);
            }
            PendingOp::UnregisterFont { family_name, width, style, weight } => {
                if let Some(id) = parley.family_id(&family_name) {
                    parley.unregister_font(
                        id,
                        width.into_fontique(),
                        style.into_fontique(),
                        weight.into_fontique(),
                    );
                }
            }
            PendingOp::SetFallbacks { key, family_names } => {
                let ids: Vec<_> = family_names
                    .iter()
                    .filter_map(|name| parley.family_id(name))
                    .collect();
                parley.set_fallbacks(key.into_fontique(), ids.into_iter());
            }
            PendingOp::AppendFallbacks { key, family_names } => {
                let ids: Vec<_> = family_names
                    .iter()
                    .filter_map(|name| parley.family_id(name))
                    .collect();
                parley.append_fallbacks(key.into_fontique(), ids.into_iter());
            }
            PendingOp::SetGenericFamilies { generic, family_names } => {
                let ids: Vec<_> = family_names
                    .iter()
                    .filter_map(|name| parley.family_id(name))
                    .collect();
                parley.set_generic_families(generic.into_fontique(), ids.into_iter());
            }
        }
    }
}
