//! Frame-paced edge auto-scroll of the scroll viewport(s) under the pointer during an active
//! in-app drag.
//!
//! While an in-app payload drag (`El::on_drag_payload` / `El::drag_payload`) — or a held
//! `El::on_drag` press over a viewport opted in with `DragAutoScroll::on_pointer_drag(true)` —
//! holds the pointer inside a scroll viewport's edge zone, this state machine steps the viewport
//! by elapsed frame time (`dt`, capped at [`MAX_STEP`]), clamping to its scroll bounds on both
//! vertical and horizontal axes (respecting RTL flow and nested viewports).
//!
//! After each scroll step lays out and rebuilds hit geometry (`Event::Laid`), drop-target
//! hit-testing is refreshed at the stationary pointer (`Effect::RefreshHover`) so rows scrolling
//! underneath receive `PayloadHoverPhase::Leave` / `Enter` / `Over` (or updated local `Drag`
//! coordinates for opted-in `on_drag` presses). Moving back out of the edge zone, reaching the
//! scroll limits, leaving the window, or ending/cancelling the drag stops all wakes cleanly.

use crate::el::DragAutoScroll;
use crate::machine::{Attempt, Effects, Seq};

use super::*;

/// The longest elapsed step a single frame covers, so a late frame never jumps.
const MAX_STEP: f64 = 0.05;

/// Which kind of in-app drag is currently driving edge auto-scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    /// Active process-global in-app payload drag (`El::on_drag_payload` / `El::drag_payload`).
    Payload,
    /// Held `El::on_drag` press (only scrolls viewports opted in via `on_pointer_drag(true)`).
    PointerDrag,
}

/// Measured edge-zone state for one scroll axis of a viewport under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct AxisEdge {
    pub(in crate::runtime) id: NodeId,
    /// Signed offset velocity in points per second (positive increases `offset`; already mapped
    /// through `AxisScroll::toward` for RTL horizontal viewports).
    pub(in crate::runtime) speed: f32,
    /// Remaining scroll room in the direction of `speed`, in points.
    pub(in crate::runtime) room: f64,
    /// Current scroll offset, in points.
    pub(in crate::runtime) offset: f64,
    /// Maximum scroll offset, in points.
    pub(in crate::runtime) max: f64,
}

impl AxisEdge {
    #[inline]
    fn moves(self) -> bool {
        self.speed != 0.0 && self.room > 0.0
    }
}

/// Measured horizontal and vertical edge-zone targets under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) struct Edges {
    pub(in crate::runtime) x: Option<AxisEdge>,
    pub(in crate::runtime) y: Option<AxisEdge>,
}

impl Edges {
    #[inline]
    fn any_moves(self) -> bool {
        self.x.is_some_and(AxisEdge::moves) || self.y.is_some_and(AxisEdge::moves)
    }

    #[inline]
    fn any_edge(self) -> bool {
        self.x.is_some_and(|e| e.speed != 0.0) || self.y.is_some_and(|e| e.speed != 0.0)
    }
}

/// Per-axis `(viewport_id, previous_offset, direction_sign)` used to detect an axis whose last
/// step was undone or locked in place.
type AxisFrom = Option<(NodeId, f64, i8)>;
/// Per-axis `(viewport_id, max_extent)` remembered while resting at a scroll limit.
type AxisEnd = Option<(NodeId, f64)>;

