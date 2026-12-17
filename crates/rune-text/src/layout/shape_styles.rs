//! Per-span family/feature stack resolution and per-script fallback stack composition for
//! [`TextSystem::layout_input`](super::shape).

use std::borrow::Cow;
use std::ops::Range;
use std::rc::Rc;

use crate::fonts::css::FontFamilyName;
use crate::fonts::collection::{FamilyId, FontCollection};
use rune_core::HashMap as FxHashMap;
use rune_core::tok::Family;

use crate::fonts::fallback::Route;
use crate::{PillChip, PillMetrics, SpanBoxRun, TextSystem, family_list, named_list};

mod letter_spacing;
mod spans;
mod variations;

pub(crate) use letter_spacing::SpanLetterSpacings;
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
    spans
        .iter()
        .filter(|s| s.start < s.end && s.size.is_some())
        .map(|s| (s.start as usize).min(text.len())..(s.end as usize).min(text.len()))
        .filter(|r| !r.is_empty() && text.is_char_boundary(r.start) && text.is_char_boundary(r.end))
        .collect()
}
pub(crate) use spans::ResolvedSpanStyles;
pub(super) use variations::resolve_variations;

/// The family every stack ends in: in a browser, the face the page draws (`platform_face`).
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
const PLATFORM_FAMILY: &[&str] = crate::fonts::platform_face::FAMILY;
#[cfg(not(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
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
pub(super) const DIRTY_INLINE_EXTRAS: u32 = 1 << 0;
pub(super) const DIRTY_ZERO_SPACING: u32 = 1 << 1;
pub(super) const DIRTY_ROUTES: u32 = 1 << 2;
pub(super) const DIRTY_SPAN_SPACING: u32 = 1 << 3;
pub(super) const DIRTY_PLACED_BOXES: u32 = 1 << 4;
pub(super) const DIRTY_SPAN_AXES: u32 = 1 << 5;
pub(super) const DIRTY_RESOLVED: u32 = 1 << 6;
pub(super) const DIRTY_STACKS: u32 = 1 << 7;
pub(super) const DIRTY_LANG_OVERRIDES: u32 = 1 << 8;

#[derive(Default)]
pub(super) struct ShapeScratch {
    pub(super) dirty: u32,
    pub(super) pills: Vec<ShapedPill>,
    pub(super) padded_boxes: Vec<(usize, Range<usize>, u32, u32)>,
    pub(super) no_wrap: Vec<(usize, usize)>,
    pub(super) zero_spacing: Vec<Range<usize>>,
    pub(super) routes: Vec<(Range<usize>, Route)>,
    pub(super) named_excluded: Vec<Range<usize>>,
    pub(super) span_spacing: Vec<Option<(f32, f32)>>,
    pub(super) placed_boxes: Vec<crate::engine::InlineBox>,
    pub(super) span_axes: Vec<Option<Rc<[crate::engine::Variation]>>>,
    pub(super) resolved_styles: ResolvedSpanStyles,
    pub(super) stacks: [Vec<FontFamilyName<'static>>; 6],
    pub(super) routed: Vec<(Range<usize>, usize)>,
    pub(super) mono_ranges: Vec<Range<usize>>,
    pub(super) cuts: Vec<usize>,
    pub(super) lang_overrides: Vec<(Range<usize>, Option<crate::fonts::locale::Language>)>,
}

impl ShapeScratch {
    #[inline]
    pub(super) fn clear_for_reuse(&mut self) {
        let d = self.dirty;
        if d == 0 {
            return;
        }
        self.dirty = 0;
        if (d & DIRTY_INLINE_EXTRAS) != 0 {
            clear_vec(&mut self.pills);
            clear_vec(&mut self.padded_boxes);
            clear_vec(&mut self.no_wrap);
        }
        if (d & DIRTY_ZERO_SPACING) != 0 {
            clear_vec(&mut self.zero_spacing);
        }
        if (d & DIRTY_ROUTES) != 0 {
            clear_vec(&mut self.routes);
            clear_vec(&mut self.named_excluded);
        }
        if (d & DIRTY_SPAN_SPACING) != 0 {
            clear_vec(&mut self.span_spacing);
        }
        if (d & DIRTY_PLACED_BOXES) != 0 {
            clear_vec(&mut self.placed_boxes);
        }
        if (d & DIRTY_SPAN_AXES) != 0 {
            clear_vec(&mut self.span_axes);
        }
        if (d & DIRTY_RESOLVED) != 0 {
            self.resolved_styles.clear();
            clear_vec(&mut self.mono_ranges);
            clear_vec(&mut self.cuts);
        }
        if (d & DIRTY_STACKS) != 0 {
            for stack in &mut self.stacks {
                clear_vec(stack);
            }
            clear_vec(&mut self.routed);
        }
        if (d & DIRTY_LANG_OVERRIDES) != 0 {
            clear_vec(&mut self.lang_overrides);
        }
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
        if pills.is_empty() && span_boxes.is_empty() && no_wrap_ranges.is_empty() {
            return;
        }
        self.dirty |= DIRTY_INLINE_EXTRAS;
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
            rune_core::sort::small_sort_unstable_by(&mut self.no_wrap, |a, b| a < b);
            // Merge overlapping ranges, keeping touching adjacent ranges separate so a soft break
            // right at their shared boundary remains allowed.
            self.no_wrap.dedup_by(|next, prev| if next.0 < prev.1 { prev.1 = prev.1.max(next.1); true } else { false });
        }
    }

