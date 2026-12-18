//! Code-editing key operations on [`TextEdit`]: tab indent/outdent and auto-indent on Enter.

use std::borrow::Cow;

use rune::{BudgetScope, Caret, InputBudget, Key, KeyEvent, TextEdit};

use super::brackets::{handle_auto_close_backspace, handle_auto_close_char};

/// Maximum column width accepted for [`IndentStyle::Spaces`].
const MAX_INDENT_SPACES: usize = 256;

/// Indentation inserted by `Tab` and auto-indent, and removed by `Shift+Tab`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum IndentStyle {
    /// Insert up to `n` ASCII spaces (clamped to `1..=256`; defaults to 4).
    Spaces(usize),
    /// Insert a literal tab character (`\t`), with `Shift+Tab` removing one tab or up to 4 spaces.
    Tabs,
}

impl Default for IndentStyle {
    fn default() -> Self {
        Self::Spaces(4)
    }
}

impl IndentStyle {
    /// Column width of one indentation stop (clamped to `1..=256`).
    pub const fn width(self) -> usize {
        match self {
            Self::Spaces(n) => {
                if n == 0 {
                    1
                } else if n > MAX_INDENT_SPACES {
                    MAX_INDENT_SPACES
                } else {
                    n
                }
            }
            Self::Tabs => 4,
        }
    }

    /// One indentation unit as a string.
    pub fn unit(self) -> Cow<'static, str> {
        match self {
            Self::Tabs => Cow::Borrowed("\t"),
            Self::Spaces(2) => Cow::Borrowed("  "),
            Self::Spaces(4) => Cow::Borrowed("    "),
            Self::Spaces(8) => Cow::Borrowed("        "),
            Self::Spaces(n) => Cow::Owned(" ".repeat(n.clamp(1, MAX_INDENT_SPACES))),
        }
    }
}

/// Editing behaviour flags applied by [`CodeEditor`](super::CodeEditor)'s key handler.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct EditOptions {
    pub(super) indent: IndentStyle,
    pub(super) indent_with_tab: bool,
    pub(super) handle_enter: bool,
    pub(super) auto_indent: bool,
    pub(super) auto_close_pairs: bool,
}

/// Handles code-editor keys (`Tab`, `Shift+Tab`, `Enter`, and opt-in auto-close pairs).
///
/// Returns `true` when the key was consumed. Never intercepts keys while an IME composition is
/// active or when command/control/alt modifiers are held.
pub(super) fn handle_code_key(edit: &mut TextEdit, ev: &KeyEvent, opts: EditOptions) -> bool {
    if edit.is_composing() || edit.is_secure() {
        return false;
    }
    let m = ev.mods;
    if m.cmd || m.ctrl || m.alt || m.logo {
        return false;
    }
    match &ev.key {
        Key::Tab if opts.indent_with_tab => {
            if m.shift {
                outdent_selection(edit, opts.indent);
            } else {
                indent_selection(edit, opts.indent);
            }
            true
        }
        Key::Enter if opts.handle_enter && !m.shift => {
            if opts.auto_indent {
                auto_indent_enter(edit, opts.indent);
            } else {
                snap_edit_carets_mid_crlf(edit);
                edit.insert("\n");
            }
            true
        }
        Key::Backspace if opts.auto_close_pairs && !m.shift => handle_auto_close_backspace(edit),
        Key::Text(s) if opts.auto_close_pairs => {
            let mut chars = s.chars();
            match (chars.next(), chars.next()) {
                (Some(ch), None) => handle_auto_close_char(edit, ch),
                _ => false,
            }
        }
        _ => false,
    }
}

/// Normalized caret/selection sorted in ascending document order with mid-CRLF offsets snapped.
#[derive(Clone, Copy, Debug)]
pub(super) struct SnappedCaret {
    pub(super) primary: bool,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) forward: bool,
}

