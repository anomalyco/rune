use crate::be::{GlyphId, slice_at, tail_at, u16_at};
use crate::ot::buffer::{ContextChars, LazyContext};
use crate::ot::gdef::Gdef;
use crate::ot::layout::{GlyphInfo, LookupHeader, class_def, coverage_index, next_glyph};

/// Maximum number of matched input glyphs tracked for a single contextual rule (matches HarfBuzz).
pub(crate) const MAX_CONTEXT_LENGTH: usize = 64;

/// Read-only handle to lazily decoded glyphs/chars immediately before and after the active run.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct OuterContext<'a>(Option<&'a LazyContext<'a>>);

impl OuterContext<'_> {
    pub const EMPTY: Self = Self(None);
}

impl<'a> OuterContext<'a> {
    #[inline]
    pub const fn new(ctx: &'a LazyContext<'a>) -> Self {
        Self(Some(ctx))
    }

    #[inline]
    pub fn pre(self) -> &'a [GlyphId] {
        match self.0 {
            Some(ctx) => ctx.pre_gids(),
            None => &[],
        }
    }

    #[inline]
    pub fn post(self) -> &'a [GlyphId] {
        match self.0 {
            Some(ctx) => ctx.post_gids(),
            None => &[],
        }
    }

    #[inline]
    pub fn chars(self) -> ContextChars {
        match self.0 {
            Some(ctx) => ctx.chars(),
            None => ContextChars::EMPTY,
        }
    }
}

/// Per-glyph filter applied to the matched input sequence of contextual lookups.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct ContextFilter {
    pub mask: u32,
    pub feat_mask: u64,
    pub syllable: u8,
}

impl ContextFilter {
    #[inline]
    pub const fn matches(self, g: GlyphInfo) -> bool {
        (self.mask == 0 || (g.mask & self.mask) != 0)
            && (self.feat_mask == 0 || (g.feat_mask & self.feat_mask) != 0)
            && (self.syllable == 0 || g.syllable == self.syllable)
    }
}

/// Matched contextual or chaining-contextual rule payload.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ContextMatch<'a> {
    /// Raw packed `SequenceLookupRecord` array (`(u16 sequenceIndex, u16 lookupListIndex)`).
    pub records: &'a [u8],
    pub count: usize,
    /// Buffer indices of each matched input glyph (`positions[..match_count]`).
    pub positions: [u32; MAX_CONTEXT_LENGTH],
    pub match_count: usize,
    /// Exclusive upper index of the matched input span (`last_input_index + 1`).
    pub match_end: usize,
}

/// Single buffer-length mutation emitted by `GSUB` for replaying onto enclosing contextual matches.
#[derive(Clone, Copy, Debug)]
pub(crate) enum BufEdit {
    /// One glyph removed at `idx` (in buffer coordinates right before removal).
    Remove(u32),
    /// `count` glyphs inserted at `at`, expanding the glyph at `at - 1`.
    Insert { at: u32, count: u32 },
}

/// Adjusts an exclusive `span_end` index for `edit` without touching matched slot positions.
#[inline]
pub(crate) fn adjust_span_end(span_end: &mut usize, edit: BufEdit) {
    match edit {
        BufEdit::Remove(idx) if (idx as usize) < *span_end => *span_end -= 1,
        BufEdit::Insert { at, count } if (at as usize) <= *span_end => {
            *span_end = span_end.saturating_add(count as usize);
        }
        _ => {}
    }
}

