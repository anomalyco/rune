//! Display-projection helpers behind `Source::new` and `Source::project`: per-character casing
//! lengths, cased gaps between transforms, and the merge of concealed / replaced byte spans.

use super::TextCase;

pub(super) struct ProjectionOut {
    pub(super) shown: String,
    pub(super) bounds: Vec<(u32, u32)>,
    pub(super) at: u32,
}

#[inline]
pub(super) fn char_cased_len(c: char, case: TextCase) -> usize {
    if c.is_ascii() {
        return 1;
    }
    match case {
        TextCase::Uppercase => c.to_uppercase().map(char::len_utf8).sum(),
        TextCase::Lowercase => c.to_lowercase().map(char::len_utf8).sum(),
    }
}

fn push_cased_run(text: &str, a: usize, b: usize, case: Option<TextCase>, out: &mut ProjectionOut) {
    let slice = &text[a..b];
    if slice.is_ascii() {
        let start = out.shown.len();
        out.shown.push_str(slice);
        if let Some(case) = case {
            match case {
                TextCase::Uppercase => out.shown[start..].make_ascii_uppercase(),
                TextCase::Lowercase => out.shown[start..].make_ascii_lowercase(),
            }
        }
        let base_src = a as u32;
        let base_shown = out.at;
        out.bounds.extend((0..slice.len() as u32).map(|i| (base_src + i, base_shown + i)));
        out.at += slice.len() as u32;
        return;
    }
    match case {
        None => {
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                out.at += c.len_utf8() as u32;
            }
            out.shown.push_str(slice);
        }
        Some(TextCase::Uppercase) => {
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                if c.is_ascii() {
                    out.shown.push(c.to_ascii_uppercase());
                    out.at += 1;
                } else {
                    let before = out.shown.len();
                    for uc in c.to_uppercase() {
                        out.shown.push(uc);
                    }
                    out.at += (out.shown.len() - before) as u32;
                }
            }
        }
        Some(TextCase::Lowercase) => {
            let cased = slice.to_lowercase();
            let start_at = out.at;
            for (rel, c) in slice.char_indices() {
                out.bounds.push(((a + rel) as u32, out.at));
                // Per-character lengths add up to the whole slice's: the one contextual mapping,
                // final sigma, swaps σ for ς, both two bytes.
                out.at += char_cased_len(c, TextCase::Lowercase) as u32;
            }
            debug_assert_eq!((out.at - start_at) as usize, cased.len());
            out.shown.push_str(&cased);
        }
    }
}

pub(super) fn push_cased_gap(
    text: &str,
    gap_start: usize,
    gap_end: usize,
    default_case: Option<TextCase>,
    case_ranges: &[(usize, usize, TextCase)],
    out: &mut ProjectionOut,
) {
    if case_ranges.is_empty() {
        push_cased_run(text, gap_start, gap_end, default_case, out);
        return;
    }
    let has_interior_cut = case_ranges
        .iter()
        .any(|&(s, e, _)| (s > gap_start && s < gap_end) || (e > gap_start && e < gap_end));
    if !has_interior_cut {
        let eff = case_ranges
            .iter()
            .rev()
            .find(|&&(s, e, _)| s <= gap_start && gap_end <= e)
            .map(|&(_, _, c)| c)
            .or(default_case);
        push_cased_run(text, gap_start, gap_end, eff, out);
        return;
    }
    let mut cuts = vec![gap_start, gap_end];
    for &(s, e, _) in case_ranges {
        if s > gap_start && s < gap_end {
            cuts.push(s);
        }
        if e > gap_start && e < gap_end {
            cuts.push(e);
        }
    }
    rune_core::sort::sort_usize(&mut cuts);
    cuts.dedup();
    let mut run: Option<(usize, usize, Option<TextCase>)> = None;
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        let eff = case_ranges
            .iter()
            .rev()
            .find(|&&(s, e, _)| s <= a && b <= e)
            .map(|&(_, _, c)| c)
            .or(default_case);
        if let Some((_, ref mut re, rc)) = run
            && rc == eff
        {
            *re = b;
        } else {
            if let Some((ra, rb, rc)) = run {
                push_cased_run(text, ra, rb, rc, out);
            }
            run = Some((a, b, eff));
        }
    }
    if let Some((ra, rb, rc)) = run {
        push_cased_run(text, ra, rb, rc, out);
    }
}

