//! Unit tests for RFC 8305 Happy Eyeballs address interleaving and staggered TCP dialing.

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::Duration;

use crate::connect::{ConnectPool, connect_addrs, connect_addrs_with, interleave_addrs};
use crate::error::Error;
use crate::stream::monotonic_now;

fn v4(last: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, last)), port)
}

fn v6(last: u16, port: u16) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0x0db8, 0, 0, 0, 0, 0, last)),
        port,
    )
}

/// Reusable release gate so stalled mock dialers unblock cleanly when a test ends.
#[derive(Default)]
struct Gate {
    open: Mutex<bool>,
    cv: Condvar,
}

impl Gate {
    fn open(&self) {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        *open = true;
        self.cv.notify_all();
    }

    fn wait_timeout(&self, timeout: Duration) -> bool {
        let deadline = monotonic_now() + timeout;
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        while !*open {
            let Some(rem) = deadline.checked_duration_since(monotonic_now()) else {
                return false;
            };
            if rem.is_zero() {
                return false;
            }
            open = match self.cv.wait_timeout(open, rem) {
                Ok((guard, _)) => guard,
                Err(err) => err.into_inner().0,
            };
        }
        true
    }
}

struct OpenOnDrop(Arc<Gate>);

impl Drop for OpenOnDrop {
    fn drop(&mut self) {
        self.0.open();
    }
}

fn wait_for_idle(pool: &ConnectPool) {
    let deadline = monotonic_now() + Duration::from_secs(2);
    while monotonic_now() < deadline {
        if pool.worker_count() == 0 {
            return;
        }
        thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(pool.worker_count(), 0, "idle connect workers must retire");
}

#[test]
fn interleave_addrs_alternates_families_and_preserves_order() {
    assert!(interleave_addrs(&[]).is_empty());
    assert_eq!(interleave_addrs(&[v6(1, 443)]), vec![v6(1, 443)]);
    assert_eq!(
        interleave_addrs(&[v6(1, 443), v6(2, 443), v4(1, 443), v4(2, 443)]),
        vec![v6(1, 443), v4(1, 443), v6(2, 443), v4(2, 443)]
    );
    assert_eq!(
        interleave_addrs(&[v6(1, 443), v6(2, 443), v6(3, 443), v4(1, 443)]),
        vec![v6(1, 443), v4(1, 443), v6(2, 443), v6(3, 443)]
    );
    assert_eq!(
        interleave_addrs(&[v6(1, 443), v4(1, 443), v4(2, 443), v4(3, 443)]),
        vec![v6(1, 443), v4(1, 443), v4(2, 443), v4(3, 443)]
    );
    assert_eq!(
        interleave_addrs(&[v4(1, 443), v4(2, 443), v6(1, 443), v6(2, 443)]),
        vec![v4(1, 443), v6(1, 443), v4(2, 443), v6(2, 443)]
    );
    assert_eq!(
        interleave_addrs(&[v6(1, 443), v6(2, 443)]),
        vec![v6(1, 443), v6(2, 443)]
    );
}

#[test]
fn empty_and_single_address_skip_worker_pool() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let calls = Arc::new(AtomicUsize::new(0));

    let err = connect_addrs_with(
        "empty.test",
        443,
        &[],
        Some(monotonic_now() + Duration::from_secs(1)),
        false,
        &pool,
        Duration::from_millis(50),
        4,
        |addr, _| Ok(addr),
    )
    .expect_err("empty address list");
    assert!(matches!(err, Error::Connect(msg) if msg.contains("no addresses tried")));

    let addr = v4(1, 443);
    let calls_ok = Arc::clone(&calls);
    let got = connect_addrs_with(
        "single.test",
        443,
        &[addr],
        Some(monotonic_now() + Duration::from_secs(1)),
        false,
        &pool,
        Duration::from_millis(50),
        4,
        move |a, _| {
            calls_ok.fetch_add(1, Ordering::SeqCst);
            Ok(a)
        },
    )
    .expect("single address connects");
    assert_eq!(got, addr);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(pool.worker_count(), 0);

    let proxy_err = connect_addrs_with(
        "proxy.test",
        8080,
        &[addr],
        Some(monotonic_now() + Duration::from_secs(1)),
        true,
        &pool,
        Duration::from_millis(50),
        4,
        |_, _| -> io::Result<()> { Err(io::Error::from(io::ErrorKind::ConnectionRefused)) },
    )
    .expect_err("proxy connect failure");
    assert!(matches!(proxy_err, Error::ProxyFailed(_)));

    let calls_exp = Arc::clone(&calls);
    let exp_err = connect_addrs_with(
        "expired.test",
        443,
        &[v6(1, 443), v4(1, 443)],
        Some(monotonic_now()),
        false,
        &pool,
        Duration::from_millis(50),
        4,
        move |a, _| {
            calls_exp.fetch_add(1, Ordering::SeqCst);
            Ok(a)
        },
    )
    .expect_err("expired deadline");
    assert!(matches!(exp_err, Error::Timeout(_)));
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert_eq!(pool.worker_count(), 0);
}