impl ContextMatch<'_> {
    /// Replays a single `GSUB` length mutation onto `positions[..match_count]` and `span_end`.
    ///
    /// Returns `false` if expanding a matched slot exceeds [`MAX_CONTEXT_LENGTH`] (or overflows
    /// `u32`); `span_end` is still updated.
    pub(crate) fn apply_edit(&mut self, span_end: &mut usize, edit: BufEdit) -> bool {
        adjust_span_end(span_end, edit);
        match edit {
            BufEdit::Remove(raw_idx) => {
                let mut write = 0usize;
                for read in 0..self.match_count {
                    let p = self.positions[read];
                    if p != raw_idx {
                        self.positions[write] = p - u32::from(p > raw_idx);
                        write += 1;
                    }
                }
                self.match_count = write;
                true
            }
            BufEdit::Insert { at, count } if count > 0 => {
                let n = count as usize;
                if at.checked_add(count).is_none() {
                    return false;
                }
                let parent = at.checked_sub(1).and_then(|p| {
                    self.positions[..self.match_count]
                        .iter()
                        .position(|&s| s == p)
                });
                let shift_from = if let Some(k) = parent {
                    if self.match_count.saturating_add(n) > MAX_CONTEXT_LENGTH {
                        return false;
                    }
                    let ins = k + 1;
                    self.positions.copy_within(ins..self.match_count, ins + n);
                    for j in 0..n {
                        self.positions[ins + j] = at + j as u32;
                    }
                    self.match_count += n;
                    ins + n
                } else {
                    0
                };
                for slot in &mut self.positions[shift_from..self.match_count] {
                    if *slot >= at {
                        let Some(next) = slot.checked_add(count) else {
                            return false;
                        };
                        *slot = next;
                    }
                }
                true
            }
            BufEdit::Insert { .. } => true,
        }
    }
}

#[derive(Clone, Copy)]
struct MatchCtx<'a, 'b> {
    glyphs: &'a [GlyphInfo],
    outer: OuterContext<'a>,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&'a Gdef<'b>>,
    header: &'a LookupHeader<'b>,
}

#[derive(Clone, Copy)]
enum RuleMatcher<'a> {
    Glyph,
    Class(Option<&'a [u8]>),
}

impl RuleMatcher<'_> {
    #[inline]
    fn matches(self, gid: GlyphId, expected: u16) -> bool {
        match self {
            Self::Glyph => gid.0 == expected,
            Self::Class(Some(table)) => class_def(table, gid) == expected,
            Self::Class(None) => expected == 0,
        }
    }

    #[inline]
    fn class_of(self, gid: GlyphId) -> u16 {
        match self {
            Self::Class(Some(table)) => class_def(table, gid),
            Self::Class(None) | Self::Glyph => 0,
        }
    }
}

#[inline]
fn opt_class_def(sub: &[u8], off: u16) -> Option<RuleMatcher<'_>> {
    if off == 0 {
        Some(RuleMatcher::Class(None))
    } else {
        tail_at(sub, off as usize).map(|cd| RuleMatcher::Class(Some(cd)))
    }
}

#[inline]
fn non_null_tail(data: &[u8], off_pos: usize) -> Option<&[u8]> {
    let off = u16_at(data, off_pos)? as usize;
    if off == 0 { None } else { tail_at(data, off) }
}

/// Matches a `SequenceContext` subtable (GSUB Type 5 / GPOS Type 7, formats 1–3) at `pos`,
/// charging rule evaluations against `budget`.
pub(crate) fn match_context_budgeted<'a>(
    sub: &'a [u8],
    glyphs: &[GlyphInfo],
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    budget: &mut usize,
) -> Option<ContextMatch<'a>> {
    if *budget == 0
        || pos >= glyphs.len()
        || pos >= limit
        || pos > u32::MAX as usize
        || !filter.matches(glyphs[pos])
    {
        return None;
    }
    let ctx = MatchCtx {
        glyphs,
        outer: OuterContext::EMPTY,
        limit,
        filter,
        gdef,
        header,
    };
    match u16_at(sub, 0)? {
        1 => {
            let cov_idx = coverage_index(non_null_tail(sub, 2)?, glyphs[pos].gid)?;
            if cov_idx >= u16_at(sub, 4)? as usize {
                return None;
            }
            let set = non_null_tail(sub, 6 + cov_idx * 2)?;
            match_seq_rule_set(set, RuleMatcher::Glyph, ctx, pos, budget)
        }
        2 => {
            coverage_index(non_null_tail(sub, 2)?, glyphs[pos].gid)?;
            let matcher = opt_class_def(sub, u16_at(sub, 4)?)?;
            let cls = matcher.class_of(glyphs[pos].gid) as usize;
            if cls >= u16_at(sub, 6)? as usize {
                return None;
            }
            let set = non_null_tail(sub, 8 + cls * 2)?;
            match_seq_rule_set(set, matcher, ctx, pos, budget)
        }
        3 => {
            *budget -= 1;
            let glyph_count = u16_at(sub, 2)? as usize;
            let rec_count = u16_at(sub, 4)? as usize;
            if glyph_count == 0 || glyph_count > MAX_CONTEXT_LENGTH {
                return None;
            }
            let cov_offs = slice_at(sub, 6, glyph_count.checked_mul(2)?)?;
            coverage_index(cov_at(sub, cov_offs, 0)?, glyphs.get(pos)?.gid)?;
            let records = slice_at(sub, 6 + glyph_count * 2, rec_count.checked_mul(4)?)?;
            let mut positions = [0u32; MAX_CONTEXT_LENGTH];
            positions[0] = pos as u32;
            let last = match_cov_forward_tail(
                sub, cov_offs, glyphs, pos, limit, filter, gdef, header,
                &mut positions[1..glyph_count],
            )?;
            Some(ContextMatch {
                records,
                count: rec_count,
                positions,
                match_count: glyph_count,
                match_end: last + 1,
            })
        }
        _ => None,
    }
}

