//! Desktop-Unix transport tests: address parsing, SASL state machine, live `UnixStream::pair()`
//! SASL + `SCM_RIGHTS` FD round-trip, re-entrant `ObjectServer` dispatch during `Connection::call`,
//! `WakeChannel` + `poll_until`, and cancellation/timeouts.

use std::io::{Read, Write};
use std::os::fd::{AsFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use std::sync::atomic::{AtomicI32, Ordering};
use std::thread;
use std::time::Duration;

use rune_core::time::now;

use crate::address::{Address, Transport};
use crate::auth::{self, AuthEffect, AuthState};
use crate::{
    CallContext, Connection, DbusDecode, Decoder, EncodedBody, Error, Fd, Interface, MatchRule,
    Message, MessageType, MethodError, ObjectPath, PollSource, TryRecv, Value, VarDict, Wakeup,
    dbus_properties, poll_until, wake_channel,
};

#[test]
fn address_parser_handles_multiple_entries_and_percent_escapes() {
    let addr = Address::parse(
        "autolaunch:;unix:path=/tmp/my%20bus/sock%2C1,guid=abc;unix:path=/run/user/1000/bus",
    )
    .unwrap();
    assert_eq!(
        addr.entries(),
        &[
            Transport::UnixPath("/tmp/my bus/sock,1".into()),
            Transport::UnixPath("/run/user/1000/bus".into()),
        ]
    );

    #[cfg(target_os = "linux")]
    {
        let abs = Address::parse("unix:abstract=/tmp/dbus-AbCdEf,guid=1234").unwrap();
        assert_eq!(abs.entries(), &[Transport::UnixAbstract(b"/tmp/dbus-AbCdEf".to_vec())]);
    }

    assert!(Address::parse("tcp:host=127.0.0.1,port=1234").is_err());
    assert!(Address::parse("unix:path=/bad%2").is_err());
}

#[test]
fn sasl_state_machine_transitions_direct_and_container_fallback() {
    assert_eq!(auth::encode_uid_hex(1000), "31303030");
    assert_eq!(auth::encode_uid_hex(0), "30");

    // Direct EXTERNAL + AGREE_UNIX_FD.
    let mut st = AuthState::SentExternalWithUid;
    assert_eq!(auth::step(&mut st, "OK deadbeef\r\n"), AuthEffect::Send("NEGOTIATE_UNIX_FD\r\n"));
    assert_eq!(
        auth::step(&mut st, "AGREE_UNIX_FD\r\n"),
        AuthEffect::SendAndDone { send: "BEGIN\r\n", guid: "deadbeef".into(), unix_fd: true }
    );

    // Container fallback: REJECTED -> AUTH EXTERNAL -> DATA -> DATA -> OK -> ERROR (no unix fd).
    let mut st = AuthState::SentExternalWithUid;
    assert_eq!(auth::step(&mut st, "REJECTED EXTERNAL\r\n"), AuthEffect::Send("AUTH EXTERNAL\r\n"));
    assert_eq!(auth::step(&mut st, "DATA\r\n"), AuthEffect::Send("DATA\r\n"));
    assert_eq!(auth::step(&mut st, "OK cafe\r\n"), AuthEffect::Send("NEGOTIATE_UNIX_FD\r\n"));
    assert_eq!(
        auth::step(&mut st, "ERROR not supported\r\n"),
        AuthEffect::SendAndDone { send: "BEGIN\r\n", guid: "cafe".into(), unix_fd: false }
    );
}

#[test]
fn sasl_handshake_over_socketpair_does_not_overread_binary_frame() {
    for reject_first in [false, true] {
        let (client_sock, server_sock) = UnixStream::pair().unwrap();
        client_sock.set_nonblocking(true).unwrap();
        server_sock.set_nonblocking(true).unwrap();

        let server_thread = thread::spawn(move || {
            let dl = now() + Duration::from_secs(2);
            let unix_fd = auth::accept_test_auth(server_sock.as_fd(), true, reject_first, dl).unwrap();
            assert!(unix_fd);
            let conn = Connection::from_test_stream(server_sock, None, unix_fd).unwrap();
            conn.emit_signal(None, "/test", "dev.rune.Test", "Ready", &("hello", 7u32))
                .unwrap();
            // Keep stream alive until client reads the signal.
            thread::sleep(Duration::from_millis(80));
        });

        let dl = now() + Duration::from_secs(2);
        let res = auth::authenticate(client_sock.as_fd(), 1000, Some(dl)).unwrap();
        assert!(res.unix_fd);
        let client = Connection::from_test_stream(client_sock, None, res.unix_fd).unwrap();
        let sub = client
            .subscribe(MatchRule::signal().interface("dev.rune.Test").member("Ready"), Duration::from_secs(1))
            .unwrap();
        let sig = client.wait_signal(sub, Some(Duration::from_secs(2)), None).unwrap();
        let (label, n): (String, u32) = sig.decode_body().unwrap();
        assert_eq!(label, "hello");
        assert_eq!(n, 7);
        server_thread.join().unwrap();
    }
}

struct FakeAppIface {
    app_id: Arc<AtomicI32>,
}

impl Interface for FakeAppIface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Application"
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        _args: &mut Decoder<'_>,
    ) -> core::result::Result<EncodedBody, MethodError> {
        Err(MethodError::unknown_method(member))
    }

    dbus_properties!(
        self,
        get: {
            "ToolkitName": "s" => Ok::<_, MethodError>("rune"),
            "Id": "i" => Ok::<_, MethodError>(self.app_id.load(Ordering::Acquire)),
            "BrokenProp": "s" => Err::<String, _>(MethodError::not_supported("skipped in GetAll")),
        },
        set: {
            "Id": Value::I32(id) => {
                self.app_id.store(id, Ordering::Release);
                Ok(())
            },
        }
    );
}

