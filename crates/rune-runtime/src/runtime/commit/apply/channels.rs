//! Per-node blur, paint colour, cold paint, and streaming word-reveal channel commits extracted
//! from `apply.rs`.

use super::*;

#[doc(hidden)] pub struct VisualChannelCtx<'a> {
    #[doc(hidden)] pub unseen: &'a mut crate::runtime::motion::unseen_presence::UnseenState,
    #[doc(hidden)] pub taffy: &'a LayoutEngine,
    #[doc(hidden)] pub old_scratch: &'a types::OldTreeScratch,
    #[doc(hidden)] pub undo: &'a types::CommitUndo,
    #[doc(hidden)] pub delta: &'a types::CommitDelta,
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub old: Option<usize>,
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub was_present: bool,
    #[doc(hidden)] pub instant: bool,
    #[doc(hidden)] pub riding: bool,
    #[doc(hidden)] pub hidden_snap: bool,
    #[doc(hidden)] pub mount_whole_enter: bool,
    #[doc(hidden)] pub first: bool,
    #[doc(hidden)] pub concealing: bool,
    #[doc(hidden)] pub keeps_flights: bool,
    #[doc(hidden)] pub reflow: bool,
    #[doc(hidden)] pub time_scaled: bool,
    #[doc(hidden)] pub now: f64,
    #[doc(hidden)] pub spring_l: Spring,
    #[doc(hidden)] pub spring_c: Spring,
    #[doc(hidden)] pub spring_tc: Spring,
    #[doc(hidden)] pub tx_commit: Commit,
    #[doc(hidden)] pub tx_unprompted: bool,
}

#[inline]
fn set_or_anim_scene<T: rune_motion::Animatable>(
    scene: &mut Scene,
    id: NodeId,
    p: Prop<T>,
    val: T,
    s: Spring,
    instant: bool,
) {
    if instant {
        scene_access::set_mounted(scene, id, p, val);
    } else {
        scene_access::animate_mounted(scene, id, p, val, s);
    }
}

/// Returns the pre-commit fill visible through any `group_fill`, `hover_fill`, or `press_fill`
/// replacement layer that this commit drops while changing the node's base `fill`.
///
/// Only dropped layers are folded in so replacement layers that stay authored on the new node are
/// not blended twice. Returns `None` when no dropped layer had a non-zero active weight.
#[cold]
#[inline(never)]
fn dropped_replacement_fill(
    scene: &Scene,
    old_view: &types::OldTreeView<'_>,
    old_slot: usize,
    old_node: &Node,
    new_node: &Node,
    focus_keyboard: bool,
    focus_path: Option<&str>,
) -> Option<Color> {
    if old_node.material.is_some() || new_node.material.is_some() {
        return None;
    }
    let old_cold = old_node.vis.cold.get()?;
    let new_cold = new_node.vis.cold.get();
    let within = |path: &str| {
        focus_path.is_some_and(|f| {
            f.strip_prefix(path)
                .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
        })
    };
    let old_focus_flat = old_node.focus.flat_within && within(old_node.path.as_str());
    let new_focus_flat = new_node.focus.flat_within && within(new_node.path.as_str());

    let dropped_group = old_cold
        .group_fill
        .filter(|_| new_cold.is_none_or(|c| c.group_fill.is_none()));
    let dropped_hover = (!old_focus_flat)
        .then_some(old_cold.hover_fill)
        .flatten()
        .filter(|_| new_focus_flat || new_cold.is_none_or(|c| c.hover_fill.is_none()));
    let dropped_press = old_cold
        .press_fill
        .filter(|_| new_cold.is_none_or(|c| c.press_fill.is_none()));
    if dropped_group.is_none() && dropped_hover.is_none() && dropped_press.is_none() {
        return None;
    }

    let id = old_node.id;
    let grp_v = if dropped_group.is_some() {
        let parent_group = if old_cold.group_motion.is_some() {
            0.0
        } else {
            let mut cur = old_view.old_parent_of(old_slot);
            let mut g = 0.0;
            while let Some(p) = cur {
                let Some(an) = old_view.old_node(p) else { break };
                if an.vis.tracks_hover_paint() || an.vis_flags.hover_group() {
                    g = scene_access::get_custom(scene, an.id, P_HOVER)
                        .unwrap_or(0.0)
                        .clamp(0.0, 1.0);
                    break;
                }
                cur = an.parent();
            }
            g
        };
        group_paint_lit(scene, focus_keyboard, focus_path, old_node, parent_group)
    } else {
        0.0
    };
    let hov_v = if dropped_hover.is_some() {
        scene_access::get_custom(scene, id, P_HOVER)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
    } else {
        0.0
    };
    let prs_v = if dropped_press.is_some() {
        scene_access::get_custom(scene, id, P_PRESS)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0)
    } else {
        0.0
    };
    let rest = scene_access::get_custom(scene, id, P_FILL).unwrap_or(old_node.vis.fill);
    let (resolved, weight) = paint_tracks::replace_color(
        rest,
        (dropped_group, grp_v),
        (dropped_hover, hov_v),
        (dropped_press, prs_v),
    );
    (weight > 0.0).then_some(resolved)
}