impl SnappedCaret {
    #[inline]
    const fn to_caret(self, start: usize, end: usize) -> Caret {
        if self.forward { Caret::selection(start, end) } else { Caret::selection(end, start) }
    }
}

/// One non-overlapping replacement for a single caret, applied in reverse document order.
pub(super) struct CaretEdit {
    pub(super) primary: bool,
    pub(super) start: usize,
    pub(super) end: usize,
    pub(super) replacement: String,
    pub(super) new_anchor_rel: usize,
    pub(super) new_focus_rel: usize,
}

/// Snaps a byte offset sitting between `\r` and `\n` back onto `\r`.
#[inline]
pub(super) fn snap_mid_crlf(bytes: &[u8], at: usize) -> usize {
    if at > 0 && bytes.get(at - 1) == Some(&b'\r') && bytes.get(at) == Some(&b'\n') { at - 1 } else { at }
}

/// Snaps a caret or selection `(a, b)` (`a <= b`) off mid-CRLF boundaries without splitting `\r\n`.
/// Non-empty selections widen their end past `\n`, matching `rune-edit`'s multi-caret erase rules.
#[inline]
pub(super) fn snap_range_mid_crlf(bytes: &[u8], a: usize, b: usize) -> (usize, usize) {
    let start = snap_mid_crlf(bytes, a);
    let end = if a == b {
        start
    } else if snap_mid_crlf(bytes, b) < b {
        b + 1
    } else {
        b
    };
    (start, end)
}

#[inline]
fn ranges_overlap((a1, b1): (usize, usize), (a2, b2): (usize, usize)) -> bool {
    if a1 == b1 && a2 == b2 {
        a1 == a2
    } else if a1 < b1 && a2 < b2 {
        a2 < b1
    } else {
        a2 <= b1
    }
}

/// Returns all active carets sorted in ascending document order, snapped off mid-CRLF boundaries,
/// and merged whenever snapping causes them to collide, along with whether any endpoint moved.
/// Caller must call `edit.sync_invariants()`.
pub(super) fn sorted_snapped_carets_checked(edit: &TextEdit) -> (Vec<SnappedCaret>, bool) {
    let bytes = edit.text.as_bytes();
    let mut snapped = false;
    let mut entries: Vec<SnappedCaret> = edit
        .carets()
        .into_iter()
        .enumerate()
        .map(|(idx, c)| {
            let (raw_a, raw_b) = c.range();
            let (start, end) = snap_range_mid_crlf(bytes, raw_a, raw_b);
            if (start, end) != (raw_a, raw_b) {
                snapped = true;
            }
            SnappedCaret { primary: idx == 0, start, end, forward: c.focus >= c.anchor }
        })
        .collect();
    rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| (a.start, a.end, !a.primary) < (b.start, b.end, !b.primary));
    let mut merged: Vec<SnappedCaret> = Vec::with_capacity(entries.len());
    for cur in entries {
        if let Some(prev) = merged.last_mut()
            && ranges_overlap((prev.start, prev.end), (cur.start, cur.end))
        {
            prev.start = prev.start.min(cur.start);
            prev.end = prev.end.max(cur.end);
            if cur.primary {
                prev.primary = true;
                prev.forward = cur.forward;
            }
        } else {
            merged.push(cur);
        }
    }
    (merged, snapped)
}

fn sorted_snapped_carets(edit: &TextEdit) -> Vec<SnappedCaret> {
    sorted_snapped_carets_checked(edit).0
}

/// Installs pre-snapped carets onto `edit`, preserving primary selection and direction.
pub(super) fn set_snapped_carets(edit: &mut TextEdit, entries: &[SnappedCaret]) {
    let mut primary = None;
    let mut secondary = Vec::with_capacity(entries.len().saturating_sub(1));
    for e in entries {
        let c = e.to_caret(e.start, e.end);
        if e.primary {
            primary = Some(c);
        } else {
            secondary.push(c);
        }
    }
    let primary = primary.unwrap_or_else(|| Caret::selection(edit.anchor, edit.focus));
    edit.set_carets(primary, secondary);
}

