//! Family stacks and OpenType features for styled spans and script runs.

use std::borrow::Cow;
use std::ops::Range;

use crate::engine::Feature as FontFeature;
use crate::fonts::css::FontFamilyName;
use rune_core::tok::{Family, TextStyle};

use crate::layout::span::merge_features;
use crate::layout::span_map::SpanMap;
use crate::{Span, SpanFamily, SpanStyle, TextSystem, family_list, named_list, named_list_uses_system_mono};

use super::{FamilyStack, PLATFORM_FAMILY, clear_vec, into_owned_family};

/// Pre-resolved family stacks and OpenType feature lists ready to push onto Parley's
/// `RangedBuilder`.
#[derive(Default)]
pub(crate) struct ResolvedSpanStyles {
    /// Per-`SpanStyle` family overrides `(clamped_range, stack)`.
    pub(crate) families: Vec<(Range<usize>, FamilyStack)>,
    pub(crate) family_primary_lens: Vec<usize>,
    /// Per-`SpanStyle` OpenType feature overrides `(clamped_range, features)`.
    pub(crate) features: Vec<(Range<usize>, Vec<FontFeature>)>,
    /// Per-`SpanStyle` non-zero baseline offsets `(clamped_range, offset_pt, expand_line_height)`.
    pub(crate) baselines: Vec<(Range<usize>, f32, bool)>,
    /// Per-`SpanStyle` letter-spacing overrides `(clamped_range, spacing_pt)`.
    pub(crate) letter_spacings: Vec<(Range<usize>, f32)>,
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
        clear_vec(&mut self.features);
        clear_vec(&mut self.baselines);
        clear_vec(&mut self.letter_spacings);
        clear_vec(&mut self.locales);
        clear_vec(&mut self.scripts);
        clear_vec(&mut self.script_primary_lens);
        clear_vec(&mut self.math_script);
    }

    #[cfg(test)]
    pub(super) fn total_capacity(&self) -> usize {
        self.families.capacity()
            + self.family_primary_lens.capacity()
            + self.features.capacity()
            + self.baselines.capacity()
            + self.letter_spacings.capacity()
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
        for s in flat_styles {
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
            // Collect mono span ranges (even on ASCII if `Latn` was registered).
            mono_ranges.clear();
            mono_ranges.extend(
                spans
                    .iter()
                    .filter(|s| s.mono && s.start < s.end)
                    .map(|s| (s.start as usize).min(len)..(s.end as usize).min(len))
                    .filter(|r| !r.is_empty()),
            );
            rune_core::sort::small_sort_unstable_by(mono_ranges, |a, b| a.start < b.start);

            for (script_range, tag) in script_runs {
                cuts.clear();
                cuts.push(script_range.start);
                cuts.push(script_range.end);
                for r in mono_ranges.iter() {
                    if r.start < script_range.end && r.end > script_range.start {
                        cuts.push(r.start.max(script_range.start));
                        cuts.push(r.end.min(script_range.end));
                    }
                }
                for s in flat_styles {
                    if s.span_family().is_none() {
                        continue;
                    }
                    let rs = (s.start() as usize).min(len);
                    let re = (s.end() as usize).min(len);
                    if rs < script_range.end && re > script_range.start {
                        cuts.push(rs.max(script_range.start));
                        cuts.push(re.min(script_range.end));
                    }
                }
                rune_core::sort::sort_usize(cuts);
                cuts.dedup();
                for w in cuts.windows(2) {
                    let (a, b) = (w[0], w[1]);
                    if a >= b {
                        continue;
                    }
                    let span_fam = flat_styles
                        .iter()
                        .rev()
                        .find(|s| (s.start() as usize) <= a && b <= (s.end() as usize) && s.span_family().is_some())
                        .and_then(SpanStyle::span_family);
                    let family_ref = if let Some(sf) = span_fam {
                        SpanFamilyRef::from_span(sf)
                    } else if mono_ranges.iter().any(|r| r.start <= a && b <= r.end) {
                        SpanFamilyRef::Mono
                    } else {
                        SpanFamilyRef::from_tok(style.family)
                    };
                    let has_script_fb = self
                        .font_state
                        .script_fallbacks
                        .get(tag)
                        .is_some_and(|names| !names.is_empty());
                    let stack = if has_script_fb {
                        let (own, is_mono) = self.own_family_names(family_ref);
                        let (vec, primary_len) = self.finish_family_stack(own, Some(*tag), is_mono);
                        FamilyStack::Owned(vec, primary_len)
                    } else {
                        if !synced_stacks {
                            self.sync_family_stacks();
                            synced_stacks = true;
                        }
                        self.resolve_family_stack_synced(family_ref)
                    };
                    let primary_len = stack.primary_len();
                    resolved.scripts.push((a..b, stack));
                    resolved.script_primary_lens.push(primary_len);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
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
        assert!(matches!(resolved.scripts[0].1, FamilyStack::Owned(..)));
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
}
