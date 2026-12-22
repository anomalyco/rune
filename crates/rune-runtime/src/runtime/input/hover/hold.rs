//! Moving-layout hover hold state, scratch buffers, and track helpers for `hover.rs`.
use super::*;

/// Hover under a pointer that hasn't moved while layout carries content under it: a row
/// expanding and the rows below sliding, a growth stack, a flight, a glide the app asked for.
/// As on macOS, where tracking areas enter and exit as the mouse moves and re-sync once layout
/// settles, hover doesn't light each row that passes: it waits for the motion to settle or the
/// pointer to move. What leaves the tree or turns inert lets go at once, and presses are never
/// held.
/// Currently hovered source byte offset reported to a text node's [`crate::El::on_hover_offset`]
/// handler.
#[derive(Clone)]
#[doc(hidden)] pub struct HoveredTextOffset {
    #[doc(hidden)] pub path: types::NodePath,
    #[doc(hidden)] pub node_id: crate::NodeId,
    #[doc(hidden)] pub offset: usize,
    #[doc(hidden)] pub handler: crate::el::HoverOffsetFn,
}

/// Active [`crate::El::on_hover_offset`] hover state and saved leave handlers for nodes that
/// unmounted, switched, or dropped their handler while hovered.
#[derive(Default)]
#[doc(hidden)] pub struct TextHoverState {
    #[doc(hidden)] pub active: Option<Box<HoveredTextOffset>>,
    gone: Vec<(types::NodePath, crate::el::HoverOffsetFn)>,
}

impl TextHoverState {
    #[inline]
    #[doc(hidden)] pub fn rest(&mut self) {
        crate::runtime::rest::shrink_vec(&mut self.gone, 8);
    }

    #[inline]
    #[doc(hidden)] pub fn clear(&mut self) {
        self.active = None;
        self.gone.clear();
    }

    #[inline]
    #[doc(hidden)] pub fn push_gone(&mut self, path: types::NodePath, f: crate::el::HoverOffsetFn) {
        self.gone.push((path, f));
    }

    #[inline]
    #[doc(hidden)] pub fn take_gone(&mut self, path: &str) -> Option<crate::el::HoverOffsetFn> {
        self.gone
            .iter()
            .position(|g| g.0 == path)
            .map(|i| self.gone.remove(i).1)
    }

    #[inline]
    #[doc(hidden)] pub fn prune(&mut self, n: &Node) -> Option<HoveredTextOffset> {
        self.active.take_if(|h| h.node_id == n.id).map(|h| *h)
    }

    #[inline]
    #[doc(hidden)] pub fn active_node_id(&self) -> Option<NodeId> {
        self.active.as_deref().map(|h| h.node_id)
    }
}

#[derive(Default)]
#[doc(hidden)] pub struct HoverHold {
    #[doc(hidden)] pub hold: Hold,
    /// Scratch for the hover tracks `update_interaction` would change.
    #[doc(hidden)] pub flips: Vec<Flip>,
    /// True when `flips` and `candidates` were just computed by `refresh_hover_for_build`.
    #[doc(hidden)] pub flips_ready: bool,
    /// Scratch for what `hover_within` would become.
    #[doc(hidden)] pub within: Within,
    /// Visible (`paint.seen`) plus active/special node indices reused across hover passes.
    #[doc(hidden)] pub candidates: Vec<u32>,
    /// Scratch for active `hover_group_shared` keys reused across hover passes (cleared on store).
    #[doc(hidden)] pub shared_hovered: Vec<Rc<str>>,
    /// Nodes whose hover or press track target is currently non-rest, kept so an element that
    /// scrolls offscreen still visits `update_interaction` to untint back to rest.
    #[doc(hidden)] pub active_tracks: Vec<NodeId>,
    /// Innermost `El::hover_alone` node actively shadowing ancestors (including paintless nodes
    /// with no `P_HOVER` track), kept across capture while the pointer stays over it.
    #[doc(hidden)] pub active_alone: Option<NodeId>,
    /// `active_alone` candidate precomputed alongside `flips` during `refresh_hover_for_build`.
    #[doc(hidden)] pub pending_alone: Option<NodeId>,
    /// Pre-commit hover flips carried across a tree-mutating commit (`carry.rs`).
    #[doc(hidden)] pub carried: super::carry::CarriedInteraction,
    /// Screen-space landing edges (`[x0, y0, x1, y1]` in points) for active matched flights painted this frame.
    #[doc(hidden)] pub flight_rests: Vec<(NodeId, [f32; 4])>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub interaction_passes: usize,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum Hold {
    /// Hover follows the pointer, and moving layout may hold it.
    #[default]
    Free,
    /// The last pass held hover: moving layout carried an element whose hover would change.
    Held,
    /// The pointer moved, pressed or a hand glide scrolled while layout moved: hover follows the
    /// pointer until the motion settles or a hand scroll step re-arms the hold.
    /// `this_frame` stays true through the frame that released the hold so an already-running
    /// coast or notch ease paints the moved pointer's hover on that frame before re-arming on
    /// the next frame while the pointer is still again.
    Released { this_frame: bool },
}

