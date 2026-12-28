//! Element inspection (`Runtime::elements`, `presented`, `presented_pose`, `find`,
//! `text_offset_at`). Point picking lives in `runtime/pick.rs`.
use super::*;

#[doc(hidden)] pub mod inspect;
mod layout_visit;
#[doc(hidden)] pub mod occluders;
#[doc(hidden)] pub mod overflow;
#[doc(hidden)] pub mod queries;
#[doc(hidden)] pub mod role_query;
#[doc(hidden)] pub mod text_hit;
pub use inspect::{FlexAlign, FlexInfo, FlexJustify, FrameDamage, PresentedDamage};
pub use text_hit::TextHit;
#[doc(hidden)] pub use inspect::LastDamage;
#[doc(hidden)] pub use occluders::tooltip_occluder;
pub use occluders::Occluder;
pub use overflow::{OverflowKind, OverflowWarning};
pub use queries::ClickError;
pub use role_query::RoleQueryError;

pub use rune_el::runtime::elements::{ElementInfo, LayoutNode, ResolvedTextStyle, ShownLink};

/// One `El::matched` handover completed on the last frame: `from` left the tree at `from_rect`
/// as `to` took over on the same frame at `to_rect`.
#[derive(Clone, Debug, PartialEq)]
pub struct MatchedHandover {
    /// Element tree path of the leaving source (`ElementInfo::path`).
    pub from: String,
    /// Element tree path of the arriving target (`ElementInfo::path`).
    pub to: String,
    /// Drawn rect `[x, y, w, h]` of `from` on its last frame, in window points.
    pub from_rect: [f32; 4],
    /// Drawn rect `[x, y, w, h]` of `to` on the handover frame, in window points.
    pub to_rect: [f32; 4],
}

/// What an element presents beyond its rect and opacity, as of the last frame
/// ([`Runtime::presented_pose`]).
#[derive(Clone, Debug, PartialEq)]
pub struct Pose {
    rotation: f32,
    rotate_y: f32,
    rotate_x: f32,
    #[doc(hidden)] pub scale: f32,
    shadows: Vec<crate::el::Shadow>,
    moving: bool,
}

impl Pose {
    /// Own presented `El::rotate`, in radians clockwise (excluding ancestors).
    pub fn rotation(&self) -> f32 { self.rotation }
    /// Own presented `El::rotate_y` / `El::live_rotate_y`, in radians about Y (excluding ancestors).
    pub fn rotate_y(&self) -> f32 { self.rotate_y }
    /// Own presented `El::rotate_x` / `El::live_rotate_x`, in radians about X (excluding ancestors).
    pub fn rotate_x(&self) -> f32 { self.rotate_x }
    /// Effective uniform scale, ancestors included (as [`ElementInfo::scale`]).
    pub fn scale(&self) -> f32 { self.scale }
    /// The element's presented shadows: `El::box_shadow` at their current sprung geometry and
    /// colour, followed by any active [`El::stuck_shadow`]s scaled by their current sticky fade.
    pub fn shadows(&self) -> &[crate::el::Shadow] { &self.shadows }
    /// A spring or decorative loop still moves its rect, scale, rotation, icon turn or shadows,
    /// or an ancestor's. An active repeating loop does not settle.
    pub fn moving(&self) -> bool { self.moving }
}

/// Extended display, border-gradient, and scroll/accessibility details for a presented element
/// ([`Runtime::element_details`]).
///
/// Kept separate from [`ElementInfo`] so downstream `ElementInfo` struct literals stay intact.
#[derive(Clone, Debug, PartialEq)]
pub struct ElementDetails {
    displayed_text: Option<String>,
    border_bottom: Option<Color>,
    keyboard_dismiss_mode: crate::el::KeyboardDismissMode,
    ignores_invert_colors: Option<bool>,
    scroll_snap_type: crate::el::ScrollSnapType,
    scroll_snap_align: [crate::el::ScrollSnapAlign; 2],
    scroll_snap_stop: crate::el::ScrollSnapStop,
    scroll_snap_margin: [f32; 4],
    scroll_padding: Option<[f32; 4]>,
}

impl ElementDetails {
    /// Text actually drawn after truncation or line-clamp elision (`None` for non-text elements
    /// and secure fields). Matches the display string when unelided.
    #[inline] pub fn displayed_text(&self) -> Option<&str> { self.displayed_text.as_deref() }
    /// Presented bottom stop of a vertical [`El::border_gradient`](crate::el::El::border_gradient),
    /// when the element has a non-zero border width and a vertical border gradient.
    #[inline] pub fn border_bottom(&self) -> Option<Color> { self.border_bottom }
    /// Soft-keyboard dismissal policy on touch drags.
    #[inline] pub fn keyboard_dismiss_mode(&self) -> crate::el::KeyboardDismissMode { self.keyboard_dismiss_mode }
    /// Explicit Smart Invert exemption override, or `None` when automatic.
    #[inline] pub fn ignores_invert_colors(&self) -> Option<bool> { self.ignores_invert_colors }
    /// Scroll-snap viewport policy.
    #[inline] pub fn scroll_snap_type(&self) -> crate::el::ScrollSnapType { self.scroll_snap_type }
    /// Scroll-snap item alignment `[x, y]`.
    #[inline] pub fn scroll_snap_align(&self) -> [crate::el::ScrollSnapAlign; 2] { self.scroll_snap_align }
    /// Scroll-snap item stop rule.
    #[inline] pub fn scroll_snap_stop(&self) -> crate::el::ScrollSnapStop { self.scroll_snap_stop }
    /// Scroll-snap item margin `[top, right, bottom, left]` in points.
    #[inline] pub fn scroll_snap_margin(&self) -> [f32; 4] { self.scroll_snap_margin }
    /// Explicit scroll-snap viewport padding `[top, right, bottom, left]` in points, or `None`.
    #[inline] pub fn scroll_padding(&self) -> Option<[f32; 4]> { self.scroll_padding }
}

