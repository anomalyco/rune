use super::{CpuPacing, Effect, Event};
use std::time::{Duration, Instant};

#[test]
fn idle_sleeps_and_input_bursts_schedule_one_vblank() {
    let now = Instant::now();
    let until = now + Duration::from_secs_f64(1.0 / 165.0);
    let mut pace = CpuPacing::default();
    assert_eq!(
        pace.step(Event::Settled { until, idle: true }),
        Effect::None
    );
    assert_eq!(
        pace.step(Event::Redraw { now, armed: false }),
        Effect::WakeAt(until)
    );
    assert_eq!(pace.step(Event::Redraw { now, armed: true }), Effect::None);
    assert_eq!(
        pace.step(Event::Redraw {
            now: until,
            armed: false
        }),
        Effect::Draw
    );
    assert_eq!(
        pace.step(Event::Settled { until, idle: false }),
        Effect::WakeAt(until)
    );
    assert_eq!(pace.step(Event::Redraw { now, armed: true }), Effect::None);
    assert_eq!(pace.step(Event::Stop), Effect::None);
    assert_eq!(pace.step(Event::Redraw { now, armed: true }), Effect::Draw);
}

#[test]
fn mixed_rate_grid_is_reused_until_monitor_change_or_expiry() {
    use crate::window::poll_pace::{self, VSyncGrid};
    let now = Instant::now();
    let mut cache = super::RefreshGrid::default();
    let mut calls = 0;
    let mut sample = |at, mhz, previous| {
        calls += 1;
        let dwm = VSyncGrid {
            timebase: now,
            interval: poll_pace::validated_refresh_interval(Some(240_000)),
        };
        poll_pace::resolve_grid(Some(dwm), mhz, previous, at)
    };
    let period = poll_pace::validated_refresh_interval(Some(165_000));
    let first = cache.next_with(now, Some(165_000), &mut sample);
    assert_eq!(first, now + period);
    assert_eq!(
        cache.next_with(first, Some(165_000), &mut sample),
        first + period
    );
    let at = first + poll_pace::REFRESH_TTL;
    let next = cache.next_with(at, Some(165_000), &mut sample);
    assert_eq!(
        next,
        poll_pace::next_tick(
            at,
            VSyncGrid {
                timebase: now,
                interval: period
            }
        )
    );
    cache.next_with(at, Some(60_000), &mut sample);
    cache.next_with(at + poll_pace::REFRESH_TTL, Some(60_000), &mut sample);
    assert_eq!(calls, 3);
}
