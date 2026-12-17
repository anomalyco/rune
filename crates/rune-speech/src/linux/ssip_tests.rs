//! Unit and mock-daemon tests for the pure-Rust Linux SSIP backend.

#![forbid(unsafe_code)]

use crate::linux::ssip::{
    MAX_SSML_MARKS, SsipEndpoint, SsipEvent, SsipMessage, SsipParser, build_ssml_with_marks,
    dot_stuff_payload, map_pitch, map_rate, map_volume, parse_voice_list, parse_word_mark,
    resolve_endpoint, sanitize_command_arg,
};

#[test]
fn ssip_parser_handles_multiline_replies_and_async_events() {
    let mut p = SsipParser::new();
    assert_eq!(p.feed_line("249-Alex\ten_US\tnone\r\n"), None);
    assert_eq!(p.feed_line("249-Sora\tja_JP\tnone\r\n"), None);
    let msg = p.feed_line("249 OK VOICE LIST SENT\r\n").expect("reply");
    let SsipMessage::Reply(reply) = msg else {
        panic!("expected reply");
    };
    assert!(reply.is_ok());
    let voices = parse_voice_list(&reply.lines);
    assert_eq!(voices.len(), 2);
    assert_eq!(voices[0].id, "Alex");
    assert_eq!(voices[0].language, "en-US");
    assert!(voices[0].is_default);
    assert_eq!(voices[1].language, "ja-JP");
    assert!(!voices[1].is_default);

    // 701 BEGIN
    assert_eq!(p.feed_line("701-42\r\n"), None);
    assert_eq!(p.feed_line("701-1\r\n"), None);
    assert_eq!(
        p.feed_line("701 BEGIN\r\n"),
        Some(SsipMessage::Event(SsipEvent::Begin { msg_id: 42 }))
    );

    // 700 INDEX MARK
    assert_eq!(p.feed_line("700-42\r\n"), None);
    assert_eq!(p.feed_line("700-1\r\n"), None);
    assert_eq!(p.feed_line("700-w6_11\r\n"), None);
    assert_eq!(
        p.feed_line("700 INDEX MARK\r\n"),
        Some(SsipMessage::Event(SsipEvent::IndexMark {
            msg_id: 42,
            mark: "w6_11".into(),
        }))
    );
    assert_eq!(parse_word_mark("w6_11"), Some(6..11));
    assert_eq!(parse_word_mark("bad"), None);

    // 704 PAUSE, 705 RESUME, 703 CANCEL, 702 END
    for (code, label, expected) in [
        (704, "PAUSE", SsipEvent::Pause { msg_id: 7 }),
        (705, "RESUME", SsipEvent::Resume { msg_id: 7 }),
        (703, "CANCEL", SsipEvent::Cancel { msg_id: 7 }),
        (702, "END", SsipEvent::End { msg_id: 7 }),
    ] {
        assert_eq!(p.feed_line(&format!("{code}-7\r\n")), None);
        assert_eq!(p.feed_line(&format!("{code}-1\r\n")), None);
        assert_eq!(
            p.feed_line(&format!("{code} {label}\r\n")),
            Some(SsipMessage::Event(expected))
        );
    }
}

#[test]
fn ssip_parser_ignores_malformed_multibyte_lines_without_panicking() {
    let mut p = SsipParser::new();
    for bad in ["", "2", "200", "200é\r\n", "200😀\r\n", "😀200 OK\r\n", "200\tOK\r\n"] {
        assert_eq!(p.feed_line(bad), None, "malformed line {bad:?} must return None");
    }
    // Valid reply immediately afterwards still parses cleanly.
    let ok = p.feed_line("200 OK\r\n").expect("valid reply after malformed lines");
    assert!(matches!(ok, SsipMessage::Reply(r) if r.code == 200));
}