/// Owned by [`ScrollTables`]: drives frame-paced drag edge auto-scroll for one window.
#[derive(Debug, Default)]
pub(in crate::runtime) struct DragEdgeScroll {
    seq: Seq,
    state: State,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum State {
    #[default]
    Idle,
    /// Stepping one or more scroll viewports while a drag holds the pointer in an edge zone.
    Running {
        attempt: Attempt,
        last: f64,
        due: f64,
        last_from: (AxisFrom, AxisFrom),
    },
    /// This frame stepped one or more viewports; once `build()` finishes layout and hit-rect
    /// rebuild, `Event::Laid` refreshes drop-target hover at the stationary pointer.
    Laying {
        next: Option<Attempt>,
        last: f64,
        last_from: (AxisFrom, AxisFrom),
        at_end: (AxisEnd, AxisEnd),
    },
    /// Pointer is held in an edge zone whose viewport(s) have reached their scroll limits. Asks
    /// for no frames; resumes if layout grows a resting viewport's extent or the pointer moves.
    AtEnd {
        x: AxisEnd,
        y: AxisEnd,
    },
}

pub(in crate::runtime) enum Event {
    /// Pointer moved (or a drag began at the current pointer) at clock time `now`.
    Moved { now: f64, edges: Edges },
    /// Frame at `now` for armed step `attempt`, with freshly measured edges under the pointer.
    Due { attempt: Attempt, now: f64, edges: Edges },
    /// The frame that stepped has laid out and rebuilt hit geometry.
    Laid,
    /// While resting in `AtEnd`, a layout changed a resting viewport's extent (`max`).
    Extent { now: f64, edges: Edges },
    /// The drag ended, was cancelled, or the pointer left this window.
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Effect {
    /// Scroll viewport `id` on `horizontal` (`true` = X, `false` = Y) by `by` offset points.
    Scroll { id: NodeId, horizontal: bool, by: f64 },
    /// Refresh drop-target hit-testing (or held `on_drag` coordinates) against rebuilt hit rects.
    RefreshHover,
    /// Wake at clock time `due` for the next scroll step.
    WakeAt(f64),
}

#[inline]
fn dir_sign(speed: f32) -> i8 {
    if speed > 0.0 {
        1
    } else if speed < 0.0 {
        -1
    } else {
        0
    }
}

fn rest(edges: Edges) -> State {
    if edges.any_edge() {
        State::AtEnd {
            x: edges.x.filter(|e| e.speed != 0.0).map(|e| (e.id, e.max)),
            y: edges.y.filter(|e| e.speed != 0.0).map(|e| (e.id, e.max)),
        }
    } else {
        State::Idle
    }
}

enum AxisStep {
    None,
    AtEnd(NodeId, f64),
    Waiting,
    Move {
        id: NodeId,
        by: f64,
        from: (NodeId, f64, i8),
        ended: Option<(NodeId, f64)>,
    },
}

impl AxisStep {
    fn continues(&self) -> bool {
        matches!(self, Self::Waiting | Self::Move { ended: None, .. })
    }

    fn from(&self) -> AxisFrom {
        match *self {
            Self::Move { from, .. } => Some(from),
            _ => None,
        }
    }

    fn at_end(&self) -> AxisEnd {
        match *self {
            Self::AtEnd(id, max) | Self::Move { ended: Some((id, max)), .. } => Some((id, max)),
            _ => None,
        }
    }
}

fn step_axis(edge: Option<AxisEdge>, prev_from: AxisFrom, dt: f64) -> AxisStep {
    let Some(e) = edge.filter(|e| e.speed != 0.0) else {
        return AxisStep::None;
    };
    if !e.moves() {
        return AxisStep::AtEnd(e.id, e.max);
    }
    let sign = dir_sign(e.speed);
    if prev_from.is_some_and(|(id, off, s)| id == e.id && s == sign && (e.offset - off).abs() <= 1e-9) {
        return AxisStep::AtEnd(e.id, e.max);
    }
    let raw_by = f64::from(e.speed) * dt;
    if raw_by == 0.0 {
        return AxisStep::Waiting;
    }
    let (by, ended) = if e.room - raw_by.abs() <= 1e-3 {
        (e.room.copysign(f64::from(e.speed)), Some((e.id, e.max)))
    } else {
        (raw_by, None)
    };
    AxisStep::Move { id: e.id, by, from: (e.id, e.offset, sign), ended }
}

pub(in crate::runtime) fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    match event {
        Event::Moved { now, edges } => {
            if !edges.any_moves() {
                *state = rest(edges);
                return Effects::none();
            }
            match *state {
                // Keep `last` and `attempt` so continuous mouse motion inside the edge band never
                // starves or resets stepping; clear `last_from` so a new target or direction isn't
                // misclassified as stuck.
                State::Running { attempt, last, due, .. } => {
                    *state = State::Running { attempt, last, due, last_from: (None, None) };
                    Effects::none()
                }
                State::Laying { next: Some(attempt), last, at_end, .. } => {
                    *state = State::Laying { next: Some(attempt), last, last_from: (None, None), at_end };
                    Effects::none()
                }
                State::Laying { next: None, last, at_end, .. } => {
                    let attempt = seq.next();
                    *state = State::Laying { next: Some(attempt), last, last_from: (None, None), at_end };
                    Effects::one(Effect::WakeAt(now))
                }
                State::Idle | State::AtEnd { .. } => {
                    let attempt = seq.next();
                    *state = State::Running { attempt, last: now, due: now, last_from: (None, None) };
                    Effects::one(Effect::WakeAt(now))
                }
            }
        }
        Event::Due { attempt, now, edges } => match *state {
            State::Running { attempt: armed, last, due, last_from } if armed == attempt && now >= due => {
                let dt = (now - last).clamp(0.0, MAX_STEP);
                let sx = step_axis(edges.x, last_from.0, dt);
                let sy = step_axis(edges.y, last_from.1, dt);
                let mut effects = Effects::none();
                if let AxisStep::Move { id, by, .. } = sx {
                    effects.push(Effect::Scroll { id, horizontal: true, by });
                }
                if let AxisStep::Move { id, by, .. } = sy {
                    effects.push(Effect::Scroll { id, horizontal: false, by });
                }
                if effects.is_empty() {
                    if sx.continues() || sy.continues() {
                        let next = seq.next();
                        *state = State::Running { attempt: next, last: now, due: now, last_from: (None, None) };
                        return Effects::one(Effect::WakeAt(now));
                    }
                    *state = rest(edges);
                    return Effects::none();
                }
                let continuing = sx.continues() || sy.continues();
                let next = continuing.then(|| seq.next());
                *state = State::Laying {
                    next,
                    last: now,
                    last_from: (sx.from(), sy.from()),
                    at_end: (sx.at_end(), sy.at_end()),
                };
                if continuing {
                    effects.push(Effect::WakeAt(now));
                }
                effects
            }
            _ => Effects::none(),
        },
        Event::Laid => {
            let State::Laying { next, last, last_from, at_end } = *state else {
                return Effects::none();
            };
            *state = match next {
                Some(attempt) => State::Running { attempt, last, due: last, last_from },
                None => State::AtEnd { x: at_end.0, y: at_end.1 },
            };
            Effects::one(Effect::RefreshHover)
        }
        Event::Extent { now, edges } => {
            let State::AtEnd { .. } = *state else {
                return Effects::none();
            };
            if edges.any_moves() {
                let attempt = seq.next();
                *state = State::Running { attempt, last: now, due: now, last_from: (None, None) };
                Effects::one(Effect::WakeAt(now))
            } else {
                *state = rest(edges);
                Effects::none()
            }
        }
        Event::Stop => {
            *state = State::Idle;
            Effects::none()
        }
    }
}

impl DragEdgeScroll {
    fn step(&mut self, event: Event) -> Effects<Effect> {
        step(&mut self.seq, &mut self.state, event)
    }