impl RuntimeCore {
    /// Tracks the last tick sampled, by element path and property name: what spent this
    /// frame animating. Tracks of nodes no longer in the tree report their node id.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn touched_tracks(&self) -> Vec<(String, &'static str, bool)> {
        let store = self.scene.store();
        let mut out: Vec<_> = store.touched_tracks().map(|(track, node, p)| {
            let path = self.tree.node_by_id(node).map_or_else(|| format!("node:{}", node.0), |n| n.path.to_string());
            (path, prop_name(p.0), store.is_active(track))
        }).collect();
        // A growth row's feathered edge (`GrowTrack::mask`) paints as it eases out, after its height
        // has landed: it is a track of its own here.
        out.extend(self.motion.grows.iter().filter(|(_, g)| g.mask > 0.01).filter_map(|(&id, _)| {
            self.tree.node_by_id(id).map(|n| (n.path.to_string(), "mask", true))
        }));
        rune_core::sort::small_sort_unstable_by(&mut out, |a, b| a < b);
        out.dedup();
        out
    }

    /// What a move of `v` points inside node `i` (a scroll viewport's offset) comes to in the
    /// window: scaled and turned as its children draw.
    #[doc(hidden)] pub fn content_to_window(&self, i: usize, v: [f32; 2]) -> [f32; 2] {
        let Some(h) = self.paint.inh_scratch.get(i) else { return v };
        let m = self.paint.inh_mod_of(h);
        let [x, y] = v.map(|c| c * m.scale);
        match m.turn.checked_sub(1).and_then(|k| self.paint.turn_scratch.get(k as usize)) {
            Some(t) => {
                let [wx, wy] = t.map_vector_f64([f64::from(x), f64::from(y)]);
                [wx as f32, wy as f32]
            }
            None => [x, y],
        }
    }

    /// Wide `f64` counterpart to [`Self::content_to_window`] preserving sub-point scroll shifts
    /// past `2^24` points for accessibility transforms and bounds.
    #[doc(hidden)] pub fn content_to_window_f64(&self, i: usize, v: [f64; 2]) -> [f64; 2] {
        let Some(h) = self.paint.inh_scratch.get(i) else { return v };
        let m = self.paint.inh_mod_of(h);
        let k = f64::from(m.scale);
        let [x, y] = [v[0] * k, v[1] * k];
        match m.turn.checked_sub(1).and_then(|t_idx| self.paint.turn_scratch.get(t_idx as usize)) {
            Some(t) => t.map_vector_f64([x, y]),
            None => [x, y],
        }
    }

    /// `El::matched` handovers completed on the last frame, with both drawn rects in window points.
    pub fn matched_handovers(&self) -> Vec<MatchedHandover> {
        self.motion.handovers().iter().map(|h| {
            let to_rect = self.tree.node_index.get(&h.to_id)
                .and_then(|i| self.paint.drawn.get(i).map(|&d| self.spatial_offset_xywh(i, d)))
                .unwrap_or(h.start_rect);
            MatchedHandover {
                from: h.from_path.clone(),
                to: h.to_path.clone(),
                from_rect: h.from_rect,
                to_rect,
            }
        }).collect()
    }

    /// Per-viewport vertical scroll snapshots for `motion_gate` recording.
    #[cfg(any(feature = "devtools", all(debug_assertions, feature = "json"), any(test, feature = "test-helpers")))]
    #[inline]
    #[doc(hidden)] pub fn scroll_samples(&self) -> Vec<rune_el::runtime_pods::motion_gate::ScrollSample> {
        self.rich_scroll_samples()
    }

    pub fn elements(&self) -> Vec<ElementInfo> {
        #[cfg(any(test, feature = "test-helpers"))]
        ELEMENTS_BUILDS.with(|c| c.set(c.get() + 1));
        fn intent(n: &Node) -> u32 {
            n.live.iter().filter(|b| b.enter.is_none()).fold(0, |bits, b| bits | match b.property {
                crate::live::Property::Offset => 1,
                crate::live::Property::Scale | crate::live::Property::Rotation | crate::live::Property::RotateY | crate::live::Property::RotateX | crate::live::Property::Rect | crate::live::Property::WidthFrac | crate::live::Property::HeightFrac | crate::live::Property::Width | crate::live::Property::Height => 1 | 2,
                crate::live::Property::Opacity => 4,
                _ => 0,
            })
        }
        let store = self.scene.store();
        let animating = |id: NodeId| store.is_animating(id, prop::FRAME) || store.is_animating(id, prop::TRAVEL)
            || store.is_animating(id, prop::PRESENCE) || store.is_animating(id, prop::PRESENCE_OPACITY) || store.is_animating(id, prop::OFFSET) || store.is_animating(id, prop::SCALE) || store.is_animating(id, P_PRESS_SCALE) || store.is_animating(id, P_PRESS_SCALE_Y) || store.is_animating(id, P_HOVER_SCALE) || store.is_animating(id, P_GROUP_SCALE) || store.is_animating(id, P_PRESS_OX) || store.is_animating(id, P_PRESS_OY)
            || store.is_animating(id, P_SCALE) || store.is_animating(id, P_W_FRAC) || store.is_animating(id, P_H_FRAC) || store.is_animating(id, P_LIVE_W) || store.is_animating(id, P_LIVE_H) || store.is_animating(id, prop::ROTATION) || store.is_animating(id, P_ROTATE_Y) || store.is_animating(id, P_ROTATE_X) || paint_pose_springing(store, id)
            || self.motion.loop_runs(id, store.node_time(id), self.reduced_motion);
        let mut sel_ranges = self.selection_ranges();
        if !sel_ranges.is_sorted_by_key(|r| r.0) { sel_ranges.sort_by_key(|r| r.0); }
        let menu_held = self.menu_held_input();
        let sem_view = self.semantic_view();
        let flying_idx = commit::apply::flying::FlyingIndex::new(&self.motion.flying);
        let mut slot_to_out = vec![u32::MAX; self.tree.slot_cap()];
        let mut elements: Vec<ElementInfo> =
            crate::runtime::semantic::hooks::with_accessible_name_lookup(sem_view, |accessible_name| {
                let build = |i: usize| {
                        let n = self.tree.node(i);
                        let p = self.scene_presented_at(i, n.id)?;
                        let exiting = self.subtree_exiting(i);
                        let flight = self.motion.flights().iter().find(|f| f.lands(&n.path, n.key.as_deref()));
                        let mut moving = flight.is_some() || animating(n.id) || self.motion.grows.get(&n.id).is_some_and(|g| g.moving());
                        let drawn = self.paint.drawn.get(i).copied().map_or_else(
                            || {
                                [p.rect.x, p.rect.y + self.root_y_offset(), p.rect.w, p.rect.h]
                            },
                            |d| self.offset_xywh_for_presented(i, d),
                        );
                        // A flight carries the destination's laid-out text, which can be narrower than
                        // its box. Report the box carried along with it, so the element lands on its own
                        // frame instead of jumping out to it when the flight ends.
                        let rect = flight.map_or(drawn, |f| {
                            let (d, c) = (f.destination, f.presented);
                            let (zx, zy) = (c.w / d.w.max(1e-3), c.h / d.h.max(1e-3));
                            [c.x + (drawn[0] - d.x) * zx, c.y + (drawn[1] - d.y) * zy, drawn[2] * zx, drawn[3] * zy]
                        });
                        let s = self.env.scale;
                        let clip = match flight {
                            Some(f) if !self.motion.launches().flying(n.id) => f.clip.map(|v| v * s),
                            _ => self.presented_node_clip_px(i, rect[1]),
                        };
                        let (x0, y0) = (rect[0].max(clip[0] / s), rect[1].max(clip[1] / s));
                        let (x1, y1) = ((rect[0] + rect[2]).min(clip[2] / s), (rect[1] + rect[3]).min(clip[3] / s));
                        let visible = [x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0)];
                        let revealing = flight.is_some() || self.motion.reveal_fading(n.id);
                        let mut disabled = n.a11y.disabled || n.focus.disabled;
                        let mut in_growing_row = false;
                        let mut scrolling = false;
                        let mut scrolled = [0.0; 2];
                        let mut live_intent = intent(n);
                        // Held at its landing width this frame: its re-layout is the design.
                        if self.motion.holds_landing(n.id) {
                            live_intent |= 1 | 2;
                        }
                        // A group_opacity swap under an instant hover group is a deliberate cut (Beta's
                        // status/close swap), for it and what it contains: opacity and transition intent.
                        let up = |from: Option<usize>| std::iter::successors(from, |&pi| self.tree.node(pi).parent());
                        if let Some(gi) = up(Some(i)).find(|&j| self.tree.node(j).vis.group_opacity.is_some()) {
                            let group = up(self.tree.node(gi).parent())
                                .map(|pi| self.tree.node(pi))
                                .find(|g| g.vis.tracks_hover_paint() || g.vis_flags.hover_group());
                            if group.and_then(|g| g.hover_motion(&self.tree.tables)).is_some_and(|(e, x)| [e, x].iter().any(|a| matches!(a.curve, rune_motion::Curve::Instant))) {
                                live_intent |= 4 | 16;
                            }
                        }
                        // Offsets are in points inside the scroll viewport; `rect` is in the window, after
                        // every scale and turn above. Below a lift (a flight or launch drawn over the
                        // window), the scales holding still above it carry them, unturned.
                        let mut lifted: Option<(f32, u32)> = None;
                        let mut j = i;
                        let mut steps = 0usize;
                        loop {
                            let to_window = |at: Option<usize>, v: [f32; 2]| match lifted {
                                Some((k, turn)) => {
                                    let [x, y] = v.map(|c| c * k);
                                    match turn.checked_sub(1).and_then(|t| self.paint.turn_scratch.get(t as usize)) {
                                        Some(t) => {
                                            let [wx, wy] = t.map_vector_f64([f64::from(x), f64::from(y)]);
                                            [wx as f32, wy as f32]
                                        }
                                        None => [x, y],
                                    }
                                }
                                None => at.map_or(v, |at| self.content_to_window(at, v)),
                            };
                            if j != i && let Some(st) = self.scroll.scrolls.get(&self.tree.node(j).id) {
                                let [x, y] = to_window(Some(j), [st.drawn_x, st.drawn.y() as f32]);
                                scrolled = [scrolled[0] + x, scrolled[1] + y];
                            }
                            // A launch, and what it carries, leaves under the offsets it launched against
                            // and takes on the scroll's only as it lands.
                            let id = self.tree.node(j).id;
                            let parent = self.tree.node(j).parent();
                            let fix = self.motion.launches().carried(&self.scene, id);
                            if fix != [0.0; 2] {
                                let k = parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or(1.0, |h| self.paint.inh_cold_of(h).still.0);
                                scrolled = [scrolled[0] - fix[0] * k, scrolled[1] - fix[1] * k];
                            }
                            if lifted.is_none() && flying_idx.contains(id) {
                                let is_launch = self.motion.launches().launched(id);
                                let in_place = self.tree.node(j).vis.flight_in_place && !is_launch;
                                lifted = Some(parent.and_then(|p| self.paint.inh_scratch.get(p)).map_or((1.0, 0), |h| {
                                    let c = self.paint.inh_cold_of(h);
                                    (if is_launch { c.still.0 } else { c.held.0 }, if in_place { self.paint.inh_mod_of(h).turn } else { 0 })
                                }));
                            }
                            steps += 1;
                            if steps >= self.tree.live_len() { break; }
                            let Some(pi) = anchor::step_up_tree(&self.tree, j) else { break };
                            let p = self.tree.node(pi);
                            disabled |= p.a11y.disabled || p.focus.disabled;
                            moving |= animating(p.id)
                                || self.motion.stacks.get(&p.id).is_some_and(|s| s.moving)
                                || self.scroll.scrolls.get(&p.id).is_some_and(|s| s.slack.moving() || s.glide().is_some());
                            live_intent |= intent(p);
                            scrolling |= self.scroll.scrolls.get(&p.id).is_some_and(ScrollState::moving);
                            in_growing_row |= self.motion.grows.get(&p.id).is_some_and(|g| g.moving());
                            j = pi;
                        }
                        let secure = self.tree.node_is_secure(i);
                        let text_size = (!secure).then(|| {
                            let spec = n.text_spec()?;
                            if let (Some(r), Some((_, at))) = (&n.run_layout, &spec.cold.advance_in)
                                && let Some(w) = r.advance(*at, s)
                            {
                                return Some([w, crate::text::spec_height(&r.layout, spec.style, s, spec.exact_lines) / s]);
                            }
                            if let Some(glide) = self.motion.wrap_glides.get(&n.id) {
                                return Some(glide.size());
                            }
                            let laid = n.text_layout()?;
                            let l = laid.view();
                            // Parley shapes an empty string as a synthetic space to hold line metrics;
                            // without inline boxes, an empty text node has zero laid-out width.
                            let w = if spec.display_str(n.input.as_deref()).is_empty() && spec.cold.inline_boxes.is_empty() {
                                0.0
                            } else {
                                text_width(if spec.wrap { l.width() } else { l.full_width() }) / s
                            };
                            let h = l.spec_height_with_mode(spec.style, s, spec.exact_lines, spec.cold.line_height_mode) / s;
                            Some([w, h])
                        }).flatten();
                        let layout_info = if !exiting
                            && self.tree.is_present(i)
                            && self.commit.layout.mounted_node_index(n.id.0).is_some()
                        {
                            let parent_node = n.parent().and_then(|pi| self.tree.get_node(pi));
                            inspect::margin_and_flex(self.commit.layout.style(n.taffy), n, parent_node, self.geom(), self.viewport.0)
                        } else {
                            ([0.0; 4], None)
                        };
                        Some(ElementInfo {
                            trace_name: n.trace_name,
                            trace_namespace: n.trace_namespace,
                            loop_phase: self.motion.loop_track(n.id).map(|l| {
                                if l.held(self.reduced_motion) && !l.is_finite() { 0.0 }
                                else { l.phase(self.scene.store().node_time(n.id)) }
                            }),
                            focusable: self.can_focus(i),
                            focused: self.kbd.focus.path() == Some(&n.path),
                            focus_visible: self.kbd.focus.keyboard() && self.kbd.focus.path() == Some(&n.path),
                            inert: !self.allowed(i) || exiting,
                            disabled,
                            exiting,
                            flying: !self.reduced_motion && (flying_idx.contains(n.id) || flight.is_some()),
                            path: n.path.to_string(),
                            key: n.key.as_deref().map(str::to_owned),
                            test_id: n.a11y.more.as_deref().and_then(|m| m.test_id.as_deref()).filter(|s| !s.is_empty()).map(str::to_owned),
                            role: n.role(),
                            label: (!secure).then(|| n.label.as_deref().map(str::to_owned)).flatten(),
                            accessible_name: accessible_name(i),
                            text: match &n.text() {
                                Some(t) => (!secure).then(|| t.source_text_for(n.input.as_deref()).to_owned()),
                                // A text built from several (a rolling label's glyphs) reads as its label.
                                None => (!secure).then(|| n.label.as_deref().map(str::to_owned)).flatten().filter(|_| n.role() == "text"),
                            },
                            rect,
                            target: { let t = self.node_target(i); [t[0], t[1], t[2] - t[0], t[3] - t[1]] },
                            opacity: flight.map_or_else(|| self.paint.inh_scratch.get(i).map_or(p.opacity, |h| h.opacity), |f| f.target_alpha),
                            layer_opacity: if flight.is_some() { 1.0 } else { self.tree.effective_layer_opacity(i) },
                            scale: if flight.is_some() { 1.0 } else { self.effective_element_scale(i, p.transform.scale.x) },
                            blur: if flight.is_some() || !self.host.blur_allowed() { 0.0 } else { self.paint.inh_scratch.get(i).map_or(p.blur, |h| self.paint.inh_cold_of(h).blur) },
                            backdrop_blur: if flight.is_some() || !self.host.backdrop_blur_allowed() { 0.0 } else { n.vis.backdrop_blur },
                            radius: p.radius.0[0],
                            fill: self.color(n.id, P_FILL, n.vis.fill),
                            effective_fill: self.effective_surface_fill(i),
                            border_color: (n.vis.border_width() > 0.0).then(|| self.color(n.id, P_BORDER, n.vis.border())),
                            text_color: paint_tracks::text_color(n)
                                .map(|c| paint_tracks::group_tint(n, self.color(n.id, P_TEXT, c), group_lit(&self.scene, n, self.paint.inh_scratch.get(i).map_or(0.0, |h| self.paint.inh_mod_of(h).group)))),
                            text_style: n.text_spec().map(|spec| {
                                let family = if secure {
                                    self.text.resolved_family(spec.style.family)
                                } else {
                                    n.text_layout()
                                        .and_then(crate::text::resolved_family_of)
                                        .or_else(|| self.text.resolved_family(spec.style.family))
                                };
                                ResolvedTextStyle {
                                    family,
                                    size: spec.style.size,
                                    weight: spec.style.weight,
                                    line_height: spec.style.line_px(),
                                    tracking: spec.style.tracking,
                                    italic: spec.style.italic,
                                }
                            }),
                            inset: self.node_inset(n),
                            margin: layout_info.0,
                            layout: layout_info.1,
                            memo: inspect::innermost_memo(&self.tree, i),
                            text_size,
                            wrap: n.text().is_some_and(|t| t.wrap),
                            truncate: n.text().is_some_and(|t| t.truncate || t.truncate_fade || t.max_lines > 0),
                            text_cut: !secure && n.text_cut(self.geom(), s),
                            clips: n.scroll.is_some() || n.vis.clip.is_some() || n.vis.clip_radius.is_some() || !p.mask.is_none(),
                            scroll_axes: [n.scroll.is_some() && n.scroll_axes.x(), n.scroll.is_some() && n.scroll_axes.y()],
                            raised: n.vis_flags.raise(),
                            hover: if (n.focus.highlight.is_some() && self.highlight_visible(i)) || (n.focus.fill.is_some() && self.focus_ring_visible(i)) { 1.0 }
                                else { self.scene_get_at(i, n.id, P_HOVER).unwrap_or(0.0) },
                            press: self.scene_get_at(i, n.id, P_PRESS).unwrap_or(0.0),
                            moving,
                            parent: n.parent(),
                            visible,
                            revealing,
                            in_growing_row,
                            scrolling,
                            scrolled,
                            live_intent,
                            caret: self.caret_rect_in_tree(i),
                            edit_range: n.input.as_ref().filter(|inp| !secure && !inp.edit.is_secure() && (inp.edit.focused || (menu_held == Some(i) && inp.edit.anchor != inp.edit.focus))).map(|inp| [inp.edit.anchor, inp.edit.focus]),
                            preedit_range: n.input.as_ref().filter(|inp| !secure && inp.edit.focused && !inp.edit.is_secure()).and_then(|inp| {
                                let (p, _) = inp.edit.preedit()?;
                                let start = inp.edit.display_preedit_start();
                                Some([start, start + p.len()])
                            }),
                            single_line_scroll: n.input.as_ref().filter(|inp| !secure && inp.single_line && !inp.edit.is_secure() && (inp.edit.focused || menu_held == Some(i))).map_or(0.0, |_| self.edit.single_line_scroll(&n.path)),
                            drag_out: n.handlers.drag_out.is_some(),
                            help: (!secure).then(|| self.node_help_text(i).map(|h| crate::el::help_words(h).into_owned())).flatten(),
                            description: (!secure).then(|| n.a11y.more.as_deref().and_then(|m| m.description.as_deref()).filter(|d| !d.is_empty()).map(str::to_owned)).flatten(),
                            selected: n.text().filter(|t| t.selectable && !secure).and_then(|t| {
                                let (a, b) = selectable::range_in_sorted(&sel_ranges, i)?;
                                t.copy_slice(a as u32, b as u32)
                            }),
                            level: n.a11y.level,
                            expanded: n.a11y.expanded,
                            item_selected: n.focus.selected,
                            busy: n.a11y.more.as_deref().is_some_and(|m| m.busy()),
                            stuck: sticky::scalar_stuck(self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2])),
                            stuck_xy: self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2]),
                            material_fallback: self.paint.material_fallback(n.id),
                            virtual_extent: self.commit.virtuals.contains_key(n.path.as_str()) && n.vis.fill.a == 0.0
                                && n.vis.border_width() == 0.0 && n.vis.shadows.is_empty() && n.text().is_none() && n.vis.icon.is_none(),
                        })
                };
                let mut out = Vec::with_capacity(self.tree.live_len());
                if self.tree.topo_is_synced() {
                    for i in self.tree.walk_present().chain(self.tree.exiting_slots()) {
                        if let Some(el) = build(i) {
                            slot_to_out[i] = out.len() as u32;
                            out.push(el);
                        }
                    }
                } else {
                    for (i, _) in self.tree.walk_nodes() {
                        if let Some(el) = build(i) {
                            slot_to_out[i] = out.len() as u32;
                            out.push(el);
                        }
                    }
                }
                out
            });
        for el in &mut elements {
            el.parent = el.parent.and_then(|ps| {
                slot_to_out.get(ps).copied().filter(|&idx| idx != u32::MAX).map(|idx| idx as usize)
            });
        }
        for f in self.motion.flights() {
            let r = if self.reduced_motion { f.source } else { f.presented };
            let c = if self.reduced_motion { f.source_clip } else { f.clip };
            let path = format!("flight-source/{}", f.target_key);
            let t = f.destination;
            elements.push(ElementInfo {
                trace_name: None,
                trace_namespace: None,
                loop_phase: None,
                focusable: false, focused: false, focus_visible: false, inert: true, disabled: false, exiting: false, flying: true,
                key: Some(path.clone()), test_id: None, path, role: "text", label: None, accessible_name: None, text: None,
                rect: [r.x, r.y, r.w, r.h], target: [t.x, t.y, t.w, t.h],
                opacity: f.source_alpha, layer_opacity: 1.0, scale: 1.0, blur: 0.0, backdrop_blur: 0.0, radius: 0.0, fill: Color::TRANSPARENT, effective_fill: None, border_color: None, text_color: None, text_style: None,
                inset: [0.0; 4], margin: [0.0; 4], layout: None, memo: None, text_size: None, wrap: false, truncate: false, text_cut: false, clips: false, scroll_axes: [false, false], raised: false,
                hover: 0.0, press: 0.0, moving: true, parent: None,
                visible: [r.x.max(c[0]), r.y.max(c[1]), (r.edges()[2].min(c[2]) - r.x.max(c[0])).max(0.0),
                    (r.edges()[3].min(c[3]) - r.y.max(c[1])).max(0.0)],
                revealing: true, in_growing_row: false, scrolling: false, scrolled: [0.0; 2], virtual_extent: false, live_intent: 0, caret: None, edit_range: None, preedit_range: None, single_line_scroll: 0.0, drag_out: false,
                help: None, description: None, selected: None, level: None, expanded: None, item_selected: false, busy: false, stuck: 0.0, stuck_xy: [0.0; 2], material_fallback: false,
            });
        }
        self.link_elements(&mut elements);
        self.highlight_elements(&mut elements);
        elements
    }

    /// Current [`crate::ScrollPos`] snapshot of the live scroll viewport named `key` (or nearest
    /// enclosing scroll viewport), for [`Tx::read_scroll_offset`](crate::Tx::read_scroll_offset).
    fn scroll_offset_snapshot(&self, key: &str) -> Option<crate::ScrollPos> {
        if key.is_empty() { return None; }
        let i = self.scroll_viewport_on(key, true, true)?;
        if self.subtree_exiting(i) || self.subtree_unmounted(i) { return None; }
        let st = self.scroll.scrolls.get(&self.tree.node(i).id)?;
        let offset = [st.x.offset as f32, st.offset as f32 + st.slack.height()];
        let max = [st.x.max as f32, st.max as f32];
        Some(self.build_viewport_scroll_pos(i, offset, max, crate::ScrollSource::None))
    }

    /// Runs queued pick/element/damage/GPU reads and returns whether any callback dirtied commit.
    #[inline]
    #[doc(hidden)] pub fn run_pick_reads(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        let Some(cold) = tx.cold() else { return false };
        if cold.pick_reads.is_empty() && cold.highlight_reads.is_empty() && cold.gpu_resource_reads.is_empty() {
            return false;
        }
        self.run_pick_reads_cold(app, tx)
    }

    #[cold]
    #[inline(never)]
    fn run_pick_reads_cold(&mut self, app: &mut dyn AppDriver, tx: &mut Tx) -> bool {
        self.capture_highlight_read_anchors(tx);
        let (mut elements, mut frame_damage) = (None::<Vec<ElementInfo>>, None::<FrameDamage>);
        let (mut ran_shared, mut dirtied) = (false, false);
        for read in tx.take_cold(|cold| &mut cold.pick_reads) {
            // Run on the caller's `tx` so callbacks can inspect or replace it (e.g. discarding an
            // earlier `Tx::minimize`), while scoping `live_only`/`local_only` (and restoring commit
            // motion on `live_only`) so neither suppresses outer peer wakes or alters outer motion.
            let outer = (tx.live_only, tx.local_only, tx.commit, tx.asked_motion, tx.motion, tx.follow_edge, tx.color_motion);
            let outer_mods = (tx.mods, tx.key_modifier_state, tx.key_platform);
            (tx.live_only, tx.local_only) = (false, false);
            (tx.mods, tx.key_modifier_state, tx.key_platform) = (self.kbd.held_mods, self.kbd.key_modifier_state, Some(self.kbd.key_platform));
            let mut ran_cb = false;
            let ok = self.run_guarded_handler(app, tx, |this, app, out| {
                use crate::el::PickRead as P;
                match read {
                    P::Element { within, x, y, pick, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.element_at_within(within.as_deref(), x, y, pick); f(app.states(), v, out); },
                    P::Stack { within, x, y, pick, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.elements_at_within(within.as_deref(), x, y, pick); f(app.states(), v, out); },
                    P::TextOffset { key, x, y, f } => if let Some(f) = f.take() { ran_cb = true; this.ensure_named_text_layout(&key, false); if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_offset_at(&key, x, y); f(app.states(), v, out); },
                    P::TextAtIn { within, x, y, nearest, f } => if let Some(f) = f.take() { ran_cb = true; this.ensure_named_text_layout(&within, true); if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_at_in(&within, x, y, nearest); f(app.states(), v, out); },
                    P::TextOffsetOnEdgeLine { key, top, x, f } => if let Some(f) = f.take() { ran_cb = true; this.ensure_named_text_layout(&key, false); if !this.paint.text_rows.is_empty() { this.fill_text_near(); } let v = this.text_offset_on_edge_line(&key, top, x); f(app.states(), v, out); },
                    P::TextLine { key, byte, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.text_line(&key, byte); f(app.states(), v, out); },
                    P::TextCaretGeometry { key, byte, affinity, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.text_caret_geometry(&key, byte, affinity); f(app.states(), v, out); },
                    P::TextRangeRects { key, range, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.text_range_rects(&key, range); f(app.states(), v, out); },
                    P::Elements { f } => if (cfg!(feature = "hot") || crate::el::used::elements_read_used()) && let Some(f) = f.take() { ran_cb = true; this.ensure_all_released_text_layouts(); let v = elements.get_or_insert_with(|| this.elements()); f(app.states(), v, out); },
                    P::Links { prefix, f } => if let Some(f) = f.take() { ran_cb = true; this.ensure_all_released_text_layouts(); let v = this.links(&prefix); f(app.states(), v, out); },
                    P::FrameDamage { f } => if let Some(f) = f.take() { ran_cb = true; let v = frame_damage.get_or_insert_with(|| this.frame_damage()); f(app.states(), v, out); },
                    P::Layout { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.window_layout_now(&key); f(app.states(), v, out); },
                    P::Presented { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.presented(&key); f(app.states(), v, out); },
                    P::RevealCaret { key, f } => if let Some(f) = f.take() { ran_cb = true; this.ensure_named_text_layout(&key, true); let v = this.reveal_caret(&key); f(app.states(), v, out); },
                    P::Anchor { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.virtual_anchor(&key); f(app.states(), v, out); },
                    P::Anchors { key, limit, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.virtual_anchors(&key, limit); f(app.states(), v, out); },
                    P::ScrollOffset { key, f } => if let Some(f) = f.take() { ran_cb = true; let v = this.scroll_offset_snapshot(&key); f(app.states(), v, out); },
                    P::StaticHtml { opts, f } => if let Some(f) = f.take() { ran_cb = true; let v = crate::runtime::web_export::dispatch_static_html_snapshot(this, opts); f(app.states(), v, out); },
                }
            });
            let (cb_live, stayed_local) = (tx.live_only, tx.stays_local());
            (tx.live_only, tx.local_only, tx.mods, tx.key_modifier_state, tx.key_platform) = (outer.0, outer.1, outer_mods.0, outer_mods.1, outer_mods.2);
            if !ok { self.commit.note_state_mutated(); ran_shared = true; dirtied = true; break; }
            if ran_cb {
                if cb_live { (tx.commit, tx.asked_motion, tx.motion, tx.follow_edge, tx.color_motion) = (outer.2, outer.3, outer.4, outer.5, outer.6); }
                else { self.commit.dirty = true; self.commit.note_state_mutated(); dirtied = true; }
                if !stayed_local { ran_shared = true; }
            }
        }
        let had_gpu = !self.host.companion.gpu_resources_hosted() && tx.cold().is_some_and(|cold| !cold.gpu_resource_reads.is_empty());
        self.run_headless_gpu_resource_reads(app, tx, &mut ran_shared);
        dirtied |= had_gpu;
        if ran_shared { app.notify_state_changed(); }
        // A callback may ask again, but cannot keep this dispatch running indefinitely.
        self.capture_highlight_read_anchors(tx);
        let again = tx.take_cold(|cold| &mut cold.pick_reads);
        if !again.is_empty() { self.frame.pending.cold_mut().pick_reads.extend(again); }
        dirtied
    }

    /// The presented rotation, scale and shadows of the element keyed `key`, exiting or not, as
    /// of the last frame, and whether any spring still moves them. It reads the springs on
    /// demand: nothing runs per frame for it. This is a driver/headless read: running view
    /// functions and handlers do not hold a `Runtime`.
    /// Fade factor in `0.0..=1.0` for node `i`'s [`El::stuck_shadow`]s (`0.0` when not stuck,
    /// ramping linearly over [`sticky::SHADOW_RAMP`] points of sticky shift).
    #[doc(hidden)] pub fn stuck_shadow_alpha(&self, i: usize) -> f32 {
        if !self.tree.has_sticky { return 0.0; }
        let stuck = self.scroll.stuck.get(i).copied().unwrap_or([0.0; 2]);
        sticky::shadow_alpha(stuck)
    }

    /// Presented shadows for node `i`: sprung `El::box_shadow`s followed by active
    /// `El::stuck_shadow`s scaled by their current sticky fade, matching paint order.
    #[doc(hidden)] pub fn presented_shadows_at(&self, i: usize) -> Vec<crate::el::Shadow> {
        let n = self.tree.node(i);
        let mut shadows: Vec<_> = n.vis.shadows.iter().enumerate().map(|(k, sh)| {
            let sh = self.shadow_at(n.id, k, sh);
            let mut color = P_SHADOWS.get(k).map_or(sh.color, |&p| self.color(n.id, p, sh.color));
            let la = self.shadow_loop_alpha(n.id, k);
            if la != 1.0 { color = color.alpha(color.a * la); }
            crate::el::Shadow { color, ..sh }
        }).collect();
        for &rs in self.motion.retreating_shadows_of(n.id) {
            let color = self.color(n.id, P_SHADOWS[rs.slot as usize], rs.shadow.color);
            if color.a > 0.0 { shadows.push(crate::el::Shadow { color, ..rs.shadow }); }
        }
        let stuck_k = self.stuck_shadow_alpha(i);
        if stuck_k > 0.0 && let Some(sticky) = &n.sticky {
            shadows.extend(sticky.shadows.iter().map(|&sh| crate::el::Shadow {
                color: sh.color.alpha(sh.color.a * stuck_k),
                ..sh
            }));
        }
        shadows
    }

    /// Presented shadows for every presented node that has at least one, keyed by element path,
    /// for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn presented_shadows_by_path(&self) -> HashMap<String, Vec<crate::el::Shadow>> {
        self.tree.walk_nodes().filter_map(|(i, n)| {
            self.scene_presented_at(i, n.id)?;
            let shadows = self.presented_shadows_at(i);
            (!shadows.is_empty()).then(|| (n.path.to_string(), shadows))
        }).collect()
    }

    /// Unscaled local first-baseline offset (layout points from the element's top border edge)
    /// for each presented node that produced one, keyed by element path, for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))] #[doc(hidden)] pub fn presented_baselines_by_path(&self) -> HashMap<String, f32> {
        let s = self.env.scale;
        self.tree.walk_nodes().filter_map(|(i, n)| {
            self.scene_presented_at(i, n.id)?;
            let mounted = self.commit.layout.mounted_node_index(n.id.0) == Some(i);
            let local_b = mounted
                .then(|| self.commit.layout.first_baseline(n.taffy))
                .flatten()
                .or_else(|| {
                    let spec = n.text_spec()?;
                    let flow = n.text_layout()?.view();
                    let base_px = flow.first_baseline()?;
                    let th = commit::text_layout::text_height(spec, flow, s) / s;
                    let ins = self.node_inset(n);
                    let oy = commit::text_layout::text_y(spec, ins[1], self.node_h(n) - ins[3], th);
                    let b = oy + base_px / s;
                    b.is_finite().then_some(b)
                })?;
            Some((n.path.to_string(), local_b))
        }).collect()
    }

    /// Unscaled local laid-out text bounds `[x, y, w, h]` (layout points from the element's
    /// top-left border edge) for each presented, non-secure, non-empty text node whose bounds are
    /// finite and non-degenerate, keyed by element path, for `--tree` JSON.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[doc(hidden)]
    pub fn presented_ink_bounds_by_path(&self) -> HashMap<String, [f32; 4]> {
        let s = self.env.scale;
        self.tree.walk_nodes().filter_map(|(i, n)| {
            if self.tree.node_is_secure(i) {
                return None;
            }
            self.scene_presented_at(i, n.id)?;
            let spec = n.text_spec()?;
            if spec.display_str(n.input.as_deref()).is_empty() && spec.cold.inline_boxes.is_empty() {
                return None;
            }
            let flow = n.text_layout()?.view();
            let ins = self.node_inset(n);
            let (nw, nh) = self.node_size(n);
            let (rect, _) = commit::text_layout::text_extent(ins, spec, flow, [0.0, 0.0, nw, nh], s);
            let out = [rect.x, rect.y, rect.w, rect.h];
            (out.into_iter().all(f32::is_finite) && rect.w > 0.0 && rect.h > 0.0)
                .then(|| (n.path.to_string(), out))
        }).collect()
    }

    pub fn presented_pose(&self, key: &str) -> Option<Pose> {
        let i = self.presented_index(key)?;
        let n = self.tree.node(i);
        let store = self.scene.store();
        let shadows = self.presented_shadows_at(i);
        let moving = self.rect_springing(i)
            || anchor::anchor_ancestors_tree(&self.tree, i).any(|p| {
                let id = self.tree.node(p).id;
                paint_pose_springing(store, id)
                    || self.motion.loop_runs(id, store.node_time(id), self.reduced_motion)
            });
        Some(Pose {
            rotation: self.scene_presented_at(i, n.id).map_or(n.vis.rotate, |p| p.transform.rotate),
            rotate_y: presented_rotate_y(&self.scene, n),
            rotate_x: presented_rotate_x(&self.scene, n),
            scale: self.paint.inh_mod_of(self.paint.inh_scratch.get(i)?).scale,
            shadows,
            moving,
        })
    }

    /// Extended display, border-gradient, and scroll/accessibility details for the presented
    /// element keyed `key` (or key path / suffix, matching [`Self::presented_pose`]).
    ///
    /// Returns `None` when no presented element matches (including synthetic link, mark, and
    /// flight entries).
    pub fn element_details(&self, key: &str) -> Option<ElementDetails> {
        let i = self.presented_index(key)?;
        let n = self.tree.node(i);
        let secure = self.tree.node_is_secure(i);
        let snap = n.cold.get().and_then(|c| c.scroll_snap.as_deref());
        Some(ElementDetails {
            displayed_text: match n.text() {
                Some(t) => (!secure).then(|| {
                    let content = t.display_str(n.input.as_deref());
                    n.elided.map_or_else(|| content.to_owned(), |e| e.drawn_text(t, content))
                }),
                None => (!secure).then(|| n.label.as_deref().map(str::to_owned)).flatten().filter(|_| n.role() == "text"),
            },
            border_bottom: (n.vis.border_width() > 0.0)
                .then(|| n.vis.border_bottom.map(|b| self.color(n.id, P_BORDER_BOTTOM, b)))
                .flatten(),
            keyboard_dismiss_mode: n.scroll_edges.keyboard_dismiss,
            ignores_invert_colors: n.vis.cold.get().and_then(|c| c.ignores_invert_colors),
            scroll_snap_type: snap.map_or_else(Default::default, |s| s.snap_type),
            scroll_snap_align: snap.map_or_else(Default::default, |s| [s.align_x, s.align_y]),
            scroll_snap_stop: snap.map_or_else(Default::default, |s| s.stop),
            scroll_snap_margin: snap.map_or([0.0; 4], |s| s.margin),
            scroll_padding: snap.and_then(|s| s.padding),
        })
    }

    /// Whether the root's own fill is dark, when it has an opaque one (headless `--keys` caps
    /// follow it, so they flip when the app changes theme itself).
    #[doc(hidden)] pub fn backdrop_dark(&self) -> Option<bool> {
        if self.transparent { return None; }
        let n = self.tree.get_node(self.tree.app_root())?;
        let c = self.color(n.id, P_FILL, n.vis.fill);
        (c.a > 0.5).then_some(c.luminance() < 0.25)
    }

    /// Returns `(text_ptr_addr, text_capacity)` for the first live mounted input node whose key
    /// equals `key_or_path` or whose path contains `key_or_path`, reading `NodeCold` immutably
    /// without triggering CoW clones.
    #[doc(hidden)] pub fn input_snapshot_buffer(&self, key_or_path: &str) -> Option<(usize, usize)> {
        self.tree.walk_present().find_map(|i| {
            let n = self.tree.node(i);
            let matches =
                n.key.as_deref() == Some(key_or_path) || n.path.as_str().contains(key_or_path);
            if !matches {
                return None;
            }
            let inp = n
                .cold
                .get()
                .and_then(|c| c.rare.get())
                .and_then(|r| r.input.as_deref())?;
            Some((inp.edit.text.as_ptr().addr(), inp.edit.text.capacity()))
        })
    }
}

