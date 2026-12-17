//! Inline text scanning, link insertion/replacement, and source-map remapping for
//! `Markdown::text_links`.

use std::ops::Range;

use super::super::{BlockMap, Inline, SpanMap, Style, push_span};
use super::cache::BlockEdits;
use super::{Edit, Edits, TextLink};

struct AppliedLink {
    old: Range<usize>,
    target: String,
    text: Option<String>,
}

/// Scans `inl`'s text runs outside code spans, links, math and inline images with `find`, returning
/// the updated [`Inline`] and any `(old_range, new_range)` text-replacement edits, or `None` when
/// no valid text links were produced.
pub(super) fn link_inline(
    inl: &Inline,
    images: &[(u32, u32)],
    find: &dyn Fn(&str) -> Vec<TextLink>,
) -> Option<(Inline, Vec<Edit>)> {
    if inl.text.is_empty() {
        return None;
    }
    let mut excluded: Vec<(usize, usize)> = inl
        .spans
        .iter()
        .filter(|(_, _, st)| matches!(st, Style::Code | Style::CodePad | Style::Link | Style::Math))
        .map(|&(a, b, _)| (a as usize, b as usize))
        .chain(inl.links.iter().map(|&(a, b, _)| (a, b)))
        .chain(images.iter().map(|&(a, b)| (a as usize, b as usize)))
        .collect();
    excluded.sort_unstable_by_key(|&(a, _)| a);

    let mut applied: Vec<AppliedLink> = Vec::new();
    let mut cursor = 0usize;
    let mut scan_run = |start: usize, end: usize| {
        let end = end.min(inl.text.len());
        if start >= end {
            return;
        }
        let Some(run) = inl.text.get(start..end) else { return };
        let mut found = find(run);
        found.retain(|l| {
            l.range.start < l.range.end
                && l.range.end <= run.len()
                && run.is_char_boundary(l.range.start)
                && run.is_char_boundary(l.range.end)
                && !l.text.as_deref().is_some_and(str::is_empty)
        });
        if found.is_empty() {
            return;
        }
        if !found.is_sorted_by_key(|l| l.range.start) {
            let mut order: Vec<usize> = (0..found.len()).collect();
            order.sort_unstable_by(|&a, &b| {
                found[a]
                    .range
                    .start
                    .cmp(&found[b].range.start)
                    .then_with(|| a.cmp(&b))
            });
            for start in 0..order.len() {
                let mut cur = start;
                while order[cur] != start {
                    let next = order[cur];
                    order[cur] = cur;
                    found.swap(cur, next);
                    cur = next;
                }
                order[cur] = cur;
            }
        }
        let mut last_end = 0usize;
        for l in found {
            if l.range.start < last_end {
                continue;
            }
            last_end = l.range.end;
            applied.push(AppliedLink {
                old: start + l.range.start..start + l.range.end,
                target: l.target,
                text: l.text,
            });
        }
    };
    for (ex_a, ex_b) in excluded {
        if cursor < ex_a {
            scan_run(cursor, ex_a);
        }
        cursor = cursor.max(ex_b);
    }
    if cursor < inl.text.len() {
        scan_run(cursor, inl.text.len());
    }
    if applied.is_empty() {
        return None;
    }

    if !applied.iter().any(|l| l.text.is_some()) {
        let mut out = inl.clone();
        for item in applied {
            push_link(&mut out.spans, &mut out.links, item.old.start, item.old.end, item.target);
        }
        sync_link_order(&mut out);
        return Some((out, Vec::new()));
    }

    let mut new_text = String::with_capacity(inl.text.len());
    let mut edits: Vec<Edit> = Vec::with_capacity(applied.len());
    let mut added_links: Vec<(usize, usize, String)> = Vec::with_capacity(applied.len());
    let mut pos = 0usize;
    for item in applied {
        new_text.push_str(&inl.text[pos..item.old.start]);
        let new_start = new_text.len();
        match item.text {
            Some(rep) => {
                new_text.push_str(&rep);
                edits.push((item.old.clone(), new_start..new_text.len()));
            }
            None => new_text.push_str(&inl.text[item.old.clone()]),
        }
        added_links.push((new_start, new_text.len(), item.target));
        pos = item.old.end;
    }
    new_text.push_str(&inl.text[pos..]);

    let mut spans = Vec::with_capacity(inl.spans.len() + added_links.len());
    for &(a, b, st) in &inl.spans {
        if let Some((na, nb)) = map_range(a as usize, b as usize, &edits) {
            push_span(&mut spans, na, nb, st);
        }
    }
    let mut links = Vec::with_capacity(inl.links.len() + added_links.len());
    for (a, b, url) in &inl.links {
        if let Some((na, nb)) = map_range(*a, *b, &edits) {
            links.push((na, nb, url.clone()));
        }
    }
    for (a, b, target) in added_links {
        push_link(&mut spans, &mut links, a, b, target);
    }
    let mut out = Inline { text: new_text, spans, links };
    sync_link_order(&mut out);
    Some((out, edits))
}

