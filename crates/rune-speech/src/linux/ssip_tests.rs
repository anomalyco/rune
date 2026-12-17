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
fn endpoint_resolution_ipv6_and_malformed() {
    for (raw, host, port) in [
        ("inet_socket:[::1]:6561", "::1", 6561),
        ("inet_socket:[::1]", "::1", 6560),
        ("inet_socket:[2001:db8::1]:7000", "2001:db8::1", 7000),
        ("inet_socket:[fe80::1%eth0]:6562", "fe80::1%eth0", 6562),
        ("inet_socket: [::1]:6563 ", "::1", 6563),
        ("inet_socket:::1", "::1", 6560),
        ("inet_socket:fe80::1", "fe80::1", 6560),
        ("inet_socket:fe80::1%eth0", "fe80::1%eth0", 6560),
        ("inet_socket:2001:db8::8080", "2001:db8::8080", 6560),
        ("inet_socket:localhost", "localhost", 6560),
    ] {
        assert_eq!(
            resolve_endpoint(Some(raw), Some("/run/user/7"), None),
            Some(SsipEndpoint::Tcp { host: host.into(), port }),
            "raw={raw:?}",
        );
    }

    let fallback = Some(SsipEndpoint::Unix("/run/user/7/speech-dispatcher/speechd.sock".into()));
    for bad in [
        "inet_socket:",
        "inet_socket:   ",
        "inet_socket:[]:6560",
        "inet_socket:[::1]:bad",
        "inet_socket:[::1]extra",
        "inet_socket:[::1",
        "inet_socket::6560",
        "inet_socket:127.0.0.1:bad",
        "inet_socket:127.0.0.1:",
        "inet_socket:fe80::1%",
        "inet_socket:fe80::1%eth 0",
        "inet_socket:not:an:ipv6",
        "inet_socket:[fe80::1%]",
        "inet_socket:[fe80::1%]:6560",
        "inet_socket:[fe80::1%eth 0]:6560",
        "inet_socket:[fe80::1%eth\n0]:6560",
        "inet_socket:[not:an:ipv6]",
        "inet_socket:[not:an:ipv6]:6560",
    ] {
        assert_eq!(
            resolve_endpoint(Some(bad), Some("/run/user/7"), None),
            fallback,
            "malformed {bad:?} should fall through to XDG socket",
        );
        assert_eq!(resolve_endpoint(Some(bad), None, None), None, "malformed {bad:?} without fallback");
    }
}

