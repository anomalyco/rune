//! Word changes on a pair of lines matching `@pierre/diffs` `word-line` mode
//! (`renderDiffWithHighlighter.js:176-190`, `lineDiffType: "word-line"`,
//! `maxLineDiffLength: 1000`). Uses jsdiff's `diffWordsWithSpace` (`diff` 9.0.0,
//! `libesm/diff/word.js:267-281` over `libesm/diff/base.js`), returning one enclosing byte range
//! per side from its first changed word to its last (`pushWordLineDecorations`,
//! `renderDiffWithHighlighter.js:146-175`), so `"MAX_RETRIES = 3"` against `"MAX_ATTEMPTS = 5"`
//! produces one range covering the unchanged `" = "` between them.

use std::num::NonZeroU32;
use std::ops::Range;

/// Lines longer than this (in UTF-16 units, as JavaScript counts) get no word changes.
const MAX_LINE_DIFF_LENGTH: usize = 1000;

/// The byte range of `old` and of `new` that differs, each from its first changed word to its
/// last; `None` on a side where nothing was removed or added, or when either line exceeds 1,000
/// UTF-16 code units.
pub fn word_diff(old: &str, new: &str) -> (Option<Range<usize>>, Option<Range<usize>>) {
    // Every UTF-8 codepoint uses at least as many bytes as UTF-16 code units, so lines within
    // `MAX_LINE_DIFF_LENGTH` bytes never exceed the UTF-16 limit.
    let too_long = |s: &str| {
        s.len() > MAX_LINE_DIFF_LENGTH
            && s.encode_utf16().take(MAX_LINE_DIFF_LENGTH + 1).count() > MAX_LINE_DIFF_LENGTH
    };
    if too_long(old) || too_long(new) {
        return (None, None);
    }
    let (ta, tb) = (tokens(old), tokens(new));
    let sa: Vec<&str> = ta.iter().map(|r| &old[r.clone()]).collect();
    let sb: Vec<&str> = tb.iter().map(|r| &new[r.clone()]).collect();
    let (mut a, mut b) = (0, 0);
    let (mut ra, mut rb): (Option<Range<usize>>, Option<Range<usize>>) = (None, None);
    let span = |r: &mut Option<Range<usize>>, toks: &[Range<usize>], from: usize, to: usize| {
        let (start, end) = (toks[from].start, toks[to - 1].end);
        *r = Some(r.as_ref().map_or(start, |r| r.start)..end);
    };
    for c in diff(&sa, &sb) {
        let count = c.count as usize;
        match c.edit {
            Edit::Removed => {
                span(&mut ra, &ta, a, a + count);
                a += count;
            }
            Edit::Added => {
                span(&mut rb, &tb, b, b + count);
                b += count;
            }
            Edit::Kept => {
                a += count;
                b += count;
            }
        }
    }
    (ra, rb)
}

/// Maximum `old_tokens * new_tokens` product passed to multi-token Myers/LCS diffing inside
/// [`word_diff_ranges`]; inputs beyond this budget fall back to a single prefix/suffix-trimmed
/// enclosing byte range per side so huge lines stay `O(N)` with no quadratic allocation.
const MAX_WORD_DIFF_CELLS: usize = 65_536;

fn trimmed_enclosing_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    let mut prefix = 0usize;
    for (a, b) in old.chars().zip(new.chars()) {
        if a != b {
            break;
        }
        prefix += a.len_utf8();
    }
    let old_rem = &old[prefix..];
    let new_rem = &new[prefix..];
    let mut suffix = 0usize;
    for (a, b) in old_rem.chars().rev().zip(new_rem.chars().rev()) {
        if a != b {
            break;
        }
        suffix += a.len_utf8();
    }
    let old_end = old.len() - suffix;
    let new_end = new.len() - suffix;
    let ra = if prefix < old_end { vec![prefix..old_end] } else { Vec::new() };
    let rb = if prefix < new_end { vec![prefix..new_end] } else { Vec::new() };
    (ra, rb)
}

