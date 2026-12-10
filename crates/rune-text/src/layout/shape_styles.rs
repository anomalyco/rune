//! Per-span family/feature stack resolution and per-script fallback stack composition for
//! [`TextSystem::layout_input`](super::shape).

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use parley::{FontFamilyName, FontFeature};
use rune_core::tok::{Family, TextStyle};

use crate::layout::span::merge_parley_features;
use crate::layout::span_map::SpanMap;
use crate::{Span, SpanFamily, SpanStyle, TextSystem, family_list, named_list, named_list_uses_system_mono};

/// The family every stack ends in: in a browser, the face the page draws (`platform_face`).
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
const PLATFORM_FAMILY: &[&str] = crate::fonts::platform_face::FAMILY;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
const PLATFORM_FAMILY: &[&str] = &[];

fn into_owned_family(f: FontFamilyName<'_>) -> FontFamilyName<'static> {
    match f {
        FontFamilyName::Named(name) => FontFamilyName::Named(Cow::Owned(name.into_owned())),
        FontFamilyName::Generic(g) => FontFamilyName::Generic(g),
    }
}

/// Base family stack returned for a single shaping call without allocating on cache hits.
#[derive(Clone)]
pub(crate) enum FamilyStack {
    Shared(Rc<[FontFamilyName<'static>]>),
    Owned(Vec<FontFamilyName<'static>>),
}

impl FamilyStack {
    #[inline]
    pub(crate) fn as_slice(&self) -> &[FontFamilyName<'static>] {
        match self {
            Self::Shared(s) => s,
            Self::Owned(v) => v,
        }
    }
}

/// Cached resolved `with_symbols` family stacks for `Family::Sans`, `Family::Mono`, and
/// `Family::SystemMono`, keyed by exact input equality plus monotonic alias/epoch counters.
/// Cleared in `TextSystem::trim_caches` so idle rest holds zero extra bytes.
#[derive(Default)]
pub(crate) struct FamilyStackCache {
    valid: bool,
    sans_key: String,
    mono_key: String,
    system_mono_key: Vec<String>,
    symbol_key: Vec<&'static str>,
    math_key: Vec<&'static str>,
    mono_scripts_key: Vec<&'static str>,
    alias_len: usize,
    shaped_epoch: u64,
    sans: Option<Rc<[FontFamilyName<'static>]>>,
    mono: Option<Rc<[FontFamilyName<'static>]>>,
    system_mono: Option<Rc<[FontFamilyName<'static>]>>,
    #[cfg(test)]
    pub(crate) builds: usize,
}

impl FamilyStackCache {
    pub(crate) fn clear(&mut self) {
        self.valid = false;
        self.sans_key = String::new();
        self.mono_key = String::new();
        self.system_mono_key = Vec::new();
        self.symbol_key = Vec::new();
        self.math_key = Vec::new();
        self.mono_scripts_key = Vec::new();
        self.sans = None;
        self.mono = None;
        self.system_mono = None;
    }

    #[allow(clippy::too_many_arguments)]
    fn sync(
        &mut self,
        sans: &str,
        mono: &str,
        system_mono: &[String],
        symbols: &[&'static str],
        math: &[&'static str],
        mono_scripts: &[&'static str],
        alias_len: usize,
        shaped_epoch: u64,
    ) {
        if self.valid
            && self.alias_len == alias_len
            && self.shaped_epoch == shaped_epoch
            && self.sans_key == sans
            && self.mono_key == mono
            && self.symbol_key.as_slice() == symbols
            && self.math_key.as_slice() == math
            && self.mono_scripts_key.as_slice() == mono_scripts
            && self.system_mono_key.as_slice() == system_mono
        {
            return;
        }
        self.valid = true;
        self.sans_key.clear();
        self.sans_key.push_str(sans);
        self.mono_key.clear();
        self.mono_key.push_str(mono);
        self.system_mono_key.clear();
        self.system_mono_key.extend_from_slice(system_mono);
        self.symbol_key.clear();
        self.symbol_key.extend_from_slice(symbols);
        self.math_key.clear();
        self.math_key.extend_from_slice(math);
        self.mono_scripts_key.clear();
        self.mono_scripts_key.extend_from_slice(mono_scripts);
        self.alias_len = alias_len;
        self.shaped_epoch = shaped_epoch;
        self.sans = None;
        self.mono = None;
        self.system_mono = None;
    }
}

fn build_with_symbols(
    aliases: &crate::fonts::aliases::FamilyAliases,
    collection: &mut parley::fontique::Collection,
    primary: &str,
    system: &[String],
    sans: &str,
    extra: &[&'static str],
    symbols: &[&'static str],
    math: &[&'static str],
) -> (Vec<FontFamilyName<'static>>, bool) {
    let raw = family_list(primary, system, sans);
    let raw_snapshot: Vec<FontFamilyName<'static>> = if aliases.len() > 0 {
        raw.iter().cloned().map(into_owned_family).collect()
    } else {
        Vec::new()
    };
    let resolved = aliases.resolve_family_names(collection, raw);
    let had_alias = !raw_snapshot.is_empty()
        && resolved.iter().zip(&raw_snapshot).any(|(a, b)| a != b);
    let mut out = Vec::with_capacity(
        resolved.len() + extra.len() + symbols.len() + math.len() + PLATFORM_FAMILY.len(),
    );
    out.extend(resolved.into_iter().map(into_owned_family));
    out.extend(
        extra
            .iter()
            .chain(symbols.iter())
            .chain(math)
            .chain(PLATFORM_FAMILY)
            .map(|&name| FontFamilyName::Named(Cow::Borrowed(name))),
    );
    (out, had_alias)
}

/// Pre-resolved family stacks and OpenType feature lists ready to push onto Parley's
/// `RangedBuilder`.
#[derive(Default)]
pub(crate) struct ResolvedSpanStyles {
    /// Per-`SpanStyle` family overrides `(clamped_range, stack)`.
    pub(crate) families: Vec<(Range<usize>, Vec<FontFamilyName<'static>>)>,
    /// Per-`SpanStyle` OpenType feature overrides `(clamped_range, features)`.
    pub(crate) features: Vec<(Range<usize>, Vec<FontFeature>)>,
    /// Per-`SpanStyle` non-zero baseline offsets `(clamped_range, offset_pt, expand_line_height)`.
    pub(crate) baselines: Vec<(Range<usize>, f32, bool)>,
    /// Per-`SpanStyle` letter-spacing overrides `(clamped_range, spacing_pt)`.
    pub(crate) letter_spacings: Vec<(Range<usize>, f32)>,
    /// Per-script fallback stacks `(subrange, stack)` with each run's own families first,
    /// followed by the app's registered script fallbacks, followed by mono-script, symbol,
    /// math, and platform fallbacks.
    pub(crate) scripts: Vec<(Range<usize>, Vec<FontFamilyName<'static>>)>,
    /// App-registered `Zmth` (math) fallback families, tried ahead of system `MATH_FAMILIES`
    /// on `Route::Math` ranges.
    pub(crate) math_script: Vec<FontFamilyName<'static>>,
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
                Some(SpanFamily::Mono) if self.slot_system_mono[1] => needs_sys_mono = true,
                Some(SpanFamily::Sans) if self.slot_system_mono[0] => needs_sys_mono = true,
                Some(SpanFamily::Named(list)) => {
                    if self.slot_system_mono[0] || named_list_uses_system_mono(list) {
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
                if let Some(names) = self.script_fallbacks.get(&tag) {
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

    /// Returns the resolved base family stack for `family` and, when `has_mono_span` is true,
    /// the resolved `Family::Mono` stack, reusing cached `Rc<[FontFamilyName<'static>]>` slices
    /// across cold shape misses while font inputs remain unchanged.
    pub(super) fn resolve_base_family_stacks(
        &mut self,
        family: Family,
        has_mono_span: bool,
    ) -> (FamilyStack, Option<FamilyStack>) {
        let math = self.math.as_deref().unwrap_or(&[]);
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        self.family_stacks.sync(
            self.sans.as_str(),
            self.mono.as_str(),
            system,
            &self.symbol_families,
            math,
            mono_scripts,
            self.family_aliases.len(),
            self.shaped_epoch,
        );
        let get_sans = |ts: &mut Self| -> FamilyStack {
            if let Some(cached) = &ts.family_stacks.sans {
                return FamilyStack::Shared(Rc::clone(cached));
            }
            #[cfg(test)]
            { ts.family_stacks.builds += 1; }
            let math = ts.math.as_deref().unwrap_or(&[]);
            let system = ts.system_mono.as_deref().unwrap_or_default();
            let (out, had_alias) = build_with_symbols(
                &ts.family_aliases,
                &mut ts.font_cx.collection,
                ts.sans.as_str(),
                system,
                ts.sans.as_str(),
                &[],
                &ts.symbol_families,
                math,
            );
            if had_alias {
                FamilyStack::Owned(out)
            } else {
                let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                ts.family_stacks.sans = Some(Rc::clone(&rc));
                FamilyStack::Shared(rc)
            }
        };
        let get_mono = |ts: &mut Self| -> FamilyStack {
            if let Some(cached) = &ts.family_stacks.mono {
                return FamilyStack::Shared(Rc::clone(cached));
            }
            #[cfg(test)]
            { ts.family_stacks.builds += 1; }
            let math = ts.math.as_deref().unwrap_or(&[]);
            let system = ts.system_mono.as_deref().unwrap_or_default();
            let mono_scripts = ts.mono_scripts.as_deref().unwrap_or(&[]);
            let (out, had_alias) = build_with_symbols(
                &ts.family_aliases,
                &mut ts.font_cx.collection,
                ts.mono.as_str(),
                system,
                ts.sans.as_str(),
                mono_scripts,
                &ts.symbol_families,
                math,
            );
            if had_alias {
                FamilyStack::Owned(out)
            } else {
                let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                ts.family_stacks.mono = Some(Rc::clone(&rc));
                FamilyStack::Shared(rc)
            }
        };
        let primary = match family {
            Family::Sans => get_sans(self),
            Family::Mono => get_mono(self),
            Family::Named(list) => {
                let tail = get_sans(self);
                let system = self.system_mono.as_deref().unwrap_or_default();
                let named = self.family_aliases.resolve_family_names(&mut self.font_cx.collection, named_list(list, system));
                let mut out = Vec::with_capacity(named.len() + tail.as_slice().len());
                out.extend(named.into_iter().map(into_owned_family));
                out.extend(tail.as_slice().iter().cloned());
                FamilyStack::Owned(out)
            }
            Family::SystemMono => {
                if let Some(cached) = &self.family_stacks.system_mono {
                    FamilyStack::Shared(Rc::clone(cached))
                } else {
                    let tail = get_mono(self);
                    let system = self.system_mono.as_deref().unwrap_or_default();
                    let mut out = Vec::with_capacity(system.len() + tail.as_slice().len());
                    out.extend(system.iter().map(|n| FontFamilyName::Named(Cow::Owned(n.clone()))));
                    out.extend(tail.as_slice().iter().cloned());
                    match tail {
                        FamilyStack::Shared(_) => {
                            let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                            self.family_stacks.system_mono = Some(Rc::clone(&rc));
                            FamilyStack::Shared(rc)
                        }
                        FamilyStack::Owned(_) => FamilyStack::Owned(out),
                    }
                }
            }
        };
        let mono = if !has_mono_span {
            None
        } else if family == Family::Mono {
            Some(primary.clone())
        } else {
            Some(get_mono(self))
        };
        (primary, mono)
    }

    /// Builds the own-family prefix (without `mono_scripts`, `symbol_families`, `math`, or
    /// `PLATFORM_FAMILY`) for an element `Family` or a `SpanFamily`.
    fn own_family_names(&mut self, family: SpanFamilyRef<'_>) -> (Vec<FontFamilyName<'static>>, bool) {
        let system = self.system_mono.as_deref().unwrap_or_default();
        let resolve = |collection: &mut parley::fontique::Collection, list: Vec<FontFamilyName<'_>>| -> Vec<FontFamilyName<'static>> {
            self.family_aliases
                .resolve_family_names(collection, list)
                .into_iter()
                .map(into_owned_family)
                .collect()
        };
        match family {
            SpanFamilyRef::Sans => (
                resolve(&mut self.font_cx.collection, family_list(self.sans.as_str(), system, self.sans.as_str())),
                false,
            ),
            SpanFamilyRef::Mono => (
                resolve(&mut self.font_cx.collection, family_list(self.mono.as_str(), system, self.sans.as_str())),
                true,
            ),
            SpanFamilyRef::SystemMono => {
                let mut out: Vec<FontFamilyName<'static>> = system
                    .iter()
                    .map(|name| FontFamilyName::Named(Cow::Owned(name.clone())))
                    .collect();
                out.extend(resolve(
                    &mut self.font_cx.collection,
                    family_list(self.mono.as_str(), system, self.sans.as_str()),
                ));
                (out, true)
            }
            SpanFamilyRef::Named(list) => {
                let mut out = resolve(&mut self.font_cx.collection, named_list(list, system));
                out.extend(resolve(
                    &mut self.font_cx.collection,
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
    ) -> Vec<FontFamilyName<'static>> {
        if let Some(tag) = script_tag
            && let Some(names) = self.script_fallbacks.get(&tag).cloned()
        {
            let parsed: Vec<FontFamilyName<'_>> = names.iter().map(|n| FontFamilyName::named(n.as_str())).collect();
            let resolved = self
                .family_aliases
                .resolve_family_names(&mut self.font_cx.collection, parsed)
                .into_iter()
                .map(into_owned_family);
            own.extend(resolved);
        }
        let extra: &[&'static str] = if is_mono { self.mono_scripts.as_deref().unwrap_or(&[]) } else { &[] };
        let math = self.math.as_deref().unwrap_or(&[]);
        own.extend(
            extra
                .iter()
                .chain(self.symbol_families.iter())
                .chain(math)
                .chain(PLATFORM_FAMILY)
                .map(|&name| FontFamilyName::Named(Cow::Borrowed(name))),
        );
        own
    }

    /// Resolves per-span families, layered OpenType features, and per-script fallback stacks.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn resolve_span_and_script_styles(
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
    ) -> ResolvedSpanStyles {
        let mut resolved = ResolvedSpanStyles::default();
        let len = text.len();

        // 1. Per-span family & feature overrides.
        for s in flat_styles {
            let start = (s.start() as usize).min(len);
            let end = (s.end() as usize).min(len);
            if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
                continue;
            }
            let range = start..end;
            if let Some(fam) = s.span_family() {
                let (own, is_mono) = self.own_family_names(SpanFamilyRef::from_span(fam));
                let stack = self.finish_family_stack(own, None, is_mono);
                resolved.families.push((range.clone(), stack));
            }
            let prose_base = ligated_base.unwrap_or(base_features);
            if let Some(fam) = s.span_family() {
                if !s.span_features().is_empty() || fam.is_mono() {
                    let base = if fam.is_mono() { unligated } else { prose_base };
                    resolved.features.push((range.clone(), merge_parley_features(base, s.span_features())));
                }
            } else if !s.span_features().is_empty() {
                if mono_style || !mono_spans.overlaps(range.clone()) {
                    let base = if mono_style { unligated } else { prose_base };
                    resolved.features.push((range.clone(), merge_parley_features(base, s.span_features())));
                } else {
                    mono_spans.for_each_in(range.clone(), |sub, cov| {
                        if text.is_char_boundary(sub.start) && text.is_char_boundary(sub.end) {
                            let base = if cov.is_some() { unligated } else { prose_base };
                            resolved.features.push((sub, merge_parley_features(base, s.span_features())));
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
                resolved.letter_spacings.push((range, ls));
            }
        }

        // 2. App-registered Zmth (math) fallback families for Route::Math.
        if let Some(names) = self.script_fallbacks.get(b"Zmth").cloned() {
            let parsed: Vec<FontFamilyName<'_>> = names.iter().map(|n| FontFamilyName::named(n.as_str())).collect();
            resolved.math_script = self
                .family_aliases
                .resolve_family_names(&mut self.font_cx.collection, parsed)
                .into_iter()
                .map(into_owned_family)
                .collect();
        }

        // 3. Per-script fallback stacks: split each script run at any overlapping mono-span or
        //    SpanStyle::family boundary so every subrange keeps its own families FIRST, then the
        //    registered script fallbacks, then mono-script/symbol/math/platform fallbacks.
        if !script_runs.is_empty() {
            // Collect mono span ranges (even on ASCII if `Latn` was registered).
            let mut mono_ranges: Vec<Range<usize>> = spans
                .iter()
                .filter(|s| s.mono && s.start < s.end)
                .map(|s| (s.start as usize).min(len)..(s.end as usize).min(len))
                .filter(|r| !r.is_empty())
                .collect();
            mono_ranges.sort_unstable_by_key(|r| r.start);

            for (script_range, tag) in script_runs {
                let mut cuts: Vec<usize> = vec![script_range.start, script_range.end];
                for r in &mono_ranges {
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
                cuts.sort_unstable();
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
                    let (own, is_mono) = self.own_family_names(family_ref);
                    let stack = self.finish_family_stack(own, Some(*tag), is_mono);
                    resolved.scripts.push((a..b, stack));
                }
            }
        }

        resolved
    }
}

#[derive(Clone, Copy)]
enum SpanFamilyRef<'a> {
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

    fn from_tok(f: Family) -> Self {
        match f {
            Family::Sans => Self::Sans,
            Family::Mono => Self::Mono,
            Family::SystemMono => Self::SystemMono,
            Family::Named(list) => Self::Named(list),
        }
    }
}

/// Collects valid UTF-8 byte ranges of `spans` that override font size, when at least one
/// flattened [`SpanStyle`] requests [`crate::LineHeightMode::Relative`].
pub(crate) fn resized_span_ranges(
    text: &str,
    spans: &[Span],
    flat_styles: &[SpanStyle],
) -> Vec<Range<usize>> {
    if !flat_styles
        .iter()
        .any(|s| s.span_line_height_mode() == Some(crate::LineHeightMode::Relative))
    {
        return Vec::new();
    }
    spans
        .iter()
        .filter(|s| s.start < s.end && s.size.is_some())
        .map(|s| (s.start as usize).min(text.len())..(s.end as usize).min(text.len()))
        .filter(|r| !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect()
}

/// Pushes the paragraph-default `LineHeight` (and `VerticalAlign::TOP` across `0..text.len()` for
/// [`crate::LineHeightMode::TopAligned`]) onto Parley's `RangedBuilder`.
pub(crate) fn push_default_line_height(
    b: &mut parley::RangedBuilder<'_, crate::Ink>,
    mode: crate::LineHeightMode,
    line_px: f32,
    text_len: usize,
) {
    match mode {
        crate::LineHeightMode::Relative | crate::LineHeightMode::Absolute => {
            b.push_default(parley::LineHeight::Absolute(line_px));
        }
        crate::LineHeightMode::FontMetrics => {
            b.push_default(parley::LineHeight::MetricsRelative(1.0));
        }
        crate::LineHeightMode::TopAligned => {
            b.push_default(parley::LineHeight::Absolute(line_px));
            if text_len > 0 {
                b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::TOP), 0..text_len);
            }
        }
    }
}

/// Applies per-range [`SpanStyle::line_height_mode`] overrides from `flat_styles` onto Parley's
/// `RangedBuilder` after `Span` sizes and defaults have been pushed.
pub(crate) fn push_span_line_height_modes(
    b: &mut parley::RangedBuilder<'_, crate::Ink>,
    text: &str,
    flat_styles: &[SpanStyle],
    resized_ranges: &[Range<usize>],
    paragraph_mode: crate::LineHeightMode,
    line_px: f32,
    rel_ratio: f32,
) {
    for s in flat_styles {
        let Some(mode) = s.span_line_height_mode() else { continue };
        let start = (s.start() as usize).min(text.len());
        let end = (s.end() as usize).min(text.len());
        if start >= end || !text.is_char_boundary(start) || !text.is_char_boundary(end) {
            continue;
        }
        let range = start..end;
        match mode {
            crate::LineHeightMode::Relative => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                for rr in resized_ranges {
                    let lo = rr.start.max(range.start);
                    let hi = rr.end.min(range.end);
                    if lo < hi {
                        b.push(parley::LineHeight::FontSizeRelative(rel_ratio), lo..hi);
                    }
                }
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::Absolute => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::FontMetrics => {
                b.push(parley::LineHeight::MetricsRelative(1.0), range.clone());
                if paragraph_mode == crate::LineHeightMode::TopAligned {
                    b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::BASELINE), range);
                }
            }
            crate::LineHeightMode::TopAligned => {
                b.push(parley::LineHeight::Absolute(line_px), range.clone());
                b.push(parley::StyleProperty::VerticalAlign(parley::VerticalAlign::TOP), range);
            }
        }
    }
}

/// Precomputed per-`SpanStyle` letter-spacing overrides and the exact first-pass `LetterSpacing`
/// values pushed onto Parley's `RangedBuilder` (override + predicted `trak` correction).
pub(crate) struct SpanLetterSpacings {
    pub(crate) pushed: Vec<(Range<usize>, f32)>,
    /// `(override_ls, pushed_ls)` per byte range.
    map: SpanMap<(f32, f32)>,
}

impl SpanLetterSpacings {
    pub(crate) fn new(overrides: &[(Range<usize>, f32)], predicted_trak: impl Fn(usize) -> f32) -> Self {
        if overrides.is_empty() { return Self { pushed: Vec::new(), map: SpanMap::empty() }; }
        let (mut pushed, mut entries) = (Vec::with_capacity(overrides.len()), Vec::with_capacity(overrides.len()));
        for (r, ls) in overrides {
            let ls = *ls;
            let p = ls + predicted_trak(r.start);
            pushed.push((r.clone(), p));
            entries.push((r.clone(), (ls, p)));
        }
        Self { pushed, map: SpanMap::new(entries) }
    }

    pub(crate) fn is_empty(&self) -> bool { self.pushed.is_empty() }
    pub(crate) fn given_at(&self, at: usize, fallback: f32) -> f32 { self.map.get(at).map_or(fallback, |v| v.1) }

    /// Visits maximal non-empty subranges of `range` outside `zero_spacing` and split at override
    /// boundaries, yielding `(subrange, Option<(override_ls, pushed_ls)>)`.
    pub(crate) fn visit_run_subranges(&self, range: Range<usize>, zero_spacing: &[Range<usize>], mut f: impl FnMut(Range<usize>, Option<(f32, f32)>)) {
        if range.is_empty() { return; }
        if zero_spacing.is_empty() && self.map.is_empty() { f(range, None); return; }
        let mut pos = range.start;
        let mut zi = zero_spacing.partition_point(|z| z.end <= pos);
        while pos < range.end {
            while zi < zero_spacing.len() && zero_spacing[zi].end <= pos { zi += 1; }
            let Some(z) = zero_spacing.get(zi) else { self.map.for_each_in(pos..range.end, &mut f); break; };
            if z.start <= pos { pos = z.end.min(range.end); continue; }
            self.map.for_each_in(pos..z.start.min(range.end), &mut f);
            pos = z.end.min(range.end);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn walk_spaced_runs(&self, layout: &parley::Layout<crate::Ink>, zero_spacing: &[Range<usize>], style_tracking: f32, scale: f32, given: &impl Fn(usize) -> f32, run_trak: &mut impl FnMut(&parley::FontData, f32) -> f32, mut on_sub: impl FnMut(Range<usize>, f32, f32) -> bool) {
        for line in layout.lines() {
            for run in line.runs() {
                let run_size = run.font_size() / scale;
                let default_tracking = if run_size <= 0.0 { 0.0 } else { style_tracking };
                let (mut rt, mut stop) = (None, false);
                self.visit_run_subranges(run.text_range(), zero_spacing, |sub, entry| {
                    if stop { return; }
                    let trak = *rt.get_or_insert_with(|| run_trak(run.font(), run_size));
                    let (needed, actual) = match entry {
                        Some((ov, pushed)) => (ov + trak, pushed),
                        None => (default_tracking + trak, given(sub.start)),
                    };
                    stop = on_sub(sub, needed, actual);
                });
                if stop { return; }
            }
        }
    }

    /// Checks each shaped run's non-control subranges against `given` and returns coalesced
    /// `(range, exact_letter_spacing)` overrides when any resolved font `trak` or override
    /// differs from the first pass (empty when no retry is needed).
    pub(crate) fn exact_spacings(&self, layout: &parley::Layout<crate::Ink>, zero_spacing: &[Range<usize>], style_tracking: f32, scale: f32, given: impl Fn(usize) -> f32, mut run_trak: impl FnMut(&parley::FontData, f32) -> f32) -> Vec<(Range<usize>, f32)> {
        let mut mismatch = false;
        self.walk_spaced_runs(layout, zero_spacing, style_tracking, scale, &given, &mut run_trak, |_, needed, actual| {
            mismatch = (needed - actual).abs() > 1e-4;
            mismatch
        });
        if !mismatch { return Vec::new(); }
        let mut exact: Vec<(Range<usize>, f32)> = Vec::new();
        self.walk_spaced_runs(layout, zero_spacing, style_tracking, scale, &given, &mut run_trak, |sub, needed, _| {
            match exact.last_mut() {
                Some((last, v)) if last.end == sub.start && *v == needed => last.end = sub.end,
                _ => exact.push((sub, needed)),
            }
            false
        });
        exact
    }
}

/// Resolves `style.variations`, `style.optical_size`, and hidden-axis `axes` without allocating
/// on the common plain-style path (`style.variations.is_empty() && axes.is_empty()`).
pub(super) fn resolve_variations(
    style: TextStyle,
    size: f32,
    axes: &[parley::FontVariation],
) -> (Option<parley::FontVariation>, Vec<parley::FontVariation>) {
    let opsz = parley::setting::Tag::new(b"opsz");
    if style.variations.is_empty() && axes.is_empty() {
        let value = match style.optical_size {
            rune_core::tok::OpticalSize::Auto => Some(size),
            rune_core::tok::OpticalSize::Fixed(v) => Some(v),
            _ => None,
        };
        return (value.filter(|v| v.is_finite() && *v > 0.0).map(|v| parley::FontVariation::new(opsz, v)), Vec::new());
    }
    let mut settings: Vec<_> = parley::FontVariation::parse_css_list(style.variations).flatten().collect();
    let value = match style.optical_size {
        rune_core::tok::OpticalSize::Auto if !settings.iter().any(|v| v.tag == opsz) => Some(size),
        rune_core::tok::OpticalSize::Fixed(value) => { settings.retain(|v| v.tag != opsz); Some(value) }
        _ => None,
    };
    if let Some(value) = value.filter(|v| v.is_finite() && *v > 0.0) {
        settings.push(parley::FontVariation::new(opsz, value));
    }
    let base_len = settings.len();
    for &a in axes {
        if !settings[..base_len].iter().any(|v| v.tag == a.tag) {
            settings.push(a);
        }
    }
    (None, settings)
}
