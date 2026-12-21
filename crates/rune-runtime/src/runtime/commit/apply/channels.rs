//! Per-node blur, paint colour, cold paint, and streaming word-reveal channel commits extracted
//! from `apply.rs`.

use super::*;

#[doc(hidden)] pub struct VisualChannelCtx<'a> {
    #[doc(hidden)] pub nodes: &'a [Node],
    #[doc(hidden)] pub unseen: &'a mut crate::runtime::motion::unseen_presence::UnseenState,
    #[doc(hidden)] pub skip: &'a [memo_reuse::CleanApplySpan],
    #[doc(hidden)] pub taffy: &'a LayoutEngine,
    #[doc(hidden)] pub overrides: &'a HashMap<NodeId, MRect>,
    #[doc(hidden)] pub origins: &'a [[f32; 2]],
    #[doc(hidden)] pub last: &'a mut paint_tracks::Finder,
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

impl RuntimeCore {
    /// Commits blur, fill/border/text/hover/press/cold paint tracks, and streaming word-reveal
    /// frontiers for node `ctx.i`.
    #[doc(hidden)] pub fn apply_visual_channels(&mut self, ctx: VisualChannelCtx<'_>) {
        let VisualChannelCtx {
            nodes,
            unseen,
            skip,
            taffy,
            overrides,
            origins,
            last,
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
        let (instant, vis) = (
            (instant && !riding)
                || hidden_snap
                || self.enters_unseen_at(
                    unseen,
                    nodes,
                    self.tree.prev_geom(taffy),
                    types::NodeGeom::curr(taffy, overrides, &self.tree.exiting_boxes, &[], origins),
                    skip,
                    last,
                    i,
                    old,
                ),
            &nodes[i].vis,
        );
        if !nodes[i].live.iter().any(|b| b.property == crate::live::Property::Blur)
            && (vis.blur != 0.0 || (was_present && self.scene.store().has(id, prop::BLUR)))
        {
            if !instant && was_present && let Some(&anim) = vis.blur_motion.as_deref() {
                if self.scene.store().target(id, prop::BLUR).or_else(|| self.scene.get(id, prop::BLUR))
                    != Some(vis.blur)
                {
                    self.scene.animate(id, prop::BLUR, vis.blur, anim);
                }
            } else {
                self.set_or_anim(id, prop::BLUR, vis.blur, spring_l, instant || !was_present);
            }
        }
        let (prev_fill, prev_border, prev_text, prev_hover, prev_press, prev_cold) =
            match paint_tracks::prev_node(&self.tree.nodes, nodes, old, i) {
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
        let live_colors = paint_tracks::live_colors(&nodes[i]);
        if !live_colors.fill {
            paint_tracks::commit_paint(&mut self.scene, id, P_FILL, prev_fill, vis.fill, spring_c, instant);
        }
        if vis.border_width() > 0.0 {
            let had_bottom = was_present && self.scene.store().has(id, P_BORDER_BOTTOM);
            if vis.border_bottom.is_some()
                && !had_bottom
                && let Some(c) = self.scene.get(id, P_BORDER).or(prev_border)
            {
                // A solid border's bottom springs into the gradient rather than jumping.
                self.scene.set(id, P_BORDER_BOTTOM, c);
            }
            if !live_colors.border {
                paint_tracks::commit_paint(&mut self.scene, id, P_BORDER, prev_border, vis.border(), spring_c, instant);
            }
            if vis.border_bottom.is_some() || had_bottom {
                self.set_or_anim(id, P_BORDER_BOTTOM, vis.border_bottom.unwrap_or(vis.border()), spring_c, instant);
            }
        }
        if !live_colors.text && let Some(c) = paint_tracks::text_color(&nodes[i]) {
            paint_tracks::commit_paint(&mut self.scene, id, P_TEXT, prev_text, c, spring_tc, instant);
        }
        if vis.cold.get().is_some_and(|c| c.icon.is_some())
            && (vis.icon_turn != 0.0 || (was_present && self.scene.store().has(id, P_ICON_TURN)))
        {
            if was_present && !self.scene.store().has(id, P_ICON_TURN) {
                self.scene.set(id, P_ICON_TURN, 0.0);
            }
            self.set_or_anim(id, P_ICON_TURN, vis.icon_turn, spring_l, instant || !was_present);
        }
        if vis.hover().a > 0.0
            || prev_hover.is_some_and(|h| h.a > 0.0)
            || (instant && was_present && self.scene.store().has(id, P_HOVER_C))
        {
            paint_tracks::commit_paint(&mut self.scene, id, P_HOVER_C, prev_hover, vis.hover(), spring_c, instant);
        }
        if vis.press().a > 0.0
            || prev_press.is_some_and(|p| p.a > 0.0)
            || (instant && was_present && self.scene.store().has(id, P_PRESS_C))
        {
            paint_tracks::commit_paint(&mut self.scene, id, P_PRESS_C, prev_press, vis.press(), spring_c, instant);
        }
        let mut reveal_enters_unseen = None;
        if !vis.cold.is_empty() || prev_cold || self.motion.has_retreating_shadows(id) {
            if unseen.is_lazy()
                && !first
                && !concealing
                && !hidden_snap
                && !mount_whole_enter
                && nodes[i].matched.is_none()
                && (!vis.shadows.is_empty() || prev_cold || self.motion.has_retreating_shadows(id))
                && nodes[i].text().is_some_and(|spec| spec.reveal >= 0.0)
                && !(tx_commit.snaps()
                    && !matches!(tx_commit, Commit::Unprompted)
                    && !(keeps_flights
                        && was_present
                        && self.motion.reveal_fading(id)
                        && (reflow || old.is_some_and(|o| self.tree.nodes[o].vis.reflow_motion))))
            {
                reveal_enters_unseen = Some(self.enters_unseen_at(
                    unseen,
                    nodes,
                    self.tree.prev_geom(taffy),
                    types::NodeGeom::curr(taffy, overrides, &self.tree.exiting_boxes, &[], origins),
                    skip,
                    last,
                    i,
                    old,
                ));
            }
            if paint_tracks::commit_cold_paint(
                &mut self.scene,
                &mut self.motion.retreating_shadows,
                &self.tree.nodes,
                id,
                vis,
                old,
                live_colors,
                spring_c,
                spring_l,
                instant,
                self.reduced_motion,
            ) {
                self.paint.record_moved([id]);
            }
        }

        // Streaming word reveal.
        if let Some(spec) = &nodes[i].text()
            && spec.reveal >= 0.0
        {
            let content = spec.display_str(nodes[i].input.as_deref());
            let now = if time_scaled { self.scene.store().node_time(id) } else { now };
            let fade = if self.reduced_motion { spec.reveal.min(0.15) } else { spec.reveal };
            // Closing a streaming cell or the whole table may only change
            // its line breaks. Keep the same byte frontier through that commit.
            let keep_reveal = keeps_flights
                && was_present
                && self.motion.reveal_fading(id)
                && (reflow || old.is_some_and(|o| self.tree.nodes[o].vis.reflow_motion));
            let snapped = (tx_commit.snaps() && !matches!(tx_commit, Commit::Unprompted) && !keep_reveal)
                || first
                || concealing
                || hidden_snap
                || mount_whole_enter
                || reveal_enters_unseen.unwrap_or_else(|| {
                    self.enters_unseen_at(
                        unseen,
                        nodes,
                        self.tree.prev_geom(taffy),
                        types::NodeGeom::curr(taffy, overrides, &self.tree.exiting_boxes, &[], origins),
                        skip,
                        last,
                        i,
                        old,
                    )
                });
            self.motion.commit_reveal(
                id,
                content,
                fade,
                spec.reveal_unit,
                now,
                time_scaled && self.scene.store().node_time_scale(id) != 1.0,
                was_present,
                snapped,
                tx_unprompted,
                nodes[i].virtual_mount(),
                self.reduced_motion,
            );
        }
    }
}
