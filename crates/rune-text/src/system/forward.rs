//! Thin forwarding methods on [`TextSystem`] delegating to [`crate::fonts::FontState`] and
//! flushing deferred invalidation and `rune.text.fonts` gauge sync updates.

use std::ops::Range;
use std::rc::Rc;

use rune_core::tok::{Family, TextStyle};
use rune_text_types::engine_types::Feature as FontFeature;
use rune_text_types::span::map::SpanMap;

use crate::fonts::blob::BlobBytes;
use crate::fonts::css::FontFamilyName;
use crate::fonts::fallback::Route;
use crate::fonts::family_features::{FamilyFeatureMap, FamilyFeatureOverride};
use crate::fonts::locale::Language;
use crate::fonts::script_fonts::{ScriptFallbackMap, ScriptTag};
use crate::fonts::shaped_runs::ShapedLayoutRuns;
use crate::fonts::system_fonts::AsyncWaker;
#[cfg(test)]
use crate::fonts::system_fonts::PreloadedFont;
#[cfg(test)]
use crate::{FaceWeights, FamilyId};
use crate::{Span, SpanStyle, TextSystem};

impl TextSystem {
    /// The sans and mono slots' families (CSS lists), as [`TextSystem::new`] or
    /// [`Self::set_families`] named them.
    #[inline]
    pub fn families(&self) -> (&str, &str) {
        self.font_state.families()
    }

    /// The opt-in preferred emoji font family ([`Self::set_emoji_family`]), or `None` when
    /// emoji fall back to selected colour fonts in the active stack and the system emoji font.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert_eq!(text.emoji_family(), None);
    /// text.set_emoji_family(Some("Twemoji"));
    /// assert_eq!(text.emoji_family(), Some("Twemoji"));
    /// ```
    #[inline]
    pub fn emoji_family(&self) -> Option<&str> {
        self.font_state.emoji_family()
    }

