//! Fence-aware, streaming CommonMark §4.7 link reference definition scanner.
//!
//! Used as an `O(delta)` pre-screen when extending a cached Markdown parse so literal `]:` inside
//! fenced code blocks, 4-space indented code, inline backtick code spans, mid-line prose, or
//! non-definition lines (such as `[ERROR]: failed to connect`) never stall incremental streaming.
//! `pulldown-cmark`'s own `Parser::reference_definitions()` remains the authoritative fallback on
//! every full and tail parse; [`deep_tail_may_have_ref_def`] bypasses `pulldown-cmark` and
//! therefore errs conservatively so genuine definitions in `DeepTail` are never missed.

mod transitions;

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    /// Total bytes visited by [`scan_from`] and [`contains_ref_def`] (for complexity tests).
    pub(super) static REF_DEF_SCAN_BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Maximum number of Unicode scalar values permitted inside a CommonMark §4.7 link label.
pub(super) const MAX_LABEL_CHARS: u16 = 999;

use super::lists::ListStack;
use transitions::transition;

/// Opening delimiter character of a CommonMark fenced code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FenceChar {
    Backtick,
    Tilde,
}

impl FenceChar {
    #[inline]
    const fn byte(self) -> u8 {
        match self {
            Self::Backtick => b'`',
            Self::Tilde => b'~',
        }
    }
}

/// Delimiter parameters of an open CommonMark fenced code block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct FenceSpec {
    kind: FenceChar,
    len: u16,
    open_quotes: u8,
}

/// Whether a candidate link label `[...]` has seen at least one non-whitespace byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LabelContent {
    Empty,
    NonEmpty,
}

/// Position between `]:` and the start of the link destination (at most one line break allowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColonLine {
    SameLine,
    NextLine { rel_indent: u8, seen_quotes: u8 },
}

/// Line-ending normalizer so `\r\n` counts as a single line break even when split across appends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Eol {
    #[default]
    Ready,
    AfterCr,
}

/// Enclosing construct resumed if a continuation line does not start a block interruption.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ResumeCtx {
    Label { chars: u16, content: LabelContent, open_quotes: u8 },
    InlineCode { opener: u16, open_quotes: u8 },
}

impl ResumeCtx {
    #[inline]
    const fn open_quotes(self) -> u8 {
        match self {
            Self::Label { open_quotes, .. } | Self::InlineCode { open_quotes, .. } => open_quotes,
        }
    }

    #[inline]
    fn resume_after(self, consumed_chars: u16) -> Mode {
        match self {
            Self::Label { chars, open_quotes, .. } => {
                let next = chars.saturating_add(consumed_chars);
                if next <= MAX_LABEL_CHARS {
                    Mode::Label { chars: next, content: LabelContent::NonEmpty, open_quotes }
                } else {
                    Mode::Body(open_quotes)
                }
            }
            Self::InlineCode { opener, open_quotes } => Mode::InlineCode { opener, open_quotes },
        }
    }

    #[inline]
    const fn newline_mode(self, seen_quotes: u8, col: u16, rel_indent: u8) -> Mode {
        match self {
            Self::Label { chars, content, open_quotes } => {
                Mode::LabelNewline { chars, content, open_quotes, seen_quotes, col, rel_indent }
            }
            Self::InlineCode { opener, open_quotes } => {
                Mode::InlineCodeNewline { opener, open_quotes, seen_quotes, col, rel_indent }
            }
        }
    }
}

/// Result of one byte transition in [`transition`].
enum Step {
    Next(Mode),
    Replay(Mode),
    Found(Mode),
}