/// Distinct, coalesced changed UTF-8 byte ranges for `old` and `new` using multi-token shortest
/// edit script (LCS dual) over the same word tokenizer as [`word_diff`].
///
/// Unlike [`word_diff`] (which returns a single enclosing range per side), unchanged tokens between
/// edits stay unhighlighted. Lines exceeding [`MAX_LINE_DIFF_LENGTH`] UTF-16 code units or
/// [`MAX_WORD_DIFF_CELLS`] token-pair cells fall back to a single char-boundary prefix/suffix
/// trimmed range per side in linear time and memory.
pub fn word_diff_ranges(old: &str, new: &str) -> (Vec<Range<usize>>, Vec<Range<usize>>) {
    if old == new {
        return (Vec::new(), Vec::new());
    }
    let too_long = |s: &str| {
        s.len() > MAX_LINE_DIFF_LENGTH
            && s.encode_utf16().take(MAX_LINE_DIFF_LENGTH + 1).count() > MAX_LINE_DIFF_LENGTH
    };
    if too_long(old) || too_long(new) {
        return trimmed_enclosing_ranges(old, new);
    }
    let (ta, tb) = (tokens(old), tokens(new));
    let mut pre = 0usize;
    let min_len = ta.len().min(tb.len());
    while pre < min_len && old[ta[pre].clone()] == new[tb[pre].clone()] {
        pre += 1;
    }
    let mut suf = 0usize;
    while pre + suf < min_len
        && old[ta[ta.len() - 1 - suf].clone()] == new[tb[tb.len() - 1 - suf].clone()]
    {
        suf += 1;
    }
    let ta_mid = &ta[pre..ta.len() - suf];
    let tb_mid = &tb[pre..tb.len() - suf];
    if ta_mid.is_empty() && tb_mid.is_empty() {
        return (Vec::new(), Vec::new());
    }
    if ta_mid.len().saturating_mul(tb_mid.len()) > MAX_WORD_DIFF_CELLS {
        let ra = ta_mid.first().map(|f| vec![f.start..ta_mid[ta_mid.len() - 1].end]).unwrap_or_default();
        let rb = tb_mid.first().map(|f| vec![f.start..tb_mid[tb_mid.len() - 1].end]).unwrap_or_default();
        return (ra, rb);
    }
    let sa: Vec<&str> = ta_mid.iter().map(|r| &old[r.clone()]).collect();
    let sb: Vec<&str> = tb_mid.iter().map(|r| &new[r.clone()]).collect();
    let (mut a, mut b) = (0usize, 0usize);
    let (mut ra, mut rb): (Vec<Range<usize>>, Vec<Range<usize>>) = (Vec::new(), Vec::new());
    let push_span = |out: &mut Vec<Range<usize>>, toks: &[Range<usize>], from: usize, to: usize| {
        let (start, end) = (toks[from].start, toks[to - 1].end);
        if let Some(last) = out.last_mut()
            && last.end == start
        {
            last.end = end;
        } else {
            out.push(start..end);
        }
    };
    for c in diff(&sa, &sb) {
        let count = c.count as usize;
        match c.edit {
            Edit::Removed => {
                push_span(&mut ra, ta_mid, a, a + count);
                a += count;
            }
            Edit::Added => {
                push_span(&mut rb, tb_mid, b, b + count);
                b += count;
            }
            Edit::Kept => {
                a += count;
                b += count;
            }
        }
    }
    (ra, rb)
}

/// JavaScript's `\s`: WhiteSpace and LineTerminator (`U+FEFF` included, `U+0085` excluded).
pub(super) fn js_space(c: char) -> bool {
    matches!(
        c,
        '\t' | '\n' | '\u{B}' | '\u{C}' | '\r' | ' ' | '\u{A0}' | '\u{1680}' | '\u{2000}'
            ..='\u{200A}'
                | '\u{2028}'
                | '\u{2029}'
                | '\u{202F}'
                | '\u{205F}'
                | '\u{3000}'
                | '\u{FEFF}'
    )
}

/// jsdiff's `WordsWithSpaceDiff.tokenize` (`word.js:268-276`): a line break, a run of word
/// characters, a run of other whitespace, or any other single character.
fn tokens(s: &str) -> Vec<Range<usize>> {
    #[derive(PartialEq, Clone, Copy)]
    enum K {
        Word,
        Space,
    }
    let kind = |c: char| {
        if word_char(c) {
            Some(K::Word)
        } else if js_space(c) && c != '\n' && c != '\r' {
            Some(K::Space)
        } else {
            None
        }
    };
    let mut out: Vec<Range<usize>> = Vec::with_capacity((s.len() / 4).max(4));
    let mut prev = None;
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        let k = kind(c);
        let end = i + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|&(_, n)| n == '\n') {
            chars.next();
            out.push(i..end + 1);
            prev = None;
            continue;
        }
        match out.last_mut() {
            Some(last) if k.is_some() && prev == k => last.end = end,
            _ => out.push(i..end),
        }
        prev = k;
    }
    out
}

