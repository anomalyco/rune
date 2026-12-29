//! Stage-2 line breaking with paragraph indents, line caps, total-fit, pretty wrap, and pills kept
//! with their labels over [`crate::engine::ShapedParagraph`] / [`crate::engine::BrokenParagraph`].

use std::sync::Arc;

use crate::engine::breaker::align::FitLine;
use crate::engine::{
    Alignment, AlignmentOptions, BreakParams as EngineBreakParams, BrokenParagraph, EngineScratch,
    LineConstraint, ShapedParagraph,
};
use crate::*;

mod balance;
mod pills;

pub(crate) use balance::apply_balance;

#[cfg(test)]
thread_local! { static LINE_BREAK_PASSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(test)]
#[inline]
fn count_line_break_pass() { LINE_BREAK_PASSES.with(|c| c.set(c.get() + 1)); }
#[cfg(not(test))]
#[inline]
fn count_line_break_pass() {}
#[cfg(test)]
pub(crate) fn take_line_break_passes() -> usize { LINE_BREAK_PASSES.with(|c| c.replace(0)) }

/// Per-line breaking constraint applied by [`BreakSpec::break_capped`].
#[derive(Clone, Copy, PartialEq)]
pub(super) enum LineCap {
    Width(f32),
    Chars(u32),
}

pub(super) type Anchor = (usize, Option<u64>);

#[derive(Clone, Copy, PartialEq)]
pub(super) struct ActiveCap {
    pub(super) cap: LineCap,
    pub(super) anchor: Option<Anchor>,
}

#[derive(Default)]
pub(super) struct CapsMap {
    pub(super) base: FxHashMap<(usize, usize), LineCap>,
    pub(super) active: FxHashMap<(usize, usize), ActiveCap>,
    pub(super) by_anchor: FxHashMap<(usize, Anchor), LineCap>,
    tried: FxHashSet<((usize, Anchor), u8, u32)>,
    set: FxHashMap<(usize, usize), f32>,
}

impl CapsMap {
    fn cap_bits(cap: LineCap) -> (u8, u32) {
        match cap {
            LineCap::Width(w) => (0, if w == 0.0 { 0.0f32.to_bits() } else { w.to_bits() }),
            LineCap::Chars(n) => (1, n),
        }
    }

    fn load_pretty(&mut self, pretty: &[((usize, usize), f32)]) {
        for &(k, w) in pretty {
            let cap = LineCap::Width(w);
            self.base.insert(k, cap);
            self.active.insert(k, ActiveCap { cap, anchor: None });
        }
    }
    fn load_fit(&mut self, plan: &[((usize, usize), FitLine)]) {
        for &(k, l) in plan {
            let cap = LineCap::Width(l.cap);
            self.base.insert(k, cap);
            self.active.insert(k, ActiveCap { cap, anchor: None });
            self.set.insert(k, l.width);
        }
    }
    fn extend_drain(&mut self, src: &mut Self) {
        if !src.base.is_empty() { self.base.extend(src.base.drain()); }
        if !src.active.is_empty() { self.active.extend(src.active.drain()); }
        if !src.by_anchor.is_empty() { self.by_anchor.extend(src.by_anchor.drain()); }
        if !src.tried.is_empty() { self.tried.extend(src.tried.drain()); }
        if !src.set.is_empty() { self.set.extend(src.set.drain()); }
    }
    fn clear(&mut self) {
        self.base.clear(); self.active.clear(); self.by_anchor.clear(); self.tried.clear(); self.set.clear();
    }
    fn clear_and_cap(&mut self, cap: usize) -> bool {
        pills::clear_and_cap_map(&mut self.base, cap) | pills::clear_and_cap_map(&mut self.active, cap)
            | pills::clear_and_cap_map(&mut self.by_anchor, cap) | pills::clear_and_cap_set(&mut self.tried, cap)
            | pills::clear_and_cap_map(&mut self.set, cap)
    }
    #[cfg(test)]
    fn from_pretty(pretty: &[((usize, usize), f32)]) -> Self { let mut m = Self::default(); m.load_pretty(pretty); m }
    #[cfg(test)]
    fn from_fit(plan: &[((usize, usize), FitLine)]) -> Self { let mut m = Self::default(); m.load_fit(plan); m }
    #[inline] pub(super) fn get(&self, key: (usize, usize)) -> Option<LineCap> { self.active.get(&key).map(|a| a.cap) }

