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

#[test]
fn linear_tween_ignores_non_finite_timestamps_and_invalid_durations() {
    let snap_f32 = |op: Option<LatchOp>| match op {
        Some(LatchOp::Snap(bits)) => Some(f32::decode(bits)),
        None => None,
        Some(_) => panic!("expected LatchOp::Snap for linear tween"),
    };

    let clock = Arc::new(());
    let tween = Tween::linear(10.0_f32, 30.0_f32, std::time::Duration::from_secs(2));
    let mut bound = Bound::new(&tween, Property::Opacity);

    bound.attach(&clock, f64::NAN);
    bound.attach(&clock, f64::INFINITY);
    bound.attach(&clock, f64::NEG_INFINITY);
    assert_eq!(bound.peek_f32_at(&clock, f64::NAN), 10.0);
    assert_eq!(bound.peek_f32_at(&clock, f64::INFINITY), 10.0);
    let (peek_op, peek_active) = bound.peek_read(&clock, f64::NAN);
    assert_eq!(snap_f32(peek_op), Some(10.0));
    assert!(!peek_active);

    // Non-finite read must not poison the start timestamp for subsequent finite reads.
    let (op0, active0) = bound.read(&clock, f64::NAN);
    assert_eq!(snap_f32(op0), Some(10.0));
    assert!(!active0);

    let (op1, active1) = bound.read(&clock, 100.0);
    assert_eq!(snap_f32(op1), None);
    assert!(active1);
    assert_eq!(bound.peek_f32_at(&clock, 100.5), 15.0);

    let (op_mid, active_mid) = bound.read(&clock, 101.0);
    assert_eq!(snap_f32(op_mid), Some(20.0));
    assert!(active_mid);

    let (op_inf, active_inf) = bound.read(&clock, f64::INFINITY);
    assert_eq!(snap_f32(op_inf), Some(10.0));
    assert!(!active_inf);

    let (op_end, active_end) = bound.read(&clock, 102.0);
    assert_eq!(snap_f32(op_end), Some(30.0));
    assert!(!active_end);

    let from_bits = 10.0_f32.encode().unwrap();
    let to_bits = 30.0_f32.encode().unwrap();
    for bad_duration in [0.0, -1.0, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let linear = Linear {
            from: from_bits,
            duration: bad_duration,
            starts: Mutex::new(Vec::new()),
        };
        assert_eq!(linear.sample(to_bits, None), (to_bits, false));
        assert_eq!(linear.sample(to_bits, Some(f64::NAN)), (to_bits, false));
        assert_eq!(linear.sample(to_bits, Some(0.5)), (to_bits, false));
    }
    let valid = Linear {
        from: from_bits,
        duration: 2.0,
        starts: Mutex::new(Vec::new()),
    };
    for bad_elapsed in [None, Some(f64::NAN), Some(f64::INFINITY), Some(f64::NEG_INFINITY)] {
        assert_eq!(valid.sample(to_bits, bad_elapsed), (from_bits, false));
    }
}

#[test]
fn declarative_bound_sanitizes_and_matches_by_value() {
    let anim = Anim::from(Spring::new(0.2, 0.0));
    let neg = Bound::declarative_f32(-12.0, anim, Property::Width);
    let neg_zero = Bound::declarative_f32(-0.0, anim, Property::Width);
    let zero = Bound::declarative_f32(0.0, anim, Property::Width);
    assert!(neg.matches_for_diff(&zero));
    assert!(neg_zero.matches_for_diff(&zero));
    assert_eq!(zero.peek_f32().map(f32::to_bits), Some(0.0_f32.to_bits()));

    let nan = Bound::declarative_f32(f32::NAN, anim, Property::Width);
    let inf = Bound::declarative_f32(f32::INFINITY, anim, Property::Width);
    assert!(nan.peek_f32().is_some_and(f32::is_nan));
    assert!(nan.matches_for_diff(&inf));

    let huge = Bound::declarative_f32(1e30, anim, Property::Width);
    assert_eq!(huge.peek_f32(), Some(MAX_LIVE_SIZE));

    let closed = Bound::declarative_auto(false, anim, Property::Height);
    let open = Bound::declarative_auto(true, anim, Property::Height);
    assert!(closed.same_identity(&open));
    assert!(!closed.matches_for_diff(&open));
    assert!(!closed.same_identity(&Bound::declarative_f32(0.0, anim, Property::Height)));

    let live = Live::new(0.0_f32);
    let ext = Bound::new(&live, Property::Width);
    assert!(!ext.same_identity(&zero));
    assert!(!ext.matches_for_diff(&zero));

    // Struct literal stays unchanged (5 fields) and defaults to MODE_LIVE.
    let literal = Bound {
        source: Source::new(0),
        property: Property::Width,
        enter: None,
        leave: None,
        seen: None,
    };
    assert_eq!(literal.mode(), Bound::MODE_LIVE);
    assert!(!literal.is_declarative());

    // Replacing a declarative target preserves mode stored on Source.
    let mut open_mut = Bound::declarative_auto(true, anim, Property::Height);
    open_mut.replace_target_f32(120.0);
    assert_eq!(open_mut.mode(), Bound::MODE_AUTO_OPEN);
    assert!(open_mut.is_auto_open());
}

