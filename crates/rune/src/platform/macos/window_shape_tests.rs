use super::{Resample, ShadowState};
use crate::frame::present_time::metal::Log;

/// A window's drawables: presents number them, Metal reports them on screen later.
#[derive(Default)]
struct Sim { state: Resample, acquired: u64, on_screen: u64, resamples: usize }

impl Sim {
    fn present(&mut self) -> u64 { self.acquired += 1; self.state.presented(self.acquired); self.acquired }
    fn land(&mut self, n: u64) { self.on_screen = self.on_screen.max(n); }
    fn turn(&mut self) { if self.state.turn(self.on_screen) { self.resamples += 1; } }
    /// Present a frame, let a turn pass before it lands, then land it and turn again.
    fn frame(&mut self) {
        let n = self.present();
        self.turn();
        self.land(n);
        self.turn();
    }
}

#[test]
fn first_show_resamples_once_its_first_frame_is_on_screen() {
    let mut sim = Sim::default();
    sim.state.shown(0);
    sim.turn();
    assert_eq!(sim.resamples, 0, "nothing presented yet");
    let n = sim.present();
    sim.turn();
    assert_eq!(sim.resamples, 0, "presented but not on screen: the old pixels would be sampled");
    sim.land(n);
    sim.turn();
    assert_eq!(sim.resamples, 1);
    sim.turn();
    assert_eq!(sim.resamples, 1, "once per show");
}

#[test]
fn ordinary_frames_never_resample() {
    let mut sim = Sim::default();
    for _ in 0..20 { sim.frame(); }
    assert_eq!(sim.resamples, 0);
    sim.state.shown(sim.acquired);
    sim.turn();
    assert_eq!(sim.resamples, 1);
    for _ in 0..20 { sim.frame(); }
    assert_eq!(sim.resamples, 1, "frames after the resample don't repeat it");
}

#[test]
fn resize_and_scale_wait_for_a_frame_drawn_after_them() {
    for change in ["resize", "scale"] {
        let mut sim = Sim::default();
        sim.state.shown(0);
        sim.frame();
        assert_eq!(sim.resamples, 1);
        // A frame from before the change lands after it: not good enough.
        let stale = sim.present();
        sim.state.redraw();
        sim.land(stale);
        sim.turn();
        assert_eq!(sim.resamples, 1, "{change}: a frame presented before it is the old shape");
        sim.frame();
        assert_eq!(sim.resamples, 2, "{change}: the first frame after it");
        sim.frame();
        assert_eq!(sim.resamples, 2, "{change}: once");
    }
}

#[test]
fn a_live_resize_resamples_after_it_settles() {
    let mut sim = Sim::default();
    for _ in 0..10 {
        sim.state.redraw();
        let n = sim.present();
        sim.turn();
        // The next resize arrives before this frame lands.
        sim.state.redraw();
        sim.land(n);
        sim.turn();
    }
    assert_eq!(sim.resamples, 0, "each frame was already stale when it landed");
    sim.frame();
    assert_eq!(sim.resamples, 1);
}

#[test]
fn prewarm_resamples_after_its_hidden_frame_and_reveal_after_the_cached_one() {
    let mut sim = Sim::default();
    // The launcher's prewarm: its first frame draws at alpha zero.
    sim.state.redraw();
    sim.frame();
    assert_eq!(sim.resamples, 1, "after the prewarm frame lands");
    // Hidden refreshes change the cached pixels without a resample.
    sim.frame();
    sim.frame();
    assert_eq!(sim.resamples, 1);
    // Revealing cached pixels draws nothing new; the last frame is already on screen.
    sim.state.shown(sim.acquired);
    sim.turn();
    assert_eq!(sim.resamples, 2, "the reveal resamples on the next turn");
    sim.state.hidden();
    // A reveal right after a hidden refresh waits for that frame to land.
    let n = sim.present();
    sim.state.shown(n);
    sim.turn();
    assert_eq!(sim.resamples, 2);
    sim.land(n);
    sim.turn();
    assert_eq!(sim.resamples, 3);
}

#[test]
fn hiding_cancels_a_pending_resample() {
    let mut sim = Sim::default();
    sim.state.shown(0);
    let n = sim.present();
    sim.state.hidden();
    sim.land(n);
    sim.turn();
    assert_eq!(sim.resamples, 0);
}

#[test]
fn a_show_keeps_waiting_for_the_frame_a_resize_asked_for() {
    let mut sim = Sim::default();
    sim.frame();
    sim.state.redraw();
    sim.state.shown(sim.acquired);
    sim.turn();
    assert_eq!(sim.resamples, 0, "the frame on screen predates the resize");
    sim.frame();
    assert_eq!(sim.resamples, 1);
}