    #[inline]
    pub(super) fn contains_anchored(&self, para: usize, anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        self.tried.contains(&((para, anchor), tag, bits))
    }

    pub(super) fn insert_anchored(&mut self, key: (usize, usize), anchor: Anchor, cap: LineCap) -> bool {
        let (tag, bits) = Self::cap_bits(cap);
        if !self.tried.insert(((key.0, anchor), tag, bits)) { return false; }
        self.by_anchor.insert((key.0, anchor), cap);
        self.active.insert(key, ActiveCap { cap, anchor: Some(anchor) });
        true
    }
}

pub(super) type BoxMetaMap = FxHashMap<u64, (usize, usize)>;

/// `'static` scratch buffers pooled per thread across pill and span-box fixup passes.
#[derive(Default)]
pub(super) struct LineBreakFixupScratch {
    pub(super) caps: CapsMap,
    pub(super) box_meta: BoxMetaMap,
    pub(super) lines_meta: Vec<((usize, usize), f32)>,
    pub(super) live_keys: FxHashSet<(usize, usize)>,
    pub(super) pill_scratch: pills::PillBreakScratch,
}
impl LineBreakFixupScratch {
    pub(super) fn clear(&mut self) {
        self.caps.clear(); self.box_meta.clear(); self.lines_meta.clear();
        self.live_keys.clear(); self.pill_scratch.clear();
    }
    pub(super) fn clear_and_cap(&mut self, cap: usize) -> bool {
        self.caps.clear_and_cap(cap) | pills::clear_and_cap_map(&mut self.box_meta, cap)
            | pills::clear_and_cap_vec(&mut self.lines_meta, cap) | pills::clear_and_cap_set(&mut self.live_keys, cap)
            | self.pill_scratch.clear_and_cap(cap)
    }
}

/// Inline capacity for pretty caps copied out of `pretty::with_caps` before mutably rebreaking
/// `target` (each adjusted paragraph emits `<= 3` entries, covering `>= 10` paragraphs on stack).
const INLINE_PRETTY_CAPS: usize = 32;
enum PrettyCaps {
    Inline { buf: [((usize, usize), f32); INLINE_PRETTY_CAPS], len: usize },
    Heap(Vec<((usize, usize), f32)>),
}
impl PrettyCaps {
    fn from_slice(raw: &[((usize, usize), f32)]) -> Self {
        if raw.len() > INLINE_PRETTY_CAPS { return Self::Heap(raw.to_vec()); }
        let mut buf = [((0, 0), 0.0); INLINE_PRETTY_CAPS];
        buf[..raw.len()].copy_from_slice(raw);
        Self::Inline { buf, len: raw.len() }
    }
    fn as_slice(&self) -> &[((usize, usize), f32)] {
        match self { Self::Inline { buf, len } => &buf[..*len], Self::Heap(v) => v.as_slice() }
    }
}

/// Advances `cur` over key-sorted `raw` (`partition_point` rewind on non-monotonic queries),
/// returning the last matching value for `key` to match `FxHashMap::insert` semantics.
#[inline]
fn sorted_get_last<T: Copy>(raw: &[((usize, usize), T)], cur: &mut usize, key: (usize, usize)) -> Option<T> {
    if raw.is_empty() { return None; }
    if *cur > 0 && key <= raw[*cur - 1].0 { *cur = raw.partition_point(|&(k, _)| k < key); }
    while *cur < raw.len() && raw[*cur].0 < key { *cur += 1; }
    if *cur >= raw.len() || raw[*cur].0 != key { return None; }
    while *cur + 1 < raw.len() && raw[*cur + 1].0 == key { *cur += 1; }
    Some(raw[*cur].1)
}

