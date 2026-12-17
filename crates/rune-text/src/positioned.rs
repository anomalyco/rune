//! App-positioned text geometry ([`PositionedText`]) for invisible selectable, copyable, and
//! accessible text layers placed over externally painted glyphs (such as a PDF page bitmap).
//!
//! Lines are split strictly on `'\n'` (treating `"\r\n"` as one trailing line break excluded from
//! visual characters) so multi-column layouts never merge across columns. Each Unicode scalar
//! value (`char`) maps 1:1 to a sanitized `[x, y, w, h]` box in source coordinates: empty or
//! non-finite boxes are skipped visually while keeping byte and character indices aligned, and
//! identical or heavily overlapping adjacent boxes (ligatures such as `"fi"` or `"ffl"`) are
//! evenly subdivided across their shared horizontal span once on construction.

mod selection;

use std::fmt;
use std::mem::size_of;
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Maximum AccessKit characters per `Role::TextRun` chunk (`word_starts` stores `u8` indices).
const A11Y_MAX_CHARS: usize = 255;

/// Immutable text plus one `[x, y, w, h]` character box per Unicode scalar value, shared across
/// view builds through an `Arc`.
///
/// Build a `PositionedText` once per page and clone the handle cheaply on each frame. Attach an
/// optional [`PositionedText::view_box`] so zooming or resizing the element scales character boxes
/// linearly without rebuilding or copying the page's geometry.
///
/// ```
/// use rune_text::PositionedText;
///
/// let text = PositionedText::new(
///     "Hi\n",
///     vec![[10.0, 20.0, 8.0, 12.0], [18.0, 20.0, 4.0, 12.0], [0.0; 4]],
/// )
/// .view_box(612.0, 792.0);
///
/// assert_eq!(text.text(), "Hi\n");
/// assert_eq!(text.len(), 3);
/// assert_eq!(text.char_count(), 3);
/// assert!(!text.is_empty());
/// assert_eq!(text.bounds(), [10.0, 20.0, 12.0, 12.0]);
/// assert!(text.byte_size() > 0);
/// ```
#[derive(Clone)]
pub struct PositionedText {
    inner: Arc<PositionedTextInner>,
    view_box: Option<[f32; 2]>,
}

struct PositionedTextInner {
    id: u64,
    text: Box<str>,
    /// UTF-8 byte offset of each `char`, plus a sentinel `text.len()` at the end.
    char_bytes: Box<[u32]>,
    /// Sanitized (and ligature-subdivided) `[x, y, w, h]` rects, one per `char` (`[0.0; 4]` = empty).
    rects: Box<[[f32; 4]]>,
    /// Logical lines split strictly on `'\n'`, in reading order.
    lines: Box<[PositionedLine]>,
    /// Visual lines sorted by `(y0, x0, line_idx)` with monotonic running prefix `max_y1`.
    y_order: Box<[YLineEntry]>,
    /// Tight visual ink bounds `[x, y, w, h]` across the whole page (`[0.0; 4]` when empty).
    bounds: [f32; 4],
}

#[derive(Clone, Copy)]
struct PositionedLine {
    byte_start: u32,
    byte_end: u32,
    vis_byte_end: u32,
    char_start: u32,
    vis_char_end: u32,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    visual_count: u32,
    first_visual: u32,
    last_visual: u32,
    rtl: bool,
}

impl PositionedLine {
    fn empty(bs: usize, be: usize, vbe: usize, cs: usize, vce: usize) -> Self {
        Self {
            byte_start: bs as u32, byte_end: be as u32, vis_byte_end: vbe as u32,
            char_start: cs as u32, vis_char_end: vce as u32,
            x0: 0.0, y0: 0.0, x1: 0.0, y1: 0.0, visual_count: 0, first_visual: 0, last_visual: 0,
            rtl: false,
        }
    }
}

#[derive(Clone, Copy)]
struct YLineEntry { line_idx: u32, y0: f32, y1: f32, max_y1: f32 }