/// Snaps primary and secondary carets off mid-CRLF (`\r|\n`) boundaries without rewriting carets
/// (or clearing column/affinity) when every caret is already outside `\r\n`.
pub(super) fn snap_edit_carets_mid_crlf(edit: &mut TextEdit) {
    edit.sync_invariants();
    if !edit.has_extra_carets() {
        let (orig_a, orig_b) = edit.range();
        let (a, b) = snap_range_mid_crlf(edit.text.as_bytes(), orig_a, orig_b);
        if (a, b) != (orig_a, orig_b) {
            if edit.focus >= edit.anchor { edit.set_selection(a, b) } else { edit.set_selection(b, a) };
        }
        return;
    }
    let (entries, snapped) = sorted_snapped_carets_checked(edit);
    if snapped {
        set_snapped_carets(edit, &entries);
    }
}

#[inline]
fn active_programmatic_budget(edit: &TextEdit) -> Option<InputBudget> {
    edit.input_budget().filter(|b| b.scope() == BudgetScope::AllEdits)
}

/// Returns `true` when replacing each ascending, non-overlapping `(start, end)` range in
/// `edit.text` with `repl` stays within `edit`'s active programmatic [`InputBudget`] (using the
/// exact `LengthUnit` enforced by `TextEdit::insert`). Pure deletions always fit.
pub(super) fn replacements_fit_budget<'a>(
    edit: &TextEdit,
    replacements: impl IntoIterator<Item = (usize, usize, &'a str)>,
) -> bool {
    let Some(budget) = active_programmatic_budget(edit) else {
        return true;
    };
    let text = &edit.text;
    let mut kept_bytes = text.len();
    let mut ins_bytes = 0usize;
    let mut any_insert = false;
    let mut items = Vec::new();
    for (start, end, repl) in replacements {
        kept_bytes = kept_bytes.saturating_sub(end - start);
        if !repl.is_empty() {
            any_insert = true;
            ins_bytes = ins_bytes.saturating_add(repl.len());
        }
        items.push((start, end, repl));
    }
    if !any_insert || kept_bytes.saturating_add(ins_bytes) <= budget.max() {
        return true;
    }
    let mut total = 0usize;
    let mut cursor = 0usize;
    for (start, end, repl) in items {
        total = total.saturating_add(budget.measure(&text[cursor..start]));
        total = total.saturating_add(budget.measure(repl));
        cursor = end;
        if total > budget.max() {
            return false;
        }
    }
    total.saturating_add(budget.measure(&text[cursor..])) <= budget.max()
}