/// jsdiff's `extendedWordChars` (`word.js:23`).
fn word_char(c: char) -> bool {
    matches!(
        c,
        'a'..='z'
            | 'A'..='Z'
            | '0'..='9'
            | '_'
            | '\u{AD}'
            | '\u{C0}'..='\u{D6}'
            | '\u{D8}'..='\u{F6}'
            | '\u{F8}'..='\u{2C6}'
            | '\u{2C8}'..='\u{2D7}'
            | '\u{2DE}'..='\u{2FF}'
            | '\u{1E00}'..='\u{1EFF}'
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Edit {
    Kept,
    Added,
    Removed,
}

/// A run of tokens one edit covers.
#[derive(Clone, Copy)]
struct Component {
    count: u32,
    edit: Edit,
}

/// A component in the shared list paths grow from, linked to the one before it (1-based index).
struct Node {
    c: Component,
    prev: Option<NonZeroU32>,
}

/// How far along a diagonal a path has reached, and its last component (1-based index).
#[derive(Clone, Copy)]
struct Path {
    old_pos: i32,
    last: Option<NonZeroU32>,
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Component>() <= 8);
    assert!(std::mem::size_of::<Node>() <= 12);
    assert!(std::mem::size_of::<Path>() <= 8);
    assert!(std::mem::size_of::<Option<Path>>() <= 12);
};

/// jsdiff's `Diff.diffWithOptionsObj` (`base.js:20-133`) without its time and edit limits:
/// Myers' greedy search that branches from the path furthest along the old side, preferring a
/// removal when both reach as far, and stops considering diagonals past the edit graph's edges.
fn diff(old: &[&str], new: &[&str]) -> Vec<Component> {
    let (old_len, new_len) = (old.len() as i32, new.len() as i32);
    let mut nodes: Vec<Node> = Vec::with_capacity(old.len() + new.len() + 1);
    let off = old_len + new_len + 1;
    let mut best: Vec<Option<Path>> = vec![None; (2 * off + 1) as usize];
    let at = |d: i32| (d + off) as usize;
    let mut first = Path {
        old_pos: -1,
        last: None,
    };
    let new_pos = extract_common(&mut first, &mut nodes, old, new, 0);
    if first.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
        return build(&nodes, first.last);
    }
    best[at(0)] = Some(first);
    let (mut min_d, mut max_d) = (i32::MIN, i32::MAX);
    for edit_len in 1..=old_len + new_len {
        let mut d = min_d.max(-edit_len);
        while d <= max_d.min(edit_len) {
            let remove = best[at(d - 1)].take();
            let add = best[at(d + 1)];
            let can_add = add.is_some_and(|p| (0..new_len).contains(&(p.old_pos - d)));
            let can_remove = remove.is_some_and(|p| p.old_pos + 1 < old_len);
            let mut base = match (add, remove) {
                (Some(a), r)
                    if can_add && (!can_remove || r.is_some_and(|r| r.old_pos < a.old_pos)) =>
                {
                    add_to_path(&mut nodes, a, Edit::Added, 0)
                }
                (_, Some(r)) if can_remove => add_to_path(&mut nodes, r, Edit::Removed, 1),
                _ => {
                    best[at(d)] = None;
                    d += 2;
                    continue;
                }
            };
            let new_pos = extract_common(&mut base, &mut nodes, old, new, d);
            if base.old_pos + 1 >= old_len && new_pos + 1 >= new_len {
                return build(&nodes, base.last);
            }
            best[at(d)] = Some(base);
            if base.old_pos + 1 >= old_len {
                max_d = max_d.min(d - 1);
            }
            if new_pos + 1 >= new_len {
                min_d = min_d.max(d + 1);
            }
            d += 2;
        }
    }
    Vec::new()
}

/// `base.js:134-147`: one more token added or removed, extending the last component when it is
/// the same edit.
fn add_to_path(nodes: &mut Vec<Node>, path: Path, edit: Edit, old_inc: i32) -> Path {
    let node = match path.last.map(|i| &nodes[i.get() as usize - 1]) {
        Some(last) if last.c.edit == edit => Node {
            c: Component {
                count: last.c.count + 1,
                edit,
            },
            prev: last.prev,
        },
        _ => Node {
            c: Component { count: 1, edit },
            prev: path.last,
        },
    };
    nodes.push(node);
    Path {
        old_pos: path.old_pos + old_inc,
        last: NonZeroU32::new(nodes.len() as u32),
    }
}

/// `base.js:148-166`: follows the diagonal while the tokens match, and returns the new side's
/// position.
fn extract_common(
    path: &mut Path,
    nodes: &mut Vec<Node>,
    old: &[&str],
    new: &[&str],
    d: i32,
) -> i32 {
    let (old_len, new_len) = (old.len() as i32, new.len() as i32);
    let mut old_pos = path.old_pos;
    let mut new_pos = old_pos - d;
    let mut common = 0u32;
    while new_pos + 1 < new_len
        && old_pos + 1 < old_len
        && old[(old_pos + 1) as usize] == new[(new_pos + 1) as usize]
    {
        new_pos += 1;
        old_pos += 1;
        common += 1;
    }
    if common > 0 {
        nodes.push(Node {
            c: Component {
                count: common,
                edit: Edit::Kept,
            },
            prev: path.last,
        });
        path.last = NonZeroU32::new(nodes.len() as u32);
    }
    path.old_pos = old_pos;
    new_pos
}

/// The components from the first to `last` (`base.js:197-213`).
fn build(nodes: &[Node], mut last: Option<NonZeroU32>) -> Vec<Component> {
    let mut out = Vec::new();
    while let Some(i) = last {
        let node = &nodes[i.get() as usize - 1];
        out.push(node.c);
        last = node.prev;
    }
    out.reverse();
    out
}