/// One AccessKit-sized (`<= 255` characters) chunk of a [`PositionedText`] line in source
/// coordinates. Hidden internal geometry used by `rune`'s accessibility tree.
#[doc(hidden)]
#[derive(Clone, Debug, PartialEq)]
pub struct PositionedA11yChunk {
    pub line_idx: usize,
    pub range: Range<usize>,
    /// Chunk bounding box `[x, y, w, h]` in source coordinates.
    pub rect: [f32; 4],
    /// UTF-8 byte length of each AccessKit character (trailing `"\r\n"` is one 2-byte character).
    pub lengths: Vec<u8>,
    /// Leading-edge offset of each character relative to `rect[0]` (LTR) or `rect[0] + rect[2]`
    /// (RTL) in source coordinates.
    pub positions: Vec<f32>,
    /// Width of each character in source coordinates.
    pub widths: Vec<f32>,
    /// True when this line runs right-to-left (positions are measured from `rect[0] + rect[2]`).
    pub rtl: bool,
    /// True when this chunk continues the same `'\n'`-delimited line as the previous chunk.
    pub continues_line: bool,
}

/// Lazy iterator over [`PositionedA11yChunk`]s of a [`PositionedText`].
#[doc(hidden)]
pub struct PositionedA11yLines<'a> {
    text: &'a PositionedText,
    line_idx: usize,
    char_cursor: usize,
    emitted_for_line: bool,
}

impl fmt::Debug for PositionedText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PositionedText")
            .field("id", &self.inner.id)
            .field("len", &self.inner.text.len())
            .field("char_count", &self.char_count())
            .field("lines", &self.inner.lines.len())
            .field("bounds", &self.inner.bounds)
            .field("view_box", &self.view_box)
            .finish()
    }
}

#[inline]
fn sanitize_rect(r: [f32; 4]) -> [f32; 4] {
    let ok = r[0].is_finite() && r[1].is_finite() && r[2].is_finite() && r[3].is_finite()
        && r[2] > 0.0 && r[3] > 0.0 && (r[0] + r[2]).is_finite() && (r[1] + r[3]).is_finite();
    if ok { r } else { [0.0; 4] }
}

#[inline] fn is_visual(r: [f32; 4]) -> bool { r[2] > 0.0 && r[3] > 0.0 }

#[inline]
pub(super) fn same_visual_row(a: [f32; 4], b: [f32; 4]) -> bool {
    let overlap = (a[1] + a[3]).min(b[1] + b[3]) - a[1].max(b[1]);
    let min_h = a[3].min(b[3]);
    overlap > 0.0 && min_h > 0.0 && overlap >= 0.35 * min_h
}

/// Evenly subdivides identical or heavily overlapping adjacent visual rects (ligatures such as
/// `"fi"` or `"ffl"`) along their shared horizontal span within one line's visual char range.
fn subdivide_ligatures(
    rects: &mut [[f32; 4]],
    text: &str,
    char_bytes: &[u32],
    start: usize,
    end: usize,
    line_rtl: bool,
) {
    let mut i = start;
    while i < end {
        if !is_visual(rects[i]) { i += 1; continue; }
        let r0 = rects[i];
        let (mut gx0, mut gy0, mut gx1, mut gy1) =
            (r0[0] as f64, r0[1] as f64, (r0[0] + r0[2]) as f64, (r0[1] + r0[3]) as f64);
        let mut j = i + 1;
        while j < end && is_visual(rects[j]) {
            let c = rects[j];
            let (cx0, cy0, cx1, cy1) =
                (c[0] as f64, c[1] as f64, (c[0] + c[2]) as f64, (c[1] + c[3]) as f64);
            if !same_visual_row(r0, c) { break; }
            let h_overlap = gx1.min(cx1) - gx0.max(cx0);
            let min_w = (gx1 - gx0).min(c[2] as f64);
            let same_span = (cx0 - gx0).abs() <= 0.01 && (cx1 - gx1).abs() <= 0.01;
            if !(same_span || h_overlap > 0.6 * min_w) { break; }
            gx0 = gx0.min(cx0); gy0 = gy0.min(cy0); gx1 = gx1.max(cx1); gy1 = gy1.max(cy1);
            j += 1;
        }
        let count = j - i;
        if count > 1 {
            let group_text = &text[char_bytes[i] as usize..char_bytes[j] as usize];
            let rtl = match crate::first_strong_char(group_text, false) {
                Some(dir) => dir == crate::Direction::Rtl,
                None => line_rtl,
            };
            let gh = (gy1 - gy0).clamp(0.0, f32::MAX as f64) as f32;
            let step = (gx1 - gx0) / count as f64;
            for m in 0..count {
                let slot = if rtl { count - 1 - m } else { m };
                let sx0_f = gx0 + slot as f64 * step;
                let sx1_f = if slot + 1 == count { gx1 } else { gx0 + (slot + 1) as f64 * step };
                let sx0 = sx0_f.clamp(f32::MIN as f64, f32::MAX as f64) as f32;
                let sw = (sx1_f - sx0 as f64).clamp(f32::MIN_POSITIVE as f64, f32::MAX as f64) as f32;
                rects[i + m] = sanitize_rect([sx0, gy0 as f32, sw, gh]);
            }
        }
        i = j;
    }
}