#[inline]
fn count_fixup_boxes(shaped: &ShapedParagraph) -> (usize, usize) {
    let (mut pill_boxes, mut span_boxes) = (0usize, 0usize);
    for b in &shaped.inline_boxes {
        if b.inline_box.id & PILL_BOX != 0 { pill_boxes += 1; }
        if b.inline_box.id & SPAN_BOX != 0 { span_boxes += 1; }
    }
    (pill_boxes, span_boxes)
}

use super::indent::{ResolvedHanging, resolve_hanging, resolve_line_box, trim_line_layouts};
pub(crate) use super::indent::indent_px;

struct BreakSpec<'a> {
    blocks: &'a [crate::Block],
    code_block: crate::CodeBlockLayout,
    first_indent: f32,
    hanging: ResolvedHanging,
    line_layouts: &'a [LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    alignment: Alignment,
    alignment_options: AlignmentOptions,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
}

impl<'a> BreakSpec<'a> {
    #[allow(clippy::too_many_arguments)]
    fn resolve(
        shaped: &ShapedParagraph,
        text: &str,
        blocks: &'a [crate::Block],
        code_block: crate::CodeBlockLayout,
        text_indent: f32,
        hanging_indent: HangingIndent,
        line_layouts: &'a [LineLayout],
        font_size: f32,
        scale: f32,
        max_width: Option<f32>,
        wrap_anywhere: bool,
        alignment: Alignment,
        alignment_options: AlignmentOptions,
    ) -> Self {
        let line_layouts = trim_line_layouts(line_layouts);
        let first_indent = indent_px(text_indent, scale);
        let hanging = resolve_hanging(
            shaped, text, blocks, code_block, first_indent, hanging_indent, line_layouts,
            font_size, scale, max_width,
        );
        Self {
            blocks, code_block, first_indent, hanging, line_layouts, font_size, scale,
            max_width, alignment, alignment_options, wrap_anywhere, wrap_trailing_spaces: false,
        }
    }

    fn has_manual_hanging(&self) -> bool {
        !self.hanging.is_none() && (self.first_indent != 0.0 || self.hanging.uniform().is_none())
    }

    fn line_room(&self, para_idx: usize, line_in_para: usize, is_rtl: bool) -> (f32, f32, bool, f32) {
        let layout_max = self.max_width.unwrap_or(f32::MAX);
        let blk = self.blocks.get(para_idx).copied().unwrap_or(crate::Block::Paragraph);
        let digits = if blk == crate::Block::Code && self.code_block.line_numbers {
            if self.code_block.digits_override > 0 { self.code_block.digits_override } else { crate::code_run_digits(self.blocks, para_idx) }
        } else { 0 };
        let [indent, right_pad] = blk.pad_px_with(self.font_size, self.scale, self.code_block, digits);
        let key = (para_idx, line_in_para);
        let native_hang = self.first_indent == 0.0 && self.hanging.uniform().is_some();
        let (line_indent, extra_hang) = if native_hang {
            (if line_in_para > 0 { self.hanging.for_para(para_idx) } else { 0.0 }, 0.0)
        } else {
            (if key == (0, 0) { self.first_indent } else { 0.0 }, if line_in_para > 0 { self.hanging.for_para(para_idx) } else { 0.0 })
        };
        let (line_x, line_max, line_nowrap) = resolve_line_box(
            self.line_layouts, para_idx, line_in_para, indent, right_pad, extra_hang,
            is_rtl, self.scale, self.max_width, layout_max,
        );
        (line_x, line_max, line_nowrap, line_indent)
    }

