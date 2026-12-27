//! On-demand listing of reachable inline links from the last presented frame
//! (`Runtime::links`, `Tx::find_links`).

#![forbid(unsafe_code)]

use crate::runtime::{RuntimeCore, ShownLink, intersect};

/// Sample fractions inside a clipped line box `[x0, y0, x1, y1]`, midpoint first so
/// unobstructed lines finish after one hit test while partially covered lines remain
/// listed when an exposed part still accepts a primary press.
const PROBE_FRACS: [(f32, f32); 9] = [
    (0.5, 0.5),
    (0.25, 0.5),
    (0.75, 0.5),
    (0.1, 0.5),
    (0.9, 0.5),
    (0.5, 0.25),
    (0.5, 0.75),
    (0.25, 0.25),
    (0.75, 0.75),
];

#[inline]
fn sample_in(lo: f32, hi: f32, frac: f32) -> f32 {
    let v = lo + (hi - lo) * frac;
    if v < hi { v } else { lo }
}

impl RuntimeCore {
    fn link_line_reachable(&self, i: usize, k: usize, box_pt: [f32; 4]) -> bool {
        let [x0, y0, x1, y1] = box_pt;
        PROBE_FRACS.iter().any(|&(fx, fy)| {
            let x = sample_in(x0, x1, fx);
            let y = sample_in(y0, y1, fy);
            self.primary_target(x, y) == Some(i) && self.link_at(i, x, y) == Some(k)
        })
    }

    /// Reachable inline links from the last presented frame whose `id` starts with `prefix`,
    /// in layout order, with one clipped `[x, y, w, h]` box per line that a primary press can
    /// reach.
    pub fn links(&self, prefix: &str) -> Vec<ShownLink> {
        let s = self.env.scale;
        if !self.tree.built || !(s > 0.0 && s.is_finite()) {
            return Vec::new();
        }
        let window = [0.0, 0.0, self.viewport.0, self.viewport.1];
        if window[2] <= 0.0 || window[3] <= 0.0 {
            return Vec::new();
        }
        let mut out = Vec::new();
        for (i, n) in self.tree.walk_nodes() {
            if self.tree.node_is_secure(i) {
                continue;
            }
            let Some(spec) = n.text().filter(|t| !t.cold.links.is_empty()) else {
                continue;
            };
            if !prefix.is_empty() && !spec.cold.links.iter().any(|l| l.id.starts_with(prefix)) {
                continue;
            }
            if self.subtree_exiting(i)
                || self.subtree_unmounted(i)
                || !self.allowed(i)
                || self.node_disabled(i)
            {
                continue;
            }
            let Some(p) = self.scene_presented_at(i, n.id) else {
                continue;
            };
            let Some(d) = self.paint.drawn.get(i).copied() else {
                continue;
            };
            if d[2] <= 0.0 || d[3] <= 0.0 {
                continue;
            }
            let rect = self.offset_rect_for_presented(i, [d[0], d[1], d[0] + d[2], d[1] + d[3]]);
            let clip_pt = self.presented_node_clip_px(i, rect[1]).map(|v| v / s);
            let mut within = intersect(clip_pt, window);
            let turn = if self.paint.turn_scratch.is_empty() {
                None
            } else {
                self.turn_of(i)
            };
            let self_clips = n.scroll.is_some()
                || n.vis.clip.is_some()
                || n.vis.clip_radius.is_some()
                || !p.mask.is_none();
            if self_clips {
                let own = match &turn {
                    Some(t) => t.bbox(rect.map(|v| v * s)).map(|v| v / s),
                    None => rect,
                };
                within = intersect(within, own);
            }
            if within[2] <= within[0] || within[3] <= within[1] {
                continue;
            }
            if turn.is_none() {
                let node_vis = intersect(rect, within);
                if node_vis[2] <= node_vis[0] || node_vis[3] <= node_vis[1] {
                    continue;
                }
            }
            let mut boxes = self.link_boxes_matching(i, rect, |l| l.id.starts_with(prefix));
            if boxes.is_empty() {
                continue;
            }
            if !boxes.is_sorted_by_key(|&(k, _)| k) {
                boxes.sort_by_key(|&(k, _)| k);
            }
            let (hovered, _, _) = self.link_states(i);
            let focused = self
                .edit
                .link_focus()
                .filter(|_| self.kbd.focus.path() == Some(&n.path));
            let mut cur_k: Option<usize> = None;
            let mut lines: Vec<[f32; 4]> = Vec::new();
            let flush = |cur_k: Option<usize>,
                         lines: &mut Vec<[f32; 4]>,
                         out: &mut Vec<ShownLink>| {
                if let Some(k) = cur_k
                    && !lines.is_empty()
                    && let Some(l) = spec.cold.links.get(k)
                {
                    out.push(ShownLink {
                        id: l.id.clone(),
                        lines: std::mem::take(lines),
                        hovered: hovered == Some(k),
                        focused: focused == Some(k),
                    });
                }
            };
            for (k, raw) in boxes {
                if cur_k != Some(k) {
                    flush(cur_k, &mut lines, &mut out);
                    cur_k = Some(k);
                }
                let r = match &turn {
                    Some(t) => t.bbox(raw.map(|v| v * s)).map(|v| v / s),
                    None => raw,
                };
                let c = intersect(r, within);
                if !c.iter().all(|v| v.is_finite()) || c[2] <= c[0] || c[3] <= c[1] {
                    continue;
                }
                if self.link_line_reachable(i, k, c) {
                    lines.push([c[0], c[1], c[2] - c[0], c[3] - c[1]]);
                }
            }
            flush(cur_k, &mut lines, &mut out);
        }
        out
    }
}
