//! Settled source-position scroll anchors ([`SourceAnchor`]), layout snapshots
//! ([`CodeLayoutSnapshot`]), and live query/restore handles ([`CodeLayoutHandle`]) for
//! [`CodeView`](super::CodeView) and [`CodeEditor`](super::CodeEditor).

mod snapshot;

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use rune::text::TextMeasurer;
use rune::{Family, OpticalSize, TextStyle, Tx, WordBreak};

use super::fold::{FoldByteMap, FoldMap, FoldRange};

/// Converts an authored UTF-8 `byte` offset in `source` to a 0-based `(line, col)` pair where
/// `col` is a UTF-8 byte offset within `line` (clamped to a valid char boundary).
pub fn byte_to_line_col(source: &str, byte: usize) -> (usize, usize) {
    let clamped = source.floor_char_boundary(byte.min(source.len()));
    let prefix = &source.as_bytes()[..clamped];
    let mut line = 0usize;
    let mut last_nl = 0usize;
    for (i, &b) in prefix.iter().enumerate() {
        if b == b'\n' {
            line += 1;
            last_nl = i + 1;
        }
    }
    (line, clamped - last_nl)
}

/// Converts a 0-based `(line, col)` pair (with `col` in UTF-8 bytes) to an authored UTF-8 byte
/// offset in `source`, clamping out-of-range lines/columns to the line's content end and flooring
/// to a valid char boundary.
pub fn line_col_to_byte(source: &str, line: usize, col: usize) -> usize {
    let mut cur_line = 0usize;
    let mut start = 0usize;
    let bytes = source.as_bytes();
    while cur_line < line {
        let Some(rel_nl) = bytes[start..].iter().position(|&b| b == b'\n') else {
            break;
        };
        start += rel_nl + 1;
        cur_line += 1;
    }
    let mut end = bytes[start..]
        .iter()
        .position(|&b| b == b'\n')
        .map_or(bytes.len(), |rel| start + rel);
    if end > start && bytes[end - 1] == b'\r' {
        end -= 1;
    }
    source.floor_char_boundary(start.saturating_add(col).min(end))
}

/// A source-position scroll anchor inside a [`CodeView`](super::CodeView) or
/// [`CodeEditor`](super::CodeEditor), invariant across word-wrap toggles, viewport width resizes,
/// line-height changes, and fold toggles.
///
/// Coordinates are 0-based relative to the authored (unfolded) source text. `pixel_offset` uses
/// the same sign convention as [`Tx::read_anchor`](rune::Tx::read_anchor) and
/// [`Tx::scroll_key_to`](rune::Tx::scroll_key_to): `row_content_y - scroll_y` (negative when the
/// anchored visual row is partially scrolled above the viewport top edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SourceAnchor {
    /// 0-based logical line index in the authored source.
    pub line: usize,
    /// UTF-8 byte offset within `line` (clamped to a valid char boundary by snapshots).
    pub col: usize,
    /// UTF-8 byte offset in the authored source.
    pub byte: usize,
    /// Visual row top minus scroll offset (`(pad_y + row.y) - scroll_y`), negative when clipped
    /// above the top of the scroll viewport.
    pub pixel_offset: f32,
}

impl SourceAnchor {
    /// Creates a [`SourceAnchor`] with explicit `line`, `col`, `byte`, and `pixel_offset`.
    pub const fn new(line: usize, col: usize, byte: usize, pixel_offset: f32) -> Self {
        Self { line, col, byte, pixel_offset }
    }

    /// Creates a [`SourceAnchor`] aligned with the top of 0-based logical `line` (`col = 0`,
    /// `pixel_offset = 0.0`).
    pub const fn at_line(line: usize) -> Self {
        Self { line, col: 0, byte: 0, pixel_offset: 0.0 }
    }

    /// Creates a [`SourceAnchor`] at 0-based `(line, col)` with `pixel_offset`.
    pub const fn at_line_col(line: usize, col: usize, pixel_offset: f32) -> Self {
        Self { line, col, byte: 0, pixel_offset }
    }
}

/// One rendered (wrapped or unwrapped) visual row in text-local coordinates (`y = 0.0` at the top
/// of the code text element, excluding `pad_y`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisualRow {
    /// 0-based visual row index in the rendered output.
    pub visual_row: usize,
    /// 0-based logical line index in the authored (unfolded) source.
    pub source_line: usize,
    /// 0-based sub-row index within `source_line` (`0` for the line's first visual row).
    pub sub_row: usize,
    /// Inclusive authored UTF-8 byte offset where this visual row begins.
    pub byte_start: usize,
    /// Exclusive authored UTF-8 byte offset where this visual row ends (without `\r`/`\n`).
    pub byte_end: usize,
    /// Top coordinate in points relative to the top of the code text element.
    pub y: f32,
    /// Height of this visual row in points (measured from Parley line bounds when available,
    /// falling back to `style.line_px()`).
    pub height: f32,
}

