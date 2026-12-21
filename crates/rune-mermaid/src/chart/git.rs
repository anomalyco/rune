//! Git graphs (`gitGraph`, `LR:`, `TB:` or `BT:`): `commit` (`id`, `tag`, `type: NORMAL |
//! REVERSE | HIGHLIGHT`), `branch` (`order`), `checkout`/`switch`, `merge` and `cherry-pick`,
//! one lane per branch in its own colour. Commits without an `id` are drawn unlabelled, since
//! Mermaid would label them with random hashes.

use std::collections::HashMap;

use rune::{Align, Color};

use super::{bold, hue, ink, small, solid};
use crate::canvas::{Canvas, Measured, Scene, dist, ellipse, lerp, measure, rounded_rect, unit};
use crate::error::{ParseFail, Skipped, SourceLine};
use crate::{DiagramStyle, clean, oklab_mix, statements};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Kind {
    Normal,
    Reverse,
    Highlight,
    Merge,
    CherryPick,
}

#[derive(Debug)]
pub(crate) struct Commit {
    pub id: Option<String>,
    pub tag: Option<String>,
    pub kind: Kind,
    pub branch: usize,
    pub parents: Vec<usize>,
    /// The commit a cherry-pick copies.
    pub picked: Option<usize>,
}

#[derive(Debug)]
pub(crate) struct Branch {
    pub name: String,
    pub order: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Flow {
    Right,
    Down,
    Up,
}

#[derive(Debug)]
pub(crate) struct GitGraph {
    pub flow: Flow,
    pub branches: Vec<Branch>,
    pub commits: Vec<Commit>,
}

pub(crate) fn parse(header: &str, body: &[SourceLine<'_>], max_items: usize) -> Result<GitGraph, ParseFail> {
    let flow = match header.trim().trim_end_matches(':') {
        "TB" | "TD" => Flow::Down,
        "BT" => Flow::Up,
        _ => Flow::Right,
    };
    let mut g = GitGraph { flow, branches: vec![Branch { name: "main".into(), order: None }], commits: Vec::new() };
    let mut branch_by_name: HashMap<String, usize> = HashMap::from([("main".to_owned(), 0)]);
    let mut commit_by_id: HashMap<String, usize> = HashMap::new();
    let mut heads: Vec<Option<usize>> = vec![None];
    let mut reach = ReachScratch::default();
    let mut cur = 0;
    let mut skipped = Skipped::default();
    for &line in body {
        for stmt in statements(line.text) {
            let (cmd, rest) = stmt.split_once(char::is_whitespace).unwrap_or((stmt, ""));
            let rest = rest.trim();
            if g.commits.len() + g.branches.len() > max_items {
                return Err(ParseFail::ItemLimit { limit: max_items, kind: "items" });
            }
            match cmd {
                "commit" => {
                    let a = attrs(rest);
                    let kind = kind(&a).unwrap_or(Kind::Normal);
                    let idx = push_commit(&mut g.commits, &mut commit_by_id, Commit { id: get(&a, "id"), tag: get(&a, "tag"), kind, branch: cur, parents: heads[cur].into_iter().collect(), picked: None });
                    heads[cur] = Some(idx);
                }
                "branch" => {
                    let (name, rest) = name(rest);
                    if name.is_empty() || branch_by_name.contains_key(&name) {
                        continue;
                    }
                    let order = get_str(&attrs(rest), "order").and_then(|o| o.parse::<f32>().ok()).filter(|o| o.is_finite());
                    let idx = g.branches.len();
                    branch_by_name.insert(name.clone(), idx);
                    g.branches.push(Branch { name, order });
                    heads.push(heads[cur]);
                    cur = idx;
                }
                "checkout" | "switch" => {
                    if let Some(b) = branch_by_name.get(&name(rest).0).copied() {
                        cur = b;
                    }
                }
                "merge" => {
                    let (name, rest) = name(rest);
                    let Some(b) = branch_by_name.get(&name).copied().filter(|&b| b != cur) else { continue };
                    let (Some(theirs), ours) = (heads[b], heads[cur]) else { continue };
                    // Nothing to merge when ours already has theirs.
                    if ours.is_some_and(|o| reaches(&g.commits, o, theirs, &mut reach)) {
                        continue;
                    }
                    let a = attrs(rest);
                    let parents = ours.into_iter().chain([theirs]).collect();
                    let idx = push_commit(&mut g.commits, &mut commit_by_id, Commit { id: get(&a, "id"), tag: get(&a, "tag"), kind: kind(&a).unwrap_or(Kind::Merge), branch: cur, parents, picked: None });
                    heads[cur] = Some(idx);
                }
                "cherry-pick" => {
                    let a = attrs(rest);
                    let Some(src) = get_str(&a, "id").and_then(|id| commit_by_id.get(id).copied()) else { continue };
                    if g.commits[src].branch == cur {
                        continue;
                    }
                    let idx = push_commit(&mut g.commits, &mut commit_by_id, Commit { id: None, tag: get(&a, "tag"), kind: Kind::CherryPick, branch: cur, parents: heads[cur].into_iter().collect(), picked: Some(src) });
                    heads[cur] = Some(idx);
                }
                _ => skipped.record(line.line, stmt),
            }
        }
    }
    if g.commits.is_empty() {
        return Err(skipped.into_no_items());
    }
    Ok(g)
}

/// Appends `commit` and indexes its `id` on first appearance, matching linear `.position()`.
fn push_commit(commits: &mut Vec<Commit>, commit_by_id: &mut HashMap<String, usize>, commit: Commit) -> usize {
    let idx = commits.len();
    if let Some(cid) = commit.id.as_ref() {
        commit_by_id.entry(cid.clone()).or_insert(idx);
    }
    commits.push(commit);
    idx
}

/// Reusable generational DFS scratch for [`reaches`], avoiding per-merge allocations and resets.
#[derive(Default)]
struct ReachScratch {
    seen_gen: Vec<u32>,
    cur_gen: u32,
    stack: Vec<usize>,
}

impl ReachScratch {
    fn reset(&mut self, len: usize) -> u32 {
        if self.seen_gen.len() < len {
            self.seen_gen.resize(len, 0);
        }
        self.cur_gen = self.cur_gen.wrapping_add(1);
        if self.cur_gen == 0 {
            self.seen_gen.fill(0);
            self.cur_gen = 1;
        }
        self.stack.clear();
        self.cur_gen
    }
}

/// Whether `to` is `from` or one of its ancestors.
fn reaches(commits: &[Commit], from: usize, to: usize, scratch: &mut ReachScratch) -> bool {
    if from >= commits.len() || to >= commits.len() {
        return false;
    }
    if from == to {
        return true;
    }
    let stamp = scratch.reset(commits.len());
    let seen = &mut scratch.seen_gen[..commits.len()];
    scratch.stack.push(from);
    while let Some(c) = scratch.stack.pop() {
        if c == to {
            return true;
        }
        if seen[c] != stamp {
            seen[c] = stamp;
            for &p in &commits[c].parents {
                if p < commits.len() {
                    scratch.stack.push(p);
                }
            }
        }
    }
    false
}

/// A branch name, quoted or bare, and what follows it.
fn name(s: &str) -> (String, &str) {
    let s = s.trim();
    if let Some(r) = s.strip_prefix('"')
        && let Some(end) = r.find('"')
    {
        return (clean(&r[..end]), &r[end + 1..]);
    }
    let end = s.find(char::is_whitespace).unwrap_or(s.len());
    (clean(&s[..end]), &s[end..])
}

/// `key: value` pairs, values quoted or bare.
fn attrs(s: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut rest = s.trim();
    while let Some(colon) = rest.find(':') {
        let key = rest[..colon].trim().rsplit(char::is_whitespace).next().unwrap_or("").to_owned();
        let after = rest[colon + 1..].trim_start();
        let (value, next) = match after.strip_prefix('"') {
            Some(r) => match r.find('"') {
                Some(end) => (&r[..end], &r[end + 1..]),
                None => (r, ""),
            },
            None => {
                let end = after.find(char::is_whitespace).unwrap_or(after.len());
                (&after[..end], &after[end..])
            }
        };
        out.push((key, clean(value)));
        rest = next.trim_start();
    }
    out
}

/// The non-empty value of `key`, borrowed so lookups that only compare or parse it never copy.
fn get_str<'a>(a: &'a [(String, String)], key: &str) -> Option<&'a str> {
    a.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str()).filter(|v| !v.is_empty())
}

