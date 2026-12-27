//! Cell-parity check and bounded per-`AsciiLine` cache for weight/slant-only spans in fixed-pitch
//! fonts, allowing off-screen bold/italic ASCII lines to stay deferred as waiting runs.

use super::super::*;
use super::{AsciiFastBreak, AsciiLine};

const SPAN_CELL_CAP: usize = 16;

/// Bounded ring cache of the last 16 `(weight_bits, italic) -> keeps_cells` answers for one
/// [`AsciiLine`]. Lives inside `AsciiLine`, so it is discarded automatically whenever `self.ascii`
/// clears on font or feature changes.
#[derive(Clone, Copy, Default)]
pub(in crate::paragraphs) struct SpanCellCache {
    entries: [(Option<u32>, bool, bool); SPAN_CELL_CAP],
    len: u8,
    next: u8,
}

impl SpanCellCache {
    #[inline]
    fn get(&self, key: (Option<u32>, bool)) -> Option<bool> {
        let n = self.len as usize;
        for &(w, it, ok) in &self.entries[..n] {
            if (w, it) == key {
                return Some(ok);
            }
        }
        None
    }

    #[inline]
    fn insert(&mut self, key: (Option<u32>, bool), ok: bool) {
        let n = self.len as usize;
        for entry in &mut self.entries[..n] {
            if (entry.0, entry.1) == key {
                entry.2 = ok;
                return;
            }
        }
        let slot = self.next as usize;
        self.entries[slot] = (key.0, key.1, ok);
        self.next = ((slot + 1) % SPAN_CELL_CAP) as u8;
        if n < SPAN_CELL_CAP {
            self.len = (n + 1) as u8;
        }
    }
}

/// Returns `(weight_bits, italic)` when `s` changes only weight and/or slant (plus optional
/// foreground colour), and `None` when it sets `mono`, `size`, `bg`, `bg_pad`, or `underline`.
#[inline]
fn weight_or_slant_key(s: &Span) -> Option<(Option<u32>, bool)> {
    if s.mono || s.size.is_some() || s.bg.is_some() || s.underline.is_some() || s.bg_pad != 0.0 {
        return None;
    }
    Some((s.weight.map(f32::to_bits), s.italic))
}

impl AsciiLine {
    /// Whether every printable ASCII character occupies one unkerned, untracked cell whose advance
    /// cannot be changed by active LTR substitutions.
    #[inline]
    pub(in crate::paragraphs) fn is_one_cell_each(&self) -> bool {
        self.fixed_pitch
            && self.kern.is_none()
            && !self.has_letter_spacing
            && (self.ltr_substitutions_keep_advances
                || matches!(self.fast_break, AsciiFastBreak::Unconditional))
    }

    /// Whether `face`, applied to part of an LTR line in `self`, leaves that line's width, height,
    /// baseline, and selection/caret vertical extents unchanged. The span boundary also splits what
    /// `self`'s own substitutions see, so neither face may change an advance.
    pub(in crate::paragraphs) fn has_cells_of(&self, face: &AsciiLine) -> bool {
        let bits = |a: &AsciiLine| {
            [
                a.height,
                a.line_height,
                a.over,
                a.box_bounds[0],
                a.box_bounds[1],
                a.caret_bounds[0],
                a.caret_bounds[1],
                a.extents[0],
                a.extents[1],
            ]
            .map(f32::to_bits)
        };
        self.is_one_cell_each()
            && face.is_one_cell_each()
            && bits(self) == bits(face)
            && self.advance.iter().zip(&face.advance).all(|(a, b)| a.to_bits() == b.to_bits())
    }

    /// Whether `s` was verified (via [`TextSystem::warm_ascii_span_cells`]) to preserve `self`'s
    /// exact fixed-pitch cell metrics on an LTR single-line printable-ASCII paragraph.
    #[inline]
    pub(in crate::paragraphs) fn span_keeps_cells(&self, s: &Span) -> bool {
        if !self.is_one_cell_each() {
            return false;
        }
        let Some(key) = weight_or_slant_key(s) else {
            return false;
        };
        self.span_cells.borrow().get(key) == Some(true)
    }
}

impl TextSystem {
    /// Populates `ascii`'s bounded weight/slant cell-parity cache for up to 16 distinct
    /// weight/slant-only spans in `layout_spans` when spans are disjoint and `ascii` is a
    /// fixed-pitch one-cell-per-character face.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn warm_ascii_span_cells(
        &mut self,
        ascii: &AsciiLine,
        style: TextStyle,
        scale: f32,
        wrap_anywhere: bool,
        element_features: &[([u8; 4], u16)],
        layout_spans: &[Span],
        disjoint_spans: bool,
    ) {
        if !disjoint_spans || layout_spans.is_empty() || !ascii.is_one_cell_each() {
            return;
        }
        let mut misses = 0usize;
        for s in layout_spans {
            if s.start >= s.end {
                continue;
            }
            let Some(key) = weight_or_slant_key(s) else {
                continue;
            };
            if ascii.span_cells.borrow().get(key).is_some() {
                continue;
            }
            if misses >= SPAN_CELL_CAP {
                break;
            }
            misses += 1;
            let mut st = style;
            if let Some(w) = s.weight {
                st.weight = w;
            }
            if s.italic {
                st.italic = true;
            }
            let ok = if st.weight.to_bits() == style.weight.to_bits() && st.italic == style.italic {
                true
            } else {
                self.ascii_line_with(st, scale, wrap_anywhere, element_features)
                    .is_some_and(|face| ascii.has_cells_of(&face))
            };
            ascii.span_cells.borrow_mut().insert(key, ok);
        }
    }
}
