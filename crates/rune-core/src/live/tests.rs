use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

#[test]
fn concurrent_producers_never_tear_color_lanes() {
    let live = Live::new(Color::WHITE);
    std::thread::scope(|scope| {
        for writer in 0..4 {
            let live = &live;
            scope.spawn(move || {
                for i in 0..20_000 {
                    let n = (i * 4 + writer) as f32;
                    live.set(Color { r: n, g: n, b: n, a: n });
                }
            });
        }
        for _ in 0..80_000 {
            let c = live.get();
            assert_eq!([c.r; 3], [c.g, c.b, c.a]);
        }
    });
}

#[test]
fn subscriptions_coalesce_and_respect_visibility_and_lifetime() {
    let live = Live::new(0.0);
    let count = Arc::new(AtomicUsize::new(0));
    let c = count.clone();
    let wake = Wake::new(Arc::new(move || { c.fetch_add(1, Ordering::Relaxed); }));
    let subscription = live.source.subscribe(&wake);
    assert!(Arc::ptr_eq(&subscription, &live.source.subscribe(&wake)));
    assert!(!live.set(0.0));
    for n in 1..100 { live.set(n as f32); }
    assert_eq!(count.load(Ordering::Relaxed), 1);
    wake.take_visible();
    wake.visible(false);
    live.set(100.0);
    assert_eq!(count.load(Ordering::Relaxed), 1);
    wake.visible(true);
    assert_eq!(count.load(Ordering::Relaxed), 2);
    wake.take_visible();
    subscription.active.store(false, Ordering::Release);
    live.set(101.0);
    assert!(!wake.visible_pending());
    subscription.active.store(true, Ordering::Release);
    drop(wake);
    live.set(102.0);
    assert_eq!(count.load(Ordering::Relaxed), 2);
}

#[test]
#[cfg(not(target_arch = "wasm32"))]
fn concurrent_velocity_and_pulse_updates_remain_coherent() {
    use std::sync::atomic::AtomicBool;

    let live = Live::new([0.0_f32; 4]);
    let done_moving = AtomicBool::new(false);
    let done_pulse = AtomicBool::new(false);
    let clock = Arc::new(());
    let check_op = |op: LatchOp| match op {
        LatchOp::Moving { to, velocity } => {
            let to = <[f32; 4]>::decode(to);
            let vel = <[f32; 4]>::decode(velocity);
            assert_eq!([to[0]; 3], [to[1], to[2], to[3]], "torn moving target");
            assert_eq!([vel[0]; 3], [vel[1], vel[2], vel[3]], "torn moving velocity");
            assert_eq!(vel[0], to[0] + 0.5, "mismatched moving (to, velocity)");
        }
        LatchOp::Pulse { active, rest, hold } => {
            let active = <[f32; 4]>::decode(active);
            let rest = <[f32; 4]>::decode(rest);
            assert_eq!([active[0]; 3], [active[1], active[2], active[3]], "torn pulse active");
            assert_eq!([rest[0]; 3], [rest[1], rest[2], rest[3]], "torn pulse rest");
            assert_eq!(active[0], rest[0] + 0.25, "mismatched pulse (active, rest)");
            let idx = ((rest[0] as u64) - 1) / 2;
            let expected_hold = ((idx % 1000) + 1) as f64 * 1e-3;
            assert!((hold - expected_hold).abs() < 1e-9, "mismatched pulse hold");
        }
        LatchOp::Snap(_) | LatchOp::Set(_) => {}
    };
    std::thread::scope(|scope| {
        let live_ref = &live;
        let dm = &done_moving;
        let dp = &done_pulse;
        scope.spawn(move || {
            for i in 1..=20_000_u32 {
                let base = (i * 2) as f32;
                let vel = base + 0.5;
                live_ref.set_with_velocity([base; 4], [vel; 4]);
            }
            dm.store(true, Ordering::Release);
        });
        scope.spawn(move || {
            for i in 1..=20_000_u32 {
                let rest = (i * 2 + 1) as f32;
                let active = rest + 0.25;
                let hold = std::time::Duration::from_millis(u64::from(i % 1000) + 1);
                live_ref.pulse([active; 4], [rest; 4], hold);
            }
            dp.store(true, Ordering::Release);
        });
        let mut bound = Bound::new(&live, Property::Rect);
        let _ = bound.read(&clock, 0.0);
        let mut observed = 0_usize;
        while !(done_moving.load(Ordering::Acquire) && done_pulse.load(Ordering::Acquire)) {
            if let (Some(op), false) = bound.read(&clock, 0.0) {
                observed += 1;
                check_op(op);
            }
        }
        if let (Some(op), false) = bound.read(&clock, 0.0) {
            observed += 1;
            check_op(op);
        }
        assert!(observed > 0);
    });
}

#[test]
fn non_finite_values_never_panic() {
    let v = Live::new(0.5f32);
    assert!(!v.set(f32::NAN));
    assert_eq!(v.get(), 0.5);
    assert!(v.set(f32::INFINITY));
    assert_eq!(v.get(), f32::MAX);
    assert!(v.set(f32::NEG_INFINITY));
    assert_eq!(v.get(), -f32::MAX);
    assert!(v.set(0.0));
    assert!(!v.set(-0.0), "-0.0 equals 0.0 and must not wake");
    assert_eq!(v.get().to_bits(), 0.0f32.to_bits());
    assert_eq!(Live::new(f32::NAN).get(), 0.0);
    let p = Live::new([1.0f32, 2.0]);
    assert!(!p.set([f32::NAN, 3.0]), "a NaN lane rejects the whole value");
    assert_eq!(p.get(), [1.0, 2.0]);
    let r = Live::new([0.0f32; 4]);
    assert!(r.set([0.0, 0.0, f32::INFINITY, 1.0]));
    assert_eq!(r.get(), [0.0, 0.0, f32::MAX, 1.0]);
    let c = Live::new(Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 });
    assert!(!c.set(Color { r: f32::NAN, g: 0.0, b: 0.0, a: 1.0 }));
    assert_eq!(c.get().r, 1.0);
}
