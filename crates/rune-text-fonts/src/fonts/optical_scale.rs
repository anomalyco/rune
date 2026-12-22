//! Per-family optical scale factors reported by platform font fallback (such as Windows
//! DirectWrite `IDWriteFontFallback::MapCharacters`'s `scale` out-parameter for undersized system
//! fonts like `Microsoft Himalaya` for Tibetan).
//!
//! When a platform fallback maps characters to a font with a non-unit scale factor, recording that
//! factor here lets shaping resize runs resolved to that family by the platform-prescribed ratio
//! so Tibetan and similar scripts render at full legible optical size beside Latin UI text.

#[cfg(any(windows, any(test, feature = "test-hooks")))]
use std::collections::HashMap;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use std::ops::ControlFlow;
use std::ops::Range;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use std::sync::atomic::{AtomicBool, Ordering};
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use std::sync::{OnceLock, RwLock};

use super::shaped_runs::ShapedLayoutRuns;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use super::blob::BlobBytes;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use super::collection::FontCollection;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use rune_core::fx::FxHashMap;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
use rune_font::{FontRef, name_id};


/// Lower and upper bounds applied to platform fallback scale factors.
#[cfg(any(windows, any(test, feature = "test-hooks")))]
pub const MIN_SCALE: f32 = 0.5;
#[cfg(any(windows, any(test, feature = "test-hooks")))]
pub const MAX_SCALE: f32 = 2.5;
/// Maximum cached `(blob_id, face_index)` lookups before clearing the memo table.
#[cfg(any(windows, any(test, feature = "test-hooks")))]
const MAX_BLOB_CACHE: usize = 512;

#[cfg(any(windows, any(test, feature = "test-hooks")))]
static HAS_SCALES: AtomicBool = AtomicBool::new(false);
#[cfg(any(windows, any(test, feature = "test-hooks")))]
static FAMILY_SCALES: OnceLock<RwLock<HashMap<String, f32>>> = OnceLock::new();
#[cfg(any(windows, any(test, feature = "test-hooks")))]
static BLOB_SCALES: OnceLock<RwLock<FxHashMap<(u64, u32), Option<(f32, Box<str>)>>>> = OnceLock::new();

#[cfg(any(windows, any(test, feature = "test-hooks")))]
fn family_scales() -> &'static RwLock<HashMap<String, f32>> {
    FAMILY_SCALES.get_or_init(|| RwLock::new(HashMap::new()))
}

#[cfg(any(windows, any(test, feature = "test-hooks")))]
fn blob_scales() -> &'static RwLock<FxHashMap<(u64, u32), Option<(f32, Box<str>)>>> {
    BLOB_SCALES.get_or_init(|| RwLock::new(FxHashMap::default()))
}

/// Whether any platform optical scale factor has been recorded in this process.
#[inline]
pub fn has_any() -> bool {
    #[cfg(any(windows, any(test, feature = "test-hooks")))]
    {
        HAS_SCALES.load(Ordering::Acquire)
    }
    #[cfg(not(any(windows, any(test, feature = "test-hooks"))))]
    {
        false
    }
}

/// Releases the memoized `(blob_id, face_index)` optical-scale lookup table on idle rest while
/// keeping recorded per-family scale factors intact so already-registered fallback fonts retain
/// their DirectWrite scale without re-running `MapCharacters`.
pub fn rest() {
    #[cfg(any(windows, any(test, feature = "test-hooks")))]
    {
        let Some(cache) = BLOB_SCALES.get() else {
            return;
        };
        let mut guard = match cache.try_write() {
            Ok(guard) => guard,
            Err(std::sync::TryLockError::Poisoned(e)) => e.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => return,
        };
        if guard.is_empty() && guard.capacity() == 0 {
            return;
        }
        let retired = std::mem::take(&mut *guard);
        drop(guard);
        drop(retired);
    }
}

/// Validates and clamps a platform fallback `scale` out-parameter.
///
/// Returns `None` for unity (`~1.0`), non-finite, or non-positive values so normal fallback fonts
/// pay zero shaping overhead.
#[cfg(any(windows, any(test, feature = "test-hooks")))]
pub fn sanitize_scale(scale: f32) -> Option<f32> {
    if scale.is_finite() && scale > 0.0 && (scale - 1.0).abs() > 1e-3 {
        Some(scale.clamp(MIN_SCALE, MAX_SCALE))
    } else {
        None
    }
}

