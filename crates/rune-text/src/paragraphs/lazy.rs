//! A long paste's lines that wait to be shaped: printable ASCII measured once per style, the
//! records that wait at their exact heights, and the fill that shapes them a few a frame, taking
//! a run apart where it shapes.
use std::hash::{Hash, Hasher};

use super::*;

mod ascii;
#[cfg(test)]
mod ascii_ligature_tests;
#[cfg(test)]
mod ascii_tests;
mod content;
mod evict;
mod fallback;
mod fixed_wrap;
mod fixed_wrap_bounds;
mod latin1;
mod row_bound; mod span_cells;
mod split;
pub(super) use split::split_waiting_run_in_layout;
mod wrap_cache;
#[cfg(test)]
mod wrap_cache_tests;
pub use ascii::AsciiLine;
pub(crate) use ascii::{AsciiFastBreak, scan_printable_or_tab, scan_printable_or_tab_mask};
use ascii::{AsciiKern, AsciiShapePlan};
pub(super) use ascii::{AsciiPairCache, advance_paragraph_y, advance_waiting_y, printable, printable_or_tab, tab_advance};
pub(super) use row_bound::{AsciiRowBound, ROW_BOUND_MIN_SCAN_BYTES};
#[cfg(test)]
pub(super) use ascii::{PAIR_TABLE_MIN_BYTES, take_pair_table_builds, take_unit_pair_table_builds};
#[cfg(test)]
pub(super) use row_bound::{
    ROW_BOUND_MARGIN, ROW_BOUND_MAX_BYTES, ROW_BOUND_MAX_MISSES, ROW_BOUND_MAX_SCALE,
    ROW_BOUND_MIN_SCALE, UNSUPPORTED_BOUND, take_row_bound_builds, take_row_bound_hits,
    take_row_bound_misses, with_row_bound_disabled,
};
#[cfg(test)]
pub(super) use content::take_compaction_stats;
pub(super) use content::{LazyContent, MAX_SPLICE_INSERT};
pub(crate) use fixed_wrap::FixedWrapCfg;
#[cfg(test)]
pub(super) use fixed_wrap::PROP_WRAP_MAX_BYTES;
pub(super) use fixed_wrap::FixedWrapMetrics;
pub(in crate::paragraphs) use latin1::{
    latin1_advance_sum, latin1_hit_on_line, latin1_line_x_at, latin1_range_x, latin1_span_x,
    measure_latin1_line, measure_latin1_row, one_line_latin1,
};
pub(in crate::paragraphs) use wrap_cache::{
    BreakGroupPlan, FixedWrapCache, GROUP_MIN_BYTES, MonoCellSums, WrapCacheCursor,
    WrapCacheLookup, WrapCacheStamp, WrapStage, encode_break_groups, finish_layout_wrap_cache,
    finish_spliced_wrap_cache_with_len, measure_break_groups, try_rebreak_fixed_wrap_run,
};
#[cfg(test)]
pub(in crate::paragraphs) use wrap_cache::{
    take_row_chunk_allocs, take_wrap_cache_row_hits, take_wrap_cache_row_misses,
    take_wrap_cache_run_digest_hits, take_wrap_cache_run_rehashes,
};

/// What shapes the paragraphs a long paste left waiting ([`TextSystem::fill_paragraphs`]). A
/// waiting paragraph is plain printable ASCII that fits on one line, so its height is the
/// style's one line exactly and nothing moves when its layout lands.
#[derive(Clone)]
pub(crate) struct Lazy {
    pub(super) content: LazyContent,
    pub(super) spans: Rc<[Span]>,
    pub(super) disjoint_spans: bool,
    pub(super) style: TextStyle,
    pub(super) scale: f32,
    pub(super) wrap_anywhere: bool,
    /// Its layout's entry in the cache, which a fill replaces.
    pub(super) cache_key: u64,
    /// What keys a run's lines when a fill takes it apart (`key_paragraphs`).
    pub(super) style_key: u64,
    pub(super) forced: Option<Flow>,
    pub(super) start_flow: Flow,
    pub(super) element_features: Box<[([u8; 4], u16)]>,
    pub(super) mono_tab_columns: std::num::NonZeroU8,
    pub(super) byte_order: bool,
    pub(super) redacted: bool,
    /// Conservative `O(1)` flag set whenever any waiting record in this layout carries `FLAG_FIXED_WRAP`.
    pub(super) has_fixed_wrap_runs: bool,
    pub(super) ascii: Rc<AsciiLine>,
    /// `(owner_id, shaped_bytes, shaped_count)` for O(1) `cache_cost` updates while `owner_id`
    /// matches the owning [`ParagraphLayout::id`].
    pub(super) cost_stats: (types::ParagraphLayoutId, usize, usize),
    /// `(owner_id, waiting_record_count)` for O(1) waiting-record tracking across splices and
    /// fills while `owner_id` matches the owning [`ParagraphLayout::id`].
    pub(super) waiting_stats: (types::ParagraphLayoutId, usize),
    /// Per-row `[w_lo, w_hi)` break-validity interval cache for deferred `fixed_wrap` runs.
    pub(super) wrap_cache: Option<Rc<std::cell::RefCell<wrap_cache::FixedWrapCache>>>,
}

