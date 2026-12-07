use rune::accesskit::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, el, row};

use super::{
    CodecDraft, FixedDecimalCodec, NumberField, NumberFieldCodec, NumberFieldSpec as Spec,
    NumberFieldState, ScrubPhase,
};

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
        .rect
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

fn type_str<S: 'static>(rt: &mut Runtime<S>, text: &str) {
    for ch in text.chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
}

#[test]
fn alternate_decimal_separator_spec_accepts_input_formats_with_primary() {
    let spec = Spec::normalized(None, None, 0.5, None, Some(2), false, true)
        .alternate_decimal_separator(',');
    assert_eq!(spec.decimal_separator, '.');
    assert_eq!(spec.alternate_decimal_separator, Some(','));

    let mut s = NumberFieldState::empty();
    s.edit_mut().replace_text(",");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());

    s.edit_mut().replace_text("-,");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());

    s.edit_mut().replace_text("1,");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());

    s.edit_mut().replace_text("1,5");
    assert_eq!(spec.apply_input_change(&mut s), Some(Some(1.5)));
    assert!(!s.is_invalid());
    assert_eq!(s.text(), "1,5");
    assert_eq!(s.value(), Some(1.5));
    assert_eq!(s.committed_text(), Some("1.5"));

    // Commit reformats with primary '.' separator.
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(1.5)));
    assert_eq!(s.text(), "1.5");
    assert_eq!(s.committed_text(), Some("1.5"));

    // Stepping from an alternate-separator draft parses and formats with '.'.
    s.edit_mut().replace_text("1,5");
    let (ch, com) = spec.step_by(&mut s, 1);
    assert_eq!((ch, com), (Some(Some(2.0)), Some(2.0)));
    assert_eq!(s.text(), "2");

    // Leading alternate separator parses cleanly.
    s.edit_mut().replace_text(",25");
    assert_eq!(spec.apply_input_change(&mut s), Some(Some(0.25)));
    assert_eq!(s.committed_text(), Some("0.25"));

    // Mixed or duplicate separators are rejected.
    for bad in ["1,2.3", "1.2,3", "1,,5", ",,"] {
        s.edit_mut().replace_text(bad);
        assert_eq!(spec.apply_input_change(&mut s), None, "{bad}");
        assert!(s.is_invalid(), "{bad}");
    }
}

#[test]
fn alternate_decimal_separator_integer_rounding_and_sanitization() {
    let int_spec = Spec::normalized(None, None, 1.0, None, Some(0), false, true)
        .alternate_decimal_separator(',');
    let mut s = NumberFieldState::new(Some(3.0));
    for bad in [",", "1,", "1,5"] {
        s.edit_mut().replace_text(bad);
        assert_eq!(int_spec.apply_input_change(&mut s), None, "{bad}");
        assert!(s.is_invalid(), "{bad}");
    }

    let round_spec = Spec::normalized(None, None, 0.01, None, Some(2), true, true)
        .alternate_decimal_separator(',');
    s.edit_mut().replace_text("1,234");
    assert_eq!(round_spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    let out = round_spec.commit(&mut s, true);
    assert_eq!(out.committed, Some(Some(1.23)));
    assert_eq!(s.text(), "1.23");

    // Invalid / redundant alternate separators normalize to None.
    for sep in ['.', '0', '9', '+', '-', ' ', '\n', '\t', '\u{00A0}'] {
        let sp = Spec::normalized(None, None, 1.0, None, None, false, true)
            .alternate_decimal_separator(sep);
        assert_eq!(sp.alternate_decimal_separator, None, "{sep:?}");
    }

    // Custom primary + alternate (and multi-byte Unicode) separators.
    let custom = Spec::normalized(None, None, 0.5, None, Some(2), false, true)
        .decimal_separator(',')
        .alternate_decimal_separator(';');
    s.edit_mut().replace_text("4;25");
    assert_eq!(custom.apply_input_change(&mut s), Some(Some(4.25)));
    assert_eq!(s.committed_text(), Some("4,25"));
    assert_eq!(custom.commit(&mut s, true).committed, Some(Some(4.25)));
    assert_eq!(s.text(), "4,25");

    let arabic = Spec::normalized(None, None, 0.5, None, Some(2), false, true)
        .alternate_decimal_separator('\u{066B}');
    s.edit_mut().replace_text("7\u{066B}5");
    assert_eq!(arabic.apply_input_change(&mut s), Some(Some(7.5)));
    assert_eq!(arabic.commit(&mut s, true).committed, Some(Some(7.5)));
    assert_eq!(s.text(), "7.5");
}

#[test]
fn alternate_decimal_separator_preserves_exact_value_on_unedited_commit() {
    let spec = Spec::normalized(None, None, 0.5, None, Some(3), false, true)
        .alternate_decimal_separator(',');
    let exact = 141.421_356;
    let mut s = NumberFieldState::empty();
    s.set_value_formatted(Some(exact), "141.421");
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));
    assert_eq!(s.text(), "141.421");
}