impl PositionedText {
    /// Builds immutable positioned text once per page: one `[x, y, w, h]` rect in logical points
    /// per Unicode scalar value (`char`) of `text`.
    ///
    /// Empty or non-finite rects (`w <= 0.0 || h <= 0.0`) are allowed for `'\n'` and non-visual
    /// characters and are skipped visually while keeping character and byte indices aligned.
    /// Fewer rects than characters pad trailing characters with empty rects; extra rects are
    /// ignored. Identical or heavily overlapping adjacent rects (ligatures) are evenly subdivided
    /// across their shared horizontal span.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let pt = PositionedText::new("AB", vec![[0.0, 0.0, 8.0, 12.0], [8.0, 0.0, 8.0, 12.0]]);
    /// assert_eq!(pt.char_count(), 2);
    /// assert_eq!(pt.bounds(), [0.0, 0.0, 16.0, 12.0]);
    /// ```
    #[inline]
    pub fn new(text: impl Into<String>, rects: impl Into<Vec<[f32; 4]>>) -> Self {
        Self::new_inner(text.into(), rects.into())
    }

    fn new_inner(text: String, mut rects: Vec<[f32; 4]>) -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(1);
        let text_slice = &text[..text.floor_char_boundary(text.len().min(u32::MAX as usize))];

        let mut char_bytes = Vec::with_capacity(text_slice.len().saturating_add(1));
        for (b, _) in text_slice.char_indices() { char_bytes.push(b as u32); }
        let char_count = char_bytes.len();
        char_bytes.push(text_slice.len() as u32);

        rects.truncate(char_count);
        for r in &mut rects { *r = sanitize_rect(*r); }
        if rects.len() < char_count { rects.resize(char_count, [0.0; 4]); }

        // Split lines strictly on '\n', treating "\r\n" as one trailing break excluded from
        // visual characters.
        let bytes = text_slice.as_bytes();
        let mut lines = Vec::new();
        let (mut lbs, mut lcs) = (0usize, 0usize);
        for ci in 0..char_count {
            let b = char_bytes[ci] as usize;
            if bytes[b] == b'\n' {
                let has_cr = ci > lcs && b > lbs && bytes[b - 1] == b'\r';
                let (vbe, vce) = if has_cr { (b - 1, ci - 1) } else { (b, ci) };
                rects[ci] = [0.0; 4];
                if has_cr { rects[ci - 1] = [0.0; 4]; }
                lines.push(PositionedLine::empty(lbs, b + 1, vbe, lcs, vce));
                lbs = b + 1; lcs = ci + 1;
            }
        }
        if lbs < text_slice.len() {
            lines.push(PositionedLine::empty(lbs, text_slice.len(), text_slice.len(), lcs, char_count));
        }

