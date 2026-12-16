//! A held press extending a selection keeps scrolling its list while the pointer stays at or past
//! the list's top or bottom edge, as an AppKit text view autoscrolls on its periodic events: each
//! step moves the list by an amount that grows with how far past the edge the pointer is. A step
//! is a timer: [`step`] keeps its `Attempt` and asks for the next frame, which feeds it back as
//! `Due`. The frame that takes a step scrolls, lays the list out, and only then extends the
//! selection to the point under the pointer (`Laid`), painting it again if that changed it, so
//! the selection always matches what that frame shows and nothing waits on a later step. A
//! pointer back inside,
//! the end of the list, a step that moved nothing (a list pinned to its bottom pulling it back),
//! and the drag ending stop it. Stopped at an edge it can't scroll past, a press still held there
//! waits without a wake for the list's extent to change (rows arriving at its end): the frame that
//! lays that out looks at the edge again, and goes on if there's room. Each step lets go of a
//! list stuck to its bottom before `step_scroll` can pull it back, so it leaves the bottom however small its steps are; once it
//! stops within half a point of the bottom, the list sticks there again. A viewport that scrolls
//! sideways (an unwrapped code block's `scroll_x`) steps the same way while the pointer is at or
//! past its left or right edge; a pointer past both a vertical and a horizontal edge steps the
//! vertical one while it still has room, and otherwise the horizontal one.
use crate::machine::{Attempt, Effects, Seq};
use crate::runtime::edge_pump;

use super::*;

/// Points a second per point the pointer is past the edge. AppKit's `autoscroll:` moves a clip
/// view by the pointer's distance outside it on each periodic event, which a text view's drag asks
/// for every tenth of a second.
const RATE: f32 = 10.0;
/// The least distance past the edge a step counts, so a pointer held at the edge (a window flush
/// with the screen's edge stops it there) still scrolls, at 80 points a second.
const MIN_PAST: f32 = 8.0;
/// The fastest it scrolls, in points a second.
const MAX_SPEED: f32 = 4000.0;
/// How far inside the edge still counts as at it, in points.
const AT: f32 = 1.0;
/// Vertical edge band (in points) for a dragged touch selection handle, so holding a handle at
/// the top or bottom of a viewport (or flush with the screen edge) scrolls it smoothly.
const HANDLE_EDGE_MARGIN: f32 = 24.0;
/// A viewport and the axis a step scrolls it on: a code block's `scroll_x` steps sideways inside a
/// list that steps down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::runtime) struct View {
    pub(in crate::runtime) id: NodeId,
    pub(in crate::runtime) horizontal: bool,
}

impl View {
    #[cfg(test)]
    pub(in crate::runtime) const fn y(id: NodeId) -> Self { Self { id, horizontal: false } }
}

/// The edge scroll: stepping one viewport or not, and the attempts its steps carry.
#[derive(Debug, Default)]
pub(in crate::runtime) struct EdgeScroll {
    seq: Seq,
    state: State,
}

/// The selection's one edge axis, as [`edge_pump`](crate::runtime::edge_pump) reads it.
pub(in crate::runtime) struct SelectionEdge;

impl edge_pump::EdgeDrive<Option<Edge>> for SelectionEdge {
    type Key = View;

    const KIND: edge_pump::Kind = edge_pump::Kind::Selection;