/// Explicit byte-level scanner mode for CommonMark link reference definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    LineStart { col: u16, rel_indent: u8, quotes: u8 },
    QuoteAfter { col: u16, quotes: u8 },
    OrderedDigits { digits: u8, col: u16, quotes: u8 },
    ListMarkerSpace { marker_end: u16, spaces: u8, col: u16, quotes: u8 },
    FenceOpen { kind: FenceChar, count: u16, quotes: u8 },
    FenceInfo(FenceSpec),
    FenceLineStart { spec: FenceSpec, seen_quotes: u8, rel_indent: u8, col: u16 },
    FenceQuoteAfter { spec: FenceSpec, seen_quotes: u8, col: u16 },
    FenceClose { spec: FenceSpec, close_len: u16 },
    FenceCloseTrail(FenceSpec),
    FenceBody(FenceSpec),
    Label { chars: u16, content: LabelContent, open_quotes: u8 },
    LabelEscape { chars: u16, open_quotes: u8 },
    LabelNewline { chars: u16, content: LabelContent, open_quotes: u8, seen_quotes: u8, col: u16, rel_indent: u8 },
    LabelLineFence { kind: FenceChar, count: u16, chars: u16, open_quotes: u8, seen_quotes: u8 },
    LabelBacktickFenceInfo { len: u16, chars: u16, open_quotes: u8, seen_quotes: u8 },
    ContQuoteAfter { ctx: ResumeCtx, seen_quotes: u8, col: u16 },
    ContInterrupt { ctx: ResumeCtx, ch: u8, count: u8, seen_quotes: u8, col: u16 },
    ContRuleTrail { ctx: ResumeCtx, ch: u8, count: u8 },
    ContHash { ctx: ResumeCtx, count: u8 },
    ContOrderedOne { ctx: ResumeCtx, seen_quotes: u8, col: u16, delim: bool },
    AfterLabel { open_quotes: u8 },
    AfterColon { line: ColonLine, open_quotes: u8 },
    DestBare,
    DestAngle,
    DestAngleEscape,
    DestAngleClosed,
    AfterDest,
    Body(u8),
    BodyEscape(u8),
    InlineCodeOpen { ticks: u16, open_quotes: u8 },
    InlineCode { opener: u16, open_quotes: u8 },
    InlineCodeClose { opener: u16, run: u16, open_quotes: u8 },
    InlineCodeNewline { opener: u16, open_quotes: u8, seen_quotes: u8, col: u16, rel_indent: u8 },
    InlineCodeBacktick { opener: u16, run: u16, open_quotes: u8, seen_quotes: u8 },
    InlineCodeTilde { opener: u16, count: u16, open_quotes: u8, seen_quotes: u8 },
    SkipLine,
}

impl Default for Mode {
    #[inline]
    fn default() -> Self {
        line_start()
    }
}

/// Resumable byte-level state of the reference-definition pre-screen at the end of a cached source.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct ScanState {
    mode: Mode,
    lists: ListStack,
    eol: Eol,
}

const _: () = assert!(std::mem::size_of::<ScanState>() <= 24);

impl ScanState {
    /// Whether the scanner currently believes EOF lies inside an open fenced code block.
    #[inline]
    pub(super) const fn in_fence(self) -> bool {
        matches!(
            self.mode,
            Mode::FenceLineStart { .. }
                | Mode::FenceQuoteAfter { .. }
                | Mode::FenceClose { .. }
                | Mode::FenceCloseTrail(_)
                | Mode::FenceBody(_)
        )
    }
}

/// Whether `bytes` (starting at root block level, column 0) may contain a CommonMark §4.7 link
/// reference definition.
#[inline]
pub(in crate::markdown) fn contains_ref_def(bytes: &[u8]) -> bool {
    scan_from(ScanState::default(), bytes).1
}

/// Advances `state` over `bytes` in `O(bytes.len())`, returning the new state at EOF and whether
/// any candidate CommonMark §4.7 link reference definition was completed within (or stands open
/// with a destination at the end of) `bytes`.
///
/// On the normal streaming cut path, `pulldown-cmark`'s `Parser::reference_definitions()` runs on
/// every full and tail parse as the authoritative fallback.
#[inline]
pub(super) fn scan_from(state: ScanState, bytes: &[u8]) -> (ScanState, bool) {
    let (next, completed, eof_candidate) = scan_from_detail(state, bytes);
    (next, completed || eof_candidate)
}

pub(super) fn scan_from_detail(mut state: ScanState, bytes: &[u8]) -> (ScanState, bool, bool) {
    #[cfg(test)]
    REF_DEF_SCAN_BYTES.with(|n| n.set(n.get() + bytes.len()));

    let mut found = false;
    let mut i = 0usize;
    while i < bytes.len() {
        if state.eol == Eol::AfterCr {
            state.eol = Eol::Ready;
            if bytes[i] == b'\n' {
                i += 1;
                continue;
            }
        }
        // Bulk-skip interior runs that cannot change the state machine.
        let skip = match state.mode {
            Mode::FenceBody(_) | Mode::SkipLine => bytes[i..].iter().position(|&b| b == b'\n' || b == b'\r'),
            Mode::Body(_) => bytes[i..].iter().position(|&b| matches!(b, b'\n' | b'\r' | b'\\' | b'`')),
            Mode::InlineCode { .. } => bytes[i..].iter().position(|&b| matches!(b, b'\n' | b'\r' | b'`')),
            _ => Some(0),
        };
        let Some(rel) = skip else { break };
        i += rel;
        let raw = bytes[i];
        i += 1;
        let b = if raw == b'\r' {
            state.eol = Eol::AfterCr;
            b'\n'
        } else {
            raw
        };
        loop {
            match transition(state.mode, &mut state.lists, b) {
                Step::Next(next) => {
                    state.mode = next;
                    break;
                }
                Step::Replay(next) => state.mode = next,
                Step::Found(next) => {
                    state.mode = next;
                    found = true;
                    break;
                }
            }
        }
    }
    let eof_candidate = matches!(state.mode, Mode::DestBare | Mode::DestAngleClosed | Mode::AfterDest);
    (state, found, eof_candidate)
}