fn get(a: &[(String, String)], key: &str) -> Option<String> {
    get_str(a, key).map(str::to_owned)
}

fn kind(a: &[(String, String)]) -> Option<Kind> {
    match get_str(a, "type")? {
        "REVERSE" => Some(Kind::Reverse),
        "HIGHLIGHT" => Some(Kind::Highlight),
        "NORMAL" => Some(Kind::Normal),
        _ => None,
    }
}

const R: f32 = 9.0;
const STEP: f32 = 44.0;
const PAD: [f32; 2] = [6.0, 2.0];

pub(crate) fn draw(g: &GitGraph, paint: &DiagramStyle) -> Option<Scene> {
    let note = small(paint);
    let head = bold(note);
    // Lanes in `order`, then creation order.
    let mut lanes: Vec<usize> = (0..g.branches.len()).collect();
    crate::sort::small_sort_unstable_by(&mut lanes, |&a, &b| {
        let key = |i: usize| g.branches[i].order.unwrap_or(if i == 0 { f32::MIN } else { i as f32 });
        key(a).total_cmp(&key(b)).then(a.cmp(&b)).is_lt()
    });
    let mut lane_of = vec![0; g.branches.len()];
    for (pos, &b) in lanes.iter().enumerate() {
        lane_of[b] = pos;
    }
    let labels: Vec<Measured> = g.commits.iter().map(|c| c.id.as_deref().map_or_else(Measured::default, |t| measure(t, note))).collect();
    let tags: Vec<Measured> = g.commits.iter().map(|c| c.tag.as_deref().map_or_else(Measured::default, |t| measure(t, note))).collect();
    let names: Vec<Measured> = g.branches.iter().map(|b| measure(&b.name, head)).collect();
    let boxed = |m: &Measured| if m.text.is_empty() { 0.0 } else { m.size[0] + 2.0 * PAD[0] };
    let line_h = note.line_height + 2.0 * PAD[1];
    let across = g.flow == Flow::Right;

    // Along the flow: each commit after the last, and clear of the label before it on its lane.
    let mut along = vec![0.0f32; g.commits.len()];
    let mut last_on: Vec<Option<usize>> = vec![None; g.branches.len()];
    let mut branch_tagged = vec![false; g.branches.len()];
    let mut has_tags = false;
    for (k, c) in g.commits.iter().enumerate() {
        let mut u = if k == 0 { 0.0 } else { along[k - 1] + STEP };
        if across && let Some(p) = last_on[c.branch] {
            let w = |i: usize| boxed(&labels[i]).max(boxed(&tags[i]));
            u = u.max(along[p] + (w(p) + w(k)) / 2.0 + 10.0);
        }
        along[k] = u;
        last_on[c.branch] = Some(k);
        if !tags[k].text.is_empty() {
            has_tags = true;
            if let Some(slot) = branch_tagged.get_mut(c.branch) {
                *slot = true;
            }
        }
    }
    // Across, each lane is as tall as its labels and tags; down, as wide as the widest.
    let mut lane_v = vec![0.0f32; lanes.len()];
    if across {
        let mut v = 0.0;
        for (pos, &b) in lanes.iter().enumerate() {
            if branch_tagged.get(b).copied().unwrap_or(false) {
                v += line_h + 10.0;
            }
            lane_v[pos] = v;
            v += 2.0 * R + 22.0 + line_h;
        }
    } else {
        let wide = |ms: &[Measured]| ms.iter().map(boxed).fold(0.0, f32::max);
        let tag_w = wide(&tags);
        let lane = (2.0 * R + 28.0 + wide(&labels) + tag_w + if has_tags { 10.0 } else { 0.0 }).max(names.iter().map(|m| m.size[0] + 24.0).fold(0.0, f32::max));
        for (pos, v) in lane_v.iter_mut().enumerate() {
            *v = tag_w + pos as f32 * lane;
        }
    }
    let pt = |u: f32, v: usize| {
        let v = lane_v[v];
        match g.flow {
            Flow::Right => [u, v],
            Flow::Down => [v, u],
            Flow::Up => [v, -u],
        }
    };
    let end = along.last().copied().unwrap_or(0.0) + 2.0 * R;
    let color = |b: usize| solid(paint, hue(b));

    let mut c = Canvas::default();
    // Lanes, with their names before them.
    for (b, m) in names.iter().enumerate() {
        let v = lane_of[b];
        let w = m.size[0] + 16.0;
        let h = m.size[1] + 8.0;
        let (start, at) = match g.flow {
            Flow::Right => (pt(-2.0 * R, v), [pt(0.0, v)[0] - 2.0 * R - 10.0 - w, pt(0.0, v)[1] - h / 2.0]),
            Flow::Down => (pt(-2.0 * R, v), [pt(0.0, v)[0] - w / 2.0, -2.0 * R - 10.0 - h]),
            Flow::Up => (pt(-2.0 * R, v), [pt(0.0, v)[0] - w / 2.0, 2.0 * R + 10.0]),
        };
        c.dashed(&[start, pt(end, v)], 1.0, color(b).alpha(0.45), 5.0, 4.0);
        c.fill(rounded_rect(at[0], at[1], at[0] + w, at[1] + h, h / 2.0), color(b));
        c.label_at(m, [at[0] + 8.0, at[1] + 4.0], head, ink(color(b)), Align::Start);
    }
    // Links: an elbow toward the lower lane, in that lane's colour.
    for (k, commit) in g.commits.iter().enumerate() {
        for &p in &commit.parents {
            let parent = &g.commits[p];
            let (vp, vk) = (lane_of[parent.branch], lane_of[commit.branch]);
            let (a, b) = (pt(along[p], vp), pt(along[k], vk));
            let pts = if vp == vk {
                vec![a, b]
            } else if vp < vk {
                elbow(a, pt(along[p], vk), b)
            } else {
                elbow(a, pt(along[k], vp), b)
            };
            let lane_color = color(if vp < vk { commit.branch } else { parent.branch });
            c.stroke(pts, false, 2.0, lane_color);
        }
        if let Some(src) = commit.picked {
            let (a, b) = (pt(along[src], lane_of[g.commits[src].branch]), pt(along[k], lane_of[commit.branch]));
            c.dashed(&elbow(a, pt(along[k], lane_of[g.commits[src].branch]), b), 1.5, color(commit.branch), 4.0, 3.0);
        }
    }
    for (k, commit) in g.commits.iter().enumerate() {
        let at = pt(along[k], lane_of[commit.branch]);
        glyph(&mut c, commit.kind, at, color(commit.branch), paint);
        let label = &labels[k];
        if !label.text.is_empty() {
            let w = boxed(label);
            let o = if across { [at[0] - w / 2.0, at[1] + R + 6.0] } else { [at[0] + R + 8.0, at[1] - line_h / 2.0] };
            c.fill(rounded_rect(o[0], o[1], o[0] + w, o[1] + line_h, 4.0), oklab_mix(paint.surface, paint.text, 0.08));
            c.label_at(label, [o[0] + PAD[0], o[1] + PAD[1]], note, paint.muted, Align::Start);
        }
        let tag = &tags[k];
        if !tag.text.is_empty() {
            let w = boxed(tag);
            let o = if across { [at[0] - w / 2.0, at[1] - R - 8.0 - line_h] } else { [at[0] - R - 8.0 - w, at[1] - line_h / 2.0] };
            c.shape(rounded_rect(o[0], o[1], o[0] + w, o[1] + line_h, 3.0), paint.note_fill, paint.note_border, 1.0);
            c.label_at(tag, [o[0] + PAD[0], o[1] + PAD[1]], note, paint.text, Align::Start);
        }
    }
    c.finish_fit(paint)
}