/// Rendered metrics for one visible 0-based logical source line in text-local coordinates.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VisibleLineMetrics {
    /// 0-based logical line index in the authored source.
    pub source_line: usize,
    /// 1-based display line number (`first_line + source_line`).
    pub line_number: usize,
    /// First 0-based visual row index occupied by this logical line.
    pub first_visual_row: usize,
    /// Number of visual rows occupied by this logical line (`>= 1`).
    pub visual_row_count: usize,
    /// Authored UTF-8 byte offset where this logical line starts.
    pub byte_start: usize,
    /// Top coordinate in points relative to the top of the code text element.
    pub y: f32,
    /// Total height across all visual rows of this logical line in points.
    pub height: f32,
    /// Sanitized [`FoldRange`] starting at this line, if any.
    pub fold: Option<FoldRange>,
}

/// Parameters controlling [`CodeLayoutSnapshot::build`].
#[derive(Clone, Copy, Debug)]
pub struct CodeLayoutOptions<'a> {
    /// Monospace text style used to shape the code element.
    pub style: TextStyle,
    /// 1-based line number shown for logical line `0` (clamped to `>= 1`).
    pub first_line: usize,
    /// Shared vertical padding above the code element inside its scroll viewport.
    pub pad_y: f32,
    /// Effective wrap width in points, or `None` when unwrapped.
    pub wrap_width: Option<f32>,
    /// Whether unbroken tokens wrap anywhere ([`El::wrap_anywhere`](rune::El::wrap_anywhere)).
    pub wrap_anywhere: bool,
    /// Optional precomputed ascending line-start offsets (automatically rebased from `starts[0]`).
    pub line_starts: Option<&'a [usize]>,
}

impl<'a> CodeLayoutOptions<'a> {
    /// Creates default unwrapped options for `style` (`first_line = 1`, `pad_y = 0.0`).
    pub const fn new(style: TextStyle) -> Self {
        Self {
            style,
            first_line: 1,
            pad_y: 0.0,
            wrap_width: None,
            wrap_anywhere: false,
            line_starts: None,
        }
    }
}

#[inline]
pub(super) fn line_index_for_byte(starts: &[usize], byte: usize) -> usize {
    starts.partition_point(|&s| s <= byte).saturating_sub(1)
}

#[inline]
fn normalize_pad_y(pad_y: f32) -> f32 {
    if pad_y.is_finite() && pad_y > 0.0 { pad_y } else { 0.0 }
}