#[cfg(any(test, feature = "test-helpers"))]
rune_core::tls::thread_local! { static ELEMENTS_BUILDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) }; }
#[cfg(any(test, feature = "test-helpers"))]
#[doc(hidden)] pub fn count_elements_builds<R>(f: impl FnOnce() -> R) -> (R, usize) {
    ELEMENTS_BUILDS.with(|c| c.set(0));
    let out = f();
    (out, ELEMENTS_BUILDS.with(|c| c.get()))
}

/// Applies node `i`'s active flattened spatial-node translation to `[x, y, w, h]` in logical
/// points using a split `PaintState` borrow (matching [`RuntimeCore::spatial_offset_xywh`]).
#[inline(always)]
pub(crate) fn spatial_offset_xywh_from(
    paint: &crate::runtime::paint::state::PaintState,
    _scale: f32,
    i: usize,
    r: [f32; 4],
) -> [f32; 4] {
    if !paint.spatial.is_active() { return r; }
    let sid = paint.spatial.cur_sid_of(i);
    if sid == 0 { return r; }
    let [dx, dy] = paint.spatial.exact_offset_pt(sid);
    [r[0] + dx, r[1] + dy, r[2], r[3]]
}

/// Converts node `i`'s parent clip `clip_px` (`[x0, y0, x1, y1]`, device pixels) into window
/// device pixels by shifting non-open edges by the parent spatial scope and intersecting the
/// flattened spatial clip chain (preserving exact `NO_CLIP` sentinels).
#[inline]
pub(crate) fn spatial_clip_px_from(
    paint: &crate::runtime::paint::state::PaintState,
    i: usize,
    clip_px: [f32; 4],
) -> [f32; 4] {
    let nodes = paint.spatial.nodes();
    if nodes.is_empty() { return clip_px; }
    let sid = paint.spatial.cur_sid_of(i);
    if sid == 0 { return clip_px; }
    let shift_sid = paint.spatial.pre_open_owner_parent(sid, i).unwrap_or(sid);
    let mut clip = if let Some(sn) = (shift_sid != 0).then(|| nodes.get(usize::from(shift_sid))).flatten() {
        const OPEN: f32 = 9e5;
        let sh = |v: f32, d: f32| if v.abs() >= OPEN { v } else { v + d };
        [sh(clip_px[0], sn.offset[0]), sh(clip_px[1], sn.offset[1]), sh(clip_px[2], sn.offset[0]), sh(clip_px[3], sn.offset[1])]
    } else {
        clip_px
    };
    let mut cur = usize::from(sid);
    for _ in 0..5 {
        let Some(sn) = nodes.get(cur) else { break };
        clip = intersect(clip, sn.clip);
        let next = ((sn.meta >> 8) & 0xFF) as usize;
        if next == 0 || next == cur { break; }
        cur = next;
    }
    clip
}
