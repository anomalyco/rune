use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
#[cfg(not(target_arch = "wasm32"))]
use std::time::{Duration, Instant};

#[cfg(not(target_arch = "wasm32"))]
use super::Gate;
use super::busiest;
#[cfg(not(target_arch = "wasm32"))]
use crate::{Config, Kind, Watcher};
use crate::{Snapshot, Thread, alloc, clean_cpu_s, is_loopback_ip};

fn thread(id: u64, name: &str, cpu_s: f64) -> Thread {
    Thread { id, name: name.into(), cpu_s }
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)]
fn test_now() -> Instant {
    Instant::now()
}

#[test]
fn clean_cpu_s_rejects_non_finite_and_non_positive() {
    let zero = 0.0_f64.to_bits();
    for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, -42.5, 0.0] {
        assert_eq!(clean_cpu_s(bad).to_bits(), zero, "input={bad:?}");
    }
    assert_eq!(clean_cpu_s(1.25).to_bits(), 1.25_f64.to_bits());
    assert_eq!(clean_cpu_s(f64::MAX).to_bits(), f64::MAX.to_bits());
}

#[test]
fn exited_cpu_s_sanitizes_non_finite_negative_and_overflowing_sums() {
    let zero = 0.0_f64.to_bits();
    let cases = [
        Snapshot { cpu_s: f64::NAN, threads: vec![thread(1, "a", f64::NAN)], ..Default::default() },
        Snapshot { cpu_s: f64::INFINITY, threads: vec![thread(1, "a", 1.0)], ..Default::default() },
        Snapshot { cpu_s: f64::MAX, threads: vec![thread(1, "a", f64::MAX), thread(2, "b", f64::MAX)], ..Default::default() },
        Snapshot { cpu_s: 10.0, threads: vec![thread(1, "a", f64::MAX), thread(2, "b", f64::MAX)], ..Default::default() },
        Snapshot { cpu_s: 3.0, threads: vec![thread(1, "a", 5.0)], ..Default::default() },
    ];
    for s in cases {
        assert_eq!(s.exited_cpu_s().to_bits(), zero, "{s:?}");
    }
    let mixed = Snapshot {
        cpu_s: 10.0,
        threads: vec![
            thread(1, "neg", -5.0),
            thread(2, "nan", f64::NAN),
            thread(3, "inf", f64::INFINITY),
            thread(4, "ok", 2.5),
        ],
        ..Default::default()
    };
    assert!((mixed.exited_cpu_s() - 7.5).abs() < 1e-12, "got {}", mixed.exited_cpu_s());
}

#[test]
fn unaccounted_saturates_in_i128_without_wrapping_or_overflow() {
    let heap = |live| Some(alloc::Heap { live, ..Default::default() });
    assert_eq!(Snapshot { footprint: u64::MAX, heap: heap(0), ..Default::default() }.unaccounted(), Some(i64::MAX));
    assert_eq!(
        Snapshot { footprint: u64::MAX, heap: heap(0), gauges: vec![("a", i64::MAX)], ..Default::default() }.unaccounted(),
        Some(i64::MAX),
    );
    assert_eq!(
        Snapshot {
            footprint: 0,
            heap: heap(i64::MAX),
            gauges: vec![("a", i64::MAX), ("b", i64::MAX)],
            ..Default::default()
        }
        .unaccounted(),
        Some(i64::MIN),
    );
    assert_eq!(
        Snapshot {
            footprint: u64::MAX,
            heap: heap(i64::MIN),
            gauges: vec![("a", i64::MIN), ("b", i64::MIN)],
            ..Default::default()
        }
        .unaccounted(),
        Some(i64::MAX),
    );
    assert_eq!(
        Snapshot { footprint: (i64::MAX as u64) + 100, heap: heap(100), ..Default::default() }.unaccounted(),
        Some(i64::MAX),
    );
    assert_eq!(
        Snapshot { footprint: (i64::MAX as u64) + 100, heap: heap(200), ..Default::default() }.unaccounted(),
        Some(i64::MAX - 100),
    );
    assert_eq!(Snapshot { footprint: u64::MAX, heap: None, ..Default::default() }.unaccounted(), None);
}