#[inline]
fn normalize_wrap_width(wrap_width: Option<f32>) -> Option<f32> {
    wrap_width.filter(|&w| w.is_finite() && w > 0.0)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum OpticalSizeKey {
    Auto,
    FontDefault,
    Fixed(u32),
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct StyleKey {
    size: u32,
    weight: u32,
    family: Family,
    line_height: u32,
    tracking: u32,
    variations: &'static str,
    features: &'static str,
    optical_size: OpticalSizeKey,
    italic: bool,
}

impl StyleKey {
    fn from_style(style: TextStyle) -> Self {
        let TextStyle { size, weight, family, line_height, tracking, variations, features, optical_size, italic } =
            style;
        let optical_size = match optical_size {
            OpticalSize::Auto => OpticalSizeKey::Auto,
            OpticalSize::FontDefault => OpticalSizeKey::FontDefault,
            OpticalSize::Fixed(px) => OpticalSizeKey::Fixed(px.to_bits()),
        };
        Self {
            size: size.to_bits(),
            weight: weight.to_bits(),
            family,
            line_height: line_height.to_bits(),
            tracking: tracking.to_bits(),
            variations,
            features,
            optical_size,
            italic,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct MetricsEnv {
    scope_stamp: (u64, u64),
    font_epoch: u64,
    invalidation_epoch: u64,
    settled: bool,
}

impl MetricsEnv {
    fn current() -> Option<Self> {
        let invalidation_epoch = rune::text::metrics_invalidation_epoch()?;
        let (scope_stamp, settled) = match rune::text::metrics_stamp() {
            Some(stamp) => (stamp, true),
            None => (rune::text::metrics_scope_stamp()?, false),
        };
        let font_epoch = rune::text::font_epoch();
        Some(Self { scope_stamp, font_epoch, invalidation_epoch, settled })
    }
}

/// Borrowed source-text identity used to probe [`CodeLayoutHandle`]'s cached snapshot without
/// cloning or trusting raw mutable `&str` pointers alone.
#[derive(Clone, Copy)]
pub(super) enum SnapshotTextProbe<'a> {
    Bytes,
    Static(usize, usize),
    Shared(&'a Rc<str>),
    Editor { model_id: u64, content_rev: u64, certified_hash: Option<u64> },
}

#[derive(Clone)]
enum SnapshotTextKey {
    Bytes,
    Static(usize, usize),
    Shared(Rc<str>),
    Editor { model_id: u64, content_rev: u64, certified_hash: Option<u64> },
}

impl SnapshotTextProbe<'_> {
    #[inline]
    pub(super) const fn editor(model_id: u64, content_rev: u64, certified_hash: Option<u64>) -> Self {
        Self::Editor { model_id, content_rev, certified_hash }
    }

    fn matches(self, stored: &SnapshotTextKey, source: &str, cached: &str) -> bool {
        if source.len() != cached.len() {
            return false;
        }
        match (self, stored) {
            (Self::Static(p1, l1), SnapshotTextKey::Static(p2, l2)) if p1 == *p2 && l1 == *l2 => true,
            (Self::Shared(a), SnapshotTextKey::Shared(b)) if Rc::ptr_eq(a, b) => true,
            (
                Self::Editor { model_id: m1, content_rev: r1, certified_hash: h1 },
                SnapshotTextKey::Editor { model_id: m2, content_rev: r2, certified_hash: h2 },
            ) if m1 != *m2 || r1 != *r2 || matches!((h1, *h2), (Some(a), Some(b)) if a != b) => false,
            // Verify exact bytes against the already-owned snapshot source so direct writes to
            // mutable buffers (`pub TextEdit.text` or reused `String` allocations) and hash
            // collisions can never return a stale snapshot.
            _ => source.as_bytes() == cached.as_bytes(),
        }
    }

    fn into_key(self) -> SnapshotTextKey {
        match self {
            Self::Bytes => SnapshotTextKey::Bytes,
            Self::Static(ptr, len) => SnapshotTextKey::Static(ptr, len),
            Self::Shared(rc) => SnapshotTextKey::Shared(Rc::clone(rc)),
            Self::Editor { model_id, content_rev, certified_hash } => {
                SnapshotTextKey::Editor { model_id, content_rev, certified_hash }
            }
        }
    }
}

fn starts_match(source: &str, explicit: Option<&[usize]>, has_explicit_starts: bool, cached: &[usize]) -> bool {
    let Some(raw) = explicit.filter(|s| !s.is_empty()) else {
        return !has_explicit_starts;
    };
    if raw.len() != cached.len() {
        return false;
    }
    let base = raw[0];
    let len = source.len();
    let mut prev = 0usize;
    raw.iter().zip(cached.iter()).all(|(&offset, &want)| {
        prev = source.floor_char_boundary(offset.saturating_sub(base).min(len)).max(prev);
        prev == want
    })
}

pub(super) struct SnapshotCacheQuery<'a> {
    pub(super) source: &'a str,
    pub(super) text_probe: SnapshotTextProbe<'a>,
    pub(super) opts: CodeLayoutOptions<'a>,
    pub(super) word_break: WordBreak,
    pub(super) folds: FoldMap,
    pub(super) measure_rows: bool,
    pub(super) secure: bool,
}

struct SnapshotCacheKey {
    text_key: SnapshotTextKey,
    text_len: usize,
    has_explicit_starts: bool,
    style: StyleKey,
    first_line: usize,
    pad_y_bits: u32,
    wrap_width_bits: Option<u32>,
    wrap_anywhere: bool,
    word_break: WordBreak,
    measure_rows: bool,
    secure: bool,
    metrics: MetricsEnv,
}

/// Captures the active pluggable [`TextMeasurer`] used when building a [`CodeLayoutSnapshot`] so
/// later horizontal byte queries reuse the same measurer even after the originating `lend` scope
/// ends (or while another measurer is active).
#[derive(Clone, Default)]
struct SnapshotMeasurer(Option<Rc<dyn TextMeasurer>>);

impl SnapshotMeasurer {
    fn as_deref(&self) -> Option<&dyn TextMeasurer> {
        self.0.as_deref()
    }
}

impl fmt::Debug for SnapshotMeasurer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("SnapshotMeasurer")
            .field(&self.0.as_ref().map(|_| ".."))
            .finish()
    }
}

impl PartialEq for SnapshotMeasurer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (None, None) => true,
            (Some(a), Some(b)) => std::ptr::addr_eq(Rc::as_ptr(a), Rc::as_ptr(b)),
            _ => false,
        }
    }
}

/// Settled mapping between authored source coordinates (`(line, col)` / UTF-8 byte offset) and
/// rendered layout coordinates (`VisualRow` / `y` in points), computed with Parley's line breaker
/// over the fold-projected text.
#[derive(Clone, Debug, PartialEq)]
struct LayoutRows {
    style: TextStyle,
    measurer: SnapshotMeasurer,
    display: Box<str>,
    folded_source: Option<Box<str>>,
    line_starts: Box<[usize]>,
    line_ends: Box<[usize]>,
    visible_lines: Box<[VisibleLineMetrics]>,
    visual_rows: Box<[VisualRow]>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CodeLayoutSnapshot {
    first_line: usize,
    pad_y: f32,
    line_height: f32,
    wrap_width: Option<f32>,
    wrap_anywhere: bool,
    folds: FoldMap,
    byte_map: FoldByteMap,
    rows: Box<LayoutRows>,
    total_height: f32,
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<CodeLayoutSnapshot>() <= 184);

#[derive(Default)]
struct CodeLayoutHandleInner {
    snapshot: Option<Rc<CodeLayoutSnapshot>>,
    cache_key: Option<SnapshotCacheKey>,
    scroll_offset: [f32; 2],
    text_rect: Option<[f32; 4]>,
    wrap_settled: bool,
}

/// Cloneable handle attached to a [`CodeView`](super::CodeView) or
/// [`CodeEditor`](super::CodeEditor) via `.layout_handle(&handle)` to read its latest settled
/// [`CodeLayoutSnapshot`], live scroll offset, and top visible [`SourceAnchor`], and to restore
/// scroll position across wrap toggles, resizes, line-height changes, and folds.
///
/// Zero per-frame layout work occurs when no handle is attached.
#[derive(Clone, Default)]
pub struct CodeLayoutHandle(Rc<RefCell<CodeLayoutHandleInner>>);

impl fmt::Debug for CodeLayoutHandle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let inner = self.0.borrow();
        f.debug_struct("CodeLayoutHandle")
            .field("has_snapshot", &inner.snapshot.is_some())
            .field("scroll_offset", &inner.scroll_offset)
            .field("text_rect", &inner.text_rect)
            .field("wrap_settled", &inner.wrap_settled)
            .finish()
    }
}

