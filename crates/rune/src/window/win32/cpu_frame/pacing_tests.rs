use super::{CpuPacing, Effect, Event};
use std::time::Duration;

#[test]
fn idle_sleeps_and_input_bursts_schedule_one_vblank() {
    let now = crate::time::now();
    let until = now + Duration::from_secs_f64(1.0 / 165.0);
    let mut pace = CpuPacing::default();
    assert_eq!(
        pace.step(Event::Settled { until, idle: true }),
        Effect::None
    );
    assert_eq!(pace.deadline(), None);
    assert_eq!(pace.step(Event::Redraw(now)), Effect::None);
    assert_eq!(pace.deadline(), Some(until));
    assert_eq!(pace.step(Event::Redraw(now)), Effect::None);
    assert_eq!(pace.step(Event::Due(now)), Effect::None);
    assert_eq!(pace.step(Event::Due(until)), Effect::Draw);
    assert_eq!(pace.step(Event::Due(until)), Effect::None);
    pace.step(Event::Settled { until, idle: false });
    assert_eq!(pace.deadline(), Some(until));
    assert_eq!(pace.step(Event::Redraw(now)), Effect::None);
    pace.step(Event::Stop);
    assert_eq!(pace.deadline(), None);
    assert_eq!(pace.step(Event::Redraw(now)), Effect::Draw);
}

#[test]
fn mixed_rate_grid_is_reused_until_monitor_change_or_expiry() {
    use crate::window::poll_pace::{self, VSyncGrid};
    let now = crate::time::now();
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

#[test]
fn unchanged_input_bursts_leave_one_deadline_per_refresh_and_none_when_idle() {
    let mut pacing = CpuPacing::default();
    let period = Duration::from_secs_f64(1.0 / 165.0);
    let mut at = crate::time::now();
    for _ in 0..5 {
        let until = at + period;
        pacing.step(Event::Settled { until, idle: true });
        assert_eq!(pacing.deadline(), None);
        for ms in 1..=5 {
            assert_eq!(
                pacing.step(Event::Redraw(at + Duration::from_millis(ms))),
                Effect::None
            );
            assert_eq!(pacing.deadline(), Some(until));
        }
        assert_eq!(pacing.step(Event::Due(until)), Effect::Draw);
        at = until;
    }
}