/// Matches a `ChainedSequenceContext` subtable (GSUB Type 6 / GPOS Type 8, formats 1–3) at `pos`,
/// charging rule evaluations against `budget`.
pub(crate) fn match_chain_context_budgeted<'a>(
    sub: &'a [u8],
    glyphs: &[GlyphInfo],
    outer: OuterContext<'_>,
    pos: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    budget: &mut usize,
) -> Option<ContextMatch<'a>> {
    if *budget == 0
        || pos >= glyphs.len()
        || pos >= limit
        || pos > u32::MAX as usize
        || !filter.matches(glyphs[pos])
    {
        return None;
    }
    let ctx = MatchCtx {
        glyphs,
        outer,
        limit,
        filter,
        gdef,
        header,
    };
    match u16_at(sub, 0)? {
        1 => {
            let cov_idx = coverage_index(non_null_tail(sub, 2)?, glyphs[pos].gid)?;
            if cov_idx >= u16_at(sub, 4)? as usize {
                return None;
            }
            let set = non_null_tail(sub, 6 + cov_idx * 2)?;
            match_chain_rule_set(
                set,
                (RuleMatcher::Glyph, RuleMatcher::Glyph, RuleMatcher::Glyph),
                ctx,
                pos,
                budget,
            )
        }
        2 => {
            coverage_index(non_null_tail(sub, 2)?, glyphs[pos].gid)?;
            let back_m = opt_class_def(sub, u16_at(sub, 4)?)?;
            let in_m = opt_class_def(sub, u16_at(sub, 6)?)?;
            let look_m = opt_class_def(sub, u16_at(sub, 8)?)?;
            let cls = in_m.class_of(glyphs[pos].gid) as usize;
            if cls >= u16_at(sub, 10)? as usize {
                return None;
            }
            let set = non_null_tail(sub, 12 + cls * 2)?;
            match_chain_rule_set(set, (back_m, in_m, look_m), ctx, pos, budget)
        }
        3 => {
            *budget -= 1;
            let back_count = u16_at(sub, 2)? as usize;
            if back_count > MAX_CONTEXT_LENGTH {
                return None;
            }
            let back_offs = slice_at(sub, 4, back_count.checked_mul(2)?)?;
            let in_pos = 4 + back_count * 2;
            let in_count = u16_at(sub, in_pos)? as usize;
            if in_count == 0 || in_count > MAX_CONTEXT_LENGTH {
                return None;
            }
            let in_offs = slice_at(sub, in_pos + 2, in_count.checked_mul(2)?)?;
            coverage_index(cov_at(sub, in_offs, 0)?, glyphs.get(pos)?.gid)?;
            let look_pos = in_pos + 2 + in_count * 2;
            let look_count = u16_at(sub, look_pos)? as usize;
            if look_count > MAX_CONTEXT_LENGTH {
                return None;
            }
            let look_offs = slice_at(sub, look_pos + 2, look_count.checked_mul(2)?)?;
            let rec_pos = look_pos + 2 + look_count * 2;
            let rec_count = u16_at(sub, rec_pos)? as usize;
            let records = slice_at(sub, rec_pos + 2, rec_count.checked_mul(4)?)?;

            let mut positions = [0u32; MAX_CONTEXT_LENGTH];
            positions[0] = pos as u32;
            let last = match_cov_forward_tail(
                sub, in_offs, glyphs, pos, limit, filter, gdef, header, &mut positions[1..in_count],
            )?;
            if !match_cov_backward(
                sub, back_offs, back_count, glyphs, outer, pos, filter.syllable, gdef, header,
            ) {
                return None;
            }
            if !match_cov_lookahead(
                sub, look_offs, look_count, glyphs, outer, last, filter.syllable, gdef, header,
            ) {
                return None;
            }
            Some(ContextMatch {
                records,
                count: rec_count,
                positions,
                match_count: in_count,
                match_end: last + 1,
            })
        }
        _ => None,
    }
}