    fn axis(target: Option<Edge>, axis: usize) -> Option<edge_pump::Target<View>> {
        (axis == 0)
            .then_some(target)
            .flatten()
            .map(|e| edge_pump::Target { key: e.scroll, speed: e.speed, room: e.room, offset: e.offset, max: e.max })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(in crate::runtime) enum State {
    #[default]
    Idle,
    /// Scrolling viewport `scroll`: it last stepped at `last` (clock seconds), from offset `from`
    /// when that step moved it, and steps again at `due` as attempt `attempt`.
    Running { attempt: Attempt, scroll: View, last: f64, from: Option<f64>, due: f64 },
    /// This frame stepped `scroll` at `last`, whose extent was `max`; once it's laid out the
    /// selection follows, and the next step is attempt `next`, or none when this one reached the
    /// end.
    Laying { next: Option<Attempt>, scroll: View, last: f64, from: Option<f64>, max: f64 },
    /// Held at an edge of `scroll` with nothing left to scroll that way, or whose last step
    /// moved nothing, when its extent was `max`: it asks for no frame, and a layout that changes
    /// that extent looks at the edge again.
    AtEnd { scroll: View, max: f64 },
}

impl edge_pump::EdgeState<View, 1> for State {
    fn idle() -> Self {
        Self::Idle
    }

    fn running(state: edge_pump::Running<View, 1>) -> Self {
        let [scroll] = state.keys;
        Self::Running {
            attempt: state.attempt,
            scroll: scroll.expect("the selection pump always names its viewport"),
            last: state.last,
            from: state.from[0].map(|f| f.offset),
            due: state.due,
        }
    }

    fn laying(state: edge_pump::Laying<View, 1>) -> Self {
        let [scroll] = state.keys;
        Self::Laying {
            next: state.next,
            scroll: scroll.expect("the selection pump always names its viewport"),
            last: state.last,
            from: state.from[0].map(|f| f.offset),
            max: state.rest[0].map_or(0.0, |r| r.max),
        }
    }

    fn at_end(rest: [Option<edge_pump::Rest<View>>; 1]) -> Self {
        let [rest] = rest;
        let rest = rest.expect("the selection pump always rests on its viewport");
        Self::AtEnd { scroll: rest.key, max: rest.max }
    }

    fn parts(&self) -> edge_pump::Parts<View, 1> {
        match *self {
            Self::Idle => edge_pump::Parts::Idle,
            Self::Running { attempt, scroll, last, from, due } => edge_pump::Parts::Running(edge_pump::Running {
                attempt,
                keys: [Some(scroll)],
                last,
                due,
                from: [from.map(|offset| edge_pump::StepFrom { key: scroll, offset, dir: 0 })],
            }),
            Self::Laying { next, scroll, last, from, max } => edge_pump::Parts::Laying(edge_pump::Laying {
                next,
                keys: [Some(scroll)],
                last,
                from: [from.map(|offset| edge_pump::StepFrom { key: scroll, offset, dir: 0 })],
                rest: [Some(edge_pump::Rest { key: scroll, max })],
            }),
            Self::AtEnd { scroll, max } => edge_pump::Parts::AtEnd([Some(edge_pump::Rest { key: scroll, max })]),
        }
    }
}

/// The held pointer at or past an edge of the viewport the selection is in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) struct Edge {
    pub(in crate::runtime) scroll: View,
    /// Points a second, positive raising the offset (down, or deeper into a horizontal
    /// viewport's content).
    pub(in crate::runtime) speed: f32,
    /// How much further it can scroll that way, in points.
    pub(in crate::runtime) room: f64,
    /// Where it has scrolled to, in points.
    pub(in crate::runtime) offset: f64,
    /// How far it scrolls at most, in points: its content's extent past the viewport.
    pub(in crate::runtime) max: f64,
}

impl Edge {
    fn moves(&self) -> bool { self.speed != 0.0 && self.room > 0.0 }
}

pub(in crate::runtime) enum Event {
    /// The held pointer moved, to `edge` or away from every edge.
    Moved { now: f64, edge: Option<Edge> },
    /// A frame at `now` for the step asked for as `attempt`, with the pointer at `edge`.
    Due { attempt: Attempt, now: f64, edge: Option<Edge> },
    /// The frame that stepped has laid the list out.
    Laid,
    /// A layout changed the extent of the viewport it rests at the end of; the pointer is at
    /// `edge`. Grown, it goes on if there's room, and otherwise extends the selection over what
    /// came in; shrunk, it stops waiting.
    Extent { now: f64, edge: Option<Edge> },
    /// The drag ended.
    Stop,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(in crate::runtime) enum Effect {
    /// Scroll `scroll` by `by` points.
    Scroll { scroll: View, by: f64 },
    /// Extend the selection to the pointer.
    Extend,
    /// Wake at this clock time, when the next step is due.
    WakeAt(f64),
}

/// Steps the shared pump and reads its effects as a selection's: the one viewport's scroll, the
/// selection that follows the layout it makes, and a wake for the next step.
pub(in crate::runtime) fn step(seq: &mut Seq, state: &mut State, event: Event) -> Effects<Effect> {
    let event = match event {
        Event::Moved { now, edge } => edge_pump::Event::Moved { now, target: edge },
        Event::Due { attempt, now, edge } => edge_pump::Event::Due { attempt, now, target: edge },
        Event::Laid => edge_pump::Event::Laid,
        Event::Extent { now, edge } => edge_pump::Event::Extent { now, target: edge },
        Event::Stop => edge_pump::Event::Stop,
    };
    let mut effects = Effects::none();
    for effect in edge_pump::step::<Option<Edge>, SelectionEdge, State, 1>(seq, state, event) {
        effects.push(match effect {
            edge_pump::Effect::Scroll { key: scroll, by, .. } => Effect::Scroll { scroll, by },
            edge_pump::Effect::Follow => Effect::Extend,
            edge_pump::Effect::WakeAt(due) => Effect::WakeAt(due),
        });
    }
    effects
}

impl EdgeScroll {
    fn step(&mut self, event: Event) -> Effects<Effect> { step(&mut self.seq, &mut self.state, event) }

