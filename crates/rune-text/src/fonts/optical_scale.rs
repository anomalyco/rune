//! Per-family optical scale factors reported by platform font fallback (such as Windows
//! DirectWrite `IDWriteFontFallback::MapCharacters`'s `scale` out-parameter for undersized system
//! fonts like `Microsoft Himalaya` for Tibetan).
//!
//! When a platform fallback maps characters to a font with a non-unit scale factor, recording that
//! factor here lets shaping resize runs resolved to that family by the platform-prescribed ratio
//! so Tibetan and similar scripts render at full legible optical size beside Latin UI text.

use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{OnceLock, RwLock};

use parley::Layout;
use parley::fontique::Blob;
use rustc_hash::FxHashMap;
use skrifa::MetadataProvider;
use skrifa::string::StringId;

use crate::Ink;

/// Lower and upper bounds applied to platform fallback scale factors.
const MIN_SCALE: f32 = 0.5;
const MAX_SCALE: f32 = 2.5;
/// Maximum cached `(blob_id, face_index)` lookups before clearing the memo table.
const MAX_BLOB_CACHE: usize = 512;

static HAS_SCALES: AtomicBool = AtomicBool::new(false);
static FAMILY_SCALES: OnceLock<RwLock<FxHashMap<String, f32>>> = OnceLock::new();
static BLOB_SCALES: OnceLock<RwLock<FxHashMap<(u64, u32), Option<(f32, Box<str>)>>>> = OnceLock::new();

fn family_scales() -> &'static RwLock<FxHashMap<String, f32>> {
    FAMILY_SCALES.get_or_init(|| RwLock::new(FxHashMap::default()))
}

fn blob_scales() -> &'static RwLock<FxHashMap<(u64, u32), Option<(f32, Box<str>)>>> {
    BLOB_SCALES.get_or_init(|| RwLock::new(FxHashMap::default()))
}

/// Validates and clamps a platform fallback `scale` out-parameter.
///
/// Returns `None` for unity (`~1.0`), non-finite, or non-positive values so normal fallback fonts
/// pay zero shaping overhead.
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn sanitize_scale(scale: f32) -> Option<f32> {
    if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > 1e-3 {
        Some(scale.clamp(MIN_SCALE, MAX_SCALE))
    } else {
        None
    }
}

/// Records the optical fallback `scale` factor reported for `family_name` (case-insensitive).
#[cfg_attr(not(any(windows, test)), allow(dead_code))]
pub(crate) fn record_family_scale(family_name: &str, scale: f32) {
    let Some(clamped) = sanitize_scale(scale) else {
        return;
    };
    let key = family_name.trim().to_ascii_lowercase();
    if key.is_empty() {
        return;
    }
    let changed = {
        let mut map = family_scales().write().unwrap_or_else(|e| e.into_inner());
        let prev = map.insert(key, clamped);
        prev.is_none_or(|old| (old - clamped).abs() > 1e-4)
    };
    if changed {
        if let Some(cache) = BLOB_SCALES.get() {
            cache.write().unwrap_or_else(|e| e.into_inner()).clear();
        }
        HAS_SCALES.store(true, Ordering::Release);
    }
}

/// Returns the recorded optical fallback scale factor for `family_name`, if any.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scale_for_family(family_name: &str) -> Option<f32> {
    if !HAS_SCALES.load(Ordering::Acquire) {
        return None;
    }
    let key = family_name.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    family_scales()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&key)
        .copied()
}

/// Returns the recorded optical fallback scale factor for the font face `(blob, index)`, if any.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn scale_for_font(blob: &Blob<u8>, index: u32) -> Option<f32> {
    font_scale_and_family(blob, index).map(|(factor, _)| factor)
}

fn font_scale_and_family(blob: &Blob<u8>, index: u32) -> Option<(f32, Box<str>)> {
    if !HAS_SCALES.load(Ordering::Acquire) {
        return None;
    }
    let cache_key = (blob.id(), index);
    if let Some(cached) = blob_scales()
        .read()
        .unwrap_or_else(|e| e.into_inner())
        .get(&cache_key)
    {
        return cached.clone();
    }
    let resolved = resolve_blob_scale(blob, index);
    let mut cache = blob_scales().write().unwrap_or_else(|e| e.into_inner());
    if cache.len() >= MAX_BLOB_CACHE {
        cache.clear();
    }
    cache.insert(cache_key, resolved.clone());
    resolved
}