fn match_seq_rule_set<'a>(
    set: &'a [u8],
    matcher: RuleMatcher<'_>,
    ctx: MatchCtx<'_, '_>,
    pos: usize,
    budget: &mut usize,
) -> Option<ContextMatch<'a>> {
    let rule_count = u16_at(set, 0)? as usize;
    let max_rules = set.len().saturating_sub(2) / 2;
    let mut positions = [0u32; MAX_CONTEXT_LENGTH];
    positions[0] = pos as u32;
    for i in 0..rule_count.min(max_rules) {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let Some(rule) = non_null_tail(set, 2 + i * 2) else {
            continue;
        };
        let Some(glyph_count) = u16_at(rule, 0).map(|c| c as usize) else {
            continue;
        };
        if glyph_count == 0 || glyph_count > MAX_CONTEXT_LENGTH {
            continue;
        }
        let Some(rec_count) = u16_at(rule, 2).map(|c| c as usize) else {
            continue;
        };
        let tail = glyph_count - 1;
        let Some(seq) = tail.checked_mul(2).and_then(|n| slice_at(rule, 4, n)) else {
            continue;
        };
        let Some(records) = rec_count
            .checked_mul(4)
            .and_then(|n| slice_at(rule, 4 + tail * 2, n))
        else {
            continue;
        };
        let Some(last) = match_vals_forward(
            seq,
            tail,
            matcher,
            ctx,
            pos,
            Some(&mut positions[1..glyph_count]),
        ) else {
            continue;
        };
        return Some(ContextMatch {
            records,
            count: rec_count,
            positions,
            match_count: glyph_count,
            match_end: last + 1,
        });
    }
    None
}

fn match_chain_rule_set<'a>(
    set: &'a [u8],
    matchers: (RuleMatcher<'_>, RuleMatcher<'_>, RuleMatcher<'_>),
    ctx: MatchCtx<'_, '_>,
    pos: usize,
    budget: &mut usize,
) -> Option<ContextMatch<'a>> {
    let (back_m, in_m, look_m) = matchers;
    let rule_count = u16_at(set, 0)? as usize;
    let max_rules = set.len().saturating_sub(2) / 2;
    let mut positions = [0u32; MAX_CONTEXT_LENGTH];
    positions[0] = pos as u32;
    for i in 0..rule_count.min(max_rules) {
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        let Some(rule) = non_null_tail(set, 2 + i * 2) else {
            continue;
        };
        let Some(back_count) = u16_at(rule, 0).map(|c| c as usize) else {
            continue;
        };
        if back_count > MAX_CONTEXT_LENGTH {
            continue;
        }
        let Some(back_seq) = back_count.checked_mul(2).and_then(|n| slice_at(rule, 2, n)) else {
            continue;
        };
        let in_pos = 2 + back_count * 2;
        let Some(in_count) = u16_at(rule, in_pos).map(|c| c as usize) else {
            continue;
        };
        if in_count == 0 || in_count > MAX_CONTEXT_LENGTH {
            continue;
        }
        let in_tail = in_count - 1;
        let Some(in_seq) = in_tail
            .checked_mul(2)
            .and_then(|n| slice_at(rule, in_pos + 2, n))
        else {
            continue;
        };
        let look_pos = in_pos + 2 + in_tail * 2;
        let Some(look_count) = u16_at(rule, look_pos).map(|c| c as usize) else {
            continue;
        };
        if look_count > MAX_CONTEXT_LENGTH {
            continue;
        }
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
        let Some(records) = rec_count
            .checked_mul(4)
            .and_then(|n| slice_at(rule, rec_pos + 2, n))
        else {
            continue;
        };
        let Some(last) = match_vals_forward(
            in_seq,
            in_tail,
            in_m,
            ctx,
            pos,
            Some(&mut positions[1..in_count]),
        ) else {
            continue;
        };
        if !match_vals_backward(back_seq, back_count, back_m, ctx, pos) {
            continue;
        }
        if !match_vals_lookahead(look_seq, look_count, look_m, ctx, last) {
            continue;
        }
        return Some(ContextMatch {
            records,
            count: rec_count,
            positions,
            match_count: in_count,
            match_end: last + 1,
        });
    }
    None
}