fn push_link(
    spans: &mut Vec<(u32, u32, Style)>,
    links: &mut Vec<(usize, usize, String)>,
    a: usize,
    b: usize,
    target: String,
) {
    if push_span(spans, a, b, Style::Link) {
        links.push((a, b, target));
    }
}

fn sync_link_order(inl: &mut Inline) {
    inl.links.sort_unstable_by_key(|l| (l.0, l.1));
    let mut k = 0;
    for sp in &mut inl.spans {
        if matches!(sp.2, Style::Link) && k < inl.links.len() {
            if let (Ok(a), Ok(b)) = (u32::try_from(inl.links[k].0), u32::try_from(inl.links[k].1)) {
                (sp.0, sp.1) = (a, b);
            }
            k += 1;
        }
    }
    debug_assert_eq!(k, inl.links.len());
}

#[inline]
fn edit_delta((old, new): &Edit) -> isize {
    new.end as isize - old.end as isize
}

fn map_pos(pos: usize, edits: &[Edit], is_end: bool) -> usize {
    let i = edits.partition_point(|(old, _)| if is_end { old.end < pos } else { old.end <= pos });
    if let Some((old, new)) = edits.get(i)
        && pos > old.start
    {
        return if !is_end || pos == old.end { new.end } else { new.start };
    }
    let delta = i.checked_sub(1).map_or(0isize, |k| edit_delta(&edits[k]));
    (pos as isize + delta) as usize
}

fn map_range(start: usize, end: usize, edits: &[Edit]) -> Option<(usize, usize)> {
    let (na, nb) = (map_pos(start, edits, false), map_pos(end, edits, true));
    (na < nb).then_some((na, nb))
}

fn sub_src(src: &Range<usize>, out: &Range<usize>, sub: &Range<usize>) -> Range<usize> {
    if sub == out {
        src.clone()
    } else if src.len() == out.len() {
        src.start + (sub.start - out.start)..src.start + (sub.end - out.start)
    } else {
        let s0 = src.start + (((sub.start - out.start) as u64 * src.len() as u64) / out.len() as u64) as usize;
        let s1 = src.start + (((sub.end - out.start) as u64 * src.len() as u64).div_ceil(out.len() as u64)) as usize;
        s0.clamp(src.start, src.end)..s1.clamp(src.start, src.end)
    }
}

fn push_shifted(out_map: &mut SpanMap, src: &Range<usize>, out: &Range<usize>, sub: Range<usize>, delta: isize) {
    let s = sub_src(src, out, &sub);
    out_map.push(s, (sub.start as isize + delta) as usize..(sub.end as isize + delta) as usize);
}

/// Moves `map`'s output ranges through `edits`, so source ranges covering a replaced match cover
/// its replacement label and following source ranges shift by the length change.
fn remap_span_map(map: &SpanMap, edits: &[Edit]) -> SpanMap {
    if edits.is_empty() || map.0.is_empty() {
        return map.clone();
    }
    let mut out_map = SpanMap::default();
    let mut ei = 0usize;
    let mut delta = 0isize;

    for entry in &map.0 {
        let (src, out) = (entry.src(), entry.out());
        while ei < edits.len() && edits[ei].0.end <= out.start {
            delta = edit_delta(&edits[ei]);
            ei += 1;
        }
        let (mut pos, mut cur_ei, mut cur_delta) = (out.start, ei, delta);
        while pos < out.end {
            if cur_ei >= edits.len() || edits[cur_ei].0.start >= out.end {
                push_shifted(&mut out_map, &src, &out, pos..out.end, cur_delta);
                break;
            }
            let edit = &edits[cur_ei];
            let (e_old, e_new) = edit;
            if pos < e_old.start {
                push_shifted(&mut out_map, &src, &out, pos..e_old.start, cur_delta);
                pos = e_old.start;
            }
            let ov_end = out.end.min(e_old.end);
            if pos < ov_end {
                out_map.push(sub_src(&src, &out, &(pos..ov_end)), e_new.clone());
                pos = ov_end;
            }
            if pos >= e_old.end {
                cur_delta = edit_delta(edit);
                cur_ei += 1;
            }
        }
    }
    out_map
}

