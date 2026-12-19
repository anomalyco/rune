//! Line span layering (syntax colours under word-change highlights) and tab/wrap expansion.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ops::Range;

use rune::{Color, Span, TextHighlight};

use super::marks::clamp_char_range;
use crate::syntax::Highlight;
use crate::tokens::legible::{legible, opaque_over};

/// Surface and contrast parameters for layering syntax runs over a diff line and optional
/// word-change highlights.
#[derive(Clone, Copy, Debug)]
pub(super) struct LineSurface {
    /// Opaque background fill of the line row (base, change tint, selected, or cursor fill).
    pub(super) line_fill: Color,
    /// Default code text colour on `line_fill` (before word-highlight adjustment).
    pub(super) base_ink: Color,
    /// Optional word-change highlight fill (composited over `line_fill` when translucent).
    pub(super) word_fill: Option<Color>,
    /// Active WCAG body-text contrast floor (`4.5` normal, `7.0` under Increase Contrast).
    pub(super) contrast_floor: f32,
}

/// Expands tabs in `code` to four-column stops identically to `tabbed(code, ..., false)`, for
/// measuring unwrapped line widths without allocating spans or pad ranges.
pub(crate) fn expand_tabs(code: &str) -> Cow<'_, str> {
    if !code.contains('\t') {
        return Cow::Borrowed(code);
    }
    let mut shown = String::with_capacity(code.len() + 8);
    let mut col = 0usize;
    for ch in code.chars() {
        shown.push(ch);
        col += 1;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            shown.extend(std::iter::repeat_n(' ', pad));
            col += pad;
        }
    }
    Cow::Owned(shown)
}

/// Maximum capacity (in `u32` endpoints, 2 KiB) retained by the thread-local `cuts` scratch
/// buffer between lines so a giant minified line cannot pin idle heap slack.
const CUTS_SCRATCH_MAX_CAP: usize = 512;

fn clear_cuts_scratch() {
    CUTS_SCRATCH
        .try_with(|c| {
            if let Ok(mut buf) = c.try_borrow_mut() {
                buf.clear();
                buf.shrink_to_fit();
            }
        })
        .ok();
}

rune_core::tls::thread_local! {
    static CUTS_SCRATCH: RefCell<Vec<u32>> = {
        rune::register_thread_rest_hook(clear_cuts_scratch);
        rune::register_thread_trim_hook(clear_cuts_scratch);
        RefCell::new(Vec::new())
    };

    static CODE_SPANS_SCRATCH: RefCell<CodeSpansScratch> = {
        rune::register_thread_rest_hook(clear_code_spans_scratch);
        rune::register_thread_trim_hook(clear_code_spans_scratch);
        RefCell::new(CodeSpansScratch::new())
    };

    static TABBED_SHIFTS_SCRATCH: RefCell<Vec<Shift>> = {
        rune::register_thread_rest_hook(clear_tabbed_shifts_scratch);
        rune::register_thread_trim_hook(clear_tabbed_shifts_scratch);
        RefCell::new(Vec::new())
    };
}

/// Maximum capacity (in entries) retained by each buffer of [`CodeSpansScratch`] between diff
/// code cells so a giant minified line cannot pin idle heap slack.
const CODE_SPANS_SCRATCH_MAX_CAP: usize = 512;

/// Reusable per-cell buffers for [`super::rows::code_spans`], kept separate from
/// [`CUTS_SCRATCH`] so `layer` can borrow `CUTS_SCRATCH` without conflicting with these slices.
pub(super) struct CodeSpansScratch {
    pub(super) highlights: Vec<Highlight>,
    pub(super) syntax: Vec<(Range<usize>, Color)>,
    pub(super) words: Vec<Range<usize>>,
}

#[inline]
fn reset_scratch_vec<T>(buf: &mut Vec<T>) {
    buf.clear();
    if buf.capacity() > CODE_SPANS_SCRATCH_MAX_CAP {
        buf.shrink_to(CODE_SPANS_SCRATCH_MAX_CAP);
    }
}

#[inline]
fn release_scratch_vec<T>(buf: &mut Vec<T>) {
    buf.clear();
    buf.shrink_to_fit();
}

impl CodeSpansScratch {
    const fn new() -> Self {
        Self { highlights: Vec::new(), syntax: Vec::new(), words: Vec::new() }
    }

    fn finish(&mut self) {
        reset_scratch_vec(&mut self.highlights);
        reset_scratch_vec(&mut self.syntax);
        reset_scratch_vec(&mut self.words);
    }