impl CodeLayoutHandle {
    /// Creates a new empty handle.
    pub fn new() -> Self {
        Self::default()
    }

    pub(super) fn matching_source_snapshot(
        &self,
        source: &str,
        text_probe: SnapshotTextProbe<'_>,
        explicit_starts: Option<&[usize]>,
    ) -> Option<Rc<CodeLayoutSnapshot>> {
        let inner = self.0.borrow();
        let snap = inner.snapshot.as_ref()?;
        let key = inner.cache_key.as_ref()?;
        (key.text_len == source.len()
            && text_probe.matches(&key.text_key, source, snap.source_text())
            && starts_match(source, explicit_starts, key.has_explicit_starts, snap.line_starts()))
        .then(|| Rc::clone(snap))
    }

    pub(super) fn publish_or_reuse(
        &self,
        query: SnapshotCacheQuery<'_>,
        wrap_settled: bool,
        verified: Option<&Rc<CodeLayoutSnapshot>>,
        build: impl FnOnce(FoldMap) -> CodeLayoutSnapshot,
    ) -> Rc<CodeLayoutSnapshot> {
        let first_line = query.opts.first_line.max(1);
        let pad_y_bits = normalize_pad_y(query.opts.pad_y).to_bits();
        let wrap_width_bits = normalize_wrap_width(query.opts.wrap_width).map(f32::to_bits);
        let word_break = if wrap_width_bits.is_some() { query.word_break } else { WordBreak::Normal };
        let style = StyleKey::from_style(query.opts.style);
        let explicit_starts = query.opts.line_starts.filter(|s| !s.is_empty());
        let pre_metrics = MetricsEnv::current();
        let pre_measurer = SnapshotMeasurer(rune::text::active_measurer());

        let hit = pre_metrics.and_then(|metrics| {
            let inner = self.0.borrow();
            let snap = inner.snapshot.as_ref()?;
            let key = inner.cache_key.as_ref()?;
            let same_layout = key.text_len == query.source.len()
                && key.style == style
                && key.first_line == first_line
                && key.pad_y_bits == pad_y_bits
                && key.wrap_width_bits == wrap_width_bits
                && key.wrap_anywhere == query.opts.wrap_anywhere
                && key.word_break == word_break
                && key.measure_rows == query.measure_rows
                && key.secure == query.secure
                && key.metrics == metrics
                && snap.rows.measurer == pre_measurer
                && snap.folds == query.folds;
            if !same_layout {
                return None;
            }
            let same_source = verified.is_some_and(|v| Rc::ptr_eq(v, snap))
                || (query.text_probe.matches(&key.text_key, query.source, snap.source_text())
                    && starts_match(query.source, explicit_starts, key.has_explicit_starts, snap.line_starts()));
            same_source.then(|| (Rc::clone(snap), inner.wrap_settled != wrap_settled))
        });
        if let Some((snap, update_settled)) = hit {
            if update_settled {
                self.0.borrow_mut().wrap_settled = wrap_settled;
            }
            return snap;
        }

        let source_len = query.source.len();
        let text_probe = query.text_probe;
        let wrap_anywhere = query.opts.wrap_anywhere;
        let measure_rows = query.measure_rows;
        let secure = query.secure;
        let has_explicit_starts = explicit_starts.is_some();
        let snap = Rc::new(build(query.folds));

        let post_metrics = MetricsEnv::current();
        let post_measurer = SnapshotMeasurer(rune::text::active_measurer());
        let cache_key = match (pre_metrics, post_metrics) {
            (Some(pre), Some(post))
                if pre_measurer == post_measurer
                    && snap.rows.measurer == post_measurer
                    && (pre == post
                        || (measure_rows && pre.settled && pre.invalidation_epoch == post.invalidation_epoch)) =>
            {
                Some(SnapshotCacheKey {
                    text_key: text_probe.into_key(),
                    text_len: source_len,
                    has_explicit_starts,
                    style,
                    first_line,
                    pad_y_bits,
                    wrap_width_bits,
                    wrap_anywhere,
                    word_break,
                    measure_rows,
                    secure,
                    metrics: post,
                })
            }
            _ => None,
        };

        let mut inner = self.0.borrow_mut();
        inner.snapshot = Some(Rc::clone(&snap));
        inner.cache_key = cache_key;
        inner.wrap_settled = wrap_settled;
        snap
    }

    pub(super) fn record_text_rect(&self, rect: [f32; 4], wrap_settled: bool) {
        let mut inner = self.0.borrow_mut();
        inner.text_rect = Some(rect);
        inner.wrap_settled = wrap_settled;
    }

