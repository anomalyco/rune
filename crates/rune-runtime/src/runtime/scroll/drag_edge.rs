//! Frame-paced edge auto-scroll of the scroll viewport(s) under the pointer during an active
//! in-app or external drag.
//!
//! While an in-app payload drag (`El::on_drag_payload` / `El::drag_payload`), an external OS drag
//! (files, text, handles, or MIME offers), or a held `El::on_drag` press over a viewport opted in
//! with `DragAutoScroll::on_pointer_drag(true)`
//! holds the pointer inside a scroll viewport's edge zone, the shared edge pump
//! ([`crate::runtime::edge_pump`]) steps the viewport by elapsed frame time (`dt`, capped at
//! 50 ms), clamping to its scroll bounds on both vertical and horizontal axes (respecting RTL
//! flow and nested viewports).
//!
//! After each scroll step lays out and rebuilds hit geometry (`Event::Laid`), drop-target
//! hit-testing is refreshed at the stationary pointer (`Effect::RefreshHover`) so rows scrolling
//! underneath receive `PayloadHoverPhase::Leave` / `Enter` / `Over` (or updated local `Drag`
//! coordinates for opted-in `on_drag` presses). Moving back out of the edge zone, reaching the
//! scroll limits, leaving the window, or ending/cancelling the drag stops all wakes cleanly.

use crate::el::DragAutoScroll;
use crate::machine::{Attempt, Effects, Seq};
use crate::runtime::edge_pump;

use super::*;

/// Which kind of drag is currently driving edge auto-scroll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DragKind {
    /// Active process-global in-app payload drag (`El::on_drag_payload` / `El::drag_payload`).
    Payload,
    /// Active external OS drag (files, text, handles, or MIME offers) hovering this window.
    External,
    /// Held `El::on_drag` press (only scrolls viewports opted in via `on_pointer_drag(true)`).
    PointerDrag,
}

/// Measured edge-zone state for one scroll axis of a viewport under the pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct AxisEdge {
    #[doc(hidden)] pub id: NodeId,
    /// Signed offset velocity in points per second (positive increases `offset`; already mapped
    /// through `AxisScroll::toward` for RTL horizontal viewports).
    #[doc(hidden)] pub speed: f32,
    /// Remaining scroll room in the direction of `speed`, in points.
    #[doc(hidden)] pub room: f64,
    /// Current scroll offset, in points.
    #[doc(hidden)] pub offset: f64,
    /// Maximum scroll offset, in points.
    #[doc(hidden)] pub max: f64,
}

impl AxisEdge {
    #[inline]
    fn moves(self) -> bool {
        self.speed != 0.0 && self.room > 0.0
    }
}

/// Measured horizontal and vertical edge-zone targets under the pointer.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub struct Edges {
    #[doc(hidden)] pub x: Option<AxisEdge>,
    #[doc(hidden)] pub y: Option<AxisEdge>,
}

/// A drag's two edge axes, as [`edge_pump`](crate::runtime::edge_pump) reads them.
#[doc(hidden)] pub struct DragEdges;

impl edge_pump::EdgeDrive<Edges> for DragEdges {
    type Key = NodeId;

    const KIND: edge_pump::Kind = edge_pump::Kind::Drag;

    fn axis(target: Edges, axis: usize) -> Option<edge_pump::Target<NodeId>> {
        let edge = if axis == 0 { target.x } else { target.y }?;
        Some(edge_pump::Target { key: edge.id, speed: edge.speed, room: edge.room, offset: edge.offset, max: edge.max })
    }
}

/// Owned by [`ScrollTables`]: drives frame-paced drag edge auto-scroll for one window.
#[derive(Debug, Default)]
#[doc(hidden)] pub struct DragEdgeScroll {
    #[doc(hidden)] pub seq: Seq,
    #[doc(hidden)] pub state: State,
}