    fn break_with_blocks(
        &self,
        scratch: &mut EngineScratch,
        target: &mut BrokenParagraph,
        shaped: Arc<ShapedParagraph>,
        mut caps: CapsMap,
        y_frac: f64,
        line_gaps: &[(usize, f64)],
    ) {
        let counts = count_fixup_boxes(&shaped);
        if self.max_width.is_none() || (counts.0 < 2 && counts.1 == 0) {
            count_line_break_pass();
            self.break_capped(scratch, target, shaped, &caps, None, y_frac, line_gaps);
            return;
        }
        self.break_with_blocks_fixup(scratch, target, shaped, counts, |dst| dst.extend_drain(&mut caps), y_frac, line_gaps);
    }

    fn break_with_blocks_fixup(
        &self, scratch: &mut EngineScratch, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>,
        (pill_boxes, span_boxes): (usize, usize), init_caps: impl FnOnce(&mut CapsMap), y_frac: f64, line_gaps: &[(usize, f64)],
    ) {
        pills::with_fixup_scratch(|fixup| {
            init_caps(&mut fixup.caps);
            for (ord, b) in shaped.inline_boxes.iter().enumerate() {
                fixup.box_meta.entry(b.inline_box.id).or_insert((b.inline_box.index, ord));
            }
            for _ in 0..=4 * (pill_boxes / 2 + span_boxes) {
                count_line_break_pass();
                self.break_capped(scratch, target, Arc::clone(&shaped), &fixup.caps, Some(&mut fixup.lines_meta), y_frac, line_gaps);
                if !pills::collect_misplaced_pills(target, self.wrap_anywhere, pill_boxes > 0, span_boxes > 0, fixup) {
                    return;
                }
            }
        });
    }

    fn break_capped(
        &self, scratch: &mut EngineScratch, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>,
        caps: &CapsMap, out: Option<&mut Vec<((usize, usize), f32)>>, y_frac: f64, line_gaps: &[(usize, f64)],
    ) {
        self.break_with_lookup(scratch, target, shaped, out, y_frac, line_gaps, |key| (caps.get(key), caps.set.get(&key).copied()));
    }

    fn break_pretty_slice(
        &self, scratch: &mut EngineScratch, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>,
        raw: &[((usize, usize), f32)], y_frac: f64, line_gaps: &[(usize, f64)],
    ) {
        debug_assert!(raw.windows(2).all(|w| w[0].0 <= w[1].0));
        let mut cur = 0_usize;
        self.break_with_lookup(scratch, target, shaped, None, y_frac, line_gaps, |key| (sorted_get_last(raw, &mut cur, key).map(LineCap::Width), None));
    }

    fn break_fit_slice(
        &self, scratch: &mut EngineScratch, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>,
        plan: &[((usize, usize), FitLine)], y_frac: f64, line_gaps: &[(usize, f64)],
    ) {
        debug_assert!(plan.windows(2).all(|w| w[0].0 <= w[1].0));
        let mut cur = 0_usize;
        self.break_with_lookup(scratch, target, shaped, None, y_frac, line_gaps, |key| {
            let entry = sorted_get_last(plan, &mut cur, key);
            (entry.map(|l| LineCap::Width(l.cap)), entry.map(|l| l.width))
        });
    }

