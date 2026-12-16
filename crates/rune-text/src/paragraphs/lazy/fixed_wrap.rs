//! Exact line-breaking and tab-stop measurement for deferred fixed-pitch ASCII paragraphs.
//!
//! Matches `layout::rich::tabs`, `engine::analyze`, `engine::break_table`, and
//! `engine::breaker::step` without shaping a `BrokenParagraph`, allowing wrapped monospace lines
//! and lines containing `\t` to remain compact waiting records until visible or queried.

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::ops::ControlFlow;

use super::super::{Alignment, Family, TextInput};
use super::{AsciiLine, AsciiPairCache, Lazy, advance_waiting_y, printable_or_tab, tab_advance};

/// Maximum source-paragraph byte length deferred via proportional `AsciiShapeTable` wrapping.
pub(in crate::paragraphs) const PROP_WRAP_MAX_BYTES: usize = 2_048;

/// Configuration for exact deferred printable-ASCII line breaking (fixed-pitch with `\t`, or
/// `AsciiShapeTable`-verified proportional printable ASCII without `\t`).
#[derive(Clone, Copy, Debug)]
pub(in crate::paragraphs) struct FixedWrapCfg {
    pub(in crate::paragraphs) max_width: f32,
    pub(in crate::paragraphs) scale: f32,
    pub(in crate::paragraphs) mono_style: bool,
    pub(in crate::paragraphs) tab_columns: u8,
    pub(in crate::paragraphs) wrap_anywhere: bool,
    pub(in crate::paragraphs) proportional: bool,
}

/// Measured summary of one source line (no `\n`) broken under [`FixedWrapCfg`].
#[derive(Clone, Copy, Debug)]
pub(in crate::paragraphs) struct FixedWrapMetrics {
    pub(in crate::paragraphs) height: f32,
    pub(in crate::paragraphs) widths: [f32; 2],
    pub(in crate::paragraphs) lines: u32,
    pub(in crate::paragraphs) has_tab: bool,
}

/// One visual line emitted while breaking a single `\n`-free source line.
#[derive(Clone, Copy, Debug)]
pub(in crate::paragraphs) struct FixedVisualLine {
    /// Byte start relative to the source line.
    pub(in crate::paragraphs) start: usize,
    /// Byte end relative to the source line.
    pub(in crate::paragraphs) end: usize,
    /// Logical column (counting tabs from the source-line start, never reset on soft wrap) at `start`.
    pub(in crate::paragraphs) start_col: u32,
    /// Forward-summed line advance including trailing whitespace (device px).
    pub(in crate::paragraphs) advance: f32,
    /// Hanging trailing whitespace advance excluded from `width` and alignment free space.
    pub(in crate::paragraphs) hanging: f32,
    /// `true` when this line ended at a soft wrap (`Regular` / `Emergency`), `false` on the last line.
    pub(in crate::paragraphs) soft_wrap_end: bool,
}

#[derive(Clone, Copy)]
struct BreakPoint {
    idx: usize,
    x: f32,
    col: u32,
    ws_start: usize,
    trailing_ws: f32,
}

#[inline]
fn printable_ascii_mask(bytes: &[u8]) -> Option<u128> {
    let mut mask = 0_u128;
    for &b in bytes {
        if !(0x20..0x7f).contains(&b) {
            return None;
        }
        mask |= 1_u128 << b;
    }
    Some(mask)
}

#[inline]
const fn norm_break_char(b: u8) -> char {
    if b == b'\t' { ' ' } else { b as char }
}

/// Matches `engine::analyze::try_analyze_ascii_fast` after `replace_tabs_with_spaces`.
#[inline]
const fn is_soft_wrap_before(bytes: &[u8], i: usize) -> bool {
    if i == 0 {
        return false;
    }
    let ch = norm_break_char(bytes[i]);
    let prev = norm_break_char(bytes[i - 1]);
    let pp = if i >= 2 { Some(norm_break_char(bytes[i - 2])) } else { None };
    match crate::engine::break_table::chromium_break_override(pp, prev, ch) {
        Some(v) => v,
        None => false,
    }
}

