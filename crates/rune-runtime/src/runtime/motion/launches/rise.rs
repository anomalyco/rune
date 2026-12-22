//! A rising launch bends the existing spring; it never starts a second clock.
use super::*;

#[derive(Clone, Copy)]
struct Sample {
    time: f64,
    offset: [f32; 2],
    scroll_y: f64,
    y: f32,
    drag: Option<f32>,
    spill: f32,
    progress: f32,
}

/// A correction to the straight path in the destination's coordinate space.
/// The last two distinct paint times give a re-aim its actual departure velocity.
#[doc(hidden)] pub struct Rise {
    top: f32,
    across: f32,
    end_x: f32,
    clearance: f32,
    viewport: Option<NodeId>,
    delay: f32,
    room: f32,
    preceding: Option<NodeId>,
    // Progress already traversed when a resize restarts the scene path.
    resumed_at: f32,
    previous: Option<Sample>,
    last: Option<Sample>,
}

// A cap keeps the final subpixel spring step small even on very long returns.
const MAX_DELAY: f32 = 96.0;

impl Rise {
    #[doc(hidden)] pub fn new(
        top: f32, across: f32, below: f32, clearance: f32, nodes: &[Node], geom: types::NodeGeom<'_>, i: usize,
    ) -> Option<Self> {
        if !(clearance > 0.0 && clearance.is_finite()) { return None; }
        // Leave the vertical leg alone. Give a long return more time to bring
        // the destination up before crossing. Do the same when the previous
        // item of the same kind reaches far into the path from the right.
        let far = (below / clearance - 3.75).max(0.0);
        let mut delay = (1.0 + far.powf(2.0 / 3.0)).min(MAX_DELAY);
        let mut room = 1.0;
        let mut preceding = None;
        use crate::runtime::scroll::sticky::vertical_viewport;
        let viewport = vertical_viewport(nodes, i);
        // When returning a whole viewport, keep the opening leg upright
        // until it clears anything floating over the bottom edge.
        if viewport.is_some_and(|v| below + clearance > geom.h(&nodes[v])) {
            delay = delay.max(3.0);
        }
        if across < -1.0 && let Some(key) = nodes[i].key.as_deref()
            && let Some(viewport) = viewport
            && let Some(j) = (viewport + 1..i).rev().find(|&j| {
                nodes[j].key.as_deref() == Some(key) && vertical_viewport(nodes, j) == Some(viewport)
            })
        {
            preceding = Some(nodes[j].id);
            room = ((geom.target(nodes, j)[0] - geom.target(nodes, i)[2]) / -across + 1.0).clamp(0.25, 1.0);
        }
        let viewport = viewport.map(|v| nodes[v].id);
        Some(Self { top, across, end_x: geom.target(nodes, i)[0], clearance, viewport, delay, room, preceding, resumed_at: 0.0, previous: None, last: None })
    }

    fn sample(&self, time: f64, scroll: &crate::runtime::scroll::requests::ScrollTables, u: f32, scale: f32, straight: f32, destination: f32, bottom: f32, after: Option<f32>) -> Sample {
        // Repaints of a tick read the same starting point. If the hand takes
        // over, ride its displacement immediately, under the viewport clip.
        let prior = self.last.filter(|s| s.time < time).or(self.previous);
        // A virtual remount or a growing row can move the destination even
        // between commits. Only the user's scroll can drag the launch down.
        let state = self.viewport.and_then(|id| scroll.scrolls.get(&id));
        let scroll_y = state.map_or(0.0, |st| st.offset);
        let movement = prior.map_or(0.0, |s| (s.scroll_y - scroll_y) as f32 * scale);
        let hand = state.is_some_and(|st| st.user_hand_moving() || st.mode.wheel().is_some());
        // Keep ownership even if the user scrolls back to the takeoff offset.
        // A zero net drag mustn't restart the original lift.
        let drag = prior.filter(|s| s.spill == 0.0 && (s.drag.is_some() || hand && movement > 0.0))
            .map(|s| (s.drag.unwrap_or(0.0) + if hand { movement } else { movement.min(0.0) }).max(0.0));
        // Lift the leading edge by the requested clearance. A tall row's
        // trailing edge is clipped below, not hoisted over the previous row.
        let guard = self.top - self.clearance * scale;
        // A new aim starts a straight path at u = 0. Continue the remaining
        // section of the bend so a resize can't send it across an earlier row.
        let (progress, cross, dx) = self.crossing(u);
        let t = ((cross - 0.82) / 0.18).clamp(0.0, 1.0);
        let release = t * t * (3.0 - 2.0 * t);
        // A wider destination restarts the straight scene path. Continue
        // the same vertical arc, including across skipped presentation ticks.
        let lift = 1.0 - (1.0 - progress).powf(2.5);
        let target = destination - drag.unwrap_or(0.0);
        let goal = target.min(guard) + (target - guard).max(0.0) * release;
        let y = self.top + (goal - self.top) * lift + drag.unwrap_or(0.0);
        // After the hand pulls the row down, the unfinished lift can bring
        // it back through the clip before it lands. Follow the scroll, then
        // spend the remaining spring travel closing the gap to the row.
        let y = prior.filter(|s| s.drag.is_some()).map_or(y, |s| {
            let from = s.y + movement;
            if destination <= from { return y.max(destination); }
            let step = if s.progress < 1.0 {
                ((progress - s.progress) / (1.0 - s.progress)).clamp(0.0, 1.0)
            } else { 1.0 };
            let toward = (destination - from).min(self.clearance * scale);
            y.max(from + toward * step)
        });
        // Close the clip with the free lift, even if an earlier flight
        // holds this one down. Finish before the lift settles so a tall
        // bubble can follow the wheel under the viewport edge.
        let edge = self.top + (bottom - self.top) * (lift * 1.125).min(1.0);
        let spill = (y.min(edge) - bottom).max(0.0).min(prior.map_or(f32::INFINITY, |s| s.spill));
        let y = after.map_or(y, |edge| y.max(edge));
        let offset = [dx, (y - straight) / scale];
        Sample { time, scroll_y, offset, y, drag, spill, progress }
    }

    // Evaluate the curve at the spring's own time. A commit can run after
    // catch-up but before the next paint, so the last drawn sample can be old.
    fn crossing(&self, u: f32) -> (f32, f32, f32) {
        if self.resumed_at == 0.0 {
            let cross = u.powf(self.delay);
            return (u, cross, self.across * (u - cross.powf(2.5)));
        }
        // At a late resize both endpoints can be close to 1. Rebase
        // before rounding or the final subpixel step can go backwards.
        let (from, u, delay) = (f64::from(self.resumed_at), f64::from(u), f64::from(self.delay));
        let progress = from + (1.0 - from) * u;
        let cross = progress.powf(delay);
        let first = from.powf(delay * 2.5);
        let along = if first < 1.0 {
            (cross.powf(2.5) - first) / (1.0 - first)
        } else { u };
        (progress as f32, cross as f32, self.across * (u - along) as f32)
    }

    #[doc(hidden)] pub fn retarget(&mut self, scene: &Scene, id: NodeId, target_x: f32, dx: &mut f32, vx: &mut f32) {
        let Some(last) = self.last else { return };
        let u = scene.store().sample(id, prop::TRAVEL).map_or(1.0, |p| p.x).clamp(0.0, 1.0);
        let rate = scene.store().sample_velocity(id, prop::TRAVEL).map_or(0.0, |v| v.x);
        let (progress, _, arc) = self.crossing(u);
        *dx += arc - last.offset[0];
        // Restart the spring at the rate of the remaining progress. Carrying
        // pixel speed instead would apply the slope of the bend twice.
        let delta = target_x - self.end_x - *dx;
        *vx = if u < 1.0 { delta * rate / (1.0 - u) } else { 0.0 };
        self.across = self.across * (1.0 - u) - delta;
        self.end_x = target_x;
        self.resumed_at = progress;
        // Rebase both offsets, keeping the scroll history. A resize can
        // repaint the same tick; it still needs the preceding hand sample.
        for s in [&mut self.last, &mut self.previous].into_iter().flatten() {
            s.offset = [0.0; 2];
        }
    }

    #[doc(hidden)] pub fn lead(&self) -> ([f32; 2], [f32; 2]) {
        let Some(last) = self.last else { return ([0.0; 2], [0.0; 2]) };
        let velocity = self.previous.filter(|s| last.time > s.time).map_or([0.0; 2], |s| {
            [0, 1].map(|i| (last.offset[i] - s.offset[i]) / (last.time - s.time) as f32)
        });
        (last.offset, velocity)
    }
}