#[test]
fn fixed_decimal_codec_alternate_decimal_separator() {
    let codec = FixedDecimalCodec::new(2).alternate_decimal_separator(',');
    assert_eq!(codec.parse_scaled("12,34"), Some(1234));
    assert_eq!(codec.parse_scaled("12.34"), Some(1234));
    assert_eq!(codec.parse_scaled("12,3.4"), None);
    assert_eq!(codec.parse_scaled_rounded("12,345"), Some(1235));
    assert_eq!(codec.parse_draft("12,"), CodecDraft::Intermediate);
    assert_eq!(codec.parse_draft("12,5"), CodecDraft::Valid("12.5".to_owned()));
    assert_eq!(codec.commit("12,345", None), Some("12.35".to_owned()));
    assert_eq!(codec.to_f64("12,5"), Some(12.5));

    let eu = FixedDecimalCodec::new(2)
        .decimal_separator(',')
        .alternate_decimal_separator(';');
    assert_eq!(eu.parse_draft("9;25"), CodecDraft::Valid("9,25".to_owned()));
    assert_eq!(eu.commit("9;25", None), Some("9,25".to_owned()));
    assert_eq!(eu.to_f64("9;25"), Some(9.25));
}

#[test]
fn controlled_value_renders_lazy_syncs_and_preserves_active_draft() {
    struct App {
        field: NumberFieldState,
        model: Option<f64>,
        accept_commit: bool,
        commits: Vec<Option<f64>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(240.0, 120.0)
            .child(
                NumberField::new(&s.field)
                    .label("Width")
                    .range(0.0..=100.0)
                    .step(1.0)
                    .decimals(2)
                    .controlled_value(s.model)
                    .select_all_on_focus(true)
                    .on_edit(|a: &mut App| &mut a.field)
                    .on_commit(|a: &mut App, v| {
                        a.commits.push(v);
                        if a.accept_commit {
                            a.model = v;
                        }
                    })
                    .build()
                    .size(160.0, 28.0),
            )
            .child(el().key("other").size(80.0, 28.0).focusable(true))
    }

    let mut rt = Runtime::new(
        App {
            field: NumberFieldState::empty(),
            model: Some(10.0),
            accept_commit: false,
            commits: vec![],
        },
        view,
        (240.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Wiring reflects canonical model even before any mutation of `field`.
    let w = NumberField::new(&rt.state.field)
        .range(0.0..=10.0)
        .controlled_value(Some(10.0))
        .wiring();
    assert_eq!(w.display_edit().text, "10");
    assert!(w.increment_disabled());
    assert!(!w.decrement_disabled());

    // External model update while unfocused updates displayed text without focusing.
    rt.update(|s, _| s.model = Some(25.5));
    rt.frame(1.0 / 60.0);
    let w2 = NumberField::new(&rt.state.field).controlled_value(rt.state.model).wiring();
    assert_eq!(w2.display_edit().text, "25.5");

    // Tab lazily syncs `field` from `model` and selects all of the synced text.
    press_key(&mut rt, Key::Tab);
    assert!(rt.state.field.is_focused());
    assert_eq!(rt.state.field.value(), Some(25.5));
    assert_eq!(rt.state.field.text(), "25.5");
    assert_eq!(rt.state.field.edit().selected(), "25.5");

    // Typing replaces selection; external model update while focused does NOT clobber draft.
    type_str(&mut rt, "7.");
    assert_eq!(rt.state.field.text(), "7.");
    rt.update(|s, _| s.model = Some(99.0));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text(), "7.");
    let wf = NumberField::new(&rt.state.field).controlled_value(rt.state.model).wiring();
    assert_eq!(wf.display_edit().text, "7.");

    // Blur while `accept_commit == false`: commit fires Some(7.0), unfocused display reverts to "99".
    press_key(&mut rt, Key::Tab);
    assert!(!rt.state.field.is_focused());
    assert_eq!(rt.state.commits, vec![Some(7.0)]);
    let wr = NumberField::new(&rt.state.field).controlled_value(rt.state.model).wiring();
    assert_eq!(wr.display_edit().text, "99");

    // Non-finite values normalize to empty, -0.0 normalizes to "0".
    let w_nan = NumberField::new(&rt.state.field).controlled_value(Some(f64::NAN)).wiring();
    assert_eq!(w_nan.display_edit().text, "");
    let w_neg0 = NumberField::new(&rt.state.field).controlled_value(Some(-0.0)).wiring();
    assert_eq!(w_neg0.display_edit().text, "0");

    // Exact-value preservation on controlled unedited Enter.
    let exact = 1.23456;
    rt.update(|s, _| {
        s.accept_commit = true;
        s.commits.clear();
        s.model = Some(exact);
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.field.text(), "1.23");
    assert_eq!(rt.state.field.value(), Some(exact));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.commits, vec![Some(exact)]);
    assert_eq!(rt.state.model, Some(exact));
}

#[test]
fn controlled_value_stepper_a11y_and_scrub_sync_when_unfocused() {
    struct App {
        field: NumberFieldState,
        model: Option<f64>,
        scrub_events: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        NumberField::new(&s.field)
            .label("Angle")
            .range(0.0..=100.0)
            .step(1.0)
            .scrub(true)
            .scrub_rate(4.0)
            .controlled_value(s.model)
            .container(row().size(240.0, 32.0))
            .scrub_target(el().key("handle").size(24.0, 32.0))
            .decrement_button(el().key("dec").size(24.0, 32.0))
            .increment_button(el().key("inc").size(24.0, 32.0))
            .on_edit(|a: &mut App| &mut a.field)
            .on_commit(|a: &mut App, v| a.model = v)
            .on_scrub(|a: &mut App, v, p, _| {
                a.scrub_events.push((v, p));
                if matches!(p, ScrubPhase::Changed | ScrubPhase::Ended) {
                    a.model = Some(v);
                }
            })
            .build()
    }

    let mut rt = Runtime::new(
        App { field: NumberFieldState::new(Some(0.0)), model: Some(10.0), scrub_events: vec![] },
        view,
        (240.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Clicking increment while unfocused steps from controlled 10 -> 11 (not stale 0 -> 1).
    let inc = rect_of(&rt, "inc");
    rt.pointer_move(inc[0] + 12.0, inc[1] + 16.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 16.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.model, Some(11.0));
    assert_eq!(rt.state.field.value(), Some(11.0));

    // A11y Increment after external model update syncs from 40 -> 41.
    rt.update(|s, _| s.model = Some(40.0));
    rt.frame(1.0 / 60.0);
    assert!(rt.accessibility_action("input", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.model, Some(41.0));

    // A11y SetValue on unfocused controlled field syncs and emits updated value.
    assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(50.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.model, Some(50.0));

    // Scrub starting unfocused after external update to 20.0 scrubs from 20.0 and restores 20.0 on Esc.
    rt.update(|s, _| {
        s.model = Some(20.0);
        s.scrub_events.clear();
    });
    rt.frame(1.0 / 60.0);
    let h = rect_of(&rt, "handle");
    let (hx, hy) = (h[0] + 12.0, h[1] + 16.0);
    rt.pointer_move(hx, hy);
    rt.pointer_down(hx, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field.is_scrubbing());
    assert_eq!(rt.state.field.value(), Some(20.0));
    // Move past dead zone (+12 pt = +3 steps).
    rt.pointer_move(hx + 12.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.field.value().unwrap() > 20.0);
    // Cancel via Escape restores 20.0.
    press_key(&mut rt, Key::Escape);
    assert!(!rt.state.field.is_scrubbing());
    assert_eq!(rt.state.field.value(), Some(20.0));
    assert_eq!(rt.state.field.text(), "20");
    assert_eq!(rt.state.scrub_events.last().map(|&(_, p)| p), Some(ScrubPhase::Cancelled));
}

#[test]
fn controlled_text_preserves_verbatim_and_supports_codec() {
    let stale = NumberFieldState::new(Some(1.0));

    // f64 mode: controlled_text displays verbatim even with decimals(2).
    let w = NumberField::new(&stale).decimals(2).controlled_text(Some("1.500")).wiring();
    assert_eq!(w.display_edit().text, "1.500");

    // Empty / None clears display.
    let w_empty = NumberField::new(&stale).controlled_text(Some("")).wiring();
    assert_eq!(w_empty.display_edit().text, "");
    let w_none = NumberField::new(&stale).controlled_text(None).wiring();
    assert_eq!(w_none.display_edit().text, "");

    // Codec mode with controlled_text & controlled_value.
    let codec = FixedDecimalCodec::new(2).fixed_decimals(true);
    let wc = NumberField::new(&stale).codec(codec).controlled_text(Some("42.50")).wiring();
    assert_eq!(wc.display_edit().text, "42.50");

    let wv = NumberField::new(&stale).codec(codec).controlled_value(Some(3.25)).wiring();
    assert_eq!(wv.display_edit().text, "3.25");

    // Runtime stepping on controlled codec field syncs before stepping.
    struct App {
        field: NumberFieldState,
        text: Option<String>,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        NumberField::new(&s.field)
            .codec(FixedDecimalCodec::new(2).fixed_decimals(true))
            .controlled_text(s.text.as_deref())
            .container(row().size(200.0, 32.0))
            .increment_button(el().key("inc").size(24.0, 32.0))
            .on_edit(|a: &mut App| &mut a.field)
            .on_commit_text(|a: &mut App, t| a.text = t.map(str::to_owned))
            .build()
    }
    let mut rt = Runtime::new(
        App { field: NumberFieldState::empty(), text: Some("42.50".to_owned()) },
        view,
        (200.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let inc = rect_of(&rt, "inc");
    rt.pointer_move(inc[0] + 12.0, inc[1] + 16.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 16.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 16.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.text.as_deref(), Some("42.51"));
}