impl Lazy {
    #[inline]
    pub(super) fn roll_owner_id(lazy: &mut Option<Rc<Self>>, old_id: types::ParagraphLayoutId, new_id: types::ParagraphLayoutId) {
        let Some(lz) = lazy.as_mut() else { return };
        let (rc, rw) = (lz.cost_stats.0 == old_id, lz.waiting_stats.0 == old_id);
        if rc || rw {
            let m = Rc::make_mut(lz);
            if rc { m.cost_stats.0 = new_id; }
            if rw { m.waiting_stats.0 = new_id; }
        }
    }
    #[inline]
    fn unique_wrap_cache(lazy: &Option<Rc<Self>>) -> Option<&Rc<std::cell::RefCell<wrap_cache::FixedWrapCache>>> {
        let lz = lazy.as_ref().filter(|l| Rc::strong_count(l) == 1 && Rc::weak_count(l) == 0)?;
        lz.wrap_cache.as_ref().filter(|w| Rc::strong_count(w) == 1 && Rc::weak_count(w) == 0)
    }
    #[inline]
    pub(super) fn roll_shaped_epoch(lazy: &Option<Rc<Self>>, shaped_epoch: u64) {
        if let Some(wc) = Self::unique_wrap_cache(lazy) && let Ok(mut c) = wc.try_borrow_mut() {
            c.set_shaped_epoch(shaped_epoch);
        }
    }
    #[inline]
    pub(super) fn trim_idle_wrap_cache(lazy: &Option<Rc<Self>>, unpinned: bool) -> bool {
        Self::unique_wrap_cache(lazy).is_some_and(|wc| wc.try_borrow_mut().is_ok_and(|mut c| c.trim_idle(unpinned)))
    }
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn has_config_parity(
        &self,
        spec: &TextInput<'_>,
        scale: f32,
        style_key: u64,
        forced: Option<Flow>,
        start_flow: Flow,
    ) -> bool {
        self.style_key == style_key
            && self.style == spec.style
            && self.scale.to_bits() == scale.to_bits()
            && self.forced == forced
            && self.start_flow == start_flow
            && self.wrap_anywhere == spec.wrap_anywhere
            && self.mono_tab_columns == spec.mono_tab_columns
            && self.byte_order == spec.is_byte_order()
            && self.redacted == spec.redacted
            && &*self.element_features == spec.element_features
            && (!spec.by_line || self.ascii.fixed_pitch)
    }
}

struct FillMeta<'a> {
    old_id: types::ParagraphLayoutId,
    old_height: f32,
    max_width: Option<f32>,
    align: Alignment,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &'a [LineLayout],
    has_widgets: bool,
    prev_metrics: Option<(types::Top2Width, types::Top2Width, bool)>,
    primary_face: Option<fallback_retain::PrimaryFace>,
    lazy_unique: bool,
}

struct FillOutcome {
    moved: bool, left: bool, did_work: bool,
    height: f32,
    width_top2: types::Top2Width,
    full_width_top2: types::Top2Width,
    exact_int_y: bool,
    stats: Option<(usize, usize)>,
    waiting_records: Option<usize>,
    unclean_added: u32,
}

struct FillReuseSlot {
    key: u64,
    start: u32,
    end: u32,
    flow: Flow,
    height: f32,
    widths: [f32; 2],
    base_clean: bool,
    layout: Rc<BrokenParagraph>,
}

fn resolve_fill_cost(pl: &ParagraphLayout, new_id: types::ParagraphLayoutId, out: &FillOutcome, lazy: &mut Rc<Lazy>) -> usize {
    if out.left {
        Rc::make_mut(lazy).waiting_stats = match out.waiting_records {
            Some(wr) if wr > 0 => (new_id, wr),
            _ => (types::ParagraphLayoutId::next(), 0),
        };
    }
    match out.stats {
        Some((sb, sc)) => {
            if out.left { Rc::make_mut(lazy).cost_stats = (new_id, sb, sc); }
            if let Some(k) = pl.keyed.as_ref() { k.cost_shaped.set(Some((sb, sc))); }
            let c = ParagraphLayout::cache_cost_from_stats(pl.paragraphs.len(), sb, sc);
            #[cfg(debug_assertions)]
            if pl.paragraphs.len() <= 1024 { debug_assert_eq!((c, sb, sc, 0), pl.cache_cost_parts_uncounted()); }
            c
        }
        None => {
            let (c, sb, sc, extra_bytes) = pl.cache_cost_parts();
            if extra_bytes == 0 {
                if out.left { Rc::make_mut(lazy).cost_stats = (new_id, sb, sc); }
                if let Some(k) = pl.keyed.as_ref() { k.cost_shaped.set(Some((sb, sc))); }
            } else if let Some(k) = pl.keyed.as_ref() {
                k.cost_shaped.set(None);
            }
            c
        }
    }
}

#[inline]
fn update_top2_for_replace(
    top2: &mut Option<types::Top2Width>,
    old_w: f32,
    new_ws: impl Iterator<Item = f32>,
) {
    if let Some(cur) = *top2 {
        let old_max_hits = u32::from(old_w == cur.max);
        let old_touched_sec = cur.second > 0.0 && old_w == cur.second;
        let mut new_mid = types::Top2Width::default();
        for w in new_ws {
            new_mid.push(w);
        }
        *top2 = cur.try_update(old_max_hits, old_touched_sec, new_mid);
    }
}

