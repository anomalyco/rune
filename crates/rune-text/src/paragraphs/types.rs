//! Paragraph layout types, piece slices, and content-to-shaped byte mapping.

use super::*;

mod piece;
mod pool;
mod shifts;
pub(super) use piece::{inside, move_line_columns, no_wrap_ranges_in, pills_in, shaped, span_boxes_in, span_styles_in, spans_in};
#[cfg(test)]
pub(crate) use pool::clear_paragraph_vec_pool;
pub(super) use pool::{recycle_paragraph_vec, reserve_paragraph_growth, take_paragraph_vec};
pub use shifts::{ResolvedParagraph, ResolvedParagraphs};
pub(super) use shifts::{SAFE_F32_MONO_LIMIT, ShiftCursor, ShiftDelta, ShiftTable, fill_anchor, fill_band, materialize_prefix, pick_in_fill_band};

/// A text node's layout: one paragraph layout, a multi-column flow over one layout, or a
/// by-paragraph field's stack of them.
#[derive(Clone)]
pub enum TextLayout {
    Single(Rc<BrokenParagraph>),
    Columns(Rc<crate::ColumnLayout>),
    Paragraphs(Rc<ParagraphLayout>),
    Custom(Rc<crate::CustomTextLayout>),
}

impl TextLayout {
    /// The one layout, when it is a single-column layout.
    pub fn single(&self) -> Option<&Rc<BrokenParagraph>> {
        match self {
            TextLayout::Single(l) => Some(l),
            TextLayout::Columns(_) | TextLayout::Paragraphs(_) | TextLayout::Custom(_) => None,
        }
    }

    /// The multi-column layout, when this text flows across columns.
    pub fn columns(&self) -> Option<&Rc<crate::ColumnLayout>> {
        match self {
            TextLayout::Columns(c) => Some(c),
            TextLayout::Single(_) | TextLayout::Paragraphs(_) | TextLayout::Custom(_) => None,
        }
    }

    /// The provider-measured text geometry, when laid out by a [`crate::TextMeasurer`].
    pub fn custom(&self) -> Option<&crate::MeasuredText> {
        match self {
            TextLayout::Custom(c) => Some(&c.measured),
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Paragraphs(_) => None,
        }
    }

    pub fn view(&self) -> TextFlow<'_> {
        match self {
            TextLayout::Single(l) => TextFlow::Single(l),
            TextLayout::Columns(c) => TextFlow::Columns(c),
            TextLayout::Paragraphs(p) => TextFlow::Paragraphs(p),
            TextLayout::Custom(c) => TextFlow::Custom(c),
        }
    }

    /// Which layout it is, for telling a changed one apart.
    pub fn address(&self) -> usize {
        match self {
            TextLayout::Single(l) => Rc::as_ptr(l).addr(),
            TextLayout::Columns(c) => Rc::as_ptr(c).addr(),
            TextLayout::Paragraphs(p) => Rc::as_ptr(p).addr(),
            TextLayout::Custom(c) => Rc::as_ptr(c).addr(),
        }
    }

    pub fn content_key(&self) -> Option<u64> {
        match self {
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => None,
            TextLayout::Paragraphs(p) => Some(p.whole),
        }
    }

    /// Proven span classification recorded on this layout when laid out by paragraph.
    pub fn span_proof(&self) -> Option<SpanProof> {
        match self {
            TextLayout::Single(_) | TextLayout::Columns(_) | TextLayout::Custom(_) => None,
            TextLayout::Paragraphs(p) => Some(p.span_proof),
        }
    }
}

/// A full-width block widget reserved after a visual line in a [`ParagraphLayout`], in device px.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PlacedLineWidget {
    /// Direct child ordinal on the text element (`El::line_widget`).
    pub child: u32,
    /// Top of the reserved gap in layout device px relative to the text origin.
    pub y: f32,
    /// Height of the reserved gap in layout device px.
    pub height: f32,
}

