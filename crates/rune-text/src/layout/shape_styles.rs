//! Per-span family/feature stack resolution and per-script fallback stack composition for
//! [`TextSystem::layout_input`](super::shape).

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use parley::{FontFamilyName, FontFeature};
use rune_core::tok::{Family, TextStyle};

use crate::fonts::fallback::Route;
use crate::layout::span::merge_parley_features;
use crate::layout::span_map::SpanMap;
use crate::{
    PillChip, PillMetrics, Span, SpanBoxRun, SpanFamily, SpanStyle, TextSystem,
    family_list, named_list, named_list_uses_system_mono,
};

mod letter_spacing;
mod line_height;
mod variations;

pub(crate) use letter_spacing::SpanLetterSpacings;
pub(crate) use line_height::{push_default_line_height, push_span_line_height_modes, resized_span_ranges};
pub(super) use variations::resolve_variations;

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

/// Maximum element capacity retained per scratch buffer between shaping calls so a one-off huge
/// paste never pins megabytes of scratch capacity ahead of `trim_unused()` / `rest()`.
const SCRATCH_CAP_LIMIT: usize = 256;

#[inline]
fn clear_vec<T>(v: &mut Vec<T>) {
    v.clear();
    if v.capacity() > SCRATCH_CAP_LIMIT {
        v.shrink_to(SCRATCH_CAP_LIMIT);
    }
}

/// Pre-measured pill range and horizontal padding/baseline metrics in device px.
pub(super) struct ShapedPill {
    pub(super) idx: usize,
    pub(super) range: Range<usize>,
    pub(super) lead: f32,
    pub(super) trail: f32,
    pub(super) stands: Option<(f32, f32)>,
    pub(super) bare_icon: bool,
}

/// Reusable scratch buffers for [`TextSystem::layout_input_mode`], kept behind `Option<Box<_>>`
/// on [`FamilyStackCache`] so `TextSystem` stays compact and `trim_unused()` / `rest()` drop all
/// idle scratch capacity back to 0 B.
#[derive(Default)]
pub(super) struct ShapeScratch {
    pub(super) pills: Vec<ShapedPill>,
    pub(super) padded_boxes: Vec<(usize, Range<usize>, u32, u32)>,
    pub(super) no_wrap: Vec<(usize, usize)>,
    pub(super) zero_spacing: Vec<Range<usize>>,
    pub(super) routes: Vec<(Range<usize>, Route)>,
    pub(super) named_excluded: Vec<Range<usize>>,
    pub(super) span_spacing: Vec<Option<(f32, f32)>>,
    pub(super) placed_boxes: Vec<(usize, usize, f32, f32, parley::VerticalAlign, Option<f32>)>,
    pub(super) span_axes: Vec<Option<Rc<[parley::FontVariation]>>>,
    pub(super) resolved_styles: ResolvedSpanStyles,
    pub(super) stacks: [Vec<FontFamilyName<'static>>; 6],
    pub(super) routed: Vec<(Range<usize>, usize)>,
    pub(super) mono_ranges: Vec<Range<usize>>,
    pub(super) cuts: Vec<usize>,
}

impl ShapeScratch {
    pub(super) fn clear_for_reuse(&mut self) {
        clear_vec(&mut self.pills);
        clear_vec(&mut self.padded_boxes);
        clear_vec(&mut self.no_wrap);
        clear_vec(&mut self.zero_spacing);
        clear_vec(&mut self.routes);
        clear_vec(&mut self.named_excluded);
        clear_vec(&mut self.span_spacing);
        clear_vec(&mut self.placed_boxes);
        clear_vec(&mut self.span_axes);
        self.resolved_styles.clear();
        for stack in &mut self.stacks { clear_vec(stack); }
        clear_vec(&mut self.routed);
        clear_vec(&mut self.mono_ranges);
        clear_vec(&mut self.cuts);
    }

