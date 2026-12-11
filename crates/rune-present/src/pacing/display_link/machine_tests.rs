use std::time::Duration;

use rune_core::machine::Effects;

use super::*;

#[test]
fn ca_coast_immediate_pauses_without_coasting_while_cv_retains_keep_alive() {
    let p120 = Duration::from_nanos(1_000_000_000 / 120);

    // macOS 14+ CADisplayLink path: CoastImmediate pauses straight to Stopped (0 coast ticks).
    let mut ca = LinkState::Stopped;
    assert_eq!(step(&mut ca, LinkEvent::CoastImmediate), Effects::none());
    assert_eq!(ca, LinkState::Stopped);

    assert_eq!(
        step(&mut ca, LinkEvent::Start),
        Effects::one(LinkEffect::StartLink)
    );
    assert_eq!(ca, LinkState::Active);
    assert!(ca.active());
    assert!(ca.hardware_running());

    assert_eq!(
        step(&mut ca, LinkEvent::CoastImmediate),
        Effects::one(LinkEffect::StopLink),
        "CaDisplayLink must pause immediately on settle with zero main-thread coasting ticks"
    );
    assert_eq!(ca, LinkState::Stopped);
    assert!(!ca.active());
    assert!(!ca.hardware_running());
    assert_eq!(step(&mut ca, LinkEvent::CoastImmediate), Effects::none());

    // Resuming after CoastImmediate starts cleanly into Active.
    assert_eq!(
        step(&mut ca, LinkEvent::Start),
        Effects::one(LinkEffect::StartLink)
    );
    assert_eq!(ca, LinkState::Active);
    assert!(ca.active());

    // macOS 12–13 CVDisplayLink path: Coast retains ~150 ms KEEP_ALIVE coasting on its thread.
    let mut cv = LinkState::Stopped;
    assert_eq!(
        step(&mut cv, LinkEvent::Start),
        Effects::one(LinkEffect::StartLink)
    );
    let expected_ticks = keep_alive_ticks(p120);
    assert_eq!(expected_ticks, 18);
    assert_eq!(
        step(&mut cv, LinkEvent::Coast { period: p120 }),
        Effects::one(LinkEffect::ArmCoast {
            ticks_left: expected_ticks,
        })
    );
    assert_eq!(
        cv,
        LinkState::Coasting {
            ticks_left: expected_ticks,
        }
    );
    assert!(
        !cv.active(),
        "Coasting must report active() == false so ProMotion drops immediately on settle"
    );
    assert!(
        cv.hardware_running(),
        "CVDisplayLink stays running on its background thread during KEEP_ALIVE coasting"
    );

    // Resuming mid-coast skips CVDisplayLinkStart and returns to Active.
    assert_eq!(
        step(&mut cv, LinkEvent::Start),
        Effects::one(LinkEffect::ResumeActive)
    );
    assert_eq!(cv, LinkState::Active);
    assert!(cv.active());

    // Re-entering Coast and counting down all KEEP_ALIVE ticks wakes once to stop.
    assert_eq!(
        step(&mut cv, LinkEvent::Coast { period: p120 }),
        Effects::one(LinkEffect::ArmCoast {
            ticks_left: expected_ticks,
        })
    );
    for _ in 0..(expected_ticks - 1) {
        assert_eq!(step(&mut cv, LinkEvent::CoastTick), Effects::none());
    }
    assert_eq!(
        step(&mut cv, LinkEvent::CoastTick),
        Effects::one(LinkEffect::WakeToStop)
    );
    assert_eq!(cv, LinkState::Coasting { ticks_left: 0 });
    assert_eq!(
        step(&mut cv, LinkEvent::StopIfExpired),
        Effects::one(LinkEffect::StopLink)
    );
    assert_eq!(cv, LinkState::Stopped);

    // CoastImmediate from Coasting also stops immediately.
    assert_eq!(
        step(&mut cv, LinkEvent::Start),
        Effects::one(LinkEffect::StartLink)
    );
    assert_eq!(
        step(&mut cv, LinkEvent::Coast { period: p120 }),
        Effects::one(LinkEffect::ArmCoast {
            ticks_left: expected_ticks,
        })
    );
    assert_eq!(
        step(&mut cv, LinkEvent::CoastImmediate),
        Effects::one(LinkEffect::StopLink)
    );
    assert_eq!(cv, LinkState::Stopped);
}

#[test]
fn promotion_vote_eligibility_tracks_active_state_only() {
    assert!(!LinkState::Stopped.active());
    assert!(!LinkState::Coasting { ticks_left: 18 }.active());
    assert!(!LinkState::Coasting { ticks_left: 0 }.active());
    assert!(LinkState::Active.active());
}