/// `a` to `b` through corner `k`, rounded.
fn elbow(a: [f32; 2], k: [f32; 2], b: [f32; 2]) -> Vec<[f32; 2]> {
    let r = 10.0f32.min(dist(a, k) / 2.0).min(dist(k, b) / 2.0);
    if r < 0.5 {
        return vec![a, b];
    }
    let (ua, ub) = (unit(k, a), unit(k, b));
    let p = [k[0] + ua[0] * r, k[1] + ua[1] * r];
    let q = [k[0] + ub[0] * r, k[1] + ub[1] * r];
    let mut pts = vec![a];
    pts.extend((0..=6).map(|i| {
        let t = i as f32 / 6.0;
        lerp(lerp(p, k, t), lerp(k, q, t), t)
    }));
    pts.push(b);
    pts
}

fn glyph(c: &mut Canvas, kind: Kind, at: [f32; 2], fill: Color, paint: &DiagramStyle) {
    let [x, y] = at;
    match kind {
        Kind::Highlight => {
            c.shape(rounded_rect(x - R, y - R, x + R, y + R, 3.0), fill, paint.surface, 2.0);
            c.fill(rounded_rect(x - R / 2.0, y - R / 2.0, x + R / 2.0, y + R / 2.0, 1.5), ink(fill).alpha(0.4));
        }
        _ => c.shape(ellipse(at, R, R), fill, paint.surface, 2.0),
    }
    let mark = ink(fill);
    match kind {
        Kind::Merge => c.fill(ellipse(at, R * 0.45, R * 0.45), paint.surface),
        Kind::Reverse => {
            let d = R * 0.45;
            c.stroke(vec![[x - d, y - d], [x + d, y + d]], false, 1.75, mark);
            c.stroke(vec![[x - d, y + d], [x + d, y - d]], false, 1.75, mark);
        }
        Kind::CherryPick => {
            c.fill(ellipse([x - 2.6, y + 2.0], 2.3, 2.3), mark);
            c.fill(ellipse([x + 2.6, y + 2.0], 2.3, 2.3), mark);
            c.stroke(vec![[x - 2.0, y], [x + 0.5, y - 5.0], [x + 2.4, y]], false, 1.0, mark);
        }
        _ => {}
    }
}

