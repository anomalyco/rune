//! A run of already visible faces uses its trailing face as its coordinate. Reordering
//! selects the real rows immediately; only the presented seam is shared. A row passing
//! between two faces opens that seam as its presented edge reaches it.
use super::*;

#[derive(Clone, Copy, Debug)]
struct Face {
    row: NodeId,
    ink: NodeId,
    height: f32,
}

#[derive(Clone, Copy, Debug)]
enum Boundary {
    Joined { raw_from: f32 },
    Opening { between: NodeId },
}

#[derive(Clone, Copy, Debug)]
#[doc(hidden)] pub struct Seam {
    top: Face,
    bottom: Face,
    from: f32,
    raw: f32,
    boundary: Boundary,
}

impl RuntimeCore {
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn join_live_rows(
        &self,
        stack: &mut Stack,
        old_view: &types::OldTreeView<'_>,
        geom: types::NodeGeom<'_>,
        rows: &[usize],
        list: &crate::el::virtual_list::VirtualList,
        range: &std::ops::Range<usize>,
    ) {
        let old = std::mem::take(&mut stack.seams);
        if stack.reorder.is_empty() && old.is_empty() {
            return;
        }
        let mut previous: Option<(usize, Face, f32)> = None;
        for (at, &r) in rows.iter().enumerate() {
            let rn = self.tree.node(r);
            let Some(key) = rn.vis.row_face else { continue };
            if !rn.whole() || rn.streaming() || rn.instant_changes() {
                previous = None;
                continue;
            }
            let Some(i) = self.tree.walk_present_from(r).find(|&j| self.tree.node(j).named(key)) else {
                previous = None;
                continue;
            };
            let in_node = self.tree.node(i);
            let face = Face { row: rn.id, ink: in_node.id, height: geom.h(in_node) };
            let seen = rn
                .key
                .as_deref()
                .is_some_and(|k| list.index_of(k).is_some_and(|p| range.contains(&p)) && list.drawn.iter().any(|s| s == k));
            let Some(ink) = old_view
                .old_slot_by_id(face.ink, Some(i))
                .and_then(|oi| self.paint.drawn.get(oi).map(|&d| (oi, d)))
                .filter(|&(_, d)| seen && d[3] > 0.0 && (d[3] - geom.h(in_node)).abs() < 0.1)
                .map(|(oi, d)| self.spatial_offset_xywh_old(old_view, oi, d))
            else {
                previous = None;
                continue;
            };
            let Some((prev, top, edge)) = previous.replace((at, face, ink[1] + ink[3])) else { continue };
            let joined = prev + 1 == at;
            let was_joined = stack.order.windows(2).any(|w| w == [top.row, face.row]);
            let kept = old.iter().find(|s| s.top.row == top.row && s.bottom.row == face.row);
            if !joined && !was_joined && kept.is_none() {
                continue;
            }
            if kept.is_none() && stack.reorder.jump(top.row) == 0.0 && stack.reorder.jump(face.row) == 0.0 {
                continue;
            }
            let from = ink[1] - edge;
            let raw = kept.map_or(from, |s| s.raw);
            let boundary =
                if joined { Boundary::Joined { raw_from: raw } } else { Boundary::Opening { between: self.tree.node(rows[prev + 1]).id } };
            stack.seams.push(Seam { top, bottom: face, from, raw, boundary });
        }
    }

    #[doc(hidden)] pub fn place_joined_rows(&mut self) {
        for stack in self.motion.stacks.values_mut().filter(|s| !s.seams.is_empty()) {
            // Trailing to leading: a third face inherits the same boundary, not a new spring.
            for seam in stack.seams.iter_mut().rev() {
                let indices = |f: Face| Some((self.tree.index_of_id(f.row)?, self.tree.index_of_id(f.ink)?));
                let (Some((a, i)), Some((b, j))) = (indices(seam.top), indices(seam.bottom)) else { continue };
                let geom = self.tree.geom(&self.commit.layout);
                if geom.h(self.tree.node(i)) != seam.top.height || geom.h(self.tree.node(j)) != seam.bottom.height {
                    continue;
                }
                let top = |row: usize, ink: usize, dy: &[f32]| {
                    scene_access::presented_at(scene_access::SceneReadCtx::new(&self.tree, &self.commit.layout, &self.scene), ink, self.tree.node(ink).id).map(|p| {
                        p.rect.y
                            + std::iter::successors(
                                self.tree.contains_descendant(row, ink).then_some(ink),
                                |&k| (k != row).then(|| self.tree.parent_of(k)).flatten(),
                            )
                                .map(|k| dy.get(k).copied().unwrap_or(0.0))
                                .sum::<f32>()
                    })
                };
                let (Some(ay), Some(by)) = (top(a, i, &self.paint.row_dy), top(b, j, &self.paint.row_dy)) else { continue };
                let end = ay + geom.h(self.tree.node(i));
                let raw = by - end;
                let goal = geom.target_of(self.tree.node(j), geom.origin(j))[1] - geom.target_of(self.tree.node(i), geom.origin(i))[3];
                let want = match seam.boundary {
                    Boundary::Joined { raw_from } => {
                        let left = if (raw_from - goal).abs() < 0.01 { 0.0 } else { ((raw - goal) / (raw_from - goal)).clamp(0.0, 1.0) };
                        goal + (seam.from - goal) * left
                    }
                    Boundary::Opening { between } => {
                        let Some(k) = self.tree.index_of_id(between) else { continue };
                        let Some(y) = top(k, k, &self.paint.row_dy) else { continue };
                        let depth = geom.target_of(self.tree.node(k), geom.origin(k))[3] - geom.target_of(self.tree.node(i), geom.origin(i))[3];
                        let t = ((y + self.paint.row_h_at(k) - end) / depth.max(1.0)).clamp(0.0, 1.0);
                        seam.from + (raw - seam.from) * t * t * (3.0 - 2.0 * t)
                    }
                };
                seam.raw = raw;
                let delta = raw - want;
                if delta != 0.0 || !self.paint.row_dy.is_empty() {
                    self.paint.ensure_growth_rows(self.tree.slot_cap());
                    self.paint.row_dy[a] += delta;
                    if !self.paint.row_dy_exact.is_empty() {
                        self.paint.row_dy_exact[a] += f64::from(delta);
                    }
                }
                // These complete faces were both visible before the reorder and have not
                // grown. Only their surrounding room changes. Don't composite their words
                // through a reveal layer; new rows and streaming edges retain their masks.
                if !self.paint.row_mask.is_empty() {
                    for r in [a, b] {
                        if self.motion.grows.get(&self.tree.node(r).id).is_some_and(|g| g.whole && g.linear_edge) {
                            self.paint.row_mask[r] = -1.0;
                        }
                    }
                }
            }
            if !stack.moving
                && !stack
                    .seams
                    .iter()
                    .any(|s| [s.top.row, s.bottom.row].iter().any(|&id| self.scene.store().is_animating(id, prop::OFFSET)))
            {
                stack.seams.clear();
            }
        }
    }
}
