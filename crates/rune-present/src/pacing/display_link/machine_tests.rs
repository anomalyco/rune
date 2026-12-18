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

fn watchdog_tick(actual_period_ns: u64, now_ns: u64) -> PromotionWatchdogEvent {
    PromotionWatchdogEvent::Tick {
        actual_period_ns,
        now_ns,
        link_state: LinkState::Active,
        focused: true,
        capped: false,
        thermal: ThermalState::Nominal,
        has_active_cap: false,
        screen_max_hz: Some(120.0),
    }
}

#[test]
fn promotion_watchdog_rebuilds_after_12_degraded_ticks_caps_at_2_and_resets_on_healthy_or_reset() {
    const P60_NS: u64 = 16_666_667;
    const P120_NS: u64 = 8_333_333;
    let mut wd = PromotionWatchdog::default();
    assert_eq!(wd, PromotionWatchdog::Idle);

    // 11 consecutive degraded ticks observe without rebuilding.
    let mut now = 1_000_000_000u64;
    for i in 1..PROMOTION_WATCHDOG_DEGRADED_TICKS {
        assert_eq!(
            step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, now)),
            PromotionWatchdogEffect::None,
        );
        assert_eq!(
            wd,
            PromotionWatchdog::Observing {
                degraded_ticks: i,
                rebuilds_on_display: 0,
            },
        );
        now += P60_NS;
    }

    // 12th consecutive degraded tick emits RebuildLink #1 and enters cooldown.
    let rebuild1_at = now;
    assert_eq!(
        step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, rebuild1_at)),
        PromotionWatchdogEffect::RebuildLink,
    );
    let cooldown_until = rebuild1_at + PROMOTION_WATCHDOG_COOLDOWN_NS;
    assert_eq!(
        wd,
        PromotionWatchdog::Cooldown {
            until_ns: cooldown_until,
            rebuilds_on_display: 1,
        },
    );

    // Persistent 60 Hz ticks during cooldown never emit a rebuild.
    for step_idx in 1..=20 {
        let t = rebuild1_at + step_idx * P60_NS;
        assert!(t < cooldown_until);
        assert_eq!(
            step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, t)),
            PromotionWatchdogEffect::None,
        );
    }
    assert_eq!(
        wd,
        PromotionWatchdog::Cooldown {
            until_ns: cooldown_until,
            rebuilds_on_display: 1,
        },
    );

    // Once cooldown expires, 12 more degraded ticks emit RebuildLink #2 and enter Exhausted.
    now = cooldown_until;
    for i in 1..PROMOTION_WATCHDOG_DEGRADED_TICKS {
        assert_eq!(
            step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, now)),
            PromotionWatchdogEffect::None,
        );
        assert_eq!(
            wd,
            PromotionWatchdog::Observing {
                degraded_ticks: i,
                rebuilds_on_display: 1,
            },
        );
        now += P60_NS;
    }
    assert_eq!(
        step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, now)),
        PromotionWatchdogEffect::RebuildLink,
    );
    assert_eq!(wd, PromotionWatchdog::Exhausted);

    // Under a persistent 60 Hz OS override, Exhausted never thrashes.
    for _ in 0..100 {
        now += PROMOTION_WATCHDOG_COOLDOWN_NS;
        assert_eq!(
            step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, now)),
            PromotionWatchdogEffect::None,
        );
        assert_eq!(wd, PromotionWatchdog::Exhausted);
    }

    // A healthy 8.33 ms (< 11 ms) tick clears Exhausted and rebuild budget back to Idle.
    assert_eq!(
        step_promotion_watchdog(&mut wd, watchdog_tick(P120_NS, now + P120_NS)),
        PromotionWatchdogEffect::None,
    );
    assert_eq!(wd, PromotionWatchdog::Idle);

    // Intermediate 80 Hz (12.5 ms) tick breaks a degraded streak without emitting RebuildLink.
    for _ in 0..11 {
        now += P60_NS;
        assert_eq!(
            step_promotion_watchdog(&mut wd, watchdog_tick(P60_NS, now)),
            PromotionWatchdogEffect::None,
        );
    }
    assert_eq!(
        step_promotion_watchdog(&mut wd, watchdog_tick(12_500_000, now + 12_500_000)),
        PromotionWatchdogEffect::None,
    );
    assert_eq!(wd, PromotionWatchdog::Idle);

    // Reset (display change / external rebuild / focus / unocclude) clears Cooldown and Exhausted.
    wd = PromotionWatchdog::Exhausted;
    assert_eq!(
        step_promotion_watchdog(&mut wd, PromotionWatchdogEvent::Reset),
        PromotionWatchdogEffect::None,
    );
    assert_eq!(wd, PromotionWatchdog::Idle);

    // Healthy tick during Cooldown also resets rebuild budget to Idle.
    wd = PromotionWatchdog::Cooldown {
        until_ns: now + PROMOTION_WATCHDOG_COOLDOWN_NS,
        rebuilds_on_display: 1,
    };
    assert_eq!(
        step_promotion_watchdog(&mut wd, watchdog_tick(P120_NS, now + P120_NS)),
        PromotionWatchdogEffect::None,
    );
    assert_eq!(wd, PromotionWatchdog::Idle);
}