#[cfg(test)]
thread_local! {
    static TOP2_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static CACHE_COST_SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[inline] fn note_top2_scan() { #[cfg(test)] TOP2_SCANS.with(|c| c.set(c.get().saturating_add(1))); }
#[cfg(test)] pub(super) fn take_top2_scans() -> usize { TOP2_SCANS.with(|c| c.replace(0)) }
#[inline] fn note_cache_cost_scan() { #[cfg(test)] CACHE_COST_SCANS.with(|c| c.set(c.get().saturating_add(1))); }
#[cfg(test)] pub(super) fn take_cache_cost_scans() -> usize { CACHE_COST_SCANS.with(|c| c.replace(0)) }

/// Top-two paragraph width summary (`max`, strictly narrower `second`, and `max_count` holders of
/// `max`) so shrinking the widest paragraph on Backspace resolves the new document max in O(1)
/// without scanning every paragraph.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct Top2Width {
    pub(crate) max: f32,
    pub(crate) second: f32,
    pub(crate) max_count: u32,
}

impl Top2Width {
    #[inline]
    pub(crate) fn push(&mut self, w: f32) {
        if w > self.max {
            self.second = self.max;
            self.max = w;
            self.max_count = 1;
        } else if w == self.max {
            self.max_count = self.max_count.saturating_add(1);
        } else if w > self.second {
            self.second = w;
        }
    }

    pub(super) fn scan_paragraphs_uncounted(paragraphs: &[Paragraph]) -> (Self, Self) {
        let (mut w, mut fw) = (Self::default(), Self::default());
        for p in paragraphs {
            w.push(p.widths[0]);
            fw.push(p.widths[1]);
        }
        (w, fw)
    }

    pub(super) fn scan_paragraphs(paragraphs: &[Paragraph]) -> (Self, Self) { note_top2_scan(); Self::scan_paragraphs_uncounted(paragraphs) }

    pub(crate) fn try_update(
        self,
        old_max_hits: u32,
        old_touched_second: bool,
        new_mid: Self,
    ) -> Option<Self> {
        if self.max_count == u32::MAX {
            return None;
        }
        if self.max == 0.0 {
            return if new_mid.max > 0.0 { Some(new_mid) } else { None };
        }
        let rem_max_count = self.max_count.checked_sub(old_max_hits)?;
        if rem_max_count > 0 {
            if !old_touched_second {
                let mut out = Self {
                    max: self.max,
                    second: self.second,
                    max_count: rem_max_count,
                };
                if new_mid.max_count > 0 {
                    if new_mid.max > out.max {
                        out.second = out.max.max(new_mid.second);
                        out.max = new_mid.max;
                        out.max_count = new_mid.max_count;
                    } else if new_mid.max == out.max {
                        out.max_count = out.max_count.saturating_add(new_mid.max_count);
                        if new_mid.second > out.second {
                            out.second = new_mid.second;
                        }
                    } else if new_mid.max > out.second {
                        out.second = new_mid.max;
                    }
                }
                return Some(out);
            }
            if new_mid.max_count > 0 {
                if new_mid.max > self.max {
                    return Some(Self {
                        max: new_mid.max,
                        second: self.max.max(new_mid.second),
                        max_count: new_mid.max_count,
                    });
                }
                if new_mid.max < self.max && new_mid.max >= self.second {
                    return Some(Self {
                        max: self.max,
                        second: new_mid.max,
                        max_count: rem_max_count,
                    });
                }
                if new_mid.max == self.max && new_mid.second >= self.second {
                    return Some(Self {
                        max: self.max,
                        second: new_mid.second,
                        max_count: rem_max_count.saturating_add(new_mid.max_count),
                    });
                }
            }
            return None;
        }
        if !old_touched_second && new_mid.max_count > 0 && new_mid.max > self.second {
            return Some(Self {
                max: new_mid.max,
                second: self.second.max(new_mid.second),
                max_count: new_mid.max_count,
            });
        }
        None
    }
}

/// Process-monotonic non-zero identity of a [`ParagraphLayout`], preventing heap-address ABA
/// across commits without pinning an `Rc` in per-commit scratch buffers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(super) struct ParagraphLayoutId(std::num::NonZeroU64);

impl ParagraphLayoutId {
    /// Allocates the next non-zero process-wide id.
    pub(super) fn next() -> Self {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
        let raw = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let nz = std::num::NonZeroU64::new(raw).unwrap_or_else(|| {
            let retry = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            std::num::NonZeroU64::new(retry).unwrap_or(std::num::NonZeroU64::MIN)
        });
        Self(nz)
    }

    #[inline]
    pub(super) const fn get(self) -> std::num::NonZeroU64 {
        self.0
    }
}

/// A by-paragraph field's paragraphs, top to bottom, in device px.
pub struct ParagraphLayout {
    /// Process-monotonic non-zero identity stamped on every built, filled, or re-proven layout.
    pub(super) id: ParagraphLayoutId,
    pub paragraphs: Rc<Vec<Paragraph>>,
    /// Placed full-width block widgets (`El::line_widget`), empty when none are attached.
    pub line_widgets: Vec<PlacedLineWidget>,
    pub(crate) width: f32,
    pub(super) full_width: f32,
    pub(super) height: f32,
    /// What its lines were broken at; the next edit's paragraphs re-break theirs when it changed.
    pub(crate) max_width: Option<f32>,
    pub(super) align: Alignment,
    /// First-line `text_indent` in points and device pixels (paragraph 0, line 0 only).
    pub(super) text_indent: f32,
    pub(super) text_indent_px: f32,
    /// Continuation-line hanging indent applied to wrapped lines of every paragraph.
    pub(super) hanging_indent: HangingIndent,
    /// Per-source-line horizontal layout overrides (normalized, trailing defaults trimmed).
    pub(super) line_layouts: Box<[LineLayout]>,
    /// Display scale this layout was broken at (used for empty-paragraph `first_line_x`).
    pub(super) scale: f32,
    /// [`Block::Code`] spacing and gutter settings this layout was built with.
    pub(super) code_block: crate::CodeBlockLayout,
    /// Its text's shape key, which its layouts at other widths are cached under.
    pub(super) whole: u64,
    /// The [`TextSystem::shaped_epoch`] that built this layout; older epochs are not reused.
    pub(super) shaped_epoch: std::cell::Cell<u64>,
    /// The width a selected line break highlights, as a selection across a newline shows.
    pub(crate) newline: f32,
    /// `[baseline, ascent, descent]` of one line in the base font (device px), for blank lines.
    pub(crate) blank_box: [f32; 3],
    /// Whether `spec.spans` is sorted and non-overlapping, allowing binary-search slicing.
    pub(crate) disjoint_spans: bool,
    /// Proven layout-impact and disjointness metadata for the `spans` slice this layout resolved.
    pub(crate) span_proof: SpanProof,
    /// What the next edit's keys start from (`Keyed`): the text and layout spans it laid out,
    /// when it had no pills, boxes, indent or non-paragraph blocks, in the style and starting
    /// direction its keys were made in.
    pub(super) keyed: Option<Keyed>,
    /// While some of its paragraphs wait to be shaped: what shapes them.
    pub(super) lazy: Option<Rc<Lazy>>,
}


impl ParagraphLayout {
    /// Records the most recent `TextEdit` model id, revision, content hash, and single-range
    /// splice bounds for a live direct-display buffer `(ptr, len)` so the upcoming layout pass
    /// can verify document identity and compute unchanged prefix/suffix bounds in O(1) without
    /// cloning the document string into `Keyed`.
    #[doc(hidden)]
    pub fn note_edit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        text_hash: u64,
        last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        super::keying::note_edit_hint(ptr, len, model_id, rev, text_hash, last_edit);
    }

    /// Records an active IME preedit display buffer `(ptr, len)` alongside its model identity,
    /// committed revision, committed base hash, preedit splice `(display_hash, at, removed, inserted)`,
    /// and optional `last_edit` splice so incremental layout preserves unchanged paragraphs without
    /// retaining a duplicate `Rc<str>` copy.
    #[doc(hidden)]
    pub fn note_preedit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        text_hash: u64,
        preedit: (u64, u32, u32, u32),
        last_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        super::keying::note_preedit_hint(ptr, len, model_id, rev, text_hash, preedit, last_edit);
    }

    /// Attaches the immediately preceding single-range edit splice to an existing hint for
    /// `(ptr, len, model_id, rev)` so layout can splice two disjoint edits in one frame.
    #[doc(hidden)]
    pub fn note_prev_edit_hint(
        ptr: usize,
        len: usize,
        model_id: u64,
        rev: u64,
        prev_edit: Option<(u64, u64, u64, u64, u32, u32, u32)>,
    ) {
        super::keying::note_prev_edit_hint(ptr, len, model_id, rev, prev_edit);
    }

    /// Binds a commit-certified `shape_key` to a previously noted edit or preedit hint for
    /// `(ptr, len, content_hash)` so `reuse_bounds` verifies document identity in O(1).
    #[doc(hidden)]
    pub fn certify_edit_hint_shape(ptr: usize, len: usize, content_hash: u64, shape_key: u64) {
        super::keying::certify_edit_hint_shape(ptr, len, content_hash, shape_key);
    }

    /// Returns the registered content hash (committed base hash for direct buffers, spliced
    /// display hash for active preedit buffers) when an edit hint matches `content`'s `(ptr, len)`.
    #[doc(hidden)]
    pub fn hint_content_hash(content: &str) -> Option<u64> {
        super::keying::hint_content_hash(content)
    }

    /// Evicts any cached edit/preedit hints belonging to `model_id` (for example when a field
    /// transitions to `.secure()`).
    #[doc(hidden)]
    pub fn evict_model_edit_hints(model_id: u64) {
        super::keying::evict_model_edit_hints(model_id);
    }

    /// Process-monotonic non-zero identity of this layout, stamped whenever a layout is built,
    /// filled (`fill_paragraphs`), or updated (`with_span_proof`).
    #[inline]
    #[doc(hidden)]
    pub const fn id(&self) -> std::num::NonZeroU64 {
        self.id.get()
    }

    /// Wrap width (device px) this layout was broken at, for single-width ownership transfer.
    #[inline] #[doc(hidden)] pub const fn max_width(&self) -> Option<f32> { self.max_width }

    /// Alignment this layout was broken at, for verifying cached or measured paragraph reuse.
    #[inline] #[doc(hidden)] pub const fn align(&self) -> Alignment { self.align }

    /// Whether some of its paragraphs wait to be shaped.
    pub fn waiting(&self) -> bool {
        self.lazy.is_some()
    }

    /// Proven span classification resolved when this paragraph layout was constructed.
    #[inline]
    pub const fn span_proof(&self) -> SpanProof {
        self.span_proof
    }

    /// Character advances for waiting ASCII paragraphs (`a11y::text::lines`).
    pub fn waiting_ascii(&self) -> Option<&AsciiLine> {
        self.lazy.as_deref().map(|l| &*l.ascii)
    }

    /// Widest line width (device px) when this layout is unwrapped (`max_width.is_none()`),
    /// used to right-align non-blank RTL paragraphs against the widest line as Parley does.
    #[inline]
    pub(super) fn nowrap_rtl_width(&self) -> Option<f32> {
        self.max_width.is_none().then_some(self.width)
    }

    /// Device-pixel first-line offset from [`LineLayout::first_line_x`] for paragraph `para_idx`.
    #[inline]
    pub(crate) fn line_layout_first_px(&self, para_idx: usize) -> f32 {
        self.line_layouts.get(para_idx).map_or(0.0, |ll| line_break::indent_px(ll.first_line_x, self.scale))
    }

    /// Rebuilds this layout after filling waiting paragraphs, preserving all metadata fields
    /// (exhaustive destructure prevents field drift across fills).
    #[allow(clippy::too_many_arguments)]
    pub(super) fn with_filled(&self, id: ParagraphLayoutId, paragraphs: Vec<Paragraph>, shifts: ShiftTable, width_top2: Top2Width, full_width_top2: Top2Width, exact_int_y: bool, height: f32, shaped_epoch: u64, lazy: Option<Rc<Lazy>>, unclean_added: u32) -> Self {
        let Self { id: _, paragraphs: _, line_widgets, width: _, full_width: _, height: _, shaped_epoch: _, lazy: _, max_width, align, text_indent, text_indent_px, hanging_indent, line_layouts, scale, code_block, whole, newline, blank_box, disjoint_spans, span_proof, keyed } = self;
        let mut next_keyed = keyed.clone();
        if let Some(k) = next_keyed.as_mut() { k.set_metrics(width_top2, full_width_top2, exact_int_y); k.set_shifts(shifts); k.unclean_shaped = k.unclean_shaped.saturating_add(unclean_added); }
        Self { id, paragraphs: Rc::new(paragraphs), line_widgets: line_widgets.clone(), width: width_top2.max, full_width: full_width_top2.max, height, shaped_epoch: std::cell::Cell::new(shaped_epoch), lazy, max_width: *max_width, align: *align, text_indent: *text_indent, text_indent_px: *text_indent_px, hanging_indent: *hanging_indent, line_layouts: line_layouts.clone(), scale: *scale, code_block: *code_block, whole: *whole, newline: *newline, blank_box: *blank_box, disjoint_spans: *disjoint_spans, span_proof: *span_proof, keyed: next_keyed }
    }

    /// O(1) header clone updating `disjoint_spans` / `span_proof` with a fresh id while sharing
    /// `paragraphs` via `Rc::clone` so existing snapshots stay immutable.
    pub(super) fn with_span_proof(&self, disjoint_spans: bool, span_proof: SpanProof) -> Self {
        let Self { id: old_id, paragraphs, line_widgets, width, full_width, height, max_width, align, text_indent, text_indent_px, hanging_indent, line_layouts, scale, code_block, whole, shaped_epoch, newline, blank_box, disjoint_spans: _, span_proof: _, keyed, lazy } = self;
        let new_id = ParagraphLayoutId::next();
        let mut next_lazy = lazy.clone();
        Lazy::roll_owner_id(&mut next_lazy, *old_id, new_id);
        Self { id: new_id, paragraphs: Rc::clone(paragraphs), line_widgets: line_widgets.clone(), width: *width, full_width: *full_width, height: *height, max_width: *max_width, align: *align, text_indent: *text_indent, text_indent_px: *text_indent_px, hanging_indent: *hanging_indent, line_layouts: line_layouts.clone(), scale: *scale, code_block: *code_block, whole: *whole, shaped_epoch: shaped_epoch.clone(), newline: *newline, blank_box: *blank_box, disjoint_spans, span_proof, keyed: keyed.clone(), lazy: next_lazy }
    }

    #[inline] pub(crate) fn tracked_bytes(&self) -> u32 { self.keyed.as_ref().map_or(0, |k| k.tracked_bytes.get()) }
    #[inline] pub(crate) fn set_tracked_bytes(&self, bytes: u32) { if let Some(k) = self.keyed.as_ref() { k.tracked_bytes.set(bytes); } }

    /// Target `Vec<Paragraph>` capacity when idle-trimming an oversized paragraph table.
    #[doc(hidden)]
    #[inline]
    pub fn idle_trim_target(&self) -> Option<usize> {
        pool::idle_paragraph_trim_target(self.paragraphs.len(), self.paragraphs.capacity())
    }

    #[inline]
    pub(crate) fn cache_key_hint(&self) -> Option<u64> {
        self.lazy.as_deref().map(|lz| lz.cache_key)
    }

    /// O(1) estimate of shaped [`Paragraph`] records in `self.paragraphs` used to decide whether
    /// dropping this layout should be time-sliced rather than running synchronously.
    #[inline]
    pub(crate) fn shaped_record_hint(&self) -> usize {
        let len = self.paragraphs.len();
        let Some(lz) = self.lazy.as_deref() else {
            return len;
        };
        if lz.waiting_stats.0 == self.id {
            return len.saturating_sub(lz.waiting_stats.1);
        }
        if lz.cost_stats.0 == self.id {
            return lz.cost_stats.2.min(len);
        }
        if let Some((_, sc)) = self.keyed.as_ref().and_then(|k| k.cost_shaped.get()) {
            return sc.min(len);
        }
        len
    }

    #[inline]
    pub(super) fn cache_cost_from_stats(para_len: usize, shaped_bytes: usize, shaped_count: usize) -> usize {
        shaped_bytes + shaped_count.saturating_sub(1) * 32 + (para_len * size_of::<Paragraph>()).div_ceil(64)
    }

    /// Computes the exact updated settled cache cost in O(1) after replacing `old_mid` with
    /// `new_mid`, returning `None` when `prev_cost` is unseeded/saturated, `new_mid_count == 0`,
    /// any arithmetic overflows/underflows, or the result falls outside `1..u32::MAX`.
    pub(super) fn try_settled_splice_cache_cost(
        prev_cost: u32,
        old_para_len: usize,
        new_para_len: usize,
        old_mid_bytes: usize,
        old_mid_count: usize,
        new_mid_bytes: usize,
        new_mid_count: usize,
    ) -> Option<usize> {
        if prev_cost == 0 || prev_cost == u32::MAX || (new_mid_count == 0 && old_mid_count > 0) {
            return None;
        }
        let para_size = size_of::<Paragraph>() as u64;
        let old_meta = u64::try_from(old_para_len).ok()?.checked_mul(para_size)?.div_ceil(64);
        let new_meta = u64::try_from(new_para_len).ok()?.checked_mul(para_size)?.div_ceil(64);
        let old_charge = u64::try_from(old_mid_bytes)
            .ok()?
            .checked_add(u64::try_from(old_mid_count).ok()?.checked_mul(32)?)?
            .checked_add(old_meta)?;
        let new_charge = u64::try_from(new_mid_bytes)
            .ok()?
            .checked_add(u64::try_from(new_mid_count).ok()?.checked_mul(32)?)?
            .checked_add(new_meta)?;
        let cost = u64::from(prev_cost).checked_add(new_charge)?.checked_sub(old_charge)?;
        let cost = usize::try_from(cost).ok()?;
        (cost > 0 && cost < u32::MAX as usize).then_some(cost)
    }

    /// O(1) cache cost when `self.lazy` tracks exact `cost_stats` for `self.id`, or when a settled
    /// layout carries a verified non-saturated `Keyed::cost_units`.
    pub(super) fn cache_cost_fast(&self) -> usize {
        if let Some(lazy) = self.lazy.as_deref() {
            if lazy.cost_stats.0 == self.id {
                let cost = Self::cache_cost_from_stats(self.paragraphs.len(), lazy.cost_stats.1, lazy.cost_stats.2);
                #[cfg(debug_assertions)]
                if self.paragraphs.len() <= 1024 { debug_assert_eq!(cost, self.cache_cost_parts_uncounted().0); }
                return cost;
            }
        } else if let Some(cost) = self.keyed.as_ref().map(|k| k.cost_units.get()).filter(|&c| c > 0 && c < u32::MAX) {
            #[cfg(debug_assertions)]
            if self.paragraphs.len() <= 1024 { debug_assert_eq!(cost as usize, self.cache_cost_parts_uncounted().0); }
            return cost as usize;
        }
        self.cache_cost()
    }

    /// O(1) cache cost when `self.lazy` already tracks exact `cost_stats` for `self.id` or a
    /// settled layout carries a verified non-saturated `Keyed::cost_units`; otherwise computes
    /// exact parts once and seeds `self.lazy.cost_stats` when `extra_bytes == 0`.
    pub(super) fn resolve_and_seed_cache_cost(&mut self) -> usize {
        if let Some(lazy) = self.lazy.as_deref() {
            if self.keyed.as_ref().is_some_and(|k| k.cost_units.get() != 0) && lazy.cost_stats.0 == self.id {
                let (sb, sc) = (lazy.cost_stats.1, lazy.cost_stats.2);
                if let Some(k) = self.keyed.as_ref() { k.cost_shaped.set(Some((sb, sc))); }
                let cost = Self::cache_cost_from_stats(self.paragraphs.len(), sb, sc);
                #[cfg(debug_assertions)]
                if self.paragraphs.len() <= 1024 {
                    let (ec, esb, esc, eex) = self.cache_cost_parts_uncounted();
                    debug_assert_eq!((cost, sb, sc, 0), (ec, esb, esc, eex));
                }
                return cost;
            }
        } else if let Some(cost) = self.keyed.as_ref().map(|k| k.cost_units.get()).filter(|&c| c > 0 && c < u32::MAX) {
            #[cfg(debug_assertions)]
            if self.paragraphs.len() <= 1024 {
                let (ec, esb, esc, eex) = self.cache_cost_parts_uncounted();
                debug_assert_eq!(cost as usize, ec);
                if let Some((sb, sc)) = self.keyed.as_ref().and_then(|k| k.cost_shaped.get()) {
                    debug_assert_eq!((sb, sc, 0), (esb, esc, eex));
                }
            }
            return cost as usize;
        }
        let (cost, bytes, distinct_n, extra_bytes) = self.cache_cost_parts();
        if extra_bytes == 0 {
            if let Some(lz) = self.lazy.as_mut() && let Some(lz_mut) = Rc::get_mut(lz) {
                lz_mut.cost_stats = (self.id, bytes, distinct_n);
            }
            if let Some(k) = self.keyed.as_ref() { k.cost_shaped.set(Some((bytes, distinct_n))); }
        } else if let Some(k) = self.keyed.as_ref() {
            k.cost_shaped.set(None);
        }
        cost
    }

    pub(super) fn cache_cost_parts_uncounted(&self) -> (usize, usize, usize, usize) {
        let (mut seen_buf, mut seen_len) = ([0usize; 4], 0usize);
        let mut seen_overflow: Option<rune_core::fx::FxHashSet<usize>> = None;
        let (mut bytes, mut n, mut extra_bytes) = (0usize, 0usize, 0usize);
        for p in self.paragraphs.iter() {
            extra_bytes += p.extra_bytes();
            if !p.is_shaped() { continue; }
            if Rc::strong_count(&p.layout) > 1 {
                let addr = Rc::as_ptr(&p.layout).addr();
                if seen_buf[..seen_len].contains(&addr) { continue; }
                if seen_len < seen_buf.len() { seen_buf[seen_len] = addr; seen_len += 1; }
                else if !seen_overflow.get_or_insert_with(rune_core::fx::FxHashSet::default).insert(addr) { continue; }
            }
            bytes += p.byte_len();
            n += 1;
        }
        let meta_bytes = self.paragraphs.len() * size_of::<Paragraph>() + extra_bytes;
        let cost = bytes + n.saturating_sub(1) * 32 + meta_bytes.div_ceil(64);
        (cost, bytes, n, extra_bytes)
    }

    pub(super) fn cache_cost_parts(&self) -> (usize, usize, usize, usize) { note_cache_cost_scan(); self.cache_cost_parts_uncounted() }

    /// Cache cost in `LAYOUT_PER_BYTE` units: shaped text bytes plus one `LAYOUT_BASE` (`32`)
    /// per extra unique shaped paragraph plus the `Paragraph` vec and boxed `ParagraphExtra`.
    pub(super) fn cache_cost(&self) -> usize { self.cache_cost_parts().0 }
}

