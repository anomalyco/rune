//! Loop tracks, wake deadlines, and animated scene/shadow paint sampling.
use super::*;

#[inline]
fn arm_wake(slot: &mut Option<(f64, f64)>, wake: f64, at: f64) {
    if slot.is_none_or(|w| wake < w.0) {
        *slot = Some((wake, at));
    }
}

#[inline]
fn set_sequence_prop<T: rune_motion::Animatable + PartialEq>(
    scene: &mut Scene,
    id: NodeId,
    p: Prop<T>,
    value: T,
    playing: bool,
) {
    let due = if playing {
        (!scene.store().is_animating(id, p))
            .then(|| scene.get(id, p))
            .flatten()
    } else {
        scene.store().target(id, p)
    };
    if due != Some(value) {
        scene.set(id, p, value);
    }
}

impl MotionState {
    #[inline]
    #[doc(hidden)] pub fn loops_active(&self) -> bool {
        self.loops_active
    }

    #[inline]
    #[doc(hidden)] pub fn reset_loops_active(&mut self) {
        self.loops_active = false;
    }

    #[inline]
    #[doc(hidden)] pub fn mark_loops_active(&mut self, active: bool) {
        self.loops_active |= active;
    }

    #[inline]
    #[doc(hidden)] pub fn loop_track(&self, id: NodeId) -> Option<&rune_motion::LoopTrack> {
        self.loops.get(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn has_loop(&self, id: NodeId) -> bool {
        self.loops.contains_key(&id)
    }

    #[inline]
    #[doc(hidden)] pub fn loops_is_empty(&self) -> bool {
        self.loops.is_empty()
    }

    #[cfg(any(test, feature = "test-helpers"))]
    #[inline]
    #[doc(hidden)] pub fn loops_len(&self) -> usize {
        self.loops.len()
    }

    #[inline]
    #[doc(hidden)] pub fn loop_active(&self, id: NodeId, node_time: f64) -> bool {
        self.loops.get(&id).is_some_and(|l| l.active(node_time))
    }

    /// Whether reduced motion holds node `id`'s loop at its calm pose (`LoopTrack::held`). Read
    /// from the track, not the node: a node that dropped its loop keeps a cooling track with the
    /// spec it had. A node without a track is held whenever motion is reduced.
    #[inline]
    #[doc(hidden)] pub fn loop_held(&self, id: NodeId, reduced_motion: bool) -> bool {
        reduced_motion && self.loops.get(&id).is_none_or(|l| l.held(true))
    }

    /// Whether node `id`'s loop changes what paint draws from frame to frame: it plays and
    /// reduced motion doesn't hold it, or reduced motion holds it and its held pose is still
    /// easing to rest (`LoopTrack::held_still`: its element dropped the loop, or took it back).
    #[inline]
    #[doc(hidden)] pub fn loop_runs(&self, id: NodeId, node_time: f64, reduced_motion: bool) -> bool {
        self.loops.get(&id).is_some_and(|l| if l.held(reduced_motion) { !l.held_still(node_time, reduced_motion) } else { l.active(node_time) })
    }

    #[inline]
    #[doc(hidden)] pub fn loop_offset(
        &self,
        id: NodeId,
        time: f64,
        reduced_motion: bool,
    ) -> Option<[f32; 2]> {
        self.loops.get(&id)?.offset(time, reduced_motion)
    }

    #[inline]
    #[doc(hidden)] pub fn loop_wake(&self) -> Option<(f64, f64)> {
        [self.loop_wake, self.image_wake, self.scroll_hold_wake]
            .into_iter()
            .flatten()
            .min_by(|a, b| a.0.total_cmp(&b.0))
    }

    #[inline]
    #[doc(hidden)] pub fn clear_loop_wake(&mut self) {
        self.loop_wake = None;
        self.image_wake = None;
        self.scroll_hold_wake = None;
    }

    #[inline]
    #[doc(hidden)] pub fn raw_loop_wake(&self) -> Option<(f64, f64)> {
        self.loop_wake
    }

    #[inline]
    #[doc(hidden)] pub fn image_wake(&self) -> Option<(f64, f64)> {
        self.image_wake
    }

    #[inline]
    #[doc(hidden)] pub fn scroll_hold_wake(&self) -> Option<(f64, f64)> {
        self.scroll_hold_wake
    }

    #[inline]
    #[doc(hidden)] pub fn set_scroll_hold_wake(&mut self, wake: Option<(f64, f64)>) {
        self.scroll_hold_wake = wake;
    }

    #[inline]
    #[doc(hidden)] pub fn set_raw_loop_wake(&mut self, wake: Option<(f64, f64)>) {
        self.loop_wake = wake;
    }

    #[inline]
    #[doc(hidden)] pub fn set_loop_wake(&mut self, wake: (f64, f64)) {
        self.loop_wake = Some(wake);
    }

    #[inline]
    #[doc(hidden)] pub fn arm_loop_wake(&mut self, wake: f64, at: f64) {
        arm_wake(&mut self.loop_wake, wake, at);
    }

    #[inline]
    #[doc(hidden)] pub fn arm_image_wake(&mut self, wake: f64, at: f64) {
        arm_wake(&mut self.image_wake, wake, at);
    }

    #[inline]
    #[doc(hidden)] pub fn clear_image_wake(&mut self) {
        self.image_wake = None;
    }

    /// Reconciles loop tracks after a commit, catching running loops up on the app clock first.
    /// `lands` (an explicit `tx.commit.lands()`) finishes every finite track and snaps every
    /// track's envelope; `instant` (e.g. `Tx::instant` or `El::instant_changes`) snaps only tracks
    /// whose enabled state actually toggles on this commit, leaving already-cooling/warming tracks
    /// and other running finite tracks undisturbed; `reduced_motion` does both only for the tracks
    /// it holds, so an essential one plays out and eases in and out as it does without it. Periodic
    /// loops keep their phase either way (`LoopTrack::finish`).
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn sync_loops(
        &mut self,
        nodes: &[Node],
        _geom: types::NodeGeom<'_>,
        node_index: &NodeIndex,
        matched_or_loop: &[usize],
        present_len: usize,
        scene: &Scene,
        t: f64,
        clock: f64,
        time_scale: f32,
        time_scaled: bool,
        any_loop: bool,
        lands: bool,
        instant: bool,
        reduced_motion: bool,
    ) {
        self.catch_loops_up(scene, t, clock, time_scale);
        if !any_loop && self.loops.is_empty() {
            return;
        }
        let tail_start = present_len.min(nodes.len());
        debug_assert!(
            matched_or_loop.windows(2).all(|w| w[0] < w[1]),
            "sync_loops expects matched_or_loop sorted strictly ascending",
        );
        debug_assert!(
            matched_or_loop.iter().all(|&i| i < tail_start),
            "sync_loops expects matched_or_loop indices within 0..present_len",
        );
        debug_assert!(
            if any_loop {
                nodes[..tail_start]
                    .iter()
                    .enumerate()
                    .all(|(i, n)| n.looping.is_none() || matched_or_loop.binary_search(&i).is_ok())
            } else {
                nodes.iter().all(|n| n.looping.is_none())
            },
            "sync_loops: matched_or_loop or any_loop missed a looping node",
        );
        if any_loop {
            for i in matched_or_loop.iter().copied().chain(tail_start..nodes.len()) {
                let Some(n) = nodes.get(i) else {
                    continue;
                };
                if n.hidden() {
                    continue;
                }
                let Some(&spec) = n.looping.as_deref() else {
                    continue;
                };
                let nt = if time_scaled {
                    scene.store().node_time(n.id)
                } else {
                    t
                };
                let toggle_snap = instant || n.instant_changes();
                let times = n.cold.get().and_then(|c| c.loop_times);
                let start = self.loop_start(scene, n.id, nt);
                let track = self
                    .loops
                    .entry(n.id)
                    .and_modify(|l| {
                        let toggled = !l.is_enabled();
                        l.retime_with_times_at(spec, times, nt, start);
                        l.set_enabled(
                            true,
                            nt,
                            lands || (toggle_snap && toggled) || l.held(reduced_motion),
                        );
                    })
                    .or_insert_with(|| match times {
                        Some(count) => rune_motion::LoopTrack::with_times(spec, count, start),
                        None => rune_motion::LoopTrack::new(spec, start),
                    });
                if lands || track.held(reduced_motion) {
                    track.finish();
                }
            }
        }
        if !self.loops.is_empty() {
            for (&id, l) in &mut self.loops {
                let node = node_index.get(&id).and_then(|&i| nodes.get(i));
                if node.is_some_and(|n| !n.hidden() && n.looping.is_some()) {
                    continue;
                }
                let nt = if time_scaled {
                    scene.store().node_time(id)
                } else {
                    t
                };
                let toggle_snap = instant || node.is_some_and(|n| n.instant_changes());
                let toggled = l.is_enabled();
                l.set_enabled(
                    false,
                    nt,
                    lands || (toggle_snap && toggled) || l.held(reduced_motion),
                );
            }
        }
    }

    /// Writes each active slide loop's current offset, each moving sequence's translate and
    /// rotate (on top of `El::offset` and `El::rotate`), and each non-icon `Rotation` /
    /// `RotationPaced` loop's turn (on top of `El::rotate`) into `scene` before stepping tracks.
    ///
    /// Icon leaves keep their glyph `RotationSlot` fast path and do not touch `prop::ROTATION`.
    /// A moving sequence writes while it plays. When it isn't playing it writes only when the
    /// channel's target isn't the pose it holds: a waiting one-shot holds its first beat (so a
    /// change lands there at once), and a finished one rests on its last beat, which is where
    /// commit aims `El::offset` and `El::rotate` (`Sequence::rest`), so later changes spring. A
    /// repeating sequence that hasn't started holds its first beat, its rest too. A dropped
    /// sequence or rotation loop writes nothing, and commit springs the element home. A channel a
    /// live binding owns (`El::live_offset`, `El::live_rotation`) is left alone.
    #[inline]
    #[doc(hidden)] pub fn step_loops_into_scene(
        &self,
        nodes: &[Node],
        geom: types::NodeGeom<'_>,
        node_index: &NodeIndex,
        scene: &mut Scene,
        reduced_motion: bool,
    ) {
        if self.loops.is_empty() {
            return;
        }
        self.step_loops_into_scene_cold(nodes, geom, node_index, scene, reduced_motion);
    }

    /// [`Self::step_loops_into_scene`] backed by `TreeState` slot helpers.
    #[inline]
    #[doc(hidden)] pub fn step_loops_into_scene_tree(
        &self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &mut Scene,
        reduced_motion: bool,
    ) {
        if self.loops.is_empty() {
            return;
        }
        self.step_loops_into_scene_tree_cold(tree, geom, scene, reduced_motion);
    }

    #[cold]
    #[inline(never)]
    fn step_loops_into_scene_cold(
        &self,
        nodes: &[Node],
        geom: types::NodeGeom<'_>,
        node_index: &NodeIndex,
        scene: &mut Scene,
        reduced_motion: bool,
    ) {
        self.step_loops_into_scene_with(geom, scene, reduced_motion, |id| node_index.get(id).map(|&i| &nodes[i]));
    }

    #[cold]
    #[inline(never)]
    fn step_loops_into_scene_tree_cold(
        &self,
        tree: &types::TreeState,
        geom: types::NodeGeom<'_>,
        scene: &mut Scene,
        reduced_motion: bool,
    ) {
        self.step_loops_into_scene_with(geom, scene, reduced_motion, |&id| tree.slot_of_id(id).map(|i| tree.node(i)));
    }

    #[cold]
    #[inline(never)]
    fn step_loops_into_scene_with<'a>(
        &self,
        geom: types::NodeGeom<'_>,
        scene: &mut Scene,
        reduced_motion: bool,
        mut node_of: impl FnMut(&NodeId) -> Option<&'a Node>,
    ) {
        for (id, track) in &self.loops {
            let Some(n) = node_of(id) else {
                continue;
            };
            if n.hidden() {
                continue;
            }
            let now = scene.store().node_time(*id);
            if let Some([x, y]) = track.offset(now, reduced_motion) {
                let x = if x != 0.0 && n.flow() == crate::el::Flow::Rtl && n.vis.mirror_rtl { -x } else { x };
                let (nw, nh) = geom.size(n); let offset = rune_motion::Vec2::new(x * nw, y * nh);
                if scene.get(*id, prop::OFFSET) != Some(offset) {
                    scene.set(*id, prop::OFFSET, offset);
                }
            } else if let Some(([x, y], turn)) = track.motion(now, reduced_motion) {
                let playing = track.active(now);
                let live = |p: crate::live::Property| n.live.iter().any(|b| b.property == p);
                if !live(crate::live::Property::Offset) {
                    let offset = rune_motion::Vec2::new(n.vis.offset[0] + x, n.vis.offset[1] + y);
                    set_sequence_prop(scene, *id, prop::OFFSET, offset, playing);
                }
                if !live(crate::live::Property::Rotation) {
                    set_sequence_prop(scene, *id, prop::ROTATION, n.vis.rotate + turn, playing);
                }
            } else if n.vis.icon.is_none()
                && let Some(turn) = track.rotation(now, reduced_motion)
            {
                let playing = track.active(now) && !track.held(reduced_motion);
                if !n.live.iter().any(|b| b.property == crate::live::Property::Rotation) {
                    set_sequence_prop(scene, *id, prop::ROTATION, n.vis.rotate + turn, playing);
                }
            }
        }
    }
}