    /// The attempt the next step carries, while one is asked for.
    fn attempt(&self) -> Option<Attempt> {
        match self.state {
            State::Running { attempt, .. } => Some(attempt),
            State::Laying { next, .. } => next,
            State::Idle | State::AtEnd { .. } => None,
        }
    }

    /// Whether no viewport is being edge-scrolled or held at an edge.
    #[inline]
    pub(in crate::runtime) fn is_idle(&self) -> bool { matches!(self.state, State::Idle) }

    /// Stepping, or about to: not idle, nor resting at an end.
    pub(in crate::runtime) fn running(&self) -> bool { matches!(self.state, State::Running { .. } | State::Laying { .. }) }

    /// Whether selection edge auto-scroll is actively holding viewport `id` on axis `h` (`true` = X).
    #[inline]
    pub(in crate::runtime) fn holds(&self, id: NodeId, h: bool) -> bool {
        match self.state {
            State::Idle => false,
            State::Running { scroll, .. }
            | State::Laying { scroll, .. }
            | State::AtEnd { scroll, .. } => scroll.id == id && scroll.horizontal == h,
        }
    }
}

/// Points a second for a pointer `past` points beyond the edge.
fn speed(past: f32) -> f32 { (RATE * past.max(MIN_PAST)).min(MAX_SPEED) }

/// What [`RuntimeCore::laid_edge_scroll`] changed after a layout: whether selectable text needs
/// this frame painted again, and whether a text field queued a drag step for the next frame.
#[derive(Clone, Copy, Default)]
pub(in crate::runtime) struct EdgeLaid {
    pub(in crate::runtime) repaint: bool,
    pub(in crate::runtime) queued: bool,
}

impl EdgeLaid {
    fn or(self, other: Self) -> Self {
        Self { repaint: self.repaint || other.repaint, queued: self.queued || other.queued }
    }
}

impl caret::TextInputState {
    /// The drag ended.
    #[inline]
    pub(in crate::runtime) fn stop_edge_scroll(&mut self) {
        if !self.selectable.edge.is_idle() {
            let _ = self.selectable.edge.step(Event::Stop);
        }
    }