        let (mut px0, mut py0, mut px1, mut py1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        let mut y_order = Vec::with_capacity(lines.len());
        let mut prev_rtl = false;
        for (li, line) in lines.iter_mut().enumerate() {
            let (cs, ve) = (line.char_start as usize, line.vis_char_end as usize);
            let (mut has_visual, mut geom_rtl) = (false, None);
            let (mut row_first, mut row_last) = (None::<[f32; 4]>, [0.0f32; 4]);
            for &r in &rects[cs..ve] {
                if !is_visual(r) { continue; }
                has_visual = true;
                match row_first {
                    None => { row_first = Some(r); row_last = r; }
                    Some(rf) if same_visual_row(rf, r) => row_last = r,
                    Some(rf) => {
                        let (f_mid, l_mid) = (rf[0] + rf[2] * 0.5, row_last[0] + row_last[2] * 0.5);
                        if (f_mid - l_mid).abs() > 0.01 { geom_rtl = Some(f_mid > l_mid); break; }
                        row_first = Some(r); row_last = r;
                    }
                }
            }
            if geom_rtl.is_none() && let Some(rf) = row_first {
                let (f_mid, l_mid) = (rf[0] + rf[2] * 0.5, row_last[0] + row_last[2] * 0.5);
                if (f_mid - l_mid).abs() > 0.01 { geom_rtl = Some(f_mid > l_mid); }
            }
            let line_text = &text_slice[line.byte_start as usize..line.vis_byte_end as usize];
            let rtl = if let Some(dir) = geom_rtl {
                dir
            } else if has_visual {
                crate::first_strong_char(line_text, false) == Some(crate::Direction::Rtl)
            } else {
                match crate::first_strong_char(line_text, false) {
                    Some(dir) => dir == crate::Direction::Rtl,
                    None => prev_rtl,
                }
            };
            line.rtl = rtl;
            prev_rtl = rtl;
            subdivide_ligatures(&mut rects, text_slice, &char_bytes, cs, ve, rtl);
            let (mut lx0, mut ly0, mut lx1, mut ly1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
            let (mut count, mut first, mut last) = (0u32, 0u32, 0u32);
            for (ci, &r) in rects.iter().enumerate().take(ve).skip(cs) {
                if is_visual(r) {
                    if count == 0 { first = ci as u32; }
                    last = ci as u32;
                    count += 1;
                    lx0 = lx0.min(r[0]); ly0 = ly0.min(r[1]);
                    lx1 = lx1.max(r[0] + r[2]); ly1 = ly1.max(r[1] + r[3]);
                }
            }
            if count > 0 {
                line.x0 = lx0; line.y0 = ly0; line.x1 = lx1; line.y1 = ly1;
                line.visual_count = count; line.first_visual = first; line.last_visual = last;
                px0 = px0.min(lx0); py0 = py0.min(ly0); px1 = px1.max(lx1); py1 = py1.max(ly1);
                y_order.push(YLineEntry { line_idx: li as u32, y0: ly0, y1: ly1, max_y1: 0.0 });
            }
        }

        // `line_idx` is unique, so the last tie-break makes the order total: unstable is exact.
        rune_core::sort::small_sort_unstable_by(&mut y_order, |a, b| {
            a.y0.total_cmp(&b.y0)
                .then_with(|| lines[a.line_idx as usize].x0.total_cmp(&lines[b.line_idx as usize].x0))
                .then_with(|| a.line_idx.cmp(&b.line_idx))
                .is_lt()
        });
        let mut run_max = f32::NEG_INFINITY;
        for e in &mut y_order { run_max = run_max.max(e.y1); e.max_y1 = run_max; }

        let bounds = if px0.is_finite() && py0.is_finite() && px1.is_finite() && py1.is_finite() {
            [
                px0,
                py0,
                (px1 as f64 - px0 as f64).clamp(0.0, f32::MAX as f64) as f32,
                (py1 as f64 - py0 as f64).clamp(0.0, f32::MAX as f64) as f32,
            ]
        } else {
            [0.0; 4]
        };
        let boxed_text: Box<str> = if text_slice.len() == text.len() {
            text.into_boxed_str()
        } else {
            text_slice.to_owned().into_boxed_str()
        };
        PositionedText {
            inner: Arc::new(PositionedTextInner {
                id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
                text: boxed_text,
                char_bytes: char_bytes.into_boxed_slice(),
                rects: rects.into_boxed_slice(),
                lines: lines.into_boxed_slice(),
                y_order: y_order.into_boxed_slice(),
                bounds,
            }),
            view_box: None,
        }
    }

    /// Sets the source coordinate space `[0..width, 0..height]` (matching `Shape::view_box`).
    ///
    /// Character boxes scale linearly onto the element's content box so zooming or resizing never
    /// rebuilds or copies the underlying text or geometry. Non-finite or non-positive dimensions
    /// clear the view box.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let page = PositionedText::new("A", vec![[10.0, 20.0, 8.0, 12.0]]).view_box(612.0, 792.0);
    /// assert_eq!(page.text(), "A");
    /// ```
    pub fn view_box(mut self, width: f32, height: f32) -> Self {
        self.view_box = (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0).then_some([width, height]);
        self
    }

    /// The full UTF-8 text in reading order.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let pt = PositionedText::new("hello", vec![[0.0, 0.0, 6.0, 12.0]; 5]);
    /// assert_eq!(pt.text(), "hello");
    /// ```
    pub fn text(&self) -> &str { &self.inner.text }

    /// Length of [`Self::text`] in UTF-8 bytes.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let pt = PositionedText::new("é", vec![[0.0, 0.0, 7.0, 12.0]]);
    /// assert_eq!(pt.len(), 2);
    /// assert_eq!(pt.char_count(), 1);
    /// ```
    pub fn len(&self) -> usize { self.inner.text.len() }

    /// Returns `true` when [`Self::text`] has zero bytes.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// assert!(PositionedText::new("", Vec::new()).is_empty());
    /// ```
    pub fn is_empty(&self) -> bool { self.inner.text.is_empty() }

    /// Number of Unicode scalar values (`char`s) in [`Self::text`].
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let pt = PositionedText::new("a🦀", vec![[0.0, 0.0, 8.0, 12.0], [8.0, 0.0, 12.0, 12.0]]);
    /// assert_eq!(pt.char_count(), 2);
    /// ```
    pub fn char_count(&self) -> usize { self.inner.rects.len() }

    /// Tight visual bounding box `[x, y, w, h]` of all non-empty visual characters in source
    /// coordinates, or `[0.0; 4]` when there are no visual boxes.
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let pt = PositionedText::new("AB", vec![[10.0, 20.0, 8.0, 12.0], [18.0, 20.0, 9.0, 14.0]]);
    /// assert_eq!(pt.bounds(), [10.0, 20.0, 17.0, 14.0]);
    /// ```
    pub fn bounds(&self) -> [f32; 4] { self.inner.bounds }

    /// Exact resident memory footprint in bytes of the shared backing allocation (struct plus text,
    /// character offsets, rects, line records, and spatial index).
    ///
    /// ```
    /// use rune_text::PositionedText;
    ///
    /// let small = PositionedText::new("A", vec![[0.0, 0.0, 8.0, 12.0]]);
    /// let bigger = PositionedText::new("A".repeat(100), vec![[0.0, 0.0, 8.0, 12.0]; 100]);
    /// assert!(bigger.byte_size() > small.byte_size());
    /// ```
    pub fn byte_size(&self) -> usize {
        size_of::<PositionedTextInner>()
            + self.inner.text.len()
            + self.inner.char_bytes.len() * size_of::<u32>()
            + self.inner.rects.len() * size_of::<[f32; 4]>()
            + self.inner.lines.len() * size_of::<PositionedLine>()
            + self.inner.y_order.len() * size_of::<YLineEntry>()
    }

    // -----------------------------------------------------------------------------------------
    // Hidden runtime & accessibility geometry helpers (consumed by `crates/rune`)
    // -----------------------------------------------------------------------------------------

    #[doc(hidden)] pub fn id(&self) -> u64 { self.inner.id }
    #[doc(hidden)] pub fn view_box_size(&self) -> Option<[f32; 2]> { self.view_box }
    #[doc(hidden)] pub fn line_count(&self) -> usize { self.inner.lines.len() }

    /// Source-to-element scale factors `[sx, sy]` for an element whose content box is
    /// `content_w` × `content_h` logical points. Returns `[1.0, 1.0]` when no view box is set.
    #[doc(hidden)]
    pub fn scale_for(&self, content_w: f32, content_h: f32) -> [f32; 2] {
        match self.view_box {
            Some([vw, vh]) => [
                if content_w.is_finite() && content_w > 0.0 { content_w / vw } else { 0.0 },
                if content_h.is_finite() && content_h > 0.0 { content_h / vh } else { 0.0 },
            ],
            None => [1.0, 1.0],
        }
    }

    /// Lazy iterator over `<= 255`-character AccessKit chunks covering every line in reading order.
    #[doc(hidden)]
    pub fn a11y_lines(&self) -> PositionedA11yLines<'_> {
        PositionedA11yLines {
            text: self,
            line_idx: 0,
            char_cursor: self.inner.lines.first().map_or(0, |l| l.char_start as usize),
            emitted_for_line: false,
        }
    }

