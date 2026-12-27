//! Family stacks and OpenType features for styled spans and script runs.

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use crate::engine::Feature as FontFeature;
use crate::fonts::css::FontFamilyName;
use rune_core::tok::{Family, TextStyle};
use rune_core::{SmallBuf, SmallVec};

use crate::layout::span::merge_features;
use crate::layout::span_map::SpanMap;
use crate::{Span, SpanFamily, SpanStyle, TextSystem, family_list, named_list, named_list_uses_system_mono};

use super::super::shape::compose::resolve_family_stack_split;
use super::{FamilyStack, FamilyStackCache, PLATFORM_FAMILY, clear_vec, into_owned_family};

/// Collects valid UTF-8 byte ranges of `spans` that override font size, when at least one
/// flattened [`crate::SpanStyle`] requests [`crate::LineHeightMode::Relative`].
pub(crate) fn resized_span_ranges(
    text: &str,
    spans: &[crate::Span],
    flat_styles: &[crate::SpanStyle],
) -> Vec<Range<usize>> {
    if !flat_styles
        .iter()
        .any(|s| s.span_line_height_mode() == Some(crate::LineHeightMode::Relative))
    {
        return Vec::new();
    }
    let mut out: Vec<Range<usize>> = spans
        .iter()
        .filter(|s| s.start < s.end && s.size.is_some())
        .map(|s| (s.start as usize).min(text.len())..(s.end as usize).min(text.len()))
        .filter(|r| !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect();
    if out.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| (a.start, a.end) < (b.start, b.end));
        out.dedup_by(|next, prev| {
            let merge = next.start <= prev.end;
            if merge { prev.end = prev.end.max(next.end); }
            merge
        });
    }
    out
}

pub(in crate::layout) fn layout_has_notdef(layout: &crate::BrokenParagraph) -> bool {
    if !layout.shaped.has_notdef {
        debug_assert!(
            !layout.shaped.glyphs.iter().any(|g| g.id == 0)
                && !layout
                    .shaped
                    .clusters
                    .iter()
                    .any(|c| c.is_inline_glyph() && c.glyph_data == 0),
            "ShapedParagraph::has_notdef is false despite .notdef glyph",
        );
        return false;
    }
    for line in layout.lines() {
        for item in line.items() {
            if let crate::PositionedItem::GlyphRun(gr) = item {
                if crate::is_hidden_size(gr.run().font_size()) {
                    continue;
                }
                if gr.glyphs().any(|g| g.id == 0) {
                    return true;
                }
            }
        }
    }
    false
}

#[cold]
#[inline(never)]
pub(in crate::layout) fn record_layout_notdef(
    layout: &crate::BrokenParagraph,
    text: &str,
    font_state: &mut crate::fonts::FontState,
) {
    let mut found = false;
    for line in layout.lines() {
        for item in line.items() {
            let crate::PositionedItem::GlyphRun(gr) = item else { continue };
            if crate::is_hidden_size(gr.run().font_size()) { continue; }
            for cluster in gr.run().clusters() {
                if !cluster.glyphs().any(|g| g.id == 0) { continue; }
                found = true;
                let mut recorded = false;
                if let Some(slice) = text.get(cluster.text_range()) {
                    for ch in slice.chars().filter(|ch| !ch.is_control()) {
                        font_state.fallbacks.record_unresolved_char(ch);
                        recorded = true;
                    }
                }
                if !recorded { font_state.fallbacks.mark_unresolved_overflow(); }
                if font_state.fallbacks.unresolved_overflow {
                    font_state.has_unresolved_fallback = true;
                    return;
                }
            }
        }
    }
    if found { font_state.has_unresolved_fallback = true; }
}

#[inline]
pub(super) fn engine_stack_bytes(s: &crate::engine::FamilyStack) -> usize {
    match s {
        crate::engine::FamilyStack::Inline { .. } => 0,
        crate::engine::FamilyStack::Heap { items, .. } => {
            items.capacity().saturating_mul(std::mem::size_of::<crate::FamilyId>())
        }
        crate::engine::FamilyStack::Shared { items, .. } => (2 * std::mem::size_of::<usize>())
            .saturating_add(items.len().saturating_mul(std::mem::size_of::<crate::FamilyId>())),
    }
}