#[test]
fn promotion_watchdog_ignores_throttled_unfocused_capped_inactive_and_sub_119hz_displays() {
    const P60_NS: u64 = 16_666_667;
    let ineligible_cases = [
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Stopped,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Coasting { ticks_left: 5 },
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: false,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: true,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Fair,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Serious,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Critical,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: true,
            screen_max_hz: Some(120.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(60.0),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(118.9),
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: None,
        },
        PromotionWatchdogEvent::Tick {
            actual_period_ns: 0,
            now_ns: 1_000_000_000,
            link_state: LinkState::Active,
            focused: true,
            capped: false,
            thermal: ThermalState::Nominal,
            has_active_cap: false,
            screen_max_hz: Some(120.0),
        },
    ];

    for (idx, event) in ineligible_cases.into_iter().enumerate() {
        let mut wd = PromotionWatchdog::Idle;
        for _ in 0..30 {
            assert_eq!(
                step_promotion_watchdog(&mut wd, event),
                PromotionWatchdogEffect::None,
                "ineligible case {idx} must never trigger RebuildLink",
            );
        }
        assert_eq!(wd, PromotionWatchdog::Idle, "case {idx} must stay Idle");
    }

    // An ineligible tick mid-streak clears degraded_ticks while preserving rebuilds_on_display.
    let mut wd = PromotionWatchdog::Observing {
        degraded_ticks: 10,
        rebuilds_on_display: 1,
    };
    assert_eq!(
        step_promotion_watchdog(
            &mut wd,
            PromotionWatchdogEvent::Tick {
                actual_period_ns: P60_NS,
                now_ns: 2_000_000_000,
                link_state: LinkState::Active,
                focused: false,
                capped: false,
                thermal: ThermalState::Nominal,
                has_active_cap: false,
                screen_max_hz: Some(120.0),
            },
        ),
        PromotionWatchdogEffect::None,
    );
    assert_eq!(
        wd,
        PromotionWatchdog::Observing {
            degraded_ticks: 0,
            rebuilds_on_display: 1,
        },
    );
}