impl RuntimeCore {
    #[doc(hidden)] pub fn set_or_anim<T: rune_motion::Animatable>(
        &mut self,
        id: NodeId,
        p: Prop<T>,
        val: T,
        s: Spring,
        instant: bool,
    ) {
        if instant {
            self.scene.set(id, p, val);
        } else {
            self.scene.animate(id, p, val, s);
        }
    }

    #[doc(hidden)] pub fn color(&self, id: NodeId, prop: Prop<Color>, rest: Color) -> Color {
        scene_color(&self.scene, id, prop, rest)
    }

    /// Shadow `k` of node `id` with its geometry where its spring and any `ShadowSequence` loop have it.
    #[doc(hidden)] pub fn shadow_at(
        &self,
        id: NodeId,
        k: usize,
        sh: &crate::el::Shadow,
    ) -> crate::el::Shadow {
        shadow_at_in(&self.scene, &self.motion, self.reduced_motion, id, k, sh)
    }

    /// Alpha multiplier applied to shadow `k` of node `id` by a `ShadowSequence` loop (`1.0` otherwise).
    #[doc(hidden)] pub fn shadow_loop_alpha(&self, id: NodeId, k: usize) -> f32 {
        shadow_loop_alpha_in(&self.scene, &self.motion, self.reduced_motion, id, k)
    }

    /// Maximum outward shadow bleed in pixels for node `id`, covering both authored and retreating shadows.
    #[inline]
    #[doc(hidden)] pub fn shadow_bleed_px(
        &self,
        id: NodeId,
        shadows: &[crate::el::Shadow],
        blur_mul: f32,
        include_inset: bool,
        scale: f32,
    ) -> f32 {
        let retreating = self.motion.retreating_shadows_of(id);
        if shadows.is_empty() && retreating.is_empty() {
            return 0.0;
        }
        let mut acc = 0.0f32;
        for (k, sh) in shadows.iter().enumerate() {
            if include_inset || !sh.inset {
                let at = self.shadow_at(id, k, sh);
                acc = acc.max((at.x.abs() + at.y.abs() + at.spread.max(0.0) + at.blur * blur_mul) * scale);
            }
        }
        for rs in retreating {
            let sh = rs.shadow;
            if include_inset || !sh.inset {
                acc = acc.max((sh.x.abs() + sh.y.abs() + sh.spread.max(0.0) + sh.blur * blur_mul) * scale);
            }
        }
        acc
    }
}

