//! Per-frame intentional cuts recorded while tracing (`--trace`), plus `El::motion_intent` cut
//! mapping (`STEP` -> `POSITION | SIZE`, `CUT` -> `TRANSITION | OPACITY`).
//!
//! Nothing is recorded when tracing is off, so untraced frames pay only a single `bool` check.
use super::*;
use crate::el::motion::MotionIntent;
use rune_motion::Intent;

/// Maps authored [`MotionIntent`] cut traits to `rune_motion::Intent` bits for `--trace`.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn declared_cuts(m: MotionIntent) -> u32 {
    let mut bits = 0u32;
    if m.contains(MotionIntent::STEP) {
        bits |= Intent::POSITION | Intent::SIZE;
    }
    if m.contains(MotionIntent::CUT) {
        bits |= Intent::TRANSITION | Intent::OPACITY;
    }
    bits
}

/// Cuts landed on the current frame while tracing: per-node intent bits for staying/mounting
/// nodes, deferred post-build entrance landings (`land_unseen_entrances`), and paths of nodes
/// unmounted at once (for `ai` records in `--trace`).
#[derive(Debug, Default)]
#[doc(hidden)] pub struct Landed {
    #[doc(hidden)] pub nodes: HashMap<NodeId, u32>,
    pending_next_build: Vec<(NodeId, u32)>,
    #[doc(hidden)] pub gone: HashMap<String, u32>,
}