/// Rarely populated per-paragraph metadata (isolated pill byte ranges and non-zero block padding),
/// stored behind an 8-byte thin pointer so plain paragraphs allocate nothing.
#[derive(Clone)]
pub(super) struct ParagraphExtra {
    /// Its pills' labels, as bytes from its start, each shaped between FSI and PDI.
    pub(super) isolates: Box<[(u32, u32)]>,
    /// Left indent and right padding in device px for this paragraph's [`Block`].
    pub(super) pad: [f32; 2],
}

/// One paragraph: content bytes `raw_start..raw_end` (shifted by `Keyed::shifts`), laid out at `raw_y`.
#[derive(Clone)]
pub struct Paragraph {
    /// What its layout depends on but the width: its words, their shaping spans, its pills,
    /// block and direction, in the field's style.
    pub(super) key: u64,
    pub layout: Rc<BrokenParagraph>,
    /// Isolated pill byte ranges and non-zero block padding (`None` on plain paragraphs).
    pub(super) extra: Option<Box<ParagraphExtra>>,
    raw_start: u32,
    raw_end: u32,
    raw_y: f32,
    /// Fractional vertical phase (`y - y.floor()`) a wrapped shaped paragraph's lines were broken
    /// from, or signed rounding remainder (`y - y.round()`) for an unshaped waiting record.
    pub(crate) y_frac: f32,
    pub height: f32,
    /// Its layout's width and full width, so a later edit that keeps it reads neither from it.
    pub(super) widths: [f32; 2],
    /// How many lines of the text it holds: more than one for a run of waiting lines, which a
    /// long paste keeps as one record so its frame doesn't touch every line.
    pub lines: u32,
    /// Cumulative 0-based visual line index where this paragraph begins (before `Keyed::shifts`).
    raw_line_offset: u32,
    /// Packed `(flow, shaped, run, base_clean)` flags.
    pub(super) flags: u8,
    /// Cached visual line count clamped at `VISUAL_LINES_OVERFLOW`, packed in `flags` padding.
    visual_lines_cap: u16,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<Paragraph>() == 64);
