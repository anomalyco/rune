//! Loops keep the app's time. Animation time drops most of what a covered, hidden, idle or
//! suspended window spends, so motion never teleports. A periodic loop is a rhythm, though,
//! often one an app keys to its own clock with `LoopSpec::delay`, and two loops started at
//! different times fell out of step by whatever animation time dropped between their starts:
//! a shimmer's window and the bright copy that slides back inside it stopped cancelling, and
//! the copy sat off its label. Every periodic loop gets the time animation time dropped
//! before any commit can start another, and a frame's commits start loops at the frame's
//! presented time, so loops whose delays come from the app clock stay in step however late
//! each mounts.
use super::*;

/// Below this, a difference between the clocks is a frame's timing jitter, not dropped time.
const JITTER: f64 = 1.0 / 30.0;

#[derive(Default)]
pub(in crate::runtime) struct LoopClock {
    /// App clock and presented animation time when the loops last caught up.
    last: Option<(f64, f64)>,
    /// App time (times the time scale) animation time hasn't seen yet.
    owed: f64,
    /// The step this frame still takes after its commits; loops they start begin after it.
    lead: f64,
}

impl tracks::MotionState {
    /// Before a frame's commits, which then step `dt` more.
    #[inline]
    pub(in crate::runtime) fn keep_loops_on_clock(&mut self, scene: &Scene, t: f64, clock: f64, time_scale: f32, dt: f64) {
        self.loop_clock.lead = dt * f64::from(time_scale);
        self.catch_loops_up(scene, t, clock, time_scale);
    }

    /// Gives running loops the app time animation time dropped since they last caught up.
    /// Commits call it too, so a loop a hidden wake starts isn't given time from before it.
    pub(in crate::runtime) fn catch_loops_up(&mut self, scene: &Scene, t: f64, clock: f64, time_scale: f32) {
        let k = f64::from(time_scale);
        let end = t + self.loop_clock.lead;
        let c = &mut self.loop_clock;
        if let Some((last_clock, last_t)) = c.last {
            c.owed = (c.owed + (clock - last_clock) * k - (end - last_t)).max(-JITTER);
        }
        c.last = Some((clock, end));
        if c.owed <= JITTER { return; }
        let owed = std::mem::take(&mut c.owed);
        for (id, track) in &mut self.loops {
            track.advance(owed * f64::from(scene.store().node_time_scale(*id)));
        }
    }

    /// Where a loop a commit starts at node time `t` begins.
    #[inline]
    pub(in crate::runtime) fn loop_start(&self, scene: &Scene, id: NodeId, t: f64) -> f64 {
        t + self.loop_clock.lead * f64::from(scene.store().node_time_scale(id))
    }

    #[inline]
    pub(in crate::runtime) fn loop_lead(&self) -> f64 {
        self.loop_clock.lead
    }

    /// The frame's step: commits after it start their loops where they are.
    #[inline]
    pub(in crate::runtime) fn loops_stepped(&mut self) {
        self.loop_clock.lead = 0.0;
    }

    /// Re-anchors the loop clock after a manual paused single-frame step so `owed` does not drift.
    #[inline]
    pub(in crate::runtime) fn note_loop_clock_step(&mut self, clock: f64, t: f64) {
        self.loop_clock.last = Some((clock, t));
    }

    /// Preserves this frame's loop lead and anchors the loop clock at a checked `(clock, target_t)`
    /// instant without running `catch_loops_up`.
    #[inline]
    pub(in crate::runtime) fn keep_loops_on_checked_clock(
        &mut self,
        clock: f64,
        target_t: f64,
        time_scale: f32,
        dt: f64,
    ) {
        self.loop_clock.lead = dt * f64::from(time_scale);
        self.note_loop_clock_step(clock, target_t);
    }

    /// Runs each of `nodes` from `scales.len()` on at its `El::time_scale` times its parent's,
    /// pushing the products onto `scales`, preserving an `exiting` node's positive `time_scale`
    /// multiplied with its parent's inherited factor while releasing a frozen `0.0` scale so
    /// removed nodes can finish exiting. A node whose clock changes keeps its place: the store
    /// rebases its tracks, and its reveal words and loop shift by the same amount.
    pub(in crate::runtime) fn sync_time_scales(&mut self, scene: &mut Scene, nodes: &[Node], scales: &mut Vec<f32>, exiting: bool) {
        for n in &nodes[scales.len()..] {
            let own = if exiting && n.time_scale <= 0.0 { 1.0 } else { n.time_scale };
            let k = own * n.parent().and_then(|p| scales.get(p).copied()).unwrap_or(1.0);
            scales.push(k);
            // Unmounted at once this commit: its clock went with it. (Present nodes not yet in
            // the scene get theirs now, before their first tracks.)
            if exiting && !scene.contains(n.id) { continue; }
            let store = scene.store_mut();
            let before = store.node_time(n.id);
            store.set_node_time_scale(n.id, k);
            let shift = store.node_time(n.id) - before;
            if shift != 0.0 {
                if let Some(st) = self.reveals.get_mut(&n.id) {
                    st.step(RevealEvent::Shift { shift });
                }
                if let Some(l) = self.loops.get_mut(&n.id) { l.shift(shift); }
            }
        }
    }
}
