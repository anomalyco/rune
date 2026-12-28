//! Unit tests for RFC 8305 Happy Eyeballs TCP dialing (`crate::dial`).

use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Barrier, Condvar, Mutex};
use std::thread;
use std::time::Duration;

use crate::client::{DEFAULT_CONNECT_TIMEOUT, DEFAULT_HEADER_TIMEOUT, DEFAULT_TIMEOUT};
use crate::dial::{
    CONNECTION_ATTEMPT_DELAY, DialOptions, MAX_ADDRS_PER_FAMILY, connect_addrs_with,
    interleave_addrs, stagger_delay,
};
use crate::error::Error;
use crate::stream::monotonic_now;

fn v4(last: u8, port: u16) -> SocketAddr {
    SocketAddr::new(IpAddr::V4(Ipv4Addr::new(198, 51, 100, last)), port)
}

fn v6(last: u16, port: u16) -> SocketAddr {
    SocketAddr::new(
        IpAddr::V6(Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, last)),
        port,
    )
}

/// Blocks simulated stalled connection attempts until either `timeout` elapses or the test
/// releases them so worker threads exit immediately on teardown.
struct StallGate {
    released: Mutex<bool>,
    cv: Condvar,
}

impl StallGate {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            released: Mutex::new(false),
            cv: Condvar::new(),
        })
    }

    fn wait(&self, timeout: Option<Duration>) -> io::Error {
        let mut guard = self.released.lock().expect("lock gate");
        if *guard {
            return io::Error::new(io::ErrorKind::TimedOut, "simulated stall released");
        }
        match timeout {
            Some(dur) => {
                let deadline = monotonic_now() + dur;
                while !*guard {
                    let Some(rem) = deadline.checked_duration_since(monotonic_now()) else {
                        break;
                    };
                    if rem.is_zero() {
                        break;
                    }
                    let (next, res) = self.cv.wait_timeout(guard, rem).expect("wait gate");
                    guard = next;
                    if res.timed_out() {
                        break;
                    }
                }
            }
            None => {
                let (next, _) = self
                    .cv
                    .wait_timeout_while(guard, Duration::from_secs(5), |released| !*released)
                    .expect("wait gate");
                drop(next);
            }
        }
        io::Error::new(io::ErrorKind::TimedOut, "simulated connect stall")
    }

    fn release(&self) {
        let mut guard = self.released.lock().expect("lock gate");
        *guard = true;
        self.cv.notify_all();
    }
}

fn wait_for_zero(counter: &AtomicUsize) {
    let limit = monotonic_now() + Duration::from_secs(2);
    while counter.load(Ordering::Acquire) != 0 && monotonic_now() < limit {
        thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(
        counter.load(Ordering::Acquire),
        0,
        "dial worker permits must return to 0"
    );
}

fn spawn_echo_server() -> (SocketAddr, thread::JoinHandle<()>) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind loopback");
    let addr = listener.local_addr().expect("local addr");
    let handle = thread::spawn(move || {
        let (mut sock, _) = listener.accept().expect("accept");
        let mut byte = [0u8; 1];
        if sock.read_exact(&mut byte).is_ok() {
            sock.write_all(&byte).ok();
        }
    });
    (addr, handle)
}

#[test]
fn defaults_match_rfc8305_and_client_timeouts() {
    assert_eq!(CONNECTION_ATTEMPT_DELAY, Duration::from_millis(250));
    assert_eq!(DEFAULT_CONNECT_TIMEOUT, Duration::from_secs(30));
    assert_eq!(DEFAULT_HEADER_TIMEOUT, Duration::from_secs(60));
    assert_eq!(DEFAULT_TIMEOUT, Duration::from_secs(60));

    let now = monotonic_now();
    assert_eq!(
        stagger_delay(CONNECTION_ATTEMPT_DELAY, None, now),
        CONNECTION_ATTEMPT_DELAY
    );
    assert_eq!(
        stagger_delay(
            CONNECTION_ATTEMPT_DELAY,
            Some(now + DEFAULT_CONNECT_TIMEOUT),
            now
        ),
        CONNECTION_ATTEMPT_DELAY
    );
    assert_eq!(
        stagger_delay(
            CONNECTION_ATTEMPT_DELAY,
            Some(now + Duration::from_millis(120)),
            now
        ),
        Duration::from_millis(60)
    );
    assert_eq!(
        stagger_delay(
            CONNECTION_ATTEMPT_DELAY,
            Some(now + Duration::from_millis(14)),
            now
        ),
        Duration::from_millis(10)
    );
    assert_eq!(
        stagger_delay(CONNECTION_ATTEMPT_DELAY, Some(now), now),
        Duration::ZERO
    );
}