/// Per-axis `(viewport_id, previous_offset, direction_sign)` used to detect an axis whose last
/// step was undone or locked in place.
type AxisFrom = Option<(NodeId, f64, i8)>;
/// Per-axis `(viewport_id, max_extent)` remembered while resting at a scroll limit.
type AxisEnd = Option<(NodeId, f64)>;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[doc(hidden)] pub enum State {
    #[default]
    Idle,
    /// Stepping one or more scroll viewports while a drag holds the pointer in an edge zone.
    Running {
        attempt: Attempt,
        keys: (Option<NodeId>, Option<NodeId>),
        last: f64,
        due: f64,
        last_from: (AxisFrom, AxisFrom),
    },
    /// This frame stepped one or more viewports; once `build()` finishes layout and hit-rect
    /// rebuild, `Event::Laid` refreshes drop-target hover at the stationary pointer.
    Laying {
        next: Option<Attempt>,
        keys: (Option<NodeId>, Option<NodeId>),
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

impl edge_pump::EdgeState<NodeId, 2> for State {
    fn idle() -> Self {
        Self::Idle
    }

    fn running(state: edge_pump::Running<NodeId, 2>) -> Self {
        Self::Running {
            attempt: state.attempt,
            keys: (state.keys[0], state.keys[1]),
            last: state.last,
            due: state.due,
            last_from: axes(state.from),
        }
    }

    fn laying(state: edge_pump::Laying<NodeId, 2>) -> Self {
        Self::Laying {
            next: state.next,
            keys: (state.keys[0], state.keys[1]),
            last: state.last,
            last_from: axes(state.from),
            at_end: ends(state.rest),
        }
    }

    fn at_end(rest: [Option<edge_pump::Rest<NodeId>>; 2]) -> Self {
        let (x, y) = ends(rest);
        Self::AtEnd { x, y }
    }

    fn parts(&self) -> edge_pump::Parts<NodeId, 2> {
        match *self {
            Self::Idle => edge_pump::Parts::Idle,
            Self::Running { attempt, keys, last, due, last_from } => edge_pump::Parts::Running(edge_pump::Running {
                attempt,
                keys: [keys.0, keys.1],
                last,
                due,
                from: steps(last_from),
            }),
            Self::Laying { next, keys, last, last_from, at_end } => edge_pump::Parts::Laying(edge_pump::Laying {
                next,
                keys: [keys.0, keys.1],
                last,
                from: steps(last_from),
                rest: rests(at_end),
            }),
            Self::AtEnd { x, y } => edge_pump::Parts::AtEnd(rests((x, y))),
        }
    }
}

/// The pump's two axes as a drag's `last_from` pair.
fn axes(from: [Option<edge_pump::StepFrom<NodeId>>; 2]) -> (AxisFrom, AxisFrom) {
    (from[0].map(|f| (f.key, f.offset, f.dir)), from[1].map(|f| (f.key, f.offset, f.dir)))
}

/// A drag's `last_from` pair back as the pump's two axes.
fn steps(from: (AxisFrom, AxisFrom)) -> [Option<edge_pump::StepFrom<NodeId>>; 2] {
    [
        from.0.map(|(key, offset, dir)| edge_pump::StepFrom { key, offset, dir }),
        from.1.map(|(key, offset, dir)| edge_pump::StepFrom { key, offset, dir }),
    ]
}

/// The pump's two resting ends as a drag's `at_end` pair.
fn ends(rest: [Option<edge_pump::Rest<NodeId>>; 2]) -> (AxisEnd, AxisEnd) {
    (rest[0].map(|r| (r.key, r.max)), rest[1].map(|r| (r.key, r.max)))
}

/// A drag's `at_end` pair back as the pump's two resting ends.
fn rests(ends: (AxisEnd, AxisEnd)) -> [Option<edge_pump::Rest<NodeId>>; 2] {
    [
        ends.0.map(|(key, max)| edge_pump::Rest { key, max }),
        ends.1.map(|(key, max)| edge_pump::Rest { key, max }),
    ]
}

#[doc(hidden)] pub enum Event {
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
#[doc(hidden)] pub enum Effect {
    /// Scroll viewport `id` on `horizontal` (`true` = X, `false` = Y) by `by` offset points.
    Scroll { id: NodeId, horizontal: bool, by: f64 },
    /// Refresh drop-target hit-testing (or held `on_drag` coordinates) against rebuilt hit rects.
    RefreshHover,
    /// Wake at clock time `due` for the next scroll step.
    WakeAt(f64),
}

/// Steps the shared pump and reads its effects as a drag's: one scroll per axis, a hover refresh
/// after the frame that stepped, and a wake for the next step.
#[doc(hidden)] pub fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    let event = match event {
        Event::Moved { now, edges } => edge_pump::Event::Moved { now, target: edges },
        Event::Due { attempt, now, edges } => edge_pump::Event::Due { attempt, now, target: edges },
        Event::Laid => edge_pump::Event::Laid,
        Event::Extent { now, edges } => edge_pump::Event::Extent { now, target: edges },
        Event::Stop => edge_pump::Event::Stop,
    };
    let mut effects = Effects::none();
    for effect in edge_pump::step::<Edges, DragEdges, State, 2>(seq, state, event) {
        effects.push(match effect {
            edge_pump::Effect::Scroll { axis, key: id, by } => Effect::Scroll { id, horizontal: axis == 0, by },
            edge_pump::Effect::Follow => Effect::RefreshHover,
            edge_pump::Effect::WakeAt(due) => Effect::WakeAt(due),
        });
    }
    effects
}