#[cfg(test)]
#[path = "git_tests.rs"]
mod tests;

#[cfg(test)]
mod index_tests {
    use super::*;

    fn git_graph(src: &str) -> GitGraph {
        match crate::parse(src).map(|p| p.diagram) {
            Some(crate::Diagram::Git(g)) => g,
            _ => panic!("not a git graph: {src:?}"),
        }
    }

    fn node(parents: Vec<usize>) -> Commit {
        Commit { id: None, tag: None, kind: Kind::Normal, branch: 0, parents, picked: None }
    }

    #[test]
    fn cherry_pick_matches_first_duplicate_commit_id() {
        let g = git_graph(
            "gitGraph\n\
             commit id: \"root\"\n\
             branch b1\n\
             commit id: \"dup\"\n\
             checkout main\n\
             branch b2\n\
             commit id: \"dup\"\n\
             checkout main\n\
             cherry-pick id: \"dup\"\n\
             commit id: \"same\"\n\
             checkout b1\n\
             commit id: \"same\"\n\
             checkout main\n\
             cherry-pick id: \"same\"\n\
             merge b2 id: \"dup\"\n\
             merge b1 id: \"m1\"\n\
             checkout b2\n\
             cherry-pick id: \"dup\"\n\
             cherry-pick id: \"m1\"\n\
             cherry-pick id: \"missing\"",
        );
        assert_eq!(g.commits.len(), 10);
        assert_eq!(g.commits[3].picked, Some(1));
        assert_eq!(g.commits[8].picked, Some(1));
        assert_eq!(g.commits[9].picked, Some(7));
    }

