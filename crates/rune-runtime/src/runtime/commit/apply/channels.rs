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

#[inline]
fn commit_seeded_paint<T: rune_motion::Animatable + PartialEq>(
    scene: &mut Scene,
    id: NodeId,
    p: Prop<T>,
    from: T,
    to: T,
    anim: impl Into<Anim>,
) {
    if from == to {
        if scene.store().has(id, p) {
            scene_access::snap_mounted(scene, id, p, to);
        }
    } else {
        scene_access::snap_mounted(scene, id, p, from);
        scene_access::animate_mounted(scene, id, p, to, anim);
    }
}

#[inline]
fn focus_within_path(focus_path: Option<&str>, path: &str) -> bool {
    focus_path.is_some_and(|f| {
        f.strip_prefix(path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

fn old_ancestor_group(
    scene: &Scene,
    old_view: &types::OldTreeView<'_>,
    old_slot: usize,
) -> f32 {
    let mut cur = old_view.old_parent_of(old_slot);
    while let Some(p) = cur {
        let Some(an) = old_view.old_node(p) else { break };
        if an.vis.tracks_hover_paint() || an.vis_flags.hover_group() {
            return scene_access::get_custom(scene, an.id, P_HOVER)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
        }
        cur = an.parent();
    }
    0.0
}

type ReplacementTracks = ((Option<Color>, f32), (Option<Color>, f32), (Option<Color>, f32));

/// Pre-commit `(group, hover, press)` replacement layers and active weights that this commit drops
/// while changing the node's base fill or border colour.
///
/// Only dropped layers are returned so replacement layers that stay authored on the new node are
/// not blended twice. Returns `None` when no dropped layer had a non-zero active weight.
#[cold]
#[inline(never)]
fn dropped_replacement_tracks(
    scene: &Scene,
    old_view: &types::OldTreeView<'_>,
    old_slot: usize,
    nodes: (&Node, &Node),
    old_layers: [Option<Color>; 3],
    new_layers: [Option<Color>; 3],
    focus: (bool, Option<&str>),
) -> Option<ReplacementTracks> {
    let (old_node, new_node) = nodes;
    let (focus_keyboard, focus_path) = focus;
    let old_focus_flat =
        old_node.focus.flat_within && focus_within_path(focus_path, old_node.path.as_str());
    let new_focus_flat =
        new_node.focus.flat_within && focus_within_path(focus_path, new_node.path.as_str());

    let dropped_group = old_layers[0].filter(|_| new_layers[0].is_none());
    let dropped_hover = (!old_focus_flat)
        .then_some(old_layers[1])
        .flatten()
        .filter(|_| new_focus_flat || new_layers[1].is_none());
    let dropped_press = old_layers[2].filter(|_| new_layers[2].is_none());
    if dropped_group.is_none() && dropped_hover.is_none() && dropped_press.is_none() {
        return None;
    }

    let id = old_node.id;
    let grp_v = if dropped_group.is_some() {
        let parent_group = if old_node.vis.group_motion.is_some() {
            0.0
        } else {
            old_ancestor_group(scene, old_view, old_slot)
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
    if grp_v <= 0.0 && hov_v <= 0.0 && prs_v <= 0.0 {
        return None;
    }
    Some(((dropped_group, grp_v), (dropped_hover, hov_v), (dropped_press, prs_v)))
}

/// Returns the pre-commit text or icon colour visible through any `group_color` (on the node) or
/// `press_color` (on the node or its nearest ancestor) that this commit drops while changing the
/// node's base `P_TEXT` colour.
#[cold]
#[inline(never)]
fn dropped_text_color(
    scene: &Scene,
    tree: &types::TreeState,
    old_view: &types::OldTreeView<'_>,
    old_slot: usize,
    new_slot: usize,
    old_node: &Node,
    prev_text: Color,
) -> Option<Color> {
    let new_node = tree.node(new_slot);
    let dropped_group = old_node
        .vis
        .cold
        .get()
        .and_then(|c| c.group_color)
        .filter(|_| new_node.vis.cold.get().is_none_or(|c| c.group_color.is_none()));
    let grp_v = if dropped_group.is_some() {
        let parent_group = if old_node.vis.group_motion.is_some() {
            0.0
        } else {
            old_ancestor_group(scene, old_view, old_slot)
        };
        group_lit(scene, old_node, parent_group)
    } else {
        0.0
    };

    let mut dropped_press = None;
    if scene.store().has_prop_bucket(P_PRESS.id) {
        let mut cur = Some(old_slot);
        let mut old_press = None;
        while let Some(s) = cur {
            let Some(an) = old_view.old_node(s) else { break };
            if let Some(pc) = an.vis.cold.get().and_then(|c| c.press_color) {
                old_press = Some((an.id, pc));
                break;
            }
            cur = an.parent();
        }
        if let Some((owner_id, pc)) = old_press {
            let prs_v = scene_access::get_custom(scene, owner_id, P_PRESS)
                .unwrap_or(0.0)
                .clamp(0.0, 1.0);
            if prs_v > 0.0 {
                let mut ncur = Some(new_slot);
                let mut new_keeps_press = false;
                while let Some(s) = ncur {
                    let an = tree.node(s);
                    if an.vis.cold.get().is_some_and(|c| c.press_color.is_some()) {
                        new_keeps_press =
                            scene_access::get_custom(scene, an.id, P_PRESS).unwrap_or(0.0) > 0.0;
                        break;
                    }
                    ncur = an.parent();
                }
                if !new_keeps_press {
                    dropped_press = Some((pc, prs_v));
                }
            }
        }
    }

    if grp_v <= 0.0 && dropped_press.is_none() {
        return None;
    }
    let mut c = scene_access::get_custom(scene, old_node.id, P_TEXT).unwrap_or(prev_text);
    if let Some(g) = dropped_group && grp_v > 0.0 {
        c = if grp_v >= 1.0 { g } else { c.mix(g, grp_v) };
    }
    if let Some((p, prs_v)) = dropped_press {
        c = if prs_v >= 1.0 { p } else { c.mix(p, prs_v) };
    }
    Some(c)
}

/// Returns the pre-commit brightness visible through any `hover_brightness` or `press_brightness`
/// that this commit drops while changing the node's base `brightness`.
#[cold]
#[inline(never)]
fn dropped_replacement_brightness(
    scene: &Scene,
    old_node: &Node,
    new_node: &Node,
    focus_path: Option<&str>,
) -> Option<f32> {
    let old_cold = old_node.vis.cold.get()?;
    let new_cold = new_node.vis.cold.get();
    let old_focus_flat =
        old_node.focus.flat_within && focus_within_path(focus_path, old_node.path.as_str());
    let new_focus_flat =
        new_node.focus.flat_within && focus_within_path(focus_path, new_node.path.as_str());
    let dropped_hover = (!old_focus_flat)
        .then_some(old_cold.hover_brightness)
        .flatten()
        .filter(|_| new_focus_flat || new_cold.is_none_or(|c| c.hover_brightness.is_none()));
    let dropped_press = old_cold
        .press_brightness
        .filter(|_| new_cold.is_none_or(|c| c.press_brightness.is_none()));
    if dropped_hover.is_none() && dropped_press.is_none() {
        return None;
    }
    let id = old_node.id;
    let mut b = scene_access::get_custom(scene, id, P_BRIGHTNESS).unwrap_or(old_node.vis.brightness);
    let mut applied = false;
    if let Some(hb) = dropped_hover {
        let hov_v = scene_access::get_custom(scene, id, P_HOVER).unwrap_or(0.0).clamp(0.0, 1.0);
        if hov_v > 0.0 {
            b = if hov_v >= 1.0 { hb } else { b + (hb - b) * hov_v };
            applied = true;
        }
    }
    if let Some(pb) = dropped_press {
        let prs_v = scene_access::get_custom(scene, id, P_PRESS).unwrap_or(0.0).clamp(0.0, 1.0);
        if prs_v > 0.0 {
            b = if prs_v >= 1.0 { pb } else { b + (pb - b) * prs_v };
            applied = true;
        }
    }
    applied.then_some(b)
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
            let focus = (kbd.focus.keyboard(), kbd.focus.path());
            if !live_colors.fill {
                let seeded = if !instant
                    && prev_cold
                    && prev_fill != Some(vis.fill)
                    && node.material.is_none()
                    && let (Some(old_slot), Some(o)) = (old, old_node)
                    && o.material.is_none()
                    && let Some(oc) = o.vis.cold.get()
                {
                    let nc = vis.cold.get();
                    dropped_replacement_tracks(
                        scene,
                        &old_view,
                        old_slot,
                        (o, node),
                        [oc.group_fill, oc.hover_fill, oc.press_fill],
                        [
                            nc.and_then(|c| c.group_fill),
                            nc.and_then(|c| c.hover_fill),
                            nc.and_then(|c| c.press_fill),
                        ],
                        focus,
                    )
                    .map(|tracks| {
                        let rest = scene_access::get_custom(scene, id, P_FILL).unwrap_or(o.vis.fill);
                        paint_tracks::replace_color(rest, tracks.0, tracks.1, tracks.2).0
                    })
                } else {
                    None
                };
                if let Some(from) = seeded {
                    commit_seeded_paint(scene, id, P_FILL, from, vis.fill, spring_c);
                } else {
                    paint_tracks::commit_paint(scene, id, P_FILL, prev_fill, vis.fill, spring_c, instant);
                }
            }
            if vis.border_width() > 0.0 {
                let had_bottom = was_present && scene.store().has(id, P_BORDER_BOTTOM);
                let to_border = vis.border();
                let to_bottom = vis.border_bottom.unwrap_or(to_border);
                let prev_bottom =
                    old_node.map(|o| o.vis.border_bottom.unwrap_or_else(|| o.vis.border()));
                let border_changed = !live_colors.border && prev_border != Some(to_border);
                let bottom_changed =
                    (vis.border_bottom.is_some() || had_bottom) && prev_bottom != Some(to_bottom);
                let dropped_border = if !instant
                    && prev_cold
                    && (border_changed || bottom_changed)
                    && let (Some(old_slot), Some(o)) = (old, old_node)
                    && o.vis.border_width() > 0.0
                    && let Some(oc) = o.vis.cold.get()
                {
                    let nc = vis.cold.get();
                    dropped_replacement_tracks(
                        scene,
                        &old_view,
                        old_slot,
                        (o, node),
                        [oc.group_border, oc.hover_border, oc.press_border],
                        [
                            nc.and_then(|c| c.group_border),
                            nc.and_then(|c| c.hover_border),
                            nc.and_then(|c| c.press_border),
                        ],
                        focus,
                    )
                } else {
                    None
                };
                let prev_border_live = (vis.border_bottom.is_some() && !had_bottom)
                    .then(|| scene_access::get_custom(scene, id, P_BORDER).or(prev_border))
                    .flatten();
                if !live_colors.border {
                    if border_changed && let Some(tracks) = dropped_border {
                        let rest = scene_access::get_custom(scene, id, P_BORDER)
                            .or(prev_border)
                            .unwrap_or(to_border);
                        let from =
                            paint_tracks::replace_color(rest, tracks.0, tracks.1, tracks.2).0;
                        commit_seeded_paint(scene, id, P_BORDER, from, to_border, spring_c);
                    } else {
                        paint_tracks::commit_paint(scene, id, P_BORDER, prev_border, to_border, spring_c, instant);
                    }
                }
                if vis.border_bottom.is_some() || had_bottom {
                    if bottom_changed && let Some(tracks) = dropped_border {
                        let rest_bot = if had_bottom {
                            scene_access::get_custom(scene, id, P_BORDER_BOTTOM).or(prev_bottom)
                        } else {
                            prev_border_live
                        }
                        .unwrap_or(to_bottom);
                        let from_bot =
                            paint_tracks::replace_color(rest_bot, tracks.0, tracks.1, tracks.2).0;
                        commit_seeded_paint(scene, id, P_BORDER_BOTTOM, from_bot, to_bottom, spring_c);
                    } else {
                        if let Some(c) = prev_border_live {
                            // A solid border's bottom springs into the gradient rather than jumping.
                            scene_access::set_mounted(scene, id, P_BORDER_BOTTOM, c);
                        }
                        set_or_anim_scene(scene, id, P_BORDER_BOTTOM, to_bottom, spring_c, instant);
                    }
                }
            }
            if !live_colors.text && let Some(c) = paint_tracks::text_color(node) {
                let seeded = if !instant
                    && let Some(pt) = prev_text
                    && pt != c
                    && (prev_cold || scene.store().has_prop_bucket(P_PRESS.id))
                    && let (Some(old_slot), Some(o)) = (old, old_node)
                {
                    dropped_text_color(scene, tree, &old_view, old_slot, i, o, pt)
                } else {
                    None
                };
                if let Some(from) = seeded {
                    let anim = vis
                        .text_color_motion
                        .as_deref()
                        .copied()
                        .unwrap_or_else(|| spring_tc.into());
                    commit_seeded_paint(scene, id, P_TEXT, from, c, anim);
                } else if let Some(&anim) = vis.text_color_motion.as_deref() {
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
            let Self { tree, scene, motion, paint, kbd, reduced_motion, .. } = self;
            let old_view = tree.old_tree_view(old_scratch, undo);
            if !instant
                && prev_cold
                && let Some(o) = old.and_then(|s| old_view.old_node(s))
                && o.vis.brightness != tree.node(i).vis.brightness
                && !tree
                    .node(i)
                    .vis
                    .brightness_motion
                    .as_deref()
                    .is_some_and(|a| matches!(a.curve, rune_motion::Curve::Instant))
                && let Some(from_b) =
                    dropped_replacement_brightness(scene, o, tree.node(i), kbd.focus.path())
            {
                scene_access::snap_mounted(scene, id, P_BRIGHTNESS, from_b);
            }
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