#[test]
fn publish_set_advances_op_seq_on_every_value_change() {
    let set_f32 = |op: Option<LatchOp>| match op {
        Some(LatchOp::Set(bits)) => Some(f32::decode(bits)),
        None => None,
        Some(_) => panic!("expected LatchOp::Set"),
    };

    let clock = Arc::new(());
    let live = Live::new(0.0_f32);
    let mut bound = Bound::new(&live, Property::Width);

    let (initial, active) = bound.read(&clock, 0.0);
    assert!(matches!(initial, Some(LatchOp::Snap(bits)) if f32::decode(bits) == 0.0));
    assert!(!active);

    let seq0 = live.source.snapshot().op_seq;
    assert!(live.set(10.0_f32));
    let snap_a = live.source.snapshot();
    assert_eq!(snap_a.kind(), KIND_SET);
    assert_ne!(snap_a.op_seq, seq0);
    let (op, active) = bound.read(&clock, 1.0);
    assert_eq!(set_f32(op), Some(10.0));
    assert!(!active);

    // Redundant `set(A)` when already `KIND_SET` at `A` returns `false` and keeps `op_seq`.
    assert!(!live.set(10.0_f32));
    assert_eq!(live.source.snapshot().op_seq, snap_a.op_seq);
    let (op, active) = bound.read(&clock, 2.0);
    assert_eq!(set_f32(op), None);
    assert!(!active);

    // Redundant `set(A)` when already `KIND_SNAP` at `A` also returns `false` and keeps `op_seq`.
    assert!(live.snap(10.0_f32));
    let snap_snapped = live.source.snapshot();
    assert_eq!(snap_snapped.kind(), KIND_SNAP);
    let (op, active) = bound.read(&clock, 3.0);
    assert!(matches!(op, Some(LatchOp::Snap(bits)) if f32::decode(bits) == 10.0));
    assert!(!active);
    assert!(!live.set(10.0_f32));
    assert_eq!(live.source.snapshot().op_seq, snap_snapped.op_seq);
    let (op, active) = bound.read(&clock, 4.0);
    assert_eq!(set_f32(op), None);
    assert!(!active);

    // Value-changing `A -> B -> A` before reading advances `op_seq` on each publish so `Bound`
    // observes `LatchOp::Set(A)` instead of coalescing back to the previously seen `(A, op_seq)`.
    assert!(live.set(20.0_f32));
    let snap_b0 = live.source.snapshot();
    assert_eq!(snap_b0.kind(), KIND_SET);
    let (op, active) = bound.read(&clock, 5.0);
    assert_eq!(set_f32(op), Some(20.0));
    assert!(!active);

    assert!(live.set(10.0_f32));
    let snap_mid = live.source.snapshot();
    assert_eq!(snap_mid.kind(), KIND_SET);
    assert_ne!(snap_mid.op_seq, snap_b0.op_seq);
    assert!(live.set(20.0_f32));
    let snap_b1 = live.source.snapshot();
    assert_eq!(snap_b1.kind(), KIND_SET);
    assert_ne!(snap_b1.op_seq, snap_mid.op_seq);
    assert_ne!(snap_b1.op_seq, snap_b0.op_seq);

    let (peek_op, peek_active) = bound.peek_read(&clock, 6.0);
    assert_eq!(set_f32(peek_op), Some(20.0));
    assert!(!peek_active);
    let (op, active) = bound.read(&clock, 6.0);
    assert_eq!(set_f32(op), Some(20.0));
    assert!(!active);

    let (op, active) = bound.read(&clock, 7.0);
    assert_eq!(set_f32(op), None);
    assert!(!active);
}
