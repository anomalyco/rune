//! A rising launch bends the existing spring; it never starts a second clock.
use super::*;

#[derive(Clone, Copy)]
struct Sample {
    time: f64,
    progress: f32,
    offset: [f32; 2],
    scroll_y: f64,
    y: f32,
    drag: f32,
    cleared: bool,
}

/// A correction to the straight path in the destination's coordinate space.
/// The last two distinct paint times give a re-aim its actual departure velocity.
pub(in crate::runtime::motion) struct Rise {
    top: f32,
    across: f32,
    clearance: f32,
    viewport: Option<NodeId>,
    delay: f32,
    room: f32,
    preceding: Option<NodeId>,
    // A re-aim takes the bend into the scene. The destination is still
    // airborne and needs its virtual row and viewport clip until landing.
    resume: Option<(f32, f32)>,
    previous: Option<Sample>,
    last: Option<Sample>,
}

// A cap keeps the final subpixel spring step small even on very long returns.
const MAX_DELAY: f32 = 96.0;

impl Rise {
    pub(in crate::runtime::motion) fn new(
        top: f32, across: f32, below: f32, clearance: f32, nodes: &[Node], i: usize,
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
        if viewport.is_some_and(|v| below + clearance > nodes[v].local.h) {
            delay = delay.max(3.0);
        }
        if across < -1.0 && let Some(key) = nodes[i].key.as_deref()
            && let Some(viewport) = viewport
            && let Some(j) = (viewport + 1..i).rev().find(|&j| {
                nodes[j].key.as_deref() == Some(key) && vertical_viewport(nodes, j) == Some(viewport)
            })
        {
            preceding = Some(nodes[j].id);
            room = ((nodes[j].target[0] - nodes[i].target[2]) / -across + 1.0).clamp(0.25, 1.0);
        }
        let viewport = viewport.map(|v| nodes[v].id);
        Some(Self { top, across, clearance, viewport, delay, room, preceding, resume: None, previous: None, last: None })
    }

    fn sample(&self, time: f64, scroll: &crate::runtime::scroll::requests::ScrollTables, u: f32, scale: f32, straight: f32, destination: f32, bottom: f32, after: Option<f32>) -> Sample {
        // Repaints of a tick read the same starting point. If the hand takes
        // over, ride its displacement immediately, under the viewport clip.
        let prior = self.last.filter(|s| s.time < time).or(self.previous);
        // A virtual remount or a growing row can move the destination even
        // between commits. Only the user's scroll can drag the launch down.
        let state = self.viewport.and_then(|id| scroll.scrolls.get(&id));
        let scroll_y = state.map_or(0.0, |st| st.offset);
        let drag = prior.filter(|s| s.cleared).map_or(0.0, |s| {
            let movement = (s.scroll_y - scroll_y) as f32 * scale;
            let hand = state.is_some_and(|st| st.user_hand_moving() || st.mode.wheel().is_some());
            (s.drag + if hand { movement } else { movement.min(0.0) }).max(0.0)
        });
        // Lift toward the destination independently of the clip edge.
        let guard = self.top - self.clearance * scale;
        // A new aim starts a straight path at u = 0. Continue the remaining
        // section of the bend so a resize can't send it across an earlier row.
        let from = self.resume.map_or(0.0, |(_, progress)| progress);
        let progress = from + (1.0 - from) * u;
        let cross = progress.powf(self.delay);
        let t = ((cross - 0.82) / 0.18).clamp(0.0, 1.0);
        let release = t * t * (3.0 - 2.0 * t);
        let lift = 1.0 - (1.0 - u).powf(2.5);
        let (dx, y) = if let Some((start, _)) = self.resume {
            // The new spring already carries the bend and velocity. Keep the
            // lift as a ceiling while it still aims below the viewport.
            let ceiling = start + (guard - start).min(0.0) * lift;
            // The viewport can outrun the restarted spring on a long return.
            // Do not let that difference pull the row above both endpoints.
            let target = destination - drag;
            let low = start.min(guard).min(target);
            let high = ceiling + (target - ceiling).max(0.0) * release;
            let first = from.powf(self.delay).powf(2.5);
            let along = if first < 0.999 {
                (cross.powf(2.5) - first) / (1.0 - first)
            } else { u };
            (self.across * (u - along), straight.clamp(low + drag, high + drag))
        } else {
            let target = destination - drag;
            let goal = target.min(guard) + (target - guard).max(0.0) * release;
            (self.across * (u - cross.powf(2.5)), self.top + (goal - self.top) * lift + drag)
        };
        // The hand can drag an earlier flight back down over our takeoff.
        // Its spacing constraint must not keep the editor clip open.
        let cleared = prior.is_some_and(|s| s.cleared) || y <= bottom;
        let y = after.map_or(y, |edge| y.max(edge));
        let offset = [dx, (y - straight) / scale];
        Sample { time, progress, scroll_y, offset, y, drag, cleared }
    }