#[cfg(target_pointer_width = "32")]
const _: () = assert!(std::mem::size_of::<Paragraph>() == 56);
const _: () = assert!(std::mem::size_of::<Paragraph>() <= 64);

impl Paragraph {
    const FLAG_RTL: u8 = 1 << 0;
    const FLAG_SHAPED: u8 = 1 << 1;
    const FLAG_RUN: u8 = 1 << 2;
    const FLAG_BASE_CLEAN: u8 = 1 << 3;
    const FLAG_FIXED_WRAP: u8 = 1 << 4;
    const VISUAL_LINES_OVERFLOW: u16 = u16::MAX;

    #[inline] fn sat_u32(n: usize) -> u32 { u32::try_from(n).unwrap_or(u32::MAX) }
    #[inline]
    const fn pack_flags(flow: Flow, shaped: bool, run: bool) -> u8 {
        (if matches!(flow, Flow::Rtl) { Self::FLAG_RTL } else { 0 })
            | (if shaped { Self::FLAG_SHAPED } else { 0 })
            | (if run { Self::FLAG_RUN } else { 0 })
    }
    #[inline]
    const fn pack_flags_clean(flow: Flow, shaped: bool, run: bool, base_clean: bool) -> u8 {
        Self::pack_flags(flow, shaped, run) | if base_clean { Self::FLAG_BASE_CLEAN } else { 0 }
    }
    #[inline] pub(super) const fn is_base_clean(&self) -> bool { self.flags & Self::FLAG_BASE_CLEAN != 0 }
    #[inline] pub(super) fn set_base_clean(&mut self, clean: bool) { if clean { self.flags |= Self::FLAG_BASE_CLEAN; } else { self.flags &= !Self::FLAG_BASE_CLEAN; } }
    #[inline] pub(super) const fn is_fixed_wrap(&self) -> bool { self.flags & Self::FLAG_FIXED_WRAP != 0 }
    #[inline] pub(super) fn set_fixed_wrap(&mut self, wrapped: bool) { if wrapped { self.flags |= Self::FLAG_FIXED_WRAP; } else { self.flags &= !Self::FLAG_FIXED_WRAP; } }
    #[inline] pub(super) fn with_waiting_meta(mut self, full_width: f32, fixed_wrap: bool) -> Self { self.widths[1] = full_width; self.set_fixed_wrap(fixed_wrap); self }