    /// Whether visual character `ci` on line `line_idx` progresses right-to-left, resolving
    /// mixed-direction runs (e.g. LTR digits inside an RTL line) from adjacent visual geometry.
    pub(super) fn char_is_rtl(&self, line_idx: usize, ci: usize) -> bool {
        let line = &self.inner.lines[line_idx];
        let (cs, ve) = (line.char_start as usize, line.vis_char_end as usize);
        if ci < cs || ci >= ve { return line.rtl; }
        let rects = &self.inner.rects;
        let r = rects[ci];
        if !is_visual(r) { return line.rtl; }
        let (lo, hi) = (r[0], r[0] + r[2]);
        let mid = lo + r[2] * 0.5;
        let mut prev: Option<(f32, f32)> = None;
        for &pr in rects[cs..ci].iter().rev() {
            if !is_visual(pr) { continue; }
            if !same_visual_row(r, pr) { break; }
            let pmid = pr[0] + pr[2] * 0.5;
            if (pmid - mid).abs() > 0.01 {
                let gap = (pr[0] - hi).max(lo - (pr[0] + pr[2])).max(0.0);
                prev = Some((gap, pmid));
                break;
            }
        }
        let mut next: Option<(f32, f32)> = None;
        for &nr in &rects[(ci + 1)..ve] {
            if !is_visual(nr) { continue; }
            if !same_visual_row(r, nr) { break; }
            let nmid = nr[0] + nr[2] * 0.5;
            if (nmid - mid).abs() > 0.01 {
                let gap = (nr[0] - hi).max(lo - (nr[0] + nr[2])).max(0.0);
                next = Some((gap, nmid));
                break;
            }
        }
        match (next, prev) {
            (Some((ng, nmid)), Some((pg, pmid))) => {
                if ng <= pg + 1e-4 { nmid < mid } else { pmid > mid }
            }
            (Some((_, nmid)), None) => nmid < mid,
            (None, Some((_, pmid))) => pmid > mid,
            (None, None) => {
                let ch = &self.inner.text[self.inner.char_bytes[ci] as usize..self.inner.char_bytes[ci + 1] as usize];
                match crate::first_strong_char(ch, false) {
                    Some(dir) => dir == crate::Direction::Rtl,
                    None => line.rtl,
                }
            }
        }
    }