/// Applies ascending, non-overlapping [`CaretEdit`]s in reverse document order as one undo group
/// (or updates carets directly when `any_text_change` is `false`), shifting every caret by the
/// actual inserted/removed byte deltas of earlier edits.
///
/// Returns `false` without mutating text or carets if the combined replacement would exceed
/// `edit`'s active programmatic [`InputBudget`], avoiding mid-replacement truncation.
pub(super) fn apply_caret_edits(edit: &mut TextEdit, edits: &[CaretEdit], any_text_change: bool) -> bool {
    if edits.is_empty() {
        return true;
    }
    if !any_text_change {
        let mut primary = None;
        let mut secondary = Vec::with_capacity(edits.len().saturating_sub(1));
        for e in edits {
            let c = Caret::selection(e.start + e.new_anchor_rel, e.start + e.new_focus_rel);
            if e.primary {
                primary = Some(c);
            } else {
                secondary.push(c);
            }
        }
        let primary = primary.unwrap_or_else(|| Caret::selection(edit.anchor, edit.focus));
        edit.set_carets(primary, secondary);
        return true;
    }
    if !replacements_fit_budget(edit, edits.iter().map(|e| (e.start, e.end, e.replacement.as_str()))) {
        return false;
    }
    // The combined final length is already verified against the active programmatic budget; suspend
    // it while splicing in reverse order so a later-index growing edit (or shrinking edit on an
    // initially-over-budget buffer) is not truncated before earlier-index deletions run.
    let saved_budget = active_programmatic_budget(edit).filter(|_| edits.iter().any(|e| !e.replacement.is_empty()));
    struct RestoreBudget<'a>(&'a mut TextEdit, Option<InputBudget>);
    impl Drop for RestoreBudget<'_> {
        fn drop(&mut self) {
            if self.1.is_some() {
                self.0.set_input_budget(self.1);
            }
        }
    }

    let n = edits.len();
    let mut raw = vec![(0usize, 0usize); n];
    let mut deltas = vec![0isize; n];
    edit.undo_group(|tx| {
        let guard = RestoreBudget(tx, saved_budget);
        if saved_budget.is_some() {
            guard.0.set_input_budget(None);
        }
        for (i, e) in edits.iter().enumerate().rev() {
            if e.start == e.end && e.replacement.is_empty() {
                raw[i] = (e.start + e.new_anchor_rel, e.start + e.new_focus_rel);
                continue;
            }
            let before_len = guard.0.text.len();
            guard.0.set_selection(e.start, e.end);
            let (sel_a, sel_b) = guard.0.range();
            guard.0.insert(&e.replacement);
            let after_len = guard.0.text.len();
            deltas[i] = after_len as isize - before_len as isize;
            let inserted = after_len.saturating_add(sel_b - sel_a).saturating_sub(before_len);
            raw[i] = (sel_a + e.new_anchor_rel.min(inserted), sel_a + e.new_focus_rel.min(inserted));
        }
        drop(guard);
        let mut primary = None;
        let mut secondary = Vec::with_capacity(n.saturating_sub(1));
        let mut shift = 0isize;
        for i in 0..n {
            let (ra, rf) = raw[i];
            let c = Caret::selection(ra.saturating_add_signed(shift), rf.saturating_add_signed(shift));
            if edits[i].primary {
                primary = Some(c);
            } else {
                secondary.push(c);
            }
            shift += deltas[i];
        }
        let primary = primary.unwrap_or_else(|| Caret::selection(tx.anchor, tx.focus));
        tx.set_carets(primary, secondary);
    });
    true
}