#[test]
fn stalled_ipv6_falls_back_to_ipv4_after_stagger_delay() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let gate = Arc::new(Gate::default());
    let _release = OpenOnDrop(Arc::clone(&gate));
    let v6_started = Arc::new(Gate::default());
    let attempted = Arc::new(Mutex::new(Vec::new()));

    let a_v6_1 = v6(1, 443);
    let a_v6_2 = v6(2, 443);
    let a_v4_1 = v4(1, 443);

    let gate_dial = Arc::clone(&gate);
    let v6_started_dial = Arc::clone(&v6_started);
    let attempted_dial = Arc::clone(&attempted);
    let started = monotonic_now();
    let winner = connect_addrs_with(
        "dual.test",
        443,
        &[a_v6_1, a_v6_2, a_v4_1],
        Some(started + Duration::from_secs(5)),
        false,
        &pool,
        Duration::from_millis(60),
        4,
        move |addr, timeout| {
            attempted_dial
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(addr);
            if addr.is_ipv6() {
                v6_started_dial.open();
                gate_dial.wait_timeout(timeout.unwrap_or(Duration::from_secs(5)));
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                v6_started_dial.wait_timeout(Duration::from_secs(1));
                Ok(addr)
            }
        },
    )
    .expect("IPv4 fallback must succeed");

    let elapsed = monotonic_now().saturating_duration_since(started);
    assert_eq!(winner, a_v4_1);
    assert!(
        elapsed < Duration::from_secs(2),
        "fallback took too long: {elapsed:?}"
    );
    let seen = attempted
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .clone();
    assert!(seen.contains(&a_v6_1));
    assert!(seen.contains(&a_v4_1));
    assert!(
        !seen.contains(&a_v6_2),
        "interleaving should try IPv4 before a second IPv6 address: {seen:?}"
    );

    gate.open();
    wait_for_idle(&pool);
}

#[test]
fn fast_primary_ipv6_wins_without_dialing_ipv4() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let attempted = Arc::new(Mutex::new(Vec::new()));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let attempted_dial = Arc::clone(&attempted);
    let winner = connect_addrs_with(
        "fast-v6.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        &pool,
        Duration::from_secs(2),
        4,
        move |addr, _| {
            attempted_dial
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(addr);
            Ok(addr)
        },
    )
    .expect("fast IPv6 wins");

    assert_eq!(winner, a_v6);
    assert_eq!(
        *attempted.lock().unwrap_or_else(PoisonError::into_inner),
        vec![a_v6]
    );
    wait_for_idle(&pool);
}