    #[inline]
    fn compute_visual_lines_cap(shaped: bool, is_blank: bool, layout_len: usize, lines: u32) -> u16 {
        let n = if shaped { if is_blank { 1 } else { layout_len.max(1) } } else { (lines as usize).max(1) };
        if n < usize::from(Self::VISUAL_LINES_OVERFLOW) { n as u16 } else { Self::VISUAL_LINES_OVERFLOW }
    }

    #[inline]
    pub(super) fn visual_lines(&self) -> usize {
        if self.visual_lines_cap < Self::VISUAL_LINES_OVERFLOW {
            usize::from(self.visual_lines_cap)
        } else if self.is_shaped() {
            if self.raw_start == self.raw_end { 1 } else { self.layout.len().max(1) }
        } else {
            (self.lines as usize).max(1)
        }
    }

    #[inline] pub(super) const fn has_multiple_visual_lines(&self) -> bool { self.visual_lines_cap > 1 }
    #[cfg(test)] #[inline] pub(super) const fn visual_lines_overflowed(&self) -> bool { self.visual_lines_cap == Self::VISUAL_LINES_OVERFLOW }

    #[inline]
    pub(super) fn refresh_visual_lines(&mut self) {
        self.visual_lines_cap = Self::compute_visual_lines_cap(self.is_shaped(), self.raw_start == self.raw_end, self.layout.len(), self.lines);
    }