/// Returns the effective optical fallback scale for `family_name`, substituting `1.5` when
/// DirectWrite reports its exact `1.0` unit sentinel for `Microsoft Himalaya`.
#[cfg(any(windows, any(test, feature = "test-hooks")))]
pub fn effective_fallback_scale(family_name: &str, reported_scale: f32) -> Option<f32> {
    if let Some(scale) = sanitize_scale(reported_scale) {
        Some(scale)
    } else if reported_scale == 1.0 && family_name.trim().eq_ignore_ascii_case("Microsoft Himalaya") {
        Some(1.5)
    } else {
        None
    }
}

/// Records the optical fallback `scale` factor reported for `family_name` (case-insensitive).
#[cfg(any(windows, any(test, feature = "test-hooks")))]
pub fn record_family_scale(family_name: &str, scale: f32) {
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
#[cfg(any(windows, any(test, feature = "test-hooks")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn scale_for_family(family_name: &str) -> Option<f32> {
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
#[cfg(any(windows, any(test, feature = "test-hooks")))]
#[cfg_attr(not(any(test, feature = "test-hooks")), allow(dead_code))]
pub fn scale_for_font(blob: &(impl BlobBytes + ?Sized), index: u32) -> Option<f32> {
    font_scale_and_family(blob, index).map(|(factor, _)| factor)
}

#[cfg(any(windows, any(test, feature = "test-hooks")))]
fn font_scale_and_family(blob: &(impl BlobBytes + ?Sized), index: u32) -> Option<(f32, Box<str>)> {
    if !HAS_SCALES.load(Ordering::Acquire) {
        return None;
    }
    let cache_key = (blob.blob_id(), index);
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

#[cfg(any(windows, any(test, feature = "test-hooks")))]
fn resolve_blob_scale(blob: &(impl BlobBytes + ?Sized), index: u32) -> Option<(f32, Box<str>)> {
    let face = FontRef::from_index(blob.blob_bytes(), index).ok()?;
    let names = face.name().ok()?;
    let map = family_scales().read().unwrap_or_else(|e| e.into_inner());
    for id in [name_id::TYPO_FAMILY, name_id::FAMILY] {
        if let Some(name) = names.localized_strings(id).english_or_first() {
            let key = name.to_string().trim().to_ascii_lowercase();
            if let Some(&factor) = map.get(&key) {
                return Some((factor, key.into_boxed_str()));
            }
        }
    }
    None
}

impl super::FontState {
    /// Computes coalesced `(byte_range, scaled_pt_size)` overrides for shaped fallback runs
    /// resolved to a font with a recorded non-unit optical scale factor.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[cfg(not(any(windows, any(test, feature = "test-hooks"))))]
    pub fn optical_scale_corrections(
        &mut self,
        _slot: (&str, &str),
        _layout: &impl ShapedLayoutRuns,
        _text: &str,
        _layout_scale: f32,
        _base_family: rune_core::tok::Family,
        _flat_styles: &[rune_text_types::SpanStyle],
        _mono_spans: &rune_text_types::span::map::SpanMap<()>,
        _script_runs: &[(Range<usize>, [u8; 4])],
    ) -> Vec<(Range<usize>, f32)> {
        Vec::new()
    }

    /// Computes coalesced `(byte_range, scaled_pt_size)` overrides for shaped fallback runs
    /// resolved to a font with a recorded non-unit optical scale factor.
    ///
    /// Runs spanning both automatic-fallback bytes and explicitly-selected-family bytes (via
    /// `SpanFamily`, `Span::mono`, element `style.family`, app `sans`/`mono` slots, or
    /// app-registered `script_fallbacks`) are split at every style boundary so explicitly
    /// selected spans are never scaled while adjacent fallback spans still receive the
    /// platform optical scale.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    #[cfg(any(windows, any(test, feature = "test-hooks")))]
    pub fn optical_scale_corrections(
        &mut self,
        slot: (&str, &str),
        layout: &impl ShapedLayoutRuns,
        text: &str,
        layout_scale: f32,
        base_family: rune_core::tok::Family,
        flat_styles: &[rune_text_types::SpanStyle],
        mono_spans: &rune_text_types::span::map::SpanMap<()>,
        script_runs: &[(Range<usize>, [u8; 4])],
    ) -> Vec<(Range<usize>, f32)> {
        if !HAS_SCALES.load(Ordering::Acquire) || !layout_scale.is_finite() || layout_scale <= 0.0 {
            return Vec::new();
        }
        let len = text.len();
        let mut out: Vec<(Range<usize>, f32)> = Vec::new();
        let mut cuts: Vec<usize> = Vec::new();
        let mut last_unscaled_face: Option<(u64, u32)> = None;
        layout.for_each_visible_run(|range, font_px, blob, index| {
            if range.is_empty() {
                return ControlFlow::Continue(());
            }
            let face = (blob.id(), index);
            if last_unscaled_face == Some(face) {
                return ControlFlow::Continue(());
            }
            let Some((factor, family_key)) = font_scale_and_family(blob, index) else {
                last_unscaled_face = Some(face);
                return ControlFlow::Continue(());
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
                rune_core::sort::sort_usize(&mut cuts);
                cuts.dedup();
            }
            let scaled_pt = (font_px / layout_scale) * factor;
            for w in cuts.windows(2) {
                let sub = w[0]..w[1];
                if self.is_explicit_family_at(
                    slot,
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
            ControlFlow::Continue(())
        });
        out
    }

    /// Returns whether `family_key` (trimmed ASCII-lowercase) was explicitly chosen by the caller
    /// at byte offset `at` (via `SpanFamily`, `Span::mono`, element `style.family`, app
    /// `sans`/`mono` slots, or app-registered `script_fallbacks`), rather than reached via
    /// automatic system fallback.
    #[allow(clippy::too_many_arguments)]
    #[cfg(any(windows, any(test, feature = "test-hooks")))]
    fn is_explicit_family_at(
        &mut self,
        slot: (&str, &str),
        at: usize,
        text: &str,
        family_key: &str,
        base_family: rune_core::tok::Family,
        flat_styles: &[rune_text_types::SpanStyle],
        mono_spans: &rune_text_types::span::map::SpanMap<()>,
        script_runs: &[(Range<usize>, [u8; 4])],
    ) -> bool {
        fn matches_name(
            collection: &FontCollection,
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
            collection: &FontCollection,
            aliases: &crate::fonts::aliases::FamilyAliases,
            list: Vec<crate::fonts::css::FontFamilyName<'_>>,
            family_key: &str,
        ) -> bool {
            list.into_iter().any(|f| match f {
                crate::fonts::css::FontFamilyName::Named(name) => {
                    matches_name(collection, aliases, name.as_ref(), family_key)
                }
                crate::fonts::css::FontFamilyName::Generic(_) => false,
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
            .and_then(rune_text_types::SpanStyle::span_family);
        let explicit = match span_fam {
            Some(rune_text_types::SpanFamily::Named(list)) => {
                matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::named_list(list.as_str(), system), family_key)
                    || matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.0, system, slot.0), family_key)
            }
            Some(rune_text_types::SpanFamily::Sans) => {
                matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.0, system, slot.0), family_key)
            }
            Some(rune_text_types::SpanFamily::Mono) => {
                matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.1, system, slot.0), family_key)
            }
            Some(rune_text_types::SpanFamily::SystemMono) => {
                system.iter().any(|n| matches_name(&self.fonts, &self.family_aliases, n, family_key))
                    || matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.1, system, slot.0), family_key)
            }
            None if mono_spans.get(at).is_some() => {
                matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.1, system, slot.0), family_key)
            }
            None => match base_family {
                rune_core::tok::Family::Named(list) => {
                    matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::named_list(list, system), family_key)
                        || matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.0, system, slot.0), family_key)
                }
                rune_core::tok::Family::Sans => {
                    matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.0, system, slot.0), family_key)
                }
                rune_core::tok::Family::Mono => {
                    matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.1, system, slot.0), family_key)
                }
                rune_core::tok::Family::SystemMono => {
                    system.iter().any(|n| matches_name(&self.fonts, &self.family_aliases, n, family_key))
                        || matches_list(&self.fonts, &self.family_aliases, crate::fonts::system_fonts::family_list(slot.1, system, slot.0), family_key)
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
                .any(|n| matches_name(&self.fonts, &self.family_aliases, n, family_key));
        }
        false
    }
}

#[cfg(test)]
#[path = "optical_scale_tests.rs"]
mod tests;