#[test]
fn immediate_failure_starts_next_address_without_waiting_for_delay() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let started = monotonic_now();
    let winner = connect_addrs_with(
        "refused-v6.test",
        443,
        &[a_v6, a_v4],
        Some(started + Duration::from_secs(10)),
        false,
        &pool,
        Duration::from_secs(5),
        4,
        move |addr, _| {
            if addr == a_v6 {
                Err(io::Error::from(io::ErrorKind::ConnectionRefused))
            } else {
                Ok(addr)
            }
        },
    )
    .expect("IPv4 succeeds after immediate IPv6 failure");

    let elapsed = monotonic_now().saturating_duration_since(started);
    assert_eq!(winner, a_v4);
    assert!(
        elapsed < Duration::from_secs(2),
        "should not wait for stagger delay after failure: {elapsed:?}"
    );
    wait_for_idle(&pool);
}

#[test]
fn slow_primary_wins_when_secondary_fails() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let v4_failed = Arc::new(Gate::default());
    let _release = OpenOnDrop(Arc::clone(&v4_failed));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let gate_dial = Arc::clone(&v4_failed);
    let winner = connect_addrs_with(
        "slow-v6.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        &pool,
        Duration::from_millis(20),
        4,
        move |addr, timeout| {
            if addr == a_v6 {
                assert!(gate_dial.wait_timeout(timeout.unwrap_or(Duration::from_secs(5))));
                Ok(addr)
            } else {
                gate_dial.open();
                Err(io::Error::from(io::ErrorKind::ConnectionRefused))
            }
        },
    )
    .expect("in-flight IPv6 must still win after IPv4 fails");

    assert_eq!(winner, a_v6);
    wait_for_idle(&pool);
}

#[test]
fn short_deadline_shrinks_stagger_delay_so_ipv4_is_tried() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let gate = Arc::new(Gate::default());
    let _release = OpenOnDrop(Arc::clone(&gate));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let gate_dial = Arc::clone(&gate);
    let winner = connect_addrs_with(
        "short-deadline.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_millis(400)),
        false,
        &pool,
        Duration::from_secs(5),
        4,
        move |addr, timeout| {
            if addr == a_v6 {
                gate_dial.wait_timeout(timeout.unwrap_or(Duration::from_secs(1)));
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(addr)
            }
        },
    )
    .expect("short deadline must still launch IPv4 before expiring");

    assert_eq!(winner, a_v4);
    gate.open();
    wait_for_idle(&pool);
}

#[test]
fn all_failed_and_timed_out_preserve_error_variants() {
    let pool = Arc::new(ConnectPool::new(4, Duration::from_millis(20)));
    let gate = Arc::new(Gate::default());
    let _release = OpenOnDrop(Arc::clone(&gate));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let gate_both = Arc::clone(&gate);
    let err = connect_addrs_with(
        "stall.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_millis(120)),
        false,
        &pool,
        Duration::from_millis(30),
        4,
        move |_, timeout| -> io::Result<()> {
            gate_both.wait_timeout(timeout.unwrap_or(Duration::from_secs(1)));
            Err(io::Error::from(io::ErrorKind::TimedOut))
        },
    )
    .expect_err("all stalled must time out");
    assert!(matches!(err, Error::Timeout(_)));

    let gate_mixed = Arc::clone(&gate);
    let err = connect_addrs_with(
        "mixed.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_millis(120)),
        false,
        &pool,
        Duration::from_millis(30),
        4,
        move |addr, timeout| -> io::Result<()> {
            if addr == a_v6 {
                gate_mixed.wait_timeout(timeout.unwrap_or(Duration::from_secs(1)));
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Err(io::Error::from(io::ErrorKind::ConnectionRefused))
            }
        },
    )
    .expect_err("stalled primary + refused secondary must time out at deadline");
    assert!(matches!(err, Error::Timeout(_)));

    for is_proxy in [false, true] {
        let err = connect_addrs_with(
            "refused.test",
            443,
            &[a_v6, a_v4],
            Some(monotonic_now() + Duration::from_secs(2)),
            is_proxy,
            &pool,
            Duration::from_millis(30),
            4,
            |_, _| -> io::Result<()> { Err(io::Error::from(io::ErrorKind::ConnectionRefused)) },
        )
        .expect_err("all refused");
        if is_proxy {
            assert!(matches!(err, Error::ProxyFailed(_)));
        } else {
            assert!(matches!(err, Error::Connect(_)));
        }
    }

    gate.open();
    wait_for_idle(&pool);
}

