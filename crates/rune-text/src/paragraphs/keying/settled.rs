//! Settled (`prev.lazy.is_none()`) per-paragraph prefix/suffix byte-range matching.

#![forbid(unsafe_code)]

use super::super::*;
use super::{flow_of, plain_paragraph_key};

/// Forward-matches prefix paragraphs and backward-matches suffix paragraphs of a settled
/// (`prev.lazy.is_none()`) plain-block layout against `content` using each paragraph's stored
/// byte span, exact `\n` vs `\r\n` separator parity, resolved `Flow`, and 64-bit paragraph key.
/// Returns `None` when neither end matches (for example a wholesale paste) so lazy deferral still
/// runs.
#[allow(clippy::too_many_arguments)]
pub(super) fn settled_paragraph_bounds(
    prev: &ParagraphLayout,
    old_len: usize,
    content: &str,
    layout_spans: &[Span],
    layout_disjoint: bool,
    style_key: u64,
    forced: Option<Flow>,
    start_flow: Flow,
) -> Option<(usize, usize)> {
    let ps = &prev.paragraphs;
    let new_bytes = content.as_bytes();
    let new_len = new_bytes.len();
    let mut raw_prefix = 0usize;
    let mut head_matched = 0usize;
    let mut prev_flow = start_flow;
    let mut fwd_cur = prev.shift_cursor_at(0);

    for (i, p) in ps.iter().enumerate() {
        if !p.is_shaped() || p.is_run() {
            break;
        }
        let (a, b) = p.byte_range_shifted(fwd_cur.delta_at(i));
        if b < a || b > new_len || !content.is_char_boundary(a) || !content.is_char_boundary(b) {
            break;
        }
        let next_prefix = if let Some(next_a) = prev.paragraph_start_byte(i + 1) {
            let Some(sep) = next_a.checked_sub(b) else {
                break;
            };
            let sep_ok = match sep {
                1 => new_bytes.get(b) == Some(&b'\n') && !(b > a && new_bytes[b - 1] == b'\r'),
                2 => new_bytes.get(b) == Some(&b'\r') && new_bytes.get(b + 1) == Some(&b'\n'),
                _ => false,
            };
            if !sep_ok {
                break;
            }
            next_a
        } else {
            if b != old_len || b != new_len {
                break;
            }
            new_len
        };
        let words = &content[a..b];
        if words.as_bytes().contains(&b'\n') {
            break;
        }
        let flow = forced.or_else(|| flow_of(words, &[])).unwrap_or(prev_flow);
        if flow != p.flow()
            || plain_paragraph_key(words, a, b, style_key, flow, layout_spans, layout_disjoint) != p.key
        {
            break;
        }
        prev_flow = flow;
        raw_prefix = next_prefix;
        head_matched = i + 1;
    }

    let mut raw_suffix = 0usize;
    for i in (head_matched.max(1)..ps.len()).rev() {
        let p = prev.paragraph(i).expect("i < len");
        if !p.is_shaped() || p.is_run() {
            break;
        }
        let (old_a, old_b) = (p.start_byte(), p.end_byte());
        if old_b < old_a || old_b > old_len {
            break;
        }
        if i + 1 == ps.len() && old_b != old_len {
            break;
        }
        let prev_end = prev.paragraph(i - 1).expect("i > 0").end_byte();
        let Some(sep_before) = old_a.checked_sub(prev_end) else {
            break;
        };
        let Some(new_a) = new_len.checked_sub(old_len - old_a) else {
            break;
        };
        let new_b = new_a + (old_b - old_a);
        if new_b > new_len
            || new_a < sep_before
            || new_a - sep_before < raw_prefix
            || !content.is_char_boundary(new_a)
            || !content.is_char_boundary(new_b)
        {
            break;
        }
        let sep_ok = match sep_before {
            1 => new_bytes[new_a - 1] == b'\n' && !(new_a >= 2 && new_bytes[new_a - 2] == b'\r'),
            2 => new_bytes[new_a - 2] == b'\r' && new_bytes[new_a - 1] == b'\n',
            _ => false,
        };
        if !sep_ok {
            break;
        }
        let words = &content[new_a..new_b];
        if words.as_bytes().contains(&b'\n') {
            break;
        }
        let flow = forced.or_else(|| flow_of(words, &[])).unwrap_or(ps[i - 1].flow());
        if flow != p.flow()
            || plain_paragraph_key(words, new_a, new_b, style_key, flow, layout_spans, layout_disjoint) != p.key
        {
            break;
        }
        raw_suffix = old_len - prev_end;
    }

    (raw_prefix > 0 || raw_suffix > 0).then_some((raw_prefix, raw_suffix))
}