struct FakeSocketIface;

impl Interface for FakeSocketIface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Socket"
    }

    fn call(
        &self,
        ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> core::result::Result<EncodedBody, MethodError> {
        match member {
            "Embed" => {
                let (plug_bus, plug_path): (String, ObjectPath) =
                    <(String, ObjectPath)>::decode(args)?;
                // Re-entrant callback into caller BEFORE returning Embed reply (exact AT-SPI2 flow).
                ctx.conn
                    .set_property(
                        &plug_bus,
                        plug_path.as_str(),
                        "org.a11y.atspi.Application",
                        "Id",
                        Value::I32(42),
                        Duration::from_secs(2),
                    )
                    .map_err(|e| MethodError::failed(e.to_string()))?;
                let desktop = (":1.1", ObjectPath::from_static("/org/a11y/atspi/accessible/root"));
                Ok(EncodedBody::encode(&(desktop,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

#[test]
fn reentrant_socket_embed_dispatches_properties_set_without_deadlock() {
    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    let server = Connection::from_test_stream(server_sock, None, true).unwrap();

    let app_id = Arc::new(AtomicI32::new(-1));
    assert!(client.serve_at(
        "/org/a11y/atspi/accessible/root",
        FakeAppIface { app_id: Arc::clone(&app_id) },
    ));
    assert!(server.serve_at("/org/a11y/atspi/accessible/root", FakeSocketIface));

    let server_stop = Arc::new(Wakeup::new().unwrap());
    let server_stop_bg = Arc::clone(&server_stop);
    let server_bg = server.clone();
    let handle = thread::spawn(move || {
        loop {
            let mut sources = [
                PollSource::read(server_bg.as_fd()),
                PollSource::read(server_stop_bg.as_fd()),
            ];
            if poll_until(&mut sources, Some(now() + Duration::from_secs(3))).is_err() {
                break;
            }
            if sources[1].is_readable() {
                break;
            }
            if sources[0].is_readable() && server_bg.pump_incoming().is_err() {
                break;
            }
        }
    });

    // 1. Re-entrant Socket.Embed -> Properties.Set("Id", 42) -> Embed reply!
    let plug = (":1.9", ObjectPath::from_static("/org/a11y/atspi/accessible/root"));
    let ((desktop_bus, desktop_path),): ((String, ObjectPath),) = client
        .call(
            None,
            "/org/a11y/atspi/accessible/root",
            Some("org.a11y.atspi.Socket"),
            "Embed",
            &(plug,),
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(desktop_bus, ":1.1");
    assert_eq!(desktop_path.as_str(), "/org/a11y/atspi/accessible/root");
    assert_eq!(app_id.load(Ordering::Acquire), 42);

    // 2. Built-in Peer.Ping and Introspectable.Introspect (root + intermediate parent prefix).
    client
        .call::<_, ()>(
            None,
            "/org/a11y/atspi/accessible/root",
            Some("org.freedesktop.DBus.Peer"),
            "Ping",
            &(),
            Duration::from_secs(2),
        )
        .unwrap();
    let root_xml: String = client
        .call(
            None,
            "/",
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(root_xml.contains("<node name=\"org\"/>"), "root xml: {root_xml}");

    // 3. Properties.GetAll skips Err(NotSupported) property cleanly.
    server.serve_at("/test/app", FakeAppIface { app_id: Arc::clone(&app_id) });
    let all: VarDict = client
        .call(
            None,
            "/test/app",
            Some("org.freedesktop.DBus.Properties"),
            "GetAll",
            &("org.a11y.atspi.Application",),
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(all.get("ToolkitName").and_then(Value::as_str), Some("rune"));
    assert_eq!(all.get("Id").and_then(Value::as_i32), Some(42));
    assert!(!all.contains_key("BrokenProp"));

    server_stop.wake();
    handle.join().unwrap();
}

struct FdEchoIface;

impl Interface for FdEchoIface {
    fn name(&self) -> &'static str {
        "dev.rune.FdEcho"
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> core::result::Result<EncodedBody, MethodError> {
        if member == "EchoFd" {
            let received: OwnedFd = OwnedFd::decode(args)?;
            let mut stream = UnixStream::from(received);
            stream.write_all(b"pong-over-scm-rights").map_err(|e| MethodError::failed(e.to_string()))?;
            let owned_back: OwnedFd = stream.into();
            Ok(EncodedBody::encode(&(Fd::from(owned_back),))?)
        } else {
            Err(MethodError::unknown_method(member))
        }
    }
}

#[test]
fn scm_rights_bidirectional_fd_passing_over_unix_socket() {
    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    let server = Connection::from_test_stream(server_sock, None, true).unwrap();
    server.serve_at("/fd", FdEchoIface);

    let stop = Arc::new(Wakeup::new().unwrap());
    let stop_bg = Arc::clone(&stop);
    let server_bg = server.clone();
    let handle = thread::spawn(move || {
        loop {
            let mut sources = [
                PollSource::read(server_bg.as_fd()),
                PollSource::read(stop_bg.as_fd()),
            ];
            if poll_until(&mut sources, Some(now() + Duration::from_secs(3))).is_err() {
                break;
            }
            if sources[1].is_readable() {
                break;
            }
            if sources[0].is_readable() && server_bg.pump_incoming().is_err() {
                break;
            }
        }
    });

    let (mut local_end, remote_end) = UnixStream::pair().unwrap();
    let fd_arg = Fd::from(OwnedFd::from(remote_end));
    let echoed_fd: OwnedFd = client
        .call(None, "/fd", Some("dev.rune.FdEcho"), "EchoFd", &(fd_arg,), Duration::from_secs(2))
        .unwrap();

    let mut buf = [0u8; 32];
    let n = local_end.read(&mut buf).unwrap();
    assert_eq!(&buf[..n], b"pong-over-scm-rights");

    // Verify the echoed FD is also live and connected to the same socketpair.
    let mut echoed_stream = UnixStream::from(echoed_fd);
    echoed_stream.write_all(b"!").unwrap();
    let n2 = local_end.read(&mut buf).unwrap();
    assert_eq!(&buf[..n2], b"!");

    stop.wake();
    handle.join().unwrap();
}

#[test]
fn wake_channel_and_call_cancel_fd_wake_poll_immediately() {
    let (tx, rx) = wake_channel::<u32>().unwrap();
    let tx2 = tx.clone();
    let t = thread::spawn(move || {
        thread::sleep(Duration::from_millis(20));
        tx2.send(10).unwrap();
        tx2.send(20).unwrap();
    });

    let mut sources = [PollSource::read(rx.as_fd())];
    let mut got = Vec::new();
    while got.len() < 2 {
        assert!(poll_until(&mut sources, Some(now() + Duration::from_secs(2))).unwrap());
        rx.clear_wakeup();
        while let TryRecv::Item(v) = rx.try_recv() {
            got.push(v);
        }
    }
    assert_eq!(got, vec![10, 20]);
    t.join().unwrap();
    rx.clear_wakeup();
    assert_eq!(rx.try_recv(), TryRecv::Empty);
    // Dropping the last sender wakes poll immediately and reports Closed.
    let drop_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(15));
        drop(tx);
    });
    assert!(poll_until(&mut sources, Some(now() + Duration::from_secs(2))).unwrap());
    rx.clear_wakeup();
    assert_eq!(rx.try_recv(), TryRecv::Closed);
    drop_thread.join().unwrap();

    // Call cancellation via cancel_fd returns Error::Cancelled without waiting for timeout.
    let (client_sock, _idle_server) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    let cancel = Arc::new(Wakeup::new().unwrap());
    let cancel_bg = Arc::clone(&cancel);
    let cancel_thread = thread::spawn(move || {
        thread::sleep(Duration::from_millis(25));
        cancel_bg.wake();
    });
    let err = client
        .call_with_options::<_, ()>(
            None,
            "/never",
            Some("dev.rune.Never"),
            "Hang",
            &(),
            Duration::from_secs(5),
            Some(cancel.as_fd()),
            false,
        )
        .unwrap_err();
    assert!(matches!(err, Error::Cancelled), "expected Cancelled, got {err:?}");
    cancel_thread.join().unwrap();
}

#[test]
fn live_session_bus_hello_names_signals_and_object_server_if_available() {
    let Ok(server_conn) = Connection::session() else {
        return;
    };
    let Ok(client_conn) = Connection::session() else {
        return;
    };
    let unique = server_conn.unique_name().expect("bus daemon assigns unique name").to_owned();
    assert!(unique.starts_with(':'));
    assert!(server_conn.unix_fd_supported());

    // RequestName / NameHasOwner / ReleaseName round-trip on real dbus-daemon.
    let bus_name = format!("dev.rune.DbusTest.Pid{}", std::process::id());
    let req = server_conn
        .request_name(&bus_name, crate::fdo::REQUEST_NAME_DO_NOT_QUEUE, Duration::from_secs(2))
        .unwrap();
    assert_eq!(req, crate::fdo::REQUEST_NAME_REPLY_PRIMARY_OWNER);
    assert!(client_conn.name_has_owner(&bus_name, Duration::from_secs(2)).unwrap());

    // AddMatch + live signal delivery routed by real dbus-daemon.
    let sub = client_conn
        .subscribe(
            MatchRule::signal()
                .sender(bus_name.clone())
                .path("/dev/rune/test")
                .interface("dev.rune.Test")
                .member("Pinged"),
            Duration::from_secs(2),
        )
        .unwrap();
    server_conn
        .emit_signal(None, "/dev/rune/test", "dev.rune.Test", "Pinged", &("live-daemon", 123u32))
        .unwrap();
    let sig = client_conn.wait_signal(sub, Some(Duration::from_secs(2)), None).unwrap();
    let (msg_text, code): (String, u32) = sig.decode_body().unwrap();
    assert_eq!(msg_text, "live-daemon");
    assert_eq!(code, 123);
    client_conn.unsubscribe(sub);

    // ObjectServer RPC + Properties.Set/GetAll + Introspect through real dbus-daemon.
    let app_id = Arc::new(AtomicI32::new(5));
    server_conn.serve_at("/dev/rune/app", FakeAppIface { app_id: Arc::clone(&app_id) });
    let stop = Arc::new(Wakeup::new().unwrap());
    let stop_bg = Arc::clone(&stop);
    let srv_bg = server_conn.clone();
    let handle = thread::spawn(move || {
        loop {
            let mut sources = [
                PollSource::read(srv_bg.as_fd()),
                PollSource::read(stop_bg.as_fd()),
            ];
            if poll_until(&mut sources, Some(now() + Duration::from_secs(3))).is_err() {
                break;
            }
            if sources[1].is_readable() {
                break;
            }
            if sources[0].is_readable() && srv_bg.pump_incoming().is_err() {
                break;
            }
        }
    });

    client_conn
        .set_property(
            &bus_name,
            "/dev/rune/app",
            "org.a11y.atspi.Application",
            "Id",
            Value::I32(99),
            Duration::from_secs(2),
        )
        .unwrap();
    assert_eq!(app_id.load(Ordering::Acquire), 99);
    let id_read: i32 = client_conn
        .get_property(&bus_name, "/dev/rune/app", "org.a11y.atspi.Application", "Id", Duration::from_secs(2))
        .unwrap();
    assert_eq!(id_read, 99);
    let xml: String = client_conn
        .call(
            Some(&bus_name),
            "/dev/rune",
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(xml.contains(r#"<node name="app"/>"#), "xml={xml}");

    stop.wake();
    handle.join().unwrap();
    let rel = server_conn.release_name(&bus_name, Duration::from_secs(2)).unwrap();
    assert_eq!(rel, crate::fdo::RELEASE_NAME_REPLY_RELEASED);
}

#[test]
fn nested_reentrant_call_receives_outer_reply_arriving_during_inner_call() {
    struct NestedClientIface;
    impl Interface for NestedClientIface {
        fn name(&self) -> &'static str { "dev.rune.NestedClient" }
        fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
            (member == "Callback").then_some("")
        }
        fn call(
            &self,
            ctx: &CallContext<'_>,
            member: &str,
            _args: &mut Decoder<'_>,
        ) -> core::result::Result<EncodedBody, MethodError> {
            if member != "Callback" {
                return Err(MethodError::unknown_method(member));
            }
            let inner_res: String = ctx
                .conn
                .call(None, "/srv", Some("dev.rune.NestedSrv"), "Inner", &(), Duration::from_secs(2))
                .map_err(|e| MethodError::failed(e.to_string()))?;
            Ok(EncodedBody::encode(&(inner_res,))?)
        }
    }

    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    client.serve_at("/cli", NestedClientIface);
    server_sock.set_nonblocking(false).unwrap();

    let srv_thread = thread::spawn(move || {
        let mut sock = server_sock;
        fn read_msg(sock: &mut UnixStream) -> Message {
            let mut prefix = [0u8; 16];
            sock.read_exact(&mut prefix).unwrap();
            let (_, total) = Message::parse_frame_lengths(&prefix).unwrap();
            let mut buf = vec![0u8; total];
            buf[..16].copy_from_slice(&prefix);
            if total > 16 {
                sock.read_exact(&mut buf[16..]).unwrap();
            }
            Message::from_wire(&buf, Vec::new(), false).unwrap()
        }
        fn write_msg(sock: &mut UnixStream, msg: &Message) {
            sock.write_all(&msg.to_wire_bytes().unwrap()).unwrap();
        }

        // 1. Receive Outer call.
        let outer_call = read_msg(&mut sock);
        assert_eq!(outer_call.header.member.as_deref(), Some("Outer"));

        // 2. Send re-entrant Callback to client BEFORE replying to Outer.
        let cb = Message::method_call(
            100,
            None,
            "/cli",
            Some("dev.rune.NestedClient"),
            "Callback",
            crate::MessageFlags::NONE,
            &(),
        )
        .unwrap();
        write_msg(&mut sock, &cb);

        // 3. Receive nested Inner call from inside client's Callback handler.
        let inner_call = read_msg(&mut sock);
        assert_eq!(inner_call.header.member.as_deref(), Some("Inner"));

        // 4. Send OUTER reply FIRST, THEN INNER reply!
        let outer_reply = Message::method_return_encoded(
            101,
            outer_call.header.serial,
            None,
            EncodedBody::encode(&("outer-ok",)).unwrap(),
        );
        let inner_reply = Message::method_return_encoded(
            102,
            inner_call.header.serial,
            None,
            EncodedBody::encode(&("inner-ok",)).unwrap(),
        );
        write_msg(&mut sock, &outer_reply);
        write_msg(&mut sock, &inner_reply);

        // 5. Receive Callback reply from client.
        let cb_reply = read_msg(&mut sock);
        assert_eq!(cb_reply.header.reply_serial, Some(100));
        assert_eq!(cb_reply.decode_body::<String>().unwrap(), "inner-ok");
    });

    let outer: String = client
        .call(None, "/srv", Some("dev.rune.NestedSrv"), "Outer", &(), Duration::from_secs(2))
        .unwrap();
    assert_eq!(outer, "outer-ok");
    srv_thread.join().unwrap();
}

#[test]
fn multi_subscriber_fd_signal_clones_fds_for_every_subscriber() {
    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    let server = Connection::from_test_stream(server_sock, None, true).unwrap();

    let rule = MatchRule::signal().interface("dev.rune.FdSig").member("Deliver");
    let sub1 = client.subscribe(rule.clone(), Duration::from_secs(1)).unwrap();
    let sub2 = client.subscribe(rule, Duration::from_secs(1)).unwrap();

    let (mut reader_end, writer_end) = UnixStream::pair().unwrap();
    let fd_arg = Fd::from(OwnedFd::from(writer_end));
    server
        .emit_signal(None, "/fdsig", "dev.rune.FdSig", "Deliver", &(fd_arg,))
        .unwrap();

    let sig1 = client.wait_signal(sub1, Some(Duration::from_secs(2)), None).unwrap();
    let sig2 = client.wait_signal(sub2, Some(Duration::from_secs(2)), None).unwrap();

    let mut s1 = UnixStream::from(sig1.decode_body::<OwnedFd>().unwrap());
    let mut s2 = UnixStream::from(sig2.decode_body::<OwnedFd>().unwrap());
    s1.write_all(b"A").unwrap();
    s2.write_all(b"B").unwrap();
    let mut got = [0u8; 2];
    reader_end.read_exact(&mut got).unwrap();
    assert_eq!(&got, b"AB");
}

#[test]
fn partial_write_timeout_poisons_connection() {
    let (client_sock, _idle_peer) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();

    let big_payload = vec![0x5Au8; 1024 * 1024];
    let mut poisoned = false;
    for _ in 0..32 {
        let msg = Message::signal(
            client.next_serial(),
            None,
            "/fill",
            "dev.rune.Fill",
            "Chunk",
            &(&big_payload,),
        )
        .unwrap();
        if let Err(Error::TimedOut) =
            client.send_message_deadline(&msg, now().checked_add(Duration::from_millis(5)), false)
        {
            if client.is_closed() {
                poisoned = true;
                break;
            }
        }
    }
    assert!(poisoned, "partial write timeout must mark connection closed/poisoned");
    let follow_up = client.emit_signal(None, "/fill", "dev.rune.Fill", "After", &());
    assert!(matches!(follow_up, Err(Error::Io(_))), "closed connection must reject writes");
}

#[test]
fn recursive_dispatch_depth_limit_returns_limits_exceeded() {
    struct BounceIface;
    impl Interface for BounceIface {
        fn name(&self) -> &'static str { "dev.rune.Bounce" }
        fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
            (member == "Ping").then_some("u")
        }
        fn call(
            &self,
            ctx: &CallContext<'_>,
            member: &str,
            args: &mut Decoder<'_>,
        ) -> core::result::Result<EncodedBody, MethodError> {
            if member != "Ping" {
                return Err(MethodError::unknown_method(member));
            }
            let n = args.read_u32()?;
            if n == 0 {
                return Ok(EncodedBody::encode(&(0u32,))?);
            }
            let res: u32 = ctx
                .conn
                .call(None, "/bounce", Some("dev.rune.Bounce"), "Ping", &(n - 1,), Duration::from_secs(2))
                .map_err(MethodError::from)?;
            Ok(EncodedBody::encode(&(res + 1,))?)
        }
    }

    let (sock_a, sock_b) = UnixStream::pair().unwrap();
    let conn_a = Connection::from_test_stream(sock_a, None, true).unwrap();
    let conn_b = Connection::from_test_stream(sock_b, None, true).unwrap();
    conn_a.serve_at("/bounce", BounceIface);
    conn_b.serve_at("/bounce", BounceIface);

    let stop = Arc::new(Wakeup::new().unwrap());
    let stop_bg = Arc::clone(&stop);
    let b_bg = conn_b.clone();
    let handle = thread::spawn(move || {
        loop {
            let mut sources = [
                PollSource::read(b_bg.as_fd()),
                PollSource::read(stop_bg.as_fd()),
            ];
            if poll_until(&mut sources, Some(now() + Duration::from_secs(3))).is_err() {
                break;
            }
            if sources[1].is_readable() {
                break;
            }
            if sources[0].is_readable() && b_bg.pump_incoming().is_err() {
                break;
            }
        }
    });

    let err = conn_a
        .call::<_, u32>(None, "/bounce", Some("dev.rune.Bounce"), "Ping", &(40u32,), Duration::from_secs(3))
        .unwrap_err();
    assert_eq!(err.error_name(), Some(crate::fdo::ERR_LIMITS_EXCEEDED));

    stop.wake();
    handle.join().unwrap();
}

#[test]
fn server_validates_incoming_signatures_trailing_args_and_introspect_readwrite() {
    struct StrictIface;
    impl Interface for StrictIface {
        fn name(&self) -> &'static str { "dev.rune.Strict" }
        fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
            (member == "AddOne").then_some("i")
        }
        fn introspect_methods(&self, out: &mut String) {
            out.push_str(
                "    <method name=\"AddOne\"><arg type=\"i\" direction=\"in\"/><arg type=\"i\" direction=\"out\"/></method>\n",
            );
        }
        fn call(
            &self,
            _ctx: &CallContext<'_>,
            member: &str,
            args: &mut Decoder<'_>,
        ) -> core::result::Result<EncodedBody, MethodError> {
            match member {
                "AddOne" => Ok(EncodedBody::encode(&(args.read_i32()? + 1,))?),
                "ConsumeOne" => Ok(EncodedBody::encode(&(args.read_i32()?,))?),
                other => Err(MethodError::unknown_method(other)),
            }
        }
    }

    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(client_sock, None, true).unwrap();
    let server = Connection::from_test_stream(server_sock, None, true).unwrap();
    server.serve_at("/strict", StrictIface);
    server.serve_at("/strict", FakeAppIface { app_id: Arc::new(AtomicI32::new(1)) });

    let stop = Arc::new(Wakeup::new().unwrap());
    let stop_bg = Arc::clone(&stop);
    let srv_bg = server.clone();
    let handle = thread::spawn(move || {
        loop {
            let mut sources = [
                PollSource::read(srv_bg.as_fd()),
                PollSource::read(stop_bg.as_fd()),
            ];
            if poll_until(&mut sources, Some(now() + Duration::from_secs(3))).is_err() {
                break;
            }
            if sources[1].is_readable() {
                break;
            }
            if sources[0].is_readable() && srv_bg.pump_incoming().is_err() {
                break;
            }
        }
    });

    let v: i32 = client
        .call(None, "/strict", Some("dev.rune.Strict"), "AddOne", &(41i32,), Duration::from_secs(2))
        .unwrap();
    assert_eq!(v, 42);

    let err = client
        .call::<_, i32>(None, "/strict", Some("dev.rune.Strict"), "AddOne", &("wrong",), Duration::from_secs(2))
        .unwrap_err();
    assert_eq!(err.error_name(), Some(crate::fdo::ERR_INVALID_ARGS));

    let err2 = client
        .call::<_, i32>(
            None,
            "/strict",
            Some("dev.rune.Strict"),
            "ConsumeOne",
            &(10i32, 20i32),
            Duration::from_secs(2),
        )
        .unwrap_err();
    assert_eq!(err2.error_name(), Some(crate::fdo::ERR_INVALID_ARGS));

    let xml: String = client
        .call(
            None,
            "/strict",
            Some("org.freedesktop.DBus.Introspectable"),
            "Introspect",
            &(),
            Duration::from_secs(2),
        )
        .unwrap();
    assert!(xml.contains(r#"<method name="AddOne">"#), "xml={xml}");
    assert!(xml.contains(r#"<property name="Id" type="i" access="readwrite"/>"#), "xml={xml}");
    assert!(xml.contains(r#"<property name="ToolkitName" type="s" access="read"/>"#), "xml={xml}");

    stop.wake();
    handle.join().unwrap();
}

#[test]
fn message_type_method_call_ignored_on_noreply() {
    let msg = Message::method_call(
        1,
        None,
        "/a",
        Some("dev.rune.A"),
        "Ping",
        crate::MessageFlags::NO_REPLY_EXPECTED,
        &(),
    )
    .unwrap();
    assert_eq!(msg.header.msg_type, MessageType::MethodCall);
}

#[test]
fn large_declared_frame_caps_initial_allocation_and_streams_body() {
    let (c, mut s) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(c, None, false).unwrap();
    let mut prefix = [0u8; 16];
    prefix[0] = b'l';
    prefix[1] = MessageType::Signal as u8;
    prefix[3] = 1;
    prefix[4..8].copy_from_slice(&(16u32 * 1024 * 1024).to_le_bytes());
    prefix[8..12].copy_from_slice(&1u32.to_le_bytes());
    s.write_all(&prefix).unwrap();
    client.pump_incoming().unwrap();
    let cap = client.frame_buffer_capacity().expect("reader should be in FrameBody");
    assert!(cap <= 64 * 1024, "initial frame capacity {cap} exceeded 64 KiB cap");
    drop(s);
    assert!(matches!(client.pump_incoming(), Err(Error::Io(_))));
    assert!(client.is_closed());
    assert_eq!(client.frame_buffer_capacity(), None);

    let (c2, s2) = UnixStream::pair().unwrap();
    let client2 = Connection::from_test_stream(c2, None, false).unwrap();
    let server2 = Connection::from_test_stream(s2, None, false).unwrap();
    let _keep_server = server2.clone();
    let sub = client2
        .subscribe(MatchRule::signal().interface("dev.rune.Big").member("Blob"), Duration::from_secs(1))
        .unwrap();
    let payload = vec![0xABu8; 96 * 1024];
    let expected = payload.clone();
    let sender = thread::spawn(move || {
        server2.emit_signal(None, "/big", "dev.rune.Big", "Blob", &(payload,)).unwrap();
    });
    let sig = client2.wait_signal(sub, Some(Duration::from_secs(2)), None).unwrap();
    let got: Vec<u8> = sig.decode_body().unwrap();
    assert_eq!(got, expected);
    sender.join().unwrap();
}

#[test]
fn incoming_unexpected_excess_or_mismatched_fds_poison_connection_and_close_fds() {
    let wire = Message::signal(1, None, "/p", "dev.rune.T", "Sig", &())
        .unwrap()
        .to_wire_bytes()
        .unwrap();
    for unix_fd in [false, true] {
        let (c, s) = UnixStream::pair().unwrap();
        let client = Connection::from_test_stream(c, None, unix_fd).unwrap();
        let (mut fd_r, fd_w) = UnixStream::pair().unwrap();
        fd_r.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        assert_eq!(crate::sys::send_with_fds(s.as_fd(), &wire, &[fd_w.as_fd()]).unwrap(), wire.len());
        drop(fd_w);
        assert!(matches!(client.pump_incoming(), Err(Error::Protocol(_))));
        assert!(client.is_closed());
        assert_eq!(client.pending_fd_count(), 0);
        assert_eq!(fd_r.read(&mut [0u8; 1]).unwrap(), 0);
    }

    let (c, s) = UnixStream::pair().unwrap();
    let client = Connection::from_test_stream(c, None, true).unwrap();
    let (mut fd_r, fd_w) = UnixStream::pair().unwrap();
    fd_r.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let mut prefix = [0u8; 16];
    prefix[0] = b'l';
    prefix[1] = MessageType::Signal as u8;
    prefix[3] = 1;
    prefix[4..8].copy_from_slice(&16u32.to_le_bytes());
    prefix[8..12].copy_from_slice(&1u32.to_le_bytes());
    let batch = [fd_w.as_fd(); 64];
    assert_eq!(crate::sys::send_with_fds(s.as_fd(), &prefix, &batch).unwrap(), prefix.len());
    client.pump_incoming().unwrap();
    for _ in 0..3 {
        assert_eq!(crate::sys::send_with_fds(s.as_fd(), &[0u8], &batch).unwrap(), 1);
        client.pump_incoming().unwrap();
    }
    assert_eq!(client.pending_fd_count(), 256);
    assert_eq!(crate::sys::send_with_fds(s.as_fd(), &[0u8], &[fd_w.as_fd()]).unwrap(), 1);
    drop(fd_w);
    assert!(matches!(client.pump_incoming(), Err(Error::Protocol(_))));
    assert!(client.is_closed());
    assert_eq!(client.pending_fd_count(), 0);
    assert_eq!(fd_r.read(&mut [0u8; 1]).unwrap(), 0);
}

#[test]
fn sasl_rejects_ancillary_fd_and_connection_guards_duration_max_timeout() {
    let (client_sock, server_sock) = UnixStream::pair().unwrap();
    client_sock.set_nonblocking(true).unwrap();
    let (mut fd_r, fd_w) = UnixStream::pair().unwrap();
    fd_r.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
    let reply = b"OK deadbeef\r\n";
    assert_eq!(crate::sys::send_with_fds(server_sock.as_fd(), reply, &[fd_w.as_fd()]).unwrap(), reply.len());
    drop(fd_w);
    let err = auth::authenticate(client_sock.as_fd(), 1000, now().checked_add(Duration::from_secs(1)))
        .unwrap_err();
    assert!(matches!(err, Error::Protocol(_)), "expected Protocol error, got {err:?}");
    assert_eq!(fd_r.read(&mut [0u8; 1]).unwrap(), 0);

    let (c2, s2) = UnixStream::pair().unwrap();
    c2.set_nonblocking(true).unwrap();
    drop(s2);
    assert!(matches!(auth::authenticate(c2.as_fd(), 1000, None), Err(Error::Io(_))));

    let (c3, _s3) = UnixStream::pair().unwrap();
    let conn = Connection::from_test_stream(c3, None, false).unwrap();
    let cancel = Wakeup::new().unwrap();
    cancel.wake();
    let sub = conn.subscribe(MatchRule::signal(), Duration::MAX).unwrap();
    assert!(matches!(conn.wait_signal(sub, Some(Duration::MAX), Some(cancel.as_fd())), Err(Error::Cancelled)));
    let call_err = conn
        .call_with_options::<_, ()>(None, "/p", Some("dev.rune.T"), "M", &(), Duration::MAX, Some(cancel.as_fd()), false)
        .unwrap_err();
    assert!(matches!(call_err, Error::Cancelled), "expected Cancelled, got {call_err:?}");
}