impl FamilyStackCache {
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn ids_valid(
        &self,
        slot: usize,
        rc: &Rc<[FontFamilyName<'static>]>,
        primary_len: usize,
        identity: (u64, u64),
        invalidation_epoch: u64,
        system_mono_epoch: u64,
        alias_len: usize,
        shaped_epoch: u64,
    ) -> bool {
        if !self.valid
            || self.collection_identity != identity
            || self.invalidation_epoch != invalidation_epoch
            || self.system_mono_epoch != system_mono_epoch
            || self.alias_len != alias_len
            || self.shaped_epoch != shaped_epoch
        {
            return false;
        }
        let cached = match slot {
            0 => self.sans.as_ref(),
            1 => self.mono.as_ref(),
            2 => self.system_mono.as_ref(),
            _ => None,
        };
        cached.is_some_and(|(c_rc, c_len)| Rc::ptr_eq(c_rc, rc) && *c_len == primary_len)
    }
}

impl TextSystem {
    /// Resolves `stack` to engine [`crate::engine::FamilyStack`] IDs, reusing the cached slot on
    /// [`FamilyStackCache`] for shared `Sans`, `Mono`, and `SystemMono` stacks whenever collection
    /// identity, epochs, alias count, and the cached `Rc` stack still match.
    pub(in crate::layout) fn resolve_cached_family_ids(
        &mut self,
        family: Family,
        stack: &FamilyStack,
    ) -> crate::engine::FamilyStack {
        let (slot, rc, primary_len) = match (family, stack) {
            (Family::Sans, FamilyStack::Shared(rc, n)) => (0, rc, *n),
            (Family::Mono, FamilyStack::Shared(rc, n)) => (1, rc, *n),
            (Family::SystemMono, FamilyStack::Shared(rc, n)) => (2, rc, *n),
            _ => {
                return resolve_family_stack_split(
                    &self.font_state.fonts,
                    &self.font_state.family_aliases,
                    stack.as_slice(),
                    stack.primary_len(),
                );
            }
        };
        let identity = self.font_state.fonts.cache_identity();
        let valid = self.family_stacks.ids_valid(
            slot,
            rc,
            primary_len,
            identity,
            self.font_state.invalidation_epoch,
            self.font_state.system_mono_epoch,
            self.font_state.family_aliases.len(),
            self.shaped_epoch,
        );
        if valid && let Some(cached) = &self.family_stacks.resolved_ids[slot] {
            #[cfg(test)]
            {
                self.family_stacks.id_hits += 1;
            }
            return cached.clone();
        }
        let ids = resolve_family_stack_split(
            &self.font_state.fonts,
            &self.font_state.family_aliases,
            rc,
            primary_len,
        );
        if valid && self.font_state.fonts.cache_identity() == identity {
            self.family_stacks.resolved_ids[slot] = Some(ids.clone());
            self.family_stacks.sync_gauge();
        }
        ids
    }
}

/// Pre-resolved family stacks and OpenType feature lists ready to push onto Parley's
/// `RangedBuilder`.
#[derive(Default)]
pub(crate) struct ResolvedSpanStyles {
    /// Per-`SpanStyle` family overrides `(clamped_range, stack)`.
    pub(crate) families: Vec<(Range<usize>, FamilyStack)>,
    pub(crate) family_primary_lens: Vec<usize>,
    /// Originating index in `flat_styles` for each entry in [`Self::families`].
    pub(crate) family_style_indices: Vec<usize>,
    /// Per-`SpanStyle` OpenType feature overrides `(clamped_range, features)`.
    pub(crate) features: Vec<(Range<usize>, Vec<FontFeature>)>,
    /// Per-`SpanStyle` non-zero baseline offsets `(clamped_range, offset_pt, expand_line_height)`.
    pub(crate) baselines: Vec<(Range<usize>, f32, bool)>,
    /// Per-`SpanStyle` letter-spacing overrides `(clamped_range, spacing_pt)`.
    pub(crate) letter_spacings: Vec<(Range<usize>, f32)>,
    pub(crate) word_spacings: Vec<(Range<usize>, f32)>,
    pub(crate) widths: Vec<(Range<usize>, crate::FontWidth)>,
    /// Per-`SpanStyle` content language overrides `(clamped_range, language)`.
    pub(crate) locales: Vec<(Range<usize>, crate::Language)>,
    /// Per-script fallback stacks `(subrange, stack)` with each run's own families first,
    /// followed by the app's registered script fallbacks, followed by mono-script, symbol,
    /// math, and platform fallbacks.
    pub(crate) scripts: Vec<(Range<usize>, FamilyStack)>,
    pub(crate) script_primary_lens: Vec<usize>,
    /// App-registered `Zmth` (math) fallback families, tried ahead of system `MATH_FAMILIES`
    /// on `Route::Math` ranges.
    pub(crate) math_script: Vec<FontFamilyName<'static>>,
}

impl ResolvedSpanStyles {
    pub(crate) fn clear(&mut self) {
        clear_vec(&mut self.families);
        clear_vec(&mut self.family_primary_lens);
        clear_vec(&mut self.family_style_indices);
        clear_vec(&mut self.features);
        clear_vec(&mut self.baselines);
        clear_vec(&mut self.letter_spacings);
        clear_vec(&mut self.word_spacings);
        clear_vec(&mut self.widths);
        clear_vec(&mut self.locales);
        clear_vec(&mut self.scripts);
        clear_vec(&mut self.script_primary_lens);
        clear_vec(&mut self.math_script);
    }

    #[cfg(test)]
    pub(super) fn total_capacity(&self) -> usize {
        self.families.capacity()
            + self.family_primary_lens.capacity()
            + self.family_style_indices.capacity()
            + self.features.capacity()
            + self.baselines.capacity()
            + self.letter_spacings.capacity()
            + self.word_spacings.capacity()
            + self.widths.capacity()
            + self.locales.capacity()
            + self.scripts.capacity()
            + self.script_primary_lens.capacity()
            + self.math_script.capacity()
    }
}

impl TextSystem {
    /// Lazily loads any installed system families referenced by `flat_styles` or hit by
    /// `script_runs` (and `system_mono` when a `SpanFamily` needs it).
    pub(crate) fn load_span_and_script_families(
        &mut self,
        flat_styles: &[SpanStyle],
        script_runs: &[(Range<usize>, [u8; 4])],
    ) {
        let mut needs_sys_mono = false;
        let mut named_lists: Vec<String> = Vec::new();
        for s in flat_styles {
            match s.span_family() {
                Some(SpanFamily::SystemMono) => needs_sys_mono = true,
                Some(SpanFamily::Mono) if self.font_state.slot_system_mono[1] => needs_sys_mono = true,
                Some(SpanFamily::Sans) if self.font_state.slot_system_mono[0] => needs_sys_mono = true,
                Some(SpanFamily::Named(list)) => {
                    if self.font_state.slot_system_mono[0] || named_list_uses_system_mono(list) {
                        needs_sys_mono = true;
                    }
                    if !named_lists.contains(list) {
                        named_lists.push(list.clone());
                    }
                }
                _ => {}
            }
        }
        if needs_sys_mono {
            self.system_mono();
        }
        for list in named_lists {
            self.load_installed(&list);
        }
        if !script_runs.is_empty() {
            let mut seen_scripts: Vec<[u8; 4]> = Vec::new();
            let mut script_names: Vec<String> = Vec::new();
            for &(_, tag) in script_runs {
                if seen_scripts.contains(&tag) {
                    continue;
                }
                seen_scripts.push(tag);
                if let Some(names) = self.font_state.script_fallbacks.get(&tag) {
                    for name in names {
                        if !script_names.contains(name) {
                            script_names.push(name.clone());
                        }
                    }
                }
            }
            for name in script_names {
                self.load_installed(&name);
            }
        }
    }