#[test]
fn to_json_sanitizes_non_finite_and_negative_cpu_fields() {
    let s = Snapshot {
        pid: 9,
        footprint: u64::MAX,
        cpu_s: f64::NAN,
        threads: vec![
            thread(1, "inf", f64::INFINITY),
            thread(2, "ninf", f64::NEG_INFINITY),
            thread(3, "nan", f64::NAN),
            thread(4, "neg", -3.0),
            thread(5, "nz", -0.0),
            thread(6, "ok", 2.5),
        ],
        heap: Some(alloc::Heap { live: 0, ..Default::default() }),
        ..Default::default()
    };
    let json = s.to_json();
    let v = rune_json::parse_owned(&json).unwrap();
    let zero = 0.0_f64.to_bits();
    let cpu_s = v.get("cpu_s").and_then(rune_json::Value::as_f64).unwrap();
    let exited_cpu_s = v.get("exited_cpu_s").and_then(rune_json::Value::as_f64).unwrap();
    assert!(cpu_s.is_finite() && cpu_s >= 0.0 && cpu_s.to_bits() == zero, "got {cpu_s}");
    assert!(exited_cpu_s.is_finite() && exited_cpu_s >= 0.0 && exited_cpu_s.to_bits() == zero, "got {exited_cpu_s}");
    for idx in 0..5 {
        let got = v
            .get("threads")
            .and_then(|t| t.index(idx))
            .and_then(|t| t.get("cpu_s"))
            .and_then(rune_json::Value::as_f64)
            .unwrap();
        assert!(got.is_finite() && got >= 0.0 && got.to_bits() == zero, "thread {idx}: {got}");
    }
    let ok = v
        .get("threads")
        .and_then(|t| t.index(5))
        .and_then(|t| t.get("cpu_s"))
        .and_then(rune_json::Value::as_f64)
        .unwrap();
    assert!(ok.is_finite() && (ok - 2.5).abs() < 1e-12, "got {ok}");
    assert_eq!(v.get("unaccounted").and_then(rune_json::Value::as_i64), Some(i64::MAX));

    let overflow_json = Snapshot {
        cpu_s: f64::MAX,
        threads: vec![thread(1, "a", f64::MAX), thread(2, "b", f64::MAX)],
        ..Default::default()
    }
    .to_json();
    assert!(!overflow_json.contains("NaN") && !overflow_json.contains("inf"), "{overflow_json}");
    assert!(overflow_json.contains("\"exited_cpu_s\":0.000"), "{overflow_json}");
}

#[test]
fn is_loopback_ip_accepts_ipv4_ipv6_and_ipv4_mapped_loopback() {
    let accepted = [
        IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V4(Ipv4Addr::new(127, 0, 1, 9)),
        IpAddr::V6(Ipv6Addr::LOCALHOST),
        IpAddr::V6(Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        IpAddr::V6(Ipv4Addr::new(127, 255, 255, 254).to_ipv6_mapped()),
    ];
    for ip in accepted {
        assert!(is_loopback_ip(ip), "expected loopback: {ip}");
    }
    let rejected = [
        IpAddr::V4(Ipv4Addr::UNSPECIFIED),
        IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)),
        IpAddr::V6(Ipv6Addr::UNSPECIFIED),
        IpAddr::V6(Ipv4Addr::new(192, 168, 1, 1).to_ipv6_mapped()),
        IpAddr::V6(Ipv4Addr::UNSPECIFIED.to_ipv6_mapped()),
        IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0xffff, 0, 0x7f00, 1)),
        IpAddr::V6(Ipv6Addr::new(0, 0, 0, 0, 0, 0, 0x7f00, 1)),
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, 1)),
    ];
    for ip in rejected {
        assert!(!is_loopback_ip(ip), "expected non-loopback: {ip}");
    }
}