#[test]
fn dot_stuffing_ssml_marks_and_parameter_mapping() {
    let stuffed = dot_stuff_payload(".leading\nnormal\r\n..double");
    assert_eq!(stuffed, "..leading\r\nnormal\r\n...double\r\n.\r\n");

    let ssml = build_ssml_with_marks("Hi & <bye>");
    assert_eq!(
        ssml,
        "<speak><mark name=\"w0_2\"/>Hi <mark name=\"w3_4\"/>&amp; <mark name=\"w5_6\"/>&lt;<mark name=\"w6_9\"/>bye<mark name=\"w9_10\"/>&gt;</speak>"
    );

    // Verify 4,096 mark cap on large inputs.
    let many_words = "a ".repeat(MAX_SSML_MARKS + 50);
    let capped = build_ssml_with_marks(&many_words);
    assert_eq!(capped.matches("<mark name=").count(), MAX_SSML_MARKS);

    assert_eq!(map_rate(1.0), 0);
    assert_eq!(map_rate(4.0), 100);
    assert_eq!(map_pitch(1.0), 0);
    assert_eq!(map_pitch(2.0), 100);
    assert_eq!(map_pitch(0.5), -100);
    assert_eq!(map_volume(1.0), 100);
    assert_eq!(map_volume(0.0), -100);
    assert_eq!(map_volume(0.5), 0);
    assert_eq!(sanitize_command_arg("en-US\r\nQUIT"), "en-USQUIT");
}

#[test]
fn endpoint_resolution_priority() {
    assert_eq!(
        resolve_endpoint(Some("unix_socket:/tmp/s.sock"), Some("/run/user/1"), None),
        Some(SsipEndpoint::Unix("/tmp/s.sock".into()))
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:127.0.0.1:6561"), None, None),
        Some(SsipEndpoint::Tcp { host: "127.0.0.1".into(), port: 6561 })
    );
    assert_eq!(
        resolve_endpoint(None, Some("/run/user/1000"), Some("/home/u")),
        Some(SsipEndpoint::Unix("/run/user/1000/speech-dispatcher/speechd.sock".into()))
    );
    assert_eq!(
        resolve_endpoint(None, None, Some("/home/u")),
        Some(SsipEndpoint::Unix("/home/u/.speech-dispatcher/speechd.sock".into()))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn linux_mock_unix_listener_speech_dispatcher_round_trip() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions, SpeechState};

    let sock_path = std::env::temp_dir().join(format!(
        "rune-speech-mock-{}-{}.sock",
        std::process::id(),
        rune_core::time::now().elapsed().as_nanos()
    ));
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock speechd socket");
    let sock_str = sock_path.to_string_lossy().into_owned();

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept client");
        let mut writer = stream.try_clone().expect("clone server stream");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut in_data = false;

        loop {
            line.clear();
            let n = reader.read_line(&mut line).unwrap_or(0);
            if n == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if in_data {
                if trimmed == "." {
                    in_data = false;
                    // Send queued reply + full async event lifecycle back-to-back.
                    let _ok = writer.write_all(
                        b"225-99\r\n225 OK MESSAGE QUEUED\r\n\
                          701-99\r\n701-1\r\n701 BEGIN\r\n\
                          700-99\r\n700-1\r\n700-w0_5\r\n700 INDEX MARK\r\n\
                          700-99\r\n700-1\r\n700-w6_11\r\n700 INDEX MARK\r\n\
                          702-99\r\n702-1\r\n702 END\r\n",
                    );
                    let _ok = writer.flush();
                }
                continue;
            }
            if trimmed.starts_with("SET SELF CLIENT_NAME") {
                let _ok = writer.write_all(b"208 OK CLIENT NAME SET\r\n");
            } else if trimmed == "LIST SYNTHESIS_VOICES" {
                let _ok = writer
                    .write_all(b"249-MockVoice\ten_US\tnone\r\n249 OK VOICE LIST SENT\r\n");
            } else if trimmed == "SPEAK" {
                in_data = true;
                let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
            } else if trimmed == "QUIT" {
                let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                let _ok = writer.flush();
                break;
            } else {
                let _ok = writer.write_all(b"200 OK\r\n");
            }
            let _ok = writer.flush();
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint(SsipEndpoint::Unix(sock_str), sink)
    });
    assert!(engine.is_available());
    let voices = engine.voices();
    assert_eq!(voices.len(), 1);
    assert_eq!(voices[0].id, "MockVoice");
    assert_eq!(voices[0].language, "en-US");

    let id = engine.speak("Hello world".into(), &SpeechOptions::new().voice("MockVoice"));
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    let mut collected = Vec::new();
    while rune_core::time::now() < deadline {
        collected.extend(engine.take_events());
        if collected.iter().any(|e| matches!(e, SpeechEvent::Finished { .. })) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(
        collected,
        vec![
            SpeechEvent::Started { id },
            SpeechEvent::Word { id, byte_range: 0..5 },
            SpeechEvent::Word { id, byte_range: 6..11 },
            SpeechEvent::Finished { id },
        ]
    );
    assert_eq!(engine.state(), SpeechState::Idle);
    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}