    #[test]
    fn duplicate_branch_checkout_switch_and_sequential_merges() {
        let g = git_graph(
            "gitGraph\n\
             commit id: \"c0\"\n\
             branch feat order: 3\n\
             commit id: \"f1\"\n\
             switch main\n\
             branch main\n\
             branch feat order: 9\n\
             checkout unknown\n\
             switch unknown\n\
             commit id: \"m1\"\n\
             merge feat id: \"mf1\"\n\
             merge feat id: \"mf1-dup\"\n\
             branch fix\n\
             commit id: \"x1\"\n\
             checkout main\n\
             merge fix id: \"mx1\"\n\
             checkout feat\n\
             commit id: \"f2\"\n\
             switch main\n\
             merge feat id: \"mf2\"\n\
             merge fix id: \"mx1-dup\"",
        );
        let names: Vec<&str> = g.branches.iter().map(|b| b.name.as_str()).collect();
        assert_eq!(names, ["main", "feat", "fix"]);
        assert_eq!(g.branches[1].order, Some(3.0));
        let ids: Vec<Option<&str>> = g.commits.iter().map(|c| c.id.as_deref()).collect();
        assert_eq!(ids, [Some("c0"), Some("f1"), Some("m1"), Some("mf1"), Some("x1"), Some("mx1"), Some("f2"), Some("mf2")]);
        assert_eq!(g.commits[2].branch, 0);
        assert_eq!(g.commits[3].parents, [2, 1]);
        assert_eq!(g.commits[5].parents, [3, 4]);
        assert_eq!(g.commits[7].parents, [5, 6]);
    }

