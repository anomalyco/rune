use crate::be::{slice_at, tail_at, u16_at};
use crate::ot::gdef::Gdef;
use crate::ot::layout::{GlyphInfo, LookupHeader, class_def, coverage_index, next_glyph, prev_glyph};

/// Per-glyph filter applied to the matched input sequence of contextual lookups.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ContextFilter {
    pub mask: u32,
    pub syllable: u8,
}

impl ContextFilter {
    pub const NONE: Self = Self { mask: 0, syllable: 0 };

    #[inline]
    pub const fn matches(self, g: GlyphInfo) -> bool {
        (self.mask == 0 || (g.mask & self.mask) != 0)
            && (self.syllable == 0 || g.syllable == self.syllable)
    }
}

/// Matched contextual or chaining-contextual rule payload.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContextMatch<'a> {
    /// Raw packed `SequenceLookupRecord` array (`(u16 sequenceIndex, u16 lookupListIndex)`).
    pub records: &'a [u8],
    pub count: usize,
    /// Exclusive upper index of the matched input span (`last_input_index + 1`).
    pub match_end: usize,
}

/// Matches a `SequenceContext` subtable (GSUB Type 5 / GPOS Type 7, formats 1–3) at `pos`.
pub(crate) fn match_context<'a>(
    sub: &'a [u8],
    glyphs: &[GlyphInfo],
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<ContextMatch<'a>> {
    if !filter.matches(glyphs[pos]) {
        return None;
    }
    let format = u16_at(sub, 0)?;
    match format {
        1 => {
            let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
            let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
            let set_count = u16_at(sub, 4)? as usize;
            if cov_idx >= set_count {
                return None;
            }
            let set_off = u16_at(sub, 6 + cov_idx * 2)? as usize;
            if set_off == 0 {
                return None;
            }
            let set = tail_at(sub, set_off)?;
            match_seq_rule_set(set, None, glyphs, pos, limit, filter, gdef, header)
        }
        2 => {
            let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
            coverage_index(cov, glyphs[pos].gid)?;
            let cd = tail_at(sub, u16_at(sub, 4)? as usize)?;
            let cls = class_def(cd, glyphs[pos].gid) as usize;
            let set_count = u16_at(sub, 6)? as usize;
            if cls >= set_count {
                return None;
            }
            let set_off = u16_at(sub, 8 + cls * 2)? as usize;
            if set_off == 0 {
                return None;
            }
            let set = tail_at(sub, set_off)?;
            match_seq_rule_set(set, Some(cd), glyphs, pos, limit, filter, gdef, header)
        }
        3 => {
            let glyph_count = u16_at(sub, 2)? as usize;
            let rec_count = u16_at(sub, 4)? as usize;
            if glyph_count == 0 {
                return None;
            }
            let cov_offs = slice_at(sub, 6, glyph_count.checked_mul(2)?)?;
            let last = match_cov_forward(sub, cov_offs, glyph_count, true, glyphs, pos, limit, filter, gdef, header)?;
            let recs_off = 6 + glyph_count * 2;
            let records = slice_at(sub, recs_off, rec_count.checked_mul(4)?)?;
            Some(ContextMatch {
                records,
                count: rec_count,
                match_end: last + 1,
            })
        }
        _ => None,
    }
}

