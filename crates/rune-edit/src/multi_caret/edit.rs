//! Atomic multi-caret replacement, insertion, deletion, and navigation as single undo steps.

use std::collections::HashMap;
use std::ops::Range;

use crate::display_map::TransformShift;
use crate::input::snap_mid_crlf;
use crate::replace::fx_hash_splice_pair;

use super::normalize::out_of_pill_in;
use super::*;

struct AppliedOp<'a> {
    a: usize,
    b: usize,
    s: &'a str,
    new_a: usize,
    new_b: usize,
    marks: Range<usize>,
}

struct NewlineOp {
    line_a: usize,
    removed_lines: usize,
    added_lines: usize,
    takes_line_b: bool,
    new_a: usize,
    new_b: usize,
    first_nl: Option<usize>,
}

type StripRanges = (Vec<Range<usize>>, Vec<Range<usize>>);

#[inline]
fn is_strip_block(b: Block) -> bool {
    matches!(b, Block::Code | Block::Rule | Block::Heading(_))
}

struct StripTracker<'a> {
    text: &'a str,
    nl_scan: usize,
    nl_end: usize,
    all: Vec<Range<usize>>,
    bold: Vec<Range<usize>>,
}

impl<'a> StripTracker<'a> {
    fn new(text: &'a str) -> Self {
        Self { text, nl_scan: text.len(), nl_end: text.len(), all: Vec::new(), bold: Vec::new() }
    }

    fn push_block(&mut self, blk: Block, lo: usize, hi: usize) {
        if lo >= hi || !is_strip_block(blk) { return; }
        let bytes = self.text.as_bytes();
        match blk {
            Block::Code => { self.all.push(lo..hi); self.bold.push(lo..hi); }
            Block::Heading(_) => self.bold.push(lo..hi),
            Block::Rule => {
                let mut s = hi;
                while s > lo {
                    let lf = usize::from(bytes[s - 1] == b'\n');
                    let prev = self.text[lo..s - lf].rfind('\n').map_or(lo, |d| lo + d + 1);
                    if prev + lf == s { self.all.push(prev..s); self.bold.push(prev..s); }
                    s = prev;
                }
            }
            _ => {}
        }
    }

    fn record(&mut self, op: &NewlineOp, merged: Block, next_blk: Block) {
        if !is_strip_block(merged) && (op.added_lines == 0 || !is_strip_block(next_blk)) { return; }
        if op.new_b < self.nl_scan {
            if let Some(d) = self.text[op.new_b..self.nl_scan].find('\n') { self.nl_end = op.new_b + d + 1; }
            self.nl_scan = op.new_b;
        }
        let tail_end = self.nl_end;
        if let Some(first_nl) = op.first_nl {
            let mid = op.new_a + first_nl + 1;
            self.push_block(next_blk, mid, tail_end);
            self.push_block(merged, op.new_a, mid);
        } else {
            self.push_block(merged, op.new_a, tail_end);
        }
    }

    fn finish(mut self) -> StripRanges {
        for v in [&mut self.all, &mut self.bold] {
            rune_core::sort::small_sort_unstable_by(v, |a, b| (a.start, a.end) < (b.start, b.end));
            let mut merged: Vec<Range<usize>> = Vec::with_capacity(v.len());
            for r in v.drain(..) {
                if let Some(last) = merged.last_mut() && r.start <= last.end { last.end = last.end.max(r.end); }
                else { merged.push(r); }
            }
            *v = merged;
        }
        (self.all, self.bold)
    }
}

fn strip_mark_ranges(marks: Vec<MarkRange>, strip_all: &[Range<usize>], strip_bold: &[Range<usize>]) -> Vec<MarkRange> {
    let mut out = Vec::with_capacity(marks.len());
    for m in marks {
        let excl = if m.mark == Mark::Bold { strip_bold } else { strip_all };
        let mut cur = m.start;
        for r in &excl[excl.partition_point(|r| r.end <= cur)..] {
            if r.start >= m.end { break; }
            if cur < r.start { out.push(MarkRange::new(cur..r.start, m.mark.clone())); }
            cur = cur.max(r.end);
        }
        if cur < m.end { out.push(MarkRange::new(cur..m.end, m.mark)); }
    }
    out
}