    /// Builds the own-family prefix (without `mono_scripts`, `symbol_families`, `math`, or
    /// `PLATFORM_FAMILY`) for an element `Family` or a `SpanFamily`.
    fn own_family_names(&mut self, family: SpanFamilyRef<'_>) -> (Vec<FontFamilyName<'static>>, bool) {
        let system = self.font_state.system_mono.as_deref().unwrap_or_default();
        let resolve = |collection: &crate::fonts::collection::FontCollection, list: Vec<FontFamilyName<'_>>| -> Vec<FontFamilyName<'static>> {
            self.font_state.family_aliases
                .resolve_family_names(collection, list)
                .into_iter()
                .map(into_owned_family)
                .collect()
        };
        match family {
            SpanFamilyRef::Sans => (
                resolve(&self.font_state.fonts, family_list(self.sans.as_str(), system, self.sans.as_str())),
                false,
            ),
            SpanFamilyRef::Mono => (
                resolve(&self.font_state.fonts, family_list(self.mono.as_str(), system, self.sans.as_str())),
                true,
            ),
            SpanFamilyRef::SystemMono => {
                let mut out: Vec<FontFamilyName<'static>> = system
                    .iter()
                    .map(|name| FontFamilyName::Named(Cow::Owned(name.clone())))
                    .collect();
                out.extend(resolve(
                    &self.font_state.fonts,
                    family_list(self.mono.as_str(), system, self.sans.as_str()),
                ));
                (out, true)
            }
            SpanFamilyRef::Named(list) => {
                let mut out = resolve(&self.font_state.fonts, named_list(list, system));
                out.extend(resolve(
                    &self.font_state.fonts,
                    family_list(self.sans.as_str(), system, self.sans.as_str()),
                ));
                (out, false)
            }
        }
    }

    /// Appends optional script fallback families, then `mono_scripts` (when `is_mono`),
    /// `symbol_families`, `math`, and `PLATFORM_FAMILY` after `own`.
    fn finish_family_stack(
        &mut self,
        mut own: Vec<FontFamilyName<'static>>,
        script_tag: Option<[u8; 4]>,
        is_mono: bool,
    ) -> (Vec<FontFamilyName<'static>>, usize) {
        if let Some(tag) = script_tag
            && let Some(names) = self.font_state.script_fallbacks.get(&tag).cloned()
        {
            let parsed: Vec<FontFamilyName<'_>> = names.iter().map(|n| FontFamilyName::named(n.as_str())).collect();
            let resolved = self
                .font_state.family_aliases
                .resolve_family_names(&self.font_state.fonts, parsed)
                .into_iter()
                .map(into_owned_family);
            own.extend(resolved);
        }
        let extra: &[&'static str] = if is_mono { self.font_state.mono_scripts.as_deref().unwrap_or(&[]) } else { &[] };
        let lazy_pua = self.active_lazy_pua_families();
        let math = self.font_state.math.as_deref().unwrap_or(&[]);
        let on_demand = self.on_demand_fallback_families();
        own.extend(extra.iter().map(|&name| FontFamilyName::Named(Cow::Borrowed(name))));
        own.extend(lazy_pua.iter().map(|name| FontFamilyName::Named(Cow::Owned(name.clone()))));
        let primary_len = own.len();
        own.extend(
            self.font_state.symbol_families
                .iter()
                .chain(math)
                .map(|&name| FontFamilyName::Named(Cow::Borrowed(name)))
                .chain(on_demand.iter().map(|name| FontFamilyName::Named(Cow::Owned(name.clone()))))
                .chain(PLATFORM_FAMILY.iter().map(|&name| FontFamilyName::Named(Cow::Borrowed(name)))),
        );
        (own, primary_len)
    }

    /// Resolves per-span families, layered OpenType features, and per-script fallback stacks into
    /// reusable scratch storage.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_span_and_script_styles_into(
        &mut self,
        text: &str,
        spans: &[Span],
        flat_styles: &[SpanStyle],
        script_runs: &[(Range<usize>, [u8; 4])],
        style: TextStyle,
        base_features: &[FontFeature],
        unligated: &[FontFeature],
        ligated_base: Option<&[FontFeature]>,
        mono_style: bool,
        mono_spans: &SpanMap<()>,
        resolved: &mut ResolvedSpanStyles,
        mono_ranges: &mut Vec<Range<usize>>,
        cuts: &mut Vec<usize>,
    ) {
        resolved.clear();
        let len = text.len();
        let mut synced_stacks = false;

        // 1. Per-span family & feature overrides.
        for (style_idx, s) in flat_styles.iter().enumerate() {
            let start = (s.start() as usize).min(len);
            let end = (s.end() as usize).min(len);
            if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                continue;
            }
            let range = start..end;
            if let Some(fam) = s.span_family() {
                if !synced_stacks {
                    self.sync_family_stacks();
                    synced_stacks = true;
                }
                let stack = self.resolve_family_stack_synced(SpanFamilyRef::from_span(fam));
                let primary_len = stack.primary_len();
                resolved.families.push((range.clone(), stack));
                resolved.family_primary_lens.push(primary_len);
                resolved.family_style_indices.push(style_idx);
            }
            let prose_base = ligated_base.unwrap_or(base_features);
            if let Some(fam) = s.span_family() {
                if !s.span_features().is_empty() || fam.is_mono() {
                    let base = if fam.is_mono() { unligated } else { prose_base };
                    resolved.features.push((range.clone(), merge_features(base, s.span_features())));
                }
            } else if !s.span_features().is_empty() {
                if mono_style || !mono_spans.overlaps(range.clone()) {
                    let base = if mono_style { unligated } else { prose_base };
                    resolved.features.push((range.clone(), merge_features(base, s.span_features())));
                } else {
                    mono_spans.for_each_in(range.clone(), |sub, cov| {
                        if text.is_char_boundary(sub.start) && text.is_char_boundary(sub.end) {
                            let base = if cov.is_some() { unligated } else { prose_base };
                            resolved.features.push((sub, merge_features(base, s.span_features())));
                        }
                    });
                }
            }
            if let Some(offset) = s.span_baseline_offset()
                && offset != 0.0
            {
                resolved.baselines.push((range.clone(), offset, s.expands_line_height()));
            }
            if let Some(ls) = s.span_letter_spacing() {
                resolved.letter_spacings.push((range.clone(), ls));
            }
            if let Some(ws) = s.span_word_spacing() { resolved.word_spacings.push((range.clone(), ws)); }
            if let Some(fw) = s.span_font_width() { resolved.widths.push((range.clone(), fw)); }
            if let Some(slang) = s.span_lang() {
                resolved.locales.push((range, slang));
            }
        }

