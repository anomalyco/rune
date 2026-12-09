//! Fence-aware, streaming CommonMark §4.7 link reference definition scanner.
//!
//! Used as an `O(delta)` pre-screen when extending a cached Markdown parse so literal `]:` inside
//! fenced code blocks, 4-space indented code, inline backtick code spans, mid-line prose, or
//! non-definition lines (such as `[ERROR]: failed to connect`) never stall incremental streaming.
//! `pulldown-cmark`'s own `Parser::reference_definitions()` remains the authoritative check on
//! every full and tail parse.

#[cfg(test)]
use std::cell::Cell;

#[cfg(test)]
thread_local! {
    /// Total bytes visited by [`scan_from`] and [`contains_ref_def`] (for complexity tests).
    pub(super) static REF_DEF_SCAN_BYTES: Cell<usize> = const { Cell::new(0) };
}

/// Maximum number of Unicode scalar values permitted inside a CommonMark §4.7 link label.
const MAX_LABEL_CHARS: u16 = 999;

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
    len: u32,
    open_quotes: u16,
}

/// Whether a candidate link label `[...]` has seen at least one non-whitespace byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LabelContent {
    Empty,
    NonEmpty,
}

/// Position between `]:` and the start of the link destination (at most one line break allowed).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ColonLine {
    SameLine,
    NextLine { rel_indent: u8 },
}

/// Line-ending normalizer so `\r\n` counts as a single line break even when split across appends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Eol {
    #[default]
    Ready,
    AfterCr,
}

/// Result of one byte transition in [`transition`].
enum Step {
    /// Byte consumed; advance to the next input byte in the given mode.
    Next(Mode),
    /// Mode changed without consuming the byte; dispatch the same byte again.
    Replay(Mode),
    /// Byte consumed and completed a candidate CommonMark §4.7 link reference definition.
    Found(Mode),
}

/// Explicit byte-level scanner mode for CommonMark link reference definitions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    LineStart { col: u16, rel_indent: u8, quotes: u16 },
    QuoteAfter { col: u16, quotes: u16 },
    OrderedDigits { digits: u8, col: u16, quotes: u16 },
    ListMarkerSpace { col: u16, quotes: u16 },
    FenceOpen { kind: FenceChar, count: u32, quotes: u16 },
    FenceInfo(FenceSpec),
    FenceLineStart { spec: FenceSpec, seen_quotes: u16, rel_indent: u8, col: u16 },
    FenceQuoteAfter { spec: FenceSpec, seen_quotes: u16, col: u16 },
    FenceClose { spec: FenceSpec, close_len: u32 },
    FenceCloseTrail(FenceSpec),
    FenceBody(FenceSpec),
    Label { chars: u16, content: LabelContent },
    LabelEscape { chars: u16 },
    LabelNewline { chars: u16, content: LabelContent, col: u16, rel_indent: u8, quotes: u16 },
    LabelLineFence { kind: FenceChar, count: u32, chars: u16, quotes: u16 },
    LabelSetext { ch: u8, chars: u16, content: LabelContent },
    LabelSetextTrail { chars: u16, content: LabelContent },
    LabelHash { count: u8, chars: u16, content: LabelContent },
    AfterLabel,
    AfterColon(ColonLine),
    DestBare,
    DestAngle,
    DestAngleEscape,
    DestAngleClosed,
    AfterDest,
    Body,
    BodyEscape,
    InlineCodeOpen { ticks: u32 },
    InlineCode { opener: u32 },
    InlineCodeClose { opener: u32, run: u32 },
    InlineCodeNewline { opener: u32, col: u16, rel_indent: u8, quotes: u16 },
    InlineCodeBacktick { opener: u32, run: u32, quotes: u16 },
    InlineCodeTilde { opener: u32, count: u32, quotes: u16 },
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
    list_indent: u16,
    eol: Eol,
}

const _: () = assert!(std::mem::size_of::<ScanState>() <= 24);

