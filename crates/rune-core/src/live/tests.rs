use super::*;
use std::sync::atomic::AtomicUsize;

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
fn concurrent_velocity_and_pulse_updates_remain_coherent() {
    let live = Live::new(0.0_f32);
    let mut bound = Bound::new(&live, Property::Offset);
    let clock = Arc::new(());
    assert!(matches!(bound.read(&clock, 0.0), (Some(LatchOp::Snap(_)), false)));
    assert!(live.set_with_velocity(12.0, 48.0));
    match bound.read(&clock, 0.0) {
        (Some(LatchOp::Moving { to, velocity }), false) => {
            assert_eq!(f32::decode(to), 12.0);
            assert_eq!(f32::decode(velocity), 48.0);
        }
        _ => panic!("expected LatchOp::Moving"),
    }
    assert!(live.pulse(1.0, 0.25, std::time::Duration::from_millis(50)));
    match bound.read(&clock, 0.0) {
        (Some(LatchOp::Pulse { active, rest, hold }), false) => {
            assert_eq!(f32::decode(active), 1.0);
            assert_eq!(f32::decode(rest), 0.25);
            assert!((hold - 0.05).abs() < 1e-6);
        }
        _ => panic!("expected LatchOp::Pulse"),
    }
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
