use rune::ScrollSource;

use super::*;

fn collect(fx: Effects<PullToRefreshEffect>) -> Vec<PullToRefreshEffect> {
    fx.into_iter().collect()
}

#[test]
fn only_direct_pull_arms_and_release_fires_once() {
    let mut st = PullToRefreshState::new(PullToRefreshConfig::default().threshold(60.0));

    // Non-direct sources never arm.
    for source in [
        ScrollSource::None,
        ScrollSource::Momentum,
        ScrollSource::EdgeReturn,
        ScrollSource::Programmatic,
    ] {
        let fx = collect(st.step(PullToRefreshEvent::Scroll { offset_y: -100.0, source }));
        assert_eq!(st.phase(), PullToRefreshPhase::Idle, "source {source:?} must not arm");
        assert!(fx.is_empty());
    }

    // Direct pull below threshold updates progress without arming.
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -30.0,
        source: ScrollSource::Direct,
    }));
    assert_eq!(st.phase(), PullToRefreshPhase::Pulling { distance: 30.0 });
    assert!((st.progress() - 0.5).abs() < 1e-5);
    assert_eq!(fx, vec![PullToRefreshEffect::Progress(0.5)]);

    // Crossing threshold arms once with a haptic tick.
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -70.0,
        source: ScrollSource::Direct,
    }));
    assert!(st.is_armed());
    assert!(fx.contains(&PullToRefreshEffect::ArmedHaptic));
    assert!(fx.contains(&PullToRefreshEffect::Progress(1.0)));

    // Pulling further stays armed without a second haptic.
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -90.0,
        source: ScrollSource::Direct,
    }));
    assert!(!fx.contains(&PullToRefreshEffect::ArmedHaptic));

    // Elastic edge return after release triggers refresh.
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -85.0,
        source: ScrollSource::EdgeReturn,
    }));
    assert!(st.is_refreshing());
    assert_eq!(fx, vec![PullToRefreshEffect::Refresh]);

    // Finishing while still overscrolled waits for offset_y >= 0 before re-arming.
    let _ = st.step(PullToRefreshEvent::SetRefreshing(false));
    assert_eq!(st.phase(), PullToRefreshPhase::AwaitingReset);
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -80.0,
        source: ScrollSource::Direct,
    }));
    assert_eq!(st.phase(), PullToRefreshPhase::AwaitingReset);
    assert!(fx.is_empty());

    let _ = st.step(PullToRefreshEvent::Scroll {
        offset_y: 0.0,
        source: ScrollSource::EdgeReturn,
    });
    assert_eq!(st.phase(), PullToRefreshPhase::Idle);
}

#[test]
fn disarm_programmatic_cancel_disabled_and_a11y_trigger() {
    let mut st = PullToRefreshState::new(PullToRefreshConfig::default().threshold(50.0));
    let _ = st.step(PullToRefreshEvent::Scroll { offset_y: -60.0, source: ScrollSource::Direct });
    assert!(st.is_armed());

    // Moving back above threshold disarms.
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -25.0,
        source: ScrollSource::Direct,
    }));
    assert!(fx.contains(&PullToRefreshEffect::Disarmed));
    assert_eq!(st.phase(), PullToRefreshPhase::Pulling { distance: 25.0 });

    // Re-arm, then programmatic jump cancels without refreshing.
    let _ = st.step(PullToRefreshEvent::Scroll { offset_y: -60.0, source: ScrollSource::Direct });
    let fx = collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: 0.0,
        source: ScrollSource::Programmatic,
    }));
    assert!(!fx.contains(&PullToRefreshEffect::Refresh));
    assert_eq!(st.phase(), PullToRefreshPhase::Idle);

    // Disabled ignores pulls and accessibility triggers.
    let _ = st.step(PullToRefreshEvent::SetDisabled(true));
    assert!(collect(st.step(PullToRefreshEvent::Trigger)).is_empty());
    assert!(collect(st.step(PullToRefreshEvent::Scroll {
        offset_y: -100.0,
        source: ScrollSource::Direct,
    }))
    .is_empty());

    // Enabled accessibility trigger fires refresh.
    let _ = st.step(PullToRefreshEvent::SetDisabled(false));
    let fx = collect(st.step(PullToRefreshEvent::Trigger));
    assert!(fx.contains(&PullToRefreshEffect::Refresh));
    assert!(st.is_refreshing());
}