    fn blank_line_rect(&self, line_idx: usize) -> Option<[f32; 4]> {
        let lines = &self.inner.lines;
        let prev = lines[..line_idx].iter().rfind(|l| l.visual_count > 0);
        let next = lines[line_idx + 1..].iter().find(|l| l.visual_count > 0);
        match (prev, next) {
            (Some(p), Some(n)) if n.y0 > p.y1 => {
                let x = if p.rtl { p.x1 } else { p.x0 };
                Some([x, p.y1, 0.0, (n.y0 - p.y1).min((p.y1 - p.y0).max(1.0)).max(1.0)])
            }
            (Some(p), _) => {
                let x = if p.rtl { p.x1 } else { p.x0 };
                Some([x, p.y1, 0.0, (p.y1 - p.y0).max(1.0)])
            }
            (None, Some(n)) => {
                let x = if n.rtl { n.x1 } else { n.x0 };
                let nh = (n.y1 - n.y0).max(1.0);
                Some([x, (n.y0 - nh).max(0.0), 0.0, nh])
            }
            (None, None) => None,
        }
    }
}

impl Iterator for PositionedA11yLines<'_> {
    type Item = PositionedA11yChunk;

    fn next(&mut self) -> Option<Self::Item> {
        let inner = &self.text.inner;
        let line = inner.lines.get(self.line_idx)?;
        let li = self.line_idx;
        let vis_end = line.vis_char_end as usize;
        let break_bytes = (line.byte_end - line.vis_byte_end) as usize;
        let has_break = break_bytes > 0;
        let continues_line = self.emitted_for_line;

        let scan_limit = (self.char_cursor + A11Y_MAX_CHARS + 1).min(vis_end);
        let mut row_anchor: Option<[f32; 4]> = None;
        let mut chunk_rtl: Option<bool> = None;
        let mut prev_ltr_end = f32::NEG_INFINITY;
        let mut prev_rtl_start = f32::INFINITY;
        let mut run_end = self.char_cursor;
        while run_end < scan_limit {
            let r = inner.rects[run_end];
            if is_visual(r) {
                if row_anchor.is_some_and(|ar| !same_visual_row(ar, r)) { break; }
                let c_rtl = self.text.char_is_rtl(li, run_end);
                match chunk_rtl {
                    None => {
                        row_anchor = Some(r);
                        chunk_rtl = Some(c_rtl);
                        prev_ltr_end = r[0] + r[2];
                        prev_rtl_start = r[0];
                    }
                    Some(dir) if dir != c_rtl => break,
                    Some(false) => {
                        if r[0] + 1e-3 < prev_ltr_end { break; }
                        prev_ltr_end = prev_ltr_end.max(r[0] + r[2]);
                    }
                    Some(true) => {
                        if r[0] + r[2] - 1e-3 > prev_rtl_start { break; }
                        prev_rtl_start = prev_rtl_start.min(r[0]);
                    }
                }
            }
            run_end += 1;
        }
        let chunk_rtl = chunk_rtl.unwrap_or(line.rtl);
        let rem_run = run_end.saturating_sub(self.char_cursor);
        let trailing_break = has_break && run_end == vis_end;
        let take_vis = if rem_run + usize::from(trailing_break) <= A11Y_MAX_CHARS {
            rem_run
        } else if rem_run == A11Y_MAX_CHARS && trailing_break {
            A11Y_MAX_CHARS - 1
        } else {
            A11Y_MAX_CHARS
        };
        let chunk_vis_end = self.char_cursor + take_vis;
        let include_break = trailing_break && chunk_vis_end == vis_end;
        let byte_start = inner.char_bytes[self.char_cursor] as usize;
        let byte_end = if include_break { line.byte_end as usize } else { inner.char_bytes[chunk_vis_end] as usize };

        let cap = take_vis + usize::from(include_break);
        let (mut lengths, mut positions, mut widths) = (Vec::with_capacity(cap), Vec::with_capacity(cap), Vec::with_capacity(cap));
        let (mut cx0, mut cy0, mut cx1, mut cy1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for &r in &inner.rects[self.char_cursor..chunk_vis_end] {
            if is_visual(r) {
                cx0 = cx0.min(r[0]); cy0 = cy0.min(r[1]);
                cx1 = cx1.max(r[0] + r[2]); cy1 = cy1.max(r[1] + r[3]);
            }
        }
        let rect = if cx0.is_finite() {
            [cx0, cy0, (cx1 - cx0).max(0.0), (cy1 - cy0).max(0.0)]
        } else {
            self.text.blank_line_rect(li).unwrap_or([0.0; 4])
        };

        let mut last_end = 0.0f32;
        for ci in self.char_cursor..chunk_vis_end {
            lengths.push((inner.char_bytes[ci + 1] - inner.char_bytes[ci]) as u8);
            let r = inner.rects[ci];
            if is_visual(r) {
                let raw = if chunk_rtl {
                    (rect[0] + rect[2] - (r[0] + r[2])).max(0.0)
                } else {
                    (r[0] - rect[0]).max(0.0)
                };
                let pos = raw.max(positions.last().copied().unwrap_or(0.0));
                positions.push(pos); widths.push(r[2]);
                last_end = last_end.max(pos + r[2]);
            } else {
                positions.push(last_end); widths.push(0.0);
            }
        }
        if include_break {
            lengths.push(break_bytes as u8);
            positions.push(rect[2].max(last_end));
            widths.push(0.0);
        }

        if chunk_vis_end < vis_end {
            self.char_cursor = chunk_vis_end;
            self.emitted_for_line = true;
        } else {
            self.line_idx += 1;
            self.char_cursor = inner.lines.get(self.line_idx).map_or(0, |l| l.char_start as usize);
            self.emitted_for_line = false;
        }

        Some(PositionedA11yChunk { line_idx: li, range: byte_start..byte_end, rect, lengths, positions, widths, rtl: chunk_rtl, continues_line })
    }
}

const _: fn() = || {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<PositionedText>();
};

#[cfg(test)]
#[path = "positioned_tests.rs"]
mod tests;