impl DragEdgeScroll {
    #[doc(hidden)] pub fn step(&mut self, event: Event) -> Effects<Effect> {
        step(&mut self.seq, &mut self.state, event)
    }

    #[doc(hidden)] pub fn attempt(&self) -> Option<Attempt> {
        match self.state {
            State::Running { attempt, .. } => Some(attempt),
            State::Laying { next, .. } => next,
            State::Idle | State::AtEnd { .. } => None,
        }
    }

    /// Actively stepping or awaiting post-step layout (not idle or resting at an end).
    #[inline]
    #[doc(hidden)] pub fn running(&self) -> bool {
        matches!(self.state, State::Running { .. } | State::Laying { .. })
    }

    /// Any non-idle state (including resting `AtEnd` while held at a scroll limit).
    #[inline]
    #[doc(hidden)] pub fn active(&self) -> bool {
        !matches!(self.state, State::Idle)
    }

    /// Whether drag edge auto-scroll is actively holding viewport `id` on axis `h` (`true` = X).
    #[inline]
    #[doc(hidden)] pub fn holds(&self, id: NodeId, h: bool) -> bool {
        match self.state {
            State::Idle => false,
            State::Running { keys, .. } | State::Laying { keys, .. } => {
                (if h { keys.0 } else { keys.1 }) == Some(id)
            }
            State::AtEnd { x, y } => (if h { x } else { y }).is_some_and(|(k, _)| k == id),
        }
    }
}