fn match_vals_forward(
    seq: &[u8],
    count: usize,
    matcher: RuleMatcher<'_>,
    ctx: MatchCtx<'_, '_>,
    mut cur: usize,
    mut out_pos: Option<&mut [u32]>,
) -> Option<usize> {
    for i in 0..count {
        cur = next_glyph(ctx.glyphs, cur, ctx.limit, ctx.gdef, ctx.header)?;
        let expected = u16_at(seq, i * 2)?;
        if !ctx.filter.matches(ctx.glyphs[cur]) || !matcher.matches(ctx.glyphs[cur].gid, expected) {
            return None;
        }
        if let Some(slot) = out_pos.as_deref_mut().and_then(|s| s.get_mut(i)) {
            *slot = u32::try_from(cur).ok()?;
        }
    }
    Some(cur)
}

fn match_vals_backward(
    seq: &[u8],
    count: usize,
    matcher: RuleMatcher<'_>,
    ctx: MatchCtx<'_, '_>,
    pos: usize,
) -> bool {
    let mut cur = BackCursor::Buf(pos);
    for i in 0..count {
        let Some((next, gid)) =
            prev_gid(ctx.glyphs, ctx.outer, cur, ctx.filter.syllable, ctx.gdef, ctx.header)
        else {
            return false;
        };
        let Some(expected) = u16_at(seq, i * 2) else {
            return false;
        };
        if !matcher.matches(gid, expected) {
            return false;
        }
        cur = next;
    }
    true
}

fn match_vals_lookahead(
    seq: &[u8],
    count: usize,
    matcher: RuleMatcher<'_>,
    ctx: MatchCtx<'_, '_>,
    last: usize,
) -> bool {
    let mut cur = FwdCursor::Buf(last);
    for i in 0..count {
        let Some((next, gid)) = next_lookahead_gid(
            ctx.glyphs, ctx.outer, cur, ctx.filter.syllable, ctx.gdef, ctx.header,
        ) else {
            return false;
        };
        let Some(expected) = u16_at(seq, i * 2) else {
            return false;
        };
        if !matcher.matches(gid, expected) {
            return false;
        }
        cur = next;
    }
    true
}

/// Matches coverage offsets `1..=out_pos.len()` after `start` (the caller already verified slot 0).
fn match_cov_forward_tail(
    parent: &[u8],
    cov_offs: &[u8],
    glyphs: &[GlyphInfo],
    start: usize,
    limit: usize,
    filter: ContextFilter,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
    out_pos: &mut [u32],
) -> Option<usize> {
    let mut cur = start;
    for (offset, slot) in out_pos.iter_mut().enumerate() {
        cur = next_glyph(glyphs, cur, limit, gdef, header)?;
        if !filter.matches(glyphs[cur]) {
            return None;
        }
        coverage_index(cov_at(parent, cov_offs, offset + 1)?, glyphs[cur].gid)?;
        *slot = u32::try_from(cur).ok()?;
    }
    Some(cur)
}