impl capture::PointerState {
    /// Whether a touchscreen-initiated momentum/rebound coast is still running.
    /// Phased trackpad coasts (`touch_origin: false`) remain hover-eligible.
    #[inline]
    #[doc(hidden)] pub fn is_touch_coasting(&self) -> bool {
        matches!(
            self.touch.scroll,
            Some(crate::runtime::scroll_touch::TouchScroll::Coasting { touch_origin: true, .. })
        )
    }

    /// Whether the pointer may currently hover elements, emit hover transitions, or open pointer
    /// tooltips: inside the window, not an active touch contact, and not in a touch-origin coast.
    #[inline]
    #[doc(hidden)] pub fn hovers(&self) -> bool {
        !self.left() && !self.is_touch_input() && !self.is_touch_coasting()
    }

    #[inline]
    #[doc(hidden)] pub fn active_tracks_empty(&self) -> bool { self.hover_hold.active_tracks.is_empty() }

    #[inline]
    #[doc(hidden)] pub fn track_active_node(&mut self, id: NodeId) {
        track_active_id(&mut self.hover_hold.active_tracks, id);
    }

    #[inline]
    #[doc(hidden)] pub fn flight_rests_mut(&mut self) -> &mut Vec<(NodeId, [f32; 4])> { &mut self.hover_hold.flight_rests }

    /// Hover may wait on moving layout: the pointer is in the window, holds no press, and
    /// hasn't moved since the motion started.
    #[inline]
    #[doc(hidden)] pub fn hover_may_hold(&self) -> bool {
        self.pos.is_some() && !self.press.is_held() && !self.long_press.has_active_drag() && !self.hover_hold.released()
    }

    /// The pointer moved or pressed, or keys / a hand glide scrolled: hover follows the pointer
    /// through the layout moving now, until it settles.
    #[inline]
    #[doc(hidden)] pub fn release_hover_hold(&mut self, layout_moving: impl FnOnce() -> bool) {
        let was_released = self.hover_hold.released();
        let before = self.hover_hold.hold;
        let moving = !was_released && layout_moving();
        self.hover_hold.release(moving);
        if self.hover_hold.hold != before && !was_released { self.hover_dirty = true; }
    }

    /// Ends the current frame for `HoverHold` so a release on this frame allows subsequent coast
    /// or notch-ease frames to re-arm while the pointer stays still.
    #[inline]
    #[doc(hidden)] pub fn hover_hold_frame_ends(&mut self) {
        self.hover_hold.finish_frame();
    }

    /// Removes a pruned node from hover tracking; returns true if its leave must still be queued.
    #[doc(hidden)] pub fn prune_hover(&mut self, n: &Node) -> bool {
        let inside = self.hover_within.iter().position(|p| *p == n.path).map(|at| self.hover_within.remove(at)).is_some();
        if inside { self.hover_dirty = true; }
        let shown = self.hover_delays.forget(&n.path);
        let heard = if n.handlers.hover_delay == [0.0; 2] { inside } else { shown };
        let Some(f) = n.handlers.on_hover_change.clone().filter(|_| heard) else { return false };
        self.push_hover_gone(n.path.clone(), f);
        true
    }

    /// Removes a pruned node from link-hover tracking; returns the hovered link if a leave must
    /// still be queued.
    #[doc(hidden)] pub fn prune_link_hover(&mut self, n: &Node) -> Option<capture::HoveredLink> {
        self.link_hover.take_if(|h| h.node_id == n.id).map(|h| *h)
    }
}

impl HoverHold {
    /// The last pass held hover.
    #[doc(hidden)] pub fn held(&self) -> bool { self.hold == Hold::Held }

    /// Hover follows the pointer until layout settles.
    #[doc(hidden)] pub fn released(&self) -> bool { matches!(self.hold, Hold::Released { .. }) }