impl RuntimeCore {
    /// Stops any active drag edge auto-scroll immediately.
    #[inline]
    #[doc(hidden)] pub fn stop_drag_edge_scroll(&mut self) {
        if self.scroll.drag_edge.active() {
            let _ = self.scroll.drag_edge.step(Event::Stop);
        }
    }

    /// Whether drag edge auto-scroll is currently non-idle (running, laying, or resting at end).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    #[doc(hidden)] pub fn drag_edge_scroll_active(&self) -> bool {
        self.scroll.drag_edge.active()
    }

    /// Whether a drag (in-app payload drag, external OS drag, or held `on_drag` press) is
    /// currently active in this window.
    fn active_drag_kind(&self) -> Option<DragKind> {
        if crate::app_drag::is_globally_active() {
            return (!self.pointer.left() && self.pointer.pos.is_some()).then_some(DragKind::Payload);
        }
        if self.pointer.file_drag_pos().is_some() {
            return Some(DragKind::External);
        }
        let pointer_drag = self.pointer.press_held().is_some_and(|h| h.drag_handler.is_some())
            && !self.edit.selectable.phase.dragging()
            && !self.edit.input_click.captured();
        pointer_drag.then_some(DragKind::PointerDrag)
    }

    /// Current window-space point of the drag driving edge auto-scroll. External OS drags track
    /// their own position independently of `pointer.pos` / `pointer.left()`.
    fn active_drag_pos(&self) -> Option<(f32, f32)> {
        match self.active_drag_kind()? {
            DragKind::External => self.pointer.file_drag_pos(),
            DragKind::Payload | DragKind::PointerDrag => {
                self.pointer.pos.filter(|_| !self.pointer.left())
            }
        }
    }

    /// Pointer moved to `(x, y)` (or a drag started at `(x, y)`): arm, continue, or stop drag edge
    /// auto-scroll for the scroll viewport(s) under the pointer.
    #[doc(hidden)] pub fn drag_edge_scroll_moved(&mut self, x: f32, y: f32) {
        if self.active_drag_kind().is_none() && !self.scroll.drag_edge.active() {
            return;
        }
        let edges = self.drag_edges_at(x, y);
        let now = self.now_clock();
        let effects = self.scroll.drag_edge.step(Event::Moved { now, edges });
        self.carry_drag_edge_scroll(effects);
    }

    /// Takes the drag edge auto-scroll step due by this frame.
    #[doc(hidden)] pub fn fire_drag_edge_scroll(&mut self) {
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
        let Some((x, y)) = self.active_drag_pos() else {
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
    #[inline]
    #[doc(hidden)] pub fn laid_drag_edge_scroll(&mut self) -> bool {
        if !self.scroll.drag_edge.active() {
            return false;
        }
        self.laid_drag_edge_scroll_cold()
    }

    #[cold]
    #[inline(never)]
    fn laid_drag_edge_scroll_cold(&mut self) -> bool {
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
            .active_drag_pos()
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

    #[doc(hidden)] pub fn drag_edge_scroll_by(&mut self, id: NodeId, horizontal: bool, by: f64) {
        if !by.is_finite() || by == 0.0 {
            return;
        }
        let stick = !horizontal
            && self
                .tree
                .slot_of_id(id)
                .and_then(|i| self.tree.node(i).scroll)
                .is_some_and(|s| s.stick_bottom);
        let moved = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else {
                return;
            };
            let moved = if horizontal {
                let max = super::snap::clamp_max(st.x.max);
                let before_raw = st.x.offset;
                let before = super::snap::clean_intended(before_raw, max);
                let next = before + by;
                st.x.offset = if next.is_finite() { next.clamp(0.0, max) } else { before };
                st.x.motion = XMotion::Rest;
                st.moved();
                st.x.offset != before_raw
            } else {
                let max = super::snap::clamp_max(st.max);
                st.max = max;
                let before_raw = st.offset;
                if !st.offset.is_finite() { st.offset = 0.0; }
                if !st.slack.height().is_finite() { st.slack = super::bottom::Slack::landed(st.slack.window); }
                st.fold_slack();
                let before = super::snap::clean_intended(st.offset, max);
                let next = before + by;
                st.offset = if next.is_finite() { next.clamp(0.0, max) } else { before };
                st.moved();
                st.land(stick && by >= 0.0);
                st.offset != before_raw
            };
            if moved {
                st.note_source(crate::ScrollSource::Direct);
            }
            moved
        };
        if moved {
            if !horizontal { self.cancel_glide_reveal_for(id); }
            self.note_continuous_scroll_snap(id, horizontal);
        }
    }

    /// Re-evaluates in-app payload drop-target hover at the stationary pointer after a scroll
    /// (wheel, trackpad, momentum, or programmatic) shifted the content underneath.
    #[doc(hidden)]
    pub fn refresh_app_drag_hover_after_scroll(&mut self) -> bool {
        let Some((x, y)) = self.pointer.pos.filter(|&(x, y)| {
            !self.pointer.left()
                && !self.pointer.app_drag.preview.pointer_left()
                && self.in_viewport(x, y)
        }) else {
            return false;
        };
        let Some(active) = crate::app_drag::peek_global() else {
            return false;
        };
        self.queue_app_drag_hover_move(active.id, active.payload, (x, y));
        true
    }

    /// Re-evaluates drop-target hit-testing (or held `on_drag` local coordinates) at the
    /// stationary pointer after auto-scrolling shifted the content underneath.
    fn refresh_drag_hover_after_scroll(&mut self) -> bool {
        if !crate::app_drag::is_globally_active() && self.pointer.file_drag_pos().is_some() {
            return self.refresh_file_drag_hover_after_scroll();
        }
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
        let (path, d, at, button, activation, velocity, time) = (held.path.as_str(), held.drag, held.at, held.button, held.activation, self.sample_drag_velocity(&held.vel), self.sample_drag_time(&held.vel));
        let (dx, dy) = (x - at.0, y - at.1);
        let (node_path, [lx, ly]) = if let Some(i) = self.live_index(path) {
            if !self.drags_with(i, button) {
                return false;
            }
            (self.tree.node(i).path.clone(), self.to_local(i, x, y))
        } else if self.virtual_drag_alive(path) {
            (types::NodePath::from(path), [d.start_x + dx, d.start_y + dy])
        } else {
            return false;
        };
        let drag = Drag {
            phase: Phase::Move,
            x: lx,
            y: ly,
            dx,
            dy,
            window: [x, y],
            screen: self.screen_at(x, y),
            velocity,
            time,
            frame_id: self.frame.active_frame_id(),
            ..d
        };
        self.frame.queue.push_press(Action::Drag(node_path, drag, button), activation);
        true
    }

    /// Finds the horizontal and vertical scroll viewports under `(x, y)` whose edge zones contain
    /// the pointer during the currently active drag.
    fn drag_edges_at(&self, x: f32, y: f32) -> Edges {
        let Some(kind) = self.active_drag_kind() else {
            return Edges::default();
        };
        if !self.in_viewport(x, y) || (kind != DragKind::External && self.pointer.left()) {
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
                .then(|| self.tree.node(i).wheel_scrolls.as_deref())
                .flatten()
                .and_then(|key| self.wheel_scroll_viewport(i, key))
                .filter(|&j| j != i);
            handed |= hand.is_some();
            cur = hand.or_else(|| self.tree.node(i).parent());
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
        let config = match self.tree.node(i).scroll_edges.drag_auto_scroll {
            Some(cfg) => cfg,
            None => match kind {
                DragKind::Payload | DragKind::External => DragAutoScroll::default(),
                DragKind::PointerDrag => return None,
            },
        };
        if !config.is_enabled() {
            return None;
        }
        if kind == DragKind::PointerDrag && !config.allows_pointer_drag() {
            return None;
        }
        let id = self.tree.node(i).id;
        let st = self.scroll.scrolls.get(&id)?;
        let clip = self.presented_clip_for(
            i,
            self.screen_clip_of_parent(self.tree.node(i).parent())
                .map(|v| v / self.env.scale),
            false,
        );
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