/// Matches a `ChainedSequenceContext` subtable (GSUB Type 6 / GPOS Type 8, formats 1–3) at `pos`.
pub(crate) fn match_chain_context<'a>(
    sub: &'a [u8],
    glyphs: &[GlyphInfo],
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<ContextMatch<'a>> {
    if !filter.matches(glyphs[pos]) {
        return None;
    }
    let format = u16_at(sub, 0)?;
    match format {
        1 => {
            let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
            let cov_idx = coverage_index(cov, glyphs[pos].gid)?;
            let set_count = u16_at(sub, 4)? as usize;
            if cov_idx >= set_count {
                return None;
            }
            let set_off = u16_at(sub, 6 + cov_idx * 2)? as usize;
            if set_off == 0 {
                return None;
            }
            let set = tail_at(sub, set_off)?;
            match_chain_rule_set(set, None, glyphs, pos, limit, filter, gdef, header)
        }
        2 => {
            let cov = tail_at(sub, u16_at(sub, 2)? as usize)?;
            coverage_index(cov, glyphs[pos].gid)?;
            let back_cd = tail_at(sub, u16_at(sub, 4)? as usize)?;
            let in_cd = tail_at(sub, u16_at(sub, 6)? as usize)?;
            let look_cd = tail_at(sub, u16_at(sub, 8)? as usize)?;
            let cls = class_def(in_cd, glyphs[pos].gid) as usize;
            let set_count = u16_at(sub, 10)? as usize;
            if cls >= set_count {
                return None;
            }
            let set_off = u16_at(sub, 12 + cls * 2)? as usize;
            if set_off == 0 {
                return None;
            }
            let set = tail_at(sub, set_off)?;
            match_chain_rule_set(
                set,
                Some((back_cd, in_cd, look_cd)),
                glyphs,
                pos,
                limit,
                filter,
                gdef,
                header,
            )
        }
        3 => {
            let back_count = u16_at(sub, 2)? as usize;
            let back_offs = slice_at(sub, 4, back_count.checked_mul(2)?)?;
            let in_pos = 4 + back_count * 2;
            let in_count = u16_at(sub, in_pos)? as usize;
            if in_count == 0 {
                return None;
            }
            let in_offs = slice_at(sub, in_pos + 2, in_count.checked_mul(2)?)?;
            let look_pos = in_pos + 2 + in_count * 2;
            let look_count = u16_at(sub, look_pos)? as usize;
            let look_offs = slice_at(sub, look_pos + 2, look_count.checked_mul(2)?)?;
            let rec_pos = look_pos + 2 + look_count * 2;
            let rec_count = u16_at(sub, rec_pos)? as usize;
            let records = slice_at(sub, rec_pos + 2, rec_count.checked_mul(4)?)?;

            let last = match_cov_forward(sub, in_offs, in_count, true, glyphs, pos, limit, filter, gdef, header)?;
            if !match_cov_backward(sub, back_offs, back_count, glyphs, pos, gdef, header) {
                return None;
            }
            match_cov_forward(sub, look_offs, look_count, false, glyphs, last, glyphs.len(), ContextFilter::NONE, gdef, header)?;
            Some(ContextMatch {
                records,
                count: rec_count,
                match_end: last + 1,
            })
        }
        _ => None,
    }
}

fn match_seq_rule_set<'a>(
    set: &'a [u8],
    cd: Option<&[u8]>,
    glyphs: &[GlyphInfo],
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<ContextMatch<'a>> {
    let rule_count = u16_at(set, 0)? as usize;
    for i in 0..rule_count {
        let rule_off = u16_at(set, 2 + i * 2)? as usize;
        let Some(rule) = tail_at(set, rule_off) else {
            continue;
        };
        let Some(glyph_count) = u16_at(rule, 0).map(|c| c as usize) else {
            continue;
        };
        if glyph_count == 0 {
            continue;
        }
        let Some(rec_count) = u16_at(rule, 2).map(|c| c as usize) else {
            continue;
        };
        let tail_count = glyph_count - 1;
        let Some(seq) = tail_count.checked_mul(2).and_then(|n| slice_at(rule, 4, n)) else {
            continue;
        };
        let Some(last) = match_vals_forward(seq, tail_count, cd, glyphs, pos, limit, filter, gdef, header) else {
            continue;
        };
        let Some(records) = rec_count
            .checked_mul(4)
            .and_then(|n| slice_at(rule, 4 + tail_count * 2, n))
        else {
            continue;
        };
        return Some(ContextMatch {
            records,
            count: rec_count,
            match_end: last + 1,
        });
    }
    None
}