fn resolve_blob_scale(blob: &Blob<u8>, index: u32) -> Option<(f32, Box<str>)> {
    let face = skrifa::FontRef::from_index(blob.as_ref(), index).ok()?;
    let map = family_scales().read().unwrap_or_else(|e| e.into_inner());
    for id in [StringId::TYPOGRAPHIC_FAMILY_NAME, StringId::FAMILY_NAME] {
        if let Some(name) = face.localized_strings(id).english_or_first() {
            let key = name.to_string().trim().to_ascii_lowercase();
            if let Some(&factor) = map.get(&key) {
                return Some((factor, key.into_boxed_str()));
            }
        }
    }
    None
}

impl crate::TextSystem {
    /// Computes coalesced `(byte_range, scaled_pt_size)` overrides for shaped fallback runs
    /// resolved to a font with a recorded non-unit optical scale factor.
    ///
    /// Runs spanning both automatic-fallback bytes and explicitly-selected-family bytes (via
    /// `SpanFamily`, `Span::mono`, element `style.family`, app `sans`/`mono` slots, or
    /// app-registered `script_fallbacks`) are split at every style boundary so explicitly
    /// selected spans are never scaled while adjacent fallback spans still receive the
    /// platform optical scale.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn optical_scale_corrections(
        &mut self,
        layout: &Layout<Ink>,
        text: &str,
        layout_scale: f32,
        base_family: rune_core::tok::Family,
        flat_styles: &[crate::SpanStyle],
        mono_spans: &crate::layout::span_map::SpanMap<()>,
        script_runs: &[(Range<usize>, [u8; 4])],
    ) -> Vec<(Range<usize>, f32)> {
        if !HAS_SCALES.load(Ordering::Acquire) || !layout_scale.is_finite() || layout_scale <= 0.0 {
            return Vec::new();
        }
        let len = text.len();
        let mut out: Vec<(Range<usize>, f32)> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();
        for line in layout.lines() {
            for run in line.runs() {
                let range = run.text_range();
                let font_px = run.font_size();
                if range.is_empty() || crate::is_hidden_size(font_px) {
                    continue;
                }
                let font = run.font();
                let Some((factor, family_key)) = font_scale_and_family(&font.data, font.index) else {
                    continue;
                };
                cuts.clear();
                cuts.push(range.start);
                for s in flat_styles {
                    if s.span_family().is_none() {
                        continue;
                    }
                    let start = (s.start() as usize).min(len);
                    let end = (s.end() as usize).min(len);
                    if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                        continue;
                    }
                    if start > range.start && start < range.end {
                        cuts.push(start);
                    }
                    if end > range.start && end < range.end {
                        cuts.push(end);
                    }
                }
                if !mono_spans.is_empty() {
                    mono_spans.for_each_in(range.clone(), |sub, _| {
                        if sub.start > range.start && text.is_char_boundary(sub.start) {
                            cuts.push(sub.start);
                        }
                        if sub.end < range.end && text.is_char_boundary(sub.end) {
                            cuts.push(sub.end);
                        }
                    });
                }
                for (r, _) in script_runs {
                    if r.start > range.start && r.start < range.end && text.is_char_boundary(r.start) {
                        cuts.push(r.start);
                    }
                    if r.end > range.start && r.end < range.end && text.is_char_boundary(r.end) {
                        cuts.push(r.end);
                    }
                }
                cuts.push(range.end);
                if cuts.len() > 2 {
                    cuts.sort_unstable();
                    cuts.dedup();
                }
                let scaled_pt = (font_px / layout_scale) * factor;
                for w in cuts.windows(2) {
                    let sub = w[0]..w[1];
                    if self.is_explicit_family_at(
                        sub.start,
                        text,
                        &family_key,
                        base_family,
                        flat_styles,
                        mono_spans,
                        script_runs,
                    ) {
                        continue;
                    }
                    match out.last_mut() {
                        Some((last, sz))
                            if last.end == sub.start && sz.to_bits() == scaled_pt.to_bits() =>
                        {
                            last.end = sub.end;
                        }
                        _ => out.push((sub, scaled_pt)),
                    }
                }
            }
        }
        out
    }

    /// Returns whether `family_key` (trimmed ASCII-lowercase) was explicitly chosen by the caller
    /// at byte offset `at` (via `SpanFamily`, `Span::mono`, element `style.family`, app
    /// `sans`/`mono` slots, or app-registered `script_fallbacks`), rather than reached via
    /// automatic system fallback.
    #[allow(clippy::too_many_arguments)]
    fn is_explicit_family_at(
        &mut self,
        at: usize,
        text: &str,
        family_key: &str,
        base_family: rune_core::tok::Family,
        flat_styles: &[crate::SpanStyle],
        mono_spans: &crate::layout::span_map::SpanMap<()>,
        script_runs: &[(Range<usize>, [u8; 4])],
    ) -> bool {
        fn matches_name(
            collection: &mut parley::fontique::Collection,
            aliases: &crate::fonts::aliases::FamilyAliases,
            name: &str,
            family_key: &str,
        ) -> bool {
            let trimmed = name.trim();
            if trimmed.eq_ignore_ascii_case(family_key) {
                return true;
            }
            aliases.resolve_name(collection, trimmed).trim().eq_ignore_ascii_case(family_key)
        }
        fn matches_list(
            collection: &mut parley::fontique::Collection,
            aliases: &crate::fonts::aliases::FamilyAliases,
            list: Vec<parley::FontFamilyName<'_>>,
            family_key: &str,
        ) -> bool {
            list.into_iter().any(|f| match f {
                parley::FontFamilyName::Named(name) => {
                    matches_name(collection, aliases, name.as_ref(), family_key)
                }
                parley::FontFamilyName::Generic(_) => false,
            })
        }

        let len = text.len();
        let system = self.system_mono.as_deref().unwrap_or_default();
        let span_fam = flat_styles
            .iter()
            .rev()
            .find(|s| {
                if s.span_family().is_none() {
                    return false;
                }
                let start = (s.start() as usize).min(len);
                let end = (s.end() as usize).min(len);
                (start..end).contains(&at)
                    && text.is_char_boundary(start)
                    && text.is_char_boundary(end)
            })
            .and_then(crate::SpanStyle::span_family);
        let explicit = match span_fam {
            Some(crate::SpanFamily::Named(list)) => {
                matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::named_list(list.as_str(), system), family_key)
                    || matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.sans.as_str(), system, self.sans.as_str()), family_key)
            }
            Some(crate::SpanFamily::Sans) => {
                matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.sans.as_str(), system, self.sans.as_str()), family_key)
            }
            Some(crate::SpanFamily::Mono) => {
                matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.mono.as_str(), system, self.sans.as_str()), family_key)
            }
            Some(crate::SpanFamily::SystemMono) => {
                system.iter().any(|n| matches_name(&mut self.font_cx.collection, &self.family_aliases, n, family_key))
                    || matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.mono.as_str(), system, self.sans.as_str()), family_key)
            }
            None if mono_spans.get(at).is_some() => {
                matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.mono.as_str(), system, self.sans.as_str()), family_key)
            }
            None => match base_family {
                rune_core::tok::Family::Named(list) => {
                    matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::named_list(list, system), family_key)
                        || matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.sans.as_str(), system, self.sans.as_str()), family_key)
                }
                rune_core::tok::Family::Sans => {
                    matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.sans.as_str(), system, self.sans.as_str()), family_key)
                }
                rune_core::tok::Family::Mono => {
                    matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.mono.as_str(), system, self.sans.as_str()), family_key)
                }
                rune_core::tok::Family::SystemMono => {
                    system.iter().any(|n| matches_name(&mut self.font_cx.collection, &self.family_aliases, n, family_key))
                        || matches_list(&mut self.font_cx.collection, &self.family_aliases, crate::family_list(self.mono.as_str(), system, self.sans.as_str()), family_key)
                }
            },
        };
        if explicit {
            return true;
        }
        if let Some(&(_, tag)) = script_runs.iter().find(|(r, _)| r.contains(&at))
            && let Some(names) = self.script_fallbacks.get(&tag)
        {
            return names
                .iter()
                .any(|n| matches_name(&mut self.font_cx.collection, &self.family_aliases, n, family_key));
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use parley::PositionedLayoutItem;
    use parley::fontique::Blob;
    use rune_core::tok::TextStyle;

    use super::*;
    use crate::TextSystem;
    use crate::fonts::system_fonts::register_blob;
    use crate::fonts::system_fonts::tests::make_test_font;

    #[test]
    fn sanitize_scale_filters_unity_invalid_and_clamps_extremes() {
        assert_eq!(sanitize_scale(1.0), None);
        assert_eq!(sanitize_scale(1.0005), None);
        assert_eq!(sanitize_scale(0.0), None);
        assert_eq!(sanitize_scale(-1.5), None);
        assert_eq!(sanitize_scale(f32::NAN), None);
        assert_eq!(sanitize_scale(f32::INFINITY), None);
        assert_eq!(sanitize_scale(1.5), Some(1.5));
        assert_eq!(sanitize_scale(1.25), Some(1.25));
        assert_eq!(sanitize_scale(0.2), Some(MIN_SCALE));
        assert_eq!(sanitize_scale(4.0), Some(MAX_SCALE));
    }

    #[test]
    fn recorded_map_characters_scale_resizes_fallback_runs_only() {
        use rune_core::tok::Family;

        use crate::{RichLayoutOptions, SpanFamily, SpanStyle};

        let family = "TestHimalayaOpticalScale";
        let bytes = make_test_font(family, &['\u{0F40}', '\u{0F56}', '\u{0F7C}', '\u{0F51}'], false);
        let blob = Blob::new(Arc::new(bytes));
        record_family_scale(family, 1.5);
        assert_eq!(scale_for_family(family), Some(1.5));
        assert_eq!(scale_for_font(&blob, 0), Some(1.5));

        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        let ids = register_blob(&mut ts.font_cx.collection, &mut ts.family_aliases, blob);
        ts.register_symbol_family_ids(ids);

        let text = "Latin \u{0F40}\u{0F56}\u{0F7C}\u{0F51} end";
        let scale = 2.0;
        let base_pt = 12.0;
        let layout = ts.layout_rich(text, &[], TextStyle::new(base_pt, 400.0), scale, None);

        let mut saw_latin = false;
        let mut saw_tibetan = false;
        for line in layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                let slice = &text[run.text_range()];
                if slice.contains("Latin") {
                    saw_latin = true;
                    assert!(
                        (run.font_size() - base_pt * scale).abs() < 0.05,
                        "Latin run should stay unscaled: got {}",
                        run.font_size()
                    );
                } else if slice.contains('\u{0F40}') {
                    saw_tibetan = true;
                    assert!(
                        (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                        "Tibetan fallback run should apply recorded 1.5x MapCharacters scale: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_latin && saw_tibetan, "expected both Latin and Tibetan runs");

        // Explicitly choosing the family via `Family::Named` must never apply the fallback scale.
        let tibetan = "\u{0F40}\u{0F56}\u{0F7C}\u{0F51}";
        let explicit_layout = ts.layout_rich(
            tibetan,
            &[],
            TextStyle::new(base_pt, 400.0).family(Family::Named(family)),
            scale,
            None,
        );
        let mut saw_explicit = false;
        for line in explicit_layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if tibetan[run.text_range()].contains('\u{0F40}') {
                    saw_explicit = true;
                    assert!(
                        (run.font_size() - base_pt * scale).abs() < 0.05,
                        "explicit Family::Named run must stay unscaled: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_explicit, "expected explicit Tibetan run");

        // Mixed fallback + explicit `SpanFamily::Named`: only the fallback word scales.
        let mixed = "\u{0F40}\u{0F56} \u{0F7C}\u{0F51}";
        let second_start = mixed.find('\u{0F7C}').unwrap();
        let span_styles = [SpanStyle::new(second_start, mixed.len()).family(SpanFamily::named(family))];
        let mixed_layout = ts.layout_rich_styled(
            mixed,
            &[],
            &span_styles,
            TextStyle::new(base_pt, 400.0),
            scale,
            None,
            RichLayoutOptions::new(),
        );
        let (mut saw_fb, mut saw_span) = (false, false);
        for line in mixed_layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                let slice = &mixed[run.text_range()];
                if slice.contains('\u{0F40}') {
                    saw_fb = true;
                    assert!(
                        (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                        "fallback Tibetan span should scale: got {}",
                        run.font_size()
                    );
                } else if slice.contains('\u{0F7C}') {
                    saw_span = true;
                    assert!(
                        (run.font_size() - base_pt * scale).abs() < 0.05,
                        "explicit SpanFamily::Named run must stay unscaled: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_fb && saw_span, "expected both fallback and explicit span runs");

        // Explicitly placing the family in the app's sans slot must also keep it unscaled.
        ts.apply_families(&format!("Inter, {family}"), "Inter");
        let slot_layout = ts.layout_rich(tibetan, &[], TextStyle::new(base_pt, 400.0), scale, None);
        let mut saw_slot = false;
        for line in slot_layout.lines() {
            for item in line.items() {
                let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                let run = gr.run();
                if tibetan[run.text_range()].contains('\u{0F40}') {
                    saw_slot = true;
                    assert!(
                        (run.font_size() - base_pt * scale).abs() < 0.05,
                        "app-slot family must stay unscaled: got {}",
                        run.font_size()
                    );
                }
            }
        }
        assert!(saw_slot, "expected app-slot Tibetan run");
    }

    #[test]
    fn adjacent_fallback_and_explicit_span_sharing_a_run_never_scales_explicit_span() {
        use crate::{RichLayoutOptions, SpanFamily, SpanStyle};

        let family = "TestHimalayaAdjacentSpanScale";
        let bytes = make_test_font(family, &['\u{0F40}', '\u{0F56}', '\u{0F51}'], false);
        let blob = Blob::new(Arc::new(bytes));
        record_family_scale(family, 1.5);

        let mut ts = TextSystem::new_local(&[], ("Inter", "Inter"));
        let ids = register_blob(&mut ts.font_cx.collection, &mut ts.family_aliases, blob);
        ts.register_symbol_family_ids(ids);

        // Adjacent Tibetan text with no separating space: initial shaping resolves both halves
        // to `family` in one run, yet only the automatic-fallback half may scale.
        let text = "\u{0F40}\u{0F56}\u{0F51}\u{0F40}";
        let split = "\u{0F40}\u{0F56}".len();
        let scale = 2.0;
        let base_pt = 12.0;

        for (explicit_range, fallback_range) in
            [(split..text.len(), 0..split), (0..split, split..text.len())]
        {
            let span_styles = [SpanStyle::new(explicit_range.start, explicit_range.end)
                .family(SpanFamily::named(family))];
            let layout = ts.layout_rich_styled(
                text,
                &[],
                &span_styles,
                TextStyle::new(base_pt, 400.0),
                scale,
                None,
                RichLayoutOptions::new(),
            );
            let mut explicit_bytes = 0usize;
            let mut fallback_bytes = 0usize;
            for line in layout.lines() {
                for item in line.items() {
                    let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
                    let run = gr.run();
                    let r = run.text_range();
                    if r.start >= explicit_range.start && r.end <= explicit_range.end {
                        explicit_bytes += r.len();
                        assert!(
                            (run.font_size() - base_pt * scale).abs() < 0.05,
                            "explicit span {explicit_range:?} must never scale: got {} for {r:?}",
                            run.font_size()
                        );
                    } else if r.start >= fallback_range.start && r.end <= fallback_range.end {
                        fallback_bytes += r.len();
                        assert!(
                            (run.font_size() - base_pt * scale * 1.5).abs() < 0.05,
                            "adjacent fallback span {fallback_range:?} should scale 1.5x: got {} for {r:?}",
                            run.font_size()
                        );
                    } else {
                        panic!(
                            "run {r:?} straddled explicit {explicit_range:?} / fallback {fallback_range:?} boundary"
                        );
                    }
                }
            }
            assert_eq!(explicit_bytes, explicit_range.len(), "expected full explicit span coverage");
            assert_eq!(fallback_bytes, fallback_range.len(), "expected full fallback span coverage");
        }
    }
}