    fn release(&mut self) {
        release_scratch_vec(&mut self.highlights);
        release_scratch_vec(&mut self.syntax);
        release_scratch_vec(&mut self.words);
    }
}

struct CodeSpansScratchGuard<'a>(&'a mut CodeSpansScratch);

impl CodeSpansScratchGuard<'_> {
    #[inline]
    fn get_mut(&mut self) -> &mut CodeSpansScratch {
        self.0
    }
}

impl Drop for CodeSpansScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.finish();
    }
}

fn clear_code_spans_scratch() {
    CODE_SPANS_SCRATCH
        .try_with(|c| {
            if let Ok(mut buf) = c.try_borrow_mut() {
                buf.release();
            }
        })
        .ok();
}

/// Runs `f` with the thread-local [`CodeSpansScratch`], falling back to a fresh local instance
/// when re-entered (for example from a custom highlight provider or highlighter callback) or
/// during thread teardown. Always clears and shrinks each buffer back to
/// [`CODE_SPANS_SCRATCH_MAX_CAP`] on exit.
pub(super) fn with_code_spans_scratch<R>(f: impl FnOnce(&mut CodeSpansScratch) -> R) -> R {
    let mut slot = Some(f);
    let result = CODE_SPANS_SCRATCH.try_with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let f = slot.take().expect("closure runs once");
        let mut scratch = CodeSpansScratchGuard(&mut guard);
        Some(f(scratch.get_mut()))
    });
    match result {
        Ok(Some(out)) => out,
        _ => {
            let mut local = CodeSpansScratch::new();
            let f = slot.expect("closure runs once");
            f(&mut local)
        }
    }
}

/// Maximum capacity (in [`Shift`] entries) retained by [`TABBED_SHIFTS_SCRATCH`] between
/// [`tabbed`] calls so a giant line cannot pin idle heap slack.
const TABBED_SHIFTS_SCRATCH_MAX_CAP: usize = 512;

struct TabbedShiftsScratchGuard<'a>(&'a mut Vec<Shift>);

impl Drop for TabbedShiftsScratchGuard<'_> {
    fn drop(&mut self) {
        self.0.clear();
        if self.0.capacity() > TABBED_SHIFTS_SCRATCH_MAX_CAP {
            self.0.shrink_to(TABBED_SHIFTS_SCRATCH_MAX_CAP);
        }
    }
}

fn clear_tabbed_shifts_scratch() {
    TABBED_SHIFTS_SCRATCH
        .try_with(|c| {
            if let Ok(mut buf) = c.try_borrow_mut() {
                release_scratch_vec(&mut buf);
            }
        })
        .ok();
}

/// Runs `f` with the thread-local [`TABBED_SHIFTS_SCRATCH`] buffer, falling back to a fresh
/// local `Vec` when re-entered or during thread teardown. Always clears and shrinks the
/// retained buffer back to [`TABBED_SHIFTS_SCRATCH_MAX_CAP`] on exit, including unwinds.
fn with_tabbed_shifts_scratch<R>(f: impl FnOnce(&mut Vec<Shift>) -> R) -> R {
    let mut slot = Some(f);
    let result = TABBED_SHIFTS_SCRATCH.try_with(|cell| {
        let Ok(mut guard) = cell.try_borrow_mut() else {
            return None;
        };
        let f = slot.take().expect("closure runs once");
        guard.clear();
        let scratch = TabbedShiftsScratchGuard(&mut guard);
        Some(f(scratch.0))
    });
    match result {
        Ok(Some(out)) => out,
        _ => {
            let mut local = Vec::new();
            let f = slot.expect("closure runs once");
            f(&mut local)
        }
    }
}