impl RuntimeCore {
    /// Commits blur, fill/border/text/hover/press/cold paint tracks, and streaming word-reveal
    /// frontiers for node `ctx.i`.
    #[doc(hidden)] pub fn apply_visual_channels(&mut self, ctx: VisualChannelCtx<'_>) {
        let VisualChannelCtx {
            unseen,
            taffy,
            old_scratch,
            undo,
            delta,
            i,
            old,
            id,
            was_present,
            instant,
            riding,
            hidden_snap,
            mount_whole_enter,
            first,
            concealing,
            keeps_flights,
            reflow,
            time_scaled,
            now,
            spring_l,
            spring_c,
            spring_tc,
            tx_commit,
            tx_unprompted,
        } = ctx;

        // A joined row's neighbour only rounds its corner (above); its paint lands with the commit.
        let instant = (instant && !riding)
            || hidden_snap
            || self.enters_unseen_at(
                unseen,
                self.tree.old_tree_view(old_scratch, undo),
                self.tree.prev_geom(taffy),
                apply_geom(&self.tree, taffy),
                delta,
                i,
                old,
            );
        let (live_colors, prev_cold, vis_cold_non_empty) = {
            let Self { tree, scene, kbd, .. } = self;
            let node = tree.node(i);
            let vis = &node.vis;
            if !node.live.iter().any(|b| b.property == crate::live::Property::Blur)
                && (vis.blur != 0.0 || (was_present && scene.store().has(id, prop::BLUR)))
            {
                if !instant && was_present && let Some(&anim) = vis.blur_motion.as_deref() {
                    if scene.store().target(id, prop::BLUR).or_else(|| scene.get(id, prop::BLUR))
                        != Some(vis.blur)
                    {
                        scene_access::animate_mounted(scene, id, prop::BLUR, vis.blur, anim);
                    }
                } else {
                    set_or_anim_scene(scene, id, prop::BLUR, vis.blur, spring_l, instant || !was_present);
                }
            }
            let old_view = tree.old_tree_view(old_scratch, undo);
            let old_node = old.and_then(|o| old_view.old_node(o));
            let (prev_fill, prev_border, prev_text, prev_hover, prev_press, prev_cold) =
                match old_node {
                    Some(o) => (
                        Some(o.vis.fill),
                        Some(o.vis.border()),
                        paint_tracks::text_color(o),
                        Some(o.vis.hover()),
                        Some(o.vis.press()),
                        !o.vis.cold.is_empty(),
                    ),
                    None => (None, None, None, None, None, false),
                };
            let live_colors = paint_tracks::live_colors(node);
            if !live_colors.fill {
                let seeded = if !instant
                    && prev_cold
                    && prev_fill != Some(vis.fill)
                    && let (Some(old_slot), Some(o)) = (old, old_node)
                {
                    dropped_replacement_fill(
                        scene,
                        &old_view,
                        old_slot,
                        o,
                        node,
                        kbd.focus.keyboard(),
                        kbd.focus.path(),
                    )
                } else {
                    None
                };
                if let Some(from) = seeded {
                    if from == vis.fill {
                        if scene.store().has(id, P_FILL) {
                            scene_access::snap_mounted(scene, id, P_FILL, vis.fill);
                        }
                    } else {
                        scene_access::snap_mounted(scene, id, P_FILL, from);
                        scene_access::animate_mounted(scene, id, P_FILL, vis.fill, spring_c);
                    }
                } else {
                    paint_tracks::commit_paint(scene, id, P_FILL, prev_fill, vis.fill, spring_c, instant);
                }
            }
            if vis.border_width() > 0.0 {
                let had_bottom = was_present && scene.store().has(id, P_BORDER_BOTTOM);
                if vis.border_bottom.is_some()
                    && !had_bottom
                    && let Some(c) = scene_access::get_custom(scene, id, P_BORDER).or(prev_border)
                {
                    // A solid border's bottom springs into the gradient rather than jumping.
                    scene_access::set_mounted(scene, id, P_BORDER_BOTTOM, c);
                }
                if !live_colors.border {
                    paint_tracks::commit_paint(scene, id, P_BORDER, prev_border, vis.border(), spring_c, instant);
                }
                if vis.border_bottom.is_some() || had_bottom {
                    set_or_anim_scene(scene, id, P_BORDER_BOTTOM, vis.border_bottom.unwrap_or(vis.border()), spring_c, instant);
                }
            }
            if !live_colors.text && let Some(c) = paint_tracks::text_color(node) {
                if let Some(&anim) = vis.text_color_motion.as_deref() {
                    paint_tracks::commit_paint_anim(scene, id, P_TEXT, prev_text, c, anim, instant);
                } else {
                    paint_tracks::commit_paint(scene, id, P_TEXT, prev_text, c, spring_tc, instant);
                }
            }
            if vis.cold.get().is_some_and(|c| c.icon.is_some())
                && (vis.icon_turn != 0.0 || (was_present && scene.store().has(id, P_ICON_TURN)))
            {
                if was_present && !scene.store().has(id, P_ICON_TURN) {
                    scene_access::set_mounted(scene, id, P_ICON_TURN, 0.0);
                }
                set_or_anim_scene(scene, id, P_ICON_TURN, vis.icon_turn, spring_l, instant || !was_present);
            }
            if vis.hover().a > 0.0
                || prev_hover.is_some_and(|h| h.a > 0.0)
                || (instant && was_present && scene.store().has(id, P_HOVER_C))
            {
                paint_tracks::commit_paint(scene, id, P_HOVER_C, prev_hover, vis.hover(), spring_c, instant);
            }
            if vis.press().a > 0.0
                || prev_press.is_some_and(|p| p.a > 0.0)
                || (instant && was_present && scene.store().has(id, P_PRESS_C))
            {
                paint_tracks::commit_paint(scene, id, P_PRESS_C, prev_press, vis.press(), spring_c, instant);
            }
            (live_colors, prev_cold, !vis.cold.is_empty())
        };
        let mut reveal_enters_unseen = None;
        if vis_cold_non_empty || prev_cold || self.motion.has_retreating_shadows(id) {
            if unseen.is_lazy()
                && !first
                && !concealing
                && !hidden_snap
                && !mount_whole_enter
                && self.tree.node(i).matched.is_none()
                && (!self.tree.node(i).vis.shadows.is_empty() || prev_cold || self.motion.has_retreating_shadows(id))
                && self.tree.node(i).text().is_some_and(|spec| spec.reveal >= 0.0)
                && !(tx_commit.snaps()
                    && !matches!(tx_commit, Commit::Unprompted)
                    && !(keeps_flights
                        && was_present
                        && self.motion.reveal_fading(id)
                        && (reflow || old.is_some_and(|o| {
                            self.tree.old_tree_view(old_scratch, undo).old_node(o).is_some_and(|on| on.vis.reflow_motion)
                        }))))
            {
                reveal_enters_unseen = Some(self.enters_unseen_at(
                    unseen,
                    self.tree.old_tree_view(old_scratch, undo),
                    self.tree.prev_geom(taffy),
                    apply_geom(&self.tree, taffy),
                    delta,
                    i,
                    old,
                ));
            }
            let Self { tree, scene, motion, paint, reduced_motion, .. } = self;
            let old_view = tree.old_tree_view(old_scratch, undo);
            if paint_tracks::commit_cold_paint_old(
                scene,
                &mut motion.retreating_shadows,
                &old_view,
                id,
                &tree.node(i).vis,
                old,
                live_colors,
                spring_c,
                spring_l,
                instant,
                *reduced_motion,
            ) {
                paint.record_moved([id]);
            }
        }