    #[test]
    fn reaches_scratch_reuse_wraparound_and_cycles() {
        let commits = [node(vec![]), node(vec![0]), node(vec![0]), node(vec![1, 2]), node(vec![1])];
        let mut scratch = ReachScratch::default();
        assert!(reaches(&commits, 2, 2, &mut scratch));
        assert!(!reaches(&[], 0, 0, &mut scratch));
        assert!(!reaches(&commits, commits.len(), 0, &mut scratch));
        assert!(!reaches(&commits, 0, commits.len(), &mut scratch));
        assert!(!reaches(&commits, commits.len(), commits.len(), &mut scratch));
        // Early return leaves node 1 on the stack; later queries must clear stack and advance stamp.
        assert!(reaches(&commits, 3, 2, &mut scratch));
        assert!(!reaches(&commits, 2, 1, &mut scratch));
        assert!(reaches(&commits, 3, 0, &mut scratch));
        assert!(!reaches(&commits, 4, 2, &mut scratch));
        let seen_cap = scratch.seen_gen.capacity();
        let stack_cap = scratch.stack.capacity();
        assert!(reaches(&commits, 3, 0, &mut scratch));
        assert_eq!(scratch.seen_gen.capacity(), seen_cap);
        assert_eq!(scratch.stack.capacity(), stack_cap);

        // Wraparound u32::MAX -> 0 -> 1 clears poisoned entries matching the wrapped stamp.
        scratch.cur_gen = u32::MAX;
        scratch.seen_gen = vec![1; commits.len()];
        assert!(reaches(&commits, 3, 0, &mut scratch));
        assert_eq!(scratch.cur_gen, 1);
        assert!(!reaches(&commits, 1, 2, &mut scratch));
        assert_eq!(scratch.cur_gen, 2);

        let cyclic = [node(vec![0]), node(vec![2]), node(vec![1])];
        assert!(!reaches(&cyclic, 0, 1, &mut scratch));
        assert!(!reaches(&cyclic, 1, 0, &mut scratch));
        assert!(reaches(&cyclic, 1, 2, &mut scratch));

        let oob = [node(vec![2]), node(vec![])];
        assert!(!reaches(&oob, 0, 1, &mut scratch));
        assert!(!reaches(&oob, 0, 2, &mut scratch));
        let oob_with_valid = [node(vec![2, 1]), node(vec![])];
        assert!(reaches(&oob_with_valid, 0, 1, &mut scratch));
    }