pub(crate) fn match_cov_backward(
    parent: &[u8],
    cov_offs: &[u8],
    count: usize,
    glyphs: &[GlyphInfo],
    outer: OuterContext<'_>,
    pos: usize,
    syllable: u8,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> bool {
    let mut cur = BackCursor::Buf(pos);
    for i in 0..count {
        let Some((next, gid)) = prev_gid(glyphs, outer, cur, syllable, gdef, header) else {
            return false;
        };
        let Some(cov) = cov_at(parent, cov_offs, i) else {
            return false;
        };
        if coverage_index(cov, gid).is_none() {
            return false;
        }
        cur = next;
    }
    true
}

pub(crate) fn match_cov_lookahead(
    parent: &[u8],
    cov_offs: &[u8],
    count: usize,
    glyphs: &[GlyphInfo],
    outer: OuterContext<'_>,
    last: usize,
    syllable: u8,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> bool {
    let mut cur = FwdCursor::Buf(last);
    for i in 0..count {
        let Some((next, gid)) = next_lookahead_gid(glyphs, outer, cur, syllable, gdef, header)
        else {
            return false;
        };
        let Some(cov) = cov_at(parent, cov_offs, i) else {
            return false;
        };
        if coverage_index(cov, gid).is_none() {
            return false;
        }
        cur = next;
    }
    true
}

#[derive(Clone, Copy)]
enum BackCursor {
    Buf(usize),
    Pre(usize),
}

fn prev_gid(
    glyphs: &[GlyphInfo],
    outer: OuterContext<'_>,
    cursor: BackCursor,
    syllable: u8,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<(BackCursor, GlyphId)> {
    let (pre, mut j) = match cursor {
        BackCursor::Buf(mut i) => {
            while i > 0 {
                i -= 1;
                if syllable != 0 && glyphs[i].syllable != syllable {
                    return None;
                }
                if !glyphs[i].hidden_ignorable && !header.should_skip(gdef, glyphs[i].gid) {
                    return Some((BackCursor::Buf(i), glyphs[i].gid));
                }
            }
            if syllable != 0 {
                return None;
            }
            let pre = outer.pre();
            (pre, pre.len())
        }
        BackCursor::Pre(j) => (outer.pre(), j),
    };
    while j > 0 {
        j -= 1;
        if !header.should_skip(gdef, pre[j]) {
            return Some((BackCursor::Pre(j), pre[j]));
        }
    }
    None
}

#[derive(Clone, Copy)]
enum FwdCursor {
    Buf(usize),
    Post(usize),
}

fn next_lookahead_gid(
    glyphs: &[GlyphInfo],
    outer: OuterContext<'_>,
    cursor: FwdCursor,
    syllable: u8,
    gdef: Option<&Gdef<'_>>,
    header: &LookupHeader<'_>,
) -> Option<(FwdCursor, GlyphId)> {
    let (post, mut j) = match cursor {
        FwdCursor::Buf(mut i) => {
            i = i.checked_add(1)?;
            while i < glyphs.len() {
                if syllable != 0 && glyphs[i].syllable != syllable {
                    return None;
                }
                if !glyphs[i].hidden_ignorable && !header.should_skip(gdef, glyphs[i].gid) {
                    return Some((FwdCursor::Buf(i), glyphs[i].gid));
                }
                i += 1;
            }
            if syllable != 0 {
                return None;
            }
            (outer.post(), 0)
        }
        FwdCursor::Post(j) => (outer.post(), j),
    };
    while j < post.len() {
        let cur = j;
        j += 1;
        if !header.should_skip(gdef, post[cur]) {
            return Some((FwdCursor::Post(j), post[cur]));
        }
    }
    None
}

#[inline]
pub(super) fn cov_at<'a>(parent: &'a [u8], offs: &[u8], i: usize) -> Option<&'a [u8]> {
    let off = u16_at(offs, i * 2)? as usize;
    if off == 0 { None } else { tail_at(parent, off) }
}