        // Streaming word reveal.
        if let Some(reveal_secs) = self.tree.node(i).text().filter(|spec| spec.reveal >= 0.0).map(|s| s.reveal) {
            // Closing a streaming cell or the whole table may only change
            // its line breaks. Keep the same byte frontier through that commit.
            let keep_reveal = keeps_flights
                && was_present
                && self.motion.reveal_fading(id)
                && (reflow || old.is_some_and(|o| {
                    self.tree.old_tree_view(old_scratch, undo).old_node(o).is_some_and(|on| on.vis.reflow_motion)
                }));
            let snapped = (tx_commit.snaps() && !matches!(tx_commit, Commit::Unprompted) && !keep_reveal)
                || first
                || concealing
                || hidden_snap
                || mount_whole_enter
                || reveal_enters_unseen.unwrap_or_else(|| {
                    self.enters_unseen_at(
                        unseen,
                        self.tree.old_tree_view(old_scratch, undo),
                        self.tree.prev_geom(taffy),
                        apply_geom(&self.tree, taffy),
                        delta,
                        i,
                        old,
                    )
                });
            let Self { tree, scene, motion, reduced_motion, .. } = self;
            let node = tree.node(i);
            if let Some(spec) = node.text() {
                let content = spec.display_str(node.input.as_deref());
                let now = if time_scaled { scene.store().node_time(id) } else { now };
                let fade = if *reduced_motion { reveal_secs.min(0.15) } else { reveal_secs };
                motion.commit_reveal(
                    id,
                    content,
                    fade,
                    spec.reveal_unit,
                    now,
                    time_scaled && scene.store().node_time_scale(id) != 1.0,
                    was_present,
                    snapped,
                    tx_unprompted,
                    node.virtual_mount(),
                    *reduced_motion,
                );
            }
        } else if !self.motion.reveals_is_empty()
            && (!was_present
                || (tx_commit.snaps() && !matches!(tx_commit, Commit::Unprompted))
                || concealing
                || hidden_snap
                || mount_whole_enter)
        {
            // A live animated commit keeps a negative-reveal node's tracked prefix and running
            // fade (see `El::reveal`), but a remount or snapping commit without `.reveal(...)`
            // must drop any retained reveal so settled text does not stay blank or mid-fade.
            self.motion.remove_reveal(id);
        }
    }
}