#[inline]
const fn tab_width(col: u16) -> u16 {
    4 - (col % 4)
}

#[inline]
const fn clamp_u8(v: u16) -> u8 {
    if v > u8::MAX as u16 { u8::MAX } else { v as u8 }
}

#[inline]
const fn line_start() -> Mode {
    Mode::LineStart { col: 0, rel_indent: 0, quotes: 0 }
}

#[inline]
const fn fence_line_start(spec: FenceSpec) -> Mode {
    Mode::FenceLineStart { spec, seen_quotes: 0, rel_indent: 0, col: 0 }
}

#[inline]
pub(super) const fn is_utf8_lead(b: u8) -> bool {
    (b & 0xc0) != 0x80
}

#[inline]
fn count_label_byte(chars: u16, b: u8) -> Option<u16> {
    let next = if is_utf8_lead(b) { chars.saturating_add(1) } else { chars };
    (next <= MAX_LABEL_CHARS).then_some(next)
}

#[inline]
const fn ws_width(col: u16, b: u8) -> u16 {
    if b == b' ' { 1 } else { tab_width(col) }
}

#[inline]
const fn is_rule_or_setext_end(ch: u8, count: u8) -> bool {
    ch == b'=' || ch == b'-' || (matches!(ch, b'*' | b'_') && count >= 3)
}

#[inline]
fn finish_list_marker(lists: &mut ListStack, marker_end: u16, spaces: u8, col: u16, quotes: u8, b: u8) -> Step {
    use Step::{Next, Replay};
    match b {
        b' ' | b'\t' => {
            let w = ws_width(col, b);
            let next_spaces = spaces.saturating_add(clamp_u8(w));
            let next_col = col.saturating_add(w);
            if next_spaces >= 5 {
                // CommonMark §5.2: >= 5 spaces after a list marker sets content indent to +1 and
                // starts an indented code block inside the item.
                lists.push(quotes, marker_end.saturating_add(1));
                Next(Mode::LineStart { col: next_col, rel_indent: next_spaces - 1, quotes })
            } else {
                Next(Mode::ListMarkerSpace { marker_end, spaces: next_spaces, col: next_col, quotes })
            }
        }
        b'\n' => {
            lists.push(quotes, marker_end.saturating_add(1));
            Next(line_start())
        }
        _ if spaces == 0 => Replay(Mode::Body(quotes)),
        _ => {
            lists.push(quotes, col);
            Replay(Mode::LineStart { col, rel_indent: 0, quotes })
        }
    }
}

/// Shared continuation-line dispatcher for block interruptions inside multi-line labels and inline
/// code spans (`>`, `-`/`*`/`+`, `===`/`---`/`***`/`___`, `#`, `1.`, and leading `|`/`:` for
/// paragraph-interrupting GFM table delimiters inside inline code spans).
#[inline]
fn step_continuation_start(ctx: ResumeCtx, seen_quotes: u8, col: u16, rel_indent: u8, b: u8) -> Option<Step> {
    use Step::{Next, Replay};
    if rel_indent >= 4 {
        return None;
    }
    Some(match b {
        b'>' if seen_quotes < ctx.open_quotes() => {
            Next(Mode::ContQuoteAfter { ctx, seen_quotes: seen_quotes + 1, col: col.saturating_add(1) })
        }
        b'>' => Replay(Mode::LineStart { col, rel_indent, quotes: seen_quotes }),
        b'-' | b'*' | b'+' | b'=' | b'_' => {
            Next(Mode::ContInterrupt { ctx, ch: b, count: 1, seen_quotes, col: col.saturating_add(1) })
        }
        b'|' | b':' if matches!(ctx, ResumeCtx::InlineCode { .. }) => Next(Mode::SkipLine),
        b'#' => Next(Mode::ContHash { ctx, count: 1 }),
        b'1' => Next(Mode::ContOrderedOne { ctx, seen_quotes, col: col.saturating_add(1), delim: false }),
        _ => return None,
    })
}

#[cfg(test)]
#[path = "ref_def_tests.rs"]
mod tests;