    fn attempt(&self) -> Option<Attempt> {
        match self.state {
            State::Running { attempt, .. } => Some(attempt),
            State::Laying { next, .. } => next,
            State::Idle | State::AtEnd { .. } => None,
        }
    }

    /// Actively stepping or awaiting post-step layout (not idle or resting at an end).
    #[inline]
    pub(in crate::runtime) fn running(&self) -> bool {
        matches!(self.state, State::Running { .. } | State::Laying { .. })
    }

    /// Any non-idle state (including resting `AtEnd` while held at a scroll limit).
    #[inline]
    pub(in crate::runtime) fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }
}

impl RuntimeCore {
    /// Stops any active drag edge auto-scroll immediately.
    #[inline]
    pub(in crate::runtime) fn stop_drag_edge_scroll(&mut self) {
        if self.scroll.drag_edge.active() {
            let _ = self.scroll.drag_edge.step(Event::Stop);
        }
    }

    /// Whether drag edge auto-scroll is currently non-idle (running, laying, or resting at end).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn drag_edge_scroll_active(&self) -> bool {
        self.scroll.drag_edge.active()
    }

    /// Whether an in-app drag (payload drag, or held `on_drag` press) is currently active in this
    /// window.
    fn active_drag_kind(&self) -> Option<DragKind> {
        if crate::app_drag::is_globally_active() {
            return (!self.pointer.left() && self.pointer.pos.is_some()).then_some(DragKind::Payload);
        }
        let pointer_drag = self.pointer.press_held().is_some_and(|h| h.drag_handler.is_some())
            && !self.edit.selectable.phase.dragging()
            && !self.edit.input_click.captured();
        pointer_drag.then_some(DragKind::PointerDrag)
    }

    /// Pointer moved to `(x, y)` (or a drag started at `(x, y)`): arm, continue, or stop drag edge
    /// auto-scroll for the scroll viewport(s) under the pointer.
    pub(in crate::runtime) fn drag_edge_scroll_moved(&mut self, x: f32, y: f32) {
        if self.active_drag_kind().is_none() && !self.scroll.drag_edge.active() {
            return;
        }
        let edges = self.drag_edges_at(x, y);
        let now = self.now_clock();
        let effects = self.scroll.drag_edge.step(Event::Moved { now, edges });
        self.carry_drag_edge_scroll(effects);
    }

    /// Takes the drag edge auto-scroll step due by this frame.
    pub(in crate::runtime) fn fire_drag_edge_scroll(&mut self) {
        if !self.scroll.drag_edge.active() {
            return;
        }
        if self.active_drag_kind().is_none() {
            self.stop_drag_edge_scroll();
            return;
        }
        let Some(attempt) = self.scroll.drag_edge.attempt() else {
            return;
        };
        let Some((x, y)) = self.pointer.pos.filter(|_| !self.pointer.left()) else {
            self.stop_drag_edge_scroll();
            return;
        };
        let edges = self.drag_edges_at(x, y);
        let effects = self.scroll.drag_edge.step(Event::Due { attempt, now: self.clock, edges });
        self.carry_drag_edge_scroll(effects);
    }

    /// After this frame's layout and hit-rect build: refreshes drop-target hover (or held
    /// `on_drag` coordinates) if drag edge auto-scroll stepped this frame, or resumes from `AtEnd`
    /// if a resting viewport's scroll extent grew. Returns `true` when an action was queued so
    /// the next frame runs to deliver it.
    pub(in crate::runtime) fn laid_drag_edge_scroll(&mut self) -> bool {
        if !self.scroll.drag_edge.active() {
            return false;
        }
        if self.active_drag_kind().is_none() {
            self.stop_drag_edge_scroll();
            return false;
        }
        if matches!(self.scroll.drag_edge.state, State::Laying { .. }) {
            let effects = self.scroll.drag_edge.step(Event::Laid);
            let queued = self.carry_drag_edge_scroll(effects);
            return queued | self.drag_edge_scroll_extent();
        }
        self.drag_edge_scroll_extent()
    }

    fn drag_edge_scroll_extent(&mut self) -> bool {
        let State::AtEnd { x, y } = self.scroll.drag_edge.state else {
            return false;
        };
        let x_changed = x.is_some_and(|(id, max)| {
            self.scroll.scrolls.get(&id).is_none_or(|st| st.x.max != max)
        });
        let y_changed = y.is_some_and(|(id, max)| {
            self.scroll.scrolls.get(&id).is_none_or(|st| st.max != max)
        });
        if !x_changed && !y_changed {
            return false;
        }
        let edges = self
            .pointer
            .pos
            .filter(|_| !self.pointer.left())
            .map_or_default(|(px, py)| self.drag_edges_at(px, py));
        let effects = self.scroll.drag_edge.step(Event::Extent { now: self.clock, edges });
        self.carry_drag_edge_scroll(effects)
    }

    fn carry_drag_edge_scroll(&mut self, effects: Effects<Effect>) -> bool {
        let mut queued = false;
        for effect in effects {
            match effect {
                Effect::Scroll { id, horizontal, by } => {
                    self.drag_edge_scroll_by(id, horizontal, by);
                }
                Effect::RefreshHover => {
                    queued |= self.refresh_drag_hover_after_scroll();
                }
                Effect::WakeAt(due) => self.wake_at(due),
            }
        }
        queued
    }

    fn drag_edge_scroll_by(&mut self, id: NodeId, horizontal: bool, by: f64) {
        let stick = !horizontal
            && self
                .tree
                .node_index
                .get(&id)
                .and_then(|&i| self.tree.nodes[i].scroll)
                .is_some_and(|s| s.stick_bottom);
        let Some(st) = self.scroll.scrolls.get_mut(&id) else {
            return;
        };
        let moved = if horizontal {
            let before = st.x.offset;
            st.x.offset = (st.x.offset + by).clamp(0.0, st.x.max);
            st.x.motion = XMotion::Rest;
            st.moved();
            st.x.offset != before
        } else {
            st.fold_slack();
            let before = st.offset;
            st.offset = (st.offset + by).clamp(0.0, st.max);
            st.moved();
            st.land(stick && by >= 0.0);
            st.offset != before
        };
        if moved {
            st.note_source(crate::ScrollSource::Direct);
        }
    }

    /// Re-evaluates drop-target hit-testing (or held `on_drag` local coordinates) at the
    /// stationary pointer after auto-scrolling shifted the content underneath.
    fn refresh_drag_hover_after_scroll(&mut self) -> bool {
        let Some((x, y)) = self
            .pointer
            .pos
            .filter(|&(x, y)| !self.pointer.left() && self.in_viewport(x, y))
        else {
            return false;
        };
        if let Some(active) = crate::app_drag::peek_global() {
            self.queue_app_drag_hover_move(active.id, active.payload, (x, y));
            return true;
        }
        let Some(held) = self.pointer.press_held() else {
            return false;
        };
        if held.drag_handler.is_none() {
            return false;
        }
        let (path, d, at, button) = (held.path.clone(), held.drag, held.at, held.button);
        let Some(i) = self.live_index(&path) else {
            return false;
        };
        if !self.drags_with(i, button) {
            return false;
        }
        let (dx, dy) = (x - at.0, y - at.1);
        let [lx, ly] = self.to_local(i, x, y);
        let drag = Drag {
            phase: Phase::Move,
            x: lx,
            y: ly,
            dx,
            dy,
            window: [x, y],
            screen: self.screen_at(x, y),
            ..d
        };
        self.frame.queue.push(Action::Drag(path, drag, button));
        true
    }

    /// Finds the horizontal and vertical scroll viewports under `(x, y)` whose edge zones contain
    /// the pointer during the currently active drag.
    fn drag_edges_at(&self, x: f32, y: f32) -> Edges {
        let Some(kind) = self.active_drag_kind() else {
            return Edges::default();
        };
        if !self.in_viewport(x, y) || self.pointer.left() {
            return Edges::default();
        }
        let Some(start) = self.chain_start(x, y) else {
            return Edges::default();
        };
        Edges {
            x: self.drag_axis_edge_in_chain(start, true, x, kind),
            y: self.drag_axis_edge_in_chain(start, false, y, kind),
        }
    }

    /// Walks ancestors from `start` (respecting one `El::wheel_scrolls` hand-off) for the first
    /// eligible scroll viewport on `horizontal` whose edge zone contains `at` and still has room
    /// to scroll; falls back to the innermost edge-matched viewport at its scroll limit.
    fn drag_axis_edge_in_chain(
        &self,
        start: usize,
        horizontal: bool,
        at: f32,
        kind: DragKind,
    ) -> Option<AxisEdge> {
        let mut cur = Some(start);
        let mut handed = false;
        let mut at_end_fallback: Option<AxisEdge> = None;
        while let Some(i) = cur {
            if self.is_scroll_viewport(i, horizontal)
                && let Some(edge) = self.drag_edge_of(i, horizontal, at, kind)
            {
                if edge.moves() {
                    return Some(edge);
                }
                at_end_fallback.get_or_insert(edge);
            }
            let hand = (!handed)
                .then(|| self.tree.nodes[i].wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            cur = hand.or_else(|| self.tree.nodes[i].parent);
        }
        at_end_fallback
    }

    fn drag_edge_of(
        &self,
        i: usize,
        horizontal: bool,
        at: f32,
        kind: DragKind,
    ) -> Option<AxisEdge> {
        let config = match self.tree.nodes[i].scroll_edges.drag_auto_scroll {
            Some(cfg) => cfg,
            None => match kind {
                DragKind::Payload => DragAutoScroll::default(),
                DragKind::PointerDrag => return None,
            },
        };
        if !config.is_enabled() {
            return None;
        }
        if kind == DragKind::PointerDrag && !config.allows_pointer_drag() {
            return None;
        }
        let id = self.tree.nodes[i].id;
        let st = self.scroll.scrolls.get(&id)?;
        let clip = self
            .screen_clip_of_parent(self.tree.nodes[i].parent)
            .map(|v| v / self.env.scale);
        let [left, top, right, bottom] = intersect(
            intersect(self.drawn_edges(i), clip),
            [0.0, 0.0, self.viewport.0, self.viewport.1],
        );
        let (lo, hi) = if horizontal { (left, right) } else { (top, bottom) };
        let toward = config.speed(at, lo, hi);
        if toward == 0.0 {
            return None;
        }
        // Positive `toward` is toward bottom / right. For LTR horizontal scroll, moving past the
        // right edge shifts content left (increasing `offset`); for RTL, `AxisScroll::toward`
        // reverses the sign so moving past the left edge increases `offset`.
        let (speed, offset, max) = if horizontal {
            (st.x.toward(-f64::from(toward)) as f32, st.x.offset, st.x.max)
        } else {
            (toward, st.offset, st.max)
        };
        let room = if speed > 0.0 {
            (max - offset).max(0.0)
        } else {
            offset.max(0.0)
        };
        Some(AxisEdge { id, speed, room, offset, max })
    }
}

#[cfg(test)]
#[path = "drag_edge_tests.rs"]
mod tests;