#[test]
fn endpoint_resolution_handles_ipv6_and_malformed_inet_socket() {
    assert_eq!(
        resolve_endpoint(Some("inet_socket:[::1]:6560"), None, None),
        Some(SsipEndpoint::Tcp { host: "::1".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:[::1]:6561"), None, None),
        Some(SsipEndpoint::Tcp { host: "::1".into(), port: 6561 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:[::1]"), None, None),
        Some(SsipEndpoint::Tcp { host: "::1".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:[2001:db8::1]:6561"), None, None),
        Some(SsipEndpoint::Tcp { host: "2001:db8::1".into(), port: 6561 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:[fe80::1%lo]:6560"), None, None),
        Some(SsipEndpoint::Tcp { host: "fe80::1%lo".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:::1"), None, None),
        Some(SsipEndpoint::Tcp { host: "::1".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:fe80::1"), None, None),
        Some(SsipEndpoint::Tcp { host: "fe80::1".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:127.0.0.1"), None, None),
        Some(SsipEndpoint::Tcp { host: "127.0.0.1".into(), port: 6560 })
    );
    assert_eq!(
        resolve_endpoint(Some("inet_socket:localhost:6561"), None, None),
        Some(SsipEndpoint::Tcp { host: "localhost".into(), port: 6561 })
    );

    // Malformed `inet_socket:` values must not misparse or silently fall back to local Unix socket.
    for bad in [
        "inet_socket:[::1]:bad",
        "inet_socket:[::1",
        "inet_socket:[]",
        "inet_socket:[127.0.0.1]:6560",
        "inet_socket::6560",
        "inet_socket:localhost:",
        "inet_socket:not:an:ipv6",
        "inet_socket:[fe80::1%]:6560",
    ] {
        assert_eq!(
            resolve_endpoint(Some(bad), Some("/run/user/1000"), Some("/home/u")),
            None,
            "malformed endpoint {bad:?} should return None"
        );
    }

    // Empty `inet_socket:` still falls back to XDG_RUNTIME_DIR.
    assert_eq!(
        resolve_endpoint(Some("inet_socket:  "), Some("/run/user/1000"), None),
        Some(SsipEndpoint::Unix("/run/user/1000/speech-dispatcher/speechd.sock".into()))
    );
}

#[cfg(target_os = "linux")]
fn unique_test_sock(tag: &str) -> std::path::PathBuf {
    use std::sync::atomic::{AtomicU64, Ordering};
    static COUNTER: AtomicU64 = AtomicU64::new(1);
    let n = COUNTER.fetch_add(1, Ordering::Relaxed);
    std::env::temp_dir().join(format!("rune-speech-{tag}-{}-{n}.sock", std::process::id()))
}

#[cfg(target_os = "linux")]
#[test]
fn linux_ssml_mode_rejected_falls_back_to_plain_text() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::{Arc, Mutex};
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions};

    let sock_path = unique_test_sock("ssml-rejected");
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let sock_str = sock_path.to_string_lossy().into_owned();
    let captured = Arc::new(Mutex::new(Vec::<String>::new()));
    let captured_srv = captured.clone();

    let server = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept client");
        let mut writer = stream.try_clone().expect("clone stream");
        let mut reader = BufReader::new(stream);
        let mut line = String::new();
        let mut in_data = false;

        loop {
            line.clear();
            if reader.read_line(&mut line).unwrap_or(0) == 0 {
                break;
            }
            let trimmed = line.trim_end_matches(['\r', '\n']);
            if in_data {
                if trimmed == "." {
                    in_data = false;
                    let _ok = writer.write_all(
                        b"225-11\r\n225 OK MESSAGE QUEUED\r\n\
                          701-11\r\n701-1\r\n701 BEGIN\r\n\
                          702-11\r\n702-1\r\n702 END\r\n",
                    );
                    let _ok = writer.flush();
                } else {
                    captured_srv.lock().unwrap().push(trimmed.to_owned());
                }
                continue;
            }
            if trimmed == "SET SELF SSML_MODE ON" {
                let _ok = writer.write_all(b"301 ERR SSML NOT SUPPORTED\r\n");
            } else if trimmed == "LIST SYNTHESIS_VOICES" {
                let _ok = writer.write_all(b"249 OK VOICE LIST SENT\r\n");
            } else if trimmed == "SPEAK" {
                in_data = true;
                let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
            } else if trimmed == "QUIT" {
                let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                let _ok = writer.flush();
                break;
            } else {
                let _ok = writer.write_all(b"200 OK\r\n");
            }
            let _ok = writer.flush();
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint(SsipEndpoint::Unix(sock_str), sink)
    });
    let id = engine.speak("Hello & <world>\n.dotline".into(), &SpeechOptions::new());
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    let mut events = Vec::new();
    while rune_core::time::now() < deadline {
        events.extend(engine.take_events());
        if events.iter().any(|e| matches!(e, SpeechEvent::Finished { .. })) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert_eq!(events, vec![SpeechEvent::Started { id }, SpeechEvent::Finished { id }]);
    let payload_lines = captured.lock().unwrap().clone();
    assert_eq!(
        payload_lines,
        vec!["Hello & <world>".to_owned(), "..dotline".to_owned()],
        "rejected SSML_MODE must send dot-stuffed plain text instead of raw XML"
    );
    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_send_line_timeout_disconnects_and_reconnects_without_reply_desync() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions, SpeechState};

    let sock_path = unique_test_sock("timeout-desync");
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let sock_str = sock_path.to_string_lossy().into_owned();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = conn_count.clone();

    let server = thread::spawn(move || {
        let mut handlers = Vec::new();
        for conn_idx in 0..2 {
            let Ok((stream, _)) = listener.accept() else { break };
            conn_count_srv.fetch_add(1, Ordering::SeqCst);
            handlers.push(thread::spawn(move || {
                let mut writer = stream.try_clone().expect("clone stream");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let mut in_data = false;

                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if in_data {
                        if trimmed == "." {
                            in_data = false;
                            let _ok = writer.write_all(
                                b"225-77\r\n225 OK MESSAGE QUEUED\r\n\
                                  701-77\r\n701-1\r\n701 BEGIN\r\n\
                                  700-77\r\n700-1\r\n700-w0_6\r\n700 INDEX MARK\r\n\
                                  702-77\r\n702-1\r\n702 END\r\n",
                            );
                            let _ok = writer.flush();
                        }
                        continue;
                    }
                    if conn_idx == 0 && trimmed.starts_with("SET SELF RATE") {
                        // Stall past the client's reply timeout, then attempt a late reply.
                        thread::sleep(Duration::from_millis(160));
                        let _ok = writer.write_all(b"200 OK LATE\r\n");
                        let _ok = writer.flush();
                        continue;
                    }
                    if trimmed == "LIST SYNTHESIS_VOICES" {
                        let _ok = writer.write_all(b"249 OK VOICE LIST SENT\r\n");
                    } else if trimmed == "SPEAK" {
                        in_data = true;
                        let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
                    } else if trimmed == "QUIT" {
                        let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                        let _ok = writer.flush();
                        break;
                    } else {
                        let _ok = writer.write_all(b"200 OK\r\n");
                    }
                    let _ok = writer.flush();
                }
            }));
        }
        for h in handlers {
            let _ok = h.join().is_ok();
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint_and_timeouts(
            SsipEndpoint::Unix(sock_str),
            sink,
            Duration::from_millis(200),
            Duration::from_millis(80),
            Duration::from_secs(5),
        )
    });
    assert!(engine.is_available());

    let id1 = engine.speak("first".into(), &SpeechOptions::new());
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    let mut events1 = Vec::new();
    while rune_core::time::now() < deadline {
        events1.extend(engine.take_events());
        if events1.iter().any(|e| matches!(e, SpeechEvent::Failed { .. })) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        events1.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1)),
        "timed-out SET SELF RATE must fail utterance instead of desyncing: {events1:?}"
    );
    assert_eq!(engine.state(), SpeechState::Idle);

    // Next speak must reconnect on a fresh socket and receive synchronized replies/events.
    let id2 = engine.speak("second".into(), &SpeechOptions::new());
    let deadline2 = rune_core::time::now() + Duration::from_secs(3);
    let mut events2 = Vec::new();
    while rune_core::time::now() < deadline2 {
        events2.extend(engine.take_events());
        if events2.iter().any(|e| matches!(e, SpeechEvent::Finished { .. })) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        events2,
        vec![
            SpeechEvent::Started { id: id2 },
            SpeechEvent::Word { id: id2, byte_range: 0..6 },
            SpeechEvent::Finished { id: id2 },
        ]
    );
    assert_eq!(conn_count.load(Ordering::SeqCst), 2, "must have opened a fresh SSIP connection");
    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_tcp_ipv6_loopback_round_trip_and_probe_cooldown() {
    use std::io::{BufRead, BufReader, Write};
    use std::net::{Ipv6Addr, TcpListener};
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions};

    // Part 1: Bracketed IPv6 `inet_socket:[::1]:port` connects cleanly over TCP.
    if let Ok(listener) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)) {
        let port = listener.local_addr().expect("local addr").port();
        let addr_str = format!("inet_socket:[::1]:{port}");
        let ep = resolve_endpoint(Some(&addr_str), None, None).expect("parse IPv6 inet_socket");
        assert_eq!(ep, SsipEndpoint::Tcp { host: "::1".into(), port });

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept IPv6 client");
            let mut writer = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            let mut in_data = false;

            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if in_data {
                    if trimmed == "." {
                        in_data = false;
                        let _ok = writer.write_all(
                            b"225-5\r\n225 OK MESSAGE QUEUED\r\n\
                              701-5\r\n701-1\r\n701 BEGIN\r\n\
                              702-5\r\n702-1\r\n702 END\r\n",
                        );
                        let _ok = writer.flush();
                    }
                    continue;
                }
                if trimmed == "LIST SYNTHESIS_VOICES" {
                    let _ok = writer.write_all(b"249 OK VOICE LIST SENT\r\n");
                } else if trimmed == "SPEAK" {
                    in_data = true;
                    let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
                } else if trimmed == "QUIT" {
                    let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                    let _ok = writer.flush();
                    break;
                } else {
                    let _ok = writer.write_all(b"200 OK\r\n");
                }
                let _ok = writer.flush();
            }
        });

        let engine = SpeechEngine::new(None, move |sink| LinuxBackend::with_endpoint(ep, sink));
        assert!(engine.is_available());
        let id = engine.speak("ipv6".into(), &SpeechOptions::new());
        let deadline = rune_core::time::now() + Duration::from_secs(3);
        let mut events = Vec::new();
        while rune_core::time::now() < deadline {
            events.extend(engine.take_events());
            if events.iter().any(|e| matches!(e, SpeechEvent::Finished { .. })) {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(events, vec![SpeechEvent::Started { id }, SpeechEvent::Finished { id }]);
        engine.shutdown();
        let _ok = server.join().is_ok();
    }

    // Part 2: After a stalled handshake probe fails, repeated `is_available()`/`voices()` calls
    // hit the cooldown immediately instead of blocking again for `reply_timeout`.
    let stall_sock = unique_test_sock("probe-cooldown");
    let _ok = std::fs::remove_file(&stall_sock).is_ok();
    let stall_listener = std::os::unix::net::UnixListener::bind(&stall_sock).expect("bind stall");
    let stall_str = stall_sock.to_string_lossy().into_owned();
    let stall_server = thread::spawn(move || {
        // Accept and hold open without replying until client shuts down.
        if let Ok((stream, _)) = stall_listener.accept() {
            let mut reader = BufReader::new(stream);
            let mut buf = String::new();
            let _ok = reader.read_line(&mut buf);
            thread::sleep(Duration::from_millis(200));
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint_and_timeouts(
            SsipEndpoint::Unix(stall_str),
            sink,
            Duration::from_millis(200),
            Duration::from_millis(100),
            Duration::from_secs(5),
        )
    });
    assert!(!engine.is_available());

    let start = rune_core::time::now();
    assert!(!engine.is_available());
    assert!(engine.voices().is_empty());
    assert!(
        start.elapsed() < Duration::from_millis(40),
        "repeated is_available/voices during cooldown must not re-block: elapsed={:?}",
        start.elapsed()
    );
    engine.shutdown();
    let _ok = stall_server.join().is_ok();
    let _ok = std::fs::remove_file(&stall_sock).is_ok();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_speak_queue_reply_timeout_advances_queued_utterance_on_fresh_connection() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions, SpeechState};

    let sock_path = unique_test_sock("queue-timeout");
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let sock_str = sock_path.to_string_lossy().into_owned();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = conn_count.clone();

    let server = thread::spawn(move || {
        let mut handlers = Vec::new();
        for conn_idx in 0..2 {
            let Ok((stream, _)) = listener.accept() else { break };
            conn_count_srv.fetch_add(1, Ordering::SeqCst);
            handlers.push(thread::spawn(move || {
                let mut writer = stream.try_clone().expect("clone stream");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let mut in_data = false;

                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if in_data {
                        if trimmed == "." {
                            in_data = false;
                            if conn_idx == 0 {
                                // Stall past reply_timeout, then attempt a late `225` that would
                                // misbind `pending_id` if the old connection stayed open.
                                thread::sleep(Duration::from_millis(160));
                                let _ok = writer.write_all(
                                    b"225-999\r\n225 OK MESSAGE QUEUED\r\n\
                                      701-999\r\n701-1\r\n701 BEGIN\r\n\
                                      702-999\r\n702-1\r\n702 END\r\n",
                                );
                                let _ok = writer.flush();
                            } else {
                                let _ok = writer.write_all(
                                    b"225-42\r\n225 OK MESSAGE QUEUED\r\n\
                                      701-42\r\n701-1\r\n701 BEGIN\r\n\
                                      700-42\r\n700-1\r\n700-w0_6\r\n700 INDEX MARK\r\n\
                                      702-42\r\n702-1\r\n702 END\r\n",
                                );
                                let _ok = writer.flush();
                            }
                        }
                        continue;
                    }
                    if trimmed == "LIST SYNTHESIS_VOICES" {
                        let _ok = writer.write_all(b"249 OK VOICE LIST SENT\r\n");
                    } else if trimmed == "SPEAK" {
                        in_data = true;
                        let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
                    } else if trimmed == "QUIT" {
                        let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                        let _ok = writer.flush();
                        break;
                    } else {
                        let _ok = writer.write_all(b"200 OK\r\n");
                    }
                    let _ok = writer.flush();
                }
            }));
        }
        for h in handlers {
            let _ok = h.join().is_ok();
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint_and_timeouts(
            SsipEndpoint::Unix(sock_str),
            sink,
            Duration::from_millis(200),
            Duration::from_millis(80),
            Duration::from_secs(5),
        )
    });
    assert!(engine.is_available());

    let id1 = engine.speak("first".into(), &SpeechOptions::new());
    let id2 = engine.enqueue("second".into(), &SpeechOptions::new());
    let deadline = rune_core::time::now() + Duration::from_secs(3);
    let mut events = Vec::new();
    while rune_core::time::now() < deadline {
        events.extend(engine.take_events());
        if events.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2)) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }

    assert!(
        events.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1)),
        "first utterance must fail on 225 queue timeout: {events:?}"
    );
    assert!(
        events.contains(&SpeechEvent::Started { id: id2 })
            && events.contains(&SpeechEvent::Word { id: id2, byte_range: 0..6 })
            && events.contains(&SpeechEvent::Finished { id: id2 }),
        "queued second utterance must reconnect and finish cleanly: {events:?}"
    );
    assert_eq!(engine.state(), SpeechState::Idle);
    assert_eq!(conn_count.load(Ordering::SeqCst), 2);
    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}

#[cfg(target_os = "linux")]
#[test]
fn linux_stop_timeout_fails_following_speak_visibly_and_recovers_on_reconnect() {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::UnixListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions, SpeechState};

    let sock_path = unique_test_sock("stop-timeout");
    let _ok = std::fs::remove_file(&sock_path).is_ok();
    let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
    let sock_str = sock_path.to_string_lossy().into_owned();
    let conn_count = Arc::new(AtomicUsize::new(0));
    let conn_count_srv = conn_count.clone();

    let server = thread::spawn(move || {
        let mut handlers = Vec::new();
        for conn_idx in 0..2 {
            let Ok((stream, _)) = listener.accept() else { break };
            conn_count_srv.fetch_add(1, Ordering::SeqCst);
            handlers.push(thread::spawn(move || {
                let mut writer = stream.try_clone().expect("clone stream");
                let mut reader = BufReader::new(stream);
                let mut line = String::new();
                let mut in_data = false;

                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap_or(0) == 0 {
                        break;
                    }
                    let trimmed = line.trim_end_matches(['\r', '\n']);
                    if in_data {
                        if trimmed == "." {
                            in_data = false;
                            if conn_idx == 0 {
                                // Start speaking without ending so the next `speak()` emits
                                // `CANCEL SELF` immediately followed by `Cmd::Speak`.
                                let _ok = writer.write_all(
                                    b"225-10\r\n225 OK MESSAGE QUEUED\r\n\
                                      701-10\r\n701-1\r\n701 BEGIN\r\n",
                                );
                            } else {
                                let _ok = writer.write_all(
                                    b"225-20\r\n225 OK MESSAGE QUEUED\r\n\
                                      701-20\r\n701-1\r\n701 BEGIN\r\n\
                                      702-20\r\n702-1\r\n702 END\r\n",
                                );
                            }
                            let _ok = writer.flush();
                        }
                        continue;
                    }
                    if conn_idx == 0 && trimmed == "CANCEL SELF" {
                        thread::sleep(Duration::from_millis(160));
                        let _ok = writer.write_all(b"200 OK LATE CANCEL\r\n");
                        let _ok = writer.flush();
                        continue;
                    }
                    if trimmed == "LIST SYNTHESIS_VOICES" {
                        let _ok = writer.write_all(b"249 OK VOICE LIST SENT\r\n");
                    } else if trimmed == "SPEAK" {
                        in_data = true;
                        let _ok = writer.write_all(b"230 OK RECEIVING DATA\r\n");
                    } else if trimmed == "QUIT" {
                        let _ok = writer.write_all(b"231 HAPPY HACKING\r\n");
                        let _ok = writer.flush();
                        break;
                    } else {
                        let _ok = writer.write_all(b"200 OK\r\n");
                    }
                    let _ok = writer.flush();
                }
            }));
        }
        for h in handlers {
            let _ok = h.join().is_ok();
        }
    });

    let engine = SpeechEngine::new(None, move |sink| {
        LinuxBackend::with_endpoint_and_timeouts(
            SsipEndpoint::Unix(sock_str),
            sink,
            Duration::from_millis(200),
            Duration::from_millis(80),
            Duration::from_secs(5),
        )
    });
    assert!(engine.is_available());

    let id1 = engine.speak("active".into(), &SpeechOptions::new());
    let deadline = rune_core::time::now() + Duration::from_secs(2);
    let mut started1 = false;
    while rune_core::time::now() < deadline {
        if engine.take_events().iter().any(|e| matches!(e, SpeechEvent::Started { id } if *id == id1)) {
            started1 = true;
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(started1, "first utterance should have started");

    // Replacing the active utterance enqueues `Cmd::Stop` then `Cmd::Speak(id2)` on the same
    // connection. When `CANCEL SELF` times out, `id2` must fail visibly rather than hanging.
    let id2 = engine.speak("interrupt".into(), &SpeechOptions::new());
    let deadline2 = rune_core::time::now() + Duration::from_secs(2);
    let mut events2 = Vec::new();
    while rune_core::time::now() < deadline2 {
        events2.extend(engine.take_events());
        if events2.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id2)) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert!(
        events2.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id2)),
        "utterance queued behind timed-out CANCEL SELF must fail visibly: {events2:?}"
    );
    assert_eq!(engine.state(), SpeechState::Idle);

    // Next speak reconnects cleanly on a fresh connection.
    let id3 = engine.speak("recovered".into(), &SpeechOptions::new());
    let deadline3 = rune_core::time::now() + Duration::from_secs(2);
    let mut events3 = Vec::new();
    while rune_core::time::now() < deadline3 {
        events3.extend(engine.take_events());
        if events3.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id3)) {
            break;
        }
        thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(events3, vec![SpeechEvent::Started { id: id3 }, SpeechEvent::Finished { id: id3 }]);
    assert_eq!(conn_count.load(Ordering::SeqCst), 2);
    engine.shutdown();
    let _ok = server.join().is_ok();
    let _ok = std::fs::remove_file(&sock_path).is_ok();
}