    pub(super) fn populate_inline_extras(
        &mut self,
        text: &str,
        pills: &[PillChip],
        span_boxes: &[SpanBoxRun],
        no_wrap_ranges: &[(u32, u32)],
        style_size: f32,
        scale: f32,
    ) {
        self.pills.clear();
        if !pills.is_empty() {
            let pm = PillMetrics::new(style_size);
            for (idx, p) in pills.iter().enumerate() {
                let range = (p.start as usize).min(text.len())..(p.end as usize).min(text.len());
                if range.is_empty() || !text.is_char_boundary(range.start) || !text.is_char_boundary(range.end) || text.as_bytes()[range.clone()].contains(&b'\n') {
                    continue;
                }
                let replace = p.bare.as_ref().and_then(|b| b.replace);
                let bare_icon = p.bare.is_some() && replace.is_none();
                let (lead, trail, stands) = match (&p.bare, replace) {
                    (_, Some(r)) => {
                        let w = if r.width.is_finite() { (r.width * scale).clamp(0.0, 1e7) } else { 0.0 };
                        let asc = if r.ascent.is_finite() { r.ascent.max(0.0) } else { 0.0 };
                        let desc = if r.descent.is_finite() { r.descent.max(0.0) } else { 0.0 };
                        let rise = if r.rise.is_finite() { r.rise } else { 0.0 };
                        (w, 0.0, Some((((asc + desc) * scale).clamp(0.0, 1e7), ((asc + rise) * scale).clamp(-1e7, 1e7))))
                    }
                    (Some(b), None) => (((b.size + b.gap) * scale).round().max(0.0), 0.0, None),
                    (None, None) => {
                        let m = pm.for_chip(p);
                        ((m.lead(p.has_lead_visual()) * scale).round().max(0.0), (m.trail() * scale).round().max(0.0), None)
                    }
                };
                self.pills.push(ShapedPill { idx, range, lead, trail, stands, bare_icon });
            }
        }
        self.padded_boxes.clear();
        for (i, sb) in span_boxes.iter().enumerate() {
            let (lead, trail) = ((sb.style.pad_left() * scale).round() as u32, (sb.style.pad_right() * scale).round() as u32);
            if lead == 0 && trail == 0 { continue; }
            let r = (sb.start as usize).min(text.len())..(sb.end as usize).min(text.len());
            if !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end) {
                self.padded_boxes.push((i, r, lead, trail));
            }
        }
        self.no_wrap.clear();
        for &(s, e) in no_wrap_ranges {
            let (start, end) = ((s as usize).min(text.len()), (e as usize).min(text.len()));
            if start < end && text.is_char_boundary(start) && text.is_char_boundary(end) {
                self.no_wrap.push((start, end));
            }
        }
        if self.no_wrap.len() > 1 {
            self.no_wrap.sort_unstable();
            // Merge overlapping ranges, keeping touching adjacent ranges separate so a soft break
            // right at their shared boundary remains allowed.
            self.no_wrap.dedup_by(|next, prev| if next.0 < prev.1 { prev.1 = prev.1.max(next.1); true } else { false });
        }
    }

    #[cfg(test)]
    fn total_capacity(&self) -> usize {
        self.pills.capacity() + self.padded_boxes.capacity() + self.no_wrap.capacity()
            + self.zero_spacing.capacity() + self.routes.capacity() + self.named_excluded.capacity()
            + self.span_spacing.capacity() + self.placed_boxes.capacity() + self.span_axes.capacity()
            + self.resolved_styles.total_capacity()
            + self.stacks.iter().map(Vec::capacity).sum::<usize>()
            + self.routed.capacity() + self.mono_ranges.capacity() + self.cuts.capacity()
    }
}

/// Cached resolved `with_symbols` family stacks for `Family::Sans`, `Family::Mono`, and
/// `Family::SystemMono`, keyed by exact input equality plus monotonic alias/epoch counters,
/// alongside the reusable per-shape scratch box.
/// Cleared in `TextSystem::trim_caches` and `release_hidden` so idle rest holds zero extra bytes.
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
    shape_scratch: Option<Box<ShapeScratch>>,
    #[cfg(test)]
    pub(crate) builds: usize,
    #[cfg(test)]
    pub(crate) scratch_reuses: usize,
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
        self.shape_scratch = None;
    }

    pub(super) fn take_scratch(&mut self) -> Box<ShapeScratch> {
        match self.shape_scratch.take() {
            Some(scratch) => {
                #[cfg(test)]
                {
                    self.scratch_reuses += 1;
                }
                scratch
            }
            None => Box::default(),
        }
    }

    pub(super) fn put_scratch(&mut self, mut scratch: Box<ShapeScratch>) {
        scratch.clear_for_reuse();
        self.shape_scratch = Some(scratch);
    }

    #[cfg(test)]
    pub(crate) fn has_shape_scratch(&self) -> bool {
        self.shape_scratch.is_some()
    }

    #[cfg(test)]
    pub(crate) fn shape_scratch_ptr(&self) -> Option<usize> {
        self.shape_scratch.as_deref().map(|s| std::ptr::from_ref(s).addr())
    }

    #[cfg(test)]
    pub(crate) fn shape_scratch_total_capacity(&self) -> usize {
        self.shape_scratch.as_deref().map_or(0, ShapeScratch::total_capacity)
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

impl ResolvedSpanStyles {
    pub(crate) fn clear(&mut self) {
        clear_vec(&mut self.families);
        clear_vec(&mut self.features);
        clear_vec(&mut self.baselines);
        clear_vec(&mut self.letter_spacings);
        clear_vec(&mut self.scripts);
        clear_vec(&mut self.math_script);
    }

    #[cfg(test)]
    fn total_capacity(&self) -> usize {
        self.families.capacity()
            + self.features.capacity()
            + self.baselines.capacity()
            + self.letter_spacings.capacity()
            + self.scripts.capacity()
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
            resolved.math_script.extend(
                self.family_aliases
                    .resolve_family_names(&mut self.font_cx.collection, parsed)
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
            mono_ranges.sort_unstable_by_key(|r| r.start);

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
