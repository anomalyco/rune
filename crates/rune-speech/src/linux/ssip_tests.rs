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