#[test]
fn busiest_sanitizes_non_finite_and_negative_cpu_values() {
    let old = Snapshot {
        cpu_s: 1.0,
        threads: vec![
            thread(1, "main", 1.0),
            thread(2, "bad", f64::NAN),
            thread(3, "neg", -10.0),
        ],
        ..Default::default()
    };
    let new = Snapshot {
        cpu_s: 31.0,
        threads: vec![
            thread(1, "main", 31.0),
            thread(2, "bad", f64::INFINITY),
            thread(3, "neg", f64::NEG_INFINITY),
        ],
        ..Default::default()
    };
    assert_eq!(busiest(&old, &new, 60.0), "main 50%");

    let huge = Snapshot {
        cpu_s: f64::MAX,
        threads: vec![thread(1, "a", f64::MAX), thread(2, "b", f64::MAX)],
        ..Default::default()
    };
    let out = busiest(&Snapshot::default(), &huge, 60.0);
    assert!(!out.contains("NaN") && !out.contains("inf"), "{out}");

    for span in [f64::NAN, -10.0, 0.0, f64::INFINITY] {
        let out = busiest(&old, &new, span);
        assert!(!out.contains("NaN") && !out.contains("inf"), "span={span}: {out}");
    }

    let regressed = busiest(
        &Snapshot { cpu_s: 100.0, ..Default::default() },
        &Snapshot { cpu_s: 10.0, ..Default::default() },
        60.0,
    );
    assert!(!regressed.contains("exited") && !regressed.contains("NaN") && !regressed.contains("inf"), "{regressed}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn watcher_clamps_backwards_timestamps_and_gate_saturates() {
    let t0 = test_now();
    let t1 = t0 + Duration::from_secs(60);

    let mut gate = Gate::default();
    assert!(gate.pass(t1, Duration::from_secs(30)));
    assert!(!gate.pass(t0, Duration::from_secs(30)));

    let mut w = Watcher::new(Config { report: Some(Duration::from_secs(60)), ..Config::release("t") });
    let first = w.observe(t1, &Snapshot { footprint: 10 << 20, cpu_s: 0.0, ..Default::default() });
    assert_eq!(first.len(), 1);
    assert_eq!(first[0].kind, Kind::Report);

    // Backwards timestamp clamps to `t1`, so no window elapses and history stays monotonic.
    assert!(w.observe(t0, &Snapshot { footprint: 500 << 20, cpu_s: 100.0, ..Default::default() }).is_empty());
    assert!(
        w.observe(t1 + Duration::from_secs(30), &Snapshot { footprint: 500 << 20, cpu_s: 100.0, ..Default::default() })
            .is_empty()
    );

    let later =
        w.observe(t1 + Duration::from_secs(60), &Snapshot { footprint: 500 << 20, cpu_s: 160.0, ..Default::default() });
    assert!(later.iter().any(|e| e.kind == Kind::Cpu), "{later:?}");
    assert!(later.iter().any(|e| e.kind == Kind::Report), "{later:?}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn watcher_ignores_non_finite_cpu_and_invalid_threshold() {
    let t0 = test_now();
    let t1 = t0 + Duration::from_secs(60);

    for bad_threshold in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -1.0] {
        let mut w = Watcher::new(Config { report: None, warn_cpu_cores: bad_threshold, ..Config::release("t") });
        assert!(w.observe(t0, &Snapshot { cpu_s: 0.0, ..Default::default() }).is_empty());
        assert!(
            w.observe(t1, &Snapshot { cpu_s: 600.0, ..Default::default() }).is_empty(),
            "threshold={bad_threshold:?}"
        );
    }

    for (old_cpu, new_cpu) in [
        (f64::NAN, f64::INFINITY),
        (f64::NEG_INFINITY, 0.0),
        (0.0, f64::NAN),
        (-1000.0, 0.0),
        (0.0, f64::MAX),
    ] {
        let mut w = Watcher::new(Config { report: None, ..Config::release("t") });
        assert!(w.observe(t0, &Snapshot { cpu_s: old_cpu, ..Default::default() }).is_empty());
        assert!(
            w.observe(t1, &Snapshot { cpu_s: new_cpu, ..Default::default() }).is_empty(),
            "old={old_cpu:?} new={new_cpu:?}"
        );
    }

    let mut w = Watcher::new(Config { report: Some(Duration::from_secs(60)), ..Config::release("t") });
    let report = w.observe(t0, &Snapshot { cpu_s: f64::NAN, ..Default::default() });
    assert_eq!(report.len(), 1);
    assert!(report[0].line.contains("CPU 0.0s (0.0s in exited threads)"), "{}", report[0].line);
    assert!(!report[0].line.contains("NaN") && !report[0].line.contains("inf"), "{}", report[0].line);

    let mut zero_thresh = Watcher::new(Config { report: None, warn_cpu_cores: 0.0, ..Config::release("t") });
    assert!(zero_thresh.observe(t0, &Snapshot { cpu_s: 0.0, ..Default::default() }).is_empty());
    let events = zero_thresh.observe(t1, &Snapshot { cpu_s: 0.0, ..Default::default() });
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, Kind::Cpu);
}