impl FixedWrapCfg {
    /// Whether `spec` qualifies at the input/layout level for fixed-pitch wrapped waiting deferral.
    /// Scoped to editable inputs so read-only `by_line` layouts keep single-line-only waiting runs.
    #[inline]
    pub(in crate::paragraphs) fn input_eligible(
        input: bool,
        spec: &TextInput<'_>,
        align: Alignment,
        can_defer: bool,
    ) -> bool {
        input
            && can_defer
            && spec.hanging_indent.is_none()
            && !spec.total_fit
            && align != Alignment::Justify
    }

    /// Builds a [`FixedWrapCfg`] when `max_width` is finite and strictly positive and `ascii` is
    /// either an unkerned fixed-pitch face (allowing `\t`) or carries a verified
    /// `AsciiShapePlan` (printable ASCII only, no `\t`, `<= PROP_WRAP_MAX_BYTES`).
    #[inline]
    pub(in crate::paragraphs) fn from_ascii(
        ascii: &AsciiLine,
        family: Family,
        scale: f32,
        max_width: Option<f32>,
        mono_tab_columns: NonZeroU8,
        wrap_anywhere: bool,
    ) -> Option<Self> {
        let mw = max_width.filter(|w| w.is_finite() && *w > 0.0)?;
        if !scale.is_finite()
            || scale <= 0.0
            || !ascii.height.is_finite()
            || ascii.height <= 0.0
        {
            return None;
        }
        let proportional = if ascii.fixed_pitch && ascii.kern.is_none() {
            false
        } else if ascii.shape_plan.is_some() {
            true
        } else {
            return None;
        };
        Some(Self {
            max_width: mw,
            scale,
            mono_style: !proportional && matches!(family, Family::Mono | Family::SystemMono),
            tab_columns: mono_tab_columns.get(),
            wrap_anywhere,
            proportional,
        })
    }

    /// Reconstructs a [`FixedWrapCfg`] from an attached [`Lazy`] payload.
    #[inline]
    pub(in crate::paragraphs) fn from_lazy(
        lazy: &Lazy,
        max_width: Option<f32>,
        align: Alignment,
    ) -> Option<Self> {
        if !lazy.spans.is_empty() || align == Alignment::Justify {
            return None;
        }
        Self::from_ascii(
            &lazy.ascii,
            lazy.style.family,
            lazy.scale,
            max_width,
            lazy.mono_tab_columns,
            lazy.wrap_anywhere,
        )
    }

    /// Whether a printable-ASCII (`0x20..=0x7E`) source paragraph can be deferred as wrapped
    /// waiting text without re-shaping under a narrower width.
    #[inline]
    pub(in crate::paragraphs) fn can_defer_printable(self, ascii: &AsciiLine, bytes: &[u8]) -> bool {
        if !self.proportional {
            return true;
        }
        if bytes.len() > PROP_WRAP_MAX_BYTES {
            return false;
        }
        let Some(plan) = ascii.shape_plan.as_ref() else { return false };
        let Some(used_mask) = printable_ascii_mask(bytes) else { return false };
        plan.table.can_shape(bytes, used_mask, true, true)
    }

    /// Advances `column` across `b` (followed by paragraph-level `next`) and returns its
    /// device-px advance (widening `\t` to the next monospace tab stop matching
    /// `mono_tab_stops_with_styles` / `mono_tab_widening_for_keep` on fixed-pitch faces).
    #[inline]
    pub(in crate::paragraphs) fn byte_advance(
        self,
        ascii: &AsciiLine,
        b: u8,
        next: Option<u8>,
        column: &mut u32,
    ) -> f32 {
        if self.proportional {
            *column = column.saturating_add(1);
            ascii.exact_char_advance(b, next)
        } else if b == b'\t' {
            let fill = if self.mono_style && self.tab_columns > 1 {
                let stop = u32::from(self.tab_columns);
                stop - (*column % stop)
            } else {
                1
            };
            *column = column.saturating_add(fill);
            tab_advance(ascii.advance[0], self.scale, fill)
        } else if (0x20..0x7f).contains(&b) {
            *column = column.saturating_add(1);
            ascii.advance[(b - 0x20) as usize]
        } else {
            0.0
        }
    }

