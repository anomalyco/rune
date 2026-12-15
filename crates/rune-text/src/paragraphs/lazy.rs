//! A long paste's lines that wait to be shaped: printable ASCII measured once per style, the
//! records that wait at their exact heights, and the fill that shapes them a few a frame, taking
//! a run apart where it shapes.
use std::hash::{Hash, Hasher};

use super::*;

mod content;
pub(super) use content::{LazyContent, MAX_SPLICE_INSERT};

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
    pub(super) ascii: Rc<AsciiLine>,
    /// `(owner_id, shaped_bytes, shaped_count)` for O(1) `cache_cost` updates while `owner_id`
    /// matches the owning [`ParagraphLayout::id`].
    pub(super) cost_stats: (types::ParagraphLayoutId, usize, usize),
    /// `(owner_id, waiting_record_count)` for O(1) waiting-record tracking across splices and
    /// fills while `owner_id` matches the owning [`ParagraphLayout::id`].
    pub(super) waiting_stats: (types::ParagraphLayoutId, usize),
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
            && &*self.element_features == spec.element_features
            && (!spec.by_line || self.ascii.fixed_pitch)
    }
}

/// Advances vertical cursor `y` across `lines` waiting lines of height `line_h`, matching
/// repeated `f64` addition bit-for-bit while short-circuiting to O(1) multiplication on exact
/// integer heights below `2^52`.
#[inline]
pub(super) fn advance_waiting_y(mut y: f64, lines: u32, line_h: f32) -> f64 {
    let h = f64::from(line_h);
    if h.fract() == 0.0
        && y.fract() == 0.0
        && y + f64::from(lines) * h < 4_503_599_627_370_496.0
    {
        return y + f64::from(lines) * h;
    }
    for _ in 0..lines {
        y += h;
    }
    y
}

/// One line of printable ASCII in a style: each character's advance and the line's height
/// (device px), read from one shaped line, and an empty layout to stand in for a paragraph not
/// shaped yet.
#[doc(hidden)]
pub struct AsciiLine {
    pub advance: [f32; 95],
    /// The widest character's advance: a line this many times its length that fits needs no sum.
    pub(crate) widest: f32,
    pub height: f32,
    /// True when every printable ASCII character has the same advance (a fixed-pitch face).
    pub fixed_pitch: bool,
    pub(super) empty: Rc<BrokenParagraph>,
}

/// Whether every byte of `s` is printable ASCII (`0x20..0x7f`), eight at a time.
pub(super) fn printable(s: &[u8]) -> bool {
    let (chunks, rem) = s.as_chunks::<8>();
    for &c in chunks {
        let w = u64::from_le_bytes(c);
        // A byte under 0x20 borrows when 0x20 is taken from it; one at or over 0x7f has its top
        // bit set once 1 is added to it.
        let low = w.wrapping_sub(0x2020_2020_2020_2020) & !w;
        let high = w.wrapping_add(0x0101_0101_0101_0101) | w;
        if (low | high) & 0x8080_8080_8080_8080 != 0 { return false; }
    }
    rem.iter().all(|b| (0x20..0x7f).contains(b))
}

impl AsciiLine {
    /// Whether an ASCII line of summed or bounded advance `width` still fits on one line at
    /// `max_width` with headroom for kerning and ligatures.
    #[inline]
    pub(super) fn fits_one_line(width: f32, max_width: Option<f32>) -> bool {
        width.is_finite() && width >= 0.0 && max_width.is_none_or(|m| width * 1.03 + 2.0 <= m)
    }

    /// `words`' height and width when they're printable ASCII that fits on one line at
    /// `max_width`, with room to spare for what kerning and ligatures do to the sum. A line no
    /// wider than `floor` however wide its characters (a wider line beside it, whose width only
    /// a maximum reads) reports `floor`, summing none of them. With `printable_known`, `words`
    /// are known to be printable ASCII already (a line keying read once).
    pub(super) fn one_line(&self, words: &str, max_width: Option<f32>, floor: f32, printable_known: bool) -> Option<(f32, f32)> {
        let bound = words.len() as f32 * self.widest;
        if bound <= floor && Self::fits_one_line(bound, max_width) && (printable_known || printable(words.as_bytes())) {
            return Some((self.height, floor));
        }
        let mut w = 0.0f32;
        for b in words.bytes() {
            if !(0x20..0x7f).contains(&b) { return None; }
            w += self.advance[(b - 0x20) as usize];
        }
        Self::fits_one_line(w, max_width).then_some((self.height, w))
    }

