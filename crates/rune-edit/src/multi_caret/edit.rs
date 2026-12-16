//! Atomic multi-caret replacement, insertion, deletion, and navigation as single undo steps.

use std::collections::HashMap;
use std::ops::Range;

use crate::display_map::TransformShift;
use crate::input::snap_mid_crlf;
use crate::replace::fx_hash_splice_pair;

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
    while *oi < ops.len() && ops[*oi].b <= start {
        *oi += 1;
    }
}

fn emit_uncovered_slices(
    start: usize,
    end: usize,
    oi: usize,
    ops: &[AppliedOp<'_>],
    mut emit: impl FnMut(usize, usize),
) {
    let (mut cur, mut j) = (start, oi);
    while j < ops.len() && ops[j].a < end {
        let op = &ops[j];
        if cur < op.a {
            emit(op.new_a - (op.a - cur), op.new_a);
        }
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
        if (oi > 0 && ops[oi - 1].new_b != ops[oi - 1].b) || (oi < ops.len() && ops[oi].a < m.end) {
            return false;
        }
    }
    true
}

fn build_updated_marks(marks: &[MarkRange], ops: &[AppliedOp<'_>], pool: &[Mark]) -> Vec<MarkRange> {
    let mut out = Vec::with_capacity(marks.len() + pool.len());
    let mut oi = 0usize;
    for m in marks {
        advance_ops(ops, &mut oi, m.start);
        if m.mark.is_pill() && oi < ops.len() && ops[oi].a < m.end {
            // An edit that cuts into a pill leaves its remains as plain text.
            continue;
        }
        emit_uncovered_slices(m.start, m.end, oi, ops, |ns, ne| {
            out.push(MarkRange::new(ns..ne, m.mark.clone()));
        });
    }
    for op in ops {
        if op.s != "\n" {
            for im in &pool[op.marks.clone()] {
                out.push(MarkRange::new(op.new_a..op.new_b, im.clone()));
            }
        }
    }
    out
}

fn collect_newline_marks(marks: &[MarkRange], ops: &[AppliedOp<'_>], pool: &[Mark]) -> Vec<MarkRange> {
    if marks.is_empty() {
        return Vec::new();
    }
    let mut max_start: HashMap<&Mark, usize> = HashMap::new();
    for m in marks {
        max_start.entry(&m.mark).and_modify(|e| *e = (*e).max(m.start)).or_insert(m.start);
    }
    let mut extra = Vec::new();
    for op in ops {
        if op.s == "\n" {
            for im in &pool[op.marks.clone()] {
                if max_start.get(im).is_some_and(|&ms| ms >= op.new_b) {
                    extra.push(MarkRange::new(op.new_a..op.new_b, im.clone()));
                }
            }
        }
    }
    extra
}

fn push_active_marks(
    active: [Option<usize>; 8],
    marks: &[MarkRange],
    pos: usize,
    inclusive_end: bool,
    pool: &mut Vec<Mark>,
) {
    for idx in active.into_iter().flatten() {
        let m = &marks[idx];
        let hits = if inclusive_end { pos <= m.end } else { pos < m.end };
        if hits && !m.mark.is_pill() {
            pool.push(m.mark.clone());
        }
    }
}

fn rebase_concealed(concealed: &mut Vec<Range<usize>>, ops: &[AppliedOp<'_>]) {
    let mut next: Vec<Range<usize>> = Vec::with_capacity(concealed.len());
    let mut oi = 0usize;
    for r in concealed.drain(..) {
        advance_ops(ops, &mut oi, r.start);
        emit_uncovered_slices(r.start, r.end, oi, ops, |ns, ne| {
            if let Some(last) = next.last_mut() && last.end == ns {
                last.end = ne;
            } else {
                next.push(ns..ne);
            }
        });
    }
    *concealed = next;
}

fn rebase_replacements(replacements: &mut Vec<(Range<usize>, String)>, ops: &[AppliedOp<'_>]) {
    let mut next: Vec<(Range<usize>, String)> = Vec::with_capacity(replacements.len());
    let mut oi = 0usize;
    for (r, rep) in replacements.drain(..) {
        advance_ops(ops, &mut oi, r.start);
        if oi < ops.len() && ops[oi].a < r.end {
            continue;
        }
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
            if pl > line_b {
                emit_line(state, val);
                cursor = pl;
            } else {
                debug_assert_eq!(pl, line_b);
                ov = Some(val);
                cursor = line_b;
            }
        }
        if cursor > line_b + 1 {
            emit_gap(state, line_b + 1, cursor);
        }
        let merged = if op.takes_line_b { line_b } else { op.line_a };
        let val = if merged == line_b {
            ov.unwrap_or_else(|| get_old(state, line_b))
        } else {
            get_old(state, merged)
        };
        pending = Some((op.line_a, on_op(state, op, val)));
        cursor = op.line_a;
    }
    if let Some((_, val)) = pending.take() {
        emit_line(state, val);
    }
    if cursor > 0 {
        emit_gap(state, 0, cursor);
    }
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
        out.sort_unstable_by_key(|&(_, (a, b))| (a, b));
        out
    }

    /// Applies one replacement per active caret as a single atomic undo step.
    /// `edits` must be sorted by ascending range start; overlapping deletion ranges are merged.
    pub(crate) fn apply_multi_replace(
        &mut self,
        mut edits: Vec<(usize, bool, (usize, usize), String)>,
        kind: EditKind,
        new_line_block: Option<Block>,
        soft: bool,
        origin: EditOrigin,
    ) {
        if edits.is_empty() {
            return;
        }
        self.sync_invariants();
        // Cover pills and merge any ranges that now overlap (e.g., adjacent carets deleting).
        // The carets these ranges came from may predate the app replacing `text`, so clamp them
        // to its boundaries again after syncing.
        let pills: Vec<(usize, usize)> = if self.marks.iter().any(|m| m.mark.is_pill()) {
            self.marks.iter().filter(|m| m.mark.is_pill()).map(|m| (m.start, m.end)).collect()
        } else {
            Vec::new()
        };
        let out_of_pill = |i: usize, forward: bool| -> usize {
            match pills.get(pills.partition_point(|&(_, e)| e <= i)) {
                Some(&(s, e)) if s < i && i < e => if forward { e } else { s },
                _ => i,
            }
        };
        for (_, _, r, _) in &mut edits {
            let a = Self::clamp_char_boundary(&self.text, r.0.min(r.1));
            let b = Self::clamp_char_boundary(&self.text, r.1.max(r.0));
            *r = if pills.is_empty() {
                (a, b)
            } else if a == b {
                let i = out_of_pill(a, true);
                (i, i)
            } else {
                (out_of_pill(a, false), out_of_pill(b, true))
            };
        }
        edits.sort_unstable_by_key(|&(i, p, (a, b), _)| (a, b, !p, i));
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
        let before = self.snapshot();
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

        let mut shifts = Vec::with_capacity(ops.len());
        if ops.len() == 1 {
            let op = &ops[0];
            let ins_marks = if op.s.is_empty() { Vec::new() } else { self.replacement_marks(op.a, op.b) };
            self.apply_text_and_attr_replace((op.a, op.b), op.s, &ins_marks, new_line_block, soft);
            shifts.push(TransformShift { at: op.a, del: op.b - op.a, ins: op.s.len() });
        } else if ops.len() > 1 {
            self.apply_multi_replace_batch(&mut ops, total_del, total_ins, new_line_block, soft, &mut shifts);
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
        self.column = Column::Free;
        self.affinity = Affinity::Downstream;
        self.sync_invariants();
        self.mark_edited();
        self.record_change_with_shifts(before, kind, &shifts);
    }

    fn apply_multi_replace_batch(
        &mut self,
        ops: &mut [AppliedOp<'_>],
        total_del: usize,
        total_ins: usize,
        new_line_block: Option<Block>,
        soft: bool,
        shifts: &mut Vec<TransformShift>,
    ) {
        self.column = Column::Free;
        self.affinity = Affinity::Downstream;
        let styled = !self.marks.is_empty()
            || !self.blocks.is_empty()
            || !self.soft_breaks.is_empty()
            || soft
            || new_line_block.is_some_and(|b| b != Block::Paragraph);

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
                    let takes_line_b = removed_lines > 0
                        && (a == 0 || bytes[a - 1] == b'\n')
                        && bytes.get(a) == Some(&b'\n')
                        && b > 0
                        && bytes[b - 1] == b'\n';
                    nl_ops.push(NewlineOp { line_a, removed_lines, added_lines, takes_line_b });
                    total_removed_lines += removed_lines;
                    total_added_lines += added_lines;
                }
                if marks.is_empty() {
                    continue;
                }
                while ri < runs.len() && (runs[ri].end as usize) <= line_a {
                    ri += 1;
                }
                let blk = runs.get(ri).filter(|r| (r.start as usize) <= line_a).map_or(Block::Paragraph, |r| r.block);
                let code_or_rule = matches!(blk, Block::Code | Block::Rule);
                while mi < marks.len() && marks[mi].start < a {
                    active[marks[mi].mark.kind_order() as usize] = Some(mi);
                    mi += 1;
                }
                let ms = pool.len();
                if a == b && !s.is_empty() && !code_or_rule && a > 0 && bytes[a - 1] != b'\n' {
                    push_active_marks(active, marks, a, true, &mut pool);
                }
                while mi < marks.len() && marks[mi].start == a {
                    active[marks[mi].mark.kind_order() as usize] = Some(mi);
                    mi += 1;
                }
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

        let updated_marks = (styled
            && (!pool.is_empty() || (!self.marks.is_empty() && !marks_all_untouched(&self.marks, ops))))
            .then(|| build_updated_marks(&self.marks, ops, &pool));

        if let Some((old_lines, new_lines)) = line_counts {
            self.splice_blocks_batch(&nl_ops, old_lines, new_lines, total_added_lines > 0, new_line_block);
            if !self.soft_breaks.is_empty() || (soft && total_added_lines > 0) {
                self.splice_soft_breaks_batch(&nl_ops, old_lines, new_lines, total_added_lines, soft);
            }
        }

        let (mut first_mut, mut mut_count) = (None, 0usize);
        for (idx, op) in ops.iter().enumerate() {
            if &self.text[op.a..op.b] != op.s {
                first_mut.get_or_insert(idx);
                mut_count += 1;
                if mut_count > 1 {
                    break;
                }
            }
        }
        if mut_count > 0 {
            let new_len = self.text.len().checked_sub(total_del).and_then(|k| k.checked_add(total_ins))
                .expect("multi-caret replacement length overflow");
            let single = (mut_count == 1).then(|| {
                let m = &ops[first_mut.expect("single mutating op")];
                (m.a, m.b - m.a, m.s.len(), fx_hash_splice_pair(self.text.as_bytes(), m.a, m.b, m.s.as_bytes()))
            });
            let mut new_text = String::with_capacity(new_len);
            let mut cursor = 0usize;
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

        if let Some(mut updated_marks) = updated_marks {
            if has_nl_mark && self.blocks.any(|b| matches!(b, Block::Code | Block::Rule | Block::Heading(_))) {
                self.marks.replace_if_changed(updated_marks);
                if let Some((_, new_lines)) = line_counts && self.blocks.contains(Block::Rule) {
                    self.blocks.sync(new_lines, self.allowed_blocks, &self.text);
                }
                self.normalize_marks();
                let extra = collect_newline_marks(&self.marks, ops, &pool);
                self.marks.extend_from_iter(extra);
            } else {
                if has_nl_mark {
                    let extra = collect_newline_marks(&updated_marks, ops, &pool);
                    updated_marks.extend(extra);
                }
                self.marks.replace_if_changed(updated_marks);
            }
        }

        self.forget_display_maps();
        if !self.concealed.is_empty() {
            rebase_concealed(&mut self.concealed, ops);
        }
        if !self.replacements.is_empty() {
            rebase_replacements(&mut self.replacements, ops);
        }
        for op in ops.iter() {
            let shift = TransformShift { at: op.new_a, del: op.b - op.a, ins: op.s.len() };
            self.record_group_shift(shift.at, shift.del, shift.ins);
            shifts.push(shift);
        }
        self.cancel_composition();
    }

    fn splice_blocks_batch(
        &mut self,
        nl_ops: &[NewlineOp],
        old_lines: usize,
        new_lines: usize,
        any_added: bool,
        new_line_block: Option<Block>,
    ) {
        if self.blocks.is_empty() && (!any_added || new_line_block.is_none_or(|b| b == Block::Paragraph)) {
            if self.blocks.has_cache() {
                self.blocks.invalidate_cache();
            }
            return;
        }
        let sparse_work = nl_ops.len().saturating_mul(self.blocks.runs().len().saturating_add(nl_ops.len()));
        if sparse_work <= old_lines.max(new_lines) {
            for op in nl_ops.iter().rev() {
                let line_b = op.line_a + op.removed_lines;
                let merged = self.blocks.get(if op.takes_line_b { line_b } else { op.line_a });
                let next_blk = next_line_block_for(merged, new_line_block);
                self.blocks.splice_lines(op.line_a, line_b, merged, op.added_lines, next_blk);
            }
            return;
        }
        let runs = self.blocks.runs();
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
                s.1.resize(s.1.len() + op.added_lines, next_line_block_for(merged, new_line_block));
                merged
            },
        );
        state.1.reverse();
        self.blocks.set_dense(&state.1);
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
    pub(crate) fn multi_delete_to_end(&mut self, layout: Option<TextFlow<'_>>, paragraph: bool) {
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
        for (i, (p, (a, b))) in carets.into_iter().enumerate() {
            let range = if a != b { (a, b) } else { collapsed(self, a) };
            if range.0 < range.1 {
                any_delete = true;
            }
            edits.push((i, p, range, String::new()));
        }
        if !any_delete {
            return;
        }
        self.apply_multi_replace(edits, kind, None, false, EditOrigin::User);
    }

    /// Runs a navigation key (`Left`, `Right`, `Up`, `Down`, `Home`, `End`) independently on
    /// primary and every secondary caret, preserving each caret's vertical `column` goal, then
    /// merges any colliding carets.
    pub(crate) fn multi_navigate_on(&mut self, ev: &KeyEvent, layout: Option<TextFlow<'_>>, primary_col: Column, platform: KeyPlatform) {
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
