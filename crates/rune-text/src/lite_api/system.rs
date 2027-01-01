//! `FontConfig` and `TextSystem` core struct, lifecycle, family, smoothing, and cache methods.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::hash::BuildHasher;
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rune_core::color::Color;
use rune_core::machine::Effects;
use rune_core::tok::Family;
use rune_paint::atlas::FillDriftSource;

use super::atlas::{Atlas, GlyphQuad};
use super::dynicon::DynamicIconCache;
use super::engine::BrokenParagraph;
use super::fonts::{FamilyFeatureMap, FamilySizeAdjustMap, FontFace, ScriptFallbackMap, ScriptTag, TextEmojiFallback};
use super::layout::{CachedElision, LayoutId};
use super::locales::Language;
use super::measurer::TextMeasurer;
use super::outline::{Emit, PathEffect};
use super::paragraphs::{ParagraphLayout, TextLayout};
use super::raster::{ApplePipeline, FontSmoothing, GlyphEffect, SubpixelOrder, TextTuning};
use super::span::{ColorSpan, Span};

#[derive(Clone, Default)]
pub struct FontConfig {
    sans: String,
    mono: String,
    system_fonts: Option<bool>,
    emoji_family: Option<String>,
    script_fallbacks: ScriptFallbackMap,
    family_features: FamilyFeatureMap,
    family_size_adjust: FamilySizeAdjustMap,
    language: Option<Language>,
    measurer: Option<Rc<dyn TextMeasurer>>,
}

impl fmt::Debug for FontConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FontConfig")
            .field("sans", &self.sans)
            .field("mono", &self.mono)
            .field("system_fonts", &self.system_fonts)
            .field("has_measurer", &self.measurer.is_some())
            .finish()
    }
}