    fn break_with_lookup(
        &self, scratch: &mut EngineScratch, target: &mut BrokenParagraph, shaped: Arc<ShapedParagraph>,
        mut out: Option<&mut Vec<((usize, usize), f32)>>, y_frac: f64, line_gaps: &[(usize, f64)],
        mut lookup: impl FnMut((usize, usize)) -> (Option<LineCap>, Option<f32>),
    ) {
        if let Some(out) = out.as_deref_mut() { out.clear(); }
        let is_rtl = shaped.base_level.is_rtl();
        let params = EngineBreakParams {
            max_width: self.max_width, alignment: self.alignment, alignment_options: self.alignment_options,
            y_frac, line_gaps, wrap_anywhere: self.wrap_anywhere, wrap_trailing_spaces: self.wrap_trailing_spaces, ..EngineBreakParams::default()
        };
        scratch.rebreak_into_with(target, shaped, &params, |para_idx, line_in_para| {
            let (line_x, line_max, line_nowrap, line_indent) = self.line_room(para_idx, line_in_para, is_rtl);
            let key = (para_idx, line_in_para);
            if let Some(out) = out.as_deref_mut() {
                let content_room = if line_nowrap { f32::MAX } else { self.max_width.map_or(f32::MAX, |_| (line_max - line_indent).max(1.0)) };
                out.push((key, content_room));
            }
            let (cap, set) = if line_nowrap { (None, None) } else { lookup(key) };
            match cap {
                Some(LineCap::Chars(n)) => LineConstraint {
                    line_x, break_max: line_max, align_width: self.max_width.map(|_| line_max),
                    indent: line_indent, char_cap: Some(n),
                },
                _ => {
                    let break_max = if line_nowrap { f32::MAX } else if let Some(LineCap::Width(c)) = cap { c + line_indent } else { line_max };
                    let align_width = if let Some(set) = set {
                        Some(line_indent + set)
                    } else if (line_nowrap || cap.is_some()) && self.max_width.is_some() {
                        Some(line_max)
                    } else {
                        None
                    };
                    LineConstraint { line_x, break_max, align_width, indent: line_indent, char_cap: None }
                }
            }
        });
    }
}

/// Breaks `shaped` directly into `target` at `max_width` and `align` (with optional `y_frac` and
/// `line_gaps`) without cloning Stage-1 arrays.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak_at_y_with_gaps(
    scratch: &mut EngineScratch,
    target: &mut BrokenParagraph,
    shaped: Arc<ShapedParagraph>,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
    align: Alignment,
    y_frac: f64,
    line_gaps: &[(usize, f64)],
) {
    let mut spec = BreakSpec::resolve(
        &shaped, text, blocks, code_block, text_indent, hanging_indent, line_layouts,
        font_size, scale, max_width, wrap_anywhere, align, AlignmentOptions::default(),
    );
    spec.wrap_trailing_spaces = wrap_trailing_spaces;
    let need_capped = !spec.line_layouts.is_empty()
        || blocks.iter().any(|&b| b != crate::Block::Paragraph)
        || !shaped.inline_boxes.is_empty()
        || spec.has_manual_hanging();
    if need_capped {
        spec.break_with_blocks(scratch, target, shaped, CapsMap::default(), y_frac, line_gaps);
    } else {
        let params = EngineBreakParams {
            max_width,
            alignment: align,
            alignment_options: AlignmentOptions::default(),
            y_frac,
            line_gaps,
            first_indent: spec.first_indent,
            hanging_indent: spec.hanging.uniform().unwrap_or(0.0),
            wrap_anywhere,
            wrap_trailing_spaces,
            ..EngineBreakParams::default()
        };
        scratch.rebreak_into(target, shaped, &params);
    }
}


/// Breaks `shaped` into `target`: handles total-fit directly on `ShapedParagraph` (no dummy
/// pre-break pass!), indented blocks + pills, pretty wrap, or fast single-pass greedy breaking.
#[allow(clippy::too_many_arguments)]
pub(crate) fn break_new(
    scratch: &mut EngineScratch,
    target: &mut BrokenParagraph,
    shaped: Arc<ShapedParagraph>,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &[LineLayout],
    indented: bool,
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    pretty: bool,
    no_wrap_ranges: &[(usize, usize)],
    fit: Option<f32>,
    align: Alignment,
) {
    break_new_with_trailing(
        scratch, target, shaped, text, blocks, code_block, text_indent, hanging_indent,
        line_layouts, indented, font_size, scale, max_width, wrap_anywhere, false, pretty,
        no_wrap_ranges, fit, align,
    );
}

