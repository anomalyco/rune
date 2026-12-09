//! Computing and folding [`Hunk`] slices from [`Source`] texts via linear-space Myers diffing.

use std::collections::HashMap;
use std::ops::Range;
use std::sync::Arc;

use super::model::{DiffOptions, FileDiff, Hunk, Line, LineKind, Side, Source, Sources};
use super::myers::{self, Op};
use super::pairs;

impl FileDiff {
    /// A diff whose one hunk holds the whole file, as a patch made with full context does,
    /// folded as a diff of the two texts is: the hunk splits around its changes with `context`
    /// unchanged lines each side, and the texts it holds stay with the diff, so every folded
    /// range can be expanded. The lines pair as they did in the patch. A diff of any other shape
    /// (more than one hunk, or one that starts past the first line) comes back as it was.
    pub fn fold(mut self, context: u32) -> FileDiff {
        let [h] = self.hunks.as_slice() else {
            return self;
        };
        if self.binary || h.first(Side::Old) > 1 || h.first(Side::New) > 1 {
            return self;
        }
        let build_text = |side: Side| {
            let kept = |l: &&Line| {
                l.kind == LineKind::Context
                    || l.kind
                        == if side == Side::Old {
                            LineKind::Removed
                        } else {
                            LineKind::Added
                        }
            };
            h.lines.iter().filter(kept).fold(String::new(), |mut s, l| {
                s.push_str(&l.text);
                if !l.no_newline {
                    s.push('\n');
                }
                s
            })
        };
        let old = Arc::new(Source::from_string(build_text(Side::Old)));
        let new = Arc::new(Source::from_string(build_text(Side::New)));
        let lines = std::mem::take(&mut self.hunks)
            .pop()
            .map(|h| h.lines)
            .unwrap_or_default();
        let last_idx = lines.len().saturating_sub(1);
        let ranges = lines
            .iter()
            .enumerate()
            .filter(|(_, l)| l.kind != LineKind::Context)
            .fold(Vec::<(usize, usize)>::new(), |mut out, (i, _)| {
                let start = i.saturating_sub(context as usize);
                let end = i.saturating_add(context as usize).min(last_idx);
                match out.last_mut() {
                    Some(r) if start <= r.1.saturating_add(1) => r.1 = end,
                    _ => out.push((start, end)),
                }
                out
            });
        let before = |side: Side, i: usize| {
            lines[..i]
                .iter()
                .filter(|l| l.number(side).is_some())
                .count() as u32
        };
        self.hunks = ranges
            .into_iter()
            .map(|(start, end)| {
                let slice = lines[start..=end].to_vec();
                let count =
                    |side: Side| slice.iter().filter(|l| l.number(side).is_some()).count() as u32;
                let (ob, nb, oc, nc) = (
                    before(Side::Old, start),
                    before(Side::New, start),
                    count(Side::Old),
                    count(Side::New),
                );
                Hunk {
                    old_start: if oc == 0 { ob } else { ob.saturating_add(1) },
                    old_count: oc,
                    new_start: if nc == 0 { nb } else { nb.saturating_add(1) },
                    new_count: nc,
                    section: section(&old, ob),
                    lines: slice,
                }
            })
            .collect();
        // A run of changes never splits across hunks, so pairing again pairs the same lines;
        // it only renumbers each line's partner within its new hunk.
        pairs::pair_lines(&mut self.hunks);
        self.sources = Sources::Both { old, new };
        self
    }
}