    /// Clears input-click state and stops any edge scroll a field drag was driving.
    #[inline]
    pub(in crate::runtime) fn clear_input_click(&mut self) {
        if self.input_click.dragging_path().is_some() { self.stop_edge_scroll(); }
        self.input_click.clear();
        self.text_drag.cancel();
    }

    /// Stops following a dragged text field and stops any edge scroll it was driving.
    #[inline]
    pub(in crate::runtime) fn drop_input_drag(&mut self) {
        if self.input_click.dragging_path().is_some() { self.stop_edge_scroll(); }
        self.input_click.drop_drag();
        self.text_drag.cancel();
    }

    /// Updates input-click and handle-drag state for a focus change and stops any edge scroll if
    /// the dragged field lost focus.
    #[inline]
    pub(in crate::runtime) fn on_input_focus_change(&mut self, focused: Option<&str>) {
        let was = self.input_click.dragging_path().is_some();
        self.input_click.on_focus_change(focused);
        self.text_drag.on_focus_change(focused);
        let dropped_handle = self.handle_drag.field_path().is_some_and(|p| Some(p) != focused);
        if dropped_handle {
            self.handle_drag = super::touch_ui::HandleDrag::Idle;
        }
        if (was && self.input_click.dragging_path().is_none()) || dropped_handle {
            self.stop_edge_scroll();
        }
    }
}

impl RuntimeCore {
    /// Whether a held press or a native touch selection handle is actively extending a selection,
    /// in `El::selectable` text or a `text_input`.
    fn dragging_selection(&self) -> bool {
        self.edit.selectable.phase.dragging()
            || self.edit.input_click.dragging_path().is_some()
            || self.edit.handle_drag.is_active()
    }

    /// Position in view points currently driving edge scroll (a dragged touch handle, else a held
    /// pointer or an active selection drag).
    fn edge_scroll_pos(&self) -> Option<(f32, f32)> {
        self.edit.handle_drag.pos().or_else(|| {
            (self.pointer.pressing() || self.edit.selectable.phase.dragging())
                .then_some(self.pointer.pos)
                .flatten()
        })
    }

    /// The node holding the active selection drag: a selectable text or a multiline `text_input`.
    fn drag_holder(&self) -> Option<usize> {
        if self.edit.handle_drag.is_selectable() || self.edit.selectable.phase.dragging() {
            return self.selection_holder();
        }
        let path = self.edit.handle_drag.field_path().or_else(|| self.edit.input_click.dragging_path())?;
        self.live(path).filter(|&i| self.tree.nodes[i].input.as_ref().is_some_and(|inp| !inp.single_line))
    }

    /// The held pointer moved to (`x`, `y`): step while it's at or past an edge the selection's
    /// viewport can still scroll past, and stop when it isn't.
    pub(in crate::runtime) fn edge_scroll_moved_impl(&mut self, x: f32, y: f32) {
        if !self.dragging_selection() && self.edit.selectable.edge.state == State::Idle { return; }
        let edge = self.edge_at(x, y);
        let now = self.now_clock();
        let effects = self.edit.selectable.edge.step(Event::Moved { now, edge });
        self.carry_edge_scroll(effects);
    }

    /// Takes the step due by this frame.
    pub(in crate::runtime) fn fire_edge_scroll_impl(&mut self) {
        let Some(attempt) = self.edit.selectable.edge.attempt() else { return };
        let edge = self.edge_scroll_pos().and_then(|(x, y)| self.edge_at(x, y));
        let effects = self.edit.selectable.edge.step(Event::Due { attempt, now: self.clock, edge });
        self.carry_edge_scroll(effects);
    }

    /// The frame that took a step has laid it out: the selection follows the pointer over that
    /// layout, and what changed is heard. Resting at the end of a list instead, it hears whether
    /// this layout changed the list's extent.
    pub(in crate::runtime) fn laid_edge_scroll(&mut self, app: &dyn ViewDriver) -> EdgeLaid {
        if !matches!(self.edit.selectable.edge.state, State::Laying { .. }) { return self.edge_scroll_extent(app); }
        let laid = self.edge_step_heard(app, Event::Laid);
        // A step that reached the end, when this layout changed the extent it saw.
        self.edge_scroll_extent(app).or(laid)
    }

