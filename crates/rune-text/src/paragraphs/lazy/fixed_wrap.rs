//! Exact line-breaking and tab-stop measurement for deferred fixed-pitch ASCII paragraphs.
//!
//! Matches `layout::rich::tabs`, `engine::analyze`, `engine::break_table`, and
//! `engine::breaker::step` without shaping a `BrokenParagraph`, allowing wrapped monospace lines
//! and lines containing `\t` to remain compact waiting records until visible or queried.

#![forbid(unsafe_code)]

use std::num::NonZeroU8;
use std::ops::ControlFlow;

use super::super::{Alignment, Family, Flow, HangingIndent, TextInput};
use super::{
    AsciiFastBreak, AsciiLine, AsciiPairCache, Lazy, advance_waiting_y, printable_or_tab,
    scan_printable_or_tab_mask, tab_advance,
};

/// Whether each printable-ASCII or `\t` byte of `bytes` keeps its own cell on a guarded
/// fixed-pitch face (returning `Some(has_tab)`). A face with substitutions can merge two
/// characters into one glyph or swap in a glyph of another width, so rejected lines shape eagerly.
#[inline]
fn fixed_cells_hold(ascii: &AsciiLine, bytes: &[u8]) -> Option<bool> {
    let AsciiFastBreak::Guarded(table) = &ascii.fast_break else {
        return Some(bytes.contains(&b'\t'));
    };
    let (has_tab, mask) = scan_printable_or_tab_mask(bytes)?;
    let ok = table.can_shape(bytes, mask, true, !has_tab)
        && (!has_tab
            || (mask & table.fallback_first_mask) == 0
            || (mask & table.fallback_second_mask) == 0
            || bytes.windows(2).all(|p| {
                let b0 = if p[0] == b'\t' { b' ' } else { p[0] };
                let b1 = if p[1] == b'\t' { b' ' } else { p[1] };
                (table.fallback_next_mask[usize::from(b0 - 0x20)] & (1_u128 << b1)) == 0
            }));
    ok.then_some(has_tab)
}

/// Maximum source-paragraph byte length deferred via proportional `AsciiShapeTable` wrapping.
pub(in crate::paragraphs) const PROP_WRAP_MAX_BYTES: usize = 2_048;

/// Configuration for exact deferred printable-ASCII line breaking (fixed-pitch with `\t`, or
/// `AsciiShapeTable`-verified proportional printable ASCII without `\t`).
#[derive(Clone, Copy, Debug)]
pub(crate) struct FixedWrapCfg {
    pub(crate) max_width: f32,
    pub(in crate::paragraphs) scale: f32,
    pub(in crate::paragraphs) mono_style: bool,
    pub(in crate::paragraphs) tab_columns: u8,
    pub(in crate::paragraphs) wrap_anywhere: bool,
    pub(in crate::paragraphs) proportional: bool,
    /// `HangingIndent::LeadingWhitespace { extra_cols }` continuation indent (fixed-pitch only).
    pub(in crate::paragraphs) hang: Option<u8>,
}

/// Measured summary of one source line (no `\n`) broken under [`FixedWrapCfg`].
#[derive(Clone, Copy, Debug)]
pub(in crate::paragraphs) struct FixedWrapMetrics {
    pub(in crate::paragraphs) height: f32,
    pub(in crate::paragraphs) widths: [f32; 2],
    pub(in crate::paragraphs) lines: u32,
    pub(in crate::paragraphs) has_tab: bool,
    /// Inclusive lower bound of the 0-ULP break-validity interval `[w_lo, w_hi)`.
    pub(in crate::paragraphs) w_lo: f32,
    /// Exclusive upper bound of the 0-ULP break-validity interval `[w_lo, w_hi)`.
    pub(in crate::paragraphs) w_hi: f32,
}

/// One visual line emitted while breaking a single `\n`-free source line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct FixedVisualLine {
    /// Byte start relative to the source line.
    pub(crate) start: usize,
    /// Byte end relative to the source line.
    pub(crate) end: usize,
    /// Logical column (counting tabs from the source-line start, never reset on soft wrap) at `start`.
    pub(in crate::paragraphs) start_col: u32,
    /// Forward-summed line advance including trailing whitespace (device px).
    pub(in crate::paragraphs) advance: f32,
    /// Hanging trailing whitespace advance excluded from `width` and alignment free space.
    pub(in crate::paragraphs) hanging: f32,
    /// `true` when this line ended at a soft wrap (`Regular` / `Emergency`), `false` on the last line.
    pub(in crate::paragraphs) soft_wrap_end: bool,
    /// Hanging indent before this line (device px): `0.0` on a source line's first visual line.
    pub(in crate::paragraphs) indent: f32,
}