#[test]
fn promotion_watchdog_triggers_on_degraded_actual_cadence_even_when_nominal_duration_is_120hz() {
    const P60_NS: u64 = 16_666_667;
    let nominal_120 = Duration::from_nanos(1_000_000_000 / 120);
    let mut core = super::super::DisplayLinkCore::new(nominal_120);
    let _ = core.start();
    core.set_focused(true);
    let now_inst = rune_core::time::now();
    // Nominal hardware period still reports 120 Hz (~8.33 ms), matching macOS ProMotion wedges
    // where `CADisplayLink.duration` stays 8.33 ms while callbacks arrive at 16.67 ms (60 Hz).
    assert!(core.hw_period().as_nanos() < u128::from(PROMOTION_WATCHDOG_HEALTHY_PERIOD_NS));

    let mut wd = PromotionWatchdog::Idle;
    let mut now_ns = 1_000_000_000u64;
    for _ in 1..PROMOTION_WATCHDOG_DEGRADED_TICKS {
        let effect = step_promotion_watchdog(
            &mut wd,
            PromotionWatchdogEvent::Tick {
                actual_period_ns: P60_NS,
                now_ns,
                link_state: core.state(),
                focused: core.focused(),
                capped: core.capped(),
                thermal: core.thermal(),
                has_active_cap: core.cap_period_at(now_inst).is_some(),
                screen_max_hz: Some(120.0),
            },
        );
        assert_eq!(effect, PromotionWatchdogEffect::None);
        now_ns += P60_NS;
    }
    let effect = step_promotion_watchdog(
        &mut wd,
        PromotionWatchdogEvent::Tick {
            actual_period_ns: P60_NS,
            now_ns,
            link_state: core.state(),
            focused: core.focused(),
            capped: core.capped(),
            thermal: core.thermal(),
            has_active_cap: core.cap_period_at(now_inst).is_some(),
            screen_max_hz: Some(120.0),
        },
    );
    assert_eq!(effect, PromotionWatchdogEffect::RebuildLink);
}

#[test]
fn unphased_scroll_grace_clamps_across_refresh_rates_and_classifies_events() {
    assert_eq!(unphased_scroll_grace(Duration::from_nanos(1_000_000_000 / 240)), UNPHASED_SCROLL_GRACE_MIN);
    let p120 = Duration::from_nanos(1_000_000_000 / 120);
    assert_eq!(unphased_scroll_grace(p120), p120 * UNPHASED_SCROLL_GRACE_MULTIPLIER);
    let g90 = unphased_scroll_grace(Duration::from_nanos(1_000_000_000 / 90));
    assert!(g90 >= Duration::from_millis(33) && g90 <= Duration::from_millis(34), "got {g90:?}");
    let g60 = unphased_scroll_grace(Duration::from_nanos(1_000_000_000 / 60));
    assert!(g60 >= Duration::from_millis(49) && g60 <= UNPHASED_SCROLL_GRACE_MAX, "got {g60:?}");
    assert_eq!(unphased_scroll_grace(Duration::from_nanos(1_000_000_000 / 30)), UNPHASED_SCROLL_GRACE_MAX);
    let g0 = unphased_scroll_grace(Duration::ZERO);
    assert!(g0 >= Duration::from_millis(49) && g0 <= UNPHASED_SCROLL_GRACE_MAX, "got {g0:?}");

    // Continuous unphased non-zero pixel delta holds; zero/non-finite/notched/phased-moved ignore.
    assert_eq!(classify_unphased_scroll(true, 0.0, -30.0, false, false), UnphasedScrollAction::Hold);
    assert_eq!(classify_unphased_scroll(true, 4.0, 0.0, false, false), UnphasedScrollAction::Hold);
    assert_eq!(classify_unphased_scroll(true, 0.0, 0.0, false, false), UnphasedScrollAction::Ignore);
    assert_eq!(classify_unphased_scroll(true, f64::NAN, -1.0, false, false), UnphasedScrollAction::Ignore);
    assert_eq!(classify_unphased_scroll(true, f64::INFINITY, 0.0, false, false), UnphasedScrollAction::Ignore);
    assert_eq!(classify_unphased_scroll(false, 0.0, -1.0, false, false), UnphasedScrollAction::Ignore);
    assert_eq!(classify_unphased_scroll(true, 0.0, -30.0, false, true), UnphasedScrollAction::Ignore);
    // Phased boundaries (Began / Ended / Cancelled) clear immediately.
    assert_eq!(classify_unphased_scroll(true, 0.0, 0.0, true, false), UnphasedScrollAction::Clear);
    assert_eq!(classify_unphased_scroll(true, 0.0, -5.0, true, true), UnphasedScrollAction::Clear);
    assert_eq!(classify_unphased_scroll(false, 0.0, 0.0, true, false), UnphasedScrollAction::Clear);
}
