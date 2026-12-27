//! Sankey diagrams (`sankey-beta`, `sankey`): `source,target,value` rows (CSV, quotes allowed)
//! drawn as columns of nodes joined by bands as thick as their flow.

use std::borrow::Cow;
use std::collections::HashMap;

use crate::compat::Align;

use super::{chart_room, hue, s_curve, sanitize_fit_paint, small, solid};
use crate::canvas::{Canvas, Scene, measure};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::layout::layered::Csr;
use crate::{DiagramStyle, clean};

#[derive(Debug, Default)]
pub(crate) struct Sankey {
    pub nodes: Vec<String>,
    /// `(from, to, value)`.
    pub links: Vec<(usize, usize, f32)>,
}

pub(crate) fn parse(body: &[SourceLine<'_>], max_items: usize) -> Result<Sankey, ParseFail> {
    let mut s = Sankey::default();
    let mut ids: HashMap<String, usize> = HashMap::new();
    let mut skipped = Skipped::default();
    for &line in body {
        let l = line.text;
        let Some([a, b, v]) = fields(l) else {
            skipped.record(line.line, l);
            continue;
        };
        let Some(v) = crate::syntax::parse_f32(v.trim()).filter(|&v| v >= 0.0) else {
            skipped.record(line.line, l);
            continue;
        };
        let (a, b) = (clean(&a), clean(&b));
        if a.is_empty() || b.is_empty() || a == b {
            skipped.record(line.line, l);
            continue;
        }
        let mut node = |name: String| {
            if let Some(&id) = ids.get(&name) {
                return id;
            }
            let next = ids.len();
            s.nodes.push(name.clone());
            ids.insert(name, next);
            next
        };
        let (from, to) = (node(a), node(b));
        s.links.push((from, to, v));
        if s.nodes.len() + s.links.len() > max_items {
            return Err(ParseFail::ItemLimit { limit: max_items, kind: "items" });
        }
    }
    if s.links.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(s)
}

/// One 3-column CSV row: commas split fields outside `"…"`, and `""` inside quotes is a quote.
fn fields(l: &str) -> Option<[Cow<'_, str>; 3]> {
    if !l.contains('"') {
        let mut parts = l.split(',');
        let row = [parts.next()?, parts.next()?, parts.next()?];
        return parts.next().is_none().then(|| row.map(Cow::Borrowed));
    }
    let mut out = [Cow::Borrowed(""), Cow::Borrowed(""), Cow::Borrowed("")];
    let mut count = 0usize;
    let mut cur = String::new();
    let mut has_quote = false;
    let mut start = 0usize;
    let mut quoted = false;
    let mut chars = l.char_indices().peekable();
    while let Some((idx, ch)) = chars.next() {
        match ch {
            '"' if quoted && chars.peek().is_some_and(|&(_, next)| next == '"') => {
                chars.next();
                cur.push('"');
            }
            '"' => {
                if !has_quote {
                    cur.push_str(&l[start..idx]);
                    has_quote = true;
                }
                quoted = !quoted;
            }
            ',' if !quoted => {
                if count == 2 {
                    return None;
                }
                out[count] = if has_quote { Cow::Owned(std::mem::take(&mut cur)) } else { Cow::Borrowed(&l[start..idx]) };
                count += 1;
                has_quote = false;
                start = idx + 1;
            }
            _ if has_quote => cur.push(ch),
            _ => {}
        }
    }
    if count != 2 {
        return None;
    }
    out[2] = if has_quote { Cow::Owned(cur) } else { Cow::Borrowed(&l[start..]) };
    Some(out)
}

fn build_out_links(s: &Sankey) -> Csr<(usize, f32)> {
    Csr::build(s.nodes.len(), |w| {
        for &(a, b, v) in &s.links {
            w.push(a, (b, v));
        }
    })
}

/// Each node's column: its longest path from a source, with sinks pushed to the last column.
#[cfg(test)]
pub(crate) fn columns(s: &Sankey) -> Vec<usize> {
    let out = build_out_links(s);
    columns_with_out(s, &out)
}

fn columns_with_out(s: &Sankey, out: &Csr<(usize, f32)>) -> Vec<usize> {
    let n = s.nodes.len();
    let mut depth = vec![0usize; n];
    let mut indeg = vec![0usize; n];
    for &(_, b, _) in &s.links {
        indeg[b] += 1;
    }
    let mut ready: Vec<usize> = (0..n).filter(|&i| indeg[i] == 0).collect();
    let mut visited = 0usize;
    while let Some(a) = ready.pop() {
        visited += 1;
        let next = depth[a] + 1;
        for &(b, _) in &out[a] {
            if depth[b] < next {
                depth[b] = next;
            }
            indeg[b] -= 1;
            if indeg[b] == 0 {
                ready.push(b);
            }
        }
    }
    if visited < n {
        // Bounded relaxation on cycles so edge-order-dependent caps match Bellman-Ford exactly.
        depth.fill(0);
        for _ in 0..n {
            let mut moved = false;
            for &(a, b, _) in &s.links {
                if depth[b] < depth[a] + 1 && depth[a] + 1 < n {
                    depth[b] = depth[a] + 1;
                    moved = true;
                }
            }
            if !moved {
                break;
            }
        }
    }
    let last = depth.iter().copied().max().unwrap_or(0);
    for (i, d) in depth.iter_mut().enumerate() {
        if out[i].is_empty() {
            *d = last;
        }
    }
    depth
}

const HEIGHT: f32 = 300.0;
const NODE_W: f32 = 10.0;
const PAD: f32 = 12.0;

pub(crate) fn draw(s: &Sankey, paint: &DiagramStyle) -> Option<Scene> {
    let n = s.nodes.len();
    let note = small(paint);
    let out_links = build_out_links(s);
    let in_links: Csr<(usize, f32)> = Csr::build(n, |w| {
        for &(a, b, v) in &s.links {
            w.push(b, (a, v));
        }
    });
    let col = columns_with_out(s, &out_links);
    let cols = col.iter().copied().max().unwrap_or(0) + 1;
    let (mut ins, mut outs) = (vec![0.0_f64; n], vec![0.0_f64; n]);
    for &(a, b, v) in &s.links {
        let v = f64::from(v);
        outs[a] += v;
        ins[b] += v;
    }
    let value: Vec<f64> = (0..n).map(|i| ins[i].max(outs[i])).collect();
    let mut col_off = vec![0usize; cols + 1];
    for &c in &col {
        col_off[c + 1] += 1;
    }
    for c in 1..=cols {
        col_off[c] += col_off[c - 1];
    }
    let mut col_members = vec![0usize; n];
    for (i, &c) in col.iter().enumerate() {
        col_members[col_off[c]] = i;
        col_off[c] += 1;
    }
    col_off.copy_within(0..cols, 1);
    col_off[0] = 0;
    let max_rows = (0..cols).map(|c| col_off[c + 1] - col_off[c]).max().unwrap_or(1).max(1);
    let height = HEIGHT.max(max_rows as f32 * (PAD + 6.0));
    let height_f64 = f64::from(height);
    let pad_f64 = f64::from(PAD);
    let ky = (0..cols)
        .map(|c| &col_members[col_off[c]..col_off[c + 1]])
        .filter(|m| !m.is_empty())
        .map(|m| (height_f64 - pad_f64 * (m.len() - 1) as f64) / m.iter().map(|&i| value[i]).sum::<f64>().max(1e-6))
        .fold(f64::MAX, f64::min)
        .max(0.0);
    let h: Vec<f32> = value.iter().map(|&v| ((v * ky) as f32).max(1.0)).collect();

    // Stack each column, ordered by where its nodes' neighbours sit, centred on the tallest.
    let mut y = vec![0.0f32; n];
    let stack = |y: &mut [f32], m: &[usize]| {
        let total: f32 = m.iter().map(|&i| h[i]).sum::<f32>() + PAD * m.len().saturating_sub(1) as f32;
        let mut at = (height - total) / 2.0;
        for &i in m {
            y[i] = at;
            at += h[i] + PAD;
        }
    };
    for c in 0..cols {
        stack(&mut y, &col_members[col_off[c]..col_off[c + 1]]);
    }
    let mut keyed: Vec<(f32, usize, usize)> = Vec::new();
    for pass in 0..4 {
        let forward = pass % 2 == 0;
        let adj = if forward { &in_links } else { &out_links };
        for c in 0..cols {
            let c = if forward { c } else { cols - 1 - c };
            let slice = &mut col_members[col_off[c]..col_off[c + 1]];
            if slice.len() <= 1 {
                continue;
            }
            let mid = |i: usize| -> f32 {
                let (mut sum, mut w) = (0.0_f64, 0.0_f64);
                for &(other, v) in &adj[i] {
                    let vf = f64::from(v);
                    sum += f64::from(y[other] + h[other] / 2.0) * vf;
                    w += vf;
                }
                if w > 0.0 { (sum / w) as f32 } else { y[i] + h[i] / 2.0 }
            };
            keyed.clear();
            keyed.extend(slice.iter().enumerate().map(|(pos, &i)| (mid(i), pos, i)));
            crate::sort::small_sort_unstable_by(&mut keyed, |a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)).is_lt());
            for (slot, k) in slice.iter_mut().zip(&keyed) {
                *slot = k.2;
            }
            stack(&mut y, slice);
        }
    }

    // Columns spread across the room, leaving the labels of the first and last some space.
    let width = chart_room(paint, NODE_W + 80.0);
    let x_of = |c: usize| {
        if cols == 1 {
            0.0
        } else {
            (c as f64 * (f64::from(width) - f64::from(NODE_W)) / (cols - 1) as f64) as f32
        }
    };
    let mut c = Canvas::default();
    let mut links: Vec<usize> = (0..s.links.len()).collect();
    crate::sort::small_sort_unstable_by(&mut links, |&p, &q| y[s.links[p].1].total_cmp(&y[s.links[q].1]).then_with(|| p.cmp(&q)).is_lt());
    let mut out_at: Vec<f32> = y.clone();
    let mut in_at: Vec<f32> = y.clone();
    let mut ends = vec![[0.0f32; 2]; s.links.len()];
    for &k in &links {
        let (a, _, v) = s.links[k];
        ends[k][0] = out_at[a];
        out_at[a] += (f64::from(v) * ky) as f32;
    }
    crate::sort::small_sort_unstable_by(&mut links, |&p, &q| {
        y[s.links[p].0]
            .total_cmp(&y[s.links[q].0])
            .then_with(|| y[s.links[p].1].total_cmp(&y[s.links[q].1]))
            .then_with(|| p.cmp(&q))
            .is_lt()
    });
    for &k in &links {
        let (_, b, v) = s.links[k];
        ends[k][1] = in_at[b];
        in_at[b] += (f64::from(v) * ky) as f32;
    }
    for (k, &(a, b, v)) in s.links.iter().enumerate() {
        let t = ((f64::from(v) * ky) as f32).max(0.5);
        let (sx, tx) = (x_of(col[a]) + NODE_W, x_of(col[b]));
        let mut band = s_curve([sx, ends[k][0]], [tx, ends[k][1]], false);
        band.extend(s_curve([tx, ends[k][1] + t], [sx, ends[k][0] + t], false));
        c.fill(band, solid(paint, hue(a)).alpha(0.42));
    }
    let mut label = String::new();
    for i in 0..n {
        let x = x_of(col[i]);
        c.fill(vec![[x, y[i]], [x + NODE_W, y[i]], [x + NODE_W, y[i] + h[i]], [x, y[i] + h[i]]], solid(paint, hue(i)));
        label.clear();
        label.push_str(&s.nodes[i]);
        label.push(' ');
        crate::syntax::push_trimmed_fixed(&mut label, value[i], 2);
        let m = measure(&label, note);
        let mid = y[i] + h[i] / 2.0 - m.size[1] / 2.0;
        if col[i] + 1 == cols && cols > 1 {
            c.label_at(&m, [x - 6.0 - m.size[0], mid], note, paint.text, Align::End);
        } else {
            c.label_at(&m, [x + NODE_W + 6.0, mid], note, paint.text, Align::Start);
        }
    }
    c.finish_fit(&sanitize_fit_paint(paint))
}

#[cfg(test)]
#[path = "sankey_tests.rs"]
mod tests;