/// Like [`break_new`], additionally honoring `wrap_trailing_spaces` (`white-space: break-spaces`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn break_new_with_trailing(
    scratch: &mut EngineScratch,
    target: &mut BrokenParagraph,
    shaped: Arc<ShapedParagraph>,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &[LineLayout],
    indented: bool,
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
    pretty: bool,
    no_wrap_ranges: &[(usize, usize)],
    fit: Option<f32>,
    align: Alignment,
) {
    let align_opts = super::justify::alignment(fit.is_some());
    let mut spec = BreakSpec::resolve(
        &shaped, text, blocks, code_block, text_indent, hanging_indent, line_layouts,
        font_size, scale, max_width, wrap_anywhere, align, align_opts,
    );
    spec.wrap_trailing_spaces = wrap_trailing_spaces;
    if let Some(base) = fit {
        let simple_fit = spec.line_layouts.is_empty()
            && blocks.iter().all(|&b| b == crate::Block::Paragraph)
            && shaped.inline_boxes.is_empty()
            && !spec.has_manual_hanging();
        if simple_fit {
            let params = EngineBreakParams {
                max_width,
                alignment: align,
                alignment_options: align_opts,
                first_indent: spec.first_indent,
                hanging_indent: spec.hanging.uniform().unwrap_or(0.0),
                wrap_anywhere,
                total_fit: Some((text, super::justify::config(base, no_wrap_ranges))),
                ..EngineBreakParams::default()
            };
            scratch.rebreak_into(target, shaped, &params);
            return;
        }
        let is_rtl = shaped.base_level.is_rtl();
        let room = |para: usize, first: bool| -> Option<f32> {
            let (_, line_max, nowrap, line_indent) = spec.line_room(para, usize::from(!first), is_rtl);
            (max_width.is_some() && !nowrap && line_max < f32::MAX * 0.5)
                .then_some((line_max - line_indent).max(1.0))
        };
        let plan = super::justify::plan(&shaped, text, no_wrap_ranges, base, room);
        let counts = count_fixup_boxes(&shaped);
        if max_width.is_some() && (counts.0 >= 2 || counts.1 > 0) {
            spec.break_with_blocks_fixup(scratch, target, shaped, counts, |c| c.load_fit(&plan), 0.0, &[]);
        } else {
            count_line_break_pass();
            spec.break_fit_slice(scratch, target, shaped, &plan, 0.0, &[]);
        }
        return;
    }
    if indented || !spec.line_layouts.is_empty() || spec.has_manual_hanging() {
        spec.break_with_blocks(scratch, target, Arc::clone(&shaped), CapsMap::default(), 0.0, &[]);
        if let (true, Some(width)) = (
            pretty
                && target.len() >= 2
                && spec.line_layouts.is_empty()
                && blocks.iter().all(|&b| b == crate::Block::Paragraph),
            max_width,
        ) {
            let counts = count_fixup_boxes(&shaped);
            if let Some(raw) = pretty_caps(target, text, no_wrap_ranges, font_size, scale, width, PrettyCaps::from_slice) {
                if counts.0 >= 2 || counts.1 > 0 {
                    spec.break_with_blocks_fixup(scratch, target, shaped, counts, |c| c.load_pretty(raw.as_slice()), 0.0, &[]);
                } else {
                    count_line_break_pass();
                    spec.break_pretty_slice(scratch, target, shaped, raw.as_slice(), 0.0, &[]);
                }
            }
        }
        return;
    }
    let params = EngineBreakParams {
        max_width,
        alignment: align,
        alignment_options: align_opts,
        first_indent: spec.first_indent,
        hanging_indent: spec.hanging.uniform().unwrap_or(0.0),
        wrap_anywhere,
        wrap_trailing_spaces,
        ..EngineBreakParams::default()
    };
    scratch.rebreak_into(target, Arc::clone(&shaped), &params);
    if let (true, Some(width)) = (pretty && target.len() >= 2, max_width) {
        if let Some(raw) = pretty_caps(target, text, no_wrap_ranges, font_size, scale, width, PrettyCaps::from_slice) {
            BreakSpec { blocks: &[], code_block: crate::CodeBlockLayout::DEFAULT, line_layouts: &[], ..spec }
                .break_pretty_slice(scratch, target, shaped, raw.as_slice(), 0.0, &[]);
        }
    }
}

