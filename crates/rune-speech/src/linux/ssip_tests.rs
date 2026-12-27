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
    assert!(!engine.voices_loaded());
    assert!(engine.is_available());
    assert!(engine.voices_loaded());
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
    use std::num::NonZeroU64;
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Barrier, Mutex, OnceLock, mpsc};
    use std::thread;
    use std::time::Duration;

    use crate::linux::LinuxBackend;
    use crate::linux::client::{Cmd, ConnSlot, detach_conn, new_test_conn, take_joinable, try_send_on_slot};
    use crate::model::UtteranceId;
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
    fn linux_detach_conn_and_try_send_slot_prevent_post_drain_drops() {
        let id1 = UtteranceId::from_non_zero(NonZeroU64::new(1).expect("non-zero"));
        let id2 = UtteranceId::from_non_zero(NonZeroU64::new(2).expect("non-zero"));

        // Send before detach_conn is visible to drain; send after detach_conn (while rx is still
        // alive and tx is still owned by `removed`) fails and leaves rx untouched.
        let (s1, _p1) = UnixStream::pair().expect("pair 1");
        let (conn1, rx1, disc1) = new_test_conn(s1);
        let slot = Mutex::new(ConnSlot { active: Some(conn1), retired: Vec::new() });
        assert!(try_send_on_slot(&slot, Cmd::Speak { id: id1, text: "first".into(), options: SpeechOptions::new() }).is_ok());
        let removed = detach_conn(&slot, &disc1);
        assert!(removed.is_some() && disc1.load(Ordering::Acquire) && slot.lock().expect("slot lock").active.is_none());
        let late_speak = try_send_on_slot(&slot, Cmd::Speak { id: id2, text: "late".into(), options: SpeechOptions::new() });
        assert!(late_speak.is_err());
        let (done_tx, _done_rx) = mpsc::sync_channel(1);
        assert!(try_send_on_slot(&slot, Cmd::Shutdown(done_tx)).is_err());
        assert!(matches!(rx1.try_recv(), Ok(Cmd::Speak { id, .. }) if id == id1));
        assert!(matches!(rx1.try_recv(), Err(mpsc::TryRecvError::Empty)));
        drop(removed);
        assert!(matches!(rx1.try_recv(), Err(mpsc::TryRecvError::Disconnected)));

        // Disconnected flag set under a live rx (e.g. reader_loop EOF) rejects send cleanly.
        let (s_eof, _p_eof) = UnixStream::pair().expect("pair eof");
        let (conn_eof, rx_eof, disc_eof) = new_test_conn(s_eof);
        disc_eof.store(true, Ordering::Release);
        let slot_eof = Mutex::new(ConnSlot { active: Some(conn_eof), retired: Vec::new() });
        assert!(try_send_on_slot(&slot_eof, Cmd::Pause).is_err());
        assert!(matches!(rx_eof.try_recv(), Err(mpsc::TryRecvError::Empty)));

        // Dropped receiver with disconnected == false rejects send and flips disconnected = true.
        let (s_dead, _p_dead) = UnixStream::pair().expect("pair dead");
        let (conn_dead, rx_dead, disc_dead) = new_test_conn(s_dead);
        drop(rx_dead);
        let slot_dead = Mutex::new(ConnSlot { active: Some(conn_dead), retired: Vec::new() });
        assert!(try_send_on_slot(&slot_dead, Cmd::Pause).is_err());
        assert!(disc_dead.load(Ordering::Acquire));

        // Arc::ptr_eq prevents a stale disconnect from clearing a replacement connection.
        let (s_a, _p_a) = UnixStream::pair().expect("pair a");
        let (conn_a, _rx_a, disc_a) = new_test_conn(s_a);
        drop(conn_a);
        let (s_b, _p_b) = UnixStream::pair().expect("pair b");
        let (conn_b, rx_b, disc_b) = new_test_conn(s_b);
        let slot_rep = Mutex::new(ConnSlot { active: Some(conn_b), retired: Vec::new() });
        assert!(detach_conn(&slot_rep, &disc_a).is_none());
        assert!(disc_a.load(Ordering::Acquire));
        assert!(!disc_b.load(Ordering::Acquire));
        assert!(slot_rep.lock().expect("slot lock").active.as_ref().is_some_and(|c| Arc::ptr_eq(&c.disconnected, &disc_b)));
        assert!(try_send_on_slot(&slot_rep, Cmd::Resume).is_ok());
        assert!(matches!(rx_b.try_recv(), Ok(Cmd::Resume)));
        assert!(detach_conn(&slot_rep, &disc_b).is_some());
        assert!(detach_conn(&slot_rep, &disc_b).is_none());

        // Concurrent send vs detach_conn + drain (keeping `removed` alive across drain):
        // every Ok(()) send is observed during drain; every Err never lands in rx.
        for _ in 0..64 {
            let (s, _p) = UnixStream::pair().expect("pair race");
            let (conn, rx, disc) = new_test_conn(s);
            let shared_slot = Arc::new(Mutex::new(ConnSlot { active: Some(conn), retired: Vec::new() }));
            let barrier = Arc::new(Barrier::new(2));
            let s_slot = shared_slot.clone();
            let s_bar = barrier.clone();
            let sender = thread::spawn(move || {
                s_bar.wait();
                try_send_on_slot(&s_slot, Cmd::Pause).is_ok()
            });
            barrier.wait();
            let detached = detach_conn(&shared_slot, &disc);
            let mut drained = 0usize;
            while rx.try_recv().is_ok() {
                drained += 1;
            }
            let sent = sender.join().expect("join sender");
            assert_eq!(drained, usize::from(sent));
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Empty)));
            drop(detached);
        }
    }

    fn make_test_engine(sock_path: &std::path::Path, timeout_ms: u64) -> (Arc<SpeechEngine>, Arc<LinuxBackend>) {
        let sock_str = sock_path.to_string_lossy().into_owned();
        let cell = Arc::new(OnceLock::new());
        let cc = cell.clone();
        let engine = SpeechEngine::new(None, move |sink| {
            let b = LinuxBackend::with_endpoint_and_timeout_arc(SsipEndpoint::Unix(sock_str), Duration::from_millis(timeout_ms), sink);
            let _ok = cc.set(b.clone()).is_ok();
            b as Arc<dyn crate::machine::SpeechBackend>
        });
        let backend = cell.get().expect("backend stored").clone();
        (engine, backend)
    }

    #[test]
    fn linux_writer_timeout_clears_conn_slot_before_reporting_failure() {
        let sock_path = temp_sock_path("timeout-clears-slot");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let (release_tx, release_rx) = mpsc::channel::<()>();

        let server = thread::spawn(move || {
            let (stream1, _) = listener.accept().expect("accept conn 1");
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
                    write_reply(&mut writer1, b"230 OK\r\n");
                } else {
                    write_reply(&mut writer1, b"200 OK\r\n");
                }
            }
            drop(writer1);
            drop(reader1);

            let (stream2, _) = listener.accept().expect("accept conn 2");
            serve_normal_conn(stream2, 91, true, None);
        });

        let (engine, backend) = make_test_engine(&sock_path, 100);
        assert!(engine.is_available());
        assert!(backend.has_conn());

        let id1 = engine.speak("stall".into(), &SpeechOptions::new());
        let ev1 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1))
        });
        assert!(ev1.iter().any(|e| matches!(e, SpeechEvent::Failed { id, .. } if *id == id1)));
        assert!(!backend.has_conn(), "writer_loop must clear conn slot before sink.on_failed");

        let _ok = release_tx.send(()).is_ok();
        let id2 = engine.speak("after".into(), &SpeechOptions::new());
        let ev2 = wait_until(&engine, Duration::from_secs(3), |evs| {
            evs.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2))
        });
        assert!(ev2.iter().any(|e| matches!(e, SpeechEvent::Finished { id } if *id == id2)));
        assert_eq!(engine.state(), SpeechState::Idle);

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_detach_conn_retires_handles_and_shutdown_joins_them() {
        let sock_path = temp_sock_path("unused-shutdown-retired");
        let (engine, backend) = make_test_engine(&sock_path, 100);

        let (w_tx, w_rx) = mpsc::channel::<()>();
        let (r_tx, r_rx) = mpsc::channel::<()>();
        let w_done = Arc::new(AtomicBool::new(false));
        let r_done = Arc::new(AtomicBool::new(false));
        let wd = w_done.clone();
        let rd = r_done.clone();
        let w_handle = thread::spawn(move || {
            let _ok = w_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            wd.store(true, Ordering::Release);
        });
        let r_handle = thread::spawn(move || {
            let _ok = r_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            rd.store(true, Ordering::Release);
        });
        let (w_id, r_id) = (w_handle.thread().id(), r_handle.thread().id());

        let (s, _p) = UnixStream::pair().expect("pair");
        let (mut conn, _rx, disc) = new_test_conn(s);
        conn.writer = Some(w_handle);
        conn.reader = Some(r_handle);
        backend.conn_slot().lock().expect("slot lock").active = Some(conn);

        let detached = detach_conn(backend.conn_slot(), &disc).expect("detached");
        assert!(detached.writer.is_none());
        assert!(detached.reader.is_none());
        drop(detached);
        {
            let guard = backend.conn_slot().lock().expect("slot lock");
            assert!(guard.active.is_none());
            assert_eq!(guard.retired.len(), 2);
            assert_eq!(guard.retired[0].thread().id(), w_id);
            assert_eq!(guard.retired[1].thread().id(), r_id);
        }

        let shut_bar = Arc::new(Barrier::new(2));
        let shut_done = Arc::new(AtomicBool::new(false));
        let sb = shut_bar.clone();
        let sd = shut_done.clone();
        let eng = engine.clone();
        let shut_thread = thread::spawn(move || {
            sb.wait();
            eng.shutdown();
            sd.store(true, Ordering::Release);
        });
        shut_bar.wait();
        thread::sleep(Duration::from_millis(20));
        assert!(!shut_done.load(Ordering::Acquire), "shutdown must wait for retired writer");

        let _ok = w_tx.send(()).is_ok();
        let deadline = rune_core::time::now() + Duration::from_secs(3);
        while !w_done.load(Ordering::Acquire) && rune_core::time::now() < deadline {
            thread::sleep(Duration::from_millis(5));
        }
        assert!(w_done.load(Ordering::Acquire));
        assert!(!shut_done.load(Ordering::Acquire), "shutdown must wait for retired reader");

        let _ok = r_tx.send(()).is_ok();
        shut_thread.join().expect("join shutdown");
        assert!(r_done.load(Ordering::Acquire));
        assert!(shut_done.load(Ordering::Acquire));
        assert!(backend.conn_slot().lock().expect("slot lock").retired.is_empty());
    }

    #[test]
    fn linux_ensure_connected_drains_and_joins_retired_handles() {
        let sock_path = temp_sock_path("ensure-retired");
        let _ok = std::fs::remove_file(&sock_path).is_ok();
        let listener = UnixListener::bind(&sock_path).expect("bind mock socket");
        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept client");
            serve_normal_conn(stream, 77, true, None);
        });

        let (engine, backend) = make_test_engine(&sock_path, 200);

        let (rel_tx, rel_rx) = mpsc::channel::<()>();
        let done = Arc::new(AtomicBool::new(false));
        let d = done.clone();
        backend.conn_slot().lock().expect("slot lock").retired.push(thread::spawn(move || {
            let _ok = rel_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            d.store(true, Ordering::Release);
        }));

        let bar = Arc::new(Barrier::new(2));
        let avail_done = Arc::new(AtomicBool::new(false));
        let b = bar.clone();
        let ad = avail_done.clone();
        let eng = engine.clone();
        let t = thread::spawn(move || {
            b.wait();
            assert!(eng.is_available());
            ad.store(true, Ordering::Release);
        });
        bar.wait();
        thread::sleep(Duration::from_millis(20));
        assert!(!avail_done.load(Ordering::Acquire), "ensure_connected must join retired handle");

        let _ok = rel_tx.send(()).is_ok();
        t.join().expect("join is_available");
        assert!(done.load(Ordering::Acquire));
        assert!(backend.conn_slot().lock().expect("slot lock").retired.is_empty());

        // Fast path (already live) also drains newly retired handles.
        let done2 = Arc::new(AtomicBool::new(false));
        let d2 = done2.clone();
        backend.conn_slot().lock().expect("slot lock").retired.push(thread::spawn(move || {
            d2.store(true, Ordering::Release);
        }));
        assert!(engine.is_available());
        assert!(done2.load(Ordering::Acquire));
        assert!(backend.conn_slot().lock().expect("slot lock").retired.is_empty());

        engine.shutdown();
        let _ok = server.join().is_ok();
        let _ok = std::fs::remove_file(&sock_path).is_ok();
    }

    #[test]
    fn linux_reentrant_workers_defer_all_retired_joins_for_external_shutdown() {
        let (engine, backend) = make_test_engine(&temp_sock_path("unused-reentrant-both"), 100);
        let ((arm_w_tx, arm_w_rx), (arm_r_tx, arm_r_rx)) = (mpsc::channel::<()>(), mpsc::channel::<()>());
        let ((rel_w_tx, rel_w_rx), (rel_r_tx, rel_r_rx)) = (mpsc::channel::<()>(), mpsc::channel::<()>());
        let (done_tx, done_rx) = mpsc::channel::<()>();
        let (w_done, r_done, sync_bar) = (Arc::new(AtomicBool::new(false)), Arc::new(AtomicBool::new(false)), Arc::new(Barrier::new(2)));
        let (bw, ew, wd, dw, bar_w) = (backend.clone(), engine.clone(), w_done.clone(), done_tx.clone(), sync_bar.clone());
        let writer = thread::spawn(move || {
            let _ok = arm_w_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            assert!(!ew.is_available()); // retires both writer and reader from disconnected active conn without joining reader
            let _ok = arm_r_tx.send(()).is_ok();
            bar_w.wait();
            assert!(take_joinable(&mut bw.conn_slot().lock().expect("slot lock")).is_empty());
            assert!(!ew.is_available());
            let _ok = dw.send(()).is_ok();
            let _ok = rel_w_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            wd.store(true, Ordering::Release);
        });
        let (br, er, rd, dr, bar_r) = (backend.clone(), engine.clone(), r_done.clone(), done_tx, sync_bar);
        let reader = thread::spawn(move || {
            let _ok = arm_r_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            bar_r.wait();
            assert!(take_joinable(&mut br.conn_slot().lock().expect("slot lock")).is_empty());
            assert!(!er.is_available());
            let _ok = dr.send(()).is_ok();
            let _ok = rel_r_rx.recv_timeout(Duration::from_secs(3)).is_ok();
            rd.store(true, Ordering::Release);
        });
        let (w_id, r_id) = (writer.thread().id(), reader.thread().id());
        let (s, _p) = UnixStream::pair().expect("pair");
        let (mut conn, _rx, disc) = new_test_conn(s);
        disc.store(true, Ordering::Release);
        (conn.writer, conn.reader) = (Some(writer), Some(reader));
        backend.conn_slot().lock().expect("slot lock").active = Some(conn);
        let _ok = arm_w_tx.send(()).is_ok();
        assert!(done_rx.recv_timeout(Duration::from_secs(3)).is_ok() && done_rx.recv_timeout(Duration::from_secs(3)).is_ok());
        {
            let g = backend.conn_slot().lock().expect("slot lock");
            assert!(g.active.is_none() && g.retired.len() == 2 && g.retired[0].thread().id() == w_id && g.retired[1].thread().id() == r_id);
        }
        let (bar, shut_done) = (Arc::new(Barrier::new(2)), Arc::new(AtomicBool::new(false)));
        let (sb, sd, es) = (bar.clone(), shut_done.clone(), engine.clone());
        let shut = thread::spawn(move || { sb.wait(); es.shutdown(); sd.store(true, Ordering::Release); });
        bar.wait();
        thread::sleep(Duration::from_millis(20));
        assert!(!shut_done.load(Ordering::Acquire), "external shutdown must wait for both retired workers");
        let _ok = rel_w_tx.send(()).is_ok(); let _ok = rel_r_tx.send(()).is_ok();
        shut.join().expect("join shutdown");
        assert!(w_done.load(Ordering::Acquire) && r_done.load(Ordering::Acquire) && backend.conn_slot().lock().expect("slot lock").retired.is_empty());
    }

    #[test]
    fn linux_worker_reaps_finished_retired_peer_only() {
        let fin = thread::spawn(|| {});
        let dl = rune_core::time::now() + Duration::from_secs(3);
        while !fin.is_finished() && rune_core::time::now() < dl { thread::sleep(Duration::from_millis(5)); }
        assert!(fin.is_finished());
        let ((rel_tx, rel_rx), (arm_tx, arm_rx), (done_tx, done_rx)) = (mpsc::channel(), mpsc::channel(), mpsc::channel());
        let live = thread::spawn(move || { let _ok = rel_rx.recv().is_ok(); });
        let (fin_id, live_id) = (fin.thread().id(), live.thread().id());
        let slot = Arc::new(Mutex::new(ConnSlot { active: None, retired: vec![fin, live] }));
        let sw = slot.clone();
        let worker = thread::spawn(move || {
            assert!(arm_rx.recv_timeout(Duration::from_secs(3)).is_ok());
            let ready = take_joinable(&mut sw.lock().expect("slot lock"));
            assert!(ready.len() == 1 && ready[0].thread().id() == fin_id);
            for h in ready { assert!(h.join().is_ok()); }
            assert!(take_joinable(&mut sw.lock().expect("slot lock")).is_empty());
            let _ok = done_tx.send(()).is_ok();
        });
        let w_id = worker.thread().id();
        slot.lock().expect("slot lock").retired.push(worker);
        let _ok = arm_tx.send(()).is_ok();
        assert!(done_rx.recv_timeout(Duration::from_secs(3)).is_ok());
        assert_eq!(slot.lock().expect("slot lock").retired.iter().map(|h| h.thread().id()).collect::<Vec<_>>(), vec![live_id, w_id]);
        let _ok = rel_tx.send(()).is_ok();
        let rem = take_joinable(&mut slot.lock().expect("slot lock"));
        for h in rem { assert!(h.join().is_ok()); }
    }
}