#[derive(Clone, Copy)]
struct BreakPoint {
    idx: usize,
    x: f32,
    col: u32,
    ws_start: usize,
    trailing_ws: f32,
    fit_req_before: f32,
}

#[inline]
pub(super) fn printable_ascii_mask(bytes: &[u8]) -> Option<u128> {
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
pub(super) const fn is_soft_wrap_before(bytes: &[u8], i: usize) -> bool {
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
    /// Editable inputs retain full eligibility; read-only `by_line` blocks qualify strictly for
    /// start-aligned LTR monospace with `wrap_anywhere`, greedy wrapping, no letter spacing, and
    /// no redaction (line-clamp and ellipsis are already excluded by `TextSpec::by_paragraph_for`).
    /// Read-only blocks may also carry `HangingIndent::LeadingWhitespace`, resolved per source line
    /// by [`Self::hang_px`].
    #[inline]
    pub(in crate::paragraphs) fn input_eligible(
        input: bool,
        spec: &TextInput<'_>,
        align: Alignment,
        can_defer: bool,
    ) -> bool {
        let mode_ok = input
            || (spec.by_line
                && matches!(spec.style.family, Family::Mono | Family::SystemMono)
                && align == Alignment::Start
                && spec.paragraphs_flow().unwrap_or(spec.plaintext_flow()) == Flow::Ltr
                && spec.wrap_anywhere
                && !spec.pretty
                && !spec.balance
                && !spec.redacted
                && spec.style.tracking == 0.0);
        let hang_ok = match spec.hanging_indent {
            HangingIndent::None => true,
            HangingIndent::LeadingWhitespace { .. } => !input,
            HangingIndent::Points(_) | HangingIndent::Chars(_) => false,
        };
        mode_ok
            && can_defer
            && hang_ok
            && !spec.total_fit
            && align != Alignment::Justify
    }

    /// Builds a [`FixedWrapCfg`] when `max_width` is finite and strictly positive and `ascii` is
    /// either an unkerned fixed-pitch face (allowing `\t`) or carries a verified
    /// `AsciiShapePlan` (printable ASCII only, no `\t`, `<= PROP_WRAP_MAX_BYTES`). Carries no
    /// hanging indent: see [`Self::with_hanging`].
    #[inline]
    pub(crate) fn from_ascii(
        ascii: &AsciiLine,
        family: Family,
        scale: f32,
        max_width: Option<f32>,
        mono_tab_columns: NonZeroU8,
        wrap_anywhere: bool,
    ) -> Option<Self> {
        if crate::engine::break_table::unicode_line_breaks() { return None; }
        let mw = max_width.filter(|w| w.is_finite() && *w > 0.0)?;
        if !scale.is_finite()
            || scale <= 0.0
            || !ascii.height.is_finite()
            || ascii.height <= 0.0
        {
            return None;
        }
        let proportional = if ascii.fixed_pitch && ascii.kern.is_none() && ascii.all_positive {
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
            hang: None,
        })
    }

    /// Applies the layout's hanging indent: `HangingIndent::LeadingWhitespace` qualifies on
    /// fixed-pitch faces only; any other hanging indent returns `None` (shape eagerly instead).
    #[inline]
    pub(crate) fn with_hanging(self, hanging: HangingIndent) -> Option<Self> {
        match hanging {
            HangingIndent::None => Some(self),
            HangingIndent::LeadingWhitespace { extra_cols } if !self.proportional => {
                Some(Self { hang: Some(extra_cols), ..self })
            }
            HangingIndent::LeadingWhitespace { .. } | HangingIndent::Points(_) | HangingIndent::Chars(_) => None,
        }
    }

    /// Reconstructs a [`FixedWrapCfg`] from an attached [`Lazy`] payload.
    #[inline]
    pub(in crate::paragraphs) fn from_lazy(
        lazy: &Lazy,
        max_width: Option<f32>,
        align: Alignment,
        hanging: HangingIndent,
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
        )?
        .with_hanging(hanging)
    }

    /// Continuation-line indent (device px) of source line `bytes` once it wraps, matching
    /// `layout::indent::resolve_hanging` for `HangingIndent::LeadingWhitespace` to 0 ULP: the
    /// forward `f32` sum of its leading whitespace and `extra_cols` more byte advances (tabs
    /// expanded), clamped to half the line width. `0.0` without a hanging indent.
    #[inline]
    pub(in crate::paragraphs) fn hang_px(self, ascii: &AsciiLine, bytes: &[u8]) -> f32 {
        let Some(extra) = self.hang else { return 0.0 };
        let n = (crate::layout::indent::leading_whitespace_chars(bytes) + usize::from(extra)).min(bytes.len());
        let mut col = 0u32;
        let mut px = 0.0f32;
        for i in 0..n {
            px += self.byte_advance(ascii, bytes[i], bytes.get(i + 1).copied(), &mut col);
        }
        let px = if px.is_finite() { px.clamp(0.0, 1e7) } else { 0.0 };
        px.min(self.max_width * 0.5)
    }

    /// Whether a printable-ASCII (`0x20..=0x7E`) source paragraph can be deferred as wrapped
    /// waiting text without re-shaping under a narrower width.
    #[inline]
    pub(in crate::paragraphs) fn can_defer_printable(self, ascii: &AsciiLine, bytes: &[u8]) -> bool {
        if !self.proportional {
            return !matches!(ascii.fast_break, AsciiFastBreak::Guarded(_))
                || fixed_cells_hold(ascii, bytes).is_some();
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

    fn validate_line_bytes(self, ascii: &AsciiLine, bytes: &[u8], eligible_known: bool) -> Option<bool> {
        if bytes.is_empty() {
            return None;
        }
        let has_tab = if self.proportional {
            if !self.can_defer_printable(ascii, bytes) {
                return None;
            }
            false
        } else if matches!(ascii.fast_break, AsciiFastBreak::Guarded(_)) {
            fixed_cells_hold(ascii, bytes)?
        } else {
            if !eligible_known && !printable_or_tab(bytes) {
                return None;
            }
            bytes.contains(&b'\t')
        };
        if !self.proportional
            && has_tab
            && self.mono_style
            && self.tab_columns > 1
            && ascii.has_letter_spacing
        {
            return None;
        }
        Some(has_tab)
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
        let has_tab = self.validate_line_bytes(ascii, bytes, eligible_known)?;
        Some(self.measure_validated_bytes(ascii, bytes, has_tab, pairs))
    }

    /// Measures `words` and, when `group_plan` is `Some` for an eligible tab-free
    /// `>= GROUP_MIN_BYTES` row, encodes break-group tokens into `group_buf` and evaluates them
    /// in a single pass instead of running a separate byte-level measurement scan.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn measure_or_encode_groups(
        self,
        ascii: &AsciiLine,
        words: &str,
        eligible_known: bool,
        pairs: Option<&AsciiPairCache>,
        group_plan: Option<super::BreakGroupPlan>,
        group_buf: &mut Vec<u16>,
        mono_sums: &mut super::MonoCellSums,
    ) -> Option<(FixedWrapMetrics, bool)> {
        let bytes = words.as_bytes();
        let has_tab = self.validate_line_bytes(ascii, bytes, eligible_known)?;
        if !has_tab
            && bytes.len() >= super::GROUP_MIN_BYTES
            && let Some(plan) = group_plan
            && super::encode_break_groups(plan, self, ascii, bytes, super::super::Flow::Ltr, false, true, pairs, group_buf)
            && let Some(m) = super::measure_break_groups(plan, group_buf, self.max_width, ascii.height, mono_sums)
        {
            return Some((m, true));
        }
        group_buf.clear();
        Some((self.measure_validated_bytes(ascii, bytes, has_tab, pairs), false))
    }

    /// Like [`Self::measure_or_encode_groups`], returning `(metrics, has_groups, exact)` and, when
    /// `allow_bounded` is `true`, falling back to [`Self::measure_bounded_line`] (`exact = false`)
    /// for genuinely wrapping proportional ASCII rows whose wrap breaks are certified exact.
    #[allow(clippy::too_many_arguments)]
    pub(in crate::paragraphs) fn measure_for_keying(
        self,
        ascii: &AsciiLine,
        words: &str,
        eligible_known: bool,
        allow_bounded: bool,
        require_exact_width: bool,
        pairs: Option<&AsciiPairCache>,
        group_plan: Option<super::BreakGroupPlan>,
        group_buf: &mut Vec<u16>,
        mono_sums: &mut super::MonoCellSums,
    ) -> Option<(FixedWrapMetrics, bool, bool)> {
        if let Some((m, has_g)) = self.measure_or_encode_groups(
            ascii,
            words,
            eligible_known,
            pairs,
            group_plan,
            group_buf,
            mono_sums,
        ) {
            return Some((m, has_g, true));
        }
        group_buf.clear();
        allow_bounded
            .then(|| {
                if require_exact_width {
                    self.measure_bounded_line_exact_width(ascii, words, pairs)
                } else {
                    self.measure_bounded_line(ascii, words, pairs)
                }
            })
            .flatten()
            .map(|m| (m, false, false))
    }

    /// Measures a pre-validated printable-ASCII (plus `\t` when fixed-pitch) source line `bytes`
    /// and computes its exact 0-ULP break-validity interval `[w_lo, w_hi)` (or `(INFINITY, 0.0)`
    /// when fail-closed, such as overhanging trailing whitespace or non-positive advances).
    pub(in crate::paragraphs) fn measure_validated_bytes(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
        has_tab: bool,
        pairs: Option<&AsciiPairCache>,
    ) -> FixedWrapMetrics {
        if bytes.is_empty() {
            return FixedWrapMetrics {
                height: ascii.height,
                widths: [0.0, 0.0],
                lines: 1,
                has_tab,
                w_lo: f32::INFINITY,
                w_hi: 0.0,
            };
        }
        let mut width = 0.0f32;
        let mut full_width = 0.0f32;
        let mut lines = 0u32;
        let (w_lo, w_hi) =
            self.for_each_visual_line_inner(ascii, bytes, has_tab, pairs, true, &mut |vl| {
                width = width.max(vl.indent + vl.advance - vl.hanging);
                full_width = full_width.max(vl.indent + vl.advance);
                lines = lines.saturating_add(1);
                true
            });
        let lines = lines.max(1);
        let height = advance_waiting_y(0.0, lines, ascii.height) as f32;
        FixedWrapMetrics { height, widths: [width, full_width], lines, has_tab, w_lo, w_hi }
    }

    /// Streams each visual line of a validated printable-ASCII (plus `\t` when fixed-pitch) source
    /// line `bytes`, stopping early if `f` returns [`ControlFlow::Break`].
    #[inline]
    pub(crate) fn for_each_visual_line<R>(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
        has_tab: bool,
        pairs: Option<&AsciiPairCache>,
        mut f: impl FnMut(FixedVisualLine) -> ControlFlow<R>,
    ) -> ControlFlow<R> {
        let mut out = None;
        self.for_each_visual_line_inner(ascii, bytes, has_tab, pairs, false, &mut |vl| {
            match f(vl) {
                ControlFlow::Continue(()) => true,
                ControlFlow::Break(r) => {
                    out = Some(r);
                    false
                }
            }
        });
        match out {
            Some(r) => ControlFlow::Break(r),
            None => ControlFlow::Continue(()),
        }
    }

    #[inline(never)]
    fn for_each_visual_line_inner(
        self,
        ascii: &AsciiLine,
        bytes: &[u8],
        has_tab: bool,
        pairs: Option<&AsciiPairCache>,
        track_bounds: bool,
        f: &mut dyn FnMut(FixedVisualLine) -> bool,
    ) -> (f32, f32) {
        if bytes.is_empty() {
            f(FixedVisualLine {
                start: 0,
                end: 0,
                start_col: 0,
                advance: 0.0,
                hanging: 0.0,
                soft_wrap_end: false,
                indent: 0.0,
            });
            return (f32::INFINITY, 0.0);
        }
        if self.proportional && !has_tab && !bytes.is_ascii() {
            super::latin1::for_each_visual_line_latin1(self, ascii, bytes, f);
            return (f32::INFINITY, 0.0);
        }
        let mut avail = self.max_width;
        let mut indent = 0.0f32;
        if !track_bounds && !self.proportional && !has_tab && bytes.len() as f32 * ascii.widest <= avail {
            let mut adv = 0.0f32;
            for &b in bytes {
                adv += ascii.advance[(b - 0x20) as usize];
            }
            if adv <= avail {
                f(FixedVisualLine {
                    start: 0,
                    end: bytes.len(),
                    start_col: 0,
                    advance: adv,
                    hanging: 0.0,
                    soft_wrap_end: false,
                    indent: 0.0,
                });
                return (f32::INFINITY, 0.0);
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
        let step_byte = |idx: usize, col: &mut u32| -> f32 {
            if has_tab {
                self.byte_advance(ascii, bytes[idx], bytes.get(idx + 1).copied(), col)
            } else {
                *col = col.saturating_add(1);
                adv_at(idx)
            }
        };
        let mut w_lo = 0.0_f32;
        let mut w_hi = f32::INFINITY;
        let mut valid = track_bounds && ascii.all_positive && avail.is_finite() && avail > 0.0;
        let mut has_break_opp = false;
        let mut cur_fit_req = 0.0_f32;
        let mut soft_break: Option<BreakPoint> = None;
        let mut emerg_break: Option<BreakPoint> = None;
        while i < bytes.len() {
            let b = bytes[i];
            if cur_x != 0.0 {
                if is_soft_wrap_before(bytes, i) {
                    soft_break = Some(BreakPoint { idx: i, x: cur_x, col: column, ws_start, trailing_ws, fit_req_before: cur_fit_req });
                    has_break_opp = true;
                } else if self.wrap_anywhere {
                    emerg_break = Some(BreakPoint { idx: i, x: cur_x, col: column, ws_start, trailing_ws, fit_req_before: cur_fit_req });
                    has_break_opp = true;
                }
            }
            let mut next_col = column;
            let adv = step_byte(i, &mut next_col);
            let next_x = cur_x + adv;
            if track_bounds && !next_x.is_finite() {
                valid = false;
            }
            let hangs_full = b == b' ' || b == b'\t';
            if next_x <= avail || hangs_full {
                if track_bounds && !hangs_full && has_break_opp {
                    cur_fit_req = cur_fit_req.max(next_x);
                }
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
                if track_bounds {
                    w_lo = w_lo.max(bp.fit_req_before);
                    let mut look_x = next_x;
                    let mut look_col = next_col;
                    let mut word_max_x = next_x;
                    let mut j = i + 1;
                    while j < bytes.len() && !is_soft_wrap_before(bytes, j) {
                        let bj = bytes[j];
                        look_x += step_byte(j, &mut look_col);
                        if !look_x.is_finite() {
                            valid = false;
                            break;
                        }
                        if bj != b' ' && bj != b'\t' {
                            word_max_x = word_max_x.max(look_x);
                        }
                        j += 1;
                    }
                    w_hi = w_hi.min(word_max_x);
                }
                emerg_break = None;
                let hanging =
                    if has_tab { bp.trailing_ws } else { sum_ws_rev(bp.ws_start, bp.idx) };
                if !f(FixedVisualLine {
                    start: line_start,
                    end: bp.idx,
                    start_col: line_start_col,
                    advance: bp.x,
                    hanging,
                    soft_wrap_end: true,
                    indent,
                }) {
                    return (f32::INFINITY, 0.0);
                }
                if self.hang.is_some() && line_start == 0 {
                    // Continuation lines start past the hanging indent, so the width interval
                    // below no longer describes this line's breaks: fail closed.
                    indent = self.hang_px(ascii, bytes);
                    avail = self.max_width - indent;
                    valid = false;
                }
                line_start = bp.idx;
                line_start_col = bp.col;
                i = bp.idx;
                column = bp.col;
                cur_x = 0.0;
                ws_start = bp.idx;
                trailing_ws = 0.0;
                has_break_opp = false;
                cur_fit_req = 0.0;
            } else if let Some(bp) = emerg_break.take() {
                if track_bounds {
                    w_lo = w_lo.max(bp.fit_req_before);
                    w_hi = w_hi.min(next_x);
                }
                let hanging =
                    if has_tab { bp.trailing_ws } else { sum_ws_rev(bp.ws_start, bp.idx) };
                if !f(FixedVisualLine {
                    start: line_start,
                    end: bp.idx,
                    start_col: line_start_col,
                    advance: bp.x,
                    hanging,
                    soft_wrap_end: true,
                    indent,
                }) {
                    return (f32::INFINITY, 0.0);
                }
                if self.hang.is_some() && line_start == 0 {
                    // Continuation lines start past the hanging indent, so the width interval
                    // below no longer describes this line's breaks: fail closed.
                    indent = self.hang_px(ascii, bytes);
                    avail = self.max_width - indent;
                    valid = false;
                }
                line_start = bp.idx;
                line_start_col = bp.col;
                i = bp.idx;
                column = bp.col;
                cur_x = 0.0;
                ws_start = bp.idx;
                trailing_ws = 0.0;
                has_break_opp = false;
                cur_fit_req = 0.0;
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
            if track_bounds {
                w_lo = w_lo.max(cur_fit_req);
                if ws_start < bytes.len() {
                    if cur_x <= avail {
                        w_lo = w_lo.max(cur_x);
                    } else {
                        valid = false;
                    }
                }
            }
            let hanging = raw_hang.map_or(0.0, |ca| ca - (ca - ca.min(cur_x - avail).max(0.0)));
            if !f(FixedVisualLine {
                start: line_start,
                end: bytes.len(),
                start_col: line_start_col,
                advance: cur_x,
                hanging,
                soft_wrap_end: false,
                indent,
            }) {
                return (f32::INFINITY, 0.0);
            }
        }
        if track_bounds && valid && avail >= w_lo && avail < w_hi {
            (w_lo, w_hi)
        } else {
            (f32::INFINITY, 0.0)
        }
    }
}
