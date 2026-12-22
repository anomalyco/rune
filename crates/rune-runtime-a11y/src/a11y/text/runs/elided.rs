//! Full-content accessibility [`Line`] construction for visually elided static text.
//!
//! When a static text node is truncated (`truncate`) or line-clamped (`max_lines`), its shaped
//! `TextLayout` spans only the elided string (`full[..head] + ellipsis + full[tail..]`). Building
//! runs directly from the unelided content over the node's drawn box preserves full `Role::TextRun`
//! entries for Windows UIA `DocumentRange` / NVDA Browse Mode without risking mismatched glyph or
//! cluster offsets against the elided layout.

#![forbid(unsafe_code)]

use std::borrow::Cow;

use crate::a11y::tree::LINK_BASE;
use crate::el::TextSpec;
use crate::runtime::semantic::SemanticView;

use super::{
    Line, chunk_lines_with_pills, finite_or_zero, first_segment_is_word, non_neg_finite,
};
use crate::a11y::text::{RUN_MAX_BYTES, lang, uncopied};

fn push_spoken_raw(
    seg: &str,
    mut off: usize,
    spoken: &mut String,
    raw_offsets: &mut Vec<usize>,
    lengths: &mut Vec<u8>,
) {
    spoken.push_str(seg);
    for ch in seg.chars() {
        let len = ch.len_utf8();
        raw_offsets.push(off);
        lengths.push(len as u8);
        off += len;
    }
}

fn collect_labelled_pills<'a>(spec: &'a TextSpec, content: &str) -> Vec<(usize, usize, &'a str)> {
    if spec.cold.pills.is_empty() {
        return Vec::new();
    }
    let mut raw: Vec<(usize, usize, &str)> = spec
        .labelled_images()
        .filter_map(|(a, b, lbl)| {
            let a = (a as usize).min(content.len());
            let b = (b as usize).min(content.len());
            (a < b && content.is_char_boundary(a) && content.is_char_boundary(b))
                .then_some((a, b, lbl))
        })
        .collect();
    if raw.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut raw, |a, b| (a.0, a.1) < (b.0, b.1));
        let mut prev_end = 0usize;
        raw.retain(|&(a, b, _)| {
            let keep = a >= prev_end;
            if keep {
                prev_end = b;
            }
            keep
        });
    }
    raw
}

fn build_elided_line(
    content: &str,
    line_start: usize,
    raw_line: &str,
    pills: &[(usize, usize, &str)],
    rect: [f32; 4],
    rtl: bool,
    has_prior: bool,
) -> Line {
    let br = if raw_line.ends_with("\r\n") {
        2
    } else if raw_line.ends_with('\n') {
        1
    } else {
        0
    };
    let words_len = raw_line.len() - br;
    let words_end = line_start + words_len;
    let line_end = line_start + raw_line.len();
    let words = &raw_line[..words_len];
    let w = rect[2];

    let line_pills = if pills.is_empty() {
        &[][..]
    } else {
        let lo = pills.partition_point(|&(_, pb, _)| pb <= line_start);
        let hi = lo + pills[lo..].partition_point(|&(pa, _, _)| pa < words_end);
        &pills[lo..hi]
    };

    let (mut lengths, mut word_starts, mut text, mut raw_offsets) = if line_pills.is_empty() {
        let ascii = words.is_ascii();
        let n = if ascii { words.len() } else { words.chars().count() };
        let mut lengths = Vec::with_capacity(n + usize::from(br > 0));
        if ascii {
            lengths.resize(n, 1u8);
        } else {
            lengths.extend(words.chars().map(|ch| ch.len_utf8() as u8));
        }
        let ws = if ascii {
            rune_text::segmenter::non_complex_word_starts(words, n)
        } else {
            rune_text::segmenter::word_starts_for_lengths(words, &lengths)
        };
        (lengths, ws, None, None)
    } else {
        let mut spoken = String::with_capacity(words.len());
        let mut lengths = Vec::with_capacity(words.len() + usize::from(br > 0));
        let mut raw_offsets = Vec::with_capacity(words.len() + 1 + usize::from(br > 0));
        let mut label_starts = Vec::new();
        let mut cur = line_start;
        for &(pa, pb, lbl) in line_pills {
            let a = pa.max(cur).min(words_end);
            let b = pb.min(words_end);
            if a > cur {
                push_spoken_raw(&content[cur..a], cur, &mut spoken, &mut raw_offsets, &mut lengths);
            }
            if b > a {
                if pa >= line_start {
                    let start = lengths.len();
                    if start > 0 && start < 256 && first_segment_is_word(lbl) {
                        label_starts.push(start as u8);
                    }
                    spoken.push_str(lbl);
                    for ch in lbl.chars() {
                        raw_offsets.push(a);
                        lengths.push(ch.len_utf8() as u8);
                    }
                }
                cur = b;
            }
        }
        if cur < words_end {
            push_spoken_raw(&content[cur..words_end], cur, &mut spoken, &mut raw_offsets, &mut lengths);
        }
        let mut ws = rune_text::segmenter::word_starts_for_lengths(&spoken, &lengths);
        if !label_starts.is_empty() {
            ws.extend(label_starts);
            ws.sort_unstable();
            ws.dedup();
        }
        (lengths, ws, Some(spoken), Some(raw_offsets))
    };

    let vis_count = lengths.len();
    let vis_text = text.as_deref().unwrap_or(words);
    if has_prior && first_segment_is_word(vis_text) && word_starts.first() != Some(&0) {
        word_starts.insert(0, 0);
    }
    word_starts.retain(|&ws| usize::from(ws) < vis_count);

    let cap = vis_count + usize::from(br > 0);
    let (mut positions, mut widths) = (Vec::with_capacity(cap), Vec::with_capacity(cap));
    let cw = if vis_count > 0 { w / vis_count as f32 } else { 0.0 };
    for ci in 0..vis_count {
        let p = (ci as f32 * cw).min(w);
        let rem = (w - p).max(0.0);
        positions.push(p);
        widths.push(if ci + 1 == vis_count { rem } else { cw.min(rem) });
    }
    if br > 0 {
        if let Some(ref mut s) = text {
            s.push_str(&raw_line[words_len..]);
        }
        if let Some(ref mut map) = raw_offsets {
            map.push(words_end);
        }
        lengths.push(br as u8);
        positions.push(w);
        widths.push(0.0);
    }
    if let Some(ref mut map) = raw_offsets {
        map.push(line_end);
    }

    Line {
        range: line_start..line_end,
        text,
        raw_offsets,
        rect,
        lengths,
        positions,
        widths,
        word_starts,
        rtl,
        continues_line: false,
        spelling_error: false,
        lang: None,
    }
}