    /// Returns the latest [`CodeLayoutSnapshot`], or `None` before the first build.
    pub fn snapshot(&self) -> Option<Rc<CodeLayoutSnapshot>> {
        self.0.borrow().snapshot.clone()
    }

    /// Returns whether word-wrap width has settled with the latest laid-out text box (`true`
    /// immediately when unwrapped or when an explicit `wrap_width` was supplied).
    pub fn is_wrap_settled(&self) -> bool {
        self.0.borrow().wrap_settled
    }

    /// Returns the inner text element's latest laid-out rect `[x, y, w, h]` in points, if laid out.
    pub fn text_rect(&self) -> Option<[f32; 4]> {
        self.0.borrow().text_rect
    }

    /// Returns the latest tracked scroll offset `[x, y]` in points.
    pub fn scroll_offset(&self) -> [f32; 2] {
        self.0.borrow().scroll_offset
    }

    /// Updates the tracked scroll offset `[x, y]` (called automatically for internal viewports;
    /// callers with an outer scroll viewport can forward `El::on_scroll_offset` here).
    pub fn set_scroll_offset(&self, offset: [f32; 2]) {
        let x = if offset[0].is_finite() { offset[0].max(0.0) } else { 0.0 };
        let y = if offset[1].is_finite() { offset[1].max(0.0) } else { 0.0 };
        self.0.borrow_mut().scroll_offset = [x, y];
    }

    /// Reads the top visible [`SourceAnchor`] at the currently tracked vertical scroll offset.
    pub fn read_anchor(&self) -> Option<SourceAnchor> {
        let inner = self.0.borrow();
        let snap = inner.snapshot.as_ref()?;
        Some(snap.anchor_at_scroll_y(inner.scroll_offset[1]))
    }

    /// Reads the top visible [`SourceAnchor`] at an explicit viewport vertical `scroll_y`.
    pub fn read_anchor_at(&self, scroll_y: f32) -> Option<SourceAnchor> {
        self.0.borrow().snapshot.as_ref().map(|s| s.anchor_at_scroll_y(scroll_y))
    }

    /// Computes the vertical `scroll_y` that restores `anchor` against the latest snapshot.
    pub fn scroll_y_for_anchor(&self, anchor: SourceAnchor) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.scroll_y_for_anchor(anchor))
    }

    /// Jumps `scroll_key` (for example `"my-code/scroll"` or an app-owned outer scroll viewport
    /// key) instantaneously to `anchor` via [`Tx::scroll_to_instant`], returning the target `y`.
    pub fn scroll_to_anchor(
        &self,
        tx: &mut Tx,
        scroll_key: impl Into<String>,
        anchor: SourceAnchor,
    ) -> Option<f32> {
        let (x, y) = {
            let inner = self.0.borrow();
            let snap = inner.snapshot.as_ref()?;
            (inner.scroll_offset[0], snap.scroll_y_for_anchor(anchor))
        };
        tx.scroll_to_instant(scroll_key, x, y);
        self.0.borrow_mut().scroll_offset[1] = y;
        Some(y)
    }

    /// Smoothly glides `scroll_key` vertically to `anchor` via [`Tx::scroll_to_y`], returning the
    /// target `y`.
    pub fn glide_to_anchor(
        &self,
        tx: &mut Tx,
        scroll_key: impl Into<String>,
        anchor: SourceAnchor,
    ) -> Option<f32> {
        let y = self.scroll_y_for_anchor(anchor)?;
        tx.scroll_to_y(scroll_key, y);
        Some(y)
    }

    /// Text-local `[x, y]` coordinates in points for authored UTF-8 `byte`.
    pub fn position_for_byte(&self, byte: usize) -> Option<[f32; 2]> {
        self.0.borrow().snapshot.as_ref().map(|s| s.position_for_byte(byte))
    }

    /// Text-local `[x, y]` coordinates in points for 0-based `(line, col)`.
    pub fn position_for_line_col(&self, line: usize, col: usize) -> Option<[f32; 2]> {
        self.0.borrow().snapshot.as_ref().map(|s| s.position_for_line_col(line, col))
    }

    /// Text-local `x` coordinate in points for authored UTF-8 `byte`.
    pub fn x_for_byte(&self, byte: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.x_for_byte(byte))
    }

    /// Text-local `x` coordinate in points for 0-based `(line, col)`.
    pub fn x_for_line_col(&self, line: usize, col: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.x_for_line_col(line, col))
    }

    /// Text-local `y` coordinate in points for authored UTF-8 `byte`.
    pub fn y_for_byte(&self, byte: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.y_for_byte(byte))
    }

    /// Text-local `y` coordinate in points for 0-based `(line, col)`.
    pub fn y_for_line_col(&self, line: usize, col: usize) -> Option<f32> {
        self.0.borrow().snapshot.as_ref().map(|s| s.y_for_line_col(line, col))
    }

    /// Rendered [`VisualRow`] at text-local vertical coordinate `text_y`.
    pub fn visual_row_at_y(&self, text_y: f32) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_at_y(text_y))
    }

    /// Rendered [`VisualRow`] holding authored UTF-8 `byte`.
    pub fn visual_row_for_byte(&self, byte: usize) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_for_byte(byte))
    }

    /// Rendered [`VisualRow`] holding 0-based `(line, col)`.
    pub fn visual_row_for_line_col(&self, line: usize, col: usize) -> Option<VisualRow> {
        self.0.borrow().snapshot.as_ref().and_then(|s| s.visual_row_for_line_col(line, col))
    }
}

