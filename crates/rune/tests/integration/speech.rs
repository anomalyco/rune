//! Integration tests for Rune's opt-in `speech` feature (`crates/rune-speech`).

#[test]
fn speech_feature_is_opt_in_and_off_by_default() {
    let manifest = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/Cargo.toml"))
        .expect("read crates/rune/Cargo.toml");
    assert!(
        manifest.contains(r#"speech = ["dep:rune-speech"]"#),
        "crates/rune/Cargo.toml must define opt-in speech feature"
    );
    let default_line = manifest
        .lines()
        .find(|l| l.trim_start().starts_with("default = ["))
        .expect("crates/rune/Cargo.toml must define default features");
    assert!(
        !default_line.contains(r#""speech""#),
        "speech must stay off by default in crates/rune/Cargo.toml: {default_line}"
    );
}

#[cfg(feature = "speech")]
#[test]
fn fake_speech_step_word_drives_text_highlight_in_runtime() {
    use rune::speech::{FakeSpeech, Speech, SpeechEvent, SpeechOptions, SpeechState};
    use rune::{Color, Cx, El, Env, Runtime, TextHighlight, TextStyle, col, text};

    struct Reader {
        body: String,
        speech: Speech,
    }

    fn view(s: &Reader, _cx: &mut Cx<Reader>) -> El {
        let mut body = text(s.body.clone())
            .key("article")
            .font(TextStyle::new(16.0, 400.0).lh(24.0))
            .wrap()
            .w_full();
        if let Some((_id, range)) = s.speech.active_word() {
            body = body.text_highlight(
                TextHighlight::new(range, Color::srgb(0xFF_E6_40)).key("spoken-word"),
            );
        }
        col().w_full().h_full().padding(16.0).child(body)
    }

    let fake = FakeSpeech::new();
    let speech = Speech::fake(&fake);
    let body = "Hello café world".to_owned();
    let id = speech.speak(body.clone(), &SpeechOptions::new());

    let mut rt = Runtime::new(
        Reader { body: body.clone(), speech: speech.clone() },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(
        rt.elements().iter().all(|e| e.key.as_deref() != Some("spoken-word")),
        "no word highlight before the first boundary event"
    );

    let mut prev_x = -1.0f32;
    for expected in ["Hello", "café", "world"] {
        let range = fake.step_word().expect("next word");
        assert_eq!(&body[range.clone()], expected);
        assert_eq!(speech.active_word(), Some((id, range)));

        rt.update(|_, _| {});
        rt.frame(1.0 / 60.0);
        let mark = rt
            .elements()
            .into_iter()
            .find(|e| e.key.as_deref() == Some("spoken-word"))
            .unwrap_or_else(|| panic!("expected spoken-word highlight for {expected:?}"));
        assert!(mark.rect[2] > 0.0 && mark.rect[3] > 0.0, "non-empty highlight rect for {expected:?}");
        assert!(
            mark.rect[0] > prev_x,
            "highlight x should advance across words: prev={prev_x}, now={}",
            mark.rect[0]
        );
        prev_x = mark.rect[0];
    }

    assert!(fake.finish_active());
    assert_eq!(speech.state(), SpeechState::Idle);
    assert_eq!(speech.active_word(), None);
    let events = speech.take_events();
    assert!(events.contains(&SpeechEvent::Started { id }));
    assert!(events.contains(&SpeechEvent::Finished { id }));

    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert!(
        rt.elements().iter().all(|e| e.key.as_deref() != Some("spoken-word")),
        "highlight clears once speech finishes"
    );
}