#[test]
fn zero_present_time_resamples_shadow_without_advancing_timed_on_screen() {
    let _marks = crate::marks::test_scope();
    let log = Log::untraced();
    let now = crate::time::now();
    let mut state = ShadowState::default();

    state.redraw();
    state.presented(1, false);
    log.watch(state.watching());
    assert!(!state.needs_wake(log.landed()), "async frame waits for its presented handler");
    assert!(!state.turn(log.landed()), "not landed yet");

    // macOS can report presentedTime == 0.0 for a displayed frame after an idle pause.
    assert!(
        log.record_presented_with(1, 0.0, || (now, 100.0)),
        "zero presentedTime wakes shadow's watch"
    );
    assert_eq!(log.on_screen(), 0, "timing/launch on_screen still ignores presentedTime == 0.0");
    assert_eq!(log.landed(), 1);
    assert!(state.turn(log.landed()), "next turn resamples the shadow");
    assert!(!state.watching());
    assert!(!state.turn(log.landed()), "only once");
}

#[test]
fn transactional_present_resamples_on_next_turn_without_presented_handler() {
    let mut state = ShadowState::default();

    // New window first frame / live resize / moving / native materials: presentsWithTransaction = YES.
    state.redraw();
    state.presented(1, true);
    assert!(state.watching());
    assert!(
        state.needs_wake(0),
        "must wake the next turn because Metal may never invoke addPresentedHandler"
    );

    // Next run loop turn: the previous turn's Core Animation transaction has committed.
    assert!(state.turn(0), "resamples once after transaction commit without any presented handler");
    assert!(!state.watching());
    assert!(!state.turn(0), "does not repeat on idle turns");

    // Ordinary transactional frames while idle (e.g. active native materials) never wake or resample.
    for seq in 2..=10 {
        state.presented(seq, true);
        assert!(!state.watching());
        assert!(!state.needs_wake(0));
        assert!(!state.turn(0));
    }
}

#[test]
fn transactional_live_resize_coalesces_stale_frames_and_resamples_once_on_settle() {
    let mut state = ShadowState::default();

    // Multiple resizes within a turn coalesce cleanly without sampling stale intermediate frames.
    for seq in 1..=5 {
        state.redraw();
        state.presented(seq, true);
    }
    // Another resize arrives before the turn ends: frame 5 is already stale.
    state.redraw();
    assert!(!state.needs_wake(0));
    assert!(!state.turn(0), "must not resample a frame already superseded by a newer resize");

    // Final resize frame presents and the user lets go with the window idle.
    state.presented(6, true);
    assert!(state.needs_wake(0));
    assert!(state.turn(0), "settled frame resamples once");
    assert!(!state.turn(0), "no further resamples while idle");
}

#[test]
fn reveal_after_transactional_frames_resamples_without_presented_handler() {
    let mut state = ShadowState::default();

    // Hidden refresh presented transactionally while idle, then a turn commits it.
    state.presented(1, true);
    assert!(!state.turn(0));
    state.shown();
    assert!(state.needs_wake(0), "committed transactional frame already covers the reveal");
    assert!(state.turn(0), "reveal resamples on the next turn");
    state.hidden();

    // Hidden refresh and reveal in the same turn: waits for this turn's transaction commit.
    state.presented(2, true);
    state.shown();
    assert!(state.needs_wake(0));
    assert!(state.turn(0), "same-turn transactional reveal resamples once the transaction commits");
    assert!(!state.turn(0));
}

#[test]
fn async_frame_after_transactional_frame_still_waits_for_presented_handler() {
    let _marks = crate::marks::test_scope();
    let log = Log::untraced();
    let now = crate::time::now();
    let mut state = ShadowState::default();

    // Frame 1 commits transactionally.
    state.redraw();
    state.presented(1, true);
    assert!(state.turn(log.landed()));

    // Frame 2 is async (normal positive presentedTime path preserved).
    state.redraw();
    state.presented(2, false);
    assert!(!state.needs_wake(log.landed()), "tx_committed == 1 must not satisfy async frame 2");
    assert!(!state.turn(log.landed()), "async frame 2 must wait for Metal's presented handler");

    log.watch(state.watching());
    assert!(log.record_presented_with(2, 100.016, || (now, 100.0)));
    assert_eq!(log.on_screen(), 2);
    assert_eq!(log.landed(), 2);
    assert!(state.turn(log.landed()), "resamples once frame 2 lands");
    assert!(!state.turn(log.landed()));
}