    /// Released on an earlier frame, so a coast or notch-ease step while the pointer stays still
    /// may re-arm the hold.
    #[doc(hidden)] pub fn released_before_frame(&self) -> bool {
        matches!(self.hold, Hold::Released { this_frame: false })
    }

    /// Notes whether this pass held hover. Released, nothing holds it.
    #[doc(hidden)] pub fn set_held(&mut self, held: bool) {
        if !self.released() { self.hold = if held { Hold::Held } else { Hold::Free }; }
    }

    /// The hand moved: with layout `moving`, hover follows the pointer until it settles.
    #[doc(hidden)] pub fn release(&mut self, moving: bool) {
        match self.hold {
            Hold::Released { .. } => self.hold = Hold::Released { this_frame: true },
            _ => self.hold = if moving { Hold::Released { this_frame: true } } else { Hold::Free },
        }
    }

    /// Layout settled: a released hold may hold again.
    #[doc(hidden)] pub fn settled(&mut self) {
        if self.released() { self.hold = Hold::Free; }
    }

    /// Ends the frame that released the hold so a subsequent coast or notch-ease frame can re-arm.
    #[doc(hidden)] pub fn finish_frame(&mut self) {
        if let Hold::Released { this_frame } = &mut self.hold {
            *this_frame = false;
        }
    }

    #[doc(hidden)] pub fn rest(&mut self) {
        use crate::runtime::rest::shrink_vec;
        shrink_vec(&mut self.shared_hovered, 8);
        shrink_vec(&mut self.carried.flips, 8);
        shrink_vec(&mut self.flight_rests, 16);
    }
}

/// Which hover-family track a [`Flip`] targets.
#[derive(Clone, Copy, PartialEq, Eq)]
#[doc(hidden)] pub enum FlipKind {
    Hover,
    GroupLit,
    HoverScale,
    GroupScale,
}

impl FlipKind {
    #[inline]
    #[doc(hidden)] pub fn prop(self) -> rune_motion::Prop<f32> {
        match self {
            Self::Hover => P_HOVER,
            Self::GroupLit => P_GROUP_LIT,
            Self::HoverScale => P_HOVER_SCALE,
            Self::GroupScale => P_GROUP_SCALE,
        }
    }

    #[inline]
    #[doc(hidden)] pub fn rest(self) -> f32 {
        match self {
            Self::Hover | Self::GroupLit => 0.0,
            Self::HoverScale | Self::GroupScale => 1.0,
        }
    }
}

/// Node `i`'s hover track: where it would go, how, whether that changes it, and whether it
/// lands now whatever the hold (a leave from an element turned inert/disabled or under Reduce Motion).
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct Flip {
    #[doc(hidden)] pub i: usize,
    #[doc(hidden)] pub id: NodeId,
    #[doc(hidden)] pub on: bool,
    #[doc(hidden)] pub target: f32,
    #[doc(hidden)] pub anim: Anim,
    #[doc(hidden)] pub changed: bool,
    #[doc(hidden)] pub now: bool,
    #[doc(hidden)] pub kind: FlipKind,
}

/// What `hover_within` would become: the `on_hover_change` elements the pointer is inside
/// (one node per path), and those of them entering.
#[derive(Default)]
#[doc(hidden)] pub struct Within {
    #[doc(hidden)] pub inside: Vec<usize>,
    #[doc(hidden)] pub entering: Vec<usize>,
}

/// Viewport `s` moves content under a still pointer from a hand scroll at `now`: a wheel or
/// trackpad delta's settle hold, a wheel notch's ease, or a fling/trackpad coast.
#[doc(hidden)] pub fn scroll_hand_carries(s: &ScrollState, now: f64) -> bool {
    s.hand_at(now)
        || s.mode.wheel().is_some()
        || matches!(s.x.motion, XMotion::Wheel(_))
        || s.coast().abs() > 1.0
        || s.x.coast().abs() > 1.0
        || s.coast_elastic[0]
        || s.coast_elastic[1]
}

/// Viewport `s` moves content under a still pointer at `now`: a glide, a hand scroll, an app's
/// instant scrolls frame after frame (a glide it steps itself), or slack letting rows down.
fn scroll_carries(s: &ScrollState, now: f64) -> bool {
    s.glide().is_some() || s.x.carried() || s.hold_at(now) || s.slack.moving() || scroll_hand_carries(s, now)
}