    /// Whether this paragraph holds zero content bytes (shift-invariant).
    #[inline] pub const fn is_blank(&self) -> bool { self.raw_start == self.raw_end }
    /// Content byte length of this paragraph (shift-invariant).
    #[inline] pub const fn byte_len(&self) -> usize { self.raw_end.saturating_sub(self.raw_start) as usize }

    #[inline]
    pub(super) fn pack_extra(isolates: Box<[(u32, u32)]>, pad: [f32; 2]) -> Option<Box<ParagraphExtra>> {
        if isolates.is_empty() && pad == [0.0, 0.0] { None } else { Some(Box::new(ParagraphExtra { isolates, pad })) }
    }

    /// Constructs a shaped paragraph record with packed `visual_lines_cap`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn shaped_record(
        start: usize, end: usize, y: f32, y_frac: f32, height: f32, widths: [f32; 2], key: u64,
        extra: Option<Box<ParagraphExtra>>, layout: Rc<BrokenParagraph>, line_offset: u32, flow: Flow, base_clean: bool,
    ) -> Self {
        let visual_lines_cap = Self::compute_visual_lines_cap(true, start == end, layout.len(), 1);
        Self {
            raw_start: Self::sat_u32(start), raw_end: Self::sat_u32(end), raw_y: y, y_frac, height, widths, key,
            extra, layout, lines: 1, raw_line_offset: line_offset, flags: Self::pack_flags_clean(flow, true, false, base_clean), visual_lines_cap,
        }
    }

    /// Splits unrounded vertical cursor `y` into `(raw_y, signed_remainder)` for a waiting record.
    #[inline]
    pub(super) fn waiting_y_parts(y: f64) -> (f32, f32) {
        let py = y.round() as f32;
        let rem = (y - f64::from(py)) as f32;
        (py, if rem == 0.0 { 0.0 } else { rem })
    }

    /// Constructs an unshaped waiting paragraph or packed waiting run at vertical cursor `y`.
    #[allow(clippy::too_many_arguments)]
    #[inline]
    pub(super) fn waiting_record(
        start: usize, end: usize, y: f64, height: f32, width: f32, key: u64,
        extra: Option<Box<ParagraphExtra>>, layout: Rc<BrokenParagraph>, lines: u32, line_offset: u32, flow: Flow, run: bool,
    ) -> Self {
        let visual_lines_cap = Self::compute_visual_lines_cap(false, false, 0, lines);
        let (raw_y, y_frac) = Self::waiting_y_parts(y);
        Self {
            raw_start: Self::sat_u32(start), raw_end: Self::sat_u32(end), raw_y, y_frac, height,
            widths: [width, width], key, extra, layout, lines, raw_line_offset: line_offset, flags: Self::pack_flags(flow, false, run), visual_lines_cap,
        }
    }

    #[inline] pub(super) fn set_bytes(&mut self, start: usize, end: usize) { self.raw_start = Self::sat_u32(start); self.raw_end = Self::sat_u32(end); }
    #[inline] pub(super) fn set_placement(&mut self, y: f32, y_frac: f32, line_offset: u32) { self.raw_y = y; self.y_frac = y_frac; self.raw_line_offset = line_offset; }
    #[doc(hidden)] #[inline] pub fn set_raw_y_for_test(&mut self, y: f32) { self.raw_y = y; }
    #[inline] pub(super) const fn raw_span_y(&self) -> (u32, u32, u32) { (self.raw_start, self.raw_end, self.raw_y.to_bits()) }

    /// Resolved base direction of this paragraph.
    #[inline] pub const fn flow(&self) -> Flow { if self.flags & Self::FLAG_RTL != 0 { Flow::Rtl } else { Flow::Ltr } }
    /// Whether this paragraph has been shaped (false while waiting for lazy fill).
    #[inline] pub const fn is_shaped(&self) -> bool { self.flags & Self::FLAG_SHAPED != 0 }
    #[inline] pub(super) fn set_shaped(&mut self, shaped: bool) { if shaped { self.flags |= Self::FLAG_SHAPED; } else { self.flags &= !Self::FLAG_SHAPED; } self.refresh_visual_lines(); }
    /// Whether this record is a compact waiting run of lines (`keying` / `lazy`).
    #[doc(hidden)] #[inline] pub const fn is_run(&self) -> bool { self.flags & Self::FLAG_RUN != 0 }
    #[cfg(test)] #[inline] pub(super) fn set_run(&mut self, run: bool) { if run { self.flags |= Self::FLAG_RUN; } else { self.flags &= !Self::FLAG_RUN; } }
    /// Its pills' labels, as bytes from `self.raw_start`, each shaped between FSI and PDI.
    #[inline] pub(super) fn isolates(&self) -> &[(u32, u32)] { self.extra.as_deref().map_or(&[], |e| &e.isolates) }
    /// Left indent and right padding in device px for this paragraph's [`Block`].
    #[inline] pub(super) fn pad(&self) -> [f32; 2] { self.extra.as_deref().map_or([0.0, 0.0], |e| e.pad) }
    /// Heap bytes owned by this paragraph's boxed [`ParagraphExtra`] and its `isolates` slice.
    #[inline] pub(super) fn extra_bytes(&self) -> usize { self.extra.as_deref().map_or(0, |e| size_of::<ParagraphExtra>() + e.isolates.len() * size_of::<(u32, u32)>()) }
}