fn push_merged_active<'a>(
    out: &mut Vec<(usize, usize, &'a str)>,
    a: usize,
    b: usize,
    rep: &'a str,
) {
    if rep.is_empty()
        && let Some(prev) = out.last_mut()
        && prev.2.is_empty()
        && a <= prev.1
    {
        prev.1 = prev.1.max(b);
    } else {
        out.push((a, b, rep));
    }
}

/// Merge `concealed` and `replacements` into sorted, disjoint `(start, end, display_str)` spans
/// clamped to UTF-8 char boundaries of `text`. Concealed ranges take precedence over overlapping
/// replacements, adjacent zero-width spans merge, and touching non-empty replacements stay
/// distinct atomic units (matching `TextEdit::active_transforms`).
pub(super) fn merge_active_transforms<'a>(
    text: &str,
    concealed: &[(u32, u32)],
    replacements: &'a [(u32, u32, String)],
) -> Vec<(usize, usize, &'a str)> {
    if concealed.is_empty() && replacements.is_empty() {
        return Vec::new();
    }
    let len = text.len();
    let mut canon_c: Vec<(usize, usize)> = concealed
        .iter()
        .filter_map(|&(s, e)| {
            let s = text.floor_char_boundary((s as usize).min(len));
            let e = text.floor_char_boundary((e as usize).min(len));
            (s < e).then_some((s, e))
        })
        .collect();
    if canon_c.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut canon_c, |a, b| a < b);
        let mut merged: Vec<(usize, usize)> = Vec::with_capacity(canon_c.len());
        for (s, e) in canon_c {
            if let Some(last) = merged.last_mut()
                && s <= last.1
            {
                last.1 = last.1.max(e);
            } else {
                merged.push((s, e));
            }
        }
        canon_c = merged;
    }

    // (start, end, index into `replacements`): the unique index breaks equal-range ties in input
    // order, so the first-wins dedup below stays exact under an unstable sort with no scratch.
    let mut canon_r: Vec<(usize, usize, usize)> = replacements
        .iter()
        .enumerate()
        .filter_map(|(i, (s, e, _))| {
            let s = text.floor_char_boundary((*s as usize).min(len));
            let e = text.floor_char_boundary((*e as usize).min(len));
            (s < e).then_some((s, e, i))
        })
        .collect();
    if canon_r.len() > 1 {
        rune_core::sort::small_sort_unstable_by(&mut canon_r, |a, b| a < b);
        let mut prev_end = 0usize;
        let mut first = true;
        canon_r.retain(|&(s, e, _)| {
            if !first && s < prev_end {
                false
            } else {
                first = false;
                prev_end = e;
                true
            }
        });
    }

    let mut out: Vec<(usize, usize, &'a str)> = Vec::with_capacity(canon_c.len() + canon_r.len());
    let (mut ci, mut ri) = (0usize, 0usize);
    while ci < canon_c.len() && ri < canon_r.len() {
        let (cs, ce) = canon_c[ci];
        let (rs, re, rep) = canon_r[ri];
        if ce <= rs {
            push_merged_active(&mut out, cs, ce, "");
            ci += 1;
        } else if re <= cs {
            push_merged_active(&mut out, rs, re, &replacements[rep].2);
            ri += 1;
        } else {
            // `r` overlaps `c`; concealed takes precedence.
            ri += 1;
        }
    }
    for &(cs, ce) in &canon_c[ci..] {
        push_merged_active(&mut out, cs, ce, "");
    }
    for &(rs, re, rep) in &canon_r[ri..] {
        push_merged_active(&mut out, rs, re, &replacements[rep].2);
    }
    out
}