#[doc(hidden)] pub fn retain_active_track(scene: &mut Scene, n: &Node, target: [f32; 4], exiting: bool, id: NodeId, changed: &mut bool) -> bool {
    let p = n.press_scale_opt(target);
    let (ps, ps_y, po) = (p.is_some(), p.is_some_and(|[x, y]| x != y), n.handlers.get().is_some_and(|h| h.press_offset.is_some()));
    let (gm, hs, gs) = n.vis.cold.get().map_or((false, false, false), |c| {
        (c.group_motion.is_some(), c.hover_scale.is_some(), c.group_scale.is_some())
    });
    let mut keep = false;
    for (prop, rest, cap) in [
        (P_HOVER, 0.0, n.vis.tracks_hover_paint() || n.vis_flags.hover_group()),
        (P_GROUP_LIT, 0.0, gm),
        (P_HOVER_SCALE, 1.0, hs),
        (P_GROUP_SCALE, 1.0, gs),
        (P_PRESS, 0.0, n.vis.tracks_press()), (P_PRESS_SCALE, 1.0, ps), (P_PRESS_SCALE_Y, 1.0, ps_y), (P_PRESS_OX, 0.0, po), (P_PRESS_OY, 0.0, po),
    ] {
        if scene.store().target(id, prop).unwrap_or(rest) != rest {
            if cap || exiting { keep = true; } else { scene.set(id, prop, rest); *changed = true; }
        }
    }
    keep
}

/// True when `Scene::animate` has observable work even at an unchanged target: a completion
/// token, a uniform velocity impulse, or a decay curve (matching `AnimationStore::animate_raw`).
#[inline]
pub(super) fn anim_acts_at_target(anim: Anim) -> bool {
    anim.token != 0
        || matches!(anim.velocity, rune_motion::Velocity::Uniform(_))
        || matches!(anim.curve, rune_motion::Curve::Decay(_))
}

#[doc(hidden)] pub fn track_active_id(active: &mut Vec<NodeId>, id: NodeId) {
    if !active.contains(&id) { active.push(id); }
}

/// Replaces `slot` with `path` while reusing its existing `String` allocation when present.
#[inline]
#[doc(hidden)] pub fn set_opt_path(slot: &mut Option<String>, path: Option<&str>) {
    match (slot, path) {
        (Some(cur), Some(p)) => { cur.clear(); cur.push_str(p); }
        (slot, p) => *slot = p.map(str::to_owned),
    }
}

/// Updates `dst` in place to hold `nodes[i].path` for each `i` in `indices`, reusing `String`
/// allocations across row-to-row hover transitions.
#[inline]
#[doc(hidden)] pub fn sync_within_paths(dst: &mut Vec<String>, nodes: &[Node], indices: &[usize]) {
    for (s, &i) in dst.iter_mut().zip(indices) {
        s.clear();
        s.push_str(&nodes[i].path);
    }
    if indices.len() < dst.len() {
        dst.truncate(indices.len());
    } else {
        dst.extend(indices[dst.len()..].iter().map(|&i| nodes[i].path.to_string()));
    }
}

/// `TreeState` counterpart of [`sync_within_paths`].
#[inline]
#[doc(hidden)] pub fn sync_within_paths_tree(dst: &mut Vec<String>, tree: &types::TreeState, indices: &[usize]) {
    for (s, &i) in dst.iter_mut().zip(indices) {
        s.clear();
        s.push_str(&tree.node(i).path);
    }
    if indices.len() < dst.len() {
        dst.truncate(indices.len());
    } else {
        dst.extend(indices[dst.len()..].iter().map(|&i| tree.node(i).path.to_string()));
    }
}

#[inline]
#[doc(hidden)] pub fn hover_scale_anim(curves: Option<(Anim, Anim)>, active: bool) -> Anim {
    match curves {
        Some((enter, exit)) => if active { enter } else { exit },
        None => if active { crate::tok::motion::INSTANT.into() } else { crate::tok::motion::INSTANT_EXIT.into() },
    }
}