fn pretty_caps<R>(
    target: &BrokenParagraph, text: &str, no_wrap_ranges: &[(usize, usize)],
    font_size: f32, scale: f32, width: f32, map: impl FnOnce(&[((usize, usize), f32)]) -> R,
) -> Option<R> {
    super::pretty::with_caps(target, text, no_wrap_ranges, font_size, scale, width, |raw| (!raw.is_empty()).then(|| map(raw)))
}

/// Applies `text-wrap-style: pretty` line caps to an already-greedily-broken plain (unindented,
/// non-justified, single-paragraph) `target` when it spans at least two lines and
/// `pretty::with_caps` requests a rebreak.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_plain_pretty(
    scratch: &mut EngineScratch,
    target: &mut BrokenParagraph,
    text: &str,
    font_size: f32,
    scale: f32,
    max_width: f32,
    wrap_anywhere: bool,
    alignment: Alignment,
) {
    if target.len() < 2 {
        return;
    }
    let Some(raw) = pretty_caps(target, text, &[], font_size, scale, max_width, PrettyCaps::from_slice) else {
        return;
    };
    let shaped = Arc::clone(&target.shaped);
    let spec = BreakSpec {
        blocks: &[],
        code_block: crate::CodeBlockLayout::DEFAULT,
        first_indent: 0.0,
        hanging: ResolvedHanging::None,
        line_layouts: &[],
        font_size,
        scale,
        max_width: Some(max_width),
        alignment,
        alignment_options: super::justify::alignment(false),
        wrap_anywhere,
        wrap_trailing_spaces: false,
    };
    spec.break_pretty_slice(scratch, target, shaped, raw.as_slice(), 0.0, &[]);
}

/// Re-breaks `l` in place if uniquely owned (`Rc::strong_count == 1`), else pops a recycled
/// [`BrokenParagraph`] from `layouts` and shares `Arc::clone(&l.shaped)` with zero Stage-1 copies.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rebreak_rc_at_y_with_gaps(
    scratch: &mut EngineScratch,
    layouts: &mut Cache<Rc<BrokenParagraph>>,
    l: &mut Rc<BrokenParagraph>,
    text: &str,
    blocks: &[crate::Block],
    code_block: crate::CodeBlockLayout,
    text_indent: f32,
    hanging_indent: HangingIndent,
    line_layouts: &[LineLayout],
    font_size: f32,
    scale: f32,
    max_width: Option<f32>,
    wrap_anywhere: bool,
    wrap_trailing_spaces: bool,
    align: Alignment,
    y_frac: f64,
    line_gaps: &[(usize, f64)],
) {
    let shaped = Arc::clone(&l.shaped);
    let redacted = l.redacted.get();
    if Rc::get_mut(l).is_none() {
        *l = if redacted {
            Rc::new(BrokenParagraph::default())
        } else {
            layouts.take_recycled(text.len(), false).0
        };
    }
    let target = Rc::get_mut(l).expect("exclusive BrokenParagraph");
    target.redacted.set(redacted);
    rebreak_at_y_with_gaps(
        scratch, target, shaped, text, blocks, code_block, text_indent, hanging_indent,
        line_layouts, font_size, scale, max_width, wrap_anywhere, wrap_trailing_spaces, align, y_frac, line_gaps,
    );
}
#[cfg(test)]
#[path = "text_indent_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "line_break_tests.rs"]
mod line_break_tests;

#[cfg(test)]
#[path = "wrap_trailing_spaces_tests.rs"]
mod wrap_trailing_spaces_tests;

#[cfg(test)]
#[path = "line_break/pretty_caps_tests.rs"]
mod pretty_caps_tests;
