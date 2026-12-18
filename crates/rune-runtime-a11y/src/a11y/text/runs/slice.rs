//! Single-piece and row-range plain-text line extraction for lazy iOS session geometry.

#![forbid(unsafe_code)]

use std::ops::Range;

use crate::text::{ParagraphLayout, Piece, TextFlow};

use super::shaped::{RawCluster, push_piece_runs};
use super::{Line, push_waiting_ascii_line};

/// Signals that real accessibility line-piece extraction is linked (false in `a11y_stub`).
#[doc(hidden)]
pub const HAS_TEXT_PIECE_LINES: bool = true;

/// Extracts `Line`s for a single pill-free `ParagraphLayout` piece `p`, matching
/// [`super::lines`] bit-for-bit (including `word_starts` when `has_prior_output` is `true` for
/// pieces after the first) without visiting sibling pieces or draining waiting rows.
///
/// When `row_range` is `Some(r0..r1)` and `p` is an unwrapped waiting run, only source rows in
/// `r0..r1` are materialized (rows outside the range are skipped without shaping or allocating
/// character arrays). Returns `(lines, ok)`.
#[doc(hidden)]
pub fn plain_piece_lines(
    pl: &ParagraphLayout,
    p: Piece<'_>,
    content: &str,
    s: f32,
    origin: [f32; 2],
    row_range: Option<Range<usize>>,
    has_prior_output: bool,
) -> (Vec<Line>, bool) {
    let mut out = Vec::new();
    if !p.shaped {
        let Some(ascii) = pl.waiting_ascii() else {
            return (out, false);
        };
        let mut ok = true;
        let handled = pl.for_each_waiting_a11y_line_with_advances(
            &p,
            |ls, le, pos, sw, col, tc, ms, ts, advs| {
                let prior = has_prior_output || !out.is_empty();
                ok = push_waiting_ascii_line(
                    content.get(ls..le).unwrap_or_default(),
                    (ls, le),
                    pos,
                    ascii,
                    Some((col, tc, ms, ts)),
                    sw,
                    advs,
                    prior,
                    content,
                    s,
                    origin,
                    &mut out,
                );
                ok
            },
        );
        if !handled {
            let mut y_acc = pl.waiting_piece_base_y(&p);
            let mut at = p.start;
            for (row_idx, raw) in content
                .get(p.start..p.end)
                .unwrap_or_default()
                .split('\n')
                .enumerate()
            {
                if let Some(ref rr) = row_range
                    && row_idx >= rr.end
                {
                    break;
                }
                let include = row_range.as_ref().is_none_or(|rr| row_idx >= rr.start);
                let words = if at + raw.len() < p.end {
                    raw.strip_suffix('\r').unwrap_or(raw)
                } else {
                    raw
                };
                let (ls, le) = (at, at + words.len());
                at += raw.len() + 1;
                let py = y_acc.round() as f32;
                y_acc += f64::from(ascii.height);
                if include {
                    let shaped = (p.flow != crate::el::Flow::Rtl && words.is_ascii())
                        .then(|| ascii.waiting_ltr_advances(words))
                        .flatten();
                    let x = pl.waiting_line_x_offset_with(&p, words, shaped.as_ref().map(|v| v.1));
                    let prior = has_prior_output || row_idx > 0 || !out.is_empty();
                    if !push_waiting_ascii_line(
                        words,
                        (ls, le),
                        [x, py],
                        ascii,
                        None,
                        false,
                        shaped.as_ref().map(|v| &*v.0),
                        prior,
                        content,
                        s,
                        origin,
                        &mut out,
                    ) {
                        ok = false;
                        break;
                    }
                }
            }
        }
        (out, ok)
    } else {
        let mut raw_clusters: Vec<RawCluster> = Vec::new();
        let blank_dx = TextFlow::Paragraphs(pl).blank_line_layout_x(&p) / s;
        push_piece_runs(p, content, &[], s, origin, blank_dx, &mut raw_clusters, &mut out);
        (out, true)
    }
}