    /// Sets an opt-in preferred emoji font family (or comma-separated CSS family list) tried first
    /// for emoji graphemes (`Emoji_Presentation`, `U+FE0F`, ZWJ sequences, keycaps, skin tones,
    /// and regional-indicator flags) across every text slot (`Family::Sans`, `Family::Mono`,
    /// `Family::SystemMono`, `Family::Named`, and inline mono spans).
    ///
    /// Pass `None` or an empty / whitespace-only string to clear the override and restore default
    /// emoji fallback. Drops shaped layouts and advances [`crate::font_epoch`] and
    /// [`crate::measure`] only when the normalized value changes; returns `false` when unchanged.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert!(text.set_emoji_family(Some("Twemoji")));
    /// assert!(!text.set_emoji_family(Some("Twemoji")));
    /// assert!(text.set_emoji_family(None));
    /// assert_eq!(text.emoji_family(), None);
    /// ```
    #[inline]
    pub fn set_emoji_family(&mut self, family: Option<&str>) -> bool {
        let changed = self.font_state.set_emoji_family(family);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Updates this text system's preferred emoji family without touching measurement state, for
    /// `measure::with_text`'s thread-local measurer.
    #[inline]
    pub(crate) fn apply_emoji_family(&mut self, family: Option<&str>) {
        self.font_state.apply_emoji_family(family);
        self.flush_font_effects();
    }

    /// Puts `sans` and `mono` (CSS lists, as `AppSpec::families` takes them) behind the slots.
    /// Returns false, dropping nothing, when the slots already hold these families.
    #[inline]
    pub fn set_families(&mut self, sans: &str, mono: &str) -> bool {
        let changed = self
            .font_state
            .set_families(&mut self.sans, &mut self.mono, sans, mono);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Updates this text system's slots without touching measurement state, for
    /// `measure::with_text`'s thread-local measurer.
    #[inline]
    pub(crate) fn apply_families(&mut self, sans: &str, mono: &str) {
        self.font_state
            .apply_families(&mut self.sans, &mut self.mono, sans, mono);
        self.flush_font_effects();
    }

    /// Whether shaping `family` (with `has_mono_span` inline mono spans) can resolve
    /// `ui-monospace` and therefore needs the platform's system monospace families loaded.
    #[inline]
    pub(crate) fn needs_system_mono(&self, family: Family, has_mono_span: bool) -> bool {
        self.font_state.needs_system_mono(family, has_mono_span)
    }

    /// Synchronizes global language and script-fallback changes before layout checks
    /// [`Self::text_epoch`], so commits that reuse every text node still observe updates made
    /// through [`crate::set_language`] or [`crate::set_script_fonts`].
    #[doc(hidden)]
    #[inline]
    pub fn sync_external_fonts(&mut self) {
        self.font_state.sync_external_fonts();
        self.flush_font_effects();
        self.follow_unicode_line_breaks();
    }

    /// Single-load check across all global font/language/feature/fallback epochs and active TLS
    /// overrides, collapsing five per-call `follow_*` checks into one `Relaxed` load and
    /// predicted-not-taken branch on the warm layout path.
    #[inline(always)]
    pub(crate) fn follow_global_epochs(&mut self) {
        if let Some(next) = self
            .font_state
            .follow_global_epochs(self.layouts.last_global_epoch())
        {
            self.layouts.set_last_global_epoch(next);
            self.flush_font_effects();
        }
        self.follow_unicode_line_breaks();
    }

    /// Whether families, the emoji family, or runtime faces changed since this text system last
    /// followed them.
    #[doc(hidden)]
    #[inline]
    pub fn families_behind(&self) -> bool {
        self.font_state.families_behind()
    }

    /// Takes up the families and emoji family chosen since it last looked; true when either
    /// changed.
    #[doc(hidden)]
    #[inline]
    pub fn follow_chosen(&mut self) -> bool {
        let changed = self
            .font_state
            .follow_chosen(&mut self.sans, &mut self.mono);
        self.flush_font_effects();
        changed
    }

    /// The first available family name in the collection that `family` resolves to, following the
    /// same `named_list` / `family_list` fallback stack shaping uses.
    #[inline]
    pub fn resolved_family(&self, family: Family) -> Option<String> {
        self.font_state
            .resolved_family((&self.sans, &self.mono), family)
    }

    /// Sets (or clears when `css` parses to no features) the default OpenType features for
    /// `family` on this text system.
    #[inline]
    pub fn set_family_features(&mut self, family: impl AsRef<str>, css: impl AsRef<str>) -> bool {
        let changed = self.font_state.set_family_features(family, css);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Sets (or clears when `features` is empty) the default OpenType `(tag, value)` features for
    /// `family` on this text system. Returns `true` iff the registered defaults changed.
    #[inline]
    pub fn set_family_feature_list(
        &mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> bool {
        let changed = self.font_state.set_family_feature_list(family, features);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Removes any registered default OpenType features for `family` on this text system.
    #[inline]
    pub fn clear_family_features(&mut self, family: impl AsRef<str>) -> bool {
        let changed = self.font_state.clear_family_features(family);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Clears all per-family default OpenType features on this text system.
    #[inline]
    pub fn clear_all_family_features(&mut self) -> bool {
        let changed = self.font_state.clear_all_family_features();
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Replaces this text system's entire per-family default OpenType feature map with `entries`.
    #[inline]
    pub fn set_all_family_features<F, C>(
        &mut self,
        entries: impl IntoIterator<Item = (F, C)>,
    ) -> bool
    where
        F: AsRef<str>,
        C: AsRef<str>,
    {
        let changed = self.font_state.set_all_family_features(entries);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Registered default OpenType `(tag, value)` features for `family` on this text system.
    #[inline]
    pub fn family_features(&self, family: impl AsRef<str>) -> &[([u8; 4], u16)] {
        self.font_state.family_features(family)
    }

    /// All registered per-family default OpenType feature mappings on this text system.
    #[doc(hidden)]
    #[inline]
    pub fn family_features_map(&self) -> &FamilyFeatureMap {
        self.font_state.family_features_map()
    }

    #[inline]
    pub(crate) fn apply_family_features(&mut self, map: &FamilyFeatureMap) {
        self.font_state.apply_family_features(map);
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn follow_family_features(&mut self) -> bool {
        let changed = self.font_state.follow_family_features() | self.font_state.follow_family_size_adjust();
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[inline]
    pub(crate) fn face_family_features(
        &mut self,
        blob: &(impl BlobBytes + ?Sized),
        index: u32,
    ) -> Option<Rc<[([u8; 4], u16)]>> {
        self.font_state.face_family_features(blob, index)
    }

    #[inline]
    pub(crate) fn primary_family_features(
        &mut self,
        family: Family,
        weight: f32,
        italic: bool,
    ) -> Option<Rc<[([u8; 4], u16)]>> {
        let out = self.font_state.primary_family_features(
            (&self.sans, &self.mono),
            family,
            weight,
            italic,
        );
        self.flush_font_effects();
        out
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn family_feature_overrides(
        &mut self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        mono_style: bool,
        mono_spans: &SpanMap<()>,
        flat_styles: &[SpanStyle],
        base_features: &[FontFeature],
        explicit_trak: Option<bool>,
        resolved_features: &[(Range<usize>, Vec<FontFeature>)],
        predicted_default: Option<&[([u8; 4], u16)]>,
    ) -> Vec<FamilyFeatureOverride> {
        self.font_state.family_feature_overrides(
            layout,
            text,
            mono_style,
            mono_spans,
            flat_styles,
            base_features,
            explicit_trak,
            resolved_features,
            predicted_default,
        )
    }

    /// Whether runtime-added faces (or browser `document.fonts` updates on `wasm32`) arrived
    /// since this text system last followed them.
    #[doc(hidden)]
    #[inline]
    pub fn full_faces_behind(&self) -> bool {
        self.font_state.full_faces_behind()
    }

    /// Takes up the faces that arrived since it last looked; true when any did.
    #[doc(hidden)]
    #[inline]
    pub fn follow_full_faces(&mut self) -> bool {
        let changed = self.font_state.follow_full_faces((&self.sans, &self.mono));
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn swap_faces(&mut self, faces: &[crate::fonts::blob::FontBlob]) -> Vec<FamilyId> {
        let out = self.font_state.swap_faces(faces);
        self.flush_font_effects();
        out
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn swap_faces_with(
        &mut self,
        faces: &[crate::fonts::blob::FontBlob],
        declared: &[FaceWeights],
    ) -> Vec<FamilyId> {
        let out = self.font_state.swap_faces_with(faces, declared);
        self.flush_font_effects();
        out
    }

    #[inline]
    pub(crate) fn check_embedded_inter_demand(
        &self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        style: TextStyle,
        spans: &[Span],
        flat_styles: &[SpanStyle],
    ) {
        self.font_state
            .check_embedded_inter_demand(layout, text, style, spans, flat_styles);
    }

    /// The language this text system shapes in.
    #[inline]
    pub fn language(&self) -> Option<Language> {
        self.font_state.language()
    }

    /// The active language tag for this text system: [`crate::set_language`]'s latest choice when
    /// it changed since this text system last shaped, else [`Self::language`].
    #[doc(hidden)]
    #[inline]
    pub fn current_language(&self) -> Option<Language> {
        self.font_state.current_language()
    }

    /// Shapes in `language` from now on, dropping layouts shaped in another.
    #[inline]
    pub fn set_language(&mut self, language: Option<Language>) -> bool {
        let changed = self.font_state.set_language(language);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[inline]
    pub(crate) fn follow_language(&mut self) {
        self.font_state.follow_language();
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn follow_lazy_pua_registration(&mut self) -> bool {
        let changed = self.font_state.follow_lazy_pua_registration();
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[inline]
    pub(crate) fn ensure_lazy_pua_fonts(&mut self, text: &str) {
        self.font_state
            .ensure_lazy_pua_fonts((&self.sans, &self.mono), text);
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn active_lazy_pua_families(&self) -> Vec<String> {
        self.font_state.active_lazy_pua_families()
    }

    #[inline]
    pub(crate) fn lazy_pua_families_for(&self, text: &str) -> (Vec<Range<usize>>, Vec<String>) {
        self.font_state.lazy_pua_families_for(text)
    }

    #[inline]
    pub(crate) fn follow_on_demand(&mut self) -> bool {
        let changed = self.font_state.follow_on_demand();
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[inline]
    pub(crate) fn on_demand_fallback_families(&self) -> Vec<String> {
        self.font_state.on_demand_fallback_families()
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn request_on_demand_fonts<S: AsRef<[FontFamilyName<'static>]>>(
        &mut self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        style: TextStyle,
        spans: &[Span],
        sans: &[FontFamilyName<'_>],
        mono: &[FontFamilyName<'_>],
        span_families: &[(Range<usize>, S)],
        script_families: &[(Range<usize>, S)],
        routes: &[(Range<usize>, Route)],
    ) {
        self.font_state.request_on_demand_fonts(
            layout,
            text,
            style,
            spans,
            sans,
            mono,
            span_families,
            script_families,
            routes,
        );
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn optical_scale_corrections(
        &mut self,
        layout: &impl ShapedLayoutRuns,
        text: &str,
        layout_scale: f32,
        base_family: Family,
        flat_styles: &[SpanStyle],
        mono_spans: &SpanMap<()>,
        script_runs: &[(Range<usize>, [u8; 4])],
    ) -> Vec<(Range<usize>, f32)> {
        self.font_state.optical_scale_corrections(
            (&self.sans, &self.mono),
            layout,
            text,
            layout_scale,
            base_family,
            flat_styles,
            mono_spans,
            script_runs,
        )
    }

    /// Sets (or clears, when `family` is empty/whitespace) the fallback font family (or
    /// comma-separated CSS family list) for ISO 15924 `script` on this text system.
    ///
    /// ```
    /// use rune_text::TextSystem;
    ///
    /// let mut text = TextSystem::default();
    /// assert!(text.set_script_fallback(*b"Hebr", "SBL Hebrew"));
    /// assert!(!text.set_script_fallback(*b"Hebr", "SBL Hebrew"));
    /// assert_eq!(text.script_fallback(*b"Hebr"), &["SBL Hebrew"]);
    /// ```
    #[inline]
    pub fn set_script_fallback(
        &mut self,
        script: impl Into<ScriptTag>,
        family: impl AsRef<str>,
    ) -> bool {
        let changed = self.font_state.set_script_fallback(script, family);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Appends `family` (or comma-separated CSS family list, deduplicated) to the fallback list
    /// for ISO 15924 `script` on this text system.
    #[inline]
    pub fn add_script_fallback(
        &mut self,
        script: impl Into<ScriptTag>,
        family: impl AsRef<str>,
    ) -> bool {
        let changed = self.font_state.add_script_fallback(script, family);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Removes any registered fallback families for `script` on this text system.
    #[inline]
    pub fn clear_script_fallback(&mut self, script: impl Into<ScriptTag>) -> bool {
        let changed = self.font_state.clear_script_fallback(script);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Replaces this text system's entire per-script fallback map with `entries`.
    #[inline]
    pub fn set_script_fallbacks<S, F>(&mut self, entries: impl IntoIterator<Item = (S, F)>) -> bool
    where
        S: Into<ScriptTag>,
        F: AsRef<str>,
    {
        let changed = self.font_state.set_script_fallbacks(entries);
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    /// Registered fallback family names for `script` on this text system (empty if none).
    #[inline]
    pub fn script_fallback(&self, script: impl Into<ScriptTag>) -> &[String] {
        self.font_state.script_fallback(script)
    }

    /// All registered per-script fallback mappings on this text system.
    #[doc(hidden)]
    #[inline]
    pub fn script_fallbacks_map(&self) -> &ScriptFallbackMap {
        self.font_state.script_fallbacks_map()
    }

    #[inline]
    pub(crate) fn apply_script_fallbacks(&mut self, map: &ScriptFallbackMap) {
        self.font_state.apply_script_fallbacks(map);
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn follow_script_fonts(&mut self) -> bool {
        let changed = self.font_state.follow_script_fonts();
        if changed {
            self.flush_font_effects();
        }
        changed
    }

    #[doc(hidden)]
    #[inline]
    pub fn set_async_fallback_waker(&mut self, waker: Option<AsyncWaker>) {
        self.font_state.set_async_fallback_waker(waker);
    }

    #[doc(hidden)]
    #[inline]
    pub fn async_fallbacks_enabled(&self) -> bool {
        self.font_state.async_fallbacks_enabled()
    }

    #[doc(hidden)]
    #[inline]
    pub fn async_fallbacks_ready(&self) -> bool {
        self.font_state.async_fallbacks_ready()
    }

    #[doc(hidden)]
    #[inline]
    pub fn async_fallbacks_unresolved(&self) -> bool {
        self.font_state.async_fallbacks_unresolved()
    }

    #[doc(hidden)]
    #[inline]
    pub fn follow_async_fallbacks(&mut self) -> bool {
        let changed = self
            .font_state
            .follow_async_fallbacks((&self.sans, &self.mono));
        self.flush_font_effects();
        changed
    }

    #[inline]
    pub(crate) fn load_slot_fallbacks(&mut self) {
        self.font_state
            .load_slot_fallbacks((&self.sans, &self.mono));
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn sync_cjk_fallbacks(&mut self) {
        self.font_state.sync_cjk_fallbacks((&self.sans, &self.mono));
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn preferred_emoji_family_names(&mut self) -> Vec<String> {
        let out = self
            .font_state
            .preferred_emoji_family_names((&self.sans, &self.mono));
        self.flush_font_effects();
        out
    }

    #[inline]
    pub(crate) fn selected_color_family_names(
        &mut self,
        family: Family,
        mono_span: bool,
    ) -> Vec<String> {
        self.font_state
            .selected_color_family_names((&self.sans, &self.mono), family, mono_span)
    }

    #[inline]
    pub(crate) fn keyboard_family_names(&mut self) -> Vec<String> {
        self.font_state
            .keyboard_family_names((&self.sans, &self.mono))
    }

    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(crate) fn load_fallbacks(
        &mut self,
        text: &str,
        style: TextStyle,
        spans: &[Span],
        mono_spans: &SpanMap<()>,
        span_styles: &[SpanStyle],
        routes: &[(Range<usize>, Route)],
        language: Option<Language>,
    ) {
        self.font_state.load_fallbacks(
            (&self.sans, &self.mono),
            text,
            style,
            spans,
            mono_spans,
            span_styles,
            routes,
            language,
        );
        self.flush_font_effects();
    }

    #[inline]
    pub(crate) fn load_cjk_overrides(
        &mut self,
        text: &str,
        style: TextStyle,
        overrides: &[(Range<usize>, Option<Language>)],
    ) {
        self.font_state
            .load_cjk_overrides((&self.sans, &self.mono), text, style, overrides);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn add_fallback_emoji(&mut self, family: &str, files: Vec<std::path::PathBuf>) {
        self.font_state.add_fallback_emoji(family, files);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn add_symbol_files(&mut self, files: Vec<std::path::PathBuf>) {
        self.font_state.add_symbol_files(files);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn register_symbol_family_ids(&mut self, ids: Vec<FamilyId>) {
        self.font_state.register_symbol_family_ids(ids);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn load_symbol_fonts(&mut self) {
        self.font_state.load_symbol_fonts((&self.sans, &self.mono));
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn add_symbol_entries(&mut self, entries: Vec<PreloadedFont>) {
        self.font_state.add_symbol_entries(entries);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn register_script_entries(
        &mut self,
        index: usize,
        entries: Vec<PreloadedFont>,
    ) -> bool {
        let out = self.font_state.register_script_entries(index, entries);
        self.flush_font_effects();
        out
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn register_cjk_entries(&mut self, entries: Vec<PreloadedFont>) -> bool {
        let out = self.font_state.register_cjk_entries(entries);
        self.flush_font_effects();
        out
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn push_installed_family_for_test(
        &mut self,
        name: String,
        entries: Vec<(std::path::PathBuf, crate::FontBlob)>,
    ) {
        self.font_state
            .push_installed_family_for_test(name, entries);
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    #[inline]
    pub fn set_defer_async_fallbacks_for_test(&mut self, defer: bool) {
        self.font_state.set_defer_async_fallbacks_for_test(defer);
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn active_family_ids(&mut self, family: Family, mono_span: bool) -> Rc<[FamilyId]> {
        self.font_state
            .active_family_ids((&self.sans, &self.mono), family, mono_span)
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn load_installed_maybe_async(&mut self, list: &str, emoji_mode: bool) {
        self.font_state
            .load_installed_maybe_async((&self.sans, &self.mono), list, emoji_mode);
        self.flush_font_effects();
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn keyboard_coverage_ids(&mut self, prefer_apple_ui: bool) -> Vec<FamilyId> {
        self.font_state
            .keyboard_coverage_ids((&self.sans, &self.mono), prefer_apple_ui)
    }
}