#[test]
fn interleave_addrs_alternates_families_dedups_and_bounds_each_family() {
    assert!(interleave_addrs(&[]).is_empty());
    assert_eq!(interleave_addrs(&[v4(1, 443)]), vec![v4(1, 443)]);

    // IPv6-first input interleaves IPv4 immediately behind the first IPv6 address.
    let v6_first = [v6(1, 443), v6(2, 443), v6(3, 443), v4(1, 443), v4(2, 443)];
    assert_eq!(
        interleave_addrs(&v6_first),
        vec![v6(1, 443), v4(1, 443), v6(2, 443), v4(2, 443), v6(3, 443)]
    );

    // IPv4-first input preserves OS RFC 6724 family preference and interleaves IPv6 second.
    let v4_first = [v4(1, 443), v4(2, 443), v6(1, 443)];
    assert_eq!(
        interleave_addrs(&v4_first),
        vec![v4(1, 443), v6(1, 443), v4(2, 443)]
    );

    // Exact duplicates are collapsed while preserving first-seen order.
    let with_dups = [v6(1, 443), v6(1, 443), v4(1, 443), v6(2, 443), v4(1, 443)];
    assert_eq!(
        interleave_addrs(&with_dups),
        vec![v6(1, 443), v4(1, 443), v6(2, 443)]
    );

    // Each family is capped to `MAX_ADDRS_PER_FAMILY`.
    let mut many = Vec::new();
    for i in 1..=(MAX_ADDRS_PER_FAMILY as u16 + 5) {
        many.push(v6(i, 443));
    }
    for i in 1..=(MAX_ADDRS_PER_FAMILY as u8 + 5) {
        many.push(v4(i, 443));
    }
    let ordered = interleave_addrs(&many);
    assert_eq!(ordered.len(), MAX_ADDRS_PER_FAMILY * 2);
    assert_eq!(
        ordered.iter().filter(|a| a.is_ipv6()).count(),
        MAX_ADDRS_PER_FAMILY
    );
    assert_eq!(
        ordered.iter().filter(|a| a.is_ipv4()).count(),
        MAX_ADDRS_PER_FAMILY
    );
}