impl FontConfig {
    pub fn new() -> Self { Self::default() }
    pub fn fonts(self, _fonts: &[&'static [u8]]) -> Self { self }
    pub fn with_font(self, _bytes: impl Into<Arc<[u8]>>) -> Self { self }
    pub fn with_font_face(self, _bytes: impl Into<Arc<[u8]>>, _face: FontFace) -> Self { self }
    pub fn lazy_pua_fonts(self, _fonts: &[&'static [u8]]) -> Self { self }
    pub fn bundled_fonts(self, _enabled: bool) -> Self { self }
    pub fn families(mut self, sans: impl Into<String>, mono: impl Into<String>) -> Self {
        self.sans = sans.into();
        self.mono = mono.into();
        self
    }
    pub fn system_fonts(mut self, enabled: bool) -> Self { self.system_fonts = Some(enabled); self }
    pub fn emoji_family(mut self, family: impl AsRef<str>) -> Self {
        self.emoji_family = super::fonts::normalize_emoji_family(Some(family.as_ref()));
        self
    }
    pub fn script_fallback(mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> Self {
        let list = super::fonts::parse_script_families(family.as_ref());
        if !list.is_empty() {
            self.script_fallbacks.insert(script.into().as_bytes(), list);
        }
        self
    }
    pub fn family_features(self, family: impl AsRef<str>, css: impl AsRef<str>) -> Self {
        let list = super::styles::parse_css_features(css.as_ref());
        self.family_feature_list(family, list)
    }
    pub fn family_feature_list(
        mut self,
        family: impl AsRef<str>,
        features: impl IntoIterator<Item = ([u8; 4], u16)>,
    ) -> Self {
        if let Some(key) = super::fonts::normalize_family_feature_key(family.as_ref()) {
            let list = super::fonts::normalize_feature_list(features);
            if !list.is_empty() {
                self.family_features.insert(key, list);
            }
        }
        self
    }
    pub fn family_size_adjust(mut self, family: impl AsRef<str>, factor: f32) -> Self {
        if let Some(key) = super::fonts::normalize_family_feature_key(family.as_ref()) {
            match super::fonts::normalize_family_size_adjust(factor) {
                Some(val) => { self.family_size_adjust.insert(key, val); }
                None => { self.family_size_adjust.remove(&key); }
            }
        }
        self
    }
    pub fn language(mut self, tag: impl AsRef<str>) -> Self {
        self.language = Language::parse(tag.as_ref()).ok();
        self
    }
    pub fn measurer(mut self, measurer: Rc<dyn TextMeasurer>) -> Self { self.measurer = Some(measurer); self }
    pub fn sans(&self) -> &str { &self.sans }
    pub fn mono(&self) -> &str { &self.mono }
    pub fn system_fonts_override(&self) -> Option<bool> { self.system_fonts }
    pub fn has_measurer(&self) -> bool { self.measurer.is_some() }
}

pub struct TextSystem {
    pub sans: String,
    pub mono: String,
    pub atlas: Atlas,
    pub shaped: u32,
    pub rebroken: u32,
    #[doc(hidden)]
    pub smoothing: FontSmoothing,
    tuning: TextTuning,
    pub(super) dynamic_icons: DynamicIconCache,
    pub(super) empty_layout: Rc<BrokenParagraph>,
    #[cfg(feature = "text-system-core")]
    pub(super) engine: Option<crate::system_text::SystemTextEngine>,
    #[cfg(feature = "text-system-core")]
    pub(super) ink_spans: Vec<(u32, u32, u32)>,
    emoji: Option<String>,
    text_emoji_fallback: TextEmojiFallback,
    language: Option<Language>,
    script_fallbacks: ScriptFallbackMap,
    family_features: FamilyFeatureMap,
    family_size_adjust: FamilySizeAdjustMap,
    subpixel: SubpixelOrder,
    apple_pipeline: ApplePipeline,
    outline_gliding: bool,
    respect_user_smoothing: bool,
    per_glyph_letter_spacing: bool,
    emit: Emit,
    isolated: bool,
    system_fonts: Option<bool>,
    measurer: Option<Rc<dyn TextMeasurer>>,
    epoch: u64,
}

impl Default for TextSystem {
    fn default() -> Self {
        Self::new(&[], ("Inter", "ui-monospace"))
    }
}

impl TextSystem {
    pub fn new(_fonts: &[&'static [u8]], families: (&str, &str)) -> Self {
        Self {
            sans: families.0.to_owned(),
            mono: families.1.to_owned(),
            atlas: Atlas::new(),
            shaped: 0,
            rebroken: 0,
            smoothing: FontSmoothing::Off,
            tuning: TextTuning::DEFAULT,
            dynamic_icons: DynamicIconCache::default(),
            empty_layout: Rc::new(BrokenParagraph::empty()),
            #[cfg(feature = "text-system-core")]
            engine: crate::system_text::SystemTextEngine::new(),
            #[cfg(feature = "text-system-core")]
            ink_spans: Vec::new(),
            emoji: None,
            text_emoji_fallback: TextEmojiFallback::Text,
            language: None,
            script_fallbacks: ScriptFallbackMap::new(),
            family_features: FamilyFeatureMap::new(),
            family_size_adjust: FamilySizeAdjustMap::new(),
            subpixel: SubpixelOrder::Flat,
            apple_pipeline: ApplePipeline::UNSMOOTHED,
            outline_gliding: false,
            respect_user_smoothing: false,
            per_glyph_letter_spacing: false,
            emit: Emit::Atlas,
            isolated: false,
            system_fonts: None,
            measurer: None,
            epoch: 0,
        }
    }

    pub fn with_config(config: FontConfig) -> Self {
        let sans = if config.sans.is_empty() { "Inter".to_owned() } else { config.sans };
        let mono = if config.mono.is_empty() { "ui-monospace".to_owned() } else { config.mono };
        let mut ts = Self::new(&[], (&sans, &mono));
        ts.isolated = true;
        ts.system_fonts = config.system_fonts;
        ts.emoji = config.emoji_family;
        ts.script_fallbacks = config.script_fallbacks;
        ts.family_features = config.family_features;
        ts.family_size_adjust = config.family_size_adjust;
        ts.language = config.language;
        ts.measurer = config.measurer;
        ts
    }

    pub fn for_window(fonts: &[&'static [u8]], families: (&str, &str)) -> Self { Self::new(fonts, families) }
    pub fn for_child_surface() -> Self { Self::default() }
    pub fn add_font_bytes(&mut self, _bytes: impl Into<Arc<[u8]>>) -> Vec<String> { Vec::new() }
    pub fn add_font_bytes_with(&mut self, _bytes: impl Into<Arc<[u8]>>, _face: FontFace) -> Vec<String> { Vec::new() }
    pub fn add_static_font_bytes(&mut self, _bytes: &'static [u8]) -> Vec<String> { Vec::new() }
    pub fn add_static_font_bytes_with(&mut self, _bytes: &'static [u8], _face: FontFace) -> Vec<String> { Vec::new() }
    pub fn is_isolated(&self) -> bool { self.isolated }
    pub fn system_fonts_allowed(&self) -> bool {
        self.system_fonts.unwrap_or_else(super::fonts::system_fonts::system_fonts_enabled)
    }
    pub fn load_installed(&mut self, _list: &str) {}
    pub fn shares_fonts(&self) -> bool { false }
    pub fn shared_font_collection_bytes(&mut self) -> u64 { 0 }
    pub fn private_cache_bytes(&mut self) -> u64 { 0 }

    pub fn families(&self) -> (&str, &str) { (&self.sans, &self.mono) }
    pub fn emoji_family(&self) -> Option<&str> { self.emoji.as_deref() }
    pub fn set_emoji_family(&mut self, family: Option<&str>) -> bool {
        let next = super::fonts::normalize_emoji_family(family);
        let changed = self.emoji != next;
        self.emoji = next;
        changed
    }
    pub fn set_families(&mut self, sans: &str, mono: &str) -> bool {
        if self.sans == sans && self.mono == mono {
            return false;
        }
        self.sans.clear();
        self.sans.push_str(sans);
        self.mono.clear();
        self.mono.push_str(mono);
        self.epoch = self.epoch.wrapping_add(1);
        true
    }
    pub fn per_glyph_letter_spacing(&self) -> bool { self.per_glyph_letter_spacing }
    pub fn set_per_glyph_letter_spacing(&mut self, enabled: bool) -> bool {
        if self.per_glyph_letter_spacing == enabled { return false; }
        self.per_glyph_letter_spacing = enabled;
        self.epoch = self.epoch.wrapping_add(1);
        true
    }
    pub fn text_emoji_fallback(&self) -> TextEmojiFallback { self.text_emoji_fallback }
    pub fn set_text_emoji_fallback(&mut self, mode: TextEmojiFallback) -> bool {
        if self.text_emoji_fallback == mode { return false; }
        self.text_emoji_fallback = mode;
        self.epoch = self.epoch.wrapping_add(1);
        true
    }
    pub fn text_epoch(&self) -> u64 { self.epoch }
    pub fn take_measured_unresolved_fallback(&mut self) -> bool { false }
    pub fn sync_external_fonts(&mut self) {}
    pub fn families_behind(&self) -> bool { false }
    pub fn follow_chosen(&mut self) -> bool { false }
    pub fn full_faces_behind(&self) -> bool { false }
    pub fn follow_full_faces(&mut self) -> bool { false }
    pub fn resolved_family(&self, family: Family) -> Option<String> {
        match family {
            Family::Sans => Some(self.sans.clone()),
            Family::Mono | Family::SystemMono => Some(self.mono.clone()),
            Family::Named(n) => Some(n.to_owned()),
        }
    }

    pub fn language(&self) -> Option<Language> { self.language }
    pub fn current_language(&self) -> Option<Language> { self.language }
    pub fn set_language(&mut self, language: Option<Language>) -> bool {
        let changed = self.language != language;
        self.language = language;
        changed
    }

    pub fn set_script_fallback(&mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> bool {
        let list = super::fonts::parse_script_families(family.as_ref());
        let key = script.into().as_bytes();
        if list.is_empty() {
            self.script_fallbacks.remove(&key).is_some()
        } else {
            self.script_fallbacks.insert(key, list.clone()).as_ref() != Some(&list)
        }
    }
    pub fn add_script_fallback(&mut self, script: impl Into<ScriptTag>, family: impl AsRef<str>) -> bool {
        let list = super::fonts::parse_script_families(family.as_ref());
        if list.is_empty() { return false; }
        let entry = self.script_fallbacks.entry(script.into().as_bytes()).or_default();
        let before = entry.len();
        for f in list { if !entry.contains(&f) { entry.push(f); } }
        entry.len() != before
    }
    pub fn clear_script_fallback(&mut self, script: impl Into<ScriptTag>) -> bool {
        self.script_fallbacks.remove(&script.into().as_bytes()).is_some()
    }
    pub fn set_script_fallbacks<S: Into<ScriptTag>, F: AsRef<str>>(&mut self, entries: impl IntoIterator<Item = (S, F)>) -> bool {
        let next = super::fonts::build_script_map(entries);
        let changed = self.script_fallbacks != next;
        self.script_fallbacks = next;
        changed
    }
    pub fn script_fallback(&self, script: impl Into<ScriptTag>) -> &[String] {
        self.script_fallbacks.get(&script.into().as_bytes()).map_or(&[], Vec::as_slice)
    }
    pub fn script_fallbacks_map(&self) -> &ScriptFallbackMap { &self.script_fallbacks }

    pub fn set_family_features(&mut self, family: impl AsRef<str>, css: impl AsRef<str>) -> bool {
        self.set_family_feature_list(family, super::styles::parse_css_features(css.as_ref()))
    }
    pub fn set_family_feature_list(&mut self, family: impl AsRef<str>, features: impl IntoIterator<Item = ([u8; 4], u16)>) -> bool {
        let Some(key) = super::fonts::normalize_family_feature_key(family.as_ref()) else { return false };
        let list = super::fonts::normalize_feature_list(features);
        if list.is_empty() {
            self.family_features.remove(&key).is_some()
        } else {
            self.family_features.insert(key, list.clone()).as_ref() != Some(&list)
        }
    }
    pub fn clear_family_features(&mut self, family: impl AsRef<str>) -> bool {
        super::fonts::normalize_family_feature_key(family.as_ref()).is_some_and(|k| self.family_features.remove(&k).is_some())
    }
    pub fn clear_all_family_features(&mut self) -> bool {
        let had = !self.family_features.is_empty();
        self.family_features.clear();
        had
    }
    pub fn set_all_family_features<F: AsRef<str>, C: AsRef<str>>(&mut self, entries: impl IntoIterator<Item = (F, C)>) -> bool {
        let next = super::fonts::build_family_feature_map(entries);
        let changed = self.family_features != next;
        self.family_features = next;
        changed
    }
    pub fn family_features(&self, family: impl AsRef<str>) -> &[([u8; 4], u16)] {
        super::fonts::normalize_family_feature_key(family.as_ref())
            .and_then(|k| self.family_features.get(&k))
            .map_or(&[], Vec::as_slice)
    }
    pub fn family_features_map(&self) -> &FamilyFeatureMap { &self.family_features }

    pub fn set_family_size_adjust(&mut self, family: impl AsRef<str>, factor: f32) -> bool {
        let Some(key) = super::fonts::normalize_family_feature_key(family.as_ref()) else { return false };
        match super::fonts::normalize_family_size_adjust(factor) {
            None => self.family_size_adjust.remove(&key).is_some(),
            Some(val) => self.family_size_adjust.insert(key, val).map(f32::to_bits) != Some(val.to_bits()),
        }
    }
    pub fn clear_family_size_adjust(&mut self, family: impl AsRef<str>) -> bool {
        super::fonts::normalize_family_feature_key(family.as_ref()).is_some_and(|k| self.family_size_adjust.remove(&k).is_some())
    }
    pub fn clear_all_family_size_adjust(&mut self) -> bool {
        let had = !self.family_size_adjust.is_empty();
        self.family_size_adjust.clear();
        had
    }
    pub fn family_size_adjust(&self, family: impl AsRef<str>) -> Option<f32> {
        super::fonts::normalize_family_feature_key(family.as_ref()).and_then(|k| self.family_size_adjust.get(&k).copied())
    }
    pub fn family_size_adjust_map(&self) -> &FamilySizeAdjustMap { &self.family_size_adjust }

    pub fn set_async_fallback_waker(&mut self, _waker: Option<Arc<dyn Fn() + Send + Sync>>) {}
    pub fn async_fallbacks_enabled(&self) -> bool { false }
    pub fn async_fallbacks_ready(&self) -> bool { false }
    pub fn async_fallbacks_unresolved(&self) -> bool { false }
    pub fn follow_async_fallbacks(&mut self) -> bool { false }
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn push_installed_family_for_test(
        &mut self,
        _name: String,
        _entries: Vec<(std::path::PathBuf, super::fontdb::blob::FontBlob)>,
    ) {}
    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)]
    pub fn set_defer_async_fallbacks_for_test(&mut self, _defer: bool) {}

    pub fn with_measurer(mut self, measurer: Rc<dyn TextMeasurer>) -> Self { self.measurer = Some(measurer); self }
    pub fn set_measurer(&mut self, measurer: Option<Rc<dyn TextMeasurer>>) { self.measurer = measurer; }
    pub fn measurer(&self) -> Option<&Rc<dyn TextMeasurer>> { self.measurer.as_ref() }
    pub fn has_measurer(&self) -> bool { self.measurer.is_some() }
    pub fn invalidate_measurements(&mut self) { self.epoch = self.epoch.wrapping_add(1); }

    pub fn begin_frame(&mut self) {
        let _ = self.begin_frame_pinned(0);
    }
    pub fn forget_raster_state(&mut self) { self.atlas.bump_global_clock(); }
    pub fn has_masks(&self) -> bool { !self.atlas.data.is_empty() }
    pub fn release_masks(&mut self) {
        // Drop only cached atlas pixels and placements; keep `SystemTextEngine` font faces so
        // retained `BrokenParagraph` `font_id` handles stay valid and re-rasterize cleanly.
        self.atlas.invalidate();
    }
    pub fn release_masks_keeping_backing(&mut self) { self.release_masks(); }
    pub fn release_hidden(&mut self) {
        self.release_masks();
        #[cfg(feature = "text-system-core")]
        self.ink_spans.clear();
        self.dynamic_icons.trim();
    }
    pub fn begin_frame_pinned(&mut self, pinned_mask: u32) -> Option<Duration> {
        self.begin_frame_with_pins(pinned_mask, pinned_mask != 0)
    }
    pub fn begin_frame_with_pins(&mut self, pinned_pages: u32, _pin_outlines: bool) -> Option<Duration> {
        self.atlas.begin_frame_with_pins(pinned_pages);
        #[cfg(feature = "text-system-core")]
        self.ink_spans.clear();
        None
    }
    pub fn mask_cache_frame(&mut self, _frame: bool) -> Option<Duration> { None }

    pub fn color_glyph(&self, _color: u32) -> &rune_image::pixels::Pixels {
        static EMPTY: OnceLock<rune_image::pixels::Pixels> = OnceLock::new();
        EMPTY.get_or_init(rune_image::pixels::Pixels::new)
    }
    pub fn color_glyph_opt(&self, _color: u32) -> Option<&rune_image::pixels::Pixels> { None }
    pub fn set_glyph_inks(&mut self, _element: Color, spans: &[Span]) {
        #[cfg(feature = "text-system-core")]
        {
            self.ink_spans.clear();
            for (i, s) in spans.iter().enumerate() {
                if s.start < s.end && s.color.is_some() {
                    if let Some(ink) = i.checked_add(1).and_then(|n| u32::try_from(n).ok()) {
                        self.ink_spans.push((s.start, s.end, ink));
                    }
                }
            }
        }
        #[cfg(not(feature = "text-system-core"))]
        { let _ = spans; }
    }
    pub fn set_glyph_color_inks(&mut self, _element: Color, spans: &[ColorSpan]) {
        #[cfg(feature = "text-system-core")]
        {
            self.ink_spans.clear();
            for (i, s) in spans.iter().enumerate() {
                if s.start < s.end {
                    if let Some(ink) = i.checked_add(1).and_then(|n| u32::try_from(n).ok()) {
                        self.ink_spans.push((s.start, s.end, ink));
                    }
                }
            }
        }
        #[cfg(not(feature = "text-system-core"))]
        { let _ = spans; }
    }

    pub fn direct_write(&mut self) -> bool { false }
    pub fn font_smoothing(&self) -> FontSmoothing { self.smoothing }
    pub fn set_font_smoothing(&mut self, mode: FontSmoothing) { self.smoothing = mode; }
    pub fn text_tuning(&self) -> TextTuning { self.tuning }
    pub fn set_text_tuning(&mut self, tuning: TextTuning) -> bool {
        let next = tuning.sanitized();
        let changed = self.tuning.key_bits() != next.key_bits();
        self.tuning = next;
        changed
    }
    #[doc(hidden)]
    pub fn sync_system_font_smoothing_if_changed(&mut self) -> (bool, bool) { (false, false) }
    pub fn outline_gliding(&self) -> bool { self.outline_gliding }
    pub fn set_outline_gliding(&mut self, enabled: bool) -> bool {
        let changed = self.outline_gliding != enabled;
        self.outline_gliding = enabled;
        changed
    }
    pub fn draws_outline_glides(&self) -> bool { false }
    pub fn has_pending_smoothing_change(&mut self) -> bool { false }
    pub fn emit_key(&self) -> u64 { self.atlas.global_clock() }
    pub fn emit_key_global(&self) -> u64 { self.atlas.global_clock() }
    pub fn emit_key_alpha_atlas(&self) -> u64 { self.atlas.page_epoch(0) }
    pub fn set_glyph_effect(&mut self, _effect: Option<GlyphEffect>) {}
    pub fn set_calibrate_baseline(&mut self, _on: bool) {}
    #[doc(hidden)]
    pub fn set_platform_scale(&mut self, _window_scale: f32, _zoom: f32) {}
    #[doc(hidden)]
    pub fn platform_scale_for(&self, layout_scale: f32) -> f32 { layout_scale }
    pub fn touch_quad(&mut self, _page: u16, _texels: u32) {}
    pub fn glyph_shifts(&self) -> HashMap<[u32; 3], f32> { HashMap::new() }
    pub fn coverage_exponent(&self, _fill: [f32; 4]) -> f32 { 1.0 }
    pub fn subpixel_order(&self) -> SubpixelOrder { self.subpixel }
    pub fn needs_subpixel_detection(&self) -> bool { false }
    pub fn set_subpixel_order(&mut self, order: SubpixelOrder) -> bool {
        let changed = self.subpixel != order;
        self.subpixel = order;
        changed
    }
    pub fn set_detected_subpixel_order(&mut self, order: SubpixelOrder) -> bool { self.set_subpixel_order(order) }
    pub fn set_respect_user_font_smoothing(&mut self, respect: bool) -> bool {
        let changed = self.respect_user_smoothing != respect;
        self.respect_user_smoothing = respect;
        changed
    }
    pub fn respect_user_font_smoothing(&self) -> bool { self.respect_user_smoothing }
    pub fn apple_pipeline(&self) -> ApplePipeline { self.apple_pipeline }
    pub fn set_apple_pipeline(&mut self, pipeline: ApplePipeline) { self.apple_pipeline = pipeline; }
    pub fn set_glide(&mut self, _glide: [f32; 2]) {}

    pub fn draws_outlines(&self) -> bool { false }
    pub fn keep_outline_moving(&mut self, _node: u64) {}
    pub fn begin_text(&mut self, _node: u64, _moving: bool) -> Effects<PathEffect> { Effects::none() }
    #[doc(hidden)]
    #[inline]
    pub fn is_landing_text(&self, _node: u64) -> bool { false }
    pub fn set_emit(&mut self, emit: Emit) { self.emit = emit; }
    pub fn emit(&self) -> Emit { self.emit }
    pub fn moving_emit(&self) -> Emit { Emit::Atlas }
    pub fn copy_glyph_mask(&self, quad: &GlyphQuad, out: &mut Vec<u8>) -> Option<(u32, u32)> {
        self.atlas.copy_glyph_mask(quad, out)
    }
    pub fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) { (Vec::new(), 0) }
    #[doc(hidden)]
    #[must_use]
    #[inline]
    pub fn materialize_cpu_glyphs(
        &mut self,
        _instances: &mut [rune_paint::Instance],
        _scratch_outlines: &mut super::outline::OutlineStore,
    ) -> bool {
        true
    }

    pub fn supersede(&mut self, _shape: u64) {}
    pub fn forget_diff(&mut self) {}
    pub fn end_commit(&mut self) {}
    pub fn rest(&mut self) -> bool { false }
    pub fn rest_held_only(&mut self) -> bool { false }
    pub fn trim_idle_paragraph_layout(&mut self, _laid: &mut Rc<ParagraphLayout>) -> bool { false }
    pub fn trim_unused(&mut self) {}
    pub fn trim_after_view_close(&mut self) -> bool { false }
    pub fn layout_keys(&self) -> rune_core::HashSet<u64> { rune_core::HashSet::default() }
    pub fn keep_prepared<S: BuildHasher>(&mut self, _before: &HashSet<u64, S>, _budget: usize) -> usize { 0 }
    pub fn get_elision(&mut self, _key: u64) -> Option<CachedElision> { None }
    pub fn insert_elision(&mut self, _key: u64, _shape: u64, _drawn_len: usize, _value: CachedElision) {}
    pub fn touch_kept_layouts(&mut self) {}
    pub fn touch_kept_layouts_now(&mut self) {}
    pub fn cached_layout_count(&self) -> usize { 0 }
    pub fn cached_layout_bytes(&self) -> u64 { 0 }
    pub fn cached_elision_count(&self) -> usize { 0 }
    pub fn layout_id(&self, _layout: &Rc<BrokenParagraph>) -> Option<LayoutId> { None }
    #[doc(hidden)]
    pub fn ensure_layout_id(&self, _layout: &Rc<BrokenParagraph>) {}
    pub fn restamp_for_test(&mut self, _layout: &Rc<BrokenParagraph>) {}
    pub fn forget_stamp_for_test(&mut self, _layout: &Rc<BrokenParagraph>) {}
    pub fn tabular_template_count(&self) -> usize { 0 }
    pub fn tabular_template_bytes(&self) -> usize { 0 }

    pub fn begin_runtime_frame(&mut self) {}
    pub fn end_runtime_frame(&mut self) {}
    pub fn has_retired_paragraphs(&self) -> bool { false }
    pub fn retired_paragraph_records(&self) -> usize { 0 }
    pub fn retired_slice_counts(&self) -> (u32, u32) { (0, 0) }
    pub fn recycled_layout_bytes(&self) -> usize { 0 }
    pub fn retire_text_layout(&mut self, _layout: TextLayout) {}
    #[doc(hidden)]
    pub fn park_culled_layout(&mut self, _layout: TextLayout) {}
    #[doc(hidden)]
    pub fn fits_cached_width(&self, _layout: &BrokenParagraph, _max_width: f32) -> bool { false }
    pub fn step_retired_paragraphs(&mut self, _budget: Duration) -> bool { false }
    pub fn flush_retired_paragraphs(&mut self) {}

    pub fn prepare_highlights(&mut self, _laid: &mut Rc<ParagraphLayout>, _marks: &[super::span::TextHighlight]) {}
    pub fn prepare_byte(&mut self, _laid: &mut Rc<ParagraphLayout>, _byte: usize) {}
    pub fn fill_paragraphs(
        &mut self,
        _laid: &ParagraphLayout,
        _budget: Duration,
        _rows: (f32, f32),
        _reach: f32,
    ) -> Option<(Rc<ParagraphLayout>, bool)> {
        None
    }
    pub fn fill_paragraphs_in_place(
        &mut self,
        _laid: &mut Rc<ParagraphLayout>,
        _budget: Duration,
        _rows: (f32, f32),
        _reach: f32,
    ) -> Option<bool> {
        None
    }
    pub fn evict_offscreen_paragraphs_in_place(
        &mut self,
        _laid: &mut Rc<ParagraphLayout>,
        _content: &str,
        _keep_rows: (f32, f32),
        _pinned_bytes: &[(usize, usize)],
        _budget: Duration,
    ) -> bool {
        false
    }
}

impl FillDriftSource for TextSystem {
    fn gpu_fills_reconstructed(&self) -> (Vec<(u16, [u32; 4], Vec<u8>)>, usize) {
        TextSystem::gpu_fills_reconstructed(self)
    }
}