fn remap_row_maps(cells: &[SpanMap], edits: &[Edits]) -> Vec<SpanMap> {
    cells
        .iter()
        .enumerate()
        .map(|(j, sm)| edits.get(j).filter(|ed| !ed.is_empty()).map_or_else(|| sm.clone(), |ed| remap_span_map(sm, ed)))
        .collect()
}

pub(super) fn remap_block_map(root_map: &BlockMap, root_edits: &BlockEdits) -> BlockMap {
    enum MStep<'a> {
        Enter(&'a BlockMap, &'a BlockEdits),
        FinishQuote(usize),
        FinishItem(usize),
        FinishList(usize),
    }
    let mut vals: Vec<BlockMap> = Vec::new();
    let mut items_stack: Vec<Vec<BlockMap>> = Vec::new();
    let mut stack = vec![MStep::Enter(root_map, root_edits)];
    while let Some(step) = stack.pop() {
        match step {
            MStep::Enter(m, e) => match (m, e) {
                (_, BlockEdits::None) => vals.push(m.clone()),
                (BlockMap::Inline(sm), BlockEdits::Inline(edits)) => {
                    vals.push(BlockMap::Inline(remap_span_map(sm, edits)));
                }
                (BlockMap::Quote(inner), BlockEdits::Quote(edits)) => {
                    stack.push(MStep::FinishQuote(inner.len()));
                    for (i, child) in inner.iter().enumerate().rev() {
                        stack.push(MStep::Enter(child, edits.get(i).unwrap_or(&BlockEdits::None)));
                    }
                }
                (BlockMap::List(items), BlockEdits::List(edits)) => {
                    stack.push(MStep::FinishList(items.len()));
                    for (k, item) in items.iter().enumerate().rev() {
                        let ie = edits.get(k).map_or(&[][..], |b| &**b);
                        stack.push(MStep::FinishItem(item.len()));
                        for (j, child) in item.iter().enumerate().rev() {
                            stack.push(MStep::Enter(child, ie.get(j).unwrap_or(&BlockEdits::None)));
                        }
                    }
                }
                (BlockMap::Table(tm), BlockEdits::Table { head: he, rows: re }) => {
                    let new_head = remap_row_maps(&tm.head, he);
                    let new_rows = tm
                        .rows
                        .iter()
                        .enumerate()
                        .map(|(i, row)| remap_row_maps(row, re.get(i).map_or(&[][..], |b| &**b)))
                        .collect();
                    let mut mapped = BlockMap::table(new_head, new_rows);
                    if let BlockMap::Table(next) = &mut mapped {
                        next.pending = tm.pending.and_then(|(col, at)| {
                            let Some(edits) = re.last().and_then(|row| row.get(col)) else { return Some((col, at)); };
                            u32::try_from(map_pos(at as usize, edits, true)).ok().map(|pos| (col, pos))
                        });
                    }
                    vals.push(mapped);
                }
                _ => vals.push(m.clone()),
            },
            MStep::FinishQuote(n) => {
                let inner = vals.split_off(vals.len() - n);
                vals.push(BlockMap::Quote(inner));
            }
            MStep::FinishItem(n) => {
                let item = vals.split_off(vals.len() - n);
                items_stack.push(item);
            }
            MStep::FinishList(n) => {
                let items = items_stack.split_off(items_stack.len() - n);
                vals.push(BlockMap::List(items));
            }
        }
    }
    vals.pop().unwrap_or(BlockMap::None)
}