        // 2. App-registered Zmth (math) fallback families for Route::Math.
        if let Some(names) = self.font_state.script_fallbacks.get(b"Zmth").cloned() {
            let parsed: Vec<FontFamilyName<'_>> = names.iter().map(|n| FontFamilyName::named(n.as_str())).collect();
            resolved.math_script.extend(
                self.font_state.family_aliases
                    .resolve_family_names(&self.font_state.fonts, parsed)
                    .into_iter()
                    .map(into_owned_family),
            );
        }

        // 3. Per-script fallback stacks: split each script run at any overlapping mono-span or
        //    SpanStyle::family boundary so every subrange keeps its own families FIRST, then the
        //    registered script fallbacks, then mono-script/symbol/math/platform fallbacks.
        if !script_runs.is_empty() {
            // Collect, sort, and coalesce overlapping/adjacent mono ranges once.
            mono_ranges.clear();
            mono_ranges.extend(
                spans
                    .iter()
                    .filter(|s| s.mono && s.start < s.end)
                    .map(|s| (s.start as usize).min(len)..(s.end as usize).min(len))
                    .filter(|r| !r.is_empty()),
            );
            if mono_ranges.len() > 1 {
                rune_core::sort::small_sort_unstable_by(mono_ranges, |a, b| {
                    (a.start, a.end) < (b.start, b.end)
                });
                mono_ranges.dedup_by(|next, prev| {
                    let merge = next.start <= prev.end;
                    if merge { prev.end = prev.end.max(next.end); }
                    merge
                });
            }
            let family_styles: SmallVec<usize, 8> = flat_styles
                .iter()
                .enumerate()
                .filter(|(_, s)| s.start() < s.end() && s.span_family().is_some())
                .map(|(i, _)| i)
                .collect();
            let fam_disjoint = family_styles
                .windows(2)
                .all(|w| flat_styles[w[0]].end() <= flat_styles[w[1]].start());
            let mut script_cache: SmallBuf<ScriptStackEntry<'_>, 8> = SmallBuf::new();
            let mut mono_cursor = 0usize;
            let mut prev_script_start = 0usize;

            for (script_range, tag) in script_runs {
                if script_range.is_empty() { continue; }
                let (rs_start, rs_end) = (script_range.start, script_range.end);
                if rs_start < prev_script_start {
                    mono_cursor = mono_ranges.partition_point(|r| r.end <= rs_start);
                } else {
                    while mono_ranges.get(mono_cursor).is_some_and(|r| r.end <= rs_start) {
                        mono_cursor += 1;
                    }
                }
                prev_script_start = rs_start;
                cuts.clear();
                cuts.push(rs_start);
                cuts.push(rs_end);
                for r in &mono_ranges[mono_cursor..] {
                    if r.start >= rs_end { break; }
                    if r.start > rs_start { cuts.push(r.start); }
                    if r.end < rs_end { cuts.push(r.end); }
                }
                if !family_styles.is_empty() {
                    let first = if fam_disjoint {
                        family_styles.partition_point(|&idx| (flat_styles[idx].end() as usize).min(len) <= rs_start)
                    } else {
                        0
                    };
                    for &idx in &family_styles[first..] {
                        let s = &flat_styles[idx];
                        let (fs, fe) = ((s.start() as usize).min(len), (s.end() as usize).min(len));
                        if fam_disjoint && fs >= rs_end { break; }
                        if fs < rs_end && fe > rs_start {
                            if fs > rs_start { cuts.push(fs); }
                            if fe < rs_end { cuts.push(fe); }
                        }
                    }
                }
                if cuts.len() > 2 {
                    rune_core::sort::sort_usize(cuts);
                    cuts.dedup();
                }
                let has_script_fb = self
                    .font_state
                    .script_fallbacks
                    .get(tag)
                    .is_some_and(|names| !names.is_empty());
                let mut sub_mono = mono_cursor;
                for w in cuts.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    if a >= b { continue; }
                    while mono_ranges.get(sub_mono).is_some_and(|r| r.end <= a) {
                        sub_mono += 1;
                    }
                    let span_fam = if family_styles.is_empty() {
                        None
                    } else if fam_disjoint {
                        let pos = family_styles.partition_point(|&idx| (flat_styles[idx].end() as usize) <= a);
                        family_styles
                            .get(pos)
                            .map(|&idx| &flat_styles[idx])
                            .filter(|s| (s.start() as usize) <= a && b <= (s.end() as usize))
                            .and_then(SpanStyle::span_family)
                    } else {
                        family_styles
                            .iter()
                            .rev()
                            .map(|&idx| &flat_styles[idx])
                            .find(|s| (s.start() as usize) <= a && b <= (s.end() as usize))
                            .and_then(SpanStyle::span_family)
                    };
                    let family_ref = if let Some(sf) = span_fam {
                        SpanFamilyRef::from_span(sf)
                    } else if mono_ranges
                        .get(sub_mono)
                        .is_some_and(|r| r.start <= a && b <= r.end)
                    {
                        SpanFamilyRef::Mono
                    } else {
                        SpanFamilyRef::from_tok(style.family)
                    };
                    let stack = if has_script_fb {
                        let is_mono = family_ref.is_mono();
                        let key = (*tag, family_ref, is_mono);
                        let cached = script_cache.iter().find_map(|(k, rc, n)| {
                            (*k == key).then(|| FamilyStack::Shared(Rc::clone(rc), *n))
                        });
                        if let Some(hit) = cached {
                            hit
                        } else {
                            let (own, own_is_mono) = self.own_family_names(family_ref);
                            debug_assert_eq!(own_is_mono, is_mono);
                            let (vec, n) = self.finish_family_stack(own, Some(*tag), own_is_mono);
                            let rc: Rc<[FontFamilyName<'static>]> = Rc::from(vec);
                            script_cache.push((key, Rc::clone(&rc), n));
                            FamilyStack::Shared(rc, n)
                        }
                    } else {
                        if !synced_stacks {
                            self.sync_family_stacks();
                            synced_stacks = true;
                        }
                        self.resolve_family_stack_synced(family_ref)
                    };
                    push_script_stack(resolved, a..b, stack);
                }
            }
        }
    }
}