    fn heap_bytes(&self) -> usize {
        fn vec_bytes<T>(v: &Vec<T>) -> usize {
            v.capacity().saturating_mul(std::mem::size_of::<T>())
        }
        let stacks_bytes: usize = self
            .stacks
            .iter()
            .map(|s| {
                vec_bytes(s)
                    .saturating_add(s.iter().map(family_name_heap_bytes).sum::<usize>())
            })
            .sum();
        let r = &self.resolved_styles;
        let resolved_bytes = vec_bytes(&r.families)
            .saturating_add(
                r.families
                    .iter()
                    .map(|(_, v)| {
                        vec_bytes(v)
                            .saturating_add(v.iter().map(family_name_heap_bytes).sum::<usize>())
                    })
                    .sum::<usize>(),
            )
            .saturating_add(vec_bytes(&r.features))
            .saturating_add(r.features.iter().map(|(_, v)| vec_bytes(v)).sum::<usize>())
            .saturating_add(vec_bytes(&r.baselines))
            .saturating_add(vec_bytes(&r.letter_spacings))
            .saturating_add(vec_bytes(&r.scripts))
            .saturating_add(
                r.scripts
                    .iter()
                    .map(|(_, v)| {
                        vec_bytes(v)
                            .saturating_add(v.iter().map(family_name_heap_bytes).sum::<usize>())
                    })
                    .sum::<usize>(),
            )
            .saturating_add(vec_bytes(&r.math_script))
            .saturating_add(r.math_script.iter().map(family_name_heap_bytes).sum::<usize>());
        std::mem::size_of::<Self>()
            .saturating_add(vec_bytes(&self.pills))
            .saturating_add(vec_bytes(&self.padded_boxes))
            .saturating_add(vec_bytes(&self.no_wrap))
            .saturating_add(vec_bytes(&self.zero_spacing))
            .saturating_add(vec_bytes(&self.routes))
            .saturating_add(vec_bytes(&self.named_excluded))
            .saturating_add(vec_bytes(&self.span_spacing))
            .saturating_add(vec_bytes(&self.placed_boxes))
            .saturating_add(vec_bytes(&self.span_axes))
            .saturating_add(resolved_bytes)
            .saturating_add(stacks_bytes)
            .saturating_add(vec_bytes(&self.routed))
            .saturating_add(vec_bytes(&self.mono_ranges))
            .saturating_add(vec_bytes(&self.cuts))
            .saturating_add(vec_bytes(&self.lang_overrides))
    }

    #[cfg(test)]
    fn total_capacity(&self) -> usize {
        self.pills.capacity() + self.padded_boxes.capacity() + self.no_wrap.capacity()
            + self.zero_spacing.capacity() + self.routes.capacity() + self.named_excluded.capacity()
            + self.span_spacing.capacity() + self.placed_boxes.capacity() + self.span_axes.capacity()
            + self.resolved_styles.total_capacity()
            + self.stacks.iter().map(Vec::capacity).sum::<usize>()
            + self.routed.capacity() + self.mono_ranges.capacity() + self.cuts.capacity()
            + self.lang_overrides.capacity()
    }
}