#[test]
fn stalled_ipv6_falls_back_to_working_ipv4_within_deadline() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server) = spawn_echo_server();
    let stalled_v6 = v6(1, v4_addr.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let attempts_dial = Arc::clone(&attempts);

    let started = monotonic_now();
    let deadline = Some(started + Duration::from_secs(5));
    let mut stream = connect_addrs_with(
        "updates.example",
        v4_addr.port(),
        &[stalled_v6, v4_addr],
        deadline,
        false,
        DialOptions {
            attempt_delay: CONNECTION_ATTEMPT_DELAY,
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr, timeout| {
            attempts_dial.lock().expect("lock attempts").push(addr);
            if addr == stalled_v6 {
                return Err(gate_dial.wait(timeout));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("IPv4 fallback must succeed while IPv6 is stalled");

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(2),
        "fallback should complete well before the 5 s deadline, took {elapsed:?}"
    );
    assert_eq!(stream.peer_addr().expect("peer addr"), v4_addr);
    assert!(stream.nodelay().expect("nodelay"));
    stream.write_all(&[0x5a]).expect("write");
    let mut echoed = [0u8; 1];
    stream.read_exact(&mut echoed).expect("read");
    assert_eq!(echoed, [0x5a]);

    let tried = attempts.lock().expect("lock attempts").clone();
    assert_eq!(tried, vec![stalled_v6, v4_addr]);

    server.join().expect("join server");
    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn multiple_stalled_ipv6_tries_interleaved_ipv4_before_second_ipv6() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server) = spawn_echo_server();
    let stalled_v6_a = v6(1, v4_addr.port());
    let stalled_v6_b = v6(2, v4_addr.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);
    let first_entered = StallGate::new();
    let first_entered_dial = Arc::clone(&first_entered);
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let attempts_dial = Arc::clone(&attempts);

    let stream = connect_addrs_with(
        "dualstack.example",
        v4_addr.port(),
        &[stalled_v6_a, stalled_v6_b, v4_addr],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        DialOptions {
            attempt_delay: Duration::from_millis(100),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
            if addr == stalled_v6_a {
                attempts_dial.lock().expect("lock attempts").push(addr);
                first_entered_dial.release();
                return Err(gate_dial.wait(timeout));
            }
            let _ = first_entered_dial.wait(Some(Duration::from_secs(2)));
            attempts_dial.lock().expect("lock attempts").push(addr);
            if addr.is_ipv6() {
                return Err(gate_dial.wait(timeout));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("interleaved IPv4 must win before second stalled IPv6");

    assert_eq!(stream.peer_addr().expect("peer addr"), v4_addr);
    let tried = attempts.lock().expect("lock attempts").clone();
    assert!(
        tried.starts_with(&[stalled_v6_a, v4_addr]),
        "expected interleaved IPv4 immediately after first IPv6, got {tried:?}"
    );

    drop(stream);
    server.join().expect("join server");
    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn fast_failure_immediately_starts_next_address_without_waiting_stagger_delay() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server) = spawn_echo_server();
    let refused_v6 = v6(1, v4_addr.port());

    let started = monotonic_now();
    let stream = connect_addrs_with(
        "fastfail.example",
        v4_addr.port(),
        &[refused_v6, v4_addr],
        Some(started + Duration::from_secs(5)),
        false,
        DialOptions {
            attempt_delay: Duration::from_secs(5),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
            if addr == refused_v6 {
                return Err(io::Error::new(
                    io::ErrorKind::ConnectionRefused,
                    "immediate refusal",
                ));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("immediate failure must promote next address without delay");

    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(1),
        "should not wait for 5 s stagger delay after immediate error, took {elapsed:?}"
    );
    assert_eq!(stream.peer_addr().expect("peer addr"), v4_addr);

    drop(stream);
    server.join().expect("join server");
    wait_for_zero(&ACTIVE);
}

#[test]
fn slow_first_address_still_wins_while_second_stalls() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (winner_addr, server) = spawn_echo_server();
    let stalled_second = v4(99, winner_addr.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);
    let second_entered = StallGate::new();
    let second_entered_dial = Arc::clone(&second_entered);
    let second_started = Arc::new(AtomicUsize::new(0));
    let second_started_dial = Arc::clone(&second_started);

    let stream = connect_addrs_with(
        "slowfirst.example",
        winner_addr.port(),
        &[winner_addr, stalled_second],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        DialOptions {
            attempt_delay: Duration::from_millis(20),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
            if addr == winner_addr {
                // Hold the first attempt until the staggered second attempt has entered
                // `dial_clone`, removing any thread-startup wall-clock race.
                let _ = second_entered_dial.wait(Some(Duration::from_secs(2)));
                return TcpStream::connect_timeout(
                    &addr,
                    timeout.unwrap_or(Duration::from_secs(2)),
                );
            }
            second_started_dial.fetch_add(1, Ordering::SeqCst);
            second_entered_dial.release();
            Err(gate_dial.wait(timeout))
        }),
    )
    .expect("in-flight first attempt must remain active and win");

    assert_eq!(stream.peer_addr().expect("peer addr"), winner_addr);
    assert_eq!(
        second_started.load(Ordering::SeqCst),
        1,
        "second address should have launched after stagger delay"
    );

    drop(stream);
    server.join().expect("join server");
    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn tight_deadline_shorter_than_default_delay_still_tries_fallback() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server) = spawn_echo_server();
    let stalled_v6 = v6(1, v4_addr.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);

    // Overall deadline (800 ms) is shorter than `attempt_delay` (2 s); `stagger_delay` splits
    // the remaining time to 400 ms so IPv4 gets a generous window to connect before timeout.
    let stream = connect_addrs_with(
        "tight.example",
        v4_addr.port(),
        &[stalled_v6, v4_addr],
        Some(monotonic_now() + Duration::from_millis(800)),
        false,
        DialOptions {
            attempt_delay: Duration::from_secs(2),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr, timeout| {
            if addr == stalled_v6 {
                return Err(gate_dial.wait(timeout));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("deadline shorter than attempt_delay must split remaining time so IPv4 still runs");

    assert_eq!(stream.peer_addr().expect("peer addr"), v4_addr);
    drop(stream);
    server.join().expect("join server");
    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn all_stalled_addresses_honor_overall_connect_deadline() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);
    let started = monotonic_now();

    let err = connect_addrs_with(
        "blackhole.example",
        443,
        &[v6(1, 443), v4(1, 443)],
        Some(started + Duration::from_millis(120)),
        false,
        DialOptions {
            attempt_delay: Duration::from_millis(30),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |_addr, timeout| Err(gate_dial.wait(timeout))),
    )
    .expect_err("all stalled addresses must time out");

    let elapsed = started.elapsed();
    assert!(matches!(err, Error::Timeout(ref msg) if msg.contains("blackhole.example:443")));
    assert!(
        elapsed < Duration::from_secs(1),
        "timeout should fire promptly at overall deadline, took {elapsed:?}"
    );

    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn all_refused_and_empty_preserve_connect_and_proxy_errors() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let dial = Arc::new(|_addr: SocketAddr, _timeout: Option<Duration>| {
        Err(io::Error::new(io::ErrorKind::ConnectionRefused, "refused"))
    });
    let opts = DialOptions {
        attempt_delay: Duration::from_millis(20),
        global_active: &ACTIVE,
        ..DialOptions::default()
    };

    let empty = connect_addrs_with(
        "empty.example",
        80,
        &[],
        None,
        false,
        opts,
        Arc::clone(&dial),
    )
    .expect_err("empty slice");
    assert!(matches!(empty, Error::Connect(ref msg) if msg.contains("no addresses tried")));

    let direct = connect_addrs_with(
        "origin.example",
        443,
        &[v6(1, 443), v4(1, 443)],
        Some(monotonic_now() + Duration::from_secs(2)),
        false,
        opts,
        Arc::clone(&dial),
    )
    .expect_err("direct refused");
    assert!(matches!(direct, Error::Connect(ref msg) if msg.contains("origin.example:443")));

    let proxy = connect_addrs_with(
        "proxy.example",
        8080,
        &[v6(1, 8080), v4(1, 8080)],
        Some(monotonic_now() + Duration::from_secs(2)),
        true,
        opts,
        dial,
    )
    .expect_err("proxy refused");
    assert!(matches!(proxy, Error::ProxyFailed(ref msg) if msg.contains("proxy.example:8080")));

    wait_for_zero(&ACTIVE);
}

#[test]
fn no_deadline_stalled_first_address_still_falls_back() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server) = spawn_echo_server();
    let stalled_v6 = v6(1, v4_addr.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);

    let stream = connect_addrs_with(
        "nodeadline.example",
        v4_addr.port(),
        &[stalled_v6, v4_addr],
        None,
        false,
        DialOptions {
            attempt_delay: Duration::from_millis(30),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr, timeout| {
            if addr == stalled_v6 {
                return Err(gate_dial.wait(timeout));
            }
            TcpStream::connect(addr)
        }),
    )
    .expect("no-deadline dial must still stagger onto IPv4");

    assert_eq!(stream.peer_addr().expect("peer addr"), v4_addr);
    drop(stream);
    server.join().expect("join server");
    gate.release();
    wait_for_zero(&ACTIVE);
}

#[test]
fn single_address_fast_path_and_saturated_budget_fallback() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let (v4_addr, server1) = spawn_echo_server();

    // Single address skips background threads completely (works with `max_global_threads = 0`).
    let single = connect_addrs_with(
        "literal.example",
        v4_addr.port(),
        &[v4_addr],
        Some(monotonic_now() + Duration::from_secs(2)),
        false,
        DialOptions {
            max_global_threads: 0,
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(|addr: SocketAddr, timeout: Option<Duration>| {
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("single address fast path");
    assert_eq!(single.peer_addr().expect("peer"), v4_addr);
    assert_eq!(ACTIVE.load(Ordering::Acquire), 0);
    drop(single);
    server1.join().expect("join server1");

    // When the global dial thread cap is saturated, synchronous fallback divides the
    // remaining deadline across remaining addresses so IPv4 still gets a turn.
    let (v4_addr2, server2) = spawn_echo_server();
    let stalled_v6 = v6(1, v4_addr2.port());
    let gate = StallGate::new();
    let gate_dial = Arc::clone(&gate);

    let fallback = connect_addrs_with(
        "saturated.example",
        v4_addr2.port(),
        &[stalled_v6, v4_addr2],
        Some(monotonic_now() + Duration::from_millis(200)),
        false,
        DialOptions {
            max_global_threads: 0,
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr, timeout| {
            if addr == stalled_v6 {
                return Err(gate_dial.wait(timeout));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("saturated fallback must slice remaining deadline across addresses");

    assert_eq!(fallback.peer_addr().expect("peer"), v4_addr2);
    drop(fallback);
    server2.join().expect("join server2");
    gate.release();
}

fn accept_within(listener: &TcpListener, limit: Duration) -> TcpStream {
    listener.set_nonblocking(true).expect("set nonblocking");
    let deadline = monotonic_now() + limit;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false).expect("restore blocking");
                return stream;
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                assert!(
                    monotonic_now() < deadline,
                    "timed out waiting for connection on {}",
                    listener.local_addr().expect("local addr")
                );
                thread::sleep(Duration::from_millis(2));
            }
            Err(err) => panic!("accept failed: {err}"),
        }
    }
}

#[test]
fn late_losing_stream_is_dropped_cleanly_and_worker_panic_does_not_hang() {
    static ACTIVE: AtomicUsize = AtomicUsize::new(0);
    let slow_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind slow");
    let slow_addr = slow_listener.local_addr().expect("slow addr");
    let fast_listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind fast");
    let fast_addr = fast_listener.local_addr().expect("fast addr");

    let slow_entered = StallGate::new();
    let release_slow = StallGate::new();
    let slow_entered_dial = Arc::clone(&slow_entered);
    let release_slow_dial = Arc::clone(&release_slow);

    let slow_server = thread::spawn(move || {
        let mut sock = accept_within(&slow_listener, Duration::from_secs(2));
        sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
        let mut buf = [0u8; 1];
        // The losing client socket must be closed promptly so read observes EOF (`Ok(0)`).
        let n = sock.read(&mut buf).expect("read EOF on closed loser");
        assert_eq!(n, 0, "losing connection must be dropped cleanly");
    });
    let fast_server = thread::spawn(move || {
        let mut sock = accept_within(&fast_listener, Duration::from_secs(2));
        sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
        let mut b = [0u8; 1];
        sock.read_exact(&mut b).ok();
    });

    let winner = connect_addrs_with(
        "race.example",
        fast_addr.port(),
        &[slow_addr, fast_addr],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        DialOptions {
            attempt_delay: Duration::from_millis(20),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
            if addr == slow_addr {
                // Signal that the slow worker passed the pre-dial `done` check, then hold
                // until after `fast_addr` wins so the losing connect always lands late.
                slow_entered_dial.release();
                let _ = release_slow_dial.wait(Some(Duration::from_secs(2)));
            } else {
                // Ensure the slow worker has entered its dial closure before winning.
                let _ = slow_entered_dial.wait(Some(Duration::from_secs(2)));
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("fast address wins");
    assert_eq!(winner.peer_addr().expect("peer"), fast_addr);
    drop(winner);
    release_slow.release();
    fast_server.join().expect("join fast");
    slow_server.join().expect("join slow");
    wait_for_zero(&ACTIVE);

    // A panicking dial worker must release its permit and report failure so the next address runs.
    let (v4_addr, server) = spawn_echo_server();
    let bad_v6 = v6(1, v4_addr.port());
    let recovered = connect_addrs_with(
        "panic.example",
        v4_addr.port(),
        &[bad_v6, v4_addr],
        Some(monotonic_now() + Duration::from_secs(5)),
        false,
        DialOptions {
            attempt_delay: Duration::from_secs(5),
            global_active: &ACTIVE,
            ..DialOptions::default()
        },
        Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
            if addr == bad_v6 {
                panic!("simulated worker panic");
            }
            TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
        }),
    )
    .expect("next address must still run after worker panic");
    assert_eq!(recovered.peer_addr().expect("peer"), v4_addr);
    drop(recovered);
    server.join().expect("join server");
    wait_for_zero(&ACTIVE);
}

#[test]
fn concurrent_and_last_permit_dual_stack_dials_do_not_starve_ipv4() {
    // 1. `max_global_threads == 1` must take the fair-slice sync fallback instead of spending
    //    the single permit on stalled IPv6 and starving IPv4.
    {
        static ACTIVE_ONE: AtomicUsize = AtomicUsize::new(0);
        let (v4_addr, server) = spawn_echo_server();
        let stalled_v6 = v6(1, v4_addr.port());
        let gate = StallGate::new();
        let gate_dial = Arc::clone(&gate);

        let stream = connect_addrs_with(
            "cap-one.example",
            v4_addr.port(),
            &[stalled_v6, v4_addr],
            Some(monotonic_now() + Duration::from_millis(400)),
            false,
            DialOptions {
                attempt_delay: Duration::from_millis(20),
                max_global_threads: 1,
                global_active: &ACTIVE_ONE,
                ..DialOptions::default()
            },
            Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
                if addr == stalled_v6 {
                    return Err(gate_dial.wait(timeout));
                }
                TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
            }),
        )
        .expect("max_global_threads=1 must still fall back to IPv4");
        assert_eq!(stream.peer_addr().expect("peer"), v4_addr);
        assert_eq!(ACTIVE_ONE.load(Ordering::Acquire), 0);
        drop(stream);
        server.join().expect("join server");
        gate.release();
    }

    // 2. When only 1 global permit remains free (`active == max - 1`), acquiring a pair fails
    //    cleanly and falls back to `connect_sync_slice` so IPv4 still runs within the deadline.
    {
        static ACTIVE_LAST: AtomicUsize = AtomicUsize::new(3);
        let (v4_addr, server) = spawn_echo_server();
        let stalled_v6 = v6(1, v4_addr.port());
        let gate = StallGate::new();
        let gate_dial = Arc::clone(&gate);

        let stream = connect_addrs_with(
            "last-permit.example",
            v4_addr.port(),
            &[stalled_v6, v4_addr],
            Some(monotonic_now() + Duration::from_millis(400)),
            false,
            DialOptions {
                attempt_delay: Duration::from_millis(20),
                max_global_threads: 4,
                global_active: &ACTIVE_LAST,
                ..DialOptions::default()
            },
            Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
                if addr == stalled_v6 {
                    return Err(gate_dial.wait(timeout));
                }
                TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
            }),
        )
        .expect("single remaining global permit must not starve IPv4");
        assert_eq!(stream.peer_addr().expect("peer"), v4_addr);
        assert_eq!(ACTIVE_LAST.load(Ordering::Acquire), 3);
        drop(stream);
        server.join().expect("join server");
        gate.release();
    }

    // 3. `max_global_threads` concurrent dual-stack callers starting simultaneously against
    //    `[stalled_v6, working_v4]` must all succeed on IPv4 without self-starving.
    {
        const CAP: usize = 8;
        static ACTIVE_BURST: AtomicUsize = AtomicUsize::new(0);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).expect("bind burst");
        let v4_addr = listener.local_addr().expect("burst addr");
        let stalled_v6 = v6(1, v4_addr.port());
        let gate = StallGate::new();
        let barrier = Arc::new(Barrier::new(CAP));

        let server = thread::spawn(move || {
            for _ in 0..CAP {
                let mut sock = accept_within(&listener, Duration::from_secs(5));
                sock.set_read_timeout(Some(Duration::from_secs(2))).ok();
                let mut b = [0u8; 1];
                sock.read_exact(&mut b).ok();
            }
        });

        let mut handles = Vec::with_capacity(CAP);
        for _ in 0..CAP {
            let gate_c = Arc::clone(&gate);
            let barrier_c = Arc::clone(&barrier);
            handles.push(thread::spawn(move || {
                barrier_c.wait();
                let stream = connect_addrs_with(
                    "burst.example",
                    v4_addr.port(),
                    &[stalled_v6, v4_addr],
                    Some(monotonic_now() + Duration::from_millis(1200)),
                    false,
                    DialOptions {
                        attempt_delay: Duration::from_millis(30),
                        max_global_threads: CAP,
                        global_active: &ACTIVE_BURST,
                        ..DialOptions::default()
                    },
                    Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
                        assert!(
                            ACTIVE_BURST.load(Ordering::Acquire) <= CAP,
                            "active dial threads exceeded global cap"
                        );
                        if addr == stalled_v6 {
                            return Err(gate_c.wait(timeout));
                        }
                        TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
                    }),
                )
                .expect("every concurrent dual-stack caller must fall back to IPv4");
                assert_eq!(stream.peer_addr().expect("peer"), v4_addr);
                drop(stream);
            }));
        }

        for handle in handles {
            handle.join().expect("caller thread");
        }
        server.join().expect("join burst server");
        gate.release();
        wait_for_zero(&ACTIVE_BURST);
    }

    // 4. Fast-failing workers recycle their permits back to the coordinator so later
    //    addresses in the same dial succeed even at `max_global_threads == 2`.
    {
        static ACTIVE_RECYCLE: AtomicUsize = AtomicUsize::new(0);
        let (v4_ok, server) = spawn_echo_server();
        let refused_v6 = v6(1, v4_ok.port());
        let refused_v4 = v4(1, v4_ok.port());
        let stalled_v6 = v6(2, v4_ok.port());
        let gate = StallGate::new();
        let gate_dial = Arc::clone(&gate);

        let stream = connect_addrs_with(
            "recycle.example",
            v4_ok.port(),
            &[refused_v6, stalled_v6, refused_v4, v4_ok],
            Some(monotonic_now() + Duration::from_secs(5)),
            false,
            DialOptions {
                attempt_delay: Duration::from_millis(30),
                max_global_threads: 2,
                global_active: &ACTIVE_RECYCLE,
                ..DialOptions::default()
            },
            Arc::new(move |addr: SocketAddr, timeout: Option<Duration>| {
                if addr == refused_v6 || addr == refused_v4 {
                    return Err(io::Error::new(
                        io::ErrorKind::ConnectionRefused,
                        "fast fail",
                    ));
                }
                if addr == stalled_v6 {
                    return Err(gate_dial.wait(timeout));
                }
                TcpStream::connect_timeout(&addr, timeout.unwrap_or(Duration::from_secs(2)))
            }),
        )
        .expect("recycled permits must reach later working IPv4 under cap=2");
        assert_eq!(stream.peer_addr().expect("peer"), v4_ok);
        drop(stream);
        server.join().expect("join server");
        gate.release();
        wait_for_zero(&ACTIVE_RECYCLE);
    }
}