/// Spans for a line from its syntax colours and the byte ranges given `surface.word_fill` (word
/// changes): cut where either starts or ends, so each piece has one colour and one opaque
/// background, and every foreground colour (syntax token or fallback text) meets
/// `surface.contrast_floor` on the fill it lands on.
///
/// Returns `(line_ink, spans)`, where `line_ink` is `surface.base_ink` held to
/// `surface.contrast_floor` on `surface.line_fill` (leaving colours that already clear the floor
/// untouched).
pub(super) fn layer(
    len: usize,
    syntax: &[(Range<usize>, Color)],
    words: &[Range<usize>],
    surface: LineSurface,
) -> (Color, Vec<Span>) {
    let line_fill = Color { a: 1.0, ..surface.line_fill };
    let floor = surface.contrast_floor;
    let line_ink = legible(surface.base_ink, line_fill, floor);
    if len == 0 || (syntax.is_empty() && words.is_empty()) {
        return (line_ink, Vec::new());
    }
    let word_fill = surface.word_fill.map(|w| opaque_over(w, line_fill));
    let word_ink = word_fill.map(|wb| legible(surface.base_ink, wb, floor));
    let max_end = len.min(u32::MAX as usize);
    let syntax_ordered = syntax.windows(2).all(|w| w[0].0.start <= w[0].0.end && w[0].0.end <= w[1].0.start)
        && syntax.last().is_none_or(|(r, _)| r.start <= r.end);
    let words_ordered = words.windows(2).all(|w| w[0].start <= w[0].end && w[0].end <= w[1].start)
        && words.last().is_none_or(|r| r.start <= r.end);
    let out = CUTS_SCRATCH.with_borrow_mut(|cuts| {
        cuts.clear();
        cuts.reserve(syntax.len().saturating_add(words.len()).saturating_mul(2));
        for (r, _) in syntax {
            if r.start < r.end {
                let s = r.start.min(max_end);
                let e = r.end.min(max_end);
                if s < e {
                    cuts.push(s as u32);
                    cuts.push(e as u32);
                }
            }
        }
        for r in words {
            if r.start < r.end {
                let s = r.start.min(max_end);
                let e = r.end.min(max_end);
                if s < e {
                    cuts.push(s as u32);
                    cuts.push(e as u32);
                }
            }
        }
        rune_core::sort::sort_u32(cuts);
        cuts.dedup();
        let mut out: Vec<Span> = Vec::new();
        let (mut si, mut wi) = (0usize, 0usize);
        for w in cuts.windows(2) {
            let (a_u32, b_u32) = (w[0], w[1]);
            let (a, b) = (a_u32 as usize, b_u32 as usize);
            let raw_color = if syntax_ordered {
                while si < syntax.len() && syntax[si].0.end <= a {
                    si += 1;
                }
                syntax.get(si).filter(|(r, _)| r.start <= a).map(|(_, c)| *c)
            } else {
                syntax.iter().rev().find(|(r, _)| r.start <= a && b <= r.end).map(|(_, c)| *c)
            };
            let on = if words_ordered {
                while wi < words.len() && words[wi].end <= a {
                    wi += 1;
                }
                words.get(wi).is_some_and(|r| r.start <= a)
            } else {
                words.iter().any(|r| r.start <= a && b <= r.end)
            };
            let bg = word_fill.filter(|_| on);
            let color = match (raw_color, bg) {
                (Some(c), Some(wb)) => Some(legible(c, wb, floor)),
                (Some(c), None) => Some(legible(c, line_fill, floor)),
                (None, Some(_)) => word_ink.filter(|&wi| wi != line_ink),
                (None, None) => None,
            };
            if color.is_none() && bg.is_none() {
                continue;
            }
            match out.last_mut() {
                Some(last) if last.end == a_u32 && last.color == color && last.bg == bg => last.end = b_u32,
                _ => {
                    let mut sp = Span::new(a, b);
                    sp.color = color;
                    sp.bg = bg;
                    out.push(sp);
                }
            }
        }
        cuts.clear();
        if cuts.capacity() > CUTS_SCRATCH_MAX_CAP {
            cuts.shrink_to(CUTS_SCRATCH_MAX_CAP);
        }
        out
    });
    (line_ink, out)
}

/// Byte-offset shift recorded right after an inserted tab pad or wrap soft-break.
#[derive(Clone, Copy)]
struct Shift {
    /// Byte offset in `code` immediately after the character that triggered the insertion.
    raw_after: usize,
    /// Cumulative inserted bytes before this insertion.
    prev_total: usize,
    /// Cumulative inserted bytes including this insertion.
    total: usize,
    /// Include the inserted bytes when a highlight range ends exactly at `raw_after` (true for
    /// tab-stop padding so a highlighted `\t` covers its full visual width; false for wrap
    /// zero-width spaces so trailing breaks stay outside the highlight box).
    include_at_end: bool,
}

