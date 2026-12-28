//! Unit tests for Unix `IoPollState` and `UnixIoRegistry` multiplexing.

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::sync::Arc;
use std::time::Duration;

use crate::io_source::{IoInterest, IoReadiness, IoSourceEvent};
use crate::unix::io_source::{IoPollState, interest_to_events, revents_to_readiness};
use crate::unix::poll_loop::WakePipe;

fn make_state() -> (WakePipe, Arc<WakePipe>, IoPollState) {
    let display = WakePipe::new().expect("display pipe");
    let wake = Arc::new(WakePipe::new().expect("wake pipe"));
    let io = IoPollState::new(Arc::clone(&wake));
    (display, wake, io)
}

fn drain_all(io: &mut IoPollState) -> Vec<IoSourceEvent> {
    let mut out = Vec::new();
    io.drain_ready(|ev| out.push(ev));
    out
}

#[test]
fn interest_and_revents_bitmask_conversions() {
    assert_eq!(interest_to_events(IoInterest::NONE), 0);
    assert_eq!(interest_to_events(IoInterest::READ), libc::POLLIN);
    assert_eq!(interest_to_events(IoInterest::WRITE), libc::POLLOUT);
    assert_eq!(interest_to_events(IoInterest::READ_WRITE), libc::POLLIN | libc::POLLOUT);

    assert_eq!(revents_to_readiness(0), IoReadiness::EMPTY);
    let r = revents_to_readiness(libc::POLLIN | libc::POLLHUP);
    assert!(r.is_readable());
    assert!(r.is_hangup());
    assert!(!r.is_writable());
    assert!(!r.is_error());
    assert!(r.is_closed_or_error());

    let w = revents_to_readiness(libc::POLLOUT);
    assert!(w.is_writable());
    assert!(!w.is_closed_or_error());

    assert!(revents_to_readiness(libc::POLLERR).is_error());
    assert!(revents_to_readiness(libc::POLLNVAL).is_error());
    assert!(revents_to_readiness(libc::POLLNVAL).is_closed_or_error());
}

#[test]
fn readable_writable_pause_and_remove() {
    let (display, wake, mut io) = make_state();
    let reg = io.registry();
    let (mut rx, mut tx) = std::io::pipe().expect("pipe");

    let rx_id = reg.register_fd(rx.as_fd(), IoInterest::READ).expect("register rx");
    let tx_id = reg.register_fd(tx.as_fd(), IoInterest::WRITE).expect("register tx");
    assert!(reg.is_active(rx_id));
    assert!(reg.is_active(tx_id));
    wake.drain();

    // Empty pipe: tx is immediately writable, rx is not readable.
    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::ZERO)).expect("poll 1");
    let events = drain_all(&mut io);
    assert_eq!(events, [IoSourceEvent { id: tx_id, readiness: IoReadiness::WRITABLE }]);

    // Pausing tx stops level-triggered writable wakeups and lets poll sleep until timeout.
    assert!(reg.set_interest(tx_id, IoInterest::NONE));
    wake.drain();
    let wait = Duration::from_millis(10);
    let t0 = rune_core::time::now();
    io.poll(display.read_fd(), wake.read_fd(), None, Some(wait)).expect("poll idle");
    let elapsed = rune_core::time::now().saturating_duration_since(t0);
    assert!(drain_all(&mut io).is_empty());
    assert!(elapsed >= wait, "idle poll returned early: {elapsed:?} < {wait:?}");

    // Writing to tx makes rx readable.
    tx.write_all(b"hi").expect("write");
    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::from_millis(50)))
        .expect("poll readable");
    let events = drain_all(&mut io);
    assert_eq!(events, [IoSourceEvent { id: rx_id, readiness: IoReadiness::READABLE }]);

    // Removing rx stops notifications even while bytes remain unread.
    assert!(reg.remove(rx_id));
    assert!(!reg.is_active(rx_id));
    assert!(!reg.remove(rx_id));
    assert!(!reg.set_interest(rx_id, IoInterest::READ));
    wake.drain();
    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::ZERO)).expect("poll removed");
    assert!(drain_all(&mut io).is_empty());

    let mut buf = [0u8; 2];
    rx.read_exact(&mut buf).expect("read remaining bytes");
    assert_eq!(&buf, b"hi");
}

#[test]
fn hangup_and_error_auto_unregister_without_spinning() {
    let (display, wake, mut io) = make_state();
    let reg = io.registry();

    // Closing the write end triggers HANGUP on the read end and auto-unregisters it.
    let (rx, tx) = std::io::pipe().expect("pipe 1");
    let rx_id = reg.register_fd(rx.as_fd(), IoInterest::READ).expect("register rx");
    wake.drain();
    drop(tx);

    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::from_millis(50)))
        .expect("poll hup");
    let events = drain_all(&mut io);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, rx_id);
    assert!(events[0].readiness.is_hangup());
    assert!(!reg.is_active(rx_id), "hung-up source must auto-unregister");

    // Subsequent poll must not re-report the hung-up descriptor.
    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::ZERO))
        .expect("poll after hup");
    assert!(drain_all(&mut io).is_empty());
    drop(rx);

    // Closing the read end triggers ERROR (on Linux) / closed-or-error on the write end.
    let (rx2, tx2) = std::io::pipe().expect("pipe 2");
    let tx_id = reg.register_fd(tx2.as_fd(), IoInterest::WRITE).expect("register tx2");
    wake.drain();
    drop(rx2);

    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::from_millis(50)))
        .expect("poll err");
    let events = drain_all(&mut io);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].id, tx_id);
    assert!(events[0].readiness.is_closed_or_error());
    #[cfg(target_os = "linux")]
    assert!(events[0].readiness.is_error());
    assert!(!reg.is_active(tx_id), "errored source must auto-unregister");
    drop(tx2);
}

#[test]
fn duplicated_fd_survives_caller_close_and_registry_close_rejects_new() {
    let (display, wake, mut io) = make_state();
    let reg = io.registry();
    let (rx, mut tx) = std::io::pipe().expect("pipe");
    let rx_id = reg.register_fd(rx.as_fd(), IoInterest::READ).expect("register rx");
    drop(rx);
    wake.drain();

    tx.write_all(b"x").expect("write to dup-backed pipe");
    io.poll(display.read_fd(), wake.read_fd(), None, Some(Duration::from_millis(50)))
        .expect("poll dup");
    let events = drain_all(&mut io);
    assert_eq!(events, [IoSourceEvent { id: rx_id, readiness: IoReadiness::READABLE }]);

    reg.close();
    assert!(!reg.is_active(rx_id));
    let (rx2, _tx2) = std::io::pipe().expect("pipe 2");
    assert!(reg.register_fd(rx2.as_fd(), IoInterest::READ).is_err());
}

#[test]
fn cross_thread_register_wakes_sleeping_poll() {
    let (display, wake, mut io) = make_state();
    let reg = io.registry();
    let (rx, _tx) = std::io::pipe().expect("pipe");

    let reg_bg = reg.clone();
    let worker = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(15));
        reg_bg.register_fd(rx.as_fd(), IoInterest::READ).expect("bg register")
    });

    let t0 = rune_core::time::now();
    let ready = io
        .poll(display.read_fd(), wake.read_fd(), None, Some(Duration::from_secs(2)))
        .expect("poll wake");
    let elapsed = rune_core::time::now().saturating_duration_since(t0);
    let id = worker.join().expect("join");

    assert!(ready.wake_readable);
    assert!(elapsed < Duration::from_secs(1), "poll did not wake promptly: {elapsed:?}");
    assert!(reg.is_active(id));
}