#[inline]
#[doc(hidden)] pub fn scene_color(scene: &Scene, id: NodeId, prop: Prop<Color>, rest: Color) -> Color {
    if scene.store().is_animating(id, prop) {
        scene.get(id, prop).unwrap_or(rest)
    } else {
        rest
    }
}

#[inline]
fn shadow_loop_pose_in(
    scene: &Scene,
    motion: &MotionState,
    reduced_motion: bool,
    id: NodeId,
    k: usize,
) -> Option<(rune_motion::ShadowBeat, f32)> {
    if k != 0 {
        return None;
    }
    motion
        .loop_track(id)?
        .shadow_pose(scene.store().node_time(id), reduced_motion)
}

#[doc(hidden)] pub fn shadow_at_in(
    scene: &Scene,
    motion: &MotionState,
    reduced_motion: bool,
    id: NodeId,
    k: usize,
    sh: &crate::el::Shadow,
) -> crate::el::Shadow {
    let base = match P_SHADOW_GEO.get(k) {
        Some(&prop)
            if scene.store().active_len() > 0
                && scene.store().is_animating(id, prop) =>
        {
            match scene.get(id, prop) {
                Some(g) => crate::el::Shadow {
                    x: g.x,
                    y: g.y,
                    blur: g.w.max(0.0),
                    spread: g.h,
                    ..*sh
                },
                None => *sh,
            }
        }
        _ => *sh,
    };
    if let Some((beat, w)) = shadow_loop_pose_in(scene, motion, reduced_motion, id, k) {
        let lerp = |a: f32, b: f32| a + (b - a) * w;
        return crate::el::Shadow {
            x: lerp(base.x, beat.x),
            y: lerp(base.y, beat.y),
            blur: lerp(base.blur, beat.blur).max(0.0),
            spread: lerp(base.spread, beat.spread),
            ..base
        };
    }
    base
}