    /// A press resting at the end of a list hears that this frame's layout changed the list's
    /// extent (rows arrived at its end, or left): it goes on scrolling if it now can, or the
    /// selection follows the pointer over what came in.
    fn edge_scroll_extent(&mut self, app: &dyn ViewDriver) -> EdgeLaid {
        let State::AtEnd { scroll, max } = self.edit.selectable.edge.state else { return EdgeLaid::default() };
        if self.scroll.scrolls.get(&scroll.id).is_some_and(|st| if scroll.horizontal { st.x.max } else { st.max } == max) {
            return EdgeLaid::default();
        }
        let edge = self.edge_scroll_pos().and_then(|(x, y)| self.edge_at(x, y));
        self.edge_step_heard(app, Event::Extent { now: self.clock, edge })
    }

    /// Steps the edge scroll after a layout and carries out what it asks for; what that changed
    /// in the selection is heard.
    fn edge_step_heard(&mut self, app: &dyn ViewDriver, event: Event) -> EdgeLaid {
        let ends = |rt: &Self| rt.edit.selectable.phase.selection().map(|s| (s.anchor, s.focus, s.far.as_ref().map(|f| f.path.clone())));
        let before = ends(self);
        let effects = self.edit.selectable.edge.step(event);
        let queued = self.carry_edge_scroll(effects);
        let repaint = ends(self) != before;
        if repaint {
            let heard = self.selection_changes(app);
            self.frame.queue.extend(heard);
        }
        EdgeLaid { repaint, queued }
    }

    /// Carries out `effects`. True when extending a text field's selection queued an input drag
    /// for the next frame.
    fn carry_edge_scroll(&mut self, effects: Effects<Effect>) -> bool {
        let mut queued = false;
        for effect in effects {
            match effect {
                Effect::Scroll { scroll, by } => self.edge_scroll_by(scroll, by),
                Effect::Extend => if let Some((x, y)) = self.edge_scroll_pos() {
                    if self.edit.handle_drag.is_selectable() {
                        self.drag_selectable_handle_view(x, y);
                    } else if self.edit.handle_drag.field_path().is_some() {
                        self.frame.queue.push(Action::HandleDrag(x, y));
                        queued = true;
                    } else if self.edit.selectable.phase.dragging() {
                        self.selection_drag(x, y);
                    } else if self.edit.input_click.dragging_path().is_some() {
                        let before = self.frame.queue.len();
                        self.input_drag(x, y, true);
                        queued |= self.frame.queue.len() > before;
                    }
                },
                Effect::WakeAt(due) => self.wake_at(due),
            }
        }
        queued
    }

    /// Scrolls `view` by `by` points, as the wheel does, except that a list stuck to its bottom
    /// lets go of it even when the step leaves it within the half point the wheel pins in.
    fn edge_scroll_by(&mut self, view: View, by: f64) {
        let id = view.id;
        let delta = {
            let Some(st) = self.scroll.scrolls.get_mut(&id) else { return };
            let delta = if view.horizontal {
                let before = st.x.offset;
                st.x.offset = (st.x.offset + by).clamp(0.0, st.x.max);
                st.x.motion = XMotion::Rest;
                st.moved();
                st.x.offset - before
            } else {
                let before = st.offset;
                st.offset = (st.offset + by).clamp(0.0, st.max);
                st.moved();
                st.land(false);
                st.offset - before
            };
            if delta != 0.0 {
                st.note_source(crate::ScrollSource::Direct);
            }
            delta
        };
        if delta != 0.0 {
            if !view.horizontal { self.cancel_glide_reveal_for(id); }
            self.note_continuous_scroll_snap(id, view.horizontal);
            self.scroll_cancels_press(id);
            if self.edit.handle_drag.is_host() {
                self.edit.selectable.edge_scroll_rev = self.edit.selectable.edge_scroll_rev.wrapping_add(1);
                if view.horizontal {
                    self.edit.selectable.host_scroll_delta[0] += delta as f32;
                } else {
                    self.edit.selectable.host_scroll_delta[1] += delta as f32;
                }
            }
        }
    }