impl Landed {
    #[inline]
    #[doc(hidden)] pub fn begin_frame(&mut self) {
        self.nodes.clear();
        self.gone.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn flush_pending(&mut self) {
        if !self.pending_next_build.is_empty() {
            for (id, bits) in self.pending_next_build.drain(..) {
                if bits != 0 {
                    *self.nodes.entry(id).or_default() |= bits;
                }
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn note(&mut self, id: NodeId, bits: u32) {
        if bits != 0 {
            *self.nodes.entry(id).or_default() |= bits;
        }
    }

    #[inline]
    #[doc(hidden)] pub fn note_next_build(&mut self, id: NodeId, bits: u32) {
        if bits != 0 {
            self.pending_next_build.push((id, bits));
        }
    }

    #[inline]
    #[doc(hidden)] pub fn note_gone(&mut self, path: &str, bits: u32) {
        if bits != 0 {
            if let Some(entry) = self.gone.get_mut(path) {
                *entry |= bits;
            } else {
                self.gone.insert(path.to_owned(), bits);
            }
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn of(&self, id: NodeId) -> u32 {
        if self.nodes.is_empty() { 0 } else { self.nodes.get(&id).copied().unwrap_or(0) }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn gone(&self) -> &HashMap<String, u32> {
        &self.gone
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_map(&mut self.nodes, 16);
        crate::runtime::rest::shrink_vec(&mut self.pending_next_build, 16);
        crate::runtime::rest::shrink_map(&mut self.gone, 16);
    }
}

/// Collects ids from `old_nodes` that carry `MotionIntent::CUT` (own or inherited from an
/// ancestor in `old_nodes` or a surviving parent in `nodes[..present_len]`).
#[doc(hidden)] pub fn collect_cut_declared(
    old_nodes: &[Node],
    old_ids: &[NodeId],
    nodes: &[Node],
    present_len: usize,
    node_index: &NodeIndex,
) -> HashSet<NodeId> {
    let mut out = HashSet::default();
    let any = old_nodes.iter().any(|n| {
        !n.is_moved_stub() && n.vis.cold.get().is_some_and(|c| c.motion_intent.contains(MotionIntent::CUT))
    }) || nodes[..present_len]
        .iter()
        .any(|n| n.vis.cold.get().is_some_and(|c| c.motion_intent.contains(MotionIntent::CUT)));
    if !any {
        return out;
    }
    for o in old_nodes {
        if o.is_moved_stub() {
            continue;
        }
        let own = o.vis.motion_intent.contains(MotionIntent::CUT);
        let parent_id = o.parent().and_then(|p| old_ids.get(p).copied());
        if own || parent_id.is_some_and(|pid| out.contains(&pid)) {
            out.insert(o.id);
        } else if let Some(&pi) = parent_id.and_then(|pid| node_index.get(&pid)).filter(|&&i| i < present_len) {
            let mut cur = Some(pi);
            let mut steps = 0usize;
            while let Some(k) = cur {
                if nodes[k].vis.motion_intent.contains(MotionIntent::CUT) {
                    out.insert(o.id);
                    break;
                }
                steps += 1;
                if steps >= present_len {
                    break;
                }
                cur = nodes[k].parent();
            }
        }
    }
    out
}

impl RuntimeCore {
    /// Records `POSITION` and/or `SIZE` when `apply` lands a present node's frame at once
    /// because of `El::instant_changes` or being out of sight.
    #[doc(hidden)] pub fn note_landed_frame(&mut self, id: NodeId, scene_rect: MRect, frame_anim: LayoutAnim) {
        let Some(prev) = self.scene.get(id, prop::FRAME) else { return };
        let mut bits = 0u32;
        if (frame_anim.x == Anim::INSTANT && (prev.x - scene_rect.x).abs() > 1e-4)
            || (frame_anim.y == Anim::INSTANT && (prev.y - scene_rect.y).abs() > 1e-4)
        {
            bits |= Intent::POSITION;
        }
        if (frame_anim.x == Anim::INSTANT && (prev.w - scene_rect.w).abs() > 1e-4)
            || (frame_anim.y == Anim::INSTANT && (prev.h - scene_rect.h).abs() > 1e-4)
        {
            bits |= Intent::SIZE;
        }
        self.motion.landed.note(id, bits);
    }

    /// Records `SHAPE` / `OPACITY` when `apply` lands a present node's radius or opacity at once
    /// because of `El::instant_changes` or being out of sight.
    #[doc(hidden)] pub fn note_landed_visuals(
        &mut self,
        node: &Node,
        out_of_sight: bool,
        riding: bool,
        joins: bool,
    ) {
        let id = node.id;
        let mut bits = 0u32;
        let radius_cut = (node.instant_changes() && !riding && !joins) || out_of_sight;
        if radius_cut
            && self.scene.get(id, prop::RADIUS).is_some_and(|prev| {
                prev.0.iter().zip(node.vis.radii()).any(|(a, b)| (a - b).abs() > 1e-4)
            })
        {
            bits |= Intent::SHAPE;
        }
        let opacity_cut = ((node.instant_changes() && !riding) || out_of_sight)
            && !node.live.iter().any(|b| b.property == crate::live::Property::Opacity);
        if opacity_cut
            && self.scene.get(id, prop::OPACITY).is_some_and(|prev| (prev - node.vis.opacity).abs() > 1e-4)
        {
            bits |= Intent::OPACITY;
        }
        self.motion.landed.note(id, bits);
    }

    /// Records `POSITION` / `SIZE` when `apply` lands a present node's offset, scale, or rotation
    /// at once under `El::instant_changes`.
    #[doc(hidden)] pub fn note_landed_transforms(
        &mut self,
        node: &Node,
        sequence_rest: Option<([f32; 2], f32)>,
        sequence_playing: bool,
        reorder_jump: f32,
    ) {
        let id = node.id;
        let mut bits = 0u32;
        if (node.looping.is_none() || (sequence_rest.is_some() && !sequence_playing))
            && !node.live.iter().any(|b| b.property == crate::live::Property::Offset)
            && reorder_jump == 0.0
        {
            let lift = sequence_rest.map_or([0.0; 2], |(t, _)| t);
            let to = [node.vis.offset[0] + lift[0], node.vis.offset[1] + lift[1]];
            let prev = self.scene.get(id, prop::OFFSET).unwrap_or(rune_motion::Vec2::ZERO);
            if (prev.x - to[0]).abs() > 1e-4 || (prev.y - to[1]).abs() > 1e-4 {
                bits |= Intent::POSITION;
            }
        }
        let prev_scale = self.scene.get(id, P_SCALE).unwrap_or(1.0);
        if (prev_scale - node.static_scale).abs() > 1e-4 {
            bits |= Intent::POSITION | Intent::SIZE;
        }
        if !sequence_playing && !node.live.iter().any(|b| b.property == crate::live::Property::Rotation) {
            let turn = node.vis.rotate + sequence_rest.map_or(0.0, |(_, r)| r);
            let prev_rot = self.scene.get(id, prop::ROTATION).unwrap_or(0.0);
            if (prev_rot - turn).abs() > 1e-4 {
                bits |= Intent::POSITION | Intent::SIZE;
            }
        }
        if !node.live.iter().any(|b| b.property == crate::live::Property::RotateY) {
            let prev_ry = self.scene.get(id, P_ROTATE_Y).unwrap_or(0.0);
            if (prev_ry - node.vis.rotate_y).abs() > 1e-4 {
                bits |= Intent::POSITION | Intent::SIZE;
            }
        }
        if !node.live.iter().any(|b| b.property == crate::live::Property::RotateX) {
            let prev_rx = self.scene.get(id, P_ROTATE_X).unwrap_or(0.0);
            if (prev_rx - node.vis.rotate_x).abs() > 1e-4 {
                bits |= Intent::POSITION | Intent::SIZE;
            }
        }
        self.motion.landed.note(id, bits);
    }

