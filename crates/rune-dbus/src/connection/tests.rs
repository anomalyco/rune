//! Concurrency regression tests for per-waiter wakeups on a shared [`Connection`].

use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier};
use std::thread;
use std::time::Duration;

use super::Connection;
use crate::{EncodedBody, Error, MatchRule, Message};

fn read_wire_message(sock: &mut UnixStream) -> Option<Message> {
    let mut prefix = [0u8; 16];
    sock.read_exact(&mut prefix).ok()?;
    let (_, total) = Message::parse_frame_lengths(&prefix).ok()?;
    let mut buf = vec![0u8; total];
    buf[..16].copy_from_slice(&prefix);
    if total > 16 {
        sock.read_exact(&mut buf[16..]).ok()?;
    }
    Message::from_wire(&buf, Vec::new(), false).ok()
}

#[test]
fn concurrent_callers_receive_own_replies_without_lost_wakeup() {
    const CALLERS: usize = 4;
    const ROUNDS: usize = 300;

    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, false).unwrap();

    // Keep one unrelated call pending across every round so it repeatedly wakes on socket
    // readability, clears its own wakeup, and sleeps again. Each round's Echo replies are
    // written together in reverse order, then the server stays silent until the next round.
    let server = thread::spawn(move || {
        let mut sock = server_sock;
        let mut hold_serial: Option<u32> = None;
        let mut next_reply_serial: u32 = 1;

        for _ in 0..ROUNDS {
            let mut batch: Vec<(u32, u32)> = Vec::with_capacity(CALLERS);
            while batch.len() < CALLERS || hold_serial.is_none() {
                let Some(msg) = read_wire_message(&mut sock) else {
                    return sock;
                };
                match msg.header.member.as_deref() {
                    Some("Hold") => hold_serial = Some(msg.header.serial),
                    Some("Echo") => {
                        let tag: u32 = msg.decode_body().unwrap();
                        batch.push((msg.header.serial, tag));
                    }
                    other => panic!("unexpected member: {other:?}"),
                }
            }

            let mut wire = Vec::new();
            for (call_serial, tag) in batch.into_iter().rev() {
                let body = EncodedBody::encode(&(tag,)).unwrap();
                let reply = Message::method_return_encoded(next_reply_serial, call_serial, None, body);
                next_reply_serial += 1;
                wire.extend_from_slice(&reply.to_wire_bytes().unwrap());
            }
            if sock.write_all(&wire).is_err() {
                return sock;
            }
        }

        if let Some(serial) = hold_serial {
            let body = EncodedBody::encode(&(true,)).unwrap();
            let reply = Message::method_return_encoded(next_reply_serial, serial, None, body);
            drop(sock.write_all(&reply.to_wire_bytes().unwrap()));
        }
        sock
    });

    let hold_client = client.clone();
    let hold_thread = thread::spawn(move || {
        hold_client.call::<_, bool>(
            None,
            "/test",
            Some("dev.rune.Concurrent"),
            "Hold",
            &(),
            Duration::from_secs(15),
        )
    });

    let workers: Vec<_> = (0..CALLERS)
        .map(|worker| {
            let conn = client.clone();
            thread::spawn(move || -> crate::Result<()> {
                for round in 0..ROUNDS {
                    let tag = (worker * 10_000 + round) as u32;
                    let got: u32 = conn.call(
                        None,
                        "/test",
                        Some("dev.rune.Concurrent"),
                        "Echo",
                        &(tag,),
                        Duration::from_secs(5),
                    )?;
                    assert_eq!(got, tag);
                }
                Ok(())
            })
        })
        .collect();

    let worker_results: Vec<_> = workers.into_iter().map(|h| h.join().unwrap()).collect();
    let hold_result = hold_thread.join().unwrap();
    client.close();
    drop(server.join().unwrap());

    for res in worker_results {
        res.unwrap();
    }
    assert!(hold_result.unwrap());
}