/// Indents the caret to the next tab stop (when every caret is collapsed on a distinct line) or
/// indents every unique line touched by the active carets/selections once. Wrapped in one undo
/// group.
pub fn indent_selection(edit: &mut TextEdit, style: IndentStyle) -> bool {
    edit.sync_invariants();
    let (orig_a, orig_b) = edit.range();
    if !edit.has_extra_carets() && orig_a == orig_b {
        let a = snap_mid_crlf(edit.text.as_bytes(), orig_a);
        let insert = single_caret_indent(&edit.text, a, style);
        if !replacements_fit_budget(edit, [(a, a, insert.as_ref())]) {
            return false;
        }
        edit.undo_group(|e| {
            if a != orig_a {
                e.set_caret(a);
            }
            e.insert(&insert);
        });
        return true;
    }

    let entries = sorted_snapped_carets(edit);
    let any_selection = entries.iter().any(|e| e.start < e.end);
    let (runs, shared_line) = touched_line_runs(&edit.text, &entries);
    if !any_selection && !shared_line {
        let plan: Vec<CaretEdit> = entries
            .iter()
            .map(|e| {
                let insert = single_caret_indent(&edit.text, e.start, style).into_owned();
                let len = insert.len();
                CaretEdit {
                    primary: e.primary,
                    start: e.start,
                    end: e.start,
                    replacement: insert,
                    new_anchor_rel: len,
                    new_focus_rel: len,
                }
            })
            .collect();
        return apply_caret_edits(edit, &plan, true);
    }

    let unit = style.unit();
    let ulen = unit.len();
    let mut line_starts = Vec::new();
    let mut patches: Vec<(usize, usize, String)> = Vec::with_capacity(runs.len());
    for (block_start, block_end) in runs {
        let slice = &edit.text[block_start..block_end];
        let lines = slice.bytes().filter(|&b| b == b'\n').count() + 1;
        let mut out = String::with_capacity(slice.len().saturating_add(lines.saturating_mul(ulen)));
        let mut offset = block_start;
        for (idx, line) in slice.split('\n').enumerate() {
            if idx > 0 {
                out.push('\n');
            }
            line_starts.push(offset);
            out.push_str(&unit);
            out.push_str(line);
            offset += line.len() + 1;
        }
        patches.push((block_start, block_end, out));
    }

    if !replacements_fit_budget(edit, patches.iter().map(|(s, e, out)| (*s, *e, out.as_str()))) {
        return false;
    }
    edit.undo_group(|tx| {
        for (block_start, block_end, out) in patches.iter().rev() {
            tx.set_selection(*block_start, *block_end);
            tx.insert(out);
        }
        let mut primary = None;
        let mut secondary = Vec::with_capacity(entries.len().saturating_sub(1));
        for e in &entries {
            // Preserve a non-empty selection starting at column 0; shift collapsed carets and
            // interior selection endpoints along with their line's text.
            let (new_a, new_b) = if e.start == e.end {
                let shift = line_starts.partition_point(|&ls| ls <= e.start).saturating_mul(ulen);
                let pos = e.start.saturating_add(shift);
                (pos, pos)
            } else {
                let shift_a = line_starts.partition_point(|&ls| ls < e.start).saturating_mul(ulen);
                let shift_b = line_starts.partition_point(|&ls| ls < e.end).saturating_mul(ulen);
                (e.start.saturating_add(shift_a), e.end.saturating_add(shift_b))
            };
            let c = e.to_caret(new_a, new_b);
            if e.primary {
                primary = Some(c);
            } else {
                secondary.push(c);
            }
        }
        let primary = primary.unwrap_or_else(|| Caret::selection(tx.anchor, tx.focus));
        tx.set_carets(primary, secondary);
    });
    true
}

/// Outdents every unique line touched by the active carets/selections once by removing one leading
/// tab or up to `style.width()` leading spaces. Returns `true` if any byte was removed.
pub fn outdent_selection(edit: &mut TextEdit, style: IndentStyle) -> bool {
    edit.sync_invariants();
    let entries = sorted_snapped_carets(edit);
    let (runs, _) = touched_line_runs(&edit.text, &entries);
    let max_spaces = style.width();

    let mut removals: Vec<(usize, usize, usize)> = Vec::new();
    let mut total_removed = 0usize;
    for (block_start, block_end) in runs {
        let mut offset = block_start;
        for line in edit.text[block_start..block_end].split('\n') {
            let rm = leading_outdent_bytes(line, max_spaces);
            if rm > 0 {
                removals.push((offset, rm, total_removed));
                total_removed += rm;
            }
            offset += line.len() + 1;
        }
    }

    if total_removed == 0 {
        return false;
    }
    // Delete only each line's removed leading whitespace via empty inserts so outdent never calls
    // `insert` with non-empty text (preventing intermediate `InputBudget` truncation on an
    // already-over-budget buffer).
    edit.undo_group(|tx| {
        for &(offset, rm, _) in removals.iter().rev() {
            tx.set_selection(offset, offset + rm);
            tx.insert("");
        }
        let mut primary = None;
        let mut secondary = Vec::with_capacity(entries.len().saturating_sub(1));
        for e in &entries {
            let new_a = shift_after_outdent(&removals, e.start);
            let new_b = if e.start == e.end { new_a } else { shift_after_outdent(&removals, e.end) };
            let c = e.to_caret(new_a, new_b);
            if e.primary {
                primary = Some(c);
            } else {
                secondary.push(c);
            }
        }
        let primary = primary.unwrap_or_else(|| Caret::selection(tx.anchor, tx.focus));
        tx.set_carets(primary, secondary);
    });
    true
}

