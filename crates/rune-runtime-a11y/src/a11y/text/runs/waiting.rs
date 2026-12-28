//! Deferred (`!p.shaped`) paragraph line extraction for accessibility.
//!
//! `WaitingShape::Exact` preserves contextual LTR advances (via
//! `ParagraphLayout::for_each_waiting_a11y_line_with_advances` and
//! `AsciiLine::waiting_ltr_advances`) for focused-field geometry queries, while
//! `WaitingShape::Fast` uses `O(1)` `AsciiLine` advances without eager shaping for
//! non-input deferred `by_line` blocks until background `TEXT_FILL` shapes them.

#![forbid(unsafe_code)]

use crate::text::{AsciiLine, ParagraphLayout, Piece, TextFlow};

use super::shaped::{A11Y_MAX_CHARS, RawCluster, push_piece_runs};
use super::{Line, custom_lines};

/// Controls whether unshaped waiting paragraph rows invoke contextual LTR shaping.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)]
pub enum WaitingShape {
    /// Resolve contextual shaped advances for every waiting row.
    Exact,
    /// Skip eager contextual shaping and read `O(1)` `AsciiLine` advances only.
    Fast,
}

/// Like [`super::lines`], selecting how unshaped waiting `ParagraphLayout` rows are measured.
#[doc(hidden)]
pub fn lines_with_waiting(
    layout: TextFlow<'_>,
    content: &str,
    pills: &[crate::text::PillChip],
    s: f32,
    origin: [f32; 2],
    waiting_shape: WaitingShape,
) -> Vec<Line> {
    if let TextFlow::Custom(c) = layout {
        return custom_lines(c, content, s, origin);
    }
    let line_hint = match layout {
        TextFlow::Single(l) => l.len(),
        TextFlow::Columns(c) => c.layout.len(),
        TextFlow::Paragraphs(pl) => pl.paragraphs.len(),
        TextFlow::Custom(_) => 0,
    };
    let mut out = Vec::with_capacity(line_hint.min(A11Y_MAX_CHARS * 16));
    let mut raw_clusters: Vec<RawCluster> = Vec::new();
    let waiting = match layout {
        TextFlow::Paragraphs(pl) => pl.waiting_ascii(),
        TextFlow::Single(_) | TextFlow::Columns(_) | TextFlow::Custom(_) => None,
    };
    for p in layout.pieces() {
        if !p.shaped {
            let (TextFlow::Paragraphs(pl), Some(ascii)) = (layout, waiting) else {
                break;
            };
            if !push_waiting_piece(pl, &p, ascii, content, s, origin, waiting_shape, &mut out) {
                break;
            }
        } else {
            let blank_dx = layout.blank_line_layout_x(&p) / s;
            push_piece_runs(p, content, pills, s, origin, blank_dx, &mut raw_clusters, &mut out);
        }
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn push_waiting_piece(
    pl: &ParagraphLayout,
    p: &Piece<'_>,
    ascii: &AsciiLine,
    content: &str,
    s: f32,
    origin: [f32; 2],
    waiting_shape: WaitingShape,
    out: &mut Vec<Line>,
) -> bool {
    let mut ok = true;
    let handled = match waiting_shape {
        WaitingShape::Exact => pl.for_each_waiting_a11y_line_with_advances(
            p,
            |ls, le, pos, sw, col, tc, ms, ts, advs| {
                let has_prior = !out.is_empty();
                ok = push_waiting_ascii_line(
                    content.get(ls..le).unwrap_or_default(),
                    (ls, le),
                    pos,
                    ascii,
                    Some((col, tc, ms, ts)),
                    sw,
                    advs,
                    has_prior,
                    content,
                    s,
                    origin,
                    out,
                );
                ok
            },
        ),
        WaitingShape::Fast => {
            pl.for_each_waiting_a11y_line(p, |ls, le, pos, sw, col, tc, ms, ts| {
                let has_prior = !out.is_empty();
                ok = push_waiting_ascii_line(
                    content.get(ls..le).unwrap_or_default(),
                    (ls, le),
                    pos,
                    ascii,
                    Some((col, tc, ms, ts)),
                    sw,
                    None,
                    has_prior,
                    content,
                    s,
                    origin,
                    out,
                );
                ok
            })
        }
    };
    if !handled {
        let mut y_acc = pl.waiting_piece_base_y(p);
        let mut at = p.start;
        for raw in content.get(p.start..p.end).unwrap_or_default().split('\n') {
            let words = if at + raw.len() < p.end {
                raw.strip_suffix('\r').unwrap_or(raw)
            } else {
                raw
            };
            let shaped = (waiting_shape == WaitingShape::Exact
                && p.flow != crate::el::Flow::Rtl
                && words.is_ascii())
            .then(|| ascii.waiting_ltr_advances(words))
            .flatten();
            let x = pl.waiting_line_x_offset_with(p, words, shaped.as_ref().map(|v| v.1));
            let (ls, le, pos) = (at, at + words.len(), [x, y_acc.round() as f32]);
            at += raw.len() + 1;
            y_acc += f64::from(ascii.height);
            let has_prior = !out.is_empty();
            if !push_waiting_ascii_line(
                words,
                (ls, le),
                pos,
                ascii,
                None,
                false,
                shaped.as_ref().map(|v| &*v.0),
                has_prior,
                content,
                s,
                origin,
                out,
            ) {
                return false;
            }
        }
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn push_waiting_ascii_line(
    words: &str,
    (line_start, line_end): (usize, usize),
    [px, py]: [f32; 2],
    ascii: &AsciiLine,
    mut tab: Option<(u32, u8, bool, f32)>,
    soft_wrap: bool,
    shaped_advs: Option<&[f32]>,
    has_prior_output: bool,
    content: &str,
    s: f32,
    origin: [f32; 2],
    out: &mut Vec<Line>,
) -> bool {
    let n = words.len();
    let (mut lengths, mut positions, mut widths) = (
        Vec::with_capacity(n + 1),
        Vec::with_capacity(n + 1),
        Vec::with_capacity(n + 1),
    );
    let (mut cx, mut max_x, wb) = (px, 0.0f32, words.as_bytes());
    let after_str = soft_wrap.then(|| content.get(line_end..)).flatten();
    let after = after_str.and_then(|t| t.as_bytes().first().copied());
    let is_ascii_line = words.is_ascii() && after.is_none_or(|b| b < 0x80);
    if is_ascii_line {
        let shaped_slice = shaped_advs.filter(|a| a.len() == n);
        for (i, &b) in wb.iter().enumerate() {
            let adv = if b == b'\t' {
                let Some((col, tc, ms, ts)) = tab.as_mut() else {
                    return false;
                };
                let fill = if *ms && *tc > 1 {
                    let st = u32::from(*tc);
                    st - (*col % st)
                } else {
                    1
                };
                *col = col.saturating_add(fill);
                let cell = ascii.advance[0];
                if fill <= 1 || cell <= 0.0 || !ts.is_finite() || *ts <= 0.0 {
                    cell
                } else {
                    cell + ((fill - 1) as f32 * (cell / *ts)) * *ts
                }
            } else if (0x20..0x7f).contains(&b) {
                if let Some((col, ..)) = tab.as_mut() {
                    *col = col.saturating_add(1);
                }
                shaped_slice.map_or_else(
                    || ascii.exact_char_advance(b, wb.get(i + 1).copied().or(after)),
                    |a| a[i],
                )
            } else {
                return false;
            };
            let (vis_left, vis_w) = ((cx - px) / s, adv / s);
            max_x = max_x.max(vis_left + vis_w.max(0.0));
            lengths.push(1);
            positions.push(vis_left.max(0.0));
            widths.push(vis_w);
            cx += adv;
        }
    } else if !ascii.for_each_waiting_char_advance(words, after_str, |_, blen, adv| {
        let Ok(blen_u8) = u8::try_from(blen) else {
            return false;
        };
        let (vis_left, vis_w) = ((cx - px) / s, adv / s);
        max_x = max_x.max(vis_left + vis_w.max(0.0));
        lengths.push(blen_u8);
        positions.push(vis_left.max(0.0));
        widths.push(vis_w);
        cx += adv;
        true
    }) {
        return false;
    }
    let mut word_starts = if is_ascii_line {
        rune_text::segmenter::non_complex_word_starts(words, n)
    } else {
        rune_text::segmenter::word_starts_for_lengths(words, &lengths)
    };
    if has_prior_output
        && super::first_segment_is_word(words)
        && word_starts.first() != Some(&0)
    {
        word_starts.insert(0, 0);
    }
    let br = if soft_wrap {
        0
    } else if content.as_bytes().get(line_end..line_end + 2) == Some(b"\r\n") {
        2
    } else {
        usize::from(content.as_bytes().get(line_end) == Some(&b'\n'))
    };
    if br > 0 {
        lengths.push(br as u8);
        positions.push(max_x);
        widths.push(0.0);
    }
    let [min_y, max_y] = ascii.box_bounds();
    let (top, height) = if min_y.is_finite() && max_y.is_finite() && max_y >= min_y {
        ((py + min_y) / s, (max_y - min_y) / s)
    } else {
        (py / s, ascii.height / s)
    };
    out.push(Line {
        range: line_start..(line_end + br),
        text: None,
        raw_offsets: None,
        rect: [origin[0] + px / s, origin[1] + top, max_x, height],
        lengths,
        positions,
        widths,
        word_starts,
        rtl: false,
        continues_line: false,
        spelling_error: false,
        highlighted: false,
        lang: None,
    });
    true
}