type ScriptStackKey<'a> = ([u8; 4], SpanFamilyRef<'a>, bool);
type ScriptStackEntry<'a> = (ScriptStackKey<'a>, Rc<[FontFamilyName<'static>]>, usize);

#[inline]
fn push_script_stack(resolved: &mut ResolvedSpanStyles, range: Range<usize>, stack: FamilyStack) {
    let primary_len = stack.primary_len();
    let merge_prev = matches!(
        (resolved.scripts.last(), &stack),
        (Some((prev, FamilyStack::Shared(a, n))), FamilyStack::Shared(b, _))
            if prev.end == range.start && *n == primary_len && Rc::ptr_eq(a, b)
    );
    if merge_prev {
        if let Some((prev, _)) = resolved.scripts.last_mut() { prev.end = range.end; }
    } else {
        resolved.scripts.push((range, stack));
        resolved.script_primary_lens.push(primary_len);
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SpanFamilyRef<'a> {
    Sans,
    Mono,
    SystemMono,
    Named(&'a str),
}

impl<'a> SpanFamilyRef<'a> {
    fn from_span(f: &'a SpanFamily) -> Self {
        match f {
            SpanFamily::Sans => Self::Sans,
            SpanFamily::Mono => Self::Mono,
            SpanFamily::SystemMono => Self::SystemMono,
            SpanFamily::Named(list) => Self::Named(list.as_str()),
        }
    }

    pub(super) fn from_tok(f: Family) -> Self {
        match f {
            Family::Sans => Self::Sans,
            Family::Mono => Self::Mono,
            Family::SystemMono => Self::SystemMono,
            Family::Named(list) => Self::Named(list),
        }
    }

    fn is_mono(self) -> bool {
        matches!(self, Self::Mono | Self::SystemMono)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fonts_tests::system_fonts::tests::{make_test_font, register_test_font};

    const INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
    const PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

    #[test]
    fn span_family_reuses_family_stack_cache_and_matches_uncached() {
        let mut ts = TextSystem::with_config(
            crate::FontConfig::new()
                .families("Inter", "IBM Plex Mono")
                .system_fonts(false)
                .fonts(&[INTER, PLEX]),
        );
        ts.font_state.symbol_families.clear();
        ts.font_state.system_mono = Some(vec!["SysMonoTest".to_owned()]);
        register_test_font(&mut ts, make_test_font("SpanCacheTest", &['a', 'b'], false));
        register_test_font(&mut ts, make_test_font("MockSym", &['*'], false));
        ts.font_state.push_symbol_family_for_test("MockSym", false);

        let named_list_str = "SpanCacheTest, IBM Plex Mono";
        let families = [
            SpanFamily::Sans,
            SpanFamily::Mono,
            SpanFamily::SystemMono,
            SpanFamily::Named(named_list_str.to_owned()),
        ];
        let text = "abcdefghijkl";
        let flat: Vec<SpanStyle> = families
            .iter()
            .enumerate()
            .map(|(i, fam)| SpanStyle::new(i * 3, i * 3 + 3).family(fam.clone()))
            .collect();
        let style = TextStyle::new(14.0, 400.0);
        let empty_mono = SpanMap::empty();
        let mut resolved = ResolvedSpanStyles::default();
        let mut mono_ranges = Vec::new();
        let mut cuts = Vec::new();

        ts.resolve_span_and_script_styles_into(
            text, &[], &flat, &[], style, &[], &[], None, false, &empty_mono,
            &mut resolved, &mut mono_ranges, &mut cuts,
        );
        assert_eq!(resolved.families.len(), families.len());
        assert_eq!(ts.family_stacks.named_len(), 1);
        for (i, fam) in families.iter().enumerate() {
            let (own, is_mono) = ts.own_family_names(SpanFamilyRef::from_span(fam));
            let (expected, expected_primary) = ts.finish_family_stack(own, None, is_mono);
            assert_eq!(resolved.families[i].1.as_slice(), expected.as_slice(), "stack mismatch for {fam:?}");
            assert_eq!(resolved.family_primary_lens[i], expected_primary, "primary_len mismatch for {fam:?}");
        }

        // Repeating the same spans, adding an unmapped script run, and querying the matching
        // base `Family::Named` stack must all hit `FamilyStackCache` with zero extra builds.
        let builds_warm = ts.family_stacks.builds;
        let unmapped_script = [(0..3, *b"Grek")];
        ts.resolve_span_and_script_styles_into(
            text, &[], &flat, &unmapped_script, style, &[], &[], None, false, &empty_mono,
            &mut resolved, &mut mono_ranges, &mut cuts,
        );
        assert_eq!(ts.family_stacks.builds, builds_warm);
        let (own_grek, mono_grek) = ts.own_family_names(SpanFamilyRef::Sans);
        let (exp_grek, exp_grek_len) = ts.finish_family_stack(own_grek, Some(*b"Grek"), mono_grek);
        assert_eq!(resolved.scripts.len(), 1);
        assert_eq!(resolved.scripts[0].1.as_slice(), exp_grek.as_slice());
        assert!(matches!(resolved.scripts[0].1, FamilyStack::Shared(..)));
        assert!(std::ptr::eq(resolved.scripts[0].1.as_ptr(), resolved.families[0].1.as_ptr()));
        assert_eq!(resolved.script_primary_lens[0], exp_grek_len);

        let (base_named, _) = ts.resolve_base_family_stacks(Family::Named(named_list_str), false);
        assert_eq!(ts.family_stacks.builds, builds_warm);
        assert_eq!(base_named.as_slice(), resolved.families[3].1.as_slice());
        assert!(std::ptr::eq(base_named.as_ptr(), resolved.families[3].1.as_ptr()));

        // Duplicate spans with the same `SpanFamily` share the exact same `FamilyStack::Shared`
        // backing slice pointer (Rc clone only, no per-span `Vec` or `String` clone).
        for (i, fam) in families.iter().enumerate() {
            let dup_flat = [
                SpanStyle::new(0, 3).family(fam.clone()),
                SpanStyle::new(3, 6).family(fam.clone()),
            ];
            let mut dup_resolved = ResolvedSpanStyles::default();
            ts.resolve_span_and_script_styles_into(
                text, &[], &dup_flat, &[], style, &[], &[], None, false, &empty_mono,
                &mut dup_resolved, &mut mono_ranges, &mut cuts,
            );
            assert_eq!(dup_resolved.families.len(), 2);
            let a = &dup_resolved.families[0].1;
            let b = &dup_resolved.families[1].1;
            assert!(matches!(a, FamilyStack::Shared(..)), "expected shared stack for {fam:?}");
            assert!(matches!(b, FamilyStack::Shared(..)), "expected shared stack for {fam:?}");
            assert!(
                !a.is_empty() && a.len() == b.len() && std::ptr::eq(a.as_ptr(), b.as_ptr()),
                "duplicate span family must share backing slice for {fam:?}",
            );
            assert!(
                std::ptr::eq(a.as_ptr(), resolved.families[i].1.as_ptr()),
                "duplicate span family must reuse cached backing slice for {fam:?}",
            );
        }
        assert_eq!(ts.family_stacks.builds, builds_warm);

        // A registered script fallback still takes the script-insertion path before tail fallbacks.
        assert!(ts.set_script_fallback(*b"Cyrl", "SpanCacheTest"));
        let mapped_script = [(0..3, *b"Cyrl")];
        ts.resolve_span_and_script_styles_into(
            text, &[], &flat, &mapped_script, style, &[], &[], None, false, &empty_mono,
            &mut resolved, &mut mono_ranges, &mut cuts,
        );
        let (own_cyrl, mono_cyrl) = ts.own_family_names(SpanFamilyRef::Sans);
        let (exp_cyrl, exp_cyrl_len) = ts.finish_family_stack(own_cyrl, Some(*b"Cyrl"), mono_cyrl);
        assert_eq!(resolved.scripts.len(), 1);
        assert_eq!(resolved.scripts[0].1.as_slice(), exp_cyrl.as_slice());
        assert!(matches!(resolved.scripts[0].1, FamilyStack::Shared(..)));
        assert!(!std::ptr::eq(resolved.scripts[0].1.as_ptr(), resolved.families[0].1.as_ptr()));
        assert_eq!(resolved.script_primary_lens[0], exp_cyrl_len);
        assert!(exp_cyrl[..exp_cyrl_len].contains(&FontFamilyName::named("SpanCacheTest")));

        // Mutating symbol_families invalidates cached span stacks.
        let builds_before_mut = ts.family_stacks.builds;
        ts.font_state.symbol_families.push("MockSym2");
        ts.resolve_span_and_script_styles_into(
            text, &[], &flat[..1], &[], style, &[], &[], None, false, &empty_mono,
            &mut resolved, &mut mono_ranges, &mut cuts,
        );
        assert!(ts.family_stacks.builds > builds_before_mut);
        assert!(resolved.families[0].1.contains(&FontFamilyName::named("MockSym2")));
    }
    #[test]
    fn resolved_base_family_ids_cache_hits_and_invalidates() {
        use crate::fonts::blob::FontBlob;
        use crate::fonts::collection::{FontCollection, FontInfoOverride};

        let named = |s: &str| Some(FontInfoOverride { family_name: Some(s.into()), ..Default::default() });
        let mut ts = TextSystem::with_config(
            crate::FontConfig::new()
                .families("Inter", "IBM Plex Mono")
                .system_fonts(false)
                .fonts(&[INTER, PLEX]),
        );
        ts.font_state.symbol_families.clear();

        let (sans, mono) = ts.resolve_base_family_stacks(Family::Sans, true);
        let mono = mono.expect("mono stack");
        let hits0 = ts.family_stacks.id_hits;
        let ids1 = ts.resolve_cached_family_ids(Family::Sans, &sans);
        assert_eq!(ts.family_stacks.id_hits, hits0);
        let ids2 = ts.resolve_cached_family_ids(Family::Sans, &sans);
        assert_eq!(ids1, ids2);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 1);

        let mids1 = ts.resolve_cached_family_ids(Family::Mono, &mono);
        let mids2 = ts.resolve_cached_family_ids(Family::Mono, &mono);
        assert_eq!(mids1, mids2);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 2);

        // `Family::Named` and `FamilyStack::Owned` bypass the base ID cache.
        let owned = FamilyStack::Owned(sans.as_slice().to_vec(), sans.primary_len());
        assert_eq!(ts.resolve_cached_family_ids(Family::Sans, &owned), ids1);
        assert_eq!(ts.resolve_cached_family_ids(Family::Named("Inter"), &sans), ids1);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 2);

        // `invalidation_epoch` and `system_mono_epoch` bumps invalidate without returning stale IDs.
        ts.font_state.invalidation_epoch = ts.font_state.invalidation_epoch.wrapping_add(1);
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 2);
        let (sans, _) = ts.resolve_base_family_stacks(Family::Sans, false);
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans);
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 3);
        ts.font_state.system_mono_epoch = ts.font_state.system_mono_epoch.wrapping_add(1);
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans);
        assert_eq!(ts.family_stacks.id_hits, hits0 + 3);

        // Equal-`family_count` swap with reversed IDs must never return stale `FamilyId`s.
        let inter = FontBlob::from_static(INTER);
        let plex = FontBlob::from_static(PLEX);
        let mut col_ab = FontCollection::new();
        let a_ab = col_ab.register_fonts(inter.clone(), named("A"))[0].0;
        let _ = col_ab.register_fonts(plex.clone(), named("B"));
        let mut col_ba = FontCollection::new();
        let _ = col_ba.register_fonts(plex, named("B"));
        let a_ba = col_ba.register_fonts(inter, named("A"))[0].0;
        assert_ne!(a_ab, a_ba);
        assert_eq!(col_ab.family_count(), col_ba.family_count());

        ts.set_families("A", "B");
        ts.font_state.fonts = col_ab;
        let (sans_ab, _) = ts.resolve_base_family_stacks(Family::Sans, false);
        assert_eq!(ts.resolve_cached_family_ids(Family::Sans, &sans_ab).as_slice(), &[a_ab]);
        ts.font_state.fonts = col_ba;
        assert_eq!(ts.resolve_cached_family_ids(Family::Sans, &sans_ab).as_slice(), &[a_ba]);

        // Adding an alias invalidates via `alias_len`.
        let (sans_ba, _) = ts.resolve_base_family_stacks(Family::Sans, false);
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans_ba);
        let hits_before_alias = ts.family_stacks.id_hits;
        assert!(ts.font_state.family_aliases.record_requested(&ts.font_state.fonts, "AliasA", &[a_ba]));
        let _ = ts.resolve_cached_family_ids(Family::Sans, &sans_ba);
        assert_eq!(ts.family_stacks.id_hits, hits_before_alias);

        // Spilled `Shared` (`> 8` families) tracks exact `heap_bytes` and drops to 0 on `rest()`.
        let mut names = Vec::new();
        for i in 0..10 {
            let fam = format!("ManyFam{i}");
            register_test_font(&mut ts, make_test_font(&fam, &['a'], false));
            names.push(fam);
        }
        let joined = names.join(", ");
        ts.set_families(&joined, "B");
        let (big_stack, _) = ts.resolve_base_family_stacks(Family::Sans, false);
        let big_ids = ts.resolve_cached_family_ids(Family::Sans, &big_stack);
        assert!(matches!(big_ids, crate::engine::FamilyStack::Shared { .. }));
        if procwatch::gauges_enabled() {
            assert_eq!(ts.family_stacks.gauge_bytes(), ts.family_stacks.heap_bytes());
        }
        ts.rest();
        assert_eq!(ts.family_stacks.heap_bytes(), 0);
        assert_eq!(ts.family_stacks.gauge_bytes(), 0);
    }

    fn script_test_system() -> TextSystem {
        let cfg = crate::FontConfig::new()
            .families("Inter", "IBM Plex Mono").system_fonts(false).fonts(&[INTER, PLEX]);
        let mut ts = TextSystem::with_config(cfg);
        ts.font_state.symbol_families.clear();
        ts
    }
    fn shared_rc_eq(a: &FamilyStack, b: &FamilyStack) -> bool {
        matches!((a, b), (FamilyStack::Shared(x, _), FamilyStack::Shared(y, _)) if Rc::ptr_eq(x, y))
    }
    fn run_scripts(
        ts: &mut TextSystem, spans: &[Span], flat: &[SpanStyle],
        runs: &[(Range<usize>, [u8; 4])], mono: &mut Vec<Range<usize>>,
    ) -> ResolvedSpanStyles {
        let (mut res, mut cuts) = (ResolvedSpanStyles::default(), Vec::new());
        ts.resolve_span_and_script_styles_into(
            "abcdefghijkl", spans, flat, runs, TextStyle::new(14.0, 400.0),
            &[], &[], None, false, &SpanMap::empty(), &mut res, mono, &mut cuts,
        );
        res
    }
    fn assert_script(
        ts: &mut TextSystem, res: &ResolvedSpanStyles, idx: usize,
        range: Range<usize>, fam: SpanFamilyRef<'_>, tag: [u8; 4],
    ) {
        let (own, is_mono) = ts.own_family_names(fam);
        let (exp, exp_len) = ts.finish_family_stack(own, Some(tag), is_mono);
        assert_eq!(res.scripts[idx].0, range);
        assert_eq!(res.scripts[idx].1.as_slice(), exp.as_slice());
        assert_eq!(res.script_primary_lens[idx], exp_len);
    }

    #[test]
    fn alternating_script_runs_share_cached_rc_stacks() {
        let mut ts = script_test_system();
        assert!(ts.set_script_fallback(*b"Hani", "HaniFb"));
        assert!(ts.set_script_fallback(*b"Latn", "LatnFb"));
        let runs = [(0..3, *b"Hani"), (3..6, *b"Latn"), (6..9, *b"Hani")];
        let res = run_scripts(&mut ts, &[], &[], &runs, &mut Vec::new());
        let s = &res.scripts;
        assert_eq!(s.len(), 3);
        assert!(shared_rc_eq(&s[0].1, &s[2].1) && !shared_rc_eq(&s[0].1, &s[1].1));
        assert!(matches!(s[1].1, FamilyStack::Shared(..)));
        assert_script(&mut ts, &res, 0, 0..3, SpanFamilyRef::Sans, *b"Hani");
        assert_script(&mut ts, &res, 1, 3..6, SpanFamilyRef::Sans, *b"Latn");
        assert_script(&mut ts, &res, 2, 6..9, SpanFamilyRef::Sans, *b"Hani");
    }

    #[test]
    fn script_cache_separates_mono_and_coalesces_mono_ranges() {
        let mut ts = script_test_system();
        ts.font_state.mono_scripts = Some(vec!["MockMonoFb"]);
        assert!(ts.set_script_fallback(*b"Hani", "HaniFb"));
        let spans = [
            Span::new(6, 9).mono(), Span::new(2, 5).mono(),
            Span::new(4, 6).mono(), Span::new(10, 10).mono(),
        ];
        let mut mono = Vec::new();
        let res = run_scripts(&mut ts, &spans, &[], &[(0..12, *b"Hani")], &mut mono);
        let s = &res.scripts;
        assert_eq!((mono.as_slice(), s.len()), (&[2..9][..], 3));
        assert!(shared_rc_eq(&s[0].1, &s[2].1) && !shared_rc_eq(&s[0].1, &s[1].1));
        assert!(matches!(s[1].1, FamilyStack::Shared(..)));
        assert!(!s[0].1.contains(&FontFamilyName::named("MockMonoFb")));
        assert!(s[1].1.contains(&FontFamilyName::named("MockMonoFb")));
        assert_script(&mut ts, &res, 0, 0..2, SpanFamilyRef::Sans, *b"Hani");
        assert_script(&mut ts, &res, 1, 2..9, SpanFamilyRef::Mono, *b"Hani");
        assert_script(&mut ts, &res, 2, 9..12, SpanFamilyRef::Sans, *b"Hani");
    }

    #[test]
    fn overlapping_span_family_overrides_keep_last_wins_and_merge() {
        let mut ts = script_test_system();
        assert!(ts.set_script_fallback(*b"Hani", "HaniFb"));
        let flat = [
            SpanStyle::new(0, 10).family(SpanFamily::Named("FamA".to_owned())),
            SpanStyle::new(2, 6).family(SpanFamily::Named("FamB".to_owned())),
            SpanStyle::new(4, 8).family(SpanFamily::Named("FamA".to_owned())),
            SpanStyle::new(8, 10).feature(*b"tnum", 1),
        ];
        let spans = [Span::new(4, 8).mono()];
        let res = run_scripts(&mut ts, &spans, &flat, &[(0..12, *b"Hani")], &mut Vec::new());
        let s = &res.scripts;
        assert_eq!(s.len(), 4);
        assert!(shared_rc_eq(&s[0].1, &s[2].1) && !shared_rc_eq(&s[0].1, &s[1].1));
        assert_script(&mut ts, &res, 0, 0..2, SpanFamilyRef::Named("FamA"), *b"Hani");
        assert_script(&mut ts, &res, 1, 2..4, SpanFamilyRef::Named("FamB"), *b"Hani");
        assert_script(&mut ts, &res, 2, 4..10, SpanFamilyRef::Named("FamA"), *b"Hani");
        assert_script(&mut ts, &res, 3, 10..12, SpanFamilyRef::Sans, *b"Hani");
    }

    #[test]
    fn unmapped_and_unsorted_script_runs_use_base_stack_and_cursor() {
        let mut ts = script_test_system();
        assert!(ts.set_script_fallback(*b"Hani", "HaniFb"));
        assert!(ts.font_state.script_fallbacks.insert(*b"Armn", Vec::new()).is_none());
        let (base, _) = ts.resolve_base_family_stacks(Family::Sans, false);
        let builds = ts.family_stacks.builds;
        let runs = [(6..9, *b"Armn"), (3..3, *b"Hani"), (0..3, *b"Grek"), (3..6, *b"Hani")];
        let spans = [Span::new(3, 6).mono()];
        let res = run_scripts(&mut ts, &spans, &[], &runs, &mut Vec::new());
        let s = &res.scripts;
        assert_eq!((ts.family_stacks.builds, s.len()), (builds, 3));
        assert_eq!((&s[0].0, &s[1].0), (&(6..9), &(0..3)));
        assert!(shared_rc_eq(&s[0].1, &base) && shared_rc_eq(&s[1].1, &base));
        assert!(matches!(s[2].1, FamilyStack::Shared(..)) && !shared_rc_eq(&s[2].1, &base));
        assert_script(&mut ts, &res, 2, 3..6, SpanFamilyRef::Mono, *b"Hani");
    }
}
