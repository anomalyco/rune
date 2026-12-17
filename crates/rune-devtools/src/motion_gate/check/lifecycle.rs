//! What happens over a run's life rather than in one motion: rows that move after loading
//! with the view (`load-motion`), motion that never settles, a row remounted under a new key,
//! a key shown twice, a flight that lands out of sight, and frames asked for after the end.

use std::collections::HashSet;

use rune_core::fx::{FxHashMap, FxHashSet};

use super::{EXITING, Finding, INK, Recording, Snap, Track, area, on_window, rule, seen, short};

#[doc(hidden)] pub fn check(rec: &Recording, loops: &HashSet<usize>, out: &mut Vec<Finding>) {
    let size = rec.size;
    let n = rec.frames;
    let tr = &rec.tracks;
    let input_frames: Vec<usize> = rec.inputs.iter().map(|i| i.0).collect();
    let born = |t: &Track| t.frames.first().map(|f| f.0);

    // Rows that loaded with the view stay put after their first frame.
    for &load in &rec.loads {
        let quiet_until = input_frames.iter().chain(&rec.loads).copied().filter(|&k| k > load + 1).min().unwrap_or(n);
        let mut hits: Vec<(usize, Finding)> = Vec::new();
        for (i, t) in tr.iter().enumerate() {
            let Some(b) = born(t) else { continue };
            if b < load || b > load + 2 || loops.contains(&i) { continue; }
            let Some(first) = t.at(b + 1).copied() else { continue };
            for k in b + 2..quiet_until.min(n) {
                let Some(s) = t.at(k) else { break };
                let dy = (0..4).map(|a| (s.rect[a] - first.rect[a]).abs()).fold(0.0, f32::max);
                let dop = (s.op - first.op).abs();
                if (dy > rule("load-motion") || dop > 0.1) && seen(s, size) {
                    hits.push((i, Finding { kind: "load-motion", element: short(&t.path), frame: k,
                        detail: format!("loaded at frame {b}, then {} by frame {k}", if dy > rule("load-motion") { format!("moved {dy:.1} pt") } else { format!("faded {:.2} → {:.2}", first.op, s.op) }) }));
                    break;
                }
            }
        }
        let set: FxHashSet<usize> = hits.iter().map(|h| h.0).collect();
        for (i, f) in hits {
            if !tr[i].parent.is_some_and(|p| set.contains(&p)) { out.push(f); }
        }
    }

    // Settling: nothing but loops changes in the last half second, if it's well after input.
    let last_input = input_frames.iter().copied().max().unwrap_or(0);
    let hz = super::safe_hz(rec.hz);
    let tail = (0.5 * hz) as usize;
    if n > tail && n - tail > last_input.saturating_add((0.5 * hz) as usize) {
        let mut still: Vec<(usize, f32)> = Vec::new();
        for (i, t) in tr.iter().enumerate() {
            if loops.contains(&i) { continue; }
            let fs: Vec<&(usize, Snap)> = t.frames.iter().filter(|f| f.0 >= n - tail).collect();
            let moved = fs.windows(2).map(|w| (0..4).map(|a| (w[1].1.rect[a] - w[0].1.rect[a]).abs()).fold((w[1].1.op - w[0].1.op).abs(), f32::max)).fold(0.0, f32::max);
            if moved > rule("never-settles") && fs.iter().any(|f| seen(&f.1, size)) { still.push((i, moved)); }
        }
        let set: FxHashSet<usize> = still.iter().map(|s| s.0).collect();
        for (i, moved) in still {
            if tr[i].parent.is_some_and(|p| set.contains(&p)) { continue; }
            out.push(Finding { kind: "never-settles", element: short(&tr[i].path), frame: n - tail, detail: format!("still moving {moved:.2} pt/frame in the last 0.5 s") });
        }
    }
    // Words that leave as the same words mount: a row remounted under a new key.
    let window = rule("remount") as usize;
    let leaving = |i: usize, k: usize| {
        let mut p = Some(i);
        while let Some(j) = p {
            if tr[j].at(k).is_some_and(|s| s.flags & EXITING != 0) { return true; }
            p = tr[j].parent;
        }
        false
    };
    fn words_at(t: &Track, k: usize) -> Option<&str> {
        t.words.iter().rfind(|w| w.0 <= k).map(|w| w.1.as_str()).or(t.text.as_deref())
    }
    // The same element under another key: its path differs in one segment. (An item moving to
    // another list, or turning into another element, is a different element on purpose.)
    let rekeyed = |a: &str, b: &str| {
        let (a, b) = (a.trim_end_matches(" (leaving)"), b.trim_end_matches(" (leaving)"));
        // Walks both paths' segments in step, with no `Vec` per pair: a second difference or
        // a length mismatch rules the pair out.
        let (mut a, mut b) = (a.split('/'), b.split('/'));
        let mut differ = 0usize;
        loop {
            match (a.next(), b.next()) {
                (Some(x), Some(y)) => {
                    if x != y {
                        differ += 1;
                        if differ > 1 { return false; }
                    }
                }
                (None, None) => return differ == 1,
                _ => return false,
            }
        }
    };
    for (i, t) in tr.iter().enumerate() {
        let Some(k) = t.frames.windows(2).find(|w| w[1].0 == w[0].0 + 1 && w[0].0 > rec.start && !leaving(i, w[0].0) && leaving(i, w[1].0) && seen(&w[0].1, size)).map(|w| w[1].0) else { continue };
        let Some(words) = words_at(t, k).filter(|w| w.trim().len() >= 8) else { continue };
        if let Some(copy) = tr.iter().enumerate().find(|&(j, o)| j != i && rekeyed(&t.path, &o.path)
            && born(o).is_some_and(|b| b > rec.start && b + window >= k && b <= k + window && !leaving(j, b) && words_at(o, b) == Some(words))).map(|(_, o)| o) {
            out.push(Finding { kind: "remount", element: short(&t.path), frame: k, detail: format!("\"{}\" leaves as a copy mounts at {}", super::series::head(words, 40), short(&copy.path)) });
        }
    }
    // Rune names a second sibling under one key `key#dupN`: the same thing shows twice.
    for t in tr.iter().filter(|t| t.path.rsplit('/').next().is_some_and(|s| s.contains("#dup"))) {
        if let Some((k, _)) = t.frames.iter().find(|f| f.1.op >= rule("faint") && f.1.vis[2] > 0.0 && f.1.vis[3] > 0.0) {
            out.push(Finding { kind: "twice", element: short(&t.path), frame: *k, detail: "a second element under its key".into() });
        }
    }
    // A flight draws unclipped and keeps its size, so one that lands out of view (below the
    // window, or under a clip) shows whole all the way there, then vanishes the frame it rests.
    let window = (1.5 * hz) as usize;
    let mut unseen: FxHashMap<usize, usize> = FxHashMap::default();
    for (i, t) in tr.iter().enumerate() {
        let fs = &t.frames;
        let hit = (1..fs.len()).find(|&j| {
            let ((ka, a), (kb, b)) = (fs[j - 1], fs[j]);
            let whole = a.rect[2] >= 4.0 && a.rect[3] >= 4.0 && area(&a.vis) >= 0.9 * area(&a.rect);
            let still = (0..4).all(|x| (a.rect[x] - b.rect[x]).abs() < 0.5);
            let shown = a.op >= rule("faint") && a.flags & INK != 0 && (a.flags | b.flags) & EXITING == 0;
            if kb != ka + 1 || !whole || !still || !shown || area(&on_window(&b.vis, size)) >= 1.0 { return false; }
            fs[..j].iter().rev().take_while(|f| f.0 + window >= ka).any(|f| {
                let same_size = (2..4).all(|x| (f.1.rect[x] - a.rect[x]).abs() < 1.0);
                let travel = (f.1.rect[0] - a.rect[0]).abs() + (f.1.rect[1] - a.rect[1]).abs();
                same_size && seen(&f.1, size) && travel >= rule("lands-unseen")
            })
        });
        let Some(j) = hit else { continue };
        let k = fs[j].0;
        unseen.insert(i, k);
        if t.parent.and_then(|p| unseen.get(&p)) == Some(&k) { continue; }
        out.push(Finding { kind: "lands-unseen", element: short(&t.path), frame: k, detail: "travelled in view, then its clip hid it where it rests".into() });
    }
    if let Some(q) = rec.quiet_from {
        let from = q.saturating_add((f64::from(rule("wakes-after-end")) * hz) as usize);
        if let Some(k) = (from..n).find(|&k| rec.awake.get(k) == Some(&true)) {
            out.push(Finding { kind: "wakes-after-end", element: "frame".into(), frame: k, detail: format!("asked for a frame {:.2} s after the motion ended", (k - q) as f64 / hz) });
        }
    }
}