impl RuntimeCore {
    /// Whether a hand scroll should arm its hover-hold timer: a non-touch pointer is inside the
    /// window and not holding a press or drag.
    #[inline]
    #[doc(hidden)] pub fn tracks_hand_scroll_hover(&self) -> bool {
        self.pointer.pos.is_some()
            && self.pointer.hovers()
            && !self.pointer.press.is_held()
            && !self.pointer.long_press.has_active_drag()
            && !self.edit.selectable.phase.dragging()
    }

    /// Topmost live, allowed wheel/hover surface at `(x, y)` (skipping `El::hover_passes_below`
    /// layers and respecting modal occlusion), used to verify a scrolling viewport carries what
    /// the pointer hovers rather than sitting behind an overlapping foreground layer.
    fn hover_scroll_chain_start(&self, x: f32, y: f32) -> Option<usize> {
        if self.modal_blocking_point(x, y).is_some() {
            return None;
        }
        self.find_wheel_hit_at(x, y, |id, r| {
            if !self.hit_contains(id, r, x, y) {
                return None;
            }
            let i = self.tree.slot_of_id(id)?;
            (!self.subtree_exiting(i) && self.allowed(i) && !self.tree.node(i).focus.hover_below)
                .then_some(i)
        })
    }

    /// Whether viewport `id` carries the topmost hit-tested surface under the pointer (walking
    /// non-`El::above` ancestors from `hover_scroll_chain_start` so an overlapping foreground
    /// viewport or overlay occludes a background latched viewport).
    fn pointer_under_scroll_viewport(&self, id: NodeId) -> bool {
        if !self.pointer.hovers() {
            return false;
        }
        let Some((x, y)) = self.pointer.pos else {
            return false;
        };
        let Some(vi) = self.tree.slot_of_id(id) else {
            return false;
        };
        if self.subtree_exiting(vi) || !self.allowed(vi) {
            return false;
        }
        let Some(start) = self.hover_scroll_chain_start(x, y) else {
            return false;
        };
        let mut cur = Some(start);
        while let Some(k) = cur {
            if k == vi {
                return true;
            }
            let n = self.tree.node(k);
            if n.above.is_some() {
                break;
            }
            cur = n.parent();
        }
        false
    }

    /// Records a hand-scroll input step on viewport `id` at `now`: arms its `HAND_HOLD` settle
    /// timer and, when a prior pointer move had released `HoverHold` while `id` carries the
    /// topmost hit-tested surface under the pointer, re-arms the hold so rows carried by this and
    /// later steps wait to enter.
    #[doc(hidden)] pub fn note_hand_scroll_step(&mut self, id: NodeId, now: f64) {
        self.note_hand_scroll_motion(id, now, false);
    }

    /// Records a per-frame hand-scroll coast or notch-ease step on viewport `id` at `now`: arms
    /// its `HAND_HOLD` settle timer and, once the pointer stays still on a frame after the one
    /// that released `HoverHold`, re-arms the hold when `id` carries the topmost hit-tested
    /// surface under the pointer.
    #[doc(hidden)] pub fn note_hand_scroll_frame(&mut self, id: NodeId, now: f64) {
        self.note_hand_scroll_motion(id, now, true);
    }

    fn note_hand_scroll_motion(&mut self, id: NodeId, now: f64, defer_release_frame: bool) {
        if let Some(st) = self.scroll.scrolls.get_mut(&id) {
            st.hand_moved(now);
        }
        let can_rearm = if defer_release_frame {
            self.pointer.hover_hold.released_before_frame()
        } else {
            self.pointer.hover_hold.released()
        };
        if !can_rearm {
            return;
        }
        if self.pointer_under_scroll_viewport(id) {
            self.pointer.hover_hold.settled();
            self.pointer.hover_dirty = true;
        }
    }

    /// Element `i` sits inside a viewport carried by a hand scroll at `self.clock`.
    #[doc(hidden)] pub fn hand_carries(&self, i: usize) -> bool {
        !self.scroll.scrolls.is_empty()
            && std::iter::successors(self.tree.node(i).parent(), |&k| self.tree.node(k).parent())
                .any(|k| {
                    let id = self.tree.node(k).id;
                    self.scroll.scrolls.get(&id).is_some_and(|s| {
                        scroll_hand_carries(s, self.clock) || self.scroll.wheel_phased_carries(id, self.clock)
                    })
                })
    }

    /// Whether a previously hovered element at `prev` stays while hover is held: under a hand
    /// scroll, what the scroll carried off the pointer lets go now (only keeping `prev` if it is
    /// still `next`); under layout motion or an app glide, `prev` stays until it leaves the tree
    /// or turns inert.
    #[doc(hidden)] pub fn held_stays(&self, prev: &str, next: Option<usize>) -> Option<usize> {
        let i = self.hover_live(prev)?;
        (next == Some(i) || !self.hand_carries(i)).then_some(i)
    }

    /// Whether `prev` stays in `hover_within` while hover is held.
    #[doc(hidden)] pub fn within_stays(&self, prev: &str, inside: &[usize]) -> bool {
        let Some(i) = self.hover_live(prev) else { return false };
        inside.iter().any(|&j| self.tree.node(j).path == prev) || !self.hand_carries(i)
    }

    /// Whether a hovered link stays under `held`: under a hand scroll, it leaves as soon as the
    /// link moves out from under the pointer.
    #[doc(hidden)] pub fn link_held_stays(&self, i: usize, cur: &capture::HoveredLink) -> bool {
        if !self.hand_carries(i) { return true; }
        let Some((x, y)) = self.pointer.pos else { return false };
        self.pointer.hovered.as_deref() == Some(cur.path.as_str()) && self.link_at(i, x, y) == Some(cur.link_index)
    }

    /// Whether a hovered text byte offset stays under `held`: under a hand scroll, it clears as
    /// soon as the glyph moves out from under the pointer.
    #[doc(hidden)] pub fn text_hover_held_stays(&self, i: usize, cur: &HoveredTextOffset) -> bool {
        if !self.hand_carries(i) { return true; }
        let Some((x, y)) = self.pointer.pos else { return false };
        self.pointer.hover_hit.as_ref() == Some(&cur.path)
            && self.node_glyph_offset_at(i, x, y) == Some(cur.offset)
    }

    /// The innermost `hover_alone` element under the pointer.
    #[doc(hidden)] pub fn hovered_alone_in(&self, top: Option<usize>, candidates: &[u32]) -> Option<usize> {
        if !self.tree.has_hover_alone { return None; }
        self.pointer.pos?;
        let (captured, prev_alone) = (self.hover_captured_path(), self.pointer.hover_hold.active_alone);
        candidates.iter().map(|&idx| idx as usize)
            .filter(|&i| {
                let n = self.tree.node(i);
                n.vis.cold.get().is_some_and(|c| c.hover_alone)
                    && !self.subtree_exiting(i)
                    && self.allowed(i)
                    && self.pointer_hovers(i, top)
                    && self.capture_allows_within(i, captured, prev_alone == Some(n.id))
            })
            .max_by_key(|&i| self.tree.node(i).path.len())
    }

    /// Whether `start` or any of its ancestors belongs to `hover_group_shared(key)`.
    #[doc(hidden)] pub fn ancestor_has_hover_share(&self, start: usize, key: &Rc<str>) -> bool {
        focus::ancestor_indices(&self.tree, Some(start)).any(|k| {
            self.tree.node(k).vis.cold.get().and_then(|c| c.hover_share.as_ref()) == Some(key)
        })
    }

    /// Whether node `i` (with `hover_group_shared(key)`) under the pointer may keep `key` active
    /// while `captured` holds the pointer: `i` holds the capture, `captured` is an ancestor of an
    /// already-lit `i`, or an active text-selection drag anchored inside `key` is over `i`.
    #[inline]
    fn capture_allows_shared_member(
        &self,
        i: usize,
        key: &Rc<str>,
        captured: Option<&str>,
        sel_anchor: Option<usize>,
    ) -> bool {
        let Some(cap) = captured else { return true };
        let n = self.tree.node(i);
        holds(&n.path, cap)
            || (holds(cap, &n.path) && self.scene.store().target(n.id, P_HOVER).unwrap_or(0.0) > 0.0)
            || sel_anchor.is_some_and(|a| self.ancestor_has_hover_share(a, key))
    }

    /// Fills `out` with `hover_group_shared` keys under the pointer or holding keyboard focus.
    #[doc(hidden)] pub fn fill_shared_hovered(&self, top: Option<usize>, candidates: &[u32], out: &mut Vec<Rc<str>>) {
        out.clear();
        if !self.tree.has_hover_share { return; }
        let captured = self.hover_captured_path();
        let sel_anchor = captured
            .filter(|_| self.edit.selectable.phase.dragging())
            .and_then(|_| self.edit.selectable.phase.selection())
            .and_then(|s| self.tree.index_of_path(&s.path));
        for &idx in candidates {
            let i = idx as usize;
            let n = self.tree.node(i);
            let Some(vc) = n.vis.cold.get() else { continue };
            let Some(key) = vc.hover_share.as_ref() else { continue };
            let ptr = self.pointer_hovers(i, top)
                && self.capture_allows_shared_member(i, key, captured, sel_anchor);
            let kbd = !vc.hover_pointer_only
                && self.keyboard_within(i)
                && captured.is_none_or(|cap| holds(&n.path, cap));
            if !self.subtree_exiting(i) && self.allowed(i) && (ptr || kbd) {
                out.push(key.clone());
            }
        }
    }

    #[inline]
    #[doc(hidden)] pub fn hover_scale_enabled(&self, i: usize) -> bool {
        self.allowed(i) && !(self.tree.has_disabled && self.node_disabled(i))
    }

    #[doc(hidden)] pub fn hover_scale_flip(
        &self,
        i: usize,
        top: Option<usize>,
        captured: Option<&str>,
        alone: Option<usize>,
        shared: &[Rc<str>],
    ) -> Option<Flip> {
        let n = self.tree.node(i);
        let vc = n.vis.cold.get()?;
        let scale = vc.hover_scale?;
        if self.subtree_exiting(i) { return None; }
        let pointer_inside = self.pointer_hovers(i, top);
        let kbd_hit = self.kbd.focus.keyboard() && !vc.hover_pointer_only && (
            self.kbd.focus.path() == Some(n.path.as_str())
                || (n.vis_flags.hover_group() && self.keyboard_within(i))
        );
        let shared_on = !shared.is_empty() && vc.hover_share.as_ref().is_some_and(|k| shared.contains(k));
        let inside = pointer_inside || shared_on || kbd_hit;
        let held = self.pointer.hovers() && captured == Some(n.path.as_str()) && if self.pointer.pressing() { self.pointer.press_inside() } else { inside };
        let enabled = self.hover_scale_enabled(i);
        let shadowed = alone.is_some_and(|a| a != i && holds(&n.path, &self.tree.node(a).path));
        let prev = self.scene.store().target(n.id, P_HOVER_SCALE).unwrap_or(1.0);
        let on = enabled && (inside || held) && !shadowed
            && captured.is_none_or(|p| {
                holds(&n.path, p) || shared_on || (prev != 1.0 && pointer_inside && holds(p, &n.path))
            });
        let active = on && !self.reduced_motion;
        let target = if active { scale } else { 1.0 };
        let anim = hover_scale_anim(n.hover_motion(&self.tree.tables), active);
        let now = (!on && !enabled) || (!active && self.reduced_motion);
        Some(Flip { i, id: n.id, on: active, target, anim, changed: prev != target, now, kind: FlipKind::HoverScale })
    }

    #[doc(hidden)] pub fn group_scale_flip(
        &self,
        i: usize,
        top: Option<usize>,
        captured: Option<&str>,
        alone: Option<usize>,
        shared: &[Rc<str>],
    ) -> Option<Flip> {
        let n = self.tree.node(i);
        let vc = n.vis.cold.get()?;
        let scale = vc.group_scale?;
        if self.subtree_exiting(i) { return None; }
        let enabled = self.hover_scale_enabled(i);
        let group_idx = self.group_above(i);
        let lit = group_idx
            .and_then(|g| self.hover_flip(g, top, captured, alone, shared))
            .is_some_and(|f| f.on);
        let on = enabled && (lit || group_focused(self.kbd.focus.keyboard(), self.kbd.focus.path(), n));
        let active = on && !self.reduced_motion;
        let target = if active { scale } else { 1.0 };
        let prev = self.scene.store().target(n.id, P_GROUP_SCALE).unwrap_or(1.0);
        let curves = vc.group_motion.as_deref().copied()
            .or_else(|| group_idx.and_then(|g| self.tree.node(g).hover_motion(&self.tree.tables)))
            .or_else(|| n.hover_motion(&self.tree.tables));
        let anim = hover_scale_anim(curves, active);
        let now = (!on && !enabled) || (!active && self.reduced_motion);
        Some(Flip { i, id: n.id, on: active, target, anim, changed: prev != target, now, kind: FlipKind::GroupScale })
    }

    #[inline]
    #[doc(hidden)] pub fn push_scale_flips(
        &self,
        i: usize,
        top: Option<usize>,
        captured: Option<&str>,
        alone: Option<usize>,
        shared: &[Rc<str>],
        flips: &mut Vec<Flip>,
    ) {
        if self.tree.has_hover_scale && let Some(f) = self.hover_scale_flip(i, top, captured, alone, shared) && f.changed {
            flips.push(f);
        }
        if self.tree.has_group_scale && let Some(f) = self.group_scale_flip(i, top, captured, alone, shared) && f.changed {
            flips.push(f);
        }
    }

    #[inline]
    #[doc(hidden)] pub fn scale_flips_changed(
        &self,
        i: usize,
        top: Option<usize>,
        captured: Option<&str>,
        alone: Option<usize>,
        shared: &[Rc<str>],
    ) -> bool {
        (self.tree.has_hover_scale && self.hover_scale_flip(i, top, captured, alone, shared).is_some_and(|f| f.changed))
            || (self.tree.has_group_scale && self.group_scale_flip(i, top, captured, alone, shared).is_some_and(|f| f.changed))
    }

    #[inline]
    #[doc(hidden)] pub fn include_offscreen_group_candidate(&self, i: usize, paint_seen: &crate::runtime::paint::state::BitVec) -> bool {
        let Some(c) = self.tree.node(i).vis.cold.get() else { return false };
        c.group_motion.is_some()
            || c.hover_share.is_some()
            || (c.group_scale.is_some()
                && (self.tree.has_hover_share
                    || self.kbd.focus.keyboard()
                    || self.group_above(i).is_some_and(|g| paint_seen[g])))
    }

    /// A matched flight drawn under the pointer that also lands under it brings its element
    /// to the pointer rather than sweeping unrelated content past it.
    fn flies_to_pointer(&self, k: usize) -> bool {
        if !self.pointer.hovers() || self.motion.flying.is_empty() || self.pointer.hover_hold.flight_rests.is_empty() {
            return false;
        }
        let Some((x, y)) = self.pointer.pos else { return false };
        let id = self.tree.node(k).id;
        if !self.motion.flying.iter().any(|f| f.0 == id) {
            return false;
        }
        let Some(&(_, rest)) = self.pointer.hover_hold.flight_rests.iter().find(|&&(fid, _)| fid == id) else {
            return false;
        };
        let Some(d) = self.paint.drawn.get(k).copied().filter(|d| d[2] > 0.0 || d[3] > 0.0) else { return false };
        let d = self.spatial_offset_xywh(k, d);
        x >= d[0] && x < d[0] + d[2] && y >= d[1] && y < d[1] + d[3]
            && x >= rest[0] && x < rest[2] && y >= rest[1] && y < rest[3]
    }

    /// Whether `k`'s `prop::FRAME` spring moves `child` (or `k` itself, when `child` is `None`).
    fn frame_carries(&self, k: usize, child: Option<usize>) -> bool {
        let store = self.scene.store();
        let n = self.tree.node(k);
        let id = n.id;
        if !store.is_animating(id, prop::FRAME) { return false; }
        let Some(c) = child else { return true };
        let scaled_or_turned = (n.static_scale - 1.0).abs() > 1e-5
            || (n.scale_track() && self.scene.get(id, P_SCALE).is_some_and(|s| (s - 1.0).abs() > 1e-5))
            || (crate::runtime::motion::tracks::interaction_scale(&self.scene, n, self.node_target(k)) - 1.0).abs() > 1e-5
            || presented_press_scale_xy(&self.scene, n, self.node_target(k)).is_some()
            || n.vis.has_affine() || has_presented_3d(&self.scene, n) || self.scene.presented(id).is_some_and(|p| (p.transform.scale.x - 1.0).abs() > 1e-5 || (p.transform.scale.y - 1.0).abs() > 1e-5 || p.transform.rotate != 0.0);
        if scaled_or_turned { return true; }
        let x_lane = if self.tree.node(c).vis_flags.ride_trailing() { 2 } else { 0 };
        let ride_y = self.scene.ride_vertical(self.tree.node(c).id);
        let y_moves = if ride_y >= 1.0 {
            store.is_lane_animating(id, prop::FRAME, 3)
        } else if ride_y > 0.0 {
            store.is_lane_animating(id, prop::FRAME, 1) || store.is_lane_animating(id, prop::FRAME, 3)
        } else {
            store.is_lane_animating(id, prop::FRAME, 1)
        };
        store.is_lane_animating(id, prop::FRAME, x_lane) || y_moves
    }

    /// Element `i` is carried by moving layout.
    #[doc(hidden)] pub fn layout_carries(&self, i: usize) -> bool {
        let store = self.scene.store();
        let mut at = Some(i);
        let mut child = None;
        while let Some(k) = at {
            let id = self.tree.node(k).id;
            let moves = self.frame_carries(k, child)
                || store.is_animating(id, prop::OFFSET)
                || store.is_animating(id, prop::TRAVEL);
            if (moves && !self.flies_to_pointer(k))
                || (!self.motion.stacks.is_empty() && self.motion.stacks.get(&id).is_some_and(|s| s.moving))
                || (!self.motion.grows.is_empty() && self.motion.grows.get(&id).is_some_and(|g| g.moving()))
                || (!self.scroll.scrolls.is_empty()
                    && self.scroll.scrolls.get(&id).is_some_and(|s| {
                        scroll_carries(s, self.clock) || self.scroll.wheel_phased_carries(id, self.clock)
                    }))
            {
                return true;
            }
            child = Some(k);
            at = self.tree.node(k).parent();
        }
        false
    }

    /// Any layout moving at all: the running stacks, growths, glides, flights and spring tracks.
    #[doc(hidden)] pub fn layout_moving(&self) -> bool {
        let layout = [prop::FRAME.id, prop::OFFSET.id, prop::TRAVEL.id];
        !self.motion.flying.is_empty()
            || self.motion.stacks.values().any(|s| s.moving)
            || self.motion.grows.values().any(|g| g.moving())
            || self.scroll.scrolls.values().any(|s| scroll_carries(s, self.clock))
            || self.scroll.wheel_phased_carrying(self.clock)
            || (self.scene.store().active_len() > 0 && self.scene.store().active().any(|(_, p)| layout.contains(&p)))
    }
}