#[inline]
fn family_name_heap_bytes(f: &FontFamilyName<'static>) -> usize {
    match f {
        FontFamilyName::Named(Cow::Owned(s)) => s.capacity(),
        _ => 0,
    }
}

const MAX_NAMED_STACKS: usize = 32;

pub(super) fn family_slice_bytes(slice: Option<&[FontFamilyName<'static>]>) -> usize {
    let Some(slice) = slice else {
        return 0;
    };
    let rc_hdr = 2 * std::mem::size_of::<usize>();
    let elem_bytes = slice
        .len()
        .saturating_mul(std::mem::size_of::<FontFamilyName<'static>>());
    let owned: usize = slice.iter().map(family_name_heap_bytes).sum();
    rc_hdr.saturating_add(elem_bytes).saturating_add(owned)
}

#[inline]
fn id_slice_bytes(slice: Option<&[FamilyId]>) -> usize {
    slice.map_or(0, |s| (2 * std::mem::size_of::<usize>()).saturating_add(std::mem::size_of_val(s)))
}

fn named_map_bytes<V>(map: &FxHashMap<Box<str>, V>, value_bytes: impl Fn(&V) -> usize) -> usize {
    let table = crate::layout::cache::hashbrown_map_bytes(map.capacity(), std::mem::size_of::<(Box<str>, V)>());
    let entries: usize = map.iter().map(|(k, v)| k.len().saturating_add(value_bytes(v))).sum();
    table.saturating_add(entries)
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) struct PlainAsciiPlanKey {
    pub(super) shaped_epoch: u64,
    pub(super) shared_epoch: u64,
    pub(super) collection_families: usize,
    pub(super) font_files_len: usize,
    pub(super) family_features_hash: u64,
    pub(super) family: Family,
    pub(super) weight_bits: u32,
    pub(super) italic: bool,
    pub(super) style_features: &'static str,
    pub(super) elem_features_hash: u64,
}

pub(super) struct PlainAsciiReadyPlan {
    pub(super) hint: Option<crate::engine::shaper::AsciiFontHint>,
    pub(super) sans: Rc<[FontFamilyName<'static>]>,
    pub(super) resolved_families: crate::engine::FamilyStack,
    pub(super) resolved_features: Box<[crate::engine::Feature]>,
    pub(super) predicted_family_feats: Option<Rc<[([u8; 4], u16)]>>,
    pub(super) base_axes: Rc<[crate::engine::Variation]>,
}

#[derive(Clone)]
pub(super) enum PlainAsciiPlan { Ineligible, Ready(Rc<PlainAsciiReadyPlan>) }

#[derive(Clone)]
pub(super) struct PlainAsciiPlanEntry {
    pub(super) elem_features: Option<Rc<[([u8; 4], u16)]>>,
    pub(super) plan: PlainAsciiPlan,
}

/// 1-slot front cache + bounded 32-entry map of resolved plain-ASCII face plans, owned by
/// [`FamilyStackCache`] so heap accounting, `CACHES_GAUGE`, invalidation, and idle teardown stay
/// unified.
#[derive(Default)]
pub(super) struct PlainAsciiPlanCache {
    pub(super) last: Option<(PlainAsciiPlanKey, PlainAsciiPlanEntry)>,
    pub(super) map: FxHashMap<PlainAsciiPlanKey, PlainAsciiPlanEntry>,
    #[cfg(test)] pub(crate) builds: usize,
    #[cfg(test)] pub(crate) hits: usize,
}

/// Cached active non-emoji `FamilyId` slices for `Family::Sans`, `Family::Mono`,
/// `Family::SystemMono`, and bounded `Family::Named` lists (`MAX_NAMED_STACKS`).
///
/// Kept separate from [`FamilyStackCache`]'s shaping-only `PlainAsciiPlanCache` and `ShapeScratch`
/// so `fonts::system_fonts::coverage` only handles `FamilyId` slices and font state can own the
/// slots independently without pulling in shaping structures.
#[derive(Default)]
pub(crate) struct ActiveFamilyIdCache {
    sans_ids: Option<Rc<[FamilyId]>>,
    mono_ids: Option<Rc<[FamilyId]>>,
    system_mono_ids: Option<Rc<[FamilyId]>>,
    named_ids: FxHashMap<Box<str>, Rc<[FamilyId]>>,
}

impl ActiveFamilyIdCache {
    pub(crate) fn heap_bytes(&self) -> usize {
        id_slice_bytes(self.sans_ids.as_deref())
            .saturating_add(id_slice_bytes(self.mono_ids.as_deref()))
            .saturating_add(id_slice_bytes(self.system_mono_ids.as_deref()))
            .saturating_add(named_map_bytes(&self.named_ids, |v| id_slice_bytes(Some(v))))
    }

    /// Drops cached slices and releases the named map's backing allocation (for idle teardown).
    pub(crate) fn clear(&mut self) {
        self.sans_ids = None;
        self.mono_ids = None;
        self.system_mono_ids = None;
        self.named_ids = FxHashMap::default();
    }

    /// Drops cached slices while keeping the named map's backing capacity for active reuse.
    pub(crate) fn clear_for_reuse(&mut self) {
        self.sans_ids = None;
        self.mono_ids = None;
        self.system_mono_ids = None;
        self.named_ids.clear();
    }

    #[inline] pub(crate) fn sans_ids(&self) -> Option<Rc<[FamilyId]>> { self.sans_ids.as_ref().map(Rc::clone) }
    #[inline] pub(crate) fn set_sans_ids(&mut self, ids: Rc<[FamilyId]>) { self.sans_ids = Some(ids); }
    #[inline] pub(crate) fn mono_ids(&self) -> Option<Rc<[FamilyId]>> { self.mono_ids.as_ref().map(Rc::clone) }
    #[inline] pub(crate) fn set_mono_ids(&mut self, ids: Rc<[FamilyId]>) { self.mono_ids = Some(ids); }
    #[inline] pub(crate) fn system_mono_ids(&self) -> Option<Rc<[FamilyId]>> { self.system_mono_ids.as_ref().map(Rc::clone) }
    #[inline] pub(crate) fn set_system_mono_ids(&mut self, ids: Rc<[FamilyId]>) { self.system_mono_ids = Some(ids); }
    #[inline] pub(crate) fn named_ids(&self, list: &str) -> Option<Rc<[FamilyId]>> { self.named_ids.get(list).map(Rc::clone) }
    #[inline]
    pub(crate) fn set_named_ids(&mut self, list: &str, ids: Rc<[FamilyId]>) {
        if self.named_ids.len() >= MAX_NAMED_STACKS { self.named_ids.clear(); }
        self.named_ids.insert(Box::from(list), ids);
    }
    #[cfg(test)] #[inline] pub(crate) fn named_ids_len(&self) -> usize { self.named_ids.len() }
}

/// Cached resolved `with_symbols` family stacks and [`ActiveFamilyIdCache`] slots for
/// `Family::Sans`, `Family::Mono`, `Family::SystemMono`, and bounded `Family::Named` lists, keyed
/// by exact input equality plus monotonic alias/epoch/font counters, alongside the reusable shape
/// scratch. Cleared in `TextSystem::trim_caches` and `release_hidden` so idle rest holds zero
/// extra bytes.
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
    pub(super) shared_epoch: u64,
    font_files_len: usize,
    pub(super) collection_families: usize,
    full_faces_count: usize,
    emoji_key: Option<&'static str>,
    lazy_pua_key: (usize, u64),
    sans: Option<Rc<[FontFamilyName<'static>]>>,
    mono: Option<Rc<[FontFamilyName<'static>]>>,
    system_mono: Option<Rc<[FontFamilyName<'static>]>>,
    named: FxHashMap<Box<str>, Rc<[FontFamilyName<'static>]>>,
    ids: ActiveFamilyIdCache,
    pub(super) plain_ascii_plan: PlainAsciiPlanCache,
    shape_scratch: Option<Box<ShapeScratch>>,
    lease: crate::layout::cache::CacheLease,
    #[cfg(test)]
    pub(crate) builds: usize,
    #[cfg(test)]
    pub(crate) scratch_reuses: usize,
}

impl FamilyStackCache {
    pub(crate) fn heap_bytes(&self) -> usize {
        let sys_mono_bytes = self
            .system_mono_key
            .capacity()
            .saturating_mul(std::mem::size_of::<String>())
            .saturating_add(
                self.system_mono_key
                    .iter()
                    .map(String::capacity)
                    .sum::<usize>(),
            );
        let static_keys = self
            .symbol_key
            .capacity()
            .saturating_add(self.math_key.capacity())
            .saturating_add(self.mono_scripts_key.capacity())
            .saturating_mul(std::mem::size_of::<&'static str>());
        self.sans_key
            .capacity()
            .saturating_add(self.mono_key.capacity())
            .saturating_add(sys_mono_bytes)
            .saturating_add(static_keys)
            .saturating_add(family_slice_bytes(self.sans.as_deref()))
            .saturating_add(family_slice_bytes(self.mono.as_deref()))
            .saturating_add(family_slice_bytes(self.system_mono.as_deref()))
            .saturating_add(named_map_bytes(&self.named, |v| family_slice_bytes(Some(v))))
            .saturating_add(self.ids.heap_bytes())
            .saturating_add(self.plain_ascii_plan_bytes())
            .saturating_add(self.shape_scratch.as_deref().map_or(0, ShapeScratch::heap_bytes))
    }

    #[inline]
    pub(super) fn has_counted_stack(&self, ptr: usize) -> bool {
        self.sans.as_ref().is_some_and(|rc| Rc::as_ptr(rc).cast::<()>().addr() == ptr)
            || self.mono.as_ref().is_some_and(|rc| Rc::as_ptr(rc).cast::<()>().addr() == ptr)
            || self.system_mono.as_ref().is_some_and(|rc| Rc::as_ptr(rc).cast::<()>().addr() == ptr)
            || self.named.values().any(|rc| Rc::as_ptr(rc).cast::<()>().addr() == ptr)
    }

    pub(super) fn plain_ascii_plan_bytes(&self) -> usize {
        self.plain_ascii_plan.heap_bytes_with(|ptr| self.has_counted_stack(ptr))
    }

    #[inline]
    pub(super) fn sync_gauge(&mut self) {
        if procwatch::gauges_enabled() {
            self.lease.set(self.heap_bytes());
        }
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn gauge_bytes(&self) -> usize {
        self.lease.bytes()
    }

    pub(crate) fn clear(&mut self) {
        self.valid = false;
        self.sans_key = String::new();
        self.mono_key = String::new();
        self.system_mono_key = Vec::new();
        self.symbol_key = Vec::new();
        self.math_key = Vec::new();
        self.mono_scripts_key = Vec::new();
        self.font_files_len = 0;
        self.collection_families = 0;
        self.full_faces_count = 0;
        self.emoji_key = None;
        self.lazy_pua_key = (0, 0);
        self.sans = None;
        self.mono = None;
        self.system_mono = None;
        self.named = FxHashMap::default();
        self.ids.clear();
        self.plain_ascii_plan.clear();
        self.shape_scratch = None;
        self.sync_gauge();
    }

    #[cfg(test)] #[inline] pub(crate) fn named_len(&self) -> usize { self.named.len() }
    #[cfg(test)] #[inline] pub(crate) fn named_ids_len(&self) -> usize { self.ids.named_ids_len() }

    pub(super) fn take_scratch(&mut self) -> Box<ShapeScratch> {
        #[cfg(test)]
        if self.shape_scratch.is_some() {
            self.scratch_reuses += 1;
        }
        let scratch = self.shape_scratch.take().unwrap_or_default();
        self.sync_gauge();
        scratch
    }

    pub(super) fn put_scratch(&mut self, mut scratch: Box<ShapeScratch>) {
        scratch.clear_for_reuse();
        self.shape_scratch = Some(scratch);
        self.sync_gauge();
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
        shared_epoch: u64,
        font_files_len: usize,
        collection_families: usize,
        full_faces_count: usize,
        emoji: Option<&'static str>,
        lazy_pua_key: (usize, u64),
    ) {
        if self.valid
            && self.alias_len == alias_len
            && self.shaped_epoch == shaped_epoch
            && self.shared_epoch == shared_epoch
            && self.font_files_len == font_files_len
            && self.collection_families == collection_families
            && self.full_faces_count == full_faces_count
            && self.emoji_key == emoji
            && self.lazy_pua_key == lazy_pua_key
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
        self.shared_epoch = shared_epoch;
        self.font_files_len = font_files_len;
        self.collection_families = collection_families;
        self.full_faces_count = full_faces_count;
        self.emoji_key = emoji;
        self.lazy_pua_key = lazy_pua_key;
        self.sans = None;
        self.mono = None;
        self.system_mono = None;
        self.named.clear();
        self.ids.clear_for_reuse();
        self.plain_ascii_plan.clear();
        self.sync_gauge();
    }
}

#[allow(clippy::too_many_arguments)]
fn build_with_symbols(
    aliases: &crate::fonts::aliases::FamilyAliases,
    collection: &FontCollection,
    primary: &str,
    system: &[String],
    sans: &str,
    extra: &[&'static str],
    lazy_pua: &[String],
    symbols: &[&'static str],
    math: &[&'static str],
    on_demand: &[String],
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
        resolved.len()
            + extra.len()
            + lazy_pua.len()
            + symbols.len()
            + math.len()
            + on_demand.len()
            + PLATFORM_FAMILY.len(),
    );
    out.extend(resolved.into_iter().map(into_owned_family));
    out.extend(
        extra
            .iter()
            .map(|&name| FontFamilyName::Named(Cow::Borrowed(name)))
            .chain(
                lazy_pua
                    .iter()
                    .map(|name| FontFamilyName::Named(Cow::Owned(name.clone()))),
            )
            .chain(
                symbols
                    .iter()
                    .chain(math)
                    .map(|&name| FontFamilyName::Named(Cow::Borrowed(name))),
            )
            .chain(
                on_demand
                    .iter()
                    .map(|name| FontFamilyName::Named(Cow::Owned(name.clone()))),
            )
            .chain(PLATFORM_FAMILY.iter().map(|&name| FontFamilyName::Named(Cow::Borrowed(name)))),
    );
    (out, had_alias)
}

impl TextSystem {
    pub(crate) fn sync_family_stacks(&mut self) {
        let collection_families = self.fonts.family_count();
        let full_faces_count = if self.isolated {
            self.faces_taken
        } else {
            crate::fonts::full_faces::count()
        };
        let math = self.math.as_deref().unwrap_or(&[]);
        let system = self.system_mono.as_deref().unwrap_or_default();
        let mono_scripts = self.mono_scripts.as_deref().unwrap_or(&[]);
        let lazy_pua_key = (
            self.faces_taken,
            if self.isolated {
                self.local_lazy_pua
                    .as_deref()
                    .map_or(0, |s| s.families().len() as u64)
            } else {
                crate::fonts::lazy_pua::materialized_epoch()
            },
        );
        let shared_epoch = self.shared_fonts.as_deref().map_or(0, |s| s.mutation_epoch());
        if self.family_stacks.shared_epoch != shared_epoch {
            self.primary_traks.clear();
            self.primary_axes.clear();
            self.primary_family_features.clear();
        }
        self.family_stacks.sync(
            self.sans.as_str(),
            self.mono.as_str(),
            system,
            &self.symbol_families,
            math,
            mono_scripts,
            self.family_aliases.len(),
            self.shaped_epoch,
            shared_epoch,
            self.font_files.len(),
            collection_families,
            full_faces_count,
            self.emoji,
            lazy_pua_key,
        );
    }

    /// Synchronises font inputs and returns the cached [`ActiveFamilyIdCache`] without exposing
    /// [`FamilyStackCache`]'s shaping-only `PlainAsciiPlanCache` or `ShapeScratch`.
    #[inline]
    pub(crate) fn synced_active_family_ids(&mut self) -> &ActiveFamilyIdCache {
        self.sync_family_stacks();
        &self.family_stacks.ids
    }

    /// Mutates the [`ActiveFamilyIdCache`] inside `f` and refreshes `CACHES_GAUGE` afterwards so
    /// the lease stays aligned with [`FamilyStackCache::heap_bytes`].
    #[inline]
    pub(crate) fn with_active_family_ids_mut<R>(&mut self, f: impl FnOnce(&mut ActiveFamilyIdCache) -> R) -> R {
        let out = f(&mut self.family_stacks.ids);
        self.family_stacks.sync_gauge();
        out
    }

    /// Returns the resolved base family stack for `family` and, when `has_mono_span` is true,
    /// the resolved `Family::Mono` stack, reusing cached `Rc<[FontFamilyName<'static>]>` slices
    /// across cold shape misses while font inputs remain unchanged.
    pub(super) fn resolve_base_family_stacks(
        &mut self,
        family: Family,
        has_mono_span: bool,
    ) -> (FamilyStack, Option<FamilyStack>) {
        self.sync_family_stacks();
        let get_sans = |ts: &mut Self| -> FamilyStack {
            if let Some(cached) = &ts.family_stacks.sans {
                return FamilyStack::Shared(Rc::clone(cached));
            }
            #[cfg(test)]
            { ts.family_stacks.builds += 1; }
            let lazy_pua = ts.active_lazy_pua_families();
            let on_demand = ts.on_demand_fallback_families();
            let math = ts.math.as_deref().unwrap_or(&[]);
            let system = ts.system_mono.as_deref().unwrap_or_default();
            let (out, had_alias) = build_with_symbols(
                &ts.family_aliases,
                &ts.fonts,
                ts.sans.as_str(),
                system,
                ts.sans.as_str(),
                &[],
                &lazy_pua,
                &ts.symbol_families,
                math,
                &on_demand,
            );
            if had_alias {
                FamilyStack::Owned(out)
            } else {
                let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                ts.family_stacks.sans = Some(Rc::clone(&rc));
                ts.family_stacks.sync_gauge();
                FamilyStack::Shared(rc)
            }
        };
        let get_mono = |ts: &mut Self| -> FamilyStack {
            if let Some(cached) = &ts.family_stacks.mono {
                return FamilyStack::Shared(Rc::clone(cached));
            }
            #[cfg(test)]
            { ts.family_stacks.builds += 1; }
            let lazy_pua = ts.active_lazy_pua_families();
            let on_demand = ts.on_demand_fallback_families();
            let math = ts.math.as_deref().unwrap_or(&[]);
            let system = ts.system_mono.as_deref().unwrap_or_default();
            let mono_scripts = ts.mono_scripts.as_deref().unwrap_or(&[]);
            let (out, had_alias) = build_with_symbols(
                &ts.family_aliases,
                &ts.fonts,
                ts.mono.as_str(),
                system,
                ts.sans.as_str(),
                mono_scripts,
                &lazy_pua,
                &ts.symbol_families,
                math,
                &on_demand,
            );
            if had_alias {
                FamilyStack::Owned(out)
            } else {
                let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                ts.family_stacks.mono = Some(Rc::clone(&rc));
                ts.family_stacks.sync_gauge();
                FamilyStack::Shared(rc)
            }
        };
        let primary = match family {
            Family::Sans => get_sans(self),
            Family::Mono => get_mono(self),
            Family::Named(list) => {
                if let Some(cached) = self.family_stacks.named.get(list) {
                    FamilyStack::Shared(Rc::clone(cached))
                } else {
                    #[cfg(test)]
                    { self.family_stacks.builds += 1; }
                    let tail = get_sans(self);
                    let system = self.system_mono.as_deref().unwrap_or_default();
                    let raw = named_list(list, system);
                    let raw_snapshot: Vec<FontFamilyName<'static>> = if self.family_aliases.len() > 0 {
                        raw.iter().cloned().map(into_owned_family).collect()
                    } else {
                        Vec::new()
                    };
                    let named = self.family_aliases.resolve_family_names(&self.fonts, raw);
                    let had_alias = !raw_snapshot.is_empty()
                        && named.iter().zip(&raw_snapshot).any(|(a, b)| a != b);
                    let mut out = Vec::with_capacity(named.len() + tail.as_slice().len());
                    out.extend(named.into_iter().map(into_owned_family));
                    out.extend(tail.as_slice().iter().cloned());
                    if !had_alias && matches!(tail, FamilyStack::Shared(_)) {
                        let rc: Rc<[FontFamilyName<'static>]> = Rc::from(out);
                        if self.family_stacks.named.len() >= MAX_NAMED_STACKS {
                            self.family_stacks.named.clear();
                        }
                        self.family_stacks.named.insert(Box::from(list), Rc::clone(&rc));
                        self.family_stacks.sync_gauge();
                        FamilyStack::Shared(rc)
                    } else {
                        FamilyStack::Owned(out)
                    }
                }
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
                            self.family_stacks.sync_gauge();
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
}

pub(super) fn layout_has_notdef(layout: &crate::BrokenParagraph) -> bool {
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