    /// Records `MotionIntent::CUT` nodes whose exit just finished and are about to be pruned.
    #[doc(hidden)] pub fn note_pruned_declared_cuts(&mut self, old: &[Node]) {
        if !old.iter().any(|n| n.vis.cold.get().is_some_and(|c| c.motion_intent.contains(MotionIntent::CUT))) {
            return;
        }
        let len = old.len();
        for (i, n) in old.iter().enumerate() {
            if self.scene.contains(n.id) {
                continue;
            }
            let mut cur = Some(i);
            let mut steps = 0usize;
            while let Some(k) = cur {
                if old[k].vis.motion_intent.contains(MotionIntent::CUT) {
                    self.motion.landed.note_gone(n.path.as_str(), Intent::TRANSITION | Intent::OPACITY);
                    break;
                }
                steps += 1;
                if steps >= len {
                    break;
                }
                cur = old[k].parent();
            }
        }
    }

    /// Per-path cut intent bits for `--trace`: inherited `El::motion_intent(STEP | CUT)` plus
    /// this frame's landed cuts (`El::instant_changes` and Rune's unseen landings).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)] pub fn trace_cut_intents(&self) -> HashMap<&str, u32> {
        let has_landed = !self.motion.landed.nodes.is_empty();
        let has_declared = self.tree.walk_nodes().any(|(_, n)| {
            n.vis.cold.get().is_some_and(|c| declared_cuts(c.motion_intent) != 0)
        });
        let mut out: HashMap<&str, u32> = HashMap::default();
        if !has_landed && !has_declared {
            return out;
        }
        let len = self.tree.live_len();
        for (i, n) in self.tree.walk_nodes() {
            let mut bits = self.motion.landed.of(n.id);
            if has_declared {
                bits |= declared_cuts(n.vis.motion_intent);
            }
            let entering = has_landed && matches!(self.scene.phase(n.id), Some(PresencePhase::Entering));
            let mut p = n.parent();
            let mut steps = 0usize;
            while let Some(pi) = p {
                let anc = self.tree.node(pi);
                if has_declared {
                    bits |= declared_cuts(anc.vis.motion_intent);
                }
                if has_landed {
                    let anc_bits = self.motion.landed.of(anc.id);
                    bits |= anc_bits & Intent::POSITION;
                    if !entering {
                        bits |= anc_bits & (Intent::OPACITY | Intent::TRANSITION);
                    }
                }
                steps += 1;
                if steps >= len {
                    break;
                }
                p = anc.parent();
            }
            if has_landed && n.above.is_some() {
                let mut cur = anchor::step_up_tree(&self.tree, i);
                let mut asteps = 0usize;
                while let Some(ai) = cur {
                    bits |= self.motion.landed.of(self.tree.node(ai).id) & Intent::POSITION;
                    asteps += 1;
                    if asteps >= len {
                        break;
                    }
                    cur = anchor::step_up_tree(&self.tree, ai);
                }
            }
            if bits != 0 {
                *out.entry(n.path.as_str()).or_default() |= bits;
            }
        }
        out
    }

    /// Paths unmounted at once on this frame because of `El::instant_changes`, `MotionIntent::CUT`,
    /// or Rune's unseen-presence cuts, for `ai` records in `--trace`.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn trace_gone_cuts(&self) -> &HashMap<String, u32> {
        self.motion.landed.gone()
    }
}