#[test]
fn wait_signal_wakes_when_concurrent_call_drains_socket() {
    const ROUNDS: u32 = 100;

    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, false).unwrap();
    let sub = client
        .subscribe(
            MatchRule::signal().interface("dev.rune.Concurrent").member("Tick"),
            Duration::from_secs(1),
        )
        .unwrap();

    let server = thread::spawn(move || {
        let mut sock = server_sock;
        let mut next_serial: u32 = 1;
        for _ in 0..ROUNDS {
            let Some(call) = read_wire_message(&mut sock) else {
                return sock;
            };
            let seq: u32 = call.decode_body().unwrap();
            let sig = Message::signal(
                next_serial,
                None,
                "/test",
                "dev.rune.Concurrent",
                "Tick",
                &(seq,),
            )
            .unwrap();
            next_serial += 1;
            let body = EncodedBody::encode(&(seq,)).unwrap();
            let reply = Message::method_return_encoded(next_serial, call.header.serial, None, body);
            next_serial += 1;

            let mut wire = sig.to_wire_bytes().unwrap();
            wire.extend_from_slice(&reply.to_wire_bytes().unwrap());
            if sock.write_all(&wire).is_err() {
                return sock;
            }
        }
        sock
    });

    let barrier = Arc::new(Barrier::new(2));
    let failed = Arc::new(AtomicBool::new(false));

    let sub_conn = client.clone();
    let sub_barrier = Arc::clone(&barrier);
    let sub_failed = Arc::clone(&failed);
    let sub_thread = thread::spawn(move || -> crate::Result<()> {
        let mut outcome = Ok(());
        for seq in 0..ROUNDS {
            let res = sub_conn.wait_signal(sub, Some(Duration::from_secs(5)), None);
            match res {
                Ok(msg) => assert_eq!(msg.decode_body::<u32>().unwrap(), seq),
                Err(err) => {
                    sub_failed.store(true, Ordering::Release);
                    outcome = Err(err);
                }
            }
            sub_barrier.wait();
            if sub_failed.load(Ordering::Acquire) {
                break;
            }
        }
        outcome
    });

    let call_conn = client.clone();
    let call_thread = thread::spawn(move || -> crate::Result<()> {
        let mut outcome = Ok(());
        for seq in 0..ROUNDS {
            let res: crate::Result<u32> = call_conn.call(
                None,
                "/test",
                Some("dev.rune.Concurrent"),
                "Ping",
                &(seq,),
                Duration::from_secs(5),
            );
            match res {
                Ok(got) => assert_eq!(got, seq),
                Err(err) => {
                    failed.store(true, Ordering::Release);
                    outcome = Err(err);
                }
            }
            barrier.wait();
            if failed.load(Ordering::Acquire) {
                break;
            }
        }
        outcome
    });

    let sub_res = sub_thread.join().unwrap();
    let call_res = call_thread.join().unwrap();
    client.close();
    drop(server.join().unwrap());

    sub_res.unwrap();
    call_res.unwrap();
}

#[test]
fn close_wakes_sleeping_call_and_signal_waiter_and_clears_registrations() {
    let (client_sock, _server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, false).unwrap();
    let sub = client
        .subscribe(
            MatchRule::signal().interface("dev.rune.Concurrent").member("Never"),
            Duration::from_secs(1),
        )
        .unwrap();

    let call_conn = client.clone();
    let call_thread = thread::spawn(move || {
        call_conn.call::<_, ()>(
            None,
            "/test",
            Some("dev.rune.Concurrent"),
            "Never",
            &(),
            Duration::from_secs(5),
        )
    });

    let sig_conn = client.clone();
    let sig_thread = thread::spawn(move || {
        sig_conn.wait_signal(sub, Some(Duration::from_secs(5)), None)
    });

    for _ in 0..500 {
        let both_armed = {
            let reader = client.inner.reader.lock().unwrap();
            let call_armed = reader.in_flight.values().any(Option::is_some);
            let sig_armed = reader
                .subscriptions
                .get(&sub.0)
                .is_some_and(|entry| !entry.waiters.is_empty());
            call_armed && sig_armed
        };
        if both_armed {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }

    client.close();

    let call_err = call_thread.join().unwrap().unwrap_err();
    let sig_err = sig_thread.join().unwrap().unwrap_err();
    assert!(matches!(call_err, Error::Io(_)), "expected Io error, got {call_err:?}");
    assert!(matches!(sig_err, Error::Io(_)), "expected Io error, got {sig_err:?}");

    let reader = client.inner.reader.lock().unwrap();
    assert!(reader.in_flight.is_empty());
    assert!(reader.subscriptions.get(&sub.0).unwrap().waiters.is_empty());
}