#[doc(hidden)] pub fn shadow_loop_alpha_in(
    scene: &Scene,
    motion: &MotionState,
    reduced_motion: bool,
    id: NodeId,
    k: usize,
) -> f32 {
    shadow_loop_pose_in(scene, motion, reduced_motion, id, k).map_or(1.0, |(beat, w)| {
        (1.0 + (beat.alpha - 1.0) * w).clamp(0.0, 1.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_node(id: u64, looping: bool, hidden: bool) -> Node {
        let mut n = Node {
            id: NodeId(id),
            path: types::NodePath::empty(),
            key: types::NodeKey::NONE,
            handlers: Default::default(),
            cold: types::NodeColdSlot::NONE,
            vis: Visual::default(),
            taffy: rune_layout::SlotId::default(),
            epoch: 1,
            flags: types::NodeFlags::default(),
            parent_idx: types::ParentIdx::NONE,
            role_tag: crate::el::RoleTag::GROUP,
            vis_flags: crate::el::VisualFlags::default(),
            hover_within_idx: types::NodeTables::NO_HOVER_WITHIN,
            motion_idx: types::NodeTables::DEFAULT_MOTION,
            geom_flags: types::NodeGeomFlags::ZERO,
            layout_flags: types::NodeLayoutFlags::default(),
            lang_idx: types::NodeTables::NO_LANG,
        };
        if looping {
            n.cold.rare.looping = Some(Box::new(rune_motion::LoopSpec::rotation(1.0)));
        }
        if hidden {
            n.flags.set(types::NodeFlags::HIDDEN, true);
        }
        n
    }

    fn index_for(nodes: &[Node]) -> NodeIndex {
        let mut idx = NodeIndex::default();
        for (i, n) in nodes.iter().enumerate() {
            idx.insert(n.id, i);
        }
        idx
    }

    #[test]
    fn sync_loops_tracks_present_exiting_hidden_dropped_and_removed_nodes() {
        let scene = Scene::new();
        let layout = crate::runtime::LayoutEngine::with_capacity(0);
        let geom = types::NodeGeom::from_layout(&layout);
        let mut motion = MotionState::new();

        // Present: plain (0), active loop (1), hidden loop (2), active loop (3); exiting tail: loop (4).
        let nodes = vec![
            test_node(10, false, false),
            test_node(11, true, false),
            test_node(12, true, true),
            test_node(13, true, false),
            test_node(14, true, false),
        ];
        let idx = index_for(&nodes);
        motion.sync_loops(&nodes, geom, &idx, &[0, 1, 2, 3], 4, &scene, 0.0, 0.0, 1.0, false, true, false, false, false);
        assert!(motion.loop_track(NodeId(10)).is_none());
        assert!(motion.loop_track(NodeId(11)).is_some_and(|l| l.is_enabled()));
        assert!(motion.loop_track(NodeId(12)).is_none());
        assert!(motion.loop_track(NodeId(13)).is_some_and(|l| l.is_enabled()));
        assert!(motion.loop_track(NodeId(14)).is_some_and(|l| l.is_enabled()));

        // Hide 11, unhide 12, drop loop from 13, remove 14 from nodes/node_index.
        let nodes = vec![
            test_node(10, false, false),
            test_node(11, true, true),
            test_node(12, true, false),
            test_node(13, false, false),
        ];
        let idx = index_for(&nodes);
        motion.sync_loops(&nodes, geom, &idx, &[1, 2], 4, &scene, 0.1, 0.1, 1.0, false, true, false, true, false);
        assert!(motion.loop_track(NodeId(11)).is_some_and(|l| !l.is_enabled()));
        assert!(motion.loop_track(NodeId(12)).is_some_and(|l| l.is_enabled()));
        assert!(motion.loop_track(NodeId(13)).is_some_and(|l| !l.is_enabled()));
        assert!(motion.loop_track(NodeId(14)).is_some_and(|l| !l.is_enabled()));

        // Removing the last looping node disables 12 even when any_loop is false.
        let nodes = vec![test_node(10, false, false)];
        let idx = index_for(&nodes);
        motion.sync_loops(&nodes, geom, &idx, &[], 1, &scene, 0.2, 0.2, 1.0, false, false, false, false, false);
        assert!(motion.loop_track(NodeId(12)).is_some_and(|l| !l.is_enabled()));
    }
}
