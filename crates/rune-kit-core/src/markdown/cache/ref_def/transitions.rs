//! Byte transitions for the streaming reference-definition scanner.

use super::{
    ColonLine, FenceChar, FenceSpec, LabelContent, ListStack, Mode, ResumeCtx, Step, clamp_u8,
    count_label_byte, fence_line_start, finish_list_marker, is_rule_or_setext_end, is_utf8_lead,
    line_start, step_continuation_start, tab_width, ws_width,
};

pub(super) fn transition(mode: Mode, lists: &mut ListStack, b: u8) -> Step {
    use Step::{Found, Next, Replay};
    match mode {
        Mode::LineStart { col, rel_indent, quotes } => match b {
            b' ' | b'\t' => {
                let w = ws_width(col, b);
                Next(Mode::LineStart {
                    col: col.saturating_add(w),
                    rel_indent: rel_indent.saturating_add(clamp_u8(w)),
                    quotes,
                })
            }
            b'\n' => Next(line_start()),
            b'>' => {
                if lists.effective_rel(quotes, col, rel_indent) >= 4 {
                    return Next(Mode::SkipLine);
                }
                Next(Mode::QuoteAfter { col: col.saturating_add(1), quotes: quotes.saturating_add(1) })
            }
            _ => {
                lists.pop_to(quotes, col);
                if lists.effective_rel(quotes, col, rel_indent) >= 4 {
                    return Next(Mode::SkipLine);
                }
                Next(match b {
                    b'-' | b'*' | b'+' => {
                        let next = col.saturating_add(1);
                        Mode::ListMarkerSpace { marker_end: next, spaces: 0, col: next, quotes }
                    }
                    b'0'..=b'9' => Mode::OrderedDigits { digits: 1, col: col.saturating_add(1), quotes },
                    b'`' => Mode::FenceOpen { kind: FenceChar::Backtick, count: 1, quotes },
                    b'~' => Mode::FenceOpen { kind: FenceChar::Tilde, count: 1, quotes },
                    b'[' => Mode::Label { chars: 0, content: LabelContent::Empty, open_quotes: quotes },
                    b'#' => Mode::SkipLine,
                    b'\\' => Mode::BodyEscape(quotes),
                    _ => Mode::Body(quotes),
                })
            }
        },
        Mode::QuoteAfter { col, quotes } => match b {
            b' ' => Next(Mode::LineStart { col: col.saturating_add(1), rel_indent: 0, quotes }),
            b'\t' => {
                let w = tab_width(col);
                Next(Mode::LineStart { col: col.saturating_add(w), rel_indent: clamp_u8(w - 1), quotes })
            }
            _ => Replay(Mode::LineStart { col, rel_indent: 0, quotes }),
        },
        Mode::OrderedDigits { digits, col, quotes } => match b {
            b'0'..=b'9' if digits < 9 => {
                Next(Mode::OrderedDigits { digits: digits + 1, col: col.saturating_add(1), quotes })
            }
            b'.' | b')' => {
                let next = col.saturating_add(1);
                Next(Mode::ListMarkerSpace { marker_end: next, spaces: 0, col: next, quotes })
            }
            _ => Replay(Mode::Body(quotes)),
        },
        Mode::ListMarkerSpace { marker_end, spaces, col, quotes } => {
            finish_list_marker(lists, marker_end, spaces, col, quotes, b)
        }
        Mode::FenceOpen { kind, count, quotes } if b == kind.byte() => {
            Next(Mode::FenceOpen { kind, count: count.saturating_add(1), quotes })
        }
        Mode::FenceOpen { kind, count, quotes } if count >= 3 => {
            Replay(Mode::FenceInfo(FenceSpec { kind, len: count, open_quotes: quotes }))
        }
        Mode::FenceOpen { kind: FenceChar::Backtick, count, quotes } => {
            Replay(Mode::InlineCode { opener: count, open_quotes: quotes })
        }
        Mode::FenceOpen { quotes, .. } => Replay(Mode::Body(quotes)),
        Mode::FenceInfo(spec) => match b {
            b'\n' => Next(fence_line_start(spec)),
            // CommonMark §4.5 forbids backticks in backtick-fence info strings; skip the line so
            // trailing backticks cannot open a phantom inline code span across lines.
            b'`' if spec.kind == FenceChar::Backtick => Next(Mode::SkipLine),
            _ => Next(Mode::FenceInfo(spec)),
        },
        Mode::FenceLineStart { spec, seen_quotes, rel_indent, col } => match b {
            b' ' | b'\t' => {
                let w = ws_width(col, b);
                Next(Mode::FenceLineStart {
                    spec,
                    seen_quotes,
                    rel_indent: rel_indent.saturating_add(clamp_u8(w)),
                    col: col.saturating_add(w),
                })
            }
            b'>' if seen_quotes < spec.open_quotes && rel_indent < 4 => {
                Next(Mode::FenceQuoteAfter { spec, seen_quotes: seen_quotes + 1, col: col.saturating_add(1) })
            }
            b'\n' if seen_quotes < spec.open_quotes => {
                lists.pop_to(seen_quotes, 0);
                Next(line_start())
            }
            b'\n' => Next(fence_line_start(spec)),
            _ if seen_quotes < spec.open_quotes => {
                lists.pop_to(seen_quotes, col);
                Replay(Mode::LineStart { col, rel_indent, quotes: seen_quotes })
            }
            _ if lists.active_indent_at(seen_quotes).is_some_and(|req| col < req) => {
                lists.pop_to(seen_quotes, col);
                Replay(Mode::LineStart { col, rel_indent, quotes: seen_quotes })
            }
            _ => {
                let eff_rel = lists.effective_rel(seen_quotes, col, rel_indent);
                if eff_rel < 4 && b == spec.kind.byte() {
                    Next(Mode::FenceClose { spec, close_len: 1 })
                } else {
                    Next(Mode::FenceBody(spec))
                }
            }
        },
        Mode::FenceQuoteAfter { spec, seen_quotes, col } => match b {
            b' ' => Next(Mode::FenceLineStart { spec, seen_quotes, rel_indent: 0, col: col.saturating_add(1) }),
            b'\t' => {
                let w = tab_width(col);
                Next(Mode::FenceLineStart {
                    spec,
                    seen_quotes,
                    rel_indent: clamp_u8(w - 1),
                    col: col.saturating_add(w),
                })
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
        Mode::Label { chars, content, open_quotes } => Next(match b {
            b'\\' => count_label_byte(chars, b)
                .map_or(Mode::BodyEscape(open_quotes), |next| Mode::LabelEscape { chars: next, open_quotes }),
            b'[' => Mode::Body(open_quotes),
            b']' if content == LabelContent::NonEmpty => Mode::AfterLabel { open_quotes },
            b']' => Mode::Body(open_quotes),
            b'\n' => count_label_byte(chars, b).map_or_else(line_start, |next| Mode::LabelNewline {
                chars: next,
                content,
                open_quotes,
                seen_quotes: 0,
                col: 0,
                rel_indent: 0,
            }),
            b' ' | b'\t' => count_label_byte(chars, b).map_or(Mode::Body(open_quotes), |next| Mode::Label {
                chars: next,
                content,
                open_quotes,
            }),
            _ => count_label_byte(chars, b).map_or(Mode::Body(open_quotes), |next| Mode::Label {
                chars: next,
                content: LabelContent::NonEmpty,
                open_quotes,
            }),
        }),
        Mode::LabelEscape { chars, open_quotes } if b.is_ascii_punctuation() => {
            Next(count_label_byte(chars, b).map_or(Mode::Body(open_quotes), |next| Mode::Label {
                chars: next,
                content: LabelContent::NonEmpty,
                open_quotes,
            }))
        }
        Mode::LabelEscape { chars, open_quotes } => {
            Replay(Mode::Label { chars, content: LabelContent::NonEmpty, open_quotes })
        }
        Mode::LabelNewline { chars, content, open_quotes, seen_quotes, col, rel_indent } => match b {
            b' ' | b'\t' => {
                let w = ws_width(col, b);
                Next(Mode::LabelNewline {
                    chars,
                    content,
                    open_quotes,
                    seen_quotes,
                    col: col.saturating_add(w),
                    rel_indent: rel_indent.saturating_add(clamp_u8(w)),
                })
            }
            b'\n' => Next(line_start()),
            b'`' | b'~' if rel_indent < 4 => {
                let kind = if b == b'`' { FenceChar::Backtick } else { FenceChar::Tilde };
                Next(Mode::LabelLineFence { kind, count: 1, chars, open_quotes, seen_quotes })
            }
            _ => {
                let ctx = ResumeCtx::Label { chars, content, open_quotes };
                step_continuation_start(ctx, seen_quotes, col, rel_indent, b).unwrap_or(Replay(Mode::Label {
                    chars,
                    content,
                    open_quotes,
                }))
            }
        },
        Mode::LabelLineFence { kind, count, chars, open_quotes, seen_quotes } if b == kind.byte() => {
            Next(Mode::LabelLineFence { kind, count: count.saturating_add(1), chars, open_quotes, seen_quotes })
        }
        Mode::LabelLineFence { kind: FenceChar::Tilde, count, seen_quotes, .. } if count >= 3 => {
            Replay(Mode::FenceInfo(FenceSpec { kind: FenceChar::Tilde, len: count, open_quotes: seen_quotes }))
        }
        Mode::LabelLineFence { kind: FenceChar::Backtick, count, chars, open_quotes, seen_quotes } if count >= 3 => {
            Replay(Mode::LabelBacktickFenceInfo {
                len: count,
                chars: chars.saturating_add(count),
                open_quotes,
                seen_quotes,
            })
        }
        Mode::LabelLineFence { count, chars, open_quotes, .. } => {
            Replay(ResumeCtx::Label { chars, content: LabelContent::NonEmpty, open_quotes }.resume_after(count))
        }
        Mode::LabelBacktickFenceInfo { len, chars, open_quotes, seen_quotes } => match b {
            b'\n' => Next(fence_line_start(FenceSpec { kind: FenceChar::Backtick, len, open_quotes: seen_quotes })),
            // Backtick inside a backtick-fence info string disqualifies the fence, so this line
            // remains part of the open link label.
            b'`' => Next(count_label_byte(chars, b).map_or(Mode::Body(open_quotes), |next| Mode::Label {
                chars: next,
                content: LabelContent::NonEmpty,
                open_quotes,
            })),
            _ => Next(Mode::LabelBacktickFenceInfo {
                len,
                chars: if is_utf8_lead(b) { chars.saturating_add(1) } else { chars },
                open_quotes,
                seen_quotes,
            }),
        },
        Mode::ContQuoteAfter { ctx, seen_quotes, col } => match b {
            b' ' => Next(ctx.newline_mode(seen_quotes, col.saturating_add(1), 0)),
            b'\t' => {
                let w = tab_width(col);
                Next(ctx.newline_mode(seen_quotes, col.saturating_add(w), clamp_u8(w - 1)))
            }
            _ => Replay(ctx.newline_mode(seen_quotes, col, 0)),
        },
        Mode::ContInterrupt { ctx, ch, count, seen_quotes, col } => match b {
            x if x == ch => Next(Mode::ContInterrupt {
                ctx,
                ch,
                count: count.saturating_add(1),
                seen_quotes,
                col: col.saturating_add(1),
            }),
            b' ' | b'\t' if count == 1 && matches!(ch, b'-' | b'*' | b'+') => {
                Replay(Mode::ListMarkerSpace { marker_end: col, spaces: 0, col, quotes: seen_quotes })
            }
            b' ' | b'\t' => Next(Mode::ContRuleTrail { ctx, ch, count }),
            b'|' | b':' if ch == b'-' && matches!(ctx, ResumeCtx::InlineCode { .. }) => {
                Next(Mode::SkipLine)
            }
            b'\n' if is_rule_or_setext_end(ch, count) => Next(line_start()),
            _ => Replay(ctx.resume_after(u16::from(count))),
        },
        Mode::ContRuleTrail { ctx, ch, count } => match b {
            b' ' | b'\t' => Next(Mode::ContRuleTrail { ctx, ch, count }),
            x if x == ch && matches!(ch, b'-' | b'*' | b'_') => {
                Next(Mode::ContRuleTrail { ctx, ch, count: count.saturating_add(1) })
            }
            b'|' | b':' if ch == b'-' && matches!(ctx, ResumeCtx::InlineCode { .. }) => {
                Next(Mode::SkipLine)
            }
            b'\n' if is_rule_or_setext_end(ch, count) => Next(line_start()),
            _ => Replay(ctx.resume_after(u16::from(count))),
        },
        Mode::ContHash { ctx, count } => match b {
            b'#' if count < 6 => Next(Mode::ContHash { ctx, count: count + 1 }),
            b' ' | b'\t' => Next(Mode::SkipLine),
            b'\n' => Next(line_start()),
            _ => Replay(ctx.resume_after(u16::from(count))),
        },
        Mode::ContOrderedOne { ctx, seen_quotes, col, delim } => match b {
            b'.' | b')' if !delim => {
                Next(Mode::ContOrderedOne { ctx, seen_quotes, col: col.saturating_add(1), delim: true })
            }
            b' ' | b'\t' if delim => {
                Replay(Mode::ListMarkerSpace { marker_end: col, spaces: 0, col, quotes: seen_quotes })
            }
            _ => Replay(ctx.resume_after(1 + u16::from(delim))),
        },
        Mode::AfterLabel { open_quotes } if b == b':' => {
            Next(Mode::AfterColon { line: ColonLine::SameLine, open_quotes })
        }
        Mode::AfterLabel { open_quotes } => Replay(Mode::Body(open_quotes)),
        Mode::AfterColon { line, open_quotes } => match b {
            b' ' | b'\t' => Next(match line {
                ColonLine::SameLine => Mode::AfterColon { line: ColonLine::SameLine, open_quotes },
                ColonLine::NextLine { rel_indent, seen_quotes } => {
                    let w = if b == b'\t' { 4 } else { 1 };
                    Mode::AfterColon {
                        line: ColonLine::NextLine { rel_indent: rel_indent.saturating_add(w), seen_quotes },
                        open_quotes,
                    }
                }
            }),
            b'\n' => Next(match line {
                ColonLine::SameLine => {
                    Mode::AfterColon { line: ColonLine::NextLine { rel_indent: 0, seen_quotes: 0 }, open_quotes }
                }
                ColonLine::NextLine { .. } => line_start(),
            }),
            b'>' if matches!(line, ColonLine::NextLine { rel_indent, .. } if rel_indent < 4) => {
                let ColonLine::NextLine { rel_indent, seen_quotes } = line else { unreachable!() };
                if seen_quotes < open_quotes {
                    Next(Mode::AfterColon {
                        line: ColonLine::NextLine { rel_indent: 0, seen_quotes: seen_quotes + 1 },
                        open_quotes,
                    })
                } else {
                    Replay(Mode::LineStart { col: u16::from(rel_indent), rel_indent, quotes: seen_quotes })
                }
            }
            b'<' => Next(Mode::DestAngle),
            b if b <= 0x20 || b == 0x7f => Next(Mode::Body(open_quotes)),
            _ => Next(Mode::DestBare),
        },
        Mode::DestBare => match b {
            b'\n' => Found(line_start()),
            b' ' | b'\t' => Next(Mode::AfterDest),
            b if b < 0x20 || b == 0x7f => Next(Mode::Body(0)),
            _ => Next(Mode::DestBare),
        },
        Mode::DestAngle => Next(match b {
            b'\n' => line_start(),
            b'<' => Mode::Body(0),
            b'\\' => Mode::DestAngleEscape,
            b'>' => Mode::DestAngleClosed,
            _ => Mode::DestAngle,
        }),
        Mode::DestAngleEscape => Next(if b == b'\n' { line_start() } else { Mode::DestAngle }),
        Mode::DestAngleClosed => match b {
            b'\n' => Found(line_start()),
            b' ' | b'\t' => Next(Mode::AfterDest),
            _ => Replay(Mode::Body(0)),
        },
        Mode::AfterDest => match b {
            b' ' | b'\t' => Next(Mode::AfterDest),
            b'\n' => Found(line_start()),
            b'"' | b'\'' | b'(' => Found(Mode::Body(0)),
            _ => Replay(Mode::Body(0)),
        },
        Mode::Body(quotes) => Next(match b {
            b'\n' => line_start(),
            b'\\' => Mode::BodyEscape(quotes),
            b'`' => Mode::InlineCodeOpen { ticks: 1, open_quotes: quotes },
            _ => Mode::Body(quotes),
        }),
        Mode::BodyEscape(quotes) => Next(if b == b'\n' { line_start() } else { Mode::Body(quotes) }),
        Mode::InlineCodeOpen { ticks, open_quotes } => Next(match b {
            b'`' => Mode::InlineCodeOpen { ticks: ticks.saturating_add(1), open_quotes },
            b'\n' => Mode::InlineCodeNewline { opener: ticks, open_quotes, seen_quotes: 0, col: 0, rel_indent: 0 },
            _ => Mode::InlineCode { opener: ticks, open_quotes },
        }),
        Mode::InlineCode { opener, open_quotes } => Next(match b {
            b'`' => Mode::InlineCodeClose { opener, run: 1, open_quotes },
            b'\n' => Mode::InlineCodeNewline { opener, open_quotes, seen_quotes: 0, col: 0, rel_indent: 0 },
            _ => Mode::InlineCode { opener, open_quotes },
        }),
        Mode::InlineCodeClose { opener, run, open_quotes } if b == b'`' => {
            Next(Mode::InlineCodeClose { opener, run: run.saturating_add(1), open_quotes })
        }
        Mode::InlineCodeClose { opener, run, open_quotes } => {
            Replay(if run == opener { Mode::Body(open_quotes) } else { Mode::InlineCode { opener, open_quotes } })
        }
        Mode::InlineCodeNewline { opener, open_quotes, seen_quotes, col, rel_indent } => match b {
            b' ' | b'\t' => {
                let w = ws_width(col, b);
                Next(Mode::InlineCodeNewline {
                    opener,
                    open_quotes,
                    seen_quotes,
                    col: col.saturating_add(w),
                    rel_indent: rel_indent.saturating_add(clamp_u8(w)),
                })
            }
            b'\n' => Next(line_start()),
            b'~' if rel_indent < 4 => Next(Mode::InlineCodeTilde { opener, count: 1, open_quotes, seen_quotes }),
            b'`' if rel_indent < 4 => Next(Mode::InlineCodeBacktick { opener, run: 1, open_quotes, seen_quotes }),
            b'`' => Next(Mode::InlineCodeClose { opener, run: 1, open_quotes }),
            _ => {
                let ctx = ResumeCtx::InlineCode { opener, open_quotes };
                step_continuation_start(ctx, seen_quotes, col, rel_indent, b)
                    .unwrap_or(Next(Mode::InlineCode { opener, open_quotes }))
            }
        },
        Mode::InlineCodeBacktick { opener, run, open_quotes, seen_quotes } if b == b'`' => {
            Next(Mode::InlineCodeBacktick { opener, run: run.saturating_add(1), open_quotes, seen_quotes })
        }
        // CommonMark §4.5: a leading run of >= 3 backticks interrupts a paragraph as a fenced code
        // block even when it matches an unclosed inline code span's backtick count.
        Mode::InlineCodeBacktick { opener, run, open_quotes, seen_quotes } => Replay(if run >= 3 {
            Mode::FenceInfo(FenceSpec { kind: FenceChar::Backtick, len: run, open_quotes: seen_quotes })
        } else if run == opener {
            Mode::Body(open_quotes)
        } else {
            Mode::InlineCode { opener, open_quotes }
        }),
        Mode::InlineCodeTilde { opener, count, open_quotes, seen_quotes } if b == b'~' => {
            let next = count.saturating_add(1);
            Next(if next >= 3 {
                Mode::FenceOpen { kind: FenceChar::Tilde, count: next, quotes: seen_quotes }
            } else {
                Mode::InlineCodeTilde { opener, count: next, open_quotes, seen_quotes }
            })
        }
        Mode::InlineCodeTilde { opener, open_quotes, .. } => Replay(Mode::InlineCode { opener, open_quotes }),
        Mode::SkipLine => Next(if b == b'\n' { line_start() } else { Mode::SkipLine }),
    }
}