/// Inserts a newline at every active caret preserving each line's leading whitespace, adding one
/// indent level after an opening delimiter (`{`, `(`, `[`, `:`), and splitting an adjacent
/// bracket pair (`{|}`, `[|]`, `(|)`) onto its own indented line. Preserves `\r\n` endings
/// without splitting CRLF pairs.
pub fn auto_indent_enter(edit: &mut TextEdit, style: IndentStyle) {
    edit.sync_invariants();
    let unit = style.unit();
    if !edit.has_extra_carets() {
        let (orig_a, orig_b) = edit.range();
        let (a, b) = snap_range_mid_crlf(edit.text.as_bytes(), orig_a, orig_b);
        let plan = plan_auto_indent_enter(&edit.text, a, b, true, &unit);
        if !replacements_fit_budget(edit, [(a, b, plan.replacement.as_str())]) {
            return;
        }
        edit.undo_group(|e| {
            if (a, b) != (orig_a, orig_b) {
                e.set_selection(a, b);
            }
            let before_len = e.text.len();
            let (sel_a, sel_b) = e.range();
            e.insert(&plan.replacement);
            if plan.new_focus_rel != plan.replacement.len() {
                let inserted = e.text.len().saturating_add(sel_b - sel_a).saturating_sub(before_len);
                e.set_caret(sel_a + plan.new_focus_rel.min(inserted));
            }
        });
        return;
    }

    let entries = sorted_snapped_carets(edit);
    let plan: Vec<CaretEdit> =
        entries.iter().map(|e| plan_auto_indent_enter(&edit.text, e.start, e.end, e.primary, &unit)).collect();
    let _ = apply_caret_edits(edit, &plan, true);
}

fn plan_auto_indent_enter(text: &str, a: usize, b: usize, primary: bool, unit: &str) -> CaretEdit {
    let bytes = text.as_bytes();
    let a_line_start = line_start_of(text, a);
    let a_line_end = line_end_of(text, a);
    let prefix = &text[a_line_start..a];
    let indent_len = prefix.bytes().take_while(|&byte| byte == b' ' || byte == b'\t').count();
    let indent = &prefix[..indent_len];
    let before_last = prefix.trim_end_matches([' ', '\t']).chars().next_back();
    let b_line_start = if b <= a_line_end { a_line_start } else { line_start_of(text, b) };
    let b_line_end = if b <= a_line_end { a_line_end } else { line_end_of(text, b) };
    let b_content_end = strip_cr_before_lf(bytes, b_line_start, b_line_end);
    let after_first = text[b.min(b_content_end)..b_content_end].trim_start_matches([' ', '\t']).chars().next();
    let eol = line_eol(bytes, a_line_start, a_line_end);

    let splits_pair = matches!(
        (before_last, after_first),
        (Some('{'), Some('}')) | (Some('['), Some(']')) | (Some('('), Some(')'))
    );
    let opens_block = matches!(before_last, Some('{' | '(' | '[' | ':'));

    let (replacement, caret_rel) = if splits_pair {
        let mut insert = String::with_capacity(eol.len() * 2 + indent_len * 2 + unit.len());
        insert.push_str(eol);
        insert.push_str(indent);
        insert.push_str(unit);
        insert.push_str(eol);
        insert.push_str(indent);
        (insert, eol.len() + indent_len + unit.len())
    } else if opens_block {
        let mut insert = String::with_capacity(eol.len() + indent_len + unit.len());
        insert.push_str(eol);
        insert.push_str(indent);
        insert.push_str(unit);
        let len = insert.len();
        (insert, len)
    } else if indent.is_empty() {
        (eol.to_owned(), eol.len())
    } else {
        let mut insert = String::with_capacity(eol.len() + indent_len);
        insert.push_str(eol);
        insert.push_str(indent);
        let len = insert.len();
        (insert, len)
    };

    CaretEdit { primary, start: a, end: b, replacement, new_anchor_rel: caret_rel, new_focus_rel: caret_rel }
}