    /// Whether `max_width` is a genuine min-content probe (`Some(0.0)`): no line it breaks there
    /// is shown. Positive definite widths that cannot prove a single-line fit must break eagerly.
    pub(super) fn narrow(&self, max_width: Option<f32>) -> bool {
        max_width == Some(0.0)
    }

    /// `words` broken at their narrowest, estimated: a line per space-separated word, as wide as
    /// the widest. Only a min-content measure asks, for the width. A word no wider than `floor`
    /// however wide its characters isn't summed, as `one_line` doesn't.
    pub(super) fn narrowest(&self, words: &str, floor: f32) -> Option<(f32, f32)> {
        let b = words.as_bytes();
        let (mut lines, mut widest, mut start) = (0usize, floor, 0usize);
        let mut word = |s: usize, e: usize| {
            if e == s { return; }
            lines += 1;
            if (e - s) as f32 * self.widest > widest {
                widest = widest.max(b[s..e].iter().map(|&c| self.advance[(c - 0x20) as usize]).sum());
            }
        };
        // Eight bytes at a time: whether all are printable, and where the spaces are.
        let (chunks, rem) = b.as_chunks::<8>();
        let mut at = 0;
        for &c in chunks {
            let w = u64::from_le_bytes(c);
            let (low, high) = (w.wrapping_sub(0x2020_2020_2020_2020) & !w, w.wrapping_add(0x0101_0101_0101_0101) | w);
            if (low | high) & 0x8080_8080_8080_8080 != 0 { return None; }
            // A space is a zero byte of `w ^ 0x20..`, flagged exactly (no borrow between bytes).
            let x = w ^ 0x2020_2020_2020_2020;
            let mut spaces = !((x & 0x7f7f_7f7f_7f7f_7f7f).wrapping_add(0x7f7f_7f7f_7f7f_7f7f) | x | 0x7f7f_7f7f_7f7f_7f7f);
            while spaces != 0 {
                let j = at + (spaces.trailing_zeros() / 8) as usize;
                word(start, j);
                start = j + 1;
                spaces &= spaces - 1;
            }
            at += 8;
        }
        for (k, &c) in rem.iter().enumerate() {
            if !(0x20..0x7f).contains(&c) { return None; }
            if c == b' ' {
                word(start, at + k);
                start = at + k + 1;
            }
        }
        word(start, b.len());
        Some((self.height * lines.max(1) as f32, widest))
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
}

struct FillOutcome {
    moved: bool,
    left: bool,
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
    /// Find can ask for a range before the field paints. Resolve just the waiting lines
    /// intersecting each mark, including marks that cross a packed run's boundary.
    #[doc(hidden)]
    pub fn prepare_highlights(&mut self, laid: &mut Rc<ParagraphLayout>, marks: &[crate::TextHighlight]) {
        for m in marks {
            let Some(lazy) = &laid.lazy else { break };
            let row = |p: Piece<'_>, byte: usize| {
                let at = byte.clamp(p.start, p.end);
                let lines = lazy.content.count_newlines_in(p.start..at);
                p.y + (lines as f32 + 0.5) * lazy.ascii.height
            };
            let rows = if m.is_caret() {
                let at = (m.start as usize).min(lazy.content.len());
                let p = laid.piece_at(at);
                if p.shaped { continue; }
                let y = row(p, at);
                (y, y)
            } else {
                let end = (m.end as usize).min(lazy.content.len());
                let start = m.start as usize;
                if start >= end { continue; }
                let mut waiting = laid.paragraph_window(start, end).filter(|p| !p.shaped);
                let Some(first) = waiting.next() else { continue };
                let last = waiting.last().unwrap_or(first);
                (row(first, start), row(last, end - 1))
            };
            if let Some(moved) = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, 0.0)
                && moved
            {
                let _ = self.fill_paragraphs_in_place(laid, std::time::Duration::MAX, rows, f32::INFINITY);
            }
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
            if self.family_features_hash != 0 {
                self.family_features_hash.hash(&mut h);
            }
            h.finish()
        };
        if let Some(m) = self.ascii.get(&key) { return m.clone(); }
        let sample: String = (0x21u8..0x7f).flat_map(|b| [b as char, ' ']).collect();
        let base_in = TextInput { wrap_anywhere, element_features, dir: TextDir::Fixed(Flow::Ltr), ..TextInput::plain("", &[], style) };
        let l = self.layout_input(&TextInput { content: &sample, ..base_in }, scale, None, Alignment::Start, Keep::Owned);
        let empty = self.layout_input(&base_in, scale, None, Alignment::Start, Keep::Owned);
        let measured = (|| {
            let line = l.lines().next().filter(|_| l.lines().count() == 1)?;
            let mut runs = line.runs();
            let run = runs.next().filter(|_| runs.next().is_none())?;
            let mut advance = [f32::NAN; 95];
            for cluster in run.clusters() {
                let r = cluster.text_range();
                let b = *sample.as_bytes().get(r.start)?;
                if r.len() != 1 || !(0x20..0x7f).contains(&b) { return None; }
                advance[(b - 0x20) as usize] = cluster.advance();
            }
            advance.iter().all(|a| a.is_finite()).then(|| {
                let (widest, narrowest) = (advance.iter().copied().fold(0.0, f32::max), advance.iter().copied().fold(f32::INFINITY, f32::min));
                Rc::new(AsciiLine { advance, widest, height: l.height(), fixed_pitch: (widest - narrowest).abs() <= 1e-4, empty })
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
            return None;
        }
        let mut lazy = laid.lazy.clone()?;
        let cache_key = lazy.cache_key;
        let mut paragraphs = (*laid.paragraphs).clone();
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
            primary_face: laid.keyed.as_ref().and_then(|k| k.primary_face),
        };
        let out = self.fill_paragraphs_core(&mut paragraphs, &lazy, meta, budget, rows, reach);
        let new_id = types::ParagraphLayoutId::next();
        let mut raw_built = laid.with_filled(
            new_id,
            paragraphs,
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
        if laid.shaped_epoch.get() != self.shaped_epoch {
            return None;
        }
        let cache_key = laid.lazy.as_ref()?.cache_key;
        let in_cache = self
            .paragraphs
            .get(&cache_key)
            .is_some_and(|e| Rc::ptr_eq(&e.value, laid));
        let in_last = self
            .last_paragraphs
            .as_ref()
            .is_some_and(|l| Rc::ptr_eq(l, laid));
        let expected_refs = 1 + usize::from(in_cache) + usize::from(in_last);
        if Rc::strong_count(laid) != expected_refs || Rc::weak_count(laid) != 0 {
            let (built, moved) = self.fill_paragraphs(laid, budget, rows, reach)?;
            *laid = built;
            return Some(moved);
        }
        if in_last {
            self.last_paragraphs = None;
        }
        let promoted = if in_cache {
            self.paragraphs.remove_for_inplace(&cache_key).as_ref().is_some_and(Entry::is_promoted)
        } else {
            self.paragraphs.get(&cache_key).is_some_and(Entry::is_promoted)
        };
        let pl = Rc::get_mut(laid).expect("verified sole Rc owner");
        let mut lazy = pl.lazy.take().expect("checked lazy present");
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
            primary_face: pl.keyed.as_ref().and_then(|k| k.primary_face),
        };
        let out = self.fill_paragraphs_core(Rc::make_mut(&mut pl.paragraphs), &lazy, meta, budget, rows, reach);
        let new_id = types::ParagraphLayoutId::next();
        pl.id = new_id;
        pl.width = out.width_top2.max;
        pl.full_width = out.full_width_top2.max;
        pl.height = out.height;
        pl.shaped_epoch.set(self.shaped_epoch);
        if let Some(k) = pl.keyed.as_mut() {
            k.set_metrics(out.width_top2, out.full_width_top2, out.exact_int_y);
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
        Some(out.moved)
    }

    fn fill_paragraphs_core(
        &mut self,
        paragraphs: &mut Vec<Paragraph>,
        lazy: &Lazy,
        meta: FillMeta<'_>,
        budget: std::time::Duration,
        rows: (f32, f32),
        reach: f32,
    ) -> FillOutcome {
        // The crate's clock: the standard library's has none in a browser, and panics there.
        let start = rune_core::time::now();
        let distance = |p: &Paragraph| {
            if p.y + p.height >= rows.0 && p.y <= rows.1 {
                0.0
            } else {
                (rows.0 - p.y - p.height).max(p.y - rows.1)
            }
        };
        let mut mid = paragraphs.partition_point(|p| p.y + p.height < rows.0);
        let mut fwd = paragraphs[mid..]
            .iter()
            .position(|p| !p.is_shaped())
            .map(|i| mid + i);
        let mut bwd = paragraphs[..mid].iter().rposition(|p| !p.is_shaped());
        let mut stats = (lazy.cost_stats.0 == meta.old_id)
            .then_some((lazy.cost_stats.1, lazy.cost_stats.2));
        let mut waiting_records = (lazy.waiting_stats.0 == meta.old_id)
            .then_some(lazy.waiting_stats.1);
        let (mut w_top2, mut fw_top2, prev_exact_int_y) = match meta.prev_metrics {
            Some((wt, fwt, ex)) => (Some(wt), Some(fwt), ex),
            None => (None, None, false),
        };
        let (mut moved, mut shaped_any, mut all_single_line) = (false, false, true);
        let mut unclean_added = 0u32;
        let can_mark_clean = !meta.has_widgets && meta.text_indent == 0.0 && meta.line_layouts.is_empty() && self.script_fallbacks.is_empty() && !self.has_measurer();
        let can_share_fill = !meta.has_widgets && meta.hanging_indent.is_none() && !lazy.byte_order;
        let mut reuse_slots: [Option<FillReuseSlot>; 4] = [const { None }; 4];
        loop {
            if shaped_any && start.elapsed() >= budget { break; }
            let k = match (fwd, bwd) {
                (Some(u), Some(d)) => if distance(&paragraphs[u]) <= distance(&paragraphs[d]) { u } else { d },
                (Some(k), None) | (None, Some(k)) => k,
                (None, None) => break,
            };
            if distance(&paragraphs[k]) > reach { break; }
            if paragraphs[k].is_run() {
                let old_widths = paragraphs[k].widths;
                let lines = split_run(lazy, meta.max_width, paragraphs, k, rows);
                let added = lines.len();
                debug_assert!(added >= 1);
                update_top2_for_replace(&mut w_top2, old_widths[0], lines.iter().map(|q| q.widths[0]));
                update_top2_for_replace(&mut fw_top2, old_widths[1], lines.iter().map(|q| q.widths[1]));
                types::reserve_paragraph_growth(paragraphs, added.saturating_sub(1));
                paragraphs.splice(k..k + 1, lines);
                let delta = added - 1;
                if let Some(wr) = &mut waiting_records { *wr += delta; }
                if k < mid {
                    mid += delta;
                    if let Some(u) = &mut fwd { *u += delta; }
                    bwd = Some(k + delta);
                } else if k > mid {
                    fwd = Some(k);
                } else {
                    let rel = paragraphs[k..k + added].partition_point(|p| p.y + p.height < rows.0);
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
            let p = &mut paragraphs[k];
            let (ps, pe) = (p.start_byte(), p.end_byte());
            let old_widths = p.widths;
            let words = lazy.content.slice(ps..pe);
            let spans: Vec<Span> = if lazy.spans.is_empty() {
                Vec::new()
            } else {
                spans_in(&lazy.spans, ps, pe, &[], lazy.disjoint_spans).collect()
            };
            let row_shareable = can_share_fill && para_indent == 0.0 && para_ll.is_empty() && ps < pe && pe - ps <= 256;
            let slot_idx = (p.key as usize) & 3;
            let hit = if row_shareable && spans.is_empty() {
                reuse_slots[slot_idx]
                    .as_ref()
                    .filter(|slot| {
                        slot.key == p.key
                            && (slot.end - slot.start) as usize == pe - ps
                            && slot.flow == p.flow()
                            && lazy.content.slice(slot.start as usize..slot.end as usize) == words
                    })
                    .map(|slot| (slot.height, slot.widths, slot.base_clean, Rc::clone(&slot.layout)))
            } else {
                None
            };
            let (new_height, new_widths, base_clean, l) = if let Some(reused) = hit {
                reused
            } else {
                let dir = if lazy.byte_order { TextDir::ByteOrder } else { TextDir::Fixed(p.flow()) };
                let para_in = TextInput { shape_key: Some(p.key), text_indent: para_indent, hanging_indent: meta.hanging_indent, line_layouts: para_ll, element_features: &lazy.element_features, mono_tab_columns: lazy.mono_tab_columns, wrap_anywhere: lazy.wrap_anywhere, dir, ..TextInput::plain(&words, &spans, lazy.style) };
                let l = self.layout_input(&para_in, lazy.scale, meta.max_width, meta.align, Keep::Owned);
                let new_height = l.height();
                let new_widths = [l.width(), l.full_width()];
                let single_line = l.len() <= 1;
                all_single_line &= single_line;
                let base_clean = meta.primary_face.is_some_and(|pf| {
                    fallback_retain::is_paragraph_base_clean(&l, &words, pf, can_mark_clean && spans.is_empty())
                });
                if let Some((sb, sc)) = &mut stats {
                    *sb += pe - ps;
                    *sc += 1;
                }
                if row_shareable && spans.is_empty() && single_line {
                    reuse_slots[slot_idx] = Some(FillReuseSlot {
                        key: p.key,
                        start: p.start,
                        end: p.end,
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
            (p.height, p.widths, p.layout) = (new_height, new_widths, l);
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
        let left = fwd.is_some() || bwd.is_some();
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
            for (k, p) in paragraphs.iter_mut().enumerate() {
                let shaped = p.is_shaped();
                let want_frac = if shaped && p.layout.len() > 1 { (y - y.floor()) as f32 } else { 0.0 };
                if shaped && (want_frac - p.y_frac).abs() > 1e-5 {
                    let para_indent = if k == 0 { meta.text_indent } else { 0.0 };
                    let words = lazy.content.slice(p.start_byte()..p.end_byte());
                    let para_ll = meta.line_layouts.get(k).map_or(&[][..], std::slice::from_ref);
                    line_break::rebreak_rc_at_y_with_gaps(&mut self.engine_scratch, &mut self.layouts, &mut p.layout, &words, &[], crate::CodeBlockLayout::DEFAULT, para_indent, meta.hanging_indent, para_ll, lazy.style.size, lazy.scale, meta.max_width, lazy.wrap_anywhere, meta.align, f64::from(want_frac), &[]);
                    crate::layout::id::stamp(&p.layout);
                    (p.height, p.widths) = (p.layout.height(), [p.layout.width(), p.layout.full_width()]);
                }
                p.y = if want_frac != 0.0 { y.floor() as f32 } else { y.round() as f32 };
                p.y_frac = want_frac;
                p.line_offset = line_offset;
                line_offset = line_offset.saturating_add(flow::para_visual_lines(p).min(u32::MAX as usize) as u32);
                if shaped {
                    exact_int &= p.height.fract() == 0.0;
                    y += f64::from(p.height);
                } else {
                    exact_int &= lazy.ascii.height.fract() == 0.0 && p.height.fract() == 0.0;
                    y = advance_waiting_y(y, p.lines, lazy.ascii.height);
                }
                wt.push(p.widths[0]);
                fwt.push(p.widths[1]);
            }
            let total_h = y as f32;
            exact_int &= total_h < 16_777_216.0;
            (total_h, wt, fwt, exact_int)
        };
        FillOutcome { moved, left, height, width_top2, full_width_top2, exact_int_y, stats, waiting_records, unclean_added }
    }
}

/// How many lines a fill takes out of a run at once, at least: those it shapes next and the rows
/// around them. The rest stay runs, so the frames after a long paste hold a few records, not one
/// per line.
const SPLIT_LINES: usize = 64;

/// Run `k` taken apart where `rows` meet it, or at its end nearest them: its lines there as
/// waiting paragraphs of their own, keyed as `key_paragraphs` keys a line, between the runs its
/// lines before and after them stay, each as wide as its widest line.
fn split_run(lazy: &Lazy, max_width: Option<f32>, paragraphs: &[Paragraph], k: usize, rows: (f32, f32)) -> Vec<Paragraph> {
    let r = &paragraphs[k];
    let (n, h) = (r.lines as usize, lazy.ascii.height);
    let pick = |y: f32| ((f64::from(y) - f64::from(r.y)) / f64::from(h)).floor().clamp(0.0, n as f64) as usize;
    let (top, bottom) = (pick(rows.0), (pick(rows.1) + 1).min(n));
    let room = SPLIT_LINES.saturating_sub(bottom.saturating_sub(top)).div_ceil(2);
    let a = top.saturating_sub(room).min(n.saturating_sub(SPLIT_LINES));
    let b = (bottom + room).max(a + SPLIT_LINES).min(n);
    let mut out = Vec::with_capacity(b - a + 2);
    let mut flow = k.checked_sub(1).map_or(lazy.start_flow, |i| paragraphs[i].flow());
    let mut y = f64::from(r.y);
    let mut line_offset = r.line_offset;
    // The run gathered before `a` or after `b`: its first byte, its lines and its widest line's width.
    let mut run: Option<(usize, u32, f32)> = None;
    let (r_start, r_end) = (r.start_byte(), r.end_byte());
    let run_slice = lazy.content.slice(r_start..r_end);
    let run_str: &str = &run_slice;
    let mut at = r_start;
    for (j, raw) in run_str.split('\n').enumerate() {
        let raw_len = raw.len();
        let words = if at + raw_len < r_end { raw.strip_suffix('\r').unwrap_or(raw) } else { raw };
        let (s, e) = (at, at + words.len());
        at += raw_len + 1;
        // Printable ASCII, as every line of a run is: its letters are its strong characters.
        flow = lazy.forced.or_else(|| words.bytes().any(|c| c.is_ascii_alphabetic()).then_some(Flow::Ltr)).unwrap_or(flow);
        if j < a || j >= b {
            let floor = run.map_or(0.0, |g| g.2);
            let w = lazy.ascii.one_line(words, max_width, floor, true).map_or(floor, |(_, w)| w);
            let (start, lines, widest) = run.map_or((s, 1, w), |(start, lines, widest)| (start, lines + 1, widest.max(w)));
            run = Some((start, lines, widest));
            if j + 1 == a || j + 1 == n {
                run = None;
                let key = keying::run_key_words(&run_str[start - r_start..e - r_start], start, e, lazy.style_key, flow, lines, &lazy.spans, lazy.disjoint_spans);
                let height = (f64::from(lines) * f64::from(h)) as f32;
                out.push(Paragraph::waiting_record(start, e, y, height, widest, key, None, r.layout.clone(), lines, line_offset, flow, true));
                line_offset = line_offset.saturating_add(lines);
                y = advance_waiting_y(y, lines, h);
            }
            continue;
        }
        let mut hs = hash::KeyHasher::default();
        (words, lazy.style_key, flow == Flow::Rtl, Block::Paragraph).hash(&mut hs);
        keying::hash_layout_spans(&lazy.spans, s, e, &[], lazy.disjoint_spans, &mut hs);
        let (height, w) = lazy.ascii.one_line(words, max_width, 0.0, true).unwrap_or((h, 0.0));
        out.push(Paragraph::waiting_record(s, e, y, height, w, hs.finish(), None, r.layout.clone(), 1, line_offset, flow, false));
        line_offset = line_offset.saturating_add(1);
        y += f64::from(height);
    }
    out
}