#[cfg(test)]
mod cache_tests {
    use std::cell::Cell;
    use std::rc::Rc;

    use rune::text::{MeasuredText, TextMeasureRequest, TextMeasurer, TextSystem, lend, with_families};
    use rune::{Family, OpticalSize, TextEdit, TextStyle};

    use super::super::fold::source_line_starts;
    use super::super::gutter::gutter_caches_slot;
    use super::super::view::count_newlines;
    use super::super::{CodeEditor, CodeView, FoldMap, FoldRange};
    use super::{
        CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, SnapshotCacheQuery, SnapshotTextProbe,
        line_index_for_byte, normalize_pad_y,
    };
    use crate::Kit;

    struct NoopMeasurer;

    impl TextMeasurer for NoopMeasurer {
        fn layout(&self, _req: &TextMeasureRequest<'_>) -> Option<MeasuredText> {
            None
        }
    }

    fn assert_single_miss(
        handle: &CodeLayoutHandle,
        base: impl Fn() -> rune::El,
        variant: impl Fn() -> rune::El,
    ) {
        drop(base());
        let before = handle.snapshot().unwrap();
        drop(base());
        assert!(Rc::ptr_eq(&before, &handle.snapshot().unwrap()));
        drop(variant());
        let after = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&before, &after));
        drop(variant());
        assert!(Rc::ptr_eq(&after, &handle.snapshot().unwrap()));
    }

    #[test]
    fn handle_caches_snapshot_and_invalidates_across_layout_and_text_keys() {
        let k = Kit::neutral(true);
        let style = k.ty.mono.family(Family::Mono).optical_sizing(OpticalSize::Auto);
        let handle = CodeLayoutHandle::new();

        // Warm once so bundled font init is settled before checking Rc::ptr_eq hits.
        drop(CodeView::new("a").style(style).build(&k));
        drop(CodeView::new("a").style(style.family(Family::Sans)).build(&k));

        let mut buf = String::from("alpha\nbeta\ngamma");
        let ptr_before = buf.as_ptr();
        drop(CodeView::new(&buf).style(style).layout_handle(&handle).build(&k));
        let s0 = handle.snapshot().unwrap();
        drop(CodeView::new(&buf).style(style).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&s0, &handle.snapshot().unwrap()));

        // In-place mutation reusing the same String allocation and length must invalidate.
        buf.replace_range(0..1, "Z");
        assert_eq!(buf.as_ptr(), ptr_before);
        drop(CodeView::new(&buf).style(style).layout_handle(&handle).build(&k));
        assert!(!Rc::ptr_eq(&s0, &handle.snapshot().unwrap()));

        let base = || CodeView::new(&buf).style(style).layout_handle(&handle).build(&k);
        assert_single_miss(&handle, base, || {
            CodeView::new(&buf).style(style).wrap(true).wrap_width(Some(120.0)).layout_handle(&handle).build(&k)
        });
        assert_single_miss(
            &handle,
            || CodeView::new(&buf).style(style).wrap(true).wrap_width(Some(120.0)).layout_handle(&handle).build(&k),
            || CodeView::new(&buf).style(style).wrap(true).wrap_width(Some(160.0)).layout_handle(&handle).build(&k),
        );
        assert_single_miss(
            &handle,
            || CodeView::new(&buf).style(style).wrap(true).wrap_width(Some(160.0)).layout_handle(&handle).build(&k),
            || {
                CodeView::new(&buf)
                    .style(style)
                    .wrap(true)
                    .wrap_width(Some(160.0))
                    .wrap_anywhere(true)
                    .layout_handle(&handle)
                    .build(&k)
            },
        );
        assert_single_miss(&handle, base, || CodeView::new(&buf).style(style).pad_y(12.0).layout_handle(&handle).build(&k));
        assert_single_miss(&handle, base, || CodeView::new(&buf).style(style).first_line(42).layout_handle(&handle).build(&k));
        assert_single_miss(&handle, base, || {
            CodeView::new(&buf).style(style).folds(&[FoldRange::expanded(0, 1)]).layout_handle(&handle).build(&k)
        });
        assert_single_miss(
            &handle,
            || CodeView::new(&buf).style(style).folds(&[FoldRange::expanded(0, 1)]).layout_handle(&handle).build(&k),
            || CodeView::new(&buf).style(style).folds(&[FoldRange::collapsed(0, 1)]).layout_handle(&handle).build(&k),
        );
        for alt_style in [
            TextStyle { size: style.size + 1.0, ..style },
            TextStyle { weight: style.weight + 100.0, ..style },
            style.lh(style.line_px() + 2.0),
            style.tracking(style.tracking + 0.5),
            TextStyle { italic: !style.italic, ..style },
            style.family(Family::Sans),
            style.optical_sizing(OpticalSize::FontDefault),
            style.optical_size(14.0),
            style.features("'tnum' 1"),
            style.variations("'wght' 500"),
        ] {
            assert_single_miss(&handle, base, || CodeView::new(&buf).style(alt_style).layout_handle(&handle).build(&k));
        }

        // Explicit line_starts invalidate on difference, hit on equal rebased slices, and invalidate back to None.
        assert_single_miss(&handle, base, || CodeView::new(&buf).style(style).line_starts(&[0, 3]).layout_handle(&handle).build(&k));
        assert_single_miss(
            &handle,
            || CodeView::new(&buf).style(style).line_starts(&[0, 3]).layout_handle(&handle).build(&k),
            || CodeView::new(&buf).style(style).line_starts(&[10, 14]).layout_handle(&handle).build(&k),
        );
        let rebased = handle.snapshot().unwrap();
        drop(CodeView::new(&buf).style(style).line_starts(&[0, 4]).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&rebased, &handle.snapshot().unwrap()));
        drop(base());
        assert!(!Rc::ptr_eq(&rebased, &handle.snapshot().unwrap()));

        // Static and shared Rc<str> sources hit via identity and invalidate on change.
        const A: &str = "static_one\nstatic_two";
        const B: &str = "static_one\nstatic_NEW";
        drop(CodeView::from_static(A).layout_handle(&handle).build(&k));
        let sa = handle.snapshot().unwrap();
        drop(CodeView::from_static(A).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&sa, &handle.snapshot().unwrap()));
        drop(CodeView::from_static(B).layout_handle(&handle).build(&k));
        assert!(!Rc::ptr_eq(&sa, &handle.snapshot().unwrap()));

        let rc_a: Rc<str> = Rc::from("shared_one\nshared_two");
        let rc_b: Rc<str> = Rc::from("shared_one\nshared_NEW");
        drop(CodeView::shared(Rc::clone(&rc_a)).layout_handle(&handle).build(&k));
        let ra = handle.snapshot().unwrap();
        drop(CodeView::shared(Rc::clone(&rc_a)).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&ra, &handle.snapshot().unwrap()));
        drop(CodeView::shared(rc_b).layout_handle(&handle).build(&k));
        assert!(!Rc::ptr_eq(&ra, &handle.snapshot().unwrap()));
    }

    #[test]
    fn publish_or_reuse_updates_settled_avoids_reborrow_and_keys_measure_and_secure() {
        let k = Kit::neutral(true);
        drop(CodeView::new("a").style(k.ty.mono).build(&k));
        let handle = CodeLayoutHandle::new();
        let builds = Cell::new(0usize);
        let src = "alpha\nbeta";
        let publish = |opts: CodeLayoutOptions<'_>, measure_rows: bool, secure: bool, settled: bool| {
            let starts = source_line_starts(src);
            let folds = FoldMap::empty(starts.len());
            let query = SnapshotCacheQuery {
                source: src,
                text_probe: SnapshotTextProbe::Bytes,
                opts,
                word_break: rune::WordBreak::Normal,
                folds,
                measure_rows,
                secure,
            };
            handle.publish_or_reuse(query, settled, None, |folds| {
                let n = builds.get() + 1;
                builds.set(n);
                let prev_scroll = handle.scroll_offset();
                let marker = [n as f32, (n * 2) as f32];
                handle.set_scroll_offset(marker);
                assert_eq!(handle.scroll_offset(), marker);
                handle.set_scroll_offset(prev_scroll);
                assert_eq!(handle.scroll_offset(), prev_scroll);
                assert_eq!(handle.snapshot().is_some(), n > 1);
                CodeLayoutSnapshot::build_with_folds_inner(src, starts, folds, None, opts, rune::WordBreak::Normal, measure_rows, secure)
            })
        };

        let base = CodeLayoutOptions::new(k.ty.mono);
        let s0 = publish(base, true, false, false);
        assert_eq!(builds.get(), 1);
        assert!(!handle.is_wrap_settled());
        assert_eq!(handle.scroll_offset(), [0.0; 2]);

        // Normalized-equivalent pad_y / wrap_width hit and still update wrap_settled.
        assert_eq!(normalize_pad_y(3.5).to_bits(), 3.5f32.to_bits());
        for pad_y in [-0.0, 0.0, -4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(normalize_pad_y(pad_y).to_bits(), 0.0f32.to_bits());
            let equiv = CodeLayoutOptions { pad_y, wrap_width: Some(f32::NAN), ..base };
            let hit = publish(equiv, true, false, true);
            assert_eq!(builds.get(), 1);
            assert!(Rc::ptr_eq(&s0, &hit));
        }
        assert!(handle.is_wrap_settled());

        // Toggling measure_rows or secure invalidates at identical wrap_width.
        let s2 = publish(base, false, false, true);
        assert_eq!(builds.get(), 2);
        assert!(!Rc::ptr_eq(&s0, &s2));

        let s3 = publish(CodeLayoutOptions { pad_y: -0.0, ..base }, false, true, true);
        assert_eq!(builds.get(), 3);
        assert!(!Rc::ptr_eq(&s2, &s3));
        assert_eq!(s3.pad_y().to_bits(), 0.0f32.to_bits());
    }

    #[test]
    fn editor_handle_caches_caret_moves_and_invalidates_on_edit_direct_write_and_secure() {
        let k = Kit::neutral(true);
        let handle = CodeLayoutHandle::new();
        let mut edit = TextEdit::new("alpha\nbeta\ngamma");

        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let s0 = handle.snapshot().unwrap();
        edit.anchor = 6;
        edit.focus = 6;
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&s0, &handle.snapshot().unwrap()));

        // Collapsed folds also reuse across caret moves.
        let folds = [FoldRange::collapsed(0, 1)];
        drop(CodeEditor::new(&edit).folds(&folds).layout_handle(&handle).build(&k));
        let sf0 = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&s0, &sf0));
        edit.focus = 12;
        drop(CodeEditor::new(&edit).folds(&folds).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&sf0, &handle.snapshot().unwrap()));

        // Clearing folds and editing text each invalidate independently.
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let su = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&sf0, &su));
        edit.insert("!");
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let s1 = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&su, &s1));

        // Direct same-length write to `pub edit.text` bypassing content_revision must invalidate.
        let rev_before = edit.content_revision();
        edit.text.replace_range(0..1, "Z");
        assert_eq!(edit.content_revision(), rev_before);
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let s2 = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&s1, &s2));

        // Secure toggle and direct same-length write while secure invalidate.
        edit.set_secure(true);
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let s3 = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&s2, &s3));
        edit.focus = 3;
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        assert!(Rc::ptr_eq(&s3, &handle.snapshot().unwrap()));
        edit.text.replace_range(0..1, "Q");
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        let s4 = handle.snapshot().unwrap();
        assert!(!Rc::ptr_eq(&s3, &s4));
        edit.set_secure(false);
        drop(CodeEditor::new(&edit).layout_handle(&handle).build(&k));
        assert!(!Rc::ptr_eq(&s4, &handle.snapshot().unwrap()));
    }

    #[test]
    fn handle_invalidates_on_measurer_and_font_epoch_changes() {
        let k = Kit::neutral(true);
        let handle = CodeLayoutHandle::new();
        let mut ts = TextSystem::default().with_measurer(Rc::new(NoopMeasurer));
        let (s0, s1) = lend(&mut ts, || {
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            let first = handle.snapshot().unwrap();
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            (first, handle.snapshot().unwrap())
        });
        assert!(Rc::ptr_eq(&s0, &s1));

        ts.invalidate_measurements();
        let s2 = lend(&mut ts, || {
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            handle.snapshot().unwrap()
        });
        assert!(!Rc::ptr_eq(&s1, &s2));

        ts.set_measurer(Some(Rc::new(NoopMeasurer)));
        let s3 = lend(&mut ts, || {
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            handle.snapshot().unwrap()
        });
        assert!(!Rc::ptr_eq(&s2, &s3));

        ts.set_measurer(None);
        let s4 = lend(&mut ts, || {
            drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
            handle.snapshot().unwrap()
        });
        assert!(!Rc::ptr_eq(&s3, &s4));

        drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
        let s_def = handle.snapshot().unwrap();
        let _guard = with_families("Inter", "IBM Plex Mono");
        drop(CodeView::new("alpha\nbeta").layout_handle(&handle).build(&k));
        assert!(!Rc::ptr_eq(&s_def, &handle.snapshot().unwrap()));
    }

    #[test]
    fn line_index_for_byte_matches_count_newlines_on_edge_cases() {
        for src in ["", "a", "a\n", "\n", "a\r\nb", "a\r\n", "a\rb", "\n\n\n", "hé\nllo\r\n🚀\n"] {
            let starts = source_line_starts(src);
            assert_eq!(starts.len(), count_newlines(src.as_bytes()) + 1, "src={src:?}");
            for byte in 0..=src.len() {
                assert_eq!(
                    line_index_for_byte(&starts, byte),
                    count_newlines(&src.as_bytes()[..byte]),
                    "src={src:?} byte={byte}",
                );
            }
        }
    }

    #[test]
    fn editor_with_layout_handle_retains_gutter_superblocks() {
        const LINES: usize = 22_017; // > 21,845 Tier 2 threshold (43 full 512-line superblocks).
        let mut text = "a\n".repeat(LINES - 1);
        text.push('a');
        let base_bytes = LINES.div_ceil(32) * (std::mem::size_of::<u64>() + std::mem::size_of::<u32>()) + 96;
        let sb_bytes = (LINES / 512) * 16;
        let run = |with_handle: bool, wrap: bool| {
            let doc = text.clone();
            std::thread::spawn(move || {
                let k = Kit::neutral(true);
                let edit = TextEdit::new(&doc);
                let handle = CodeLayoutHandle::new();
                let mut editor = CodeEditor::new(&edit);
                if wrap {
                    editor = editor.wrap(true).wrap_width(Some(200.0));
                }
                if with_handle {
                    editor = editor.layout_handle(&handle);
                }
                drop(editor.build(&k));
                gutter_caches_slot().borrow().wrap_rows_bytes()
            })
            .join()
            .unwrap()
        };
        for wrap in [false, true] {
            let plain = run(false, wrap);
            let with_handle = run(true, wrap);
            assert!(plain >= base_bytes + sb_bytes, "wrap={wrap} plain={plain}");
            assert_eq!(with_handle, plain, "wrap={wrap}");
        }
    }
}