fn single_caret_indent(text: &str, caret: usize, style: IndentStyle) -> Cow<'static, str> {
    match style {
        IndentStyle::Tabs => Cow::Borrowed("\t"),
        IndentStyle::Spaces(raw) => {
            let tab_w = raw.clamp(1, MAX_INDENT_SPACES);
            let line_start = line_start_of(text, caret);
            let mut col = 0usize;
            for c in text[line_start..caret].chars() {
                if c == '\t' {
                    col = col.saturating_add(tab_w - (col % tab_w));
                } else {
                    col = col.saturating_add(1);
                }
            }
            let spaces = tab_w - (col % tab_w);
            IndentStyle::Spaces(spaces).unit()
        }
    }
}

#[inline]
fn line_start_of(text: &str, pos: usize) -> usize {
    text[..pos].rfind('\n').map_or(0, |i| i + 1)
}

#[inline]
fn line_end_of(text: &str, pos: usize) -> usize {
    text[pos..].find('\n').map_or(text.len(), |i| pos + i)
}

#[inline]
fn strip_cr_before_lf(bytes: &[u8], line_start: usize, line_end: usize) -> usize {
    if line_end > line_start && bytes.get(line_end) == Some(&b'\n') && bytes[line_end - 1] == b'\r' {
        line_end - 1
    } else {
        line_end
    }
}

#[inline]
fn line_eol(bytes: &[u8], line_start: usize, line_end: usize) -> &'static str {
    if bytes.get(line_end) == Some(&b'\n') {
        if line_end > line_start && bytes[line_end - 1] == b'\r' { "\r\n" } else { "\n" }
    } else if line_start >= 2 && bytes[line_start - 2] == b'\r' && bytes[line_start - 1] == b'\n' {
        "\r\n"
    } else {
        "\n"
    }
}

#[inline]
fn selection_last_byte(bytes: &[u8], a: usize, b: usize) -> usize {
    if b > a && bytes.get(b - 1) == Some(&b'\n') { b - 1 } else { b }
}

/// Merges the `(first_line_start, last_line_end)` byte blocks touched by ascending carets whenever
/// they overlap or are separated by a single `\n`, returning whether any two carets share a line.
fn touched_line_runs(text: &str, entries: &[SnappedCaret]) -> (Vec<(usize, usize)>, bool) {
    let bytes = text.as_bytes();
    let mut runs: Vec<(usize, usize)> = Vec::with_capacity(entries.len());
    let mut shared_line = false;
    for e in entries {
        let first_start = line_start_of(text, e.start);
        let last_end = line_end_of(text, selection_last_byte(bytes, e.start, e.end));
        if let Some(prev) = runs.last_mut()
            && first_start <= prev.1.saturating_add(1)
        {
            if first_start <= prev.1 {
                shared_line = true;
            }
            prev.1 = prev.1.max(last_end);
        } else {
            runs.push((first_start, last_end));
        }
    }
    (runs, shared_line)
}

#[inline]
fn shift_after_outdent(removals: &[(usize, usize, usize)], pos: usize) -> usize {
    let idx = removals.partition_point(|&(line_start, _, _)| line_start < pos);
    if idx == 0 {
        return pos;
    }
    let (line_start, rm, prefix_before) = removals[idx - 1];
    pos - prefix_before - rm.min(pos - line_start)
}

fn leading_outdent_bytes(line: &str, max_spaces: usize) -> usize {
    let bytes = line.as_bytes();
    if bytes.first() == Some(&b'\t') {
        return 1;
    }
    bytes.iter().take(max_spaces).take_while(|&&b| b == b' ').count()
}