    /// Where (`x`, `y`) is against the edges of the viewports around the selection a held press
    /// is extending: the innermost vertical one's top or bottom first when it still has room to
    /// scroll that way, then the innermost horizontal one's left or right (as drawn, inside its
    /// clips and the window), how fast that scrolls, and how far it still can.
    fn edge_at(&self, x: f32, y: f32) -> Option<Edge> {
        if !self.edit.handle_drag.is_active()
            && (!self.dragging_selection() || !(self.pointer.pressing() || self.edit.selectable.phase.dragging()))
        {
            return None;
        }
        let host_group = self.edit.handle_drag.host_group_path();
        let holder = if host_group.is_some() { None } else { Some(self.drag_holder()?) };
        let innermost = |horizontal: bool| {
            if let Some(gp) = host_group {
                return self.host_edge_scroll_viewport(gp, horizontal);
            }
            std::iter::successors(holder, |&p| self.tree.nodes[p].parent())
                .find(|&p| self.tree.nodes[p].scroll.is_some() && self.tree.nodes[p].scroll_axes.has(horizontal))
        };
        let v = innermost(false).and_then(|i| self.edge_of(i, false, y));
        if v.is_some_and(|e| e.moves()) { return v; }
        let h = innermost(true).and_then(|i| self.edge_of(i, true, x));
        if h.is_some_and(|e| e.moves()) { return h; }
        v.or(h)
    }

    /// Where `at` (a height, or across when `horizontal`) is against viewport `i`'s two edges on
    /// that axis, or `None` inside them.
    fn edge_of(&self, i: usize, horizontal: bool, at: f32) -> Option<Edge> {
        let id = self.tree.nodes[i].id;
        let st = self.scroll.scrolls.get(&id)?;
        let clip = self.screen_clip_of_parent(self.tree.nodes[i].parent()).map(|v| v / self.env.scale);
        let vis_h = if !horizontal && self.edit.handle_drag.is_active() {
            let kb = self.host.keyboard_inset();
            if kb > 0.0 { (self.viewport.1 - kb / self.host.zoom.k.max(1e-3)).max(0.0) } else { self.viewport.1 }
        } else {
            self.viewport.1
        };
        let [left, top, right, bottom] = intersect(intersect(self.drawn_edges(i), clip), [0.0, 0.0, self.viewport.0, vis_h]);
        let (lo, hi) = if horizontal { (left, right) } else { (top, bottom) };
        let margin = if !horizontal && self.edit.handle_drag.is_active() {
            HANDLE_EDGE_MARGIN.min((hi - lo) * 0.2).max(AT)
        } else {
            AT
        };
        if hi - lo <= 2.0 * margin { return None; }
        // Positive past the bottom or right edge.
        let toward = if at >= hi - margin {
            speed(at - (hi - margin))
        } else if at <= lo + margin {
            -speed(lo + margin - at)
        } else {
            return None;
        };
        // Past the right edge the content moves left: the offset grows, unless it flows right to left.
        let (speed, offset, max) = if horizontal {
            (st.x.toward(-f64::from(toward)) as f32, st.x.offset, st.x.max)
        } else {
            (toward, st.offset, st.max)
        };
        let room = if speed > 0.0 { max - offset } else { offset };
        Some(Edge { scroll: View { id, horizontal }, speed, room, offset, max })
    }
}

#[cfg(test)]
#[path = "edge_scroll_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "edge_scroll_x_tests.rs"]
mod x_tests;