/// `code` as drawn: text layout draws a tab as one space, so each tab is followed by spaces up
/// to the next four-column stop; and when `wrap`, a zero-width space after `.`, `(`, `[` and
/// `/` lets a long call chain or path break there. Returns the text, `spans` and clamped
/// `highlights` moved to match, and the inserted ranges (drawn, never copied).
pub(super) fn tabbed(
    code: &str,
    mut spans: Vec<Span>,
    highlights: Vec<TextHighlight>,
    wrap: bool,
) -> (Cow<'_, str>, Vec<Span>, Vec<TextHighlight>, Vec<Range<usize>>) {
    if !code.contains('\t') && !(wrap && code.contains(['.', '(', '[', '/'])) {
        let mapped = if highlights.is_empty() {
            Vec::new()
        } else {
            highlights
                .into_iter()
                .filter_map(|h| clamp_char_range(code, h.range()).map(|r| h.with_range(r)))
                .collect()
        };
        return (Cow::Borrowed(code), spans, mapped, Vec::new());
    }
    with_tabbed_shifts_scratch(|shifts| {
        let mut shown = String::with_capacity(code.len() + 8);
        let mut pads = Vec::new();
        let mut col = 0;
        let mut chars = code.char_indices().peekable();
        while let Some((i, ch)) = chars.next() {
            shown.push(ch);
            col += 1;
            let start = shown.len();
            let mut is_tab = false;
            if ch == '\t' {
                let pad = 3 - (col - 1) % 4;
                shown.extend(std::iter::repeat_n(' ', pad));
                col += pad;
                is_tab = true;
            } else if wrap && matches!(ch, '.' | '(' | '[' | '/') && chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
                shown.push('\u{200B}');
            }
            if shown.len() > start {
                pads.push(start..shown.len());
                let prev_total = shifts.last().map_or(0, |s| s.total);
                shifts.push(Shift {
                    raw_after: i + ch.len_utf8(),
                    prev_total,
                    total: prev_total + shown.len() - start,
                    include_at_end: is_tab,
                });
            }
        }
        let shift_start = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
            0 => b,
            n => b + shifts[n - 1].total,
        };
        let shift_end = |b: usize| match shifts.partition_point(|s| s.raw_after <= b) {
            0 => b,
            n => {
                let s = shifts[n - 1];
                let added = if s.raw_after == b && !s.include_at_end { s.prev_total } else { s.total };
                b + added
            }
        };
        if !shifts.is_empty() {
            for sp in &mut spans {
                (sp.start, sp.end) = (shift_start(sp.start as usize) as u32, shift_start(sp.end as usize) as u32);
            }
        }
        let mapped = if highlights.is_empty() {
            Vec::new()
        } else if shifts.is_empty() {
            highlights
                .into_iter()
                .filter_map(|h| clamp_char_range(code, h.range()).map(|r| h.with_range(r)))
                .collect()
        } else {
            highlights
                .into_iter()
                .filter_map(|h| {
                    let r = clamp_char_range(code, h.range())?;
                    Some(h.with_range(shift_start(r.start)..shift_end(r.end)))
                })
                .collect()
        };
        (Cow::Owned(shown), spans, mapped, pads)
    })
}

/// Maps a UTF-8 byte offset in the display string produced by [`tabbed`] back to the
/// corresponding UTF-8 character boundary in the raw source line `code`.
pub(super) fn raw_byte_from_tabbed(code: &str, shown_byte: usize, wrap: bool) -> usize {
    if shown_byte == 0 || code.is_empty() {
        return 0;
    }
    let mut disp = 0usize;
    let mut col = 0usize;
    let mut chars = code.char_indices().peekable();
    while let Some((raw_i, ch)) = chars.next() {
        if shown_byte <= disp {
            return raw_i;
        }
        let ch_len = ch.len_utf8();
        let raw_after = raw_i + ch_len;
        let disp_after_ch = disp + ch_len;
        col += 1;
        if ch == '\t' {
            let pad = 3 - (col - 1) % 4;
            col += pad;
            let disp_after_tab = disp_after_ch + pad;
            if shown_byte < disp_after_tab {
                return if (shown_byte - disp) * 2 < (1 + pad) { raw_i } else { raw_after };
            }
            disp = disp_after_tab;
        } else {
            if shown_byte < disp_after_ch {
                return raw_i;
            }
            disp = disp_after_ch;
            if wrap && matches!(ch, '.' | '(' | '[' | '/') && chars.peek().is_some_and(|(_, c)| !c.is_whitespace()) {
                let disp_after_zwsp = disp + '\u{200B}'.len_utf8();
                if shown_byte <= disp_after_zwsp {
                    return raw_after;
                }
                disp = disp_after_zwsp;
            }
        }
    }
    code.len()
}

#[cfg(test)]
#[path = "spans_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "spans_scratch_tests.rs"]
mod scratch_tests;
