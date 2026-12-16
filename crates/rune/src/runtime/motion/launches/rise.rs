//! A rising launch bends the existing spring; it never starts a second clock.
use super::*;

#[derive(Clone, Copy)]
struct Sample {
    time: f64,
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
    // A re-aim takes the bend into the scene. The destination is still
    // airborne and needs its virtual row and viewport clip until landing.
    resume: Option<f32>,
    previous: Option<Sample>,
    last: Option<Sample>,
}

impl Rise {
    pub(in crate::runtime::motion) fn new(
        top: f32, across: f32, below: f32, clearance: f32, nodes: &[Node], i: usize,
    ) -> Option<Self> {
        if !(clearance > 0.0 && clearance.is_finite()) { return None; }
        // Leave the vertical leg alone. Give a long return more time to bring
        // the destination up before crossing. Do the same when the previous
        // item of the same kind reaches far into the path from the right.
        let mut delay = (below / (4.0 * clearance)).clamp(1.0, 6.0);
        use crate::runtime::scroll::sticky::vertical_viewport;
        let viewport = vertical_viewport(nodes, i);
        if across < -1.0 && let Some(key) = nodes[i].key.as_deref()
            && let Some(viewport) = viewport
            && let Some(j) = (viewport + 1..i).rev().find(|&j| {
                nodes[j].key.as_deref() == Some(key) && vertical_viewport(nodes, j) == Some(viewport)
            })
        {
            let room = (nodes[j].target[0] - nodes[i].target[2]) / -across + 1.0;
            let crossing = 0.45 / room.max(0.12);
            delay = delay.max((crossing * crossing).clamp(1.0, 6.0));
        }
        let viewport = viewport.map(|v| nodes[v].id);
        Some(Self { top, across, clearance, viewport, delay, resume: None, previous: None, last: None })
    }

    fn sample(&self, time: f64, scroll: &crate::runtime::scroll::requests::ScrollTables, u: f32, scale: f32, straight: f32, destination: f32, bottom: f32) -> Sample {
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
        let guard = (self.top - self.clearance * scale).min(bottom);
        let cross = u.powf(self.delay);
        let t = ((cross - 0.82) / 0.18).clamp(0.0, 1.0);
        let release = t * t * (3.0 - 2.0 * t);
        let lift = 1.0 - (1.0 - u).powf(2.5);
        let (dx, y) = if let Some(start) = self.resume {
            // The new spring already carries the bend and velocity. Keep the
            // lift as a ceiling while it still aims below the viewport.
            let ceiling = start + (guard - start).min(0.0) * lift;
            // The viewport can outrun the restarted spring on a long return.
            // Do not let that difference pull the row above both endpoints.
            let target = destination - drag;
            let low = start.min(guard).min(target);
            let high = ceiling + (target - ceiling).max(0.0) * release;
            (0.0, straight.clamp(low + drag, high + drag))
        } else {
            let target = destination - drag;
            let goal = target.min(guard) + (target - guard).max(0.0) * release;
            (self.across * (u - cross.powf(2.5)), self.top + (goal - self.top) * lift + drag)
        };
        let offset = [dx, (y - straight) / scale];
        let cleared = prior.is_some_and(|s| s.cleared) || y <= bottom;
        Sample { time, scroll_y, offset, y, drag, cleared }
    }

    pub(super) fn retarget(&mut self) {
        self.resume = self.last.map(|s| s.y - s.drag);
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
    /// Probes, occlusion and the source placeholder use the same edge as paint.
    pub(in crate::runtime) fn rise_cleared(&self, id: NodeId) -> bool {
        self.flight(id).and_then(|l| l.rise.as_ref()?.last).is_some_and(|s| s.cleared)
    }

    pub(in crate::runtime) fn rise_offset(
        &mut self, scene: &Scene, id: NodeId, scroll: &crate::runtime::scroll::requests::ScrollTables,
        scale: f32, straight: f32, destination: f32, bottom: f32, live: bool,
    ) -> ([f32; 2], bool) {
        let Some(rise) = self.flight_mut(id).and_then(|l| l.rise.as_mut()) else { return ([0.0; 2], false) };
        let u = scene.get(id, prop::TRAVEL).map_or(1.0, |v| v.x).clamp(0.0, 1.0);
        let sample = rise.sample(scene.now(), scroll, u, scale, straight, destination, bottom);
        if live {
            if rise.last.is_some_and(|s| s.time != sample.time) { rise.previous = rise.last; }
            rise.last = Some(sample);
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