    pub(super) fn retarget(&mut self, across: f32) {
        self.across = across;
        self.resume = self.last.map(|s| (s.y - s.drag, s.progress));
        // The scene has folded the previous correction into the new path.
        if let Some(last) = &mut self.last { last.offset = [0.0; 2]; }
        self.previous = None;
    }

    pub(super) fn lead(&self) -> ([f32; 2], [f32; 2]) {
        let Some(last) = self.last else { return ([0.0; 2], [0.0; 2]) };
        let velocity = self.previous.filter(|s| last.time > s.time).map_or([0.0; 2], |s| {
            [0, 1].map(|i| (last.offset[i] - s.offset[i]) / (last.time - s.time) as f32)
        });
        (last.offset, velocity)
    }
}

impl Launches {
    // While a new row grows, its local clip can be much shorter than the
    // viewport. The airborne copy passes over the rows, so the scrollport
    // itself is the edge it leaves through when the hand takes over.
    pub(in crate::runtime) fn rise_bottom(
        &self, id: NodeId, parent: Option<usize>, nodes: &[Node], paint: &crate::runtime::paint_state::PaintState,
    ) -> Option<f32> {
        let viewport = self.flight(id)?.rise.as_ref()?.viewport?;
        let index = std::iter::successors(parent, |&p| nodes[p].parent()).find(|&i| nodes[i].id == viewport)?;
        let h = paint.inh_scratch.get(index)?;
        let (clip, painted) = paint.inh_clips_of(h);
        Some(clip[3].min(painted[3]))
    }

    /// Probes, occlusion and the source placeholder use the same edge as paint.
    pub(in crate::runtime) fn rise_cleared(&self, id: NodeId) -> bool {
        self.flight(id).and_then(|l| l.rise.as_ref()?.last).is_some_and(|s| s.cleared)
    }

    pub(in crate::runtime) fn rise_offset(
        &mut self, scene: &Scene, id: NodeId, scroll: &crate::runtime::scroll::requests::ScrollTables,
        scale: f32, straight: f32, destination: f32, bottom: f32, live: bool,
    ) -> ([f32; 2], bool) {
        // Two launches can still be on the same vertical leg. Until their
        // paths part, the following row must stay below the first.
        let after = self.flight(id).and_then(|l| {
            let prior = self.flight(l.rise.as_ref()?.preceding?)?;
            if prior.source != l.source { return None; }
            let y = prior.rise.as_ref()?.last?.y;
            Some(y + (scene.presented(prior.id)?.rect.h + 2.0) * scale)
        });
        let Some(rise) = self.flight_mut(id).and_then(|l| l.rise.as_mut()) else { return ([0.0; 2], false) };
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
        // Keep the stored offset exact: a re-aim starts on the original
        // path, before the scene snaps it for display.
        // On a delayed crossing the horizontal leg can be stationary for
        // several frames. Bend the unrounded path and snap only the result;
        // otherwise two grid roundings can move the launch a step backwards.
        if rise.delay > 1.0 && let (Some(exact), Some(p)) = (scene.exact_rect(id), scene.presented(id)) {
            sample.offset[0] += exact.x - p.rect.x;
        }
        (sample.offset, sample.cleared)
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

    pub(in crate::runtime) fn has_expired_pin(&self, path: &str, list: &crate::el::virtual_list::VirtualList) -> bool {
        list.pinned_headers.iter().rev().take_while(|&i| i >= list.range.end)
            .any(|i| !self.destinations(path, list).any(|row| row == i))
    }

    /// A scoped destination can be in a row beyond the current window. Build
    /// just that row at its actual offset, as for an out-of-flow header but
    /// without making it sticky. As the window catches up it takes over the
    /// same keyed row. Never fill the gap between here and the destination.
    pub(in crate::runtime) fn mount_destinations(&self, path: &str, list: &mut crate::el::virtual_list::VirtualList) {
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