/// Hunks of `old` to `new` with `options.context` lines around each change, merged when their
/// context would touch.
pub(super) fn hunks(old: &Source, new: &Source, options: DiffOptions) -> Vec<Hunk> {
    let context = options.context_lines();
    let ignore_ws = options.ignores_edge_whitespace();
    // Intern lines; a last line without its break differs from the same text with one.
    let mut ids: HashMap<(&str, bool), u32> = HashMap::new();
    let a = intern(old, &mut ids, ignore_ws);
    let b = intern(new, &mut ids, ignore_ws);
    let ops = myers::diff(&a, &b);
    // Changes as (old range, new range), 0-based.
    let mut changes: Vec<(Range<u32>, Range<u32>)> = Vec::new();
    let (mut i, mut j) = (0u32, 0u32);
    for op in &ops {
        match *op {
            Op::Equal { len, .. } => {
                i += len as u32;
                j += len as u32;
            }
            Op::Delete { len, .. } => {
                match changes.last_mut() {
                    Some(c) if c.0.end == i && c.1.end == j => c.0.end += len as u32,
                    _ => changes.push((i..i + len as u32, j..j)),
                }
                i += len as u32;
            }
            Op::Insert { len, .. } => {
                match changes.last_mut() {
                    Some(c) if c.0.end == i && c.1.end == j => c.1.end += len as u32,
                    _ => changes.push((i..i, j..j + len as u32)),
                }
                j += len as u32;
            }
        }
    }
    let merge_gap = context.saturating_mul(2);
    let mut groups: Vec<Vec<(Range<u32>, Range<u32>)>> = Vec::new();
    for c in changes {
        match groups.last_mut() {
            Some(g)
                if g.last()
                    .is_some_and(|last| c.0.start - last.0.end <= merge_gap) =>
            {
                g.push(c);
            }
            _ => groups.push(vec![c]),
        }
    }
    fn text_at(s: &Source, n: u32) -> &str {
        s.line(n + 1).unwrap_or("")
    }
    groups
        .into_iter()
        .map(|g| {
            let (first, last) = (&g[0], &g[g.len() - 1]);
            let start = first.0.start.saturating_sub(context);
            let shift = first.0.start - start;
            let (os, ns) = (start, first.1.start - shift);
            let end_old = last.0.end.saturating_add(context).min(old.len());
            let mut lines = Vec::new();
            let (mut i, mut j) = (os, ns);
            for c in &g {
                while i < c.0.start {
                    lines.push(Line::new(
                        LineKind::Context,
                        Some(i + 1),
                        Some(j + 1),
                        text_at(old, i),
                    ));
                    i += 1;
                    j += 1;
                }
                for n in c.0.clone() {
                    lines.push(Line::new(
                        LineKind::Removed,
                        Some(n + 1),
                        None,
                        text_at(old, n),
                    ));
                }
                for n in c.1.clone() {
                    lines.push(Line::new(
                        LineKind::Added,
                        None,
                        Some(n + 1),
                        text_at(new, n),
                    ));
                }
                i = c.0.end;
                j = c.1.end;
            }
            while i < end_old {
                lines.push(Line::new(
                    LineKind::Context,
                    Some(i + 1),
                    Some(j + 1),
                    text_at(old, i),
                ));
                i += 1;
                j += 1;
            }
            for l in &mut lines {
                l.no_newline = match l.kind {
                    LineKind::Removed | LineKind::Context => {
                        l.old == Some(old.len()) && old.ends_without_newline()
                    }
                    LineKind::Added => l.new == Some(new.len()) && new.ends_without_newline(),
                };
            }
            let (oc, nc) = (i - os, j - ns);
            Hunk {
                old_start: if oc == 0 { os } else { os + 1 },
                old_count: oc,
                new_start: if nc == 0 { ns } else { ns + 1 },
                new_count: nc,
                section: section(old, os),
                lines,
            }
        })
        .collect()
}

fn intern<'a>(
    s: &'a Source,
    ids: &mut HashMap<(&'a str, bool), u32>,
    ignore_edge_whitespace: bool,
) -> Vec<u32> {
    let last = s.len();
    (1..=last)
        .map(|n| {
            let mut text = s.line(n).unwrap_or("");
            if ignore_edge_whitespace {
                text = text.trim_matches([' ', '\t']);
            }
            let key = (text, n == last && s.ends_without_newline());
            let next = ids.len() as u32;
            *ids.entry(key).or_insert(next)
        })
        .collect()
}

/// The nearest line above 0-based line `before` that starts with a letter, `_` or `$` (a
/// function or type at the left margin), as `git diff` names a hunk by default.
fn section(s: &Source, before: u32) -> String {
    (1..=before.min(s.len()))
        .rev()
        .take(2000)
        .filter_map(|n| s.line(n))
        .find(|l| l.starts_with(|c: char| c.is_alphabetic() || c == '_' || c == '$'))
        .map(|l| l.trim_end().chars().take(80).collect())
        .unwrap_or_default()
}