/// One layout of a text and where it sits: its whole layout, one column slice of a
/// multi-column layout, or one paragraph of a field's.
#[derive(Clone, Copy)]
pub struct Piece<'a> {
    pub layout: &'a BrokenParagraph,
    /// A paragraph's or column flow's shared layout, which glyph caching keys on.
    pub shared: Option<&'a Rc<BrokenParagraph>>,
    /// Its content bytes; a whole layout's run past the end.
    pub start: usize,
    pub end: usize,
    /// Horizontal offset in device px from the text origin (non-zero for columns past the first).
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub flow: Flow,
    /// Its paragraph index (or column index for multi-column layouts).
    pub index: usize,
    pub shaped: bool,
    pub(super) pad: [f32; 2],
    isolates: &'a [(u32, u32)],
    disjoint_spans: bool,
    pub(super) whole: bool,
    line_start: usize,
    line_end: usize,
}

/// A run of paragraphs, columns, or a whole layout to draw.
pub struct Pieces<'a> {
    pub(super) whole: Option<Piece<'a>>,
    pub(super) paragraphs: std::iter::Enumerate<std::slice::Iter<'a, Paragraph>>,
    pub(super) shift_cursor: ShiftCursor<'a>,
    pub(super) columns: Option<(&'a crate::ColumnLayout, std::iter::Enumerate<std::slice::Iter<'a, crate::ColumnSlice>>)>,
    pub(super) disjoint_spans: bool,
    pub(super) nowrap_width: Option<f32>,
    pub(super) top: f32,
    pub(super) bottom: f32,
}

/// A text's layout, borrowed: one paragraph's, multi-column slices of one layout, or a field's
/// paragraphs. Bytes are the text's content bytes; positions are device px from the text's top-left.
#[derive(Clone, Copy)]
pub enum TextFlow<'a> {
    Single(&'a BrokenParagraph),
    Columns(&'a crate::ColumnLayout),
    Paragraphs(&'a ParagraphLayout),
    Custom(&'a crate::CustomTextLayout),
}

/// Where a point lands in a text.
pub struct Hit {
    pub index: usize,
    /// Which side of `index` the press was on, where two runs meet.
    pub side: crate::Affinity,
    /// The cluster before a caret that ends a line's text, when it's not the line break.
    pub before: Option<usize>,
}

/// A laid-out line, for paragraph block decorations.
pub struct BlockLine {
    pub top: f32,
    pub bottom: f32,
    pub baseline: f32,
    /// A paragraph ends with it.
    pub last: bool,
}