    /// Measures `words` (one `\n`-free source line) using exact greedy breaking.
    pub(in crate::paragraphs) fn measure_line(
        self,
        ascii: &AsciiLine,
        words: &str,
        eligible_known: bool,
    ) -> Option<FixedWrapMetrics> {
        self.measure_line_with_pairs(ascii, words, eligible_known, None)
    }

    /// Like [`Self::measure_line`], reusing a pass-scoped exact `95 x 95` pair-advance table from
    /// `pairs` once cumulative scanned bytes reach `PAIR_TABLE_MIN_BYTES`.
    ///
    /// In proportional mode, `eligible_known` is never trusted to skip `AsciiShapeTable::can_shape`.
    pub(in crate::paragraphs) fn measure_line_with_pairs(
        self,
        ascii: &AsciiLine,
        words: &str,
        eligible_known: bool,
        pairs: Option<&AsciiPairCache>,
    ) -> Option<FixedWrapMetrics> {
        let bytes = words.as_bytes();
        if bytes.is_empty() {
            return None;
        }
        let has_tab = if self.proportional {
            if !self.can_defer_printable(ascii, bytes) {
                return None;
            }
            false
        } else {
            if !eligible_known && !printable_or_tab(bytes) {
                return None;
            }
            bytes.contains(&b'\t')
        };
        let mut width = 0.0f32;
        let mut full_width = 0.0f32;
        let mut lines = 0u32;
        if let ControlFlow::Continue(()) =
            self.for_each_visual_line(ascii, bytes, has_tab, pairs, |vl| {
                width = width.max(vl.advance - vl.hanging);
                full_width = full_width.max(vl.advance);
                lines = lines.saturating_add(1);
                ControlFlow::<()>::Continue(())
            })
        {}
        let lines = lines.max(1);
        let height = advance_waiting_y(0.0, lines, ascii.height) as f32;
        Some(FixedWrapMetrics { height, widths: [width, full_width], lines, has_tab })
    }

