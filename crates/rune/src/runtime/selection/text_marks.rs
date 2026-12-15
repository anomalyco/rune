//! Text a view keeps painted as selected after the selection has gone ([`Cx::mark_texts`]), as a
//! web page paints a CSS custom highlight styled like its `::selection`: a quote's source in a
//! transcript while its comment is written, say. Each mark names a text by path and a range of
//! its bytes, with the bytes it held then; it paints only while the text still holds them there,
//! so a text that changed under it never lights up something else.
use super::*;
use std::ops::Range;

/// A range of an [`El::selectable`](crate::El::selectable) text to paint as selected
/// ([`Cx::mark_texts`]): the text's path ([`ElementInfo::path`](crate::ElementInfo)), the
/// bytes of its content, and what they held when marked. Take one from a selection with
/// [`SelectedText::mark`](crate::SelectedText::mark).
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TextMark {
    path: String,
    range: Range<usize>,
    text: String,
}

impl TextMark {
    /// Bytes `range` of the text at `path`, which hold `text`.
    pub fn new(path: impl Into<String>, range: Range<usize>, text: impl Into<String>) -> TextMark {
        TextMark { path: path.into(), range, text: text.into() }
    }
    /// The text's path.
    pub fn path(&self) -> &str { &self.path }
    /// The marked bytes of the text's content.
    pub fn range(&self) -> Range<usize> { self.range.clone() }
    /// What the marked bytes held.
    pub fn text(&self) -> &str { &self.text }
}

impl cx::CxCore {
    pub(crate) fn mark_texts(&mut self, marks: impl IntoIterator<Item = TextMark>) {
        let mut all = self.defaults.marks.to_vec();
        all.extend(marks);
        self.defaults.marks = all.into();
    }
}

impl<S> Cx<S> {
    /// Paints `marks` as the selection paints, in each text's own selection colour
    /// ([`El::selection_color`](crate::El::selection_color)), while the view keeps declaring
    /// them: one square box per line of each mark, a line tall and as wide as its glyphs, with
    /// no newline's width at a line's end, as a CSS custom highlight's background is drawn over
    /// a text's line boxes. A mark whose text has gone, isn't mounted, or no longer holds the
    /// marked bytes there paints nothing. Set them on every run of the view; a later call adds
    /// to the earlier ones.
    #[inline(always)]
    pub fn mark_texts(&mut self, marks: impl IntoIterator<Item = TextMark>) {
        self.core.mark_texts(marks);
    }
}

impl RuntimeCore {
    /// The marks the view declared, as (node, start, end) for each mounted text that still
    /// holds its marked bytes, in node order.
    #[cfg(test)]
    pub(in crate::runtime) fn mark_ranges(&self) -> Vec<(usize, usize, usize)> {
        let mut out = Vec::new();
        self.mark_ranges_into(&mut out);
        out
    }

    /// Writes the marks the view declared as `(node, start, end)` into `out` in node order,
    /// reusing `out`'s capacity without allocating a temporary per-frame `HashMap`.
    pub(in crate::runtime) fn mark_ranges_into(&self, out: &mut Vec<(usize, usize, usize)>) {
        out.clear();
        if self.commit.defaults.marks.is_empty() {
            return;
        }
        for m in self.commit.defaults.marks.iter() {
            if m.range.is_empty() {
                continue;
            }
            let Some(i) = self.tree.index_of_path(m.path.as_str()) else {
                continue;
            };
            if self.subtree_exiting(i) || self.tree.nodes[i].input.is_some() {
                continue;
            }
            let content = self.content_of(i);
            if content.get(m.range.clone()) == Some(m.text.as_str()) {
                out.push((i, m.range.start, m.range.end));
            }
        }
        // Zero-allocation stable in-place insertion sort by node index (O(M) when already in
        // node order, preserving declaration order for multiple marks on the same node).
        for idx in 1..out.len() {
            let item = out[idx];
            let mut pos = idx;
            while pos > 0 && out[pos - 1].0 > item.0 {
                out[pos] = out[pos - 1];
                pos -= 1;
            }
            out[pos] = item;
        }
    }
}

/// Pushes the boxes of mark `a..b` of `layout`'s `content`, drawn at `origin` (device px) `k`
/// times its size: square, one per line, the line box tall, each line's run of glyphs wide
/// without the newline that may end it.
/// `laid` maps content bytes to the layout's (an elided text's differ).
#[allow(clippy::too_many_arguments)]
pub(in crate::runtime) fn push_mark(
    out: &mut Vec<Instance>,
    sel_rects: &mut Vec<usize>,
    flow: TextFlow<'_>,
    content: &str,
    (a, b): (usize, usize),
    laid: impl Fn(usize, usize) -> (usize, usize),
    origin: [f32; 2],
    k: f32,
    fill: [f32; 4],
    clip: [f32; 4],
    fade: [f32; 4],
) {
    let Some(marked) = content.get(a..b) else { return };
    let mut at = a;
    for line in marked.split_inclusive('\n') {
        let (from, to) = laid(at, at + line.trim_end_matches(['\n', '\r']).len());
        for (bb, _) in flow.range_boxes(from, to, true) {
            let mut rect = pixel_rect(origin, bb, k);
            if !super::visibility::rect_in_clip(rect, clip) { continue; }
            super::selectable::clamp_vertical_overlap(out, sel_rects, &mut rect, fill, clip);
            if rect[3] <= 0.0 { continue; }
            let idx = out.len();
            out.push(rect_inst(rect, fill, 0.0, clip, fade));
            sel_rects.push(idx);
        }
        at += line.len();
    }
}

/// A highlight's box from text at `origin` drawn `k` times its size, its edges on the device grid,
/// as Chromium snaps a selection's rect: hard-edged wherever the text's origin falls.
pub(in crate::runtime) fn pixel_rect(origin: [f32; 2], bb: crate::text::BoundingBox, k: f32) -> [f32; 4] {
    let [x0, y0, x1, y1] = [origin[0] + bb.x0 as f32 * k, origin[1] + bb.y0 as f32 * k, origin[0] + bb.x1 as f32 * k, origin[1] + bb.y1 as f32 * k].map(f32::round);
    [x0, y0, x1 - x0, y1 - y0]
}