#[test]
fn exhausted_pool_and_in_flight_cap_fall_back_inline_with_bounded_budget() {
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    // Zero-worker pool simulates full pool or platforms where spawning threads fails.
    let empty_pool = Arc::new(ConnectPool::new(0, Duration::from_millis(20)));
    let first_timeout = Arc::new(Mutex::new(None));
    let recorded = Arc::clone(&first_timeout);
    let winner = connect_addrs_with(
        "inline.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_secs(2)),
        false,
        &empty_pool,
        Duration::from_millis(50),
        4,
        move |addr, timeout| {
            if addr == a_v6 {
                *recorded.lock().unwrap_or_else(PoisonError::into_inner) = timeout;
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(addr)
            }
        },
    )
    .expect("inline fallback tries IPv4");
    assert_eq!(winner, a_v4);
    let seen_timeout = first_timeout
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .expect("bounded timeout");
    assert!(
        seen_timeout <= Duration::from_millis(1100),
        "inline attempt must not consume the full deadline: {seen_timeout:?}"
    );

    // Single-worker pool with `max_in_flight = 1`: IPv6 occupies the worker, IPv4 runs inline.
    let one_pool = Arc::new(ConnectPool::new(1, Duration::from_millis(20)));
    let gate = Arc::new(Gate::default());
    let _release = OpenOnDrop(Arc::clone(&gate));
    let gate_dial = Arc::clone(&gate);
    let winner = connect_addrs_with(
        "capped.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_secs(3)),
        false,
        &one_pool,
        Duration::from_millis(20),
        1,
        move |addr, timeout| {
            if addr == a_v6 {
                gate_dial.wait_timeout(timeout.unwrap_or(Duration::from_secs(3)));
                Err(io::Error::from(io::ErrorKind::TimedOut))
            } else {
                Ok(addr)
            }
        },
    )
    .expect("IPv4 succeeds inline when per-call worker cap is reached");
    assert_eq!(winner, a_v4);
    gate.open();
    wait_for_idle(&one_pool);
}

#[cfg(panic = "unwind")]
#[test]
fn worker_panic_does_not_hang_caller_and_pool_recovers() {
    let pool = Arc::new(ConnectPool::new(2, Duration::from_millis(20)));
    let a_v6 = v6(1, 443);
    let a_v4 = v4(1, 443);

    let winner = connect_addrs_with(
        "panic.test",
        443,
        &[a_v6, a_v4],
        Some(monotonic_now() + Duration::from_secs(2)),
        false,
        &pool,
        Duration::from_secs(1),
        2,
        move |addr, _| {
            if addr == a_v6 {
                panic!("simulated connect worker panic");
            }
            Ok(addr)
        },
    )
    .expect("caller falls back after worker panic");
    assert_eq!(winner, a_v4);
    wait_for_idle(&pool);
}

#[test]
fn loopback_connect_addrs_sets_nodelay_and_falls_back_from_closed_addr() {
    let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback listener");
    let open_v4 = listener.local_addr().expect("listener addr");

    let closed_addr = match TcpListener::bind("[::1]:0") {
        Ok(tmp) => tmp.local_addr().expect("temp v6 addr"),
        Err(_) => TcpListener::bind("127.0.0.1:0")
            .expect("bind temp v4 listener")
            .local_addr()
            .expect("temp v4 addr"),
    };

    let stream = connect_addrs(
        "localhost",
        open_v4.port(),
        &[closed_addr, open_v4],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
    )
    .expect("connect falls back to open IPv4 loopback");
    assert_eq!(stream.peer_addr().expect("peer addr"), open_v4);
    assert!(stream.nodelay().expect("nodelay"));
}