/// Builds accessibility [`Line`] runs covering the full unelided text of a visually truncated or
/// line-clamped non-input, non-secure static text node.
#[cold]
pub(in crate::a11y::text) fn elided_static_lines<'a>(
    view: SemanticView<'a>,
    i: usize,
    spec: &'a TextSpec,
    local: bool,
) -> Option<(Cow<'a, str>, Vec<Line>)> {
    let n = view.node(i);
    if n.input.is_some()
        || spec.positioned().is_some()
        || n.is_secure()
        || view.node_is_secure(i)
    {
        return None;
    }
    let content = spec.content_str();
    if content.is_empty() || content.len() > RUN_MAX_BYTES {
        return None;
    }
    let max_runs = LINK_BASE as usize - 2;
    let line_count = content.split_inclusive('\n').count();
    if line_count == 0 || line_count > max_runs {
        return None;
    }
    let pills = collect_labelled_pills(spec, content);
    let r = view.drawn_at(i);
    let (ox, oy) = if local {
        (0.0, 0.0)
    } else {
        (finite_or_zero(r[0]), finite_or_zero(r[1]))
    };
    let (w, h) = (non_neg_finite(r[2]), non_neg_finite(r[3]));
    let lh = h / line_count as f32;
    let rtl = n.flow() == crate::el::Flow::Rtl;
    let mut lines = Vec::with_capacity(line_count);
    let mut offset = 0usize;
    for (li, raw_line) in content.split_inclusive('\n').enumerate() {
        let ly = (li as f32 * lh).min(h);
        let rem_h = (h - ly).max(0.0);
        let l_h = if li + 1 == line_count { rem_h } else { lh.min(rem_h) };
        lines.push(build_elided_line(
            content,
            offset,
            raw_line,
            &pills,
            [ox, oy + ly, w, l_h],
            rtl,
            li > 0,
        ));
        offset += raw_line.len();
    }
    if !spec.cold.uncopied.is_empty() || !spec.cold.a11y_replacements.is_empty() {
        uncopied::strip_lines(content, spec, &mut lines);
    }
    if lang::has_span_lang(&spec.cold.span_styles) {
        lines = lang::split_lines_for_lang(Some(content), lines, &spec.cold.span_styles, max_runs, true);
    }
    if local && !spec.redacted && !spec.cold.blocks.iter().any(|b| b.is_heading()) {
        let wrappable = lang::flatten_wrappable_links(spec);
        if !wrappable.is_empty() {
            lines = lang::split_lines_for_link_ranges(Some(content), lines, &wrappable, max_runs, true);
        }
    }
    lines = chunk_lines_with_pills(content, lines, &spec.cold.pills);
    (lines.len() <= max_runs).then_some((Cow::Borrowed(content), lines))
}