fn splice_blocks_batch(
    blocks: &mut BlockStore,
    text: &str,
    nl_ops: &[NewlineOp],
    (old_lines, new_lines): (usize, usize),
    any_added: bool,
    new_line_block: Option<Block>,
    track_strips: bool,
) -> StripRanges {
    if blocks.is_empty() && (!any_added || new_line_block.is_none_or(|b| b == Block::Paragraph)) {
        if blocks.has_cache() { blocks.invalidate_cache(); }
        return (Vec::new(), Vec::new());
    }
    let mut tracker = track_strips.then(|| StripTracker::new(text));
    let sparse_work = nl_ops.len().saturating_mul(blocks.runs().len().saturating_add(nl_ops.len()));
    if sparse_work <= old_lines.max(new_lines) {
        for op in nl_ops.iter().rev() {
            let line_b = op.line_a + op.removed_lines;
            let merged = blocks.get(if op.takes_line_b { line_b } else { op.line_a });
            let next_blk = next_line_block_for(merged, new_line_block);
            if let Some(t) = tracker.as_mut() { t.record(op, merged, next_blk); }
            blocks.splice_lines(op.line_a, line_b, merged, op.added_lines, next_blk);
        }
        return tracker.map_or_else(Default::default, StripTracker::finish);
    }
    let runs = blocks.runs();
    let block_at = |ri: &mut usize, l: usize| -> Block {
        while *ri > 0 && (runs[*ri - 1].start as usize) > l { *ri -= 1; }
        if *ri > 0 && (runs[*ri - 1].end as usize) > l { runs[*ri - 1].block } else { Block::Paragraph }
    };
    let mut state = (runs.len(), Vec::with_capacity(new_lines));
    splice_lines_rev::<_, Block>(
        &mut state, nl_ops, old_lines,
        |s, lo, hi| for l in (lo..hi).rev() { s.1.push(block_at(&mut s.0, l)); },
        |s, blk| s.1.push(blk),
        |s, l| block_at(&mut s.0, l),
        |s, op, merged| {
            let next_blk = next_line_block_for(merged, new_line_block);
            if let Some(t) = tracker.as_mut() { t.record(op, merged, next_blk); }
            s.1.resize(s.1.len() + op.added_lines, next_blk);
            merged
        },
    );
    state.1.reverse();
    blocks.set_dense(&state.1);
    tracker.map_or_else(Default::default, StripTracker::finish)
}

