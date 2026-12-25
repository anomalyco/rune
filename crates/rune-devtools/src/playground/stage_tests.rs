//! `Play::after` and `Staged::run` timing bounds: non-finite delays never run or poison wakes,
//! finite delays past `Duration`'s range cap cleanly via `Tx::wake_delay`, and normal/negative
//! finite delays preserve existing timing.

use std::time::Duration;

use super::*;

#[test]
fn play_after_ignores_non_finite_and_overflowing_delays_without_panicking() {
    let mut stage = Staged::new(0u32);
    let mut tx = Tx::default();
    let mut pressed = Vec::new();

    stage.script.push((
        0.0,
        Box::new(|_count: &mut u32, play: &mut Play<'_, u32>| {
            play.after(f64::INFINITY, |c, _| *c += 1);
            play.after(f64::NEG_INFINITY, |c, _| *c += 10);
            play.after(f64::NAN, |c, _| *c += 100);
        }),
    ));

    assert!(stage.run(0.0, &mut tx, &mut pressed));
    assert_eq!(stage.state, 0, "non-finite delays must never fire");
    assert!(stage.script.is_empty(), "non-finite delays must not stay queued");
    assert!(tx.wakes.is_empty(), "non-finite delays must not arm a wake");

    // A finite delay whose `now + secs` overflows to +inf is also ignored.
    stage.script.push((
        1e308,
        Box::new(|_count: &mut u32, play: &mut Play<'_, u32>| {
            play.after(f64::MAX, |c, _| *c += 1);
        }),
    ));
    assert!(stage.run(1e308, &mut tx, &mut pressed));
    assert_eq!(stage.state, 0);
    assert!(stage.script.is_empty());
    assert!(tx.wakes.is_empty());
}

#[test]
fn play_after_large_finite_delays_cap_wake_and_never_panic() {
    for delay in [1e20, f64::MAX] {
        let mut stage = Staged::new(0u32);
        let mut tx = Tx::default();
        let mut pressed = Vec::new();

        stage.script.push((
            0.0,
            Box::new(move |_count: &mut u32, play: &mut Play<'_, u32>| {
                play.after(delay, |c, _| *c += 1);
            }),
        ));

        assert!(stage.run(0.0, &mut tx, &mut pressed));
        assert_eq!(stage.state, 0, "large finite delay {delay} must not fire at t=0");
        assert_eq!(stage.script.len(), 1);
        assert_eq!(
            tx.wakes,
            [Duration::from_secs(31_536_000)],
            "finite delay past Duration range caps to one year like Tx::wake_at",
        );
    }
}

#[test]
fn staged_run_ignores_non_finite_script_entries_and_preserves_normal_and_negative_delays() {
    let mut stage = Staged::new(Vec::<&'static str>::new());
    let mut tx = Tx::default();
    let mut pressed = Vec::new();

    // Even if non-finite entries exist in `script`, they never run or shadow valid wakes.
    stage.script.push((f64::NEG_INFINITY, Box::new(|log, _| log.push("neg_inf"))));
    stage.script.push((f64::INFINITY, Box::new(|log, _| log.push("pos_inf"))));
    stage.script.push((f64::NAN, Box::new(|log, _| log.push("nan"))));
    stage.script.push((
        0.0,
        Box::new(|_log: &mut Vec<&'static str>, play: &mut Play<'_, Vec<&'static str>>| {
            play.after(-1.0, |log, _| log.push("negative_immediate"));
            play.after(0.5, |log, _| log.push("half_second"));
        }),
    ));

    assert!(stage.run(0.0, &mut tx, &mut pressed));
    assert_eq!(stage.state, ["negative_immediate"]);
    assert_eq!(tx.wakes.len(), 1);
    assert_eq!(tx.wakes[0], Duration::from_secs_f64(0.5 - DUE_SLACK));

    tx.wakes.clear();
    assert!(stage.run(0.5, &mut tx, &mut pressed));
    assert_eq!(stage.state, ["negative_immediate", "half_second"]);
    assert!(tx.wakes.is_empty());
}