impl TextSystem {
    #[inline]
    fn waiting_row_center(laid: &ParagraphLayout, p: &Piece<'_>, byte: usize) -> f32 {
        flow::waiting::line_at(laid, p, byte, crate::Affinity::Downstream)
            .map_or_else(|| p.y + 0.5 * p.height, |wl| wl.y + 0.5 * wl.height)
    }

    /// Find can ask for a range before the field paints. Resolve just the waiting lines
    /// intersecting each mark, including marks that cross a packed run's boundary.
    #[doc(hidden)]
    pub fn prepare_highlights(&mut self, laid: &mut Rc<ParagraphLayout>, marks: &[crate::TextHighlight]) {
        for m in marks {
            let Some(lazy) = &laid.lazy else { break };
            let len = lazy.content.len();
            let (rows, caret_at) = if m.is_caret() {
                let at = (m.start as usize).min(len);
                let p = laid.piece_at(at);
                if p.shaped { continue; }
                let y = Self::waiting_row_center(laid, &p, at);
                ((y, y), Some(at))
            } else {
                let (start, end) = (m.start as usize, (m.end as usize).min(len));
                if start >= end { continue; }
                let mut waiting = laid.paragraph_window(start, end).filter(|p| !p.shaped);
                let Some(first) = waiting.next() else { continue };
                let last = waiting.last().unwrap_or(first);
                ((Self::waiting_row_center(laid, &first, start), Self::waiting_row_center(laid, &last, end - 1)), None)
            };
            if let Some(true) = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, 0.0)
                && caret_at.map_or_else(|| laid.paragraph_window(m.start as usize, (m.end as usize).min(len)).any(|p| !p.shaped), |at| !laid.piece_at(at).shaped)
            {
                let _ = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, f32::INFINITY);
            }
        }
    }

    /// Resolves just the waiting row holding display byte `byte` (such as an input field's caret
    /// on its first frame) while leaving distant packed runs deferred.
    #[doc(hidden)]
    pub fn prepare_byte(&mut self, laid: &mut Rc<ParagraphLayout>, byte: usize) {
        let Some(lazy) = laid.lazy.as_deref() else { return };
        let at = byte.min(lazy.content.len());
        let p = laid.piece_at(at);
        if p.shaped { return; }
        let y = Self::waiting_row_center(laid, &p, at);
        let rows = (y, y);
        if let Some(true) = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, 0.0) && !laid.piece_at(at).shaped {
            let _ = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, f32::INFINITY);
        }
    }

    /// Printable ASCII in `style` at `scale`, measured once: None when its characters don't all
    /// come from one font, whose one line is then not every ASCII line's.
    pub(crate) fn ascii_line(&mut self, style: TextStyle, scale: f32, wrap_anywhere: bool) -> Option<Rc<AsciiLine>> {
        self.ascii_line_with(style, scale, wrap_anywhere, &[])
    }

    /// Like [`Self::ascii_line`], applying element-level OpenType `element_features`.
    pub(crate) fn ascii_line_with(
        &mut self,
        style: TextStyle,
        scale: f32,
        wrap_anywhere: bool,
        element_features: &[([u8; 4], u16)],
    ) -> Option<Rc<AsciiLine>> {
        self.follow_family_features();
        let key = {
            let mut h = hash::KeyHasher::default();
            (hash::text_hash("", &[], style, scale, None), wrap_anywhere, element_features).hash(&mut h);
            if self.font_state.family_features_hash != 0 {
                self.font_state.family_features_hash.hash(&mut h);
            }
            h.finish()
        };
        if let Some(m) = self.ascii.get(&key) { return m.clone(); }
        const SAMPLE_ASCII: &str = "! \" # $ % & ' ( ) * + , - . / 0 1 2 3 4 5 6 7 8 9 : ; < = > ? @ A B C D E F G H I J K L M N O P Q R S T U V W X Y Z [ \\ ] ^ _ ` a b c d e f g h i j k l m n o p q r s t u v w x y z { | } ~ ";
        let base_in = TextInput { wrap_anywhere, element_features, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain("", &[], style) };
        self.engine_scratch.shaper.clear_last_ascii_table();
        let l = self.layout_input(&TextInput { content: SAMPLE_ASCII, ..base_in }, scale, None, Alignment::Start, Keep::Owned);
        let raw_table = self.engine_scratch.shaper.take_last_ascii_table()
            .filter(|(_, px_scale)| px_scale.is_finite() && *px_scale > 0.0);
        let sample_features: Option<Box<[rune_font::Feature]>> = raw_table
            .as_ref()
            .map(|_| self.engine_scratch.shaper.last_features().into());
        let empty = self.layout_input(&base_in, scale, None, Alignment::Start, Keep::Owned);
        let measured = (|| {
            let line = l.lines().next().filter(|_| l.lines().count() == 1)?;
            let m = line.metrics();
            let line_height = m.line_height;
            let over = m.baseline - m.block_min_coord;
            let empty_line_height = empty
                .get(0)
                .map_or_else(|| style.line_px() * scale, |ln| ln.metrics().line_height);
            let (box_bounds, extents) = ([m.block_min_coord, m.block_max_coord], [m.ascent, m.descent]);
            let caret_bounds = [m.block_min_coord.min(m.content_block_min_coord), m.block_max_coord.max(m.content_block_max_coord)];
            let mut runs = line.runs();
            let run = runs.next().filter(|_| runs.next().is_none())?;
            #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
            let is_platform_face = crate::fonts::WEB_PLATFORM_TEXT || crate::fonts::platform_face::is_blob(run.font().blob.id());
            #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser")))]
            let is_platform_face = false;
            let fast_table = raw_table.as_ref().map(|(table, _)| std::sync::Arc::clone(table));
            let kern = raw_table.as_ref()
                .filter(|(table, _)| table.has_any_kerning())
                .map(|(table, px_scale)| AsciiKern { table: std::sync::Arc::clone(table), px_scale: *px_scale });
            let face = (!is_platform_face && run.font_size().is_finite() && run.font_size() > 0.0).then(|| {
                let f = run.font();
                Box::new(ascii::AsciiFallbackFace::new(f.blob.clone(), f.index, run.font_size(), sample_features.unwrap_or_default()))
            });
            let mut plan = raw_table
                .filter(|_| l.shaped.span_preserve_ws(0))
                .and_then(|(table, px_scale)| {
                    let sm = l.shaped.span_metrics.first()?;
                    AsciiShapePlan::new(table, px_scale, sm.letter_spacing, sm.word_spacing, face)
                });
            let (mut advance, mut plan_ok, mut seen, sb) = ([f32::NAN; 95], plan.is_some(), 0usize, SAMPLE_ASCII.as_bytes());
            for cluster in run.clusters() {
                let r = cluster.text_range();
                let b = *sb.get(r.start)?;
                if r.len() != 1 || !(0x20..0x7f).contains(&b) { return None; }
                let adv = cluster.advance();
                advance[(b - 0x20) as usize] = adv;
                if plan_ok && let Some(p) = plan.as_ref() {
                    plan_ok = adv.to_bits() == p.char_advance(b, sb.get(r.start + 1).copied()).to_bits();
                }
                seen += 1;
            }
            if !plan_ok || seen != sb.len() { plan = None; }
            if let Some(k) = kern.as_ref() {
                for b in 0x21u8..0x7f {
                    advance[(b - 0x20) as usize] -= (k.table.pair_delta(b, b' ') as f32) * k.px_scale;
                }
            }
            advance.iter().all(|a| a.is_finite()).then(|| {
                let (widest, narrowest) = (advance.iter().copied().fold(0.0, f32::max), advance.iter().copied().fold(f32::INFINITY, f32::min));
                let fixed_pitch = (widest - narrowest).abs() <= 1e-4;
                let fast_break = if !is_platform_face
                    && fixed_pitch
                    && narrowest > 0.0
                    && kern.is_none()
                    && l.shaped.quantize
                    && l.shaped.span_preserve_ws(0)
                {
                    use crate::engine::ascii_table::PRINTABLE_MASK;
                    match fast_table {
                        Some(table) => {
                            // `non_ascii_context_unsafe_mask` (e.g. `ccmp` `i`/`j` + combining
                            // mark) cannot trigger inside a verified printable-ASCII/tab line
                            // bounded by line breaks; `edge_context_unsafe_mask` stays zero when
                            // there are no fallback pairs.
                            let unconditional = (table.eligible_mask & PRINTABLE_MASK)
                                == PRINTABLE_MASK
                                && (table.fallback_first_mask == 0
                                    || table.fallback_second_mask == 0)
                                && !table.has_any_kerning();
                            if unconditional {
                                AsciiFastBreak::Unconditional
                            } else if plan.is_none()
                                && ((table.fallback_first_mask & (1_u128 << b' ')) != 0
                                    || (table.fallback_second_mask & (1_u128 << b' ')) != 0)
                            {
                                AsciiFastBreak::Ineligible
                            } else {
                                AsciiFastBreak::Guarded(table)
                            }
                        }
                        // `wasm32` `web-browser` `platform_face` is excluded above: Canvas measures
                        // contextual prefixes, so equal isolated advances cannot prove
                        // kerning/ligature parity.
                        None => AsciiFastBreak::Ineligible,
                    }
                } else {
                    AsciiFastBreak::Ineligible
                };
                let ltr_substitutions_keep_advances = fixed_pitch
                    && matches!(fast_break, AsciiFastBreak::Guarded(_))
                    && plan.as_ref().is_some_and(AsciiShapePlan::substitutions_keep_advances);
                let shape_plan = plan.filter(|p| (!fixed_pitch || kern.is_some()) && p.all_advances_positive());
                Rc::new(AsciiLine {
                    advance, widest, height: l.height(), line_height, over, empty_line_height,
                    box_bounds, caret_bounds, kern, shape_plan, fast_break, fixed_pitch,
                    all_positive: narrowest > 0.0,
                    has_letter_spacing: l.shaped.span_metrics.first().is_some_and(|sm| sm.letter_spacing != 0.0),
                    ltr_substitutions_keep_advances, extents, span_cells: Default::default(),
                    empty,
                })
            })
        })();
        let at_cap = self.ascii.len() >= 512;
        match self.ascii.entry(key) {
            std::collections::hash_map::Entry::Occupied(occ) => {
                *occ.into_mut() = measured.clone();
            }
            std::collections::hash_map::Entry::Vacant(vac) => {
                if !at_cap {
                    vac.insert(measured.clone());
                } else {
                    self.ascii.clear();
                    self.ascii.insert(key, measured.clone());
                }
            }
        }
        measured
    }

    /// Shapes waiting paragraphs of `laid` for up to `budget`, those meeting device rows `rows`
    /// first, then the nearest, none further than `reach` from them: the layout with them shaped
    /// (cached in its place), and whether a height moved (it shouldn't: a waiting height is
    /// exact). A run is taken apart into its lines, each keyed as keying would, before its first
    /// line is shaped. None when none were waiting.
    #[doc(hidden)]
    pub fn fill_paragraphs(&mut self, laid: &ParagraphLayout, budget: std::time::Duration, rows: (f32, f32), reach: f32) -> Option<(Rc<ParagraphLayout>, bool)> {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        if laid.shaped_epoch.get() != self.shaped_epoch {
            let mut r = (laid.lazy.is_some() && self.is_system_fallback_epoch(laid.shaped_epoch.get())).then(|| Rc::new(laid.clone()))?;
            if !self.refresh_waiting_for_fill(&mut r) { return None; }
            return Some(match self.fill_paragraphs(&r, budget, rows, reach) {
                Some((b, m)) => { let moved = m || b.height != laid.height; (b, moved) }
                None => { let m = r.height != laid.height; (r, m) }
            });
        }
        let mut lazy = laid.lazy.clone()?;
        let band = types::fill_band(rows, reach).filter(|&(t, b)| laid.has_waiting_in_rows(t, b))?;
        let cache_key = lazy.cache_key;
        let mut paragraphs = (*laid.paragraphs).clone();
        let mut shifts = laid.keyed.as_ref().map_or(types::ShiftTable::Empty, |k| k.shifts.clone());
        let meta = FillMeta {
            old_id: laid.id,
            old_height: laid.height,
            max_width: laid.max_width,
            align: laid.align,
            text_indent: laid.text_indent,
            hanging_indent: laid.hanging_indent,
            line_layouts: &laid.line_layouts,
            has_widgets: !laid.line_widgets.is_empty(),
            prev_metrics: laid.keyed.as_ref().map(|k| (k.width_top2, k.full_width_top2, k.exact_int_y)),
            primary_face: laid.keyed.as_ref().and_then(|k| k.primary_face), lazy_unique: false,
        };
        let out = self.fill_paragraphs_core(&mut paragraphs, &mut shifts, &lazy, meta, budget, rows, band);
        if !out.did_work { return None; }
        let new_id = types::ParagraphLayoutId::next();
        let mut raw_built = laid.with_filled(
            new_id,
            paragraphs,
            shifts,
            out.width_top2,
            out.full_width_top2,
            out.exact_int_y,
            out.height,
            self.shaped_epoch,
            None,
            out.unclean_added,
        );
        let cost = resolve_fill_cost(&raw_built, new_id, &out, &mut lazy);
        if out.left {
            raw_built.lazy = Some(lazy);
        }
        let built = Rc::new(raw_built);
        let g = self.generation;
        if let Some(k) = built.keyed.as_ref() { k.cost_units.set(cost.min(u32::MAX as usize) as u32); }
        let promoted = self.paragraphs.get(&cache_key).is_some_and(Entry::is_promoted);
        self.paragraphs.insert(cache_key, Entry::new(built.clone(), g, cost, built.whole).with_promoted(promoted));
        if self.last_paragraphs.as_ref().is_some_and(|l| std::ptr::eq(&**l, laid)) {
            self.last_paragraphs = Some(built.clone());
        }
        Some((built, out.moved))
    }

    /// Like [`Self::fill_paragraphs`], mutating `laid` in place when `laid` has no external
    /// snapshot holders (`Rc::strong_count == 1 + in_cache + in_last` and `weak_count == 0`).
    #[doc(hidden)]
    pub fn fill_paragraphs_in_place(
        &mut self,
        laid: &mut Rc<ParagraphLayout>,
        budget: std::time::Duration,
        rows: (f32, f32),
        reach: f32,
    ) -> Option<bool> {
        self.follow_language();
        self.follow_script_fonts();
        self.follow_family_features();
        let (stale_h, was_stale) = (laid.height, laid.shaped_epoch.get() != self.shaped_epoch);
        if was_stale && !self.refresh_waiting_for_fill(laid) { return None; }
        let cache_key = laid.lazy.as_ref()?.cache_key;
        let Some(band) = types::fill_band(rows, reach).filter(|&(t, b)| laid.has_waiting_in_rows(t, b)) else {
            return was_stale.then(|| laid.height != stale_h);
        };
        let in_cache = self.paragraphs.get(&cache_key).is_some_and(|e| Rc::ptr_eq(&e.value, laid));
        let in_last = self.last_paragraphs.as_ref().is_some_and(|l| Rc::ptr_eq(l, laid));
        let expected_refs = 1 + usize::from(in_cache) + usize::from(in_last);
        if Rc::strong_count(laid) != expected_refs || Rc::weak_count(laid) != 0 {
            return match self.fill_paragraphs(laid, budget, rows, reach) {
                Some((built, moved)) => { *laid = built; Some(moved || (was_stale && laid.height != stale_h)) }
                None => was_stale.then(|| laid.height != stale_h),
            };
        }
        if in_last { self.last_paragraphs = None; }
        let (promoted, old_meta) = if in_cache {
            self.paragraphs.remove_for_inplace(&cache_key).map_or((false, None), |e| (e.is_promoted(), Some((e.used, e.cost as usize))))
        } else {
            (self.paragraphs.get(&cache_key).is_some_and(Entry::is_promoted), None)
        };
        let pl = Rc::get_mut(laid).expect("verified sole Rc owner");
        let mut lazy = pl.lazy.take().expect("checked lazy present");
        let mut shifts = pl.keyed.as_mut().map_or(types::ShiftTable::Empty, |k| std::mem::take(&mut k.shifts));
        let meta = FillMeta {
            old_id: pl.id,
            old_height: pl.height,
            max_width: pl.max_width,
            align: pl.align,
            text_indent: pl.text_indent,
            hanging_indent: pl.hanging_indent,
            line_layouts: &pl.line_layouts,
            has_widgets: !pl.line_widgets.is_empty(),
            prev_metrics: pl.keyed.as_ref().map(|k| (k.width_top2, k.full_width_top2, k.exact_int_y)),
            primary_face: pl.keyed.as_ref().and_then(|k| k.primary_face), lazy_unique: Rc::strong_count(&lazy) == 1 && Rc::weak_count(&lazy) == 0,
        };
        let out = self.fill_paragraphs_core(Rc::make_mut(&mut pl.paragraphs), &mut shifts, &lazy, meta, budget, rows, band);
        if !out.did_work && !was_stale {
            let whole = pl.whole;
            pl.lazy = Some(lazy);
            if let Some(k) = pl.keyed.as_mut() { k.set_shifts(shifts); }
            if let Some((used, cost)) = old_meta { self.paragraphs.insert(cache_key, Entry::new(laid.clone(), used, cost, whole).with_promoted(promoted)); }
            if in_last { self.last_paragraphs = Some(laid.clone()); }
            return None;
        }
        let new_id = types::ParagraphLayoutId::next();
        pl.id = new_id;
        pl.width = out.width_top2.max;
        pl.full_width = out.full_width_top2.max;
        pl.height = out.height;
        pl.shaped_epoch.set(self.shaped_epoch);
        if let Some(k) = pl.keyed.as_mut() {
            k.set_metrics(out.width_top2, out.full_width_top2, out.exact_int_y);
            k.set_shifts(shifts);
            k.unclean_shaped = k.unclean_shaped.saturating_add(out.unclean_added);
            #[cfg(debug_assertions)]
            if pl.paragraphs.len() <= 1024 {
                let actual = pl.paragraphs.iter().filter(|p| p.is_shaped() && !p.is_base_clean()).count() as u32;
                debug_assert_eq!(k.unclean_shaped, actual);
            }
        }
        let cost = resolve_fill_cost(pl, new_id, &out, &mut lazy);
        if out.left {
            pl.lazy = Some(lazy);
        }
        if let Some(k) = pl.keyed.as_ref() { k.cost_units.set(cost.min(u32::MAX as usize) as u32); }
        let whole = pl.whole;
        let g = self.generation;
        self.paragraphs.insert(
            cache_key,
            Entry::new(laid.clone(), g, cost, whole).with_promoted(promoted),
        );
        if in_last {
            self.last_paragraphs = Some(laid.clone());
        }
        Some(out.moved || (was_stale && out.height != stale_h))
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_paragraphs_core(
        &mut self,
        paragraphs: &mut Vec<Paragraph>,
        shifts: &mut types::ShiftTable,
        lazy: &Lazy,
        meta: FillMeta<'_>,
        budget: std::time::Duration,
        rows: (f32, f32), band: (f32, f32),
    ) -> FillOutcome {
        // The crate's clock: the standard library's has none in a browser, and panics there.
        let start = rune_core::time::now();
        let mut mid = types::fill_anchor(paragraphs, shifts, rows.0, band.0, meta.old_height);
        let mut fwd = paragraphs[mid..].iter().position(|p| !p.is_shaped()).map(|i| mid + i);
        let mut bwd = paragraphs[..mid].iter().rposition(|p| !p.is_shaped());
        let mut skipped_waiting = false;
        let mut stats = (lazy.cost_stats.0 == meta.old_id)
            .then_some((lazy.cost_stats.1, lazy.cost_stats.2));
        let mut waiting_records = (lazy.waiting_stats.0 == meta.old_id)
            .then_some(lazy.waiting_stats.1);
        let (mut w_top2, mut fw_top2, prev_exact_int_y) = match meta.prev_metrics {
            Some((wt, fwt, ex)) => (Some(wt), Some(fwt), ex),
            None => (None, None, false),
        };
        let (mut moved, mut shaped_any, mut split_any, mut all_single_line) = (false, false, false, true);
        let mut unclean_added = 0u32;
        let can_mark_clean = !meta.has_widgets && meta.text_indent == 0.0 && meta.line_layouts.is_empty() && self.font_state.script_fallbacks.is_empty() && !self.has_measurer();
        // A row's own leading whitespace sets its hanging indent, so equal rows still lay out alike.
        let can_share_fill = !meta.has_widgets && matches!(meta.hanging_indent, HangingIndent::None | HangingIndent::LeadingWhitespace { .. }) && !lazy.byte_order;
        let can_share_wrapped = can_share_fill && prev_exact_int_y && lazy.ascii.height.is_finite() && lazy.ascii.height.fract() == 0.0 && meta.max_width.is_some_and(|w| w.is_finite() && w > 0.0);
        let mut reuse_slots: [Option<FillReuseSlot>; 4] = [const { None }; 4];
        let mut spans_scratch: Vec<Span> = Vec::new();
        loop {
            if shaped_any && start.elapsed() >= budget { break; }
            let Some(k) = types::pick_in_fill_band(paragraphs, shifts, &mut fwd, &mut bwd, &mut skipped_waiting, rows, band) else { break };
            if paragraphs[k].is_run() {
                split_any = true;
                let old_para_len = paragraphs.len();
                let old_widths = paragraphs[k].widths;
                let lines = split::split_run(lazy, meta.max_width, meta.align, meta.hanging_indent, paragraphs, k, shifts.delta_at(k), rows, self.shaped_epoch, self.font_state.family_features_hash, meta.lazy_unique);
                let added = lines.len();
                debug_assert!(added >= 1);
                update_top2_for_replace(&mut w_top2, old_widths[0], lines.iter().map(|q| q.widths[0]));
                update_top2_for_replace(&mut fw_top2, old_widths[1], lines.iter().map(|q| q.widths[1]));
                types::reserve_paragraph_growth(paragraphs, added.saturating_sub(1));
                paragraphs.splice(k..k + 1, lines);
                shifts.splice_or_materialize(paragraphs, old_para_len, k, k + 1, added, types::ShiftDelta::ZERO);
                let delta = added - 1;
                if let Some(wr) = &mut waiting_records { *wr += delta; }
                if k < mid {
                    mid += delta;
                    if let Some(u) = &mut fwd { *u += delta; }
                    bwd = Some(k + delta);
                } else if k > mid {
                    fwd = Some(k);
                } else {
                    let rel = paragraphs[k..k + added].partition_point(|p| p.y_shifted(types::ShiftDelta::ZERO) + p.height < rows.0);
                    mid = k + rel;
                    if rel > 0 {
                        bwd = Some(k + rel - 1);
                    }
                    fwd = if rel < added {
                        Some(k + rel)
                    } else {
                        paragraphs[k + added..]
                            .iter()
                            .position(|p| !p.is_shaped())
                            .map(|i| k + added + i)
                    };
                }
                continue;
            }
            let para_indent = if k == 0 { meta.text_indent } else { 0.0 };
            let para_ll = meta.line_layouts.get(k).map_or(&[][..], std::slice::from_ref);
            let sh = shifts.delta_at(k);
            let p = &mut paragraphs[k];
            let (ps, pe) = p.byte_range_shifted(sh);
            let old_widths = p.widths;
            let words = lazy.content.slice(ps..pe);
            spans_scratch.clear();
            if !lazy.spans.is_empty() {
                spans_scratch.extend(spans_in(&lazy.spans, ps, pe, &[], lazy.disjoint_spans));
            }
            let plain_row = can_share_fill && para_indent == 0.0 && para_ll.is_empty() && ps < pe && pe - ps <= 256;
            let wrapped_shareable = plain_row && can_share_wrapped && p.lines > 1 && p.is_fixed_wrap() && p.flow() == Flow::Ltr && p.y_frac == 0.0 && p.height.is_finite() && p.height.fract() == 0.0;
            let row_shareable = (plain_row && p.lines == 1) || wrapped_shareable;
            let slot_idx = (p.key as usize) & 3;
            let hit = if row_shareable && spans_scratch.is_empty() {
                reuse_slots[slot_idx]
                    .as_ref()
                    .filter(|slot| {
                        slot.key == p.key
                            && (slot.end - slot.start) as usize == pe - ps
                            && slot.flow == p.flow()
                            && lazy.content.slice(slot.start as usize..slot.end as usize) == words
                            && if wrapped_shareable { slot.layout.len().max(1) == p.lines as usize && slot.height.to_bits() == p.height.to_bits() } else { slot.layout.len() <= 1 }
                    })
                    .map(|slot| (slot.height, slot.widths, slot.base_clean, Rc::clone(&slot.layout)))
            } else {
                None
            };
            let (new_height, new_widths, base_clean, l) = if let Some(reused) = hit {
                reused
            } else {
                let dir = if lazy.byte_order { TextDir::ByteOrder } else { TextDir::Fixed(p.flow()) };
                let para_in = TextInput { shape_key: Some(p.key), text_indent: para_indent, hanging_indent: meta.hanging_indent, line_layouts: para_ll, element_features: &lazy.element_features, mono_tab_columns: lazy.mono_tab_columns, wrap_anywhere: lazy.wrap_anywhere, dir, redacted: lazy.redacted, ..TextInput::plain(&words, &spans_scratch, lazy.style) };
                let l = self.layout_input(&para_in, lazy.scale, meta.max_width, meta.align, Keep::Owned);
                let new_height = l.height();
                let new_widths = [l.width(), l.full_width()];
                let single_line = l.len() <= 1;
                all_single_line &= l.len().max(1) == p.lines as usize && (single_line || (prev_exact_int_y && p.y_frac == 0.0));
                let base_clean = meta.primary_face.is_some_and(|pf| {
                    fallback_retain::is_paragraph_base_clean(&l, &words, pf, can_mark_clean && spans_scratch.is_empty())
                });
                if let Some((sb, sc)) = &mut stats {
                    *sb += pe - ps;
                    *sc += 1;
                }
                let can_insert = if wrapped_shareable { l.len().max(1) == p.lines as usize && new_height.is_finite() && new_height.fract() == 0.0 && new_height.to_bits() == p.height.to_bits() && l.exact_height().fract() == 0.0 } else { single_line };
                if row_shareable && spans_scratch.is_empty() && can_insert {
                    reuse_slots[slot_idx] = Some(FillReuseSlot {
                        key: p.key,
                        start: ps as u32,
                        end: pe as u32,
                        flow: p.flow(),
                        height: new_height,
                        widths: new_widths,
                        base_clean,
                        layout: Rc::clone(&l),
                    });
                }
                (new_height, new_widths, base_clean, l)
            };
            moved |= new_height != p.height;
            if !base_clean {
                unclean_added = unclean_added.saturating_add(1);
            }
            (p.height, p.widths, p.layout, p.y_frac, p.lines) = (new_height, new_widths, l, 0.0, 1);
            p.set_fixed_wrap(false);
            p.set_shaped(true);
            p.set_base_clean(base_clean);
            if let Some(wr) = waiting_records {
                debug_assert!(wr > 0);
                waiting_records = wr.checked_sub(1);
            }
            update_top2_for_replace(&mut w_top2, old_widths[0], std::iter::once(new_widths[0]));
            update_top2_for_replace(&mut fw_top2, old_widths[1], std::iter::once(new_widths[1]));
            if fwd == Some(k) {
                fwd = paragraphs[k + 1..]
                    .iter()
                    .position(|p| !p.is_shaped())
                    .map(|i| k + 1 + i);
            } else {
                debug_assert_eq!(bwd, Some(k));
                bwd = paragraphs[..k].iter().rposition(|p| !p.is_shaped());
            }
            shaped_any = true;
        }
        drop(reuse_slots);
        let left = skipped_waiting || fwd.is_some() || bwd.is_some();
        #[cfg(debug_assertions)]
        if paragraphs.len() <= 1024 {
            let actual = paragraphs.iter().filter(|p| !p.is_shaped()).count();
            debug_assert_eq!(left, actual > 0);
            if let Some(wr) = waiting_records { debug_assert_eq!(wr, actual); }
        }
        let skip_placement = !moved
            && all_single_line
            && lazy.ascii.height.fract() == 0.0
            && meta.max_width != Some(0.0)
            && meta.old_height < 16_777_216.0;
        let (height, width_top2, full_width_top2, exact_int_y) = if skip_placement {
            let (wt, fwt) = match (w_top2, fw_top2) {
                (Some(wt), Some(fwt)) => (wt, fwt),
                _ => types::Top2Width::scan_paragraphs(paragraphs),
            };
            #[cfg(debug_assertions)]
            if paragraphs.len() <= 1024 {
                debug_assert_eq!((wt, fwt), types::Top2Width::scan_paragraphs_uncounted(paragraphs));
            }
            (meta.old_height, wt, fwt, prev_exact_int_y && !meta.has_widgets)
        } else {
            let (mut y, mut line_offset) = (0.0f64, 0u32);
            let (mut wt, mut fwt) = (types::Top2Width::default(), types::Top2Width::default());
            let mut exact_int = !meta.has_widgets;
            let mut cur = shifts.cursor_at(0);
            for (k, p) in paragraphs.iter_mut().enumerate() {
                let (ps, pe) = p.apply_byte_shift_and_get(cur.delta_at(k).d_byte);
                let shaped = p.is_shaped();
                let multi = shaped && p.has_multiple_visual_lines();
                let want_frac = if multi { (y - y.floor()) as f32 } else { 0.0 };
                if multi && (want_frac - p.y_frac).abs() > 1e-5 {
                    if Rc::strong_count(&p.layout) > 1 { stats = None; }
                    let old_id = crate::layout::id::of(&p.layout);
                    let para_indent = if k == 0 { meta.text_indent } else { 0.0 };
                    let words = lazy.content.slice(ps..pe);
                    let para_ll = meta.line_layouts.get(k).map_or(&[][..], std::slice::from_ref);
                    line_break::rebreak_rc_at_y_with_gaps(&mut self.engine_scratch, &mut self.layouts, &mut p.layout, &words, &[], crate::CodeBlockLayout::DEFAULT, para_indent, meta.hanging_indent, para_ll, lazy.style.size, lazy.scale, meta.max_width, lazy.wrap_anywhere, false, meta.align, f64::from(want_frac), &[]);
                    let new_id = crate::layout::id::stamp(&p.layout);
                    if let Some(old_id) = old_id { self.rebind_incremental_layout_id(old_id, new_id); }
                    (p.height, p.widths) = (p.layout.height(), [p.layout.width(), p.layout.full_width()]);
                    p.refresh_visual_lines();
                }
                let (py, y_frac) = if !shaped {
                    Paragraph::waiting_y_parts(y)
                } else {
                    (if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 }, want_frac)
                };
                p.set_placement(py, y_frac, line_offset);
                line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
                y = advance_paragraph_y(y, p, Some(lazy.ascii.height));
                exact_int &= p.height.fract() == 0.0 && y.fract() == 0.0 && (shaped || lazy.ascii.height.fract() == 0.0);
                wt.push(p.widths[0]);
                fwt.push(p.widths[1]);
            }
            *shifts = types::ShiftTable::Empty;
            let total_h = y as f32;
            exact_int &= total_h < 16_777_216.0;
            (total_h, wt, fwt, exact_int)
        };
        FillOutcome { moved, left, did_work: shaped_any || split_any, height, width_top2, full_width_top2, exact_int_y, stats, waiting_records, unclean_added }
    }
}