    /// Streams each visual line of a validated printable-ASCII (plus `\t` when fixed-pitch) source
    /// line `bytes`, stopping early if `f` returns [`ControlFlow::Break`].
    pub(in crate::paragraphs) fn for_each_visual_line<R>(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
        has_tab: bool,
        pairs: Option<&AsciiPairCache>,
        mut f: impl FnMut(FixedVisualLine) -> ControlFlow<R>,
    ) -> ControlFlow<R> {
        if bytes.is_empty() {
            return f(FixedVisualLine {
                start: 0,
                end: 0,
                start_col: 0,
                advance: 0.0,
                hanging: 0.0,
                soft_wrap_end: false,
            });
        }
        let avail = self.max_width;
        if !self.proportional && !has_tab && bytes.len() as f32 * ascii.widest <= avail {
            let mut adv = 0.0f32;
            for &b in bytes {
                adv += ascii.advance[(b - 0x20) as usize];
            }
            if adv <= avail {
                return f(FixedVisualLine {
                    start: 0,
                    end: bytes.len(),
                    start_col: 0,
                    advance: adv,
                    hanging: 0.0,
                    soft_wrap_end: false,
                });
            }
        }
        let prop = self.proportional;
        let pair_table = if prop { pairs.and_then(|c| c.exact_table(ascii)) } else { None };
        let adv_at = |idx: usize| -> f32 {
            let b = bytes[idx];
            if prop {
                let next = bytes.get(idx + 1).copied();
                if let Some(t) = pair_table {
                    t.advance(b, next)
                } else {
                    ascii.exact_char_advance(b, next)
                }
            } else {
                ascii.advance[(b - 0x20) as usize]
            }
        };
        let sum_ws_rev = |ws_start: usize, end: usize| -> f32 {
            let mut sum = 0.0_f32;
            let mut j = end;
            while j > ws_start {
                j -= 1;
                sum += adv_at(j);
            }
            sum
        };
        let mut line_start = 0usize;
        let mut line_start_col = 0u32;
        let mut i = 0usize;
        let mut cur_x = 0.0f32;
        let mut column = 0u32;
        let mut ws_start = 0usize;
        let mut trailing_ws = 0.0f32;
        let mut soft_break: Option<BreakPoint> = None;
        let mut emerg_break: Option<BreakPoint> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if cur_x != 0.0 {
                if is_soft_wrap_before(bytes, i) {
                    soft_break =
                        Some(BreakPoint { idx: i, x: cur_x, col: column, ws_start, trailing_ws });
                } else if self.wrap_anywhere {
                    emerg_break =
                        Some(BreakPoint { idx: i, x: cur_x, col: column, ws_start, trailing_ws });
                }
            }
            let mut next_col = column;
            let adv = if has_tab {
                self.byte_advance(ascii, b, bytes.get(i + 1).copied(), &mut next_col)
            } else {
                next_col = next_col.saturating_add(1);
                adv_at(i)
            };
            let next_x = cur_x + adv;
            let hangs_full = b == b' ' || b == b'\t';
            if next_x <= avail || hangs_full {
                cur_x = next_x;
                column = next_col;
                if hangs_full {
                    if has_tab {
                        trailing_ws += adv;
                    }
                } else {
                    ws_start = i + 1;
                    trailing_ws = 0.0;
                }
                i += 1;
            } else if let Some(bp) = soft_break.take() {
                emerg_break = None;
                let hanging =
                    if has_tab { bp.trailing_ws } else { sum_ws_rev(bp.ws_start, bp.idx) };
                f(FixedVisualLine {
                    start: line_start,
                    end: bp.idx,
                    start_col: line_start_col,
                    advance: bp.x,
                    hanging,
                    soft_wrap_end: true,
                })?;
                line_start = bp.idx;
                line_start_col = bp.col;
                i = bp.idx;
                column = bp.col;
                cur_x = 0.0;
                ws_start = bp.idx;
                trailing_ws = 0.0;
            } else if let Some(bp) = emerg_break.take() {
                let hanging =
                    if has_tab { bp.trailing_ws } else { sum_ws_rev(bp.ws_start, bp.idx) };
                f(FixedVisualLine {
                    start: line_start,
                    end: bp.idx,
                    start_col: line_start_col,
                    advance: bp.x,
                    hanging,
                    soft_wrap_end: true,
                })?;
                line_start = bp.idx;
                line_start_col = bp.col;
                i = bp.idx;
                column = bp.col;
                cur_x = 0.0;
                ws_start = bp.idx;
                trailing_ws = 0.0;
            } else {
                cur_x = next_x;
                column = next_col;
                if hangs_full {
                    if has_tab {
                        trailing_ws += adv;
                    }
                } else {
                    ws_start = i + 1;
                    trailing_ws = 0.0;
                }
                i += 1;
            }
        }
        if line_start < bytes.len() {
            let raw_hang = if ws_start >= bytes.len() {
                None
            } else if has_tab {
                Some(trailing_ws)
            } else {
                Some(sum_ws_rev(ws_start, bytes.len()))
            };
            let hanging = raw_hang.map_or(0.0, |ca| ca - (ca - ca.min(cur_x - avail).max(0.0)));
            f(FixedVisualLine {
                start: line_start,
                end: bytes.len(),
                start_col: line_start_col,
                advance: cur_x,
                hanging,
                soft_wrap_end: false,
            })?;
        }
        ControlFlow::Continue(())
    }
}