#[inline]
fn shift_byte(x: usize, op_idx: usize, ops: &[AppliedOp<'_>]) -> usize {
    if op_idx == 0 { x } else { ops[op_idx - 1].new_b + (x - ops[op_idx - 1].b) }
}

#[inline]
fn next_line_block_for(merged: Block, override_blk: Option<Block>) -> Block {
    override_blk.unwrap_or(if merged == Block::Code { Block::Code } else { Block::Paragraph })
}

fn advance_ops(ops: &[AppliedOp<'_>], oi: &mut usize, start: usize) {
    while *oi < ops.len() && ops[*oi].b <= start { *oi += 1; }
}

fn emit_uncovered_slices(start: usize, end: usize, oi: usize, ops: &[AppliedOp<'_>], mut emit: impl FnMut(usize, usize)) {
    let (mut cur, mut j) = (start, oi);
    while j < ops.len() && ops[j].a < end {
        let op = &ops[j];
        if cur < op.a { emit(op.new_a - (op.a - cur), op.new_a); }
        cur = cur.max(op.b);
        j += 1;
    }
    if cur < end {
        let ns = shift_byte(cur, j, ops);
        emit(ns, ns + (end - cur));
    }
}

fn marks_all_untouched(marks: &[MarkRange], ops: &[AppliedOp<'_>]) -> bool {
    let mut oi = 0usize;
    for m in marks {
        advance_ops(ops, &mut oi, m.start);
        if (oi > 0 && ops[oi - 1].new_b != ops[oi - 1].b) || (oi < ops.len() && ops[oi].a < m.end) { return false; }
    }
    true
}

fn build_updated_marks(marks: &[MarkRange], ops: &[AppliedOp<'_>], pool: &[Mark]) -> Vec<MarkRange> {
    let (mut out, mut oi) = (Vec::with_capacity(marks.len() + pool.len()), 0usize);
    for m in marks {
        advance_ops(ops, &mut oi, m.start);
        // An edit that cuts into a pill leaves its remains as plain text.
        if m.mark.is_pill() && oi < ops.len() && ops[oi].a < m.end { continue; }
        emit_uncovered_slices(m.start, m.end, oi, ops, |ns, ne| out.push(MarkRange::new(ns..ne, m.mark.clone())));
    }
    for op in ops.iter().filter(|op| op.s != "\n") {
        for im in &pool[op.marks.clone()] { out.push(MarkRange::new(op.new_a..op.new_b, im.clone())); }
    }
    out
}

fn collect_newline_marks(marks: &[MarkRange], ops: &[AppliedOp<'_>], pool: &[Mark]) -> Vec<MarkRange> {
    if marks.is_empty() { return Vec::new(); }
    let mut max_start: HashMap<&Mark, usize> = HashMap::new();
    for m in marks {
        max_start.entry(&m.mark).and_modify(|e| *e = (*e).max(m.start)).or_insert(m.start);
    }
    let mut extra = Vec::new();
    for op in ops.iter().filter(|op| op.s == "\n") {
        for im in &pool[op.marks.clone()] {
            if max_start.get(im).is_some_and(|&ms| ms >= op.new_b) {
                extra.push(MarkRange::new(op.new_a..op.new_b, im.clone()));
            }
        }
    }
    extra
}

fn push_active_marks(active: [Option<usize>; 8], marks: &[MarkRange], pos: usize, inclusive_end: bool, pool: &mut Vec<Mark>) {
    for m in active.into_iter().flatten().map(|idx| &marks[idx]) {
        if (if inclusive_end { pos <= m.end } else { pos < m.end }) && !m.mark.is_pill() {
            pool.push(m.mark.clone());
        }
    }
}

fn rebase_concealed(concealed: &mut Vec<Range<usize>>, ops: &[AppliedOp<'_>]) {
    let (mut next, mut oi) = (Vec::<Range<usize>>::with_capacity(concealed.len()), 0usize);
    for r in concealed.drain(..) {
        advance_ops(ops, &mut oi, r.start);
        emit_uncovered_slices(r.start, r.end, oi, ops, |ns, ne| {
            if let Some(last) = next.last_mut() && last.end == ns { last.end = ne; } else { next.push(ns..ne); }
        });
    }
    *concealed = next;
}

fn rebase_replacements(replacements: &mut Vec<(Range<usize>, String)>, ops: &[AppliedOp<'_>]) {
    let (mut next, mut oi) = (Vec::with_capacity(replacements.len()), 0usize);
    for (r, rep) in replacements.drain(..) {
        advance_ops(ops, &mut oi, r.start);
        if oi < ops.len() && ops[oi].a < r.end { continue; }
        let ns = shift_byte(r.start, oi, ops);
        next.push((ns..ns + (r.end - r.start), rep));
    }
    *replacements = next;
}

fn splice_lines_rev<S, T: Copy>(
    state: &mut S,
    newline_ops: &[NewlineOp],
    old_lines: usize,
    mut emit_gap: impl FnMut(&mut S, usize, usize),
    mut emit_line: impl FnMut(&mut S, T),
    mut get_old: impl FnMut(&mut S, usize) -> T,
    mut on_op: impl FnMut(&mut S, &NewlineOp, T) -> T,
) {
    let (mut cursor, mut pending) = (old_lines, None::<(usize, T)>);
    for op in newline_ops.iter().rev() {
        let line_b = op.line_a + op.removed_lines;
        let mut ov = None;
        if let Some((pl, val)) = pending.take() {
            if pl > line_b { emit_line(state, val); cursor = pl; }
            else { debug_assert_eq!(pl, line_b); ov = Some(val); cursor = line_b; }
        }
        if cursor > line_b + 1 { emit_gap(state, line_b + 1, cursor); }
        let merged = if op.takes_line_b { line_b } else { op.line_a };
        let val = if merged == line_b { ov.unwrap_or_else(|| get_old(state, line_b)) } else { get_old(state, merged) };
        pending = Some((op.line_a, on_op(state, op, val)));
        cursor = op.line_a;
    }
    if let Some((_, val)) = pending.take() { emit_line(state, val); }
    if cursor > 0 { emit_gap(state, 0, cursor); }
}

impl TextEdit {
    /// All carets in ascending document order as `(is_primary, range)`, clamped to the text's
    /// character boundaries first: `text` is public, so an app may have replaced it under them.
    fn sorted_caret_ranges(&mut self) -> Vec<(bool, (usize, usize))> {
        for c in &mut self.secondary {
            c.anchor = Self::clamp_char_boundary(&self.text, c.anchor);
            c.focus = Self::clamp_char_boundary(&self.text, c.focus);
        }
        let mut out = Vec::with_capacity(1 + self.secondary.len());
        out.push((true, self.range()));
        for c in &self.secondary {
            out.push((false, c.range()));
        }
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a.1 < b.1);
        out
    }

    /// Applies one replacement per active caret as a single atomic undo step.
    /// `edits` must be sorted by ascending range start; overlapping deletion ranges are merged.
    pub(crate) fn apply_multi_replace(
        &mut self,
        edits: Vec<(usize, bool, (usize, usize), String)>,
        kind: EditKind,
        new_line_block: Option<Block>,
        soft: bool,
        origin: EditOrigin,
    ) {
        self.apply_multi_replace_inner(edits, kind, new_line_block, soft, origin, false);
    }

    fn apply_multi_replace_inner(
        &mut self,
        mut edits: Vec<(usize, bool, (usize, usize), String)>,
        kind: EditKind,
        new_line_block: Option<Block>,
        soft: bool,
        origin: EditOrigin,
        synced: bool,
    ) {
        if edits.is_empty() { return; }
        let plain_untransformed = !self.secure
            && self.marks.is_empty() && self.blocks.is_empty() && !self.blocks.has_cache()
            && self.soft_breaks.is_empty() && self.concealed.is_empty() && self.replacements.is_empty()
            && self.typing == Typing::Inherited && !soft && new_line_block.is_none_or(|b| b == Block::Paragraph);
        if !synced {
            if plain_untransformed {
                self.plain_map.forget_if_stale(self.text.len());
                self.composition.forget_display_map_if_stale(self.text.len(), self.range());
                self.normalize_carets();
            } else {
                self.sync_invariants();
            }
        }
        let pills = self.collect_pill_ranges();
        for (_, _, r, _) in &mut edits {
            let (a, b) = (Self::clamp_char_boundary(&self.text, r.0.min(r.1)), Self::clamp_char_boundary(&self.text, r.1.max(r.0)));
            *r = if pills.is_empty() {
                (a, b)
            } else if a == b {
                let i = out_of_pill_in(&pills, a, true);
                (i, i)
            } else {
                (out_of_pill_in(&pills, a, false), out_of_pill_in(&pills, b, true))
            };
        }
        rune_core::sort::small_sort_unstable_by(&mut edits, |x, y| {
            (x.2, !x.1, x.0) < (y.2, !y.1, y.0)
        });
        let mut merged: Vec<(bool, (usize, usize), String)> = Vec::with_capacity(edits.len());
        for (_, p, (a, b), s) in edits {
            if let Some(prev) = merged.last_mut() && ranges_overlap(prev.1, (a, b)) {
                prev.0 |= p;
                prev.1 = (prev.1.0.min(a), prev.1.1.max(b));
                if prev.2.is_empty() && !s.is_empty() {
                    prev.2 = s;
                }
                continue;
            }
            merged.push((p, (a, b), s));
        }

        let apply_flags = match self.active_budget(origin) {
            Some(budget) => match self.fit_multi(budget, &mut merged) {
                Some(flags) => Some(flags),
                None => return,
            },
            None => None,
        };

        if kind == EditKind::Other {
            self.break_history_group();
        }
        self.typing = Typing::Inherited;

        // Precompute new caret positions/selections and active splice spans in ascending order.
        let mut new_positions: Vec<(bool, usize, usize)> = Vec::with_capacity(merged.len());
        let mut ops: Vec<AppliedOp<'_>> = Vec::with_capacity(merged.len());
        let (mut any_applied, mut total_del, mut total_ins) = (false, 0usize, 0usize);
        for (i, &(is_primary, (a, b), ref s)) in merged.iter().enumerate() {
            let shifted_a = a
                .checked_sub(total_del)
                .and_then(|v| v.checked_add(total_ins))
                .expect("multi-caret offset overflow");
            if apply_flags.as_ref().is_none_or(|f| f[i]) {
                any_applied = true;
                let (del, ins) = (b - a, s.len());
                let shifted_b = shifted_a.checked_add(ins).expect("multi-caret offset overflow");
                new_positions.push((is_primary, shifted_b, shifted_b));
                if del > 0 || ins > 0 {
                    ops.push(AppliedOp { a, b, s: s.as_str(), new_a: shifted_a, new_b: shifted_b, marks: 0..0 });
                }
                total_del += del;
                total_ins = total_ins.checked_add(ins).expect("multi-caret length overflow");
            } else {
                new_positions.push((is_primary, shifted_a, shifted_a + (b - a)));
            }
        }

        let before = self.ranged_multi(ops.iter().map(|op| (op.a, op.b, op.s)));
        let (mut shifts, mut batch_result) = (Vec::with_capacity(ops.len()), None);
        if ops.len() == 1 {
            let op = &ops[0];
            let ins_marks = if op.s.is_empty() { Vec::new() } else { self.replacement_marks(op.a, op.b) };
            self.apply_text_and_attr_replace((op.a, op.b), op.s, &ins_marks, new_line_block, soft);
            shifts.push(TransformShift { at: op.a, del: op.b - op.a, ins: op.s.len() });
        } else if ops.len() > 1 {
            batch_result = Some(self.apply_multi_replace_batch(&mut ops, total_del, total_ins, new_line_block, soft, &mut shifts));
        } else if any_applied {
            self.forget_display_maps();
            self.cancel_composition();
        }

        self.secondary.clear();
        let mut primary_set = false;
        for (is_primary, anchor, focus) in new_positions {
            if is_primary && !primary_set {
                (self.anchor, self.focus, primary_set) = (anchor, focus, true);
            } else {
                self.secondary.push(SecondaryCaret::new(anchor, focus));
            }
        }
        (self.column, self.affinity) = (Column::Free, Affinity::Downstream);
        if let Some((new_lines, marks_changed)) = batch_result {
            self.finish_batch_invariants(new_lines, new_line_block, marks_changed);
        } else {
            self.normalize_carets();
        }
        self.mark_edited();
        self.record_ranged_multi(before, kind, &shifts);
    }

    fn finish_batch_invariants(&mut self, new_lines: Option<usize>, new_line_block: Option<Block>, marks_changed: bool) {
        let mut has_rule = !self.blocks.is_empty() && self.blocks.contains(Block::Rule);
        if has_rule || (!self.blocks.is_empty() && new_line_block.is_some()) {
            let line_count = new_lines.unwrap_or_else(|| 1 + count_newlines(self.text.as_bytes()));
            self.blocks.sync(line_count, self.allowed_blocks, &self.text);
            has_rule = self.blocks.contains(Block::Rule);
        }
        if has_rule && !self.soft_breaks.is_empty() {
            let mut sb = self.soft_breaks.to_vec_cloned();
            sb.retain(|&idx| {
                let i = idx as usize;
                idx > 0 && self.blocks.get(i) != Block::Rule && self.blocks.get(i - 1) != Block::Rule
            });
            self.soft_breaks.replace_if_changed(sb);
        }
        if marks_changed && !self.marks.is_empty() { self.normalize_marks(); }
        self.normalize_carets();
    }

    fn apply_multi_replace_batch(
        &mut self,
        ops: &mut [AppliedOp<'_>],
        total_del: usize,
        total_ins: usize,
        new_line_block: Option<Block>,
        soft: bool,
        shifts: &mut Vec<TransformShift>,
    ) -> (Option<usize>, bool) {
        (self.column, self.affinity) = (Column::Free, Affinity::Downstream);
        let styled = !self.marks.is_empty() || !self.blocks.is_empty() || !self.soft_breaks.is_empty()
            || soft || new_line_block.is_some_and(|b| b != Block::Paragraph);
        let (mut pool, mut has_nl_mark, mut nl_ops) = (Vec::new(), false, Vec::new());
        let (mut total_added_lines, mut line_counts) = (0usize, None);
        if styled {
            let (bytes, marks, runs) = (self.text.as_bytes(), self.marks.as_slice(), self.blocks.runs());
            let (mut text_cur, mut line_cur, mut mi, mut ri) = (0usize, 0usize, 0usize, 0usize);
            let (mut active, mut total_removed_lines) = ([None::<usize>; 8], 0usize);
            for op in ops.iter_mut() {
                let (a, b, s) = (op.a, op.b, op.s);
                line_cur += count_newlines(&bytes[text_cur..a]);
                let line_a = line_cur;
                let removed_lines = count_newlines(&bytes[a..b]);
                line_cur += removed_lines;
                text_cur = b;
                let added_lines = count_newlines(s.as_bytes());
                if removed_lines > 0 || added_lines > 0 {
                    let takes_line_b = removed_lines > 0 && (a == 0 || bytes[a - 1] == b'\n')
                        && bytes.get(a) == Some(&b'\n') && b > 0 && bytes[b - 1] == b'\n';
                    let first_nl = if added_lines > 0 { s.find('\n') } else { None };
                    nl_ops.push(NewlineOp { line_a, removed_lines, added_lines, takes_line_b, new_a: op.new_a, new_b: op.new_b, first_nl });
                    total_removed_lines += removed_lines;
                    total_added_lines += added_lines;
                }
                if marks.is_empty() { continue; }
                while ri < runs.len() && (runs[ri].end as usize) <= line_a { ri += 1; }
                let blk = runs.get(ri).filter(|r| (r.start as usize) <= line_a).map_or(Block::Paragraph, |r| r.block);
                let code_or_rule = matches!(blk, Block::Code | Block::Rule);
                while mi < marks.len() && marks[mi].start < a { active[marks[mi].mark.kind_order() as usize] = Some(mi); mi += 1; }
                let ms = pool.len();
                if a == b && !s.is_empty() && !code_or_rule && a > 0 && bytes[a - 1] != b'\n' {
                    push_active_marks(active, marks, a, true, &mut pool);
                }
                while mi < marks.len() && marks[mi].start == a { active[marks[mi].mark.kind_order() as usize] = Some(mi); mi += 1; }
                if a < b && !s.is_empty() && !code_or_rule {
                    push_active_marks(active, marks, a, false, &mut pool);
                }
                op.marks = ms..pool.len();
                has_nl_mark |= !op.marks.is_empty() && s == "\n";
            }
            if !nl_ops.is_empty() {
                let old_lines = 1 + line_cur + count_newlines(&bytes[text_cur..]);
                line_counts = Some((old_lines, old_lines - total_removed_lines + total_added_lines));
            }
        } else if self.blocks.has_cache()
            && ops.iter().any(|op| self.text.as_bytes()[op.a..op.b].contains(&b'\n') || op.s.as_bytes().contains(&b'\n'))
        {
            self.blocks.invalidate_cache();
        }

        let (mut first_mut, mut mut_count) = (None, 0usize);
        for (idx, op) in ops.iter().enumerate() {
            if &self.text[op.a..op.b] != op.s {
                first_mut.get_or_insert(idx);
                mut_count += 1;
                if mut_count > 1 { break; }
            }
        }
        if mut_count > 0 {
            let new_len = self.text.len().checked_sub(total_del).and_then(|k| k.checked_add(total_ins))
                .expect("multi-caret replacement length overflow");
            let single = (mut_count == 1).then(|| {
                let m = &ops[first_mut.expect("single mutating op")];
                (m.a, m.b - m.a, m.s.len(), fx_hash_splice_pair(self.text.as_bytes(), m.a, m.b, m.s.as_bytes()))
            });
            let (mut new_text, mut cursor) = (
                String::with_capacity(self.text_alloc_capacity(new_len)),
                0usize,
            );
            for op in ops.iter() {
                new_text.push_str(&self.text[cursor..op.a]);
                new_text.push_str(op.s);
                cursor = op.b;
            }
            new_text.push_str(&self.text[cursor..]);
            crate::wipe(&mut self.text);
            self.text = new_text;
            if let Some((at, removed, inserted, (prev_hash, new_hash))) = single {
                self.content_rev.bump_splice(prev_hash, new_hash, at, removed, inserted, new_len);
            } else {
                self.content_rev.bump();
            }
        }

        let track_strips = !nl_ops.is_empty() && (!self.marks.is_empty() || !pool.is_empty())
            && (self.blocks.any(is_strip_block) || new_line_block.is_some_and(is_strip_block));
        let (strip_all, strip_bold) = if let Some((old_lines, new_lines)) = line_counts {
            let strips = splice_blocks_batch(
                &mut self.blocks, &self.text, &nl_ops, (old_lines, new_lines),
                total_added_lines > 0, new_line_block, track_strips,
            );
            if !self.soft_breaks.is_empty() || (soft && total_added_lines > 0) {
                self.splice_soft_breaks_batch(&nl_ops, old_lines, new_lines, total_added_lines, soft);
            }
            strips
        } else {
            (Vec::new(), Vec::new())
        };

        let has_strips = !strip_all.is_empty() || !strip_bold.is_empty();
        let mut marks_changed = false;
        if styled && (has_strips || !pool.is_empty() || (!self.marks.is_empty() && !marks_all_untouched(&self.marks, ops))) {
            let mut updated = build_updated_marks(&self.marks, ops, &pool);
            if has_strips { updated = strip_mark_ranges(updated, &strip_all, &strip_bold); }
            if has_nl_mark && self.blocks.any(is_strip_block) {
                self.marks.replace_if_changed(updated);
                if let Some((_, new_lines)) = line_counts && self.blocks.contains(Block::Rule) {
                    self.blocks.sync(new_lines, self.allowed_blocks, &self.text);
                }
                self.normalize_marks();
                let extra = collect_newline_marks(&self.marks, ops, &pool);
                marks_changed = !extra.is_empty();
                self.marks.extend_from_iter(extra);
            } else {
                if has_nl_mark {
                    let extra = collect_newline_marks(&updated, ops, &pool);
                    updated.extend(extra);
                }
                self.marks.replace_if_changed(updated);
                marks_changed = true;
            }
        }

        self.forget_display_maps();
        if !self.concealed.is_empty() { rebase_concealed(&mut self.concealed, ops); }
        if !self.replacements.is_empty() { rebase_replacements(&mut self.replacements, ops); }
        for op in ops.iter() {
            let shift = TransformShift { at: op.new_a, del: op.b - op.a, ins: op.s.len() };
            self.record_group_shift(shift.at, shift.del, shift.ins);
            shifts.push(shift);
        }
        self.cancel_composition();
        (line_counts.map(|(_, n)| n), marks_changed)
    }

    fn splice_soft_breaks_batch(
        &mut self,
        nl_ops: &[NewlineOp],
        old_lines: usize,
        new_lines: usize,
        total_added: usize,
        mark_new_soft: bool,
    ) {
        let old_soft = self.soft_breaks.as_slice();
        let cap = old_soft.len() + if mark_new_soft { total_added } else { 0 };
        let mut state = (old_soft.len(), new_lines, Vec::<u32>::with_capacity(cap));
        splice_lines_rev::<_, bool>(
            &mut state, nl_ops, old_lines,
            |s, lo, hi| {
                while s.0 > 0 && (old_soft[s.0 - 1] as usize) >= hi { s.0 -= 1; }
                while s.0 > 0 && (old_soft[s.0 - 1] as usize) >= lo {
                    s.2.push((s.1 - (hi - old_soft[s.0 - 1] as usize)) as u32);
                    s.0 -= 1;
                }
                s.1 -= hi - lo;
            },
            |s, is_soft| {
                s.1 -= 1;
                if is_soft { s.2.push(s.1 as u32); }
            },
            |s, l| {
                while s.0 > 0 && (old_soft[s.0 - 1] as usize) > l { s.0 -= 1; }
                s.0 > 0 && (old_soft[s.0 - 1] as usize) == l
            },
            |s, op, is_soft| {
                let base = s.1 - op.added_lines;
                if mark_new_soft {
                    for idx in (base..s.1).rev() { s.2.push(idx as u32); }
                }
                s.1 = base;
                op.line_a > 0 && is_soft
            },
        );
        debug_assert_eq!(state.1, 0);
        state.2.reverse();
        self.soft_breaks.replace_if_changed(state.2);
    }

    /// Inserts `s` at every active caret as one undo step.
    pub(crate) fn multi_insert(&mut self, s: &str, kind: EditKind, origin: EditOrigin) {
        let carets = self.sorted_caret_ranges();
        let edits = carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect();
        self.apply_multi_replace(edits, kind, None, false, origin);
    }

    /// Pastes `s` across active carets: when `s` has the exact same number of `\n`-delimited
    /// lines as active carets, each caret receives its matching line; otherwise every caret
    /// receives the full `s`.
    pub(crate) fn multi_paste(&mut self, s: &str) {
        let carets = self.sorted_caret_ranges();
        let lines: Vec<&str> = s.split('\n').collect();
        let edits = if lines.len() == carets.len() {
            carets
                .into_iter()
                .zip(lines)
                .enumerate()
                .map(|(i, ((p, r), line))| (i, p, r, line.to_owned()))
                .collect()
        } else {
            carets.into_iter().enumerate().map(|(i, (p, r))| (i, p, r, s.to_owned())).collect()
        };
        self.apply_multi_replace(edits, EditKind::Other, None, false, EditOrigin::User);
    }

    /// Multi-caret backspace (char, word, or line-start) as one undo step.
    pub(crate) fn multi_backspace(&mut self, word: bool, line: bool) {
        let kind = if line || word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a == 0 {
                return (0, 0);
            }
            let from = if line {
                this.text[..a].rfind('\n').map_or(0, |i| i + 1)
            } else if word {
                this.prev_word(a)
            } else if this.has_display_transforms() {
                this.display_backspace_from(a)
            } else {
                prev_backspace(&this.text, a)
            };
            (from, a)
        });
    }

    /// Multi-caret forward delete (char or word) as one undo step.
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown", not(test))))]
    pub(crate) fn multi_delete(&mut self, word: bool) {
        self.multi_delete_on(word, KeyPlatform::current());
    }

    pub(crate) fn multi_delete_on(&mut self, word: bool, platform: KeyPlatform) {
        let kind = if word { EditKind::DeleteRun } else { EditKind::Delete };
        self.multi_erase(kind, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let to = if word { this.next_word_on(a, platform) } else if this.has_display_transforms() { this.display_delete_to(a) } else { next_char(&this.text, a) };
            (a, to)
        });
    }

    /// Multi-caret kill to end of visual line (`!paragraph`) or hard paragraph (`paragraph`)
    /// as one atomic undo step.
    pub(crate) fn multi_delete_to_end(&mut self, layout: Option<EditFlowRef<'_>>, paragraph: bool) {
        self.multi_erase(EditKind::DeleteRun, |this, a| {
            if a >= this.text.len() {
                return (a, a);
            }
            let from = snap_mid_crlf(this.text.as_bytes(), a);
            let end = if paragraph {
                this.paragraph_end(from)
            } else if let Some(l) = layout {
                this.model_index(l.line_edge(this.display_index(from), true))
            } else {
                this.paragraph_end(from)
            };
            this.kill_to_end_range(from, end, !paragraph)
        });
    }

    /// Deletes each active caret's selection (or the range returned by `collapsed` for a
    /// collapsed caret) as one atomic undo step.
    fn multi_erase(&mut self, kind: EditKind, collapsed: impl Fn(&Self, usize) -> (usize, usize)) {
        self.sync_invariants();
        let carets = self.sorted_caret_ranges();
        let mut edits = Vec::with_capacity(carets.len());
        let mut any_delete = false;
        let bytes = self.text.as_bytes();
        for (i, (p, (a, b))) in carets.into_iter().enumerate() {
            let range = if a != b {
                let start = snap_mid_crlf(bytes, a);
                let end = if snap_mid_crlf(bytes, b) < b { b + 1 } else { b };
                (start, end)
            } else {
                collapsed(self, a)
            };
            if range.0 < range.1 { any_delete = true; }
            edits.push((i, p, range, String::new()));
        }
        if !any_delete { return; }
        self.apply_multi_replace_inner(edits, kind, None, false, EditOrigin::User, true);
    }

    /// Runs a navigation key (`Left`, `Right`, `Up`, `Down`, `Home`, `End`) independently on
    /// primary and every secondary caret, preserving each caret's vertical `column` goal, then
    /// merges any colliding carets.
    pub(crate) fn multi_navigate_on(&mut self, ev: &KeyEvent, layout: Option<EditFlowRef<'_>>, primary_col: Column, platform: KeyPlatform) {
        let mut secondary = std::mem::take(&mut self.secondary);
        // Move primary using the single-caret read-only navigation path (never mutates text).
        self.column = primary_col;
        let _ = self.key_inner_on(ev, layout, true, platform);
        let p_anchor = self.anchor;
        let p_focus = self.focus;
        let p_col = self.column;
        let p_aff = self.affinity;

        for c in &mut secondary {
            self.anchor = c.anchor;
            self.focus = c.focus;
            self.column = c.column;
            self.affinity = c.affinity;
            let _ = self.key_inner_on(ev, layout, true, platform);
            c.anchor = self.anchor;
            c.focus = self.focus;
            c.column = self.column;
            c.affinity = self.affinity;
        }

        self.anchor = p_anchor;
        self.focus = p_focus;
        self.column = p_col;
        self.affinity = p_aff;
        self.secondary = secondary;
        self.normalize_carets();
    }
}