    #[test]
    fn draw_reserves_lane_height_for_tagged_branches() {
        let paint = DiagramStyle::neutral(false);
        let extra = small(&paint).line_height + 2.0 * PAD[1] + 10.0;
        let lane_center = |s: &Scene, name: &str| {
            let l = s.labels.iter().find(|l| l.text == name).unwrap();
            [l.at[0] + l.size[0] / 2.0, l.at[1] + l.size[1] / 2.0]
        };
        let plain = draw(&git_graph("gitGraph\ncommit id: \"A\"\nbranch mid\ncommit id: \"B\"\nbranch bot\ncommit id: \"C\""), &paint).unwrap();
        let mid = draw(&git_graph("gitGraph\ncommit id: \"A\"\nbranch mid\ncommit id: \"B\" tag: \"v1\"\nbranch bot\ncommit id: \"C\""), &paint).unwrap();
        let outer = draw(&git_graph("gitGraph\ncommit id: \"A\" tag: \"v0\"\nbranch mid\ncommit id: \"B\"\nbranch bot\ncommit id: \"C\" tag: \"v2\""), &paint).unwrap();
        let ordered = draw(&git_graph("gitGraph\ncommit id: \"A\"\nbranch mid order: 2\ncommit id: \"B\"\nbranch bot order: 1\ncommit id: \"C\" tag: \"v1\""), &paint).unwrap();

        let gap = lane_center(&plain, "mid")[1] - lane_center(&plain, "main")[1];
        assert!(((lane_center(&plain, "bot")[1] - lane_center(&plain, "mid")[1]) - gap).abs() < 1e-3);
        assert!(((lane_center(&mid, "mid")[1] - lane_center(&mid, "main")[1]) - (gap + extra)).abs() < 1e-3);
        assert!(((lane_center(&mid, "bot")[1] - lane_center(&mid, "mid")[1]) - gap).abs() < 1e-3);
        assert!(((lane_center(&outer, "mid")[1] - lane_center(&outer, "main")[1]) - gap).abs() < 1e-3);
        assert!(((lane_center(&outer, "bot")[1] - lane_center(&outer, "mid")[1]) - (gap + extra)).abs() < 1e-3);
        assert!(((lane_center(&ordered, "bot")[1] - lane_center(&ordered, "main")[1]) - (gap + extra)).abs() < 1e-3);
        assert!(((lane_center(&ordered, "mid")[1] - lane_center(&ordered, "bot")[1]) - gap).abs() < 1e-3);

        let down_plain = draw(&git_graph("gitGraph TB:\ncommit id: \"commit-alpha\"\nbranch dev\ncommit id: \"commit-beta\""), &paint).unwrap();
        let down_tag = draw(&git_graph("gitGraph TB:\ncommit id: \"commit-alpha\"\nbranch dev\ncommit id: \"commit-beta\" tag: \"v1\""), &paint).unwrap();
        let dx_plain = lane_center(&down_plain, "dev")[0] - lane_center(&down_plain, "main")[0];
        let dx_tag = lane_center(&down_tag, "dev")[0] - lane_center(&down_tag, "main")[0];
        let tag_w = measure("v1", small(&paint)).size[0] + 2.0 * PAD[0];
        assert!(((dx_tag - dx_plain) - (tag_w + 10.0)).abs() < 1e-3);
    }
}