#[cfg(target_os = "linux")]
mod linux_hardening {
    use std::io::{BufRead, BufReader, Write};
    use std::os::unix::net::{UnixListener, UnixStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::linux::ssip::SsipEndpoint;
    use crate::machine::SpeechEngine;
    use crate::{SpeechEvent, SpeechOptions, SpeechState};

    static SOCK_SEQ: AtomicU64 = AtomicU64::new(1);

    fn temp_sock_path(tag: &str) -> PathBuf {
        let seq = SOCK_SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "rune-speech-{tag}-{}-{seq}.sock",
            std::process::id(),
        ))
    }

    fn write_reply(writer: &mut UnixStream, bytes: &[u8]) {
        let _ok = writer.write_all(bytes).is_ok();
        let _ok = writer.flush().is_ok();
    }

    fn wait_until(
        engine: &SpeechEngine,
        budget: Duration,
        pred: impl Fn(&[SpeechEvent]) -> bool,
    ) -> Vec<SpeechEvent> {
        let deadline = rune_core::time::now() + budget;
        let mut collected = Vec::new();
        while rune_core::time::now() < deadline {
            collected.extend(engine.take_events());
            if pred(&collected) {
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        collected.extend(engine.take_events());
        collected
    }

    fn serve_normal_conn(stream: UnixStream, msg_id: u64, ssml_ok: bool, captured: Option<Arc<Mutex<Vec<String>>>>) {
        let mut writer = stream.try_clone().expect("clone server stream");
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
                    let resp = format!(
                        "225-{msg_id}\r\n225 OK MESSAGE QUEUED\r\n\
                         701-{msg_id}\r\n701-1\r\n701 BEGIN\r\n\
                         702-{msg_id}\r\n702-1\r\n702 END\r\n"
                    );
                    write_reply(&mut writer, resp.as_bytes());
                } else if let Some(ref log) = captured {
                    log.lock().expect("lock capture").push(trimmed.to_owned());
                }
                continue;
            }
            if trimmed.starts_with("SET SELF CLIENT_NAME") {
                write_reply(&mut writer, b"208 OK CLIENT NAME SET\r\n");
            } else if trimmed == "SET SELF SSML_MODE ON" {
                if ssml_ok {
                    write_reply(&mut writer, b"200 OK SSML MODE SET\r\n");
                } else {
                    write_reply(&mut writer, b"500 ERR SSML NOT SUPPORTED\r\n");
                }
            } else if trimmed == "LIST SYNTHESIS_VOICES" {
                write_reply(&mut writer, b"249-MockVoice\ten_US\tnone\r\n249 OK VOICE LIST SENT\r\n");
            } else if trimmed == "SPEAK" {
                in_data = true;
                write_reply(&mut writer, b"230 OK RECEIVING DATA\r\n");
            } else if trimmed == "QUIT" {
                write_reply(&mut writer, b"231 HAPPY HACKING\r\n");
                break;
            } else {
                write_reply(&mut writer, b"200 OK\r\n");
            }
        }
    }

    #[test]
    fn linux_ssml_rejection_falls_back_to_plain_text() {
        let sock_path = temp_sock_path("ssml-reject");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let captured = Arc::new(Mutex::new(Vec::<String>::new()));
        let srv_captured = captured.clone();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept client");
            serve_normal_conn(stream, 11, false, Some(srv_captured));
        });

        let sock_str = sock_path.to_string_lossy().into_owned();
        let engine = SpeechEngine::new(None, move |sink| {
            LinuxBackend::with_endpoint_and_timeout(
                SsipEndpoint::Unix(sock_str),
                Duration::from_millis(200),
                sink,
            )
        });
        assert!(engine.is_available());
        let id = engine.speak(".leading & <tag>".into(), &SpeechOptions::new());
        let events = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Finished { id: fid } if *fid == id))
        });
        assert!(events.iter().any(|e| matches!(e, SpeechEvent::Finished { id: fid } if *fid == id)));
        let lines = captured.lock().expect("lock capture").clone();
        assert_eq!(lines, vec!["..leading & <tag>"]);

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_set_rate_timeout_disconnects_and_reconnects_cleanly() {
        let sock_path = temp_sock_path("rate-timeout");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (closed_tx, closed_rx) = mpsc::channel::<()>();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let srv_conns = conn_count.clone();

        let server = thread::spawn(move || {
            // Connection 1: stall reply to `SET SELF RATE` until released, then emit a late reply.
            let (stream1, _) = listener.accept().expect("accept conn 1");
            srv_conns.fetch_add(1, Ordering::SeqCst);
            let mut writer1 = stream1.try_clone().expect("clone conn 1");
            let mut reader1 = BufReader::new(stream1);
            let mut line = String::new();
            loop {
                line.clear();
                if reader1.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.starts_with("SET SELF CLIENT_NAME") {
                    write_reply(&mut writer1, b"208 OK\r\n");
                } else if trimmed == "LIST SYNTHESIS_VOICES" {
                    write_reply(&mut writer1, b"249-Mock\ten_US\tnone\r\n249 OK\r\n");
                } else if trimmed.starts_with("SET SELF RATE") {
                    let _ok = release_rx.recv_timeout(Duration::from_secs(3)).is_ok();
                    write_reply(&mut writer1, b"200 OK LATE\r\n");
                    break;
                } else {
                    write_reply(&mut writer1, b"200 OK\r\n");
                }
            }
            drop(writer1);
            drop(reader1);
            let _ok = closed_tx.send(()).is_ok();

            // Connection 2: clean reconnect and utterance completion.
            let (stream2, _) = listener.accept().expect("accept conn 2");
            srv_conns.fetch_add(1, Ordering::SeqCst);
            serve_normal_conn(stream2, 77, true, None);
        });

        let sock_str = sock_path.to_string_lossy().into_owned();
        let engine = SpeechEngine::new(None, move |sink| {
            LinuxBackend::with_endpoint_and_timeout(
                SsipEndpoint::Unix(sock_str),
                Duration::from_millis(150),
                sink,
            )
        });
        assert!(engine.is_available());

        let id1 = engine.speak("first".into(), &SpeechOptions::new().rate(1.25));
        let ev1 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1))
        });
        assert_eq!(
            ev1.iter().filter(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1)).count(),
            1,
        );
        let _ok = release_tx.send(()).is_ok();
        let _ok = closed_rx.recv_timeout(Duration::from_secs(3)).is_ok();

        let id2 = engine.speak("second".into(), &SpeechOptions::new());
        let ev2 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2))
        });
        assert!(ev2.iter().any(|e| matches!(e, SpeechEvent::Started { id } if *id == id2)));
        assert!(ev2.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2)));
        assert_eq!(conn_count.load(Ordering::SeqCst), 2);
        assert_eq!(engine.state(), SpeechState::Idle);

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_speak_queue_reply_timeout_does_not_bind_late_msg_id() {
        let sock_path = temp_sock_path("queue-timeout");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let (release_tx, release_rx) = mpsc::channel::<()>();
        let (closed_tx, closed_rx) = mpsc::channel::<()>();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let srv_conns = conn_count.clone();

        let server = thread::spawn(move || {
            let (stream1, _) = listener.accept().expect("accept conn 1");
            srv_conns.fetch_add(1, Ordering::SeqCst);
            let mut writer1 = stream1.try_clone().expect("clone conn 1");
            let mut reader1 = BufReader::new(stream1);
            let mut line = String::new();
            let mut in_data = false;
            loop {
                line.clear();
                if reader1.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if in_data {
                    if trimmed == "." {
                        let _ok = release_rx.recv_timeout(Duration::from_secs(3)).is_ok();
                        write_reply(
                            &mut writer1,
                            b"225-55\r\n225 OK LATE\r\n701-55\r\n701-1\r\n701 BEGIN\r\n702-55\r\n702-1\r\n702 END\r\n",
                        );
                        break;
                    }
                    continue;
                }
                if trimmed.starts_with("SET SELF CLIENT_NAME") {
                    write_reply(&mut writer1, b"208 OK\r\n");
                } else if trimmed == "LIST SYNTHESIS_VOICES" {
                    write_reply(&mut writer1, b"249-Mock\ten_US\tnone\r\n249 OK\r\n");
                } else if trimmed == "SPEAK" {
                    in_data = true;
                    write_reply(&mut writer1, b"230 OK RECEIVING DATA\r\n");
                } else {
                    write_reply(&mut writer1, b"200 OK\r\n");
                }
            }
            drop(writer1);
            drop(reader1);
            let _ok = closed_tx.send(()).is_ok();

            let (stream2, _) = listener.accept().expect("accept conn 2");
            srv_conns.fetch_add(1, Ordering::SeqCst);
            serve_normal_conn(stream2, 88, true, None);
        });

        let sock_str = sock_path.to_string_lossy().into_owned();
        let engine = SpeechEngine::new(None, move |sink| {
            LinuxBackend::with_endpoint_and_timeout(
                SsipEndpoint::Unix(sock_str),
                Duration::from_millis(150),
                sink,
            )
        });
        assert!(engine.is_available());

        let id1 = engine.speak("first".into(), &SpeechOptions::new());
        let ev1 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1))
        });
        assert_eq!(
            ev1.iter().filter(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1)).count(),
            1,
        );
        let _ok = release_tx.send(()).is_ok();
        let _ok = closed_rx.recv_timeout(Duration::from_secs(3)).is_ok();

        let id2 = engine.speak("second".into(), &SpeechOptions::new());
        let ev2 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2))
        });
        assert!(ev2.iter().any(|e| matches!(e, SpeechEvent::Started { id } if *id == id2)));
        assert!(ev2.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2)));
        assert_eq!(conn_count.load(Ordering::SeqCst), 2);
        assert_eq!(engine.state(), SpeechState::Idle);

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_list_voices_timeout_fails_handshake() {
        let sock_path = temp_sock_path("voices-timeout");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept client");
            let mut writer = stream.try_clone().expect("clone stream");
            let mut reader = BufReader::new(stream);
            let mut line = String::new();
            loop {
                line.clear();
                if reader.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.starts_with("SET SELF CLIENT_NAME") {
                    write_reply(&mut writer, b"208 OK\r\n");
                } else if trimmed == "LIST SYNTHESIS_VOICES" {
                    let _ok = release_rx.recv_timeout(Duration::from_secs(3)).is_ok();
                    break;
                } else {
                    write_reply(&mut writer, b"200 OK\r\n");
                }
            }
        });

        let sock_str = sock_path.to_string_lossy().into_owned();
        let engine = SpeechEngine::new(None, move |sink| {
            LinuxBackend::with_endpoint_and_timeout(
                SsipEndpoint::Unix(sock_str),
                Duration::from_millis(150),
                sink,
            )
        });
        assert!(!engine.is_available(), "LIST SYNTHESIS_VOICES timeout must fail handshake");
        let _ok = release_tx.send(()).is_ok();
        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_send_cmd_racing_writer_drain_never_drops_speak() {
        use std::sync::atomic::AtomicBool;

        let sock_path = temp_sock_path("send-drain-race");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let (rate_seen_tx, rate_seen_rx) = mpsc::channel::<()>();
        let conn_count = Arc::new(AtomicUsize::new(0));
        let srv_conns = conn_count.clone();

        let server = thread::spawn(move || {
            let (stream1, _) = listener.accept().expect("accept conn 1");
            srv_conns.fetch_add(1, Ordering::SeqCst);
            let mut writer1 = stream1.try_clone().expect("clone conn 1");
            let mut reader1 = BufReader::new(stream1);
            let mut line = String::new();
            loop {
                line.clear();
                if reader1.read_line(&mut line).unwrap_or(0) == 0 {
                    break;
                }
                let trimmed = line.trim_end_matches(['\r', '\n']);
                if trimmed.starts_with("SET SELF CLIENT_NAME") {
                    write_reply(&mut writer1, b"208 OK\r\n");
                } else if trimmed == "LIST SYNTHESIS_VOICES" {
                    write_reply(&mut writer1, b"249-Mock\ten_US\tnone\r\n249 OK\r\n");
                } else if trimmed.starts_with("SET SELF RATE") {
                    // Stall without replying until client shuts down conn 1 after timeout.
                    let _ok = rate_seen_tx.send(()).is_ok();
                } else {
                    write_reply(&mut writer1, b"200 OK\r\n");
                }
            }
            drop(writer1);
            drop(reader1);

            if let Ok((stream2, _)) = listener.accept() {
                srv_conns.fetch_add(1, Ordering::SeqCst);
                serve_normal_conn(stream2, 91, true, None);
            }
        });

        let arm_send = Arc::new(AtomicBool::new(false));
        let arm_drain = Arc::new(AtomicBool::new(true));
        let (in_send_tx, in_send_rx) = mpsc::channel::<()>();
        let (drained_tx, drained_rx) = mpsc::channel::<()>();
        let (send_done_tx, send_done_rx) = mpsc::channel::<()>();

        let before_send_lock: Arc<dyn Fn() + Send + Sync> = {
            let arm_send = arm_send.clone();
            let drained_rx = Mutex::new(drained_rx);
            Arc::new(move || {
                if arm_send.swap(false, Ordering::AcqRel) {
                    let _ok = in_send_tx.send(()).is_ok();
                    let _ok = drained_rx
                        .lock()
                        .expect("lock drained_rx")
                        .recv_timeout(Duration::from_secs(3))
                        .is_ok();
                }
            })
        };
        let after_drain: Arc<dyn Fn() + Send + Sync> = {
            let arm_drain = arm_drain.clone();
            let send_done_rx = Mutex::new(send_done_rx);
            Arc::new(move || {
                if arm_drain.swap(false, Ordering::AcqRel) {
                    let _ok = drained_tx.send(()).is_ok();
                    // Hold `cmd_rx` open briefly after `drain_buffered()` so an unsynchronized
                    // `send_cmd` sends onto the dying channel before `cmd_rx` drops.
                    let _ok = send_done_rx
                        .lock()
                        .expect("lock send_done_rx")
                        .recv_timeout(Duration::from_millis(120))
                        .is_ok();
                }
            })
        };

        let sock_str = sock_path.to_string_lossy().into_owned();
        let engine = SpeechEngine::new(None, move |sink| {
            LinuxBackend::with_endpoint_timeout_and_hooks(
                SsipEndpoint::Unix(sock_str),
                Duration::from_millis(80),
                Some(before_send_lock),
                Some(after_drain),
                sink,
            )
        });
        assert!(engine.is_available());

        let _id1 = engine.speak("first".into(), &SpeechOptions::new().rate(1.25));
        assert!(rate_seen_rx.recv_timeout(Duration::from_secs(3)).is_ok());

        arm_send.store(true, Ordering::Release);
        let engine_t = engine.clone();
        let speaker = thread::spawn(move || {
            let id2 = engine_t.speak("second".into(), &SpeechOptions::new());
            let _ok = send_done_tx.send(()).is_ok();
            id2
        });
        assert!(in_send_rx.recv_timeout(Duration::from_secs(3)).is_ok());

        let id2 = speaker.join().expect("join speaker thread");
        let events = wait_until(&engine, Duration::from_secs(2), |evs| {
            evs.iter().any(|e| {
                matches!(e, SpeechEvent::Finished { id } | SpeechEvent::Failed { id, .. } if *id == id2)
            })
        });
        assert!(
            events.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2)),
            "second utterance must not be silently dropped during writer drain: events={events:?}"
        );
        assert!(events.iter().any(|e| matches!(e, SpeechEvent::Started { id } if *id == id2)));
        assert_eq!(conn_count.load(Ordering::SeqCst), 2);
        assert_eq!(engine.state(), SpeechState::Idle);

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }
}