fn match_chain_rule_set<'a>(
    set: &'a [u8],
    cds: Option<(&[u8], &[u8], &[u8])>,
    glyphs: &[GlyphInfo],
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<ContextMatch<'a>> {
    let (back_cd, in_cd, look_cd) = match cds {
        Some((b, i, l)) => (Some(b), Some(i), Some(l)),
        None => (None, None, None),
    };
    let rule_count = u16_at(set, 0)? as usize;
    for i in 0..rule_count {
        let rule_off = u16_at(set, 2 + i * 2)? as usize;
        let Some(rule) = tail_at(set, rule_off) else {
            continue;
        };
        let Some(back_count) = u16_at(rule, 0).map(|c| c as usize) else {
            continue;
        };
        let Some(back_seq) = back_count.checked_mul(2).and_then(|n| slice_at(rule, 2, n)) else {
            continue;
        };
        let in_pos = 2 + back_count * 2;
        let Some(in_count) = u16_at(rule, in_pos).map(|c| c as usize) else {
            continue;
        };
        if in_count == 0 {
            continue;
        }
        let in_tail = in_count - 1;
        let Some(in_seq) = in_tail.checked_mul(2).and_then(|n| slice_at(rule, in_pos + 2, n)) else {
            continue;
        };
        let look_pos = in_pos + 2 + in_tail * 2;
        let Some(look_count) = u16_at(rule, look_pos).map(|c| c as usize) else {
            continue;
        };
        let Some(look_seq) = look_count
            .checked_mul(2)
            .and_then(|n| slice_at(rule, look_pos + 2, n))
        else {
            continue;
        };
        let rec_pos = look_pos + 2 + look_count * 2;
        let Some(rec_count) = u16_at(rule, rec_pos).map(|c| c as usize) else {
            continue;
        };
        let Some(records) = rec_count.checked_mul(4).and_then(|n| slice_at(rule, rec_pos + 2, n)) else {
            continue;
        };
        let Some(last) = match_vals_forward(in_seq, in_tail, in_cd, glyphs, pos, limit, filter, gdef, header) else {
            continue;
        };
        if !match_vals_backward(back_seq, back_count, back_cd, glyphs, pos, gdef, header) {
            continue;
        }
        if match_vals_forward(look_seq, look_count, look_cd, glyphs, last, glyphs.len(), ContextFilter::NONE, gdef, header).is_none() {
            continue;
        }
        return Some(ContextMatch {
            records,
            count: rec_count,
            match_end: last + 1,
        });
    }
    None
}

#[inline]
fn val_matches(gid: crate::be::GlyphId, expected: u16, cd: Option<&[u8]>) -> bool {
    match cd {
        Some(table) => class_def(table, gid) == expected,
        None => gid.0 == expected,
    }
}

fn match_vals_forward(
    seq: &[u8],
    count: usize,
    cd: Option<&[u8]>,
    glyphs: &[GlyphInfo],
    mut cur: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<usize> {
    for i in 0..count {
        cur = next_glyph(glyphs, cur, limit, gdef, header)?;
        let expected = u16_at(seq, i * 2)?;
        if !filter.matches(glyphs[cur]) || !val_matches(glyphs[cur].gid, expected, cd) {
            return None;
        }
    }
    Some(cur)
}

fn match_vals_backward(
    seq: &[u8],
    count: usize,
    cd: Option<&[u8]>,
    glyphs: &[GlyphInfo],
    mut cur: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> bool {
    for i in 0..count {
        let Some(prev) = prev_glyph(glyphs, cur, gdef, header) else {
            return false;
        };
        let Some(expected) = u16_at(seq, i * 2) else {
            return false;
        };
        if !val_matches(glyphs[prev].gid, expected, cd) {
            return false;
        }
        cur = prev;
    }
    true
}

pub(crate) fn match_cov_forward(
    parent: &[u8],
    cov_offs: &[u8],
    count: usize,
    include_first: bool,
    glyphs: &[GlyphInfo],
    start: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<usize> {
    let mut cur = start;
    for i in 0..count {
        if i > 0 || !include_first {
            cur = next_glyph(glyphs, cur, limit, gdef, header)?;
        }
        if !filter.matches(glyphs[cur]) {
            return None;
        }
        let off = u16_at(cov_offs, i * 2)? as usize;
        let cov = tail_at(parent, off)?;
        coverage_index(cov, glyphs[cur].gid)?;
    }
    Some(cur)
}

pub(crate) fn match_cov_backward(
    parent: &[u8],
    cov_offs: &[u8],
    count: usize,
    glyphs: &[GlyphInfo],
    mut cur: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> bool {
    for i in 0..count {
        let Some(prev) = prev_glyph(glyphs, cur, gdef, header) else {
            return false;
        };
        let Some(off) = u16_at(cov_offs, i * 2).map(|o| o as usize) else {
            return false;
        };
        let Some(cov) = tail_at(parent, off) else {
            return false;
        };
        if coverage_index(cov, glyphs[prev].gid).is_none() {
            return false;
        }
        cur = prev;
    }
    true
}

/// Returns the index of the `seq_index`-th non-ignored glyph starting at `start` (`< limit`).
pub(crate) fn nth_non_ignored(
    glyphs: &[GlyphInfo],
    start: usize,
    limit: usize,
    seq_index: usize,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<usize> {
    let mut cur = start;
    if cur >= limit || cur >= glyphs.len() {
        return None;
    }
    for _ in 0..seq_index {
        cur = next_glyph(glyphs, cur, limit, gdef, header)?;
    }
    Some(cur)
}