fn rise_bottom_at(index: usize, paint: &crate::runtime::paint_state::PaintState, scale: f32) -> Option<f32> {
    let h = paint.inh_scratch.get(index)?;
    let (clip, painted) = paint.inh_clips_of(h);
    let clip = crate::runtime::elements::spatial_clip_px_from(paint, index, clip);
    let painted = crate::runtime::elements::spatial_clip_px_from(paint, index, painted);
    // A retained scrollport opens its inherited clip for capture. Its
    // own drawn rectangle still gives the visible edge in screen points.
    let [_, y, _, h] = crate::runtime::elements::spatial_offset_xywh_from(paint, scale, index, *paint.drawn.get(index)?);
    Some(clip[3].min(painted[3]).min((y + h) * scale))
}

impl Launches {
    // While a new row grows, its local clip can be much shorter than the
    // viewport. The airborne copy passes over the rows, so the scrollport
    // itself is the edge it leaves through when the hand takes over.
    #[doc(hidden)] pub fn rise_bottom(
        &self, id: NodeId, parent: Option<usize>, nodes: &[Node], paint: &crate::runtime::paint_state::PaintState, scale: f32,
    ) -> Option<f32> {
        let viewport = self.flight(id)?.rise.as_ref()?.viewport?;
        let index = std::iter::successors(parent, |&p| nodes[p].parent()).find(|&i| nodes[i].id == viewport)?;
        rise_bottom_at(index, paint, scale)
    }

    pub(in crate::runtime::motion) fn rise_bottom_tree(
        &self, id: NodeId, parent: Option<usize>, tree: &types::TreeState, paint: &crate::runtime::paint_state::PaintState, scale: f32,
    ) -> Option<f32> {
        let viewport = self.flight(id)?.rise.as_ref()?.viewport?;
        let index = std::iter::successors(parent, |&p| tree.parent_of(p)).find(|&i| tree.node(i).id == viewport)?;
        rise_bottom_at(index, paint, scale)
    }

    /// Probes, occlusion and the source placeholder use the same edge as paint.
    #[doc(hidden)] pub fn rise_spill(&self, id: NodeId) -> Option<f32> {
        self.flight(id).and_then(|l| l.rise.as_ref()?.last).map(|s| s.spill)
    }

    #[doc(hidden)] pub fn rise_offset(
        &mut self, scene: &Scene, id: NodeId, scroll: &crate::runtime::scroll::requests::ScrollTables,
        scale: f32, straight: f32, destination: f32, bottom: f32, live: bool,
    ) -> ([f32; 2], Option<f32>) {
        // Two launches can still be on the same vertical leg. Until their
        // paths part, the following row must stay below the first.
        let after = self.flight(id).and_then(|l| {
            let prior = self.flight(l.rise.as_ref()?.preceding?)?;
            if prior.source != l.source { return None; }
            let y = prior.rise.as_ref()?.last?.y;
            Some(y + (scene.presented(prior.id)?.rect.h + 2.0) * scale)
        });
        let Some(rise) = self.flight_mut(id).and_then(|l| l.rise.as_mut()) else { return ([0.0; 2], None) };
        let u = scene.get(id, prop::TRAVEL).map_or(1.0, |v| v.x).clamp(0.0, 1.0);
        // On the first paint the viewport knows its new range. Estimate when
        // the destination will pass the lift height: the return loses its
        // remaining distance about twice as fast as the flight. Solve
        // through^(delay * 2.5) = room, then keep that bend for the flight.
        if rise.last.is_none() && rise.room < 1.0
            && let Some(st) = rise.viewport.and_then(|v| scroll.scrolls.get(&v))
        {
            let remaining = (st.max - st.offset) as f32 * scale;
            let space = (rise.top - rise.clearance * scale) - (destination - remaining);
            if remaining > space && space > 0.0 {
                let through = 1.0 - (space / remaining).sqrt();
                rise.delay = rise.delay.max((rise.room.ln() / (2.5 * through.ln())).min(MAX_DELAY));
            }
        }
        let mut sample = rise.sample(scene.now(), scroll, u, scale, straight, destination, bottom, after);
        if live {
            if rise.last.is_some_and(|s| s.time != sample.time) { rise.previous = rise.last; }
            rise.last = Some(sample);
        }
        // On a delayed crossing the horizontal leg can be stationary for
        // several frames. Bend the unrounded path and snap only the result;
        // otherwise two grid roundings can move the launch a step backwards.
        if rise.delay > 1.0 && let (Some(exact), Some(p)) = (scene.exact_rect(id), scene.presented(id)) {
            sample.offset[0] += exact.x - p.rect.x;
        }
        (sample.offset, Some(sample.spill))
    }

    fn destinations<'a>(&'a self, path: &'a str, list: &'a crate::el::virtual_list::VirtualList) -> impl Iterator<Item = usize> + 'a {
        use crate::runtime::scroll::reveal::resolve_virtual_row_in;
        self.launches.iter().filter_map(move |launch| {
            let target = match &launch.phase {
                LaunchPhase::Waiting(w) if w.clearance > 0.0 && w.clearance.is_finite() => &*w.target,
                LaunchPhase::Airborne(Airborne::Launched(l)) if l.rise.is_some() => &*l.target,
                _ => return None,
            };
            resolve_virtual_row_in(&[(path, list)], None, target).map(|(_, i)| i)
        })
    }

    #[doc(hidden)] pub fn has_expired_pin(&self, path: &str, list: &crate::el::virtual_list::VirtualList) -> bool {
        list.pinned_headers.iter().rev().take_while(|&i| i >= list.range.end)
            .any(|i| !self.destinations(path, list).any(|row| row == i))
    }

    /// A scoped destination can be in a row beyond the current window. Build
    /// just that row at its actual offset, as for an out-of-flow header but
    /// without making it sticky. As the window catches up it takes over the
    /// same keyed row. Never fill the gap between here and the destination.
    #[doc(hidden)] pub fn mount_destinations(&self, path: &str, list: &mut crate::el::virtual_list::VirtualList) {
        if self.launches.is_empty() || !list.indexed || list.horizontal || list.is_grid() { return; }
        let mut pins = list.pinned_headers.clone();
        for i in self.destinations(path, list) {
            if i >= list.range.end && !pins.contains(i) {
                pins.insert_row(i);
            }
        }
        list.pinned_headers = pins;
    }
}