/// Whether `bytes` (starting at root block level, column 0) may contain a CommonMark §4.7 link
/// reference definition.
#[inline]
pub(in crate::markdown) fn contains_ref_def(bytes: &[u8]) -> bool {
    scan_from(ScanState::default(), bytes).1
}

/// Advances `state` over `bytes` in `O(bytes.len())`, returning the new state at EOF and whether
/// any candidate CommonMark §4.7 link reference definition was completed within (or stands open
/// with a destination at the end of) `bytes`.
pub(super) fn scan_from(mut state: ScanState, bytes: &[u8]) -> (ScanState, bool) {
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
            Mode::Body => bytes[i..].iter().position(|&b| matches!(b, b'\n' | b'\r' | b'\\' | b'`')),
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
            match transition(state.mode, &mut state.list_indent, b) {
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
    (state, found || eof_candidate)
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
const fn advance_space(col: u16, rel_indent: u8, list_indent: u16, width: u16) -> (u16, u8) {
    let new_col = col.saturating_add(width);
    if list_indent > 0 && new_col <= list_indent {
        (new_col, 0)
    } else if list_indent > 0 && col < list_indent {
        (new_col, clamp_u8(new_col - list_indent))
    } else {
        (new_col, rel_indent.saturating_add(clamp_u8(width)))
    }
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
const fn is_utf8_lead(b: u8) -> bool {
    (b & 0xc0) != 0x80
}

#[inline]
fn count_label_byte(chars: u16, b: u8) -> Option<u16> {
    let next = if is_utf8_lead(b) { chars.saturating_add(1) } else { chars };
    (next <= MAX_LABEL_CHARS).then_some(next)
}

#[inline]
fn step_ws(col: u16, rel_indent: u8, list_indent: u16, b: u8) -> (u16, u8) {
    let w = if b == b' ' { 1 } else { tab_width(col) };
    advance_space(col, rel_indent, list_indent, w)
}

fn transition(mode: Mode, list_indent: &mut u16, b: u8) -> Step {
    use Step::{Found, Next, Replay};
    match mode {
        Mode::LineStart { col, rel_indent, quotes } => match b {
            b' ' | b'\t' => {
                let (col, rel_indent) = step_ws(col, rel_indent, *list_indent, b);
                Next(Mode::LineStart { col, rel_indent, quotes })
            }
            b'\n' => Next(line_start()),
            _ => {
                let eff_rel = if col < *list_indent {
                    *list_indent = 0;
                    clamp_u8(col)
                } else {
                    rel_indent
                };
                if eff_rel >= 4 {
                    return Next(Mode::SkipLine);
                }
                Next(match b {
                    b'>' => Mode::QuoteAfter { col: col.saturating_add(1), quotes: quotes.saturating_add(1) },
                    b'-' | b'*' | b'+' => Mode::ListMarkerSpace { col: col.saturating_add(1), quotes },
                    b'0'..=b'9' => Mode::OrderedDigits { digits: 1, col: col.saturating_add(1), quotes },
                    b'`' => Mode::FenceOpen { kind: FenceChar::Backtick, count: 1, quotes },
                    b'~' => Mode::FenceOpen { kind: FenceChar::Tilde, count: 1, quotes },
                    b'[' => Mode::Label { chars: 0, content: LabelContent::Empty },
                    b'#' => Mode::SkipLine,
                    b'\\' => Mode::BodyEscape,
                    _ => Mode::Body,
                })
            }
        },
        Mode::QuoteAfter { col, quotes } => match b {
            b' ' => Next(Mode::LineStart { col: col.saturating_add(1), rel_indent: 0, quotes }),
            b'\t' => {
                let w = tab_width(col);
                let (new_col, rel_indent) = advance_space(col.saturating_add(1), 0, *list_indent, w - 1);
                Next(Mode::LineStart { col: new_col, rel_indent, quotes })
            }
            _ => Replay(Mode::LineStart { col, rel_indent: 0, quotes }),
        },
        Mode::OrderedDigits { digits, col, quotes } => match b {
            b'0'..=b'9' if digits < 9 => {
                Next(Mode::OrderedDigits { digits: digits + 1, col: col.saturating_add(1), quotes })
            }
            b'.' | b')' => Next(Mode::ListMarkerSpace { col: col.saturating_add(1), quotes }),
            _ => Replay(Mode::Body),
        },
        Mode::ListMarkerSpace { col, quotes } => match b {
            b' ' => {
                let next = col.saturating_add(1);
                *list_indent = next;
                Next(Mode::LineStart { col: next, rel_indent: 0, quotes })
            }
            b'\t' => {
                let w = tab_width(col);
                let base = col.saturating_add(1);
                *list_indent = base;
                let (next, rel_indent) = advance_space(base, 0, base, w - 1);
                Next(Mode::LineStart { col: next, rel_indent, quotes })
            }
            b'\n' => {
                *list_indent = col.saturating_add(1);
                Next(line_start())
            }
            _ => Replay(Mode::Body),
        },
        Mode::FenceOpen { kind, count, quotes } if b == kind.byte() => {
            Next(Mode::FenceOpen { kind, count: count.saturating_add(1), quotes })
        }
        Mode::FenceOpen { kind, count, quotes } if count >= 3 => {
            Replay(Mode::FenceInfo(FenceSpec { kind, len: count, open_quotes: quotes }))
        }
        Mode::FenceOpen { kind: FenceChar::Backtick, count, .. } => Replay(Mode::InlineCode { opener: count }),
        Mode::FenceOpen { .. } => Replay(Mode::Body),
        Mode::FenceInfo(spec) => match b {
            b'\n' => Next(fence_line_start(spec)),
            // CommonMark §4.5 forbids backticks in backtick-fence info strings.
            b'`' if spec.kind == FenceChar::Backtick => Next(Mode::Body),
            _ => Next(Mode::FenceInfo(spec)),
        },
        Mode::FenceLineStart { spec, seen_quotes, rel_indent, col } => match b {
            b' ' | b'\t' => {
                let w = if b == b' ' { 1 } else { tab_width(col) };
                let (col, rel_indent) = if seen_quotes < spec.open_quotes {
                    (col.saturating_add(w), rel_indent.saturating_add(clamp_u8(w)))
                } else {
                    advance_space(col, rel_indent, *list_indent, w)
                };
                Next(Mode::FenceLineStart { spec, seen_quotes, rel_indent, col })
            }
            b'>' if seen_quotes < spec.open_quotes && rel_indent < 4 => {
                Next(Mode::FenceQuoteAfter { spec, seen_quotes: seen_quotes + 1, col: col.saturating_add(1) })
            }
            b'\n' if seen_quotes < spec.open_quotes => {
                *list_indent = 0;
                Next(line_start())
            }
            b'\n' => Next(fence_line_start(spec)),
            _ if seen_quotes < spec.open_quotes => {
                *list_indent = 0;
                Replay(Mode::LineStart { col, rel_indent, quotes: seen_quotes })
            }
            _ if col < *list_indent => {
                *list_indent = 0;
                Replay(Mode::LineStart { col, rel_indent: clamp_u8(col), quotes: seen_quotes })
            }
            _ if rel_indent < 4 && b == spec.kind.byte() => Next(Mode::FenceClose { spec, close_len: 1 }),
            _ => Next(Mode::FenceBody(spec)),
        },
        Mode::FenceQuoteAfter { spec, seen_quotes, col } => match b {
            b' ' => Next(Mode::FenceLineStart { spec, seen_quotes, rel_indent: 0, col: col.saturating_add(1) }),
            b'\t' => {
                let w = tab_width(col);
                let after = col.saturating_add(1);
                let (new_col, rel_indent) = if seen_quotes < spec.open_quotes {
                    (after.saturating_add(w - 1), clamp_u8(w - 1))
                } else {
                    advance_space(after, 0, *list_indent, w - 1)
                };
                Next(Mode::FenceLineStart { spec, seen_quotes, rel_indent, col: new_col })
            }
            _ => Replay(Mode::FenceLineStart { spec, seen_quotes, rel_indent: 0, col }),
        },
        Mode::FenceClose { spec, close_len } if b == spec.kind.byte() => {
            Next(Mode::FenceClose { spec, close_len: close_len.saturating_add(1) })
        }
        Mode::FenceClose { spec, close_len } if close_len >= spec.len && matches!(b, b' ' | b'\t') => {
            Next(Mode::FenceCloseTrail(spec))
        }
        Mode::FenceClose { spec, close_len } if close_len >= spec.len && b == b'\n' => Next(line_start()),
        Mode::FenceClose { spec, .. } => Next(if b == b'\n' { fence_line_start(spec) } else { Mode::FenceBody(spec) }),
        Mode::FenceCloseTrail(spec) => match b {
            b' ' | b'\t' => Next(Mode::FenceCloseTrail(spec)),
            b'\n' => Next(line_start()),
            _ => Next(Mode::FenceBody(spec)),
        },
        Mode::FenceBody(spec) => Next(if b == b'\n' { fence_line_start(spec) } else { Mode::FenceBody(spec) }),
        Mode::Label { chars, content } => Next(match b {
            b'\\' => count_label_byte(chars, b).map_or(Mode::BodyEscape, |next| Mode::LabelEscape { chars: next }),
            b'[' => Mode::Body,
            b']' if content == LabelContent::NonEmpty => Mode::AfterLabel,
            b']' => Mode::Body,
            b'\n' => count_label_byte(chars, b).map_or_else(line_start, |next| Mode::LabelNewline {
                chars: next,
                content,
                col: 0,
                rel_indent: 0,
                quotes: 0,
            }),
            b' ' | b'\t' => count_label_byte(chars, b).map_or(Mode::Body, |next| Mode::Label { chars: next, content }),
            _ => count_label_byte(chars, b)
                .map_or(Mode::Body, |next| Mode::Label { chars: next, content: LabelContent::NonEmpty }),
        }),
        Mode::LabelEscape { chars } if b.is_ascii_punctuation() => Next(
            count_label_byte(chars, b)
                .map_or(Mode::Body, |next| Mode::Label { chars: next, content: LabelContent::NonEmpty }),
        ),
        Mode::LabelEscape { chars } => Replay(Mode::Label { chars, content: LabelContent::NonEmpty }),
        Mode::LabelNewline { chars, content, col, rel_indent, quotes } => match b {
            b' ' | b'\t' => {
                let (col, rel_indent) = step_ws(col, rel_indent, *list_indent, b);
                Next(Mode::LabelNewline { chars, content, col, rel_indent, quotes })
            }
            b'\n' => Next(line_start()),
            b'>' if rel_indent < 4 => Next(Mode::LabelNewline {
                chars,
                content,
                col: col.saturating_add(1),
                rel_indent: 0,
                quotes: quotes.saturating_add(1),
            }),
            b'`' | b'~' if rel_indent < 4 => {
                let kind = if b == b'`' { FenceChar::Backtick } else { FenceChar::Tilde };
                Next(Mode::LabelLineFence { kind, count: 1, chars, quotes })
            }
            b'=' | b'-' if rel_indent < 4 => Next(Mode::LabelSetext { ch: b, chars: chars.saturating_add(1), content }),
            b'#' if rel_indent < 4 => Next(Mode::LabelHash { count: 1, chars, content }),
            _ => Replay(Mode::Label { chars, content }),
        },
        Mode::LabelLineFence { kind, count, chars, quotes } if b == kind.byte() => {
            let next = count.saturating_add(1);
            Next(if next >= 3 {
                Mode::FenceOpen { kind, count: next, quotes }
            } else {
                Mode::LabelLineFence { kind, count: next, chars, quotes }
            })
        }
        Mode::LabelLineFence { count, chars, .. } => {
            let next_chars = chars.saturating_add(count as u16);
            Replay(if next_chars <= MAX_LABEL_CHARS {
                Mode::Label { chars: next_chars, content: LabelContent::NonEmpty }
            } else {
                Mode::Body
            })
        }
        Mode::LabelSetext { ch, chars, content } => match b {
            x if x == ch => Next(Mode::LabelSetext { ch, chars: chars.saturating_add(1), content }),
            b' ' | b'\t' => Next(Mode::LabelSetextTrail { chars: chars.saturating_add(1), content }),
            b'\n' => Next(line_start()),
            _ => Replay(if chars <= MAX_LABEL_CHARS {
                Mode::Label { chars, content: LabelContent::NonEmpty }
            } else {
                Mode::Body
            }),
        },
        Mode::LabelSetextTrail { chars, content } => match b {
            b' ' | b'\t' => Next(Mode::LabelSetextTrail { chars: chars.saturating_add(1), content }),
            b'\n' => Next(line_start()),
            _ => Replay(if chars <= MAX_LABEL_CHARS {
                Mode::Label { chars, content: LabelContent::NonEmpty }
            } else {
                Mode::Body
            }),
        },
        Mode::LabelHash { count, chars, content } => match b {
            b'#' if count < 6 => Next(Mode::LabelHash { count: count + 1, chars, content }),
            b' ' | b'\t' => Next(Mode::SkipLine),
            b'\n' => Next(line_start()),
            _ => {
                let next_chars = chars.saturating_add(u16::from(count));
                Replay(if next_chars <= MAX_LABEL_CHARS {
                    Mode::Label { chars: next_chars, content: LabelContent::NonEmpty }
                } else {
                    Mode::Body
                })
            }
        },
        Mode::AfterLabel if b == b':' => Next(Mode::AfterColon(ColonLine::SameLine)),
        Mode::AfterLabel => Replay(Mode::Body),
        Mode::AfterColon(line) => Next(match b {
            b' ' | b'\t' => match line {
                ColonLine::SameLine => Mode::AfterColon(ColonLine::SameLine),
                ColonLine::NextLine { rel_indent } => {
                    let w = if b == b'\t' { 4 } else { 1 };
                    Mode::AfterColon(ColonLine::NextLine { rel_indent: rel_indent.saturating_add(w) })
                }
            },
            b'\n' => match line {
                ColonLine::SameLine => Mode::AfterColon(ColonLine::NextLine { rel_indent: 0 }),
                ColonLine::NextLine { .. } => line_start(),
            },
            b'>' if matches!(line, ColonLine::NextLine { rel_indent } if rel_indent < 4) => {
                Mode::AfterColon(ColonLine::NextLine { rel_indent: 0 })
            }
            b'<' => Mode::DestAngle,
            b if b <= 0x20 || b == 0x7f => Mode::Body,
            _ => Mode::DestBare,
        }),
        Mode::DestBare => match b {
            b'\n' => Found(line_start()),
            b' ' | b'\t' => Next(Mode::AfterDest),
            b if b < 0x20 || b == 0x7f => Next(Mode::Body),
            _ => Next(Mode::DestBare),
        },
        Mode::DestAngle => Next(match b {
            b'\n' => line_start(),
            b'<' => Mode::Body,
            b'\\' => Mode::DestAngleEscape,
            b'>' => Mode::DestAngleClosed,
            _ => Mode::DestAngle,
        }),
        Mode::DestAngleEscape => Next(if b == b'\n' { line_start() } else { Mode::DestAngle }),
        Mode::DestAngleClosed => match b {
            b'\n' => Found(line_start()),
            b' ' | b'\t' => Next(Mode::AfterDest),
            _ => Replay(Mode::Body),
        },
        Mode::AfterDest => match b {
            b' ' | b'\t' => Next(Mode::AfterDest),
            b'\n' => Found(line_start()),
            b'"' | b'\'' | b'(' => Found(Mode::Body),
            _ => Replay(Mode::Body),
        },
        Mode::Body => Next(match b {
            b'\n' => line_start(),
            b'\\' => Mode::BodyEscape,
            b'`' => Mode::InlineCodeOpen { ticks: 1 },
            _ => Mode::Body,
        }),
        Mode::BodyEscape => Next(if b == b'\n' { line_start() } else { Mode::Body }),
        Mode::InlineCodeOpen { ticks } => Next(match b {
            b'`' => Mode::InlineCodeOpen { ticks: ticks.saturating_add(1) },
            b'\n' => Mode::InlineCodeNewline { opener: ticks, col: 0, rel_indent: 0, quotes: 0 },
            _ => Mode::InlineCode { opener: ticks },
        }),
        Mode::InlineCode { opener } => Next(match b {
            b'`' => Mode::InlineCodeClose { opener, run: 1 },
            b'\n' => Mode::InlineCodeNewline { opener, col: 0, rel_indent: 0, quotes: 0 },
            _ => Mode::InlineCode { opener },
        }),
        Mode::InlineCodeClose { opener, run } if b == b'`' => {
            Next(Mode::InlineCodeClose { opener, run: run.saturating_add(1) })
        }
        Mode::InlineCodeClose { opener, run } => {
            Replay(if run == opener { Mode::Body } else { Mode::InlineCode { opener } })
        }
        Mode::InlineCodeNewline { opener, col, rel_indent, quotes } => Next(match b {
            b' ' | b'\t' => {
                let (col, rel_indent) = step_ws(col, rel_indent, *list_indent, b);
                Mode::InlineCodeNewline { opener, col, rel_indent, quotes }
            }
            b'\n' => line_start(),
            b'>' if rel_indent < 4 => Mode::InlineCodeNewline {
                opener,
                col: col.saturating_add(1),
                rel_indent: 0,
                quotes: quotes.saturating_add(1),
            },
            b'~' if rel_indent < 4 => Mode::InlineCodeTilde { opener, count: 1, quotes },
            b'`' if rel_indent < 4 => Mode::InlineCodeBacktick { opener, run: 1, quotes },
            b'`' => Mode::InlineCodeClose { opener, run: 1 },
            _ => Mode::InlineCode { opener },
        }),
        Mode::InlineCodeBacktick { opener, run, quotes } if b == b'`' => {
            Next(Mode::InlineCodeBacktick { opener, run: run.saturating_add(1), quotes })
        }
        Mode::InlineCodeBacktick { opener, run, quotes } => Replay(if run == opener {
            Mode::Body
        } else if run >= 3 {
            Mode::FenceInfo(FenceSpec { kind: FenceChar::Backtick, len: run, open_quotes: quotes })
        } else {
            Mode::InlineCode { opener }
        }),
        Mode::InlineCodeTilde { opener, count, quotes } if b == b'~' => {
            let next = count.saturating_add(1);
            Next(if next >= 3 {
                Mode::FenceOpen { kind: FenceChar::Tilde, count: next, quotes }
            } else {
                Mode::InlineCodeTilde { opener, count: next, quotes }
            })
        }
        Mode::InlineCodeTilde { opener, .. } => Replay(Mode::InlineCode { opener }),
        Mode::SkipLine => Next(if b == b'\n' { line_start() } else { Mode::SkipLine }),
    }
}

/// Conservative check used by the `DeepTail` fast path (which bypasses `pulldown-cmark`).
///
/// Rejects mid-line `]:` (for example `array[i]: v`, `{ [key]: val }`, `` `[foo]: /url` ``) using
/// CommonMark §4.7's rule that unescaped `[` is forbidden inside a link label, while treating any
/// arbitrary container/indent prefix (`>`, list markers, spaces, tabs) before `[` as potentially
/// valid at deep nesting and also catching destinations arriving on the line after `[label]:\n`.
pub(super) fn deep_tail_may_have_ref_def(bytes: &[u8], cut_start: usize, check_from: usize) -> bool {
    if check_from > cut_start && bytes[check_from - 1] == b'\n' {
        let mut p = check_from - 1;
        while p > cut_start && matches!(bytes[p - 1], b' ' | b'\t' | b'\r') {
            p -= 1;
        }
        if p >= cut_start + 2
            && bytes[p - 2] == b']'
            && bytes[p - 1] == b':'
            && has_non_ws_before_blank_line(&bytes[check_from..])
            && closing_bracket_starts_label(bytes, cut_start, p - 2)
        {
            return true;
        }
    }
    let mut search = check_from;
    while search + 1 < bytes.len() {
        let Some(rel) = bytes[search..].windows(2).position(|w| w == b"]:") else {
            break;
        };
        let close_bracket = search + rel;
        if closing_bracket_starts_label(bytes, cut_start, close_bracket) {
            return true;
        }
        search = close_bracket + 2;
    }
    false
}

fn has_non_ws_before_blank_line(slice: &[u8]) -> bool {
    for &b in slice {
        match b {
            b' ' | b'\t' | b'\r' | b'>' => {}
            b'\n' => return false,
            _ => return true,
        }
    }
    false
}

fn is_escaped(bytes: &[u8], floor: usize, at: usize) -> bool {
    let mut slashes = 0usize;
    let mut i = at;
    while i > floor && bytes[i - 1] == b'\\' {
        slashes += 1;
        i -= 1;
    }
    slashes % 2 == 1
}

fn closing_bracket_starts_label(bytes: &[u8], floor: usize, close_bracket: usize) -> bool {
    if is_escaped(bytes, floor, close_bracket) {
        return false;
    }
    let mut i = close_bracket;
    let mut chars = 0u16;
    let mut content = LabelContent::Empty;
    let mut line_content = LabelContent::NonEmpty;
    while i > floor {
        i -= 1;
        let b = bytes[i];
        if b == b'\n' {
            if line_content == LabelContent::Empty {
                return false;
            }
            line_content = LabelContent::Empty;
            chars = chars.saturating_add(1);
            if chars > MAX_LABEL_CHARS {
                return false;
            }
            continue;
        }
        if b == b']' && !is_escaped(bytes, floor, i) {
            return false;
        }
        if b == b'[' && !is_escaped(bytes, floor, i) {
            if content == LabelContent::Empty {
                return false;
            }
            let line_start = bytes[floor..i].iter().rposition(|&c| c == b'\n').map_or(floor, |rel| floor + rel + 1);
            return is_deep_tail_container_prefix(&bytes[line_start..i]);
        }
        if is_utf8_lead(b) {
            chars = chars.saturating_add(1);
            if chars > MAX_LABEL_CHARS {
                return false;
            }
        }
        if !matches!(b, b' ' | b'\t' | b'\r') {
            content = LabelContent::NonEmpty;
            if b != b'>' {
                line_content = LabelContent::NonEmpty;
            }
        }
    }
    // Reached `cut_start` without an unescaped `[`, `]`, or blank line; bail conservatively.
    true
}

fn is_deep_tail_container_prefix(prefix: &[u8]) -> bool {
    let mut i = 0usize;
    while i < prefix.len() {
        match prefix[i] {
            b' ' | b'\t' | b'>' => i += 1,
            b'-' | b'*' | b'+' if i + 1 < prefix.len() && matches!(prefix[i + 1], b' ' | b'\t') => {
                i += 2;
            }
            b'0'..=b'9' => {
                let start = i;
                while i < prefix.len() && prefix[i].is_ascii_digit() && i - start < 9 {
                    i += 1;
                }
                if i + 1 < prefix.len() && matches!(prefix[i], b'.' | b')') && matches!(prefix[i + 1], b' ' | b'\t') {
                    i += 2;
                } else {
                    return false;
                }
            }
            _ => return false,
        }
    }
    true
}

#[cfg(test)]
#[path = "ref_def_tests.rs"]
mod tests;
