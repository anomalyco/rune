use rune::accesskit::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextEdit, TextStyle, col, el, row, text_input};

use super::{
    DEFAULT_SCRUB_RATE, Draft, DraftEvent, DraftState, Int64Codec, NumberField, NumberFieldLens,
    NumberFieldSpec, NumberFieldState, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase,
    ScrubState, format_number, parse_commit_number, parse_draft, round_to_decimals, step_draft,
    step_scrub,
};

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_state(node: &serde_json::Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|arr| arr.iter().any(|s| s == state))
}

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
}

#[test]
fn spec_parse_format_commit_and_step_math() {
    assert_eq!(parse_draft("", None), Draft::Empty);
    assert_eq!(parse_draft("-", None), Draft::Intermediate);
    assert_eq!(parse_draft("1.", Some(2)), Draft::Intermediate);
    assert_eq!(parse_draft("1.", Some(0)), Draft::Invalid);
    assert_eq!(parse_draft("12.5", Some(2)), Draft::Number(12.5));
    assert_eq!(parse_commit_number("NaN"), None);
    assert_eq!(parse_commit_number("1e3"), None);
    assert_eq!(format_number(-0.0, Some(2), true), "0.00");
    assert_eq!(format_number(1.50, Some(2), false), "1.5");
    assert_eq!(round_to_decimals(0.1 + 0.2, 1), 0.3);

    let spec = NumberFieldSpec::normalized(Some(0.0), Some(10.0), 0.5, Some(2.0), Some(1), false, false);
    let mut s = NumberFieldState::new(Some(1.0));
    assert_eq!(s.as_i64(), Some(1));

    // Live edit out of bounds flags draft invalid without overwriting accepted value.
    s.edit_mut().replace_text("99");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    assert_eq!(s.value(), Some(1.0));

    // Commit clamps and settles.
    let out = spec.commit(&mut s, false);
    assert_eq!(out.changed, Some(Some(10.0)));
    assert_eq!(out.committed, Some(Some(10.0)));
    assert_eq!((s.value(), s.text(), s.is_invalid()), (Some(10.0), "10", false));

    // Second blur on synced state commits nothing.
    let noop = spec.commit(&mut s, false);
    assert_eq!(noop.committed, None);

    // Stepping by ±10 uses page_step.
    let (ch, com) = spec.step_by(&mut s, -10);
    assert_eq!((ch, com), (Some(Some(8.0)), Some(8.0)));
    assert_eq!(s.text(), "8");

    // Draft machine method parity.
    let mut ds = DraftState::default();
    assert!(step_draft(&mut ds, DraftEvent::CommitAsked { force: false }).is_empty());
    ds.step(DraftEvent::Edited { invalid: true });
    assert!(ds.is_invalid());
    assert!(!ds.step(DraftEvent::CommitAsked { force: false }).is_empty());
    ds.step(DraftEvent::Settled);
    assert_eq!(ds, DraftState::Synced);
}

#[test]
fn scrub_state_machine_lifecycle_modifiers_and_cancel() {
    let spec = NumberFieldSpec::normalized(Some(0.0), Some(100.0), 1.0, None, Some(1), false, true);
    let ctx = ScrubContext { spec, rate: DEFAULT_SCRUB_RATE, current_value: Some(10.0), current_text: "10" };
    let mut st = ScrubState::Idle;

    // Click inside dead zone focuses input.
    assert!(st.step(ScrubEvent::Down { point: [20.0, 10.0] }, ctx).is_empty());
    assert!(st.step(ScrubEvent::Move { point: [22.0, 10.0], shift: false, alt: false }, ctx).is_empty());
    assert_eq!(
        st.step(ScrubEvent::Up { point: [22.0, 10.0], cancelled: false, escaped: false }, ctx)
            .into_iter()
            .collect::<Vec<_>>(),
        vec![ScrubEffect::FocusInput],
    );

    // Drag past dead zone emits Began + Changed, then Escape restores starting state.
    assert!(step_scrub(&mut st, ScrubEvent::Down { point: [20.0, 10.0] }, ctx).is_empty());
    let moved: Vec<_> = step_scrub(
        &mut st,
        ScrubEvent::Move { point: [28.0, 10.0], shift: false, alt: false },
        ctx,
    )
    .into_iter()
    .collect();
    assert_eq!(moved, vec![ScrubEffect::Began(10.0), ScrubEffect::Changed(12.0)]);

    // Shift multiplies delta by 10x without jumping previous accumulator.
    let fast: Vec<_> = step_scrub(
        &mut st,
        ScrubEvent::Move { point: [32.0, 10.0], shift: true, alt: false },
        ctx,
    )
    .into_iter()
    .collect();
    assert_eq!(fast, vec![ScrubEffect::Changed(22.0)]);

    let cancelled: Vec<_> = step_scrub(
        &mut st,
        ScrubEvent::Up { point: [32.0, 10.0], cancelled: true, escaped: true },
        ctx,
    )
    .into_iter()
    .collect();
    assert_eq!(
        cancelled,
        vec![ScrubEffect::Cancelled {
            start_numeric: 10.0,
            restore_value: Some(10.0),
            restore_text: "10".to_owned(),
            changed: true,
        }]
    );
    assert_eq!(st, ScrubState::Idle);
}

#[test]
fn headless_number_field_aria_keys_steppers_scrub_and_disabled() {
    struct App {
        nf: NumberFieldState,
        disabled: bool,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        scrubs: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        NumberField::new(&s.nf)
            .label("Quantity")
            .range(0.0..=20.0)
            .step(1.0)
            .page_step(5.0)
            .integer()
            .disabled(s.disabled)
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(text_input(s.nf.edit(), TextStyle::new(14.0, 400.0)).single_line().key("input").size(140.0, 28.0))
            .decrement_button(el().key("dec").size(24.0, 28.0))
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit(|s: &mut App| &mut s.nf)
            .on_change(|s: &mut App, v| s.changes.push(v))
            .on_commit(|s: &mut App, v| s.commits.push(v))
            .on_scrub(|s: &mut App, v, phase, _| s.scrubs.push((v, phase)))
            .build()
    }

    let mut rt = Runtime::new(
        App {
            nf: NumberFieldState::new(Some(5.0)),
            disabled: false,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let tree = rt.accessibility_json();
    let spin = find_a11y(&tree, "input").expect("spinbutton node");
    assert_eq!(spin["role"], "spin-button");
    assert_eq!(spin["name"], "Quantity");
    assert_eq!(spin["range"], serde_json::json!([5.0, 0.0, 20.0, 1.0]));

    // Click to focus and step with Up/Down/PageUp/PageDown.
    let ir = rect_of(&rt, "input");
    rt.pointer_move(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_down(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_up(ir[0] + 10.0, ir[1] + 14.0);
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.nf.value(), Some(6.0));
    press_key(&mut rt, Key::PageUp);
    assert_eq!(rt.state.nf.value(), Some(11.0));
    press_key(&mut rt, Key::PageDown);
    assert_eq!(rt.state.nf.value(), Some(6.0));
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.nf.value(), Some(5.0));

    // Assistive SetValue / Increment / Decrement.
    assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(14.6))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(15.0));
    assert!(rt.accessibility_action("input", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(16.0));

    // Stepper button press decrements.
    let dec = rect_of(&rt, "dec");
    rt.pointer_move(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(15.0));

    // Scrub target drag adjusts value and emits Began/Changed/Ended.
    let h = rect_of(&rt, "handle");
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(18.0));
    assert_eq!(
        rt.state.scrubs,
        vec![(15.0, ScrubPhase::Began), (18.0, ScrubPhase::Changed), (18.0, ScrubPhase::Ended)]
    );

    // Disabled strips stepper & scrub handlers and sets disabled state.
    rt.update(|s, _| {
        s.disabled = true;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
    });
    rt.frame(0.0);
    let tree = rt.accessibility_json();
    assert!(has_state(find_a11y(&tree, "input").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "dec").unwrap(), "disabled"));
    assert!(has_state(find_a11y(&tree, "inc").unwrap(), "disabled"));
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(18.0));
    assert!(rt.state.commits.is_empty());
}

#[test]
fn decimal_separator_parses_configured_and_dot_and_normalizes_output() {
    // Default separator remains '.' and still rejects ','.
    let default_spec = NumberFieldSpec::normalized(None, None, 0.5, None, Some(2), false, true);
    assert_eq!(default_spec.decimal_separator, '.');
    let mut s = NumberFieldState::empty();
    s.edit_mut().replace_text("1,5");
    assert_eq!(default_spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());

    // Comma separator accepts both ',' and '.' (at most one total) and formats with ','.
    let spec = NumberFieldSpec::normalized(Some(-100.0), Some(100.0), 0.5, None, Some(2), false, true)
        .decimal_separator(',');
    assert_eq!(spec.decimal_separator, ',');
    assert_eq!(spec.format(1.5), "1,5");
    assert_eq!(spec.format(2.0), "2");
    assert_eq!(spec.format(-0.0), "0");
    assert_eq!(
        NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), true, true)
            .decimal_separator(',')
            .format(-0.0),
        "0,00"
    );

    // Intermediate drafts accepted for both ',' and '.'.
    for inter in ["-", "+", ",", "-,", "+,", ".", "-.", "+.", "12,", "12.", "-0,"] {
        let mut st = NumberFieldState::empty();
        st.edit_mut().replace_text(inter);
        assert_eq!(spec.apply_input_change(&mut st), None, "inter={inter}");
        assert!(!st.is_invalid(), "inter={inter} should stay valid while typing");
    }

    // Complete drafts with ',' or '.' update value and canonical committed_text with ','.
    for (raw, want_val, want_canon) in [
        ("1,5", 1.5, "1,5"),
        ("1.5", 1.5, "1,5"),
        (",5", 0.5, "0,5"),
        (".5", 0.5, "0,5"),
        ("-,25", -0.25, "-0,25"),
        ("-.25", -0.25, "-0,25"),
        ("42", 42.0, "42"),
    ] {
        let mut st = NumberFieldState::empty();
        st.edit_mut().replace_text(raw);
        assert_eq!(spec.apply_input_change(&mut st), Some(Some(want_val)), "raw={raw}");
        assert!(!st.is_invalid(), "raw={raw}");
        assert_eq!(st.committed_text(), Some(want_canon), "raw={raw}");
        // Live edit text is not overwritten while typing.
        assert_eq!(st.text(), raw, "raw={raw}");
        // Committing normalizes live text to the configured separator.
        let out = spec.commit(&mut st, false);
        assert_eq!(out.changed, None, "raw={raw}");
        assert_eq!(out.committed, Some(Some(want_val)), "raw={raw}");
        assert_eq!(st.text(), want_canon, "raw={raw}");
    }

    // Multiple or mixed decimal separators are rejected.
    for bad in ["1,2,3", "1.2.3", "1.2,3", "1,2.3", "1.000,5", ".,", ",.", "1,,2", "1..2"] {
        let mut st = NumberFieldState::new(Some(3.0));
        st.edit_mut().replace_text(bad);
        assert_eq!(spec.apply_input_change(&mut st), None, "bad={bad}");
        assert!(st.is_invalid(), "bad={bad} must be invalid");
        assert_eq!(st.value(), Some(3.0), "bad={bad}");
    }

    // Excess decimal places flagged invalid while typing for both ',' and '.', rounded on commit.
    let mut excess = NumberFieldState::empty();
    excess.edit_mut().replace_text("1,236");
    assert_eq!(spec.apply_input_change(&mut excess), None);
    assert!(excess.is_invalid());
    let out = spec.commit(&mut excess, true);
    assert_eq!(out.committed, Some(Some(1.24)));
    assert_eq!(excess.text(), "1,24");

    excess.edit_mut().replace_text("2.345");
    assert_eq!(spec.apply_input_change(&mut excess), None);
    assert!(excess.is_invalid());
    let out = spec.commit(&mut excess, true);
    assert_eq!(out.committed, Some(Some(2.35)));
    assert_eq!(excess.text(), "2,35");

    // Integer mode rejects both ',' and '.'.
    let int_spec = NumberFieldSpec::normalized(None, None, 1.0, None, Some(0), false, true)
        .decimal_separator(',');
    for bad in [",", ".", "1,", "1.", "1,5", "1.5"] {
        let mut st = NumberFieldState::empty();
        st.edit_mut().replace_text(bad);
        assert_eq!(int_spec.apply_input_change(&mut st), None, "int bad={bad}");
        assert!(st.is_invalid(), "int bad={bad}");
    }

    // Stepping, at_min/at_max, set_numeric, and scrubbing normalize to ','.
    let bounded = NumberFieldSpec::normalized(Some(0.0), Some(10.0), 0.25, None, Some(2), true, true)
        .decimal_separator(',');
    let mut st = NumberFieldState::empty();
    st.edit_mut().replace_text("0,00");
    assert!(bounded.at_min(&st));
    st.edit_mut().replace_text("10,00");
    assert!(bounded.at_max(&st));
    st.edit_mut().replace_text("1,5");
    let (_, com) = bounded.step_by(&mut st, 1);
    assert_eq!(com, Some(1.75));
    assert_eq!(st.text(), "1,75");
    assert_eq!(bounded.set_numeric(&mut st, 2.5), Some((Some(Some(2.5)), Some(2.5))));
    assert_eq!(st.text(), "2,50");
    bounded.apply_scrub(&mut st, 3.0);
    assert_eq!(st.text(), "3,00");

    // Multi-byte UTF-8 decimal separator (Arabic decimal separator U+066B).
    let arabic = NumberFieldSpec::normalized(None, None, 0.5, None, Some(2), false, true)
        .decimal_separator('\u{066B}');
    assert_eq!(arabic.format(12.75), "12\u{066B}75");
    let mut ar = NumberFieldState::empty();
    ar.edit_mut().replace_text("12\u{066B}75");
    assert_eq!(arabic.apply_input_change(&mut ar), Some(Some(12.75)));
    ar.edit_mut().replace_text("12.5");
    assert_eq!(arabic.apply_input_change(&mut ar), Some(Some(12.5)));
    arabic.commit(&mut ar, true);
    assert_eq!(ar.text(), "12\u{066B}5");
    ar.edit_mut().replace_text("12\u{066B}5.1");
    assert_eq!(arabic.apply_input_change(&mut ar), None);
    assert!(ar.is_invalid());

    // Invalid separators (digits, signs, whitespace, control) fall back to '.'.
    for bad_sep in ['0', '9', '+', '-', ' ', '\t', '\n', '\0', '\u{00A0}'] {
        let fb = NumberFieldSpec::normalized(None, None, 1.0, None, Some(2), false, true)
            .decimal_separator(bad_sep);
        assert_eq!(fb.decimal_separator, '.', "bad_sep={bad_sep:?}");
    }
}

#[test]
fn exact_value_preserved_when_text_matches_formatted_or_reverts() {
    let exact = 141.421_356_237_309_5;
    let spec = NumberFieldSpec::normalized(Some(0.0), Some(1000.0), 1.0, None, Some(3), false, false)
        .decimal_separator(',');

    // Unedited Enter preserves exact f64, suppresses changed, and still reports committed.
    let mut s = NumberFieldState::empty();
    s.set_value_formatted(Some(exact), spec.format(exact));
    assert_eq!(s.text(), "141,421");
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));
    assert_eq!(s.text(), "141,421");
    assert_eq!(s.committed_text(), Some("141,421"));

    // Invalid edit followed by blur revert preserves exact value without firing changed.
    s.edit_mut().replace_text("abc");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    assert_eq!(s.value(), Some(exact));
    let out = spec.commit(&mut s, false);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));
    assert_eq!(s.text(), "141,421");

    // Disallowed empty edit followed by Enter revert preserves exact value.
    s.edit_mut().replace_text("");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));
    assert_eq!(s.text(), "141,421");

    // Intermediate edit followed by blur revert preserves exact value.
    s.edit_mut().replace_text("-");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());
    let out = spec.commit(&mut s, false);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));
    assert_eq!(s.text(), "141,421");

    // Typing extra invalid digit then backspacing back to formatted display preserves exact value.
    s.edit_mut().replace_text("141,4219");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    s.edit_mut().replace_text("141,421");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());
    assert_eq!(s.value(), Some(exact));
    let out = spec.commit(&mut s, false);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.value(), Some(exact));

    // Leading/trailing whitespace around formatted text preserves exact value and trims on commit.
    s.edit_mut().replace_text(" 141,421 ");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(!s.is_invalid());
    assert_eq!(s.value(), Some(exact));
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(exact)));
    assert_eq!(s.text(), "141,421");

    // Boundary display-rounded in-bounds value stays valid and exact (9.9999 formats as "10").
    let tight = NumberFieldSpec::normalized(Some(0.0), Some(9.9999), 1.0, None, Some(3), false, false);
    let mut b = NumberFieldState::empty();
    b.set_value_formatted(Some(9.9999), "10");
    assert_eq!(tight.apply_input_change(&mut b), None);
    assert!(!b.is_invalid());
    let out = tight.commit(&mut b, true);
    assert_eq!(out.changed, None);
    assert_eq!(out.committed, Some(Some(9.9999)));

    // Out-of-bounds exact value is clamped on Enter and on invalid revert (not preserved).
    let mut oob = NumberFieldState::empty();
    oob.set_value_formatted(Some(1000.0004), "1000");
    let out = spec.commit(&mut oob, true);
    assert_eq!(out.changed, Some(Some(1000.0)));
    assert_eq!(out.committed, Some(Some(1000.0)));
    assert_eq!(oob.value(), Some(1000.0));

    let mut oob_rev = NumberFieldState::empty();
    oob_rev.set_value_formatted(Some(1500.421), "1500,421");
    oob_rev.edit_mut().replace_text("nope");
    spec.apply_input_change(&mut oob_rev);
    let out = spec.commit(&mut oob_rev, false);
    assert_eq!(out.changed, Some(Some(1000.0)));
    assert_eq!(oob_rev.value(), Some(1000.0));

    // Actually editing to a new value updates state.value and emits changed.
    s.edit_mut().replace_text("141,4219");
    spec.apply_input_change(&mut s);
    let out = spec.commit(&mut s, true);
    assert_eq!(out.changed, Some(Some(141.422)));
    assert_eq!(out.committed, Some(Some(141.422)));
    assert_eq!(s.value(), Some(141.422));
    assert_eq!(s.text(), "141,422");
}

#[test]
fn headless_number_field_decimal_separator_and_exact_enter_end_to_end() {
    struct App {
        nf: NumberFieldState,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        NumberField::new(&s.nf)
            .label("Coordinate")
            .decimals(3)
            .step(0.5)
            .decimal_separator(',')
            .allow_empty(false)
            .input(
                text_input(s.nf.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .on_edit(|s: &mut App| &mut s.nf)
            .on_change(|s: &mut App, v| s.changes.push(v))
            .on_commit(|s: &mut App, v| s.commits.push(v))
            .on_commit_text(|s: &mut App, t| s.commit_texts.push(t.map(str::to_owned)))
            .build()
    }

    let exact = 141.421_356;
    let mut nf = NumberFieldState::empty();
    nf.set_value_formatted(Some(exact), "141,421");
    let mut rt = Runtime::new(
        App { nf, changes: vec![], commits: vec![], commit_texts: vec![] },
        view,
        (200.0, 60.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let ir = rect_of(&rt, "input");
    rt.pointer_move(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_down(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_up(ir[0] + 10.0, ir[1] + 14.0);
    rt.frame(1.0 / 60.0);

    // Unedited Enter: on_change stays empty, on_commit fires with exact value.
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.nf.value(), Some(exact));
    assert_eq!(rt.state.nf.text(), "141,421");
    assert!(rt.state.changes.is_empty());
    assert_eq!(rt.state.commits, vec![Some(exact)]);
    assert_eq!(rt.state.commit_texts, vec![Some("141,421".to_owned())]);

    // Step up normalizes output with ','.
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.nf.value(), Some(141.921));
    assert_eq!(rt.state.nf.text(), "141,921");

    // Replace with ASCII dot float and commit -> normalized to ','.
    rt.update(|s, _| {
        s.nf.edit_mut().replace_text("");
    });
    rt.frame(1.0 / 60.0);
    for ch in "25.75".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(25.75));
    assert_eq!(rt.state.nf.text(), "25.75");
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.nf.value(), Some(25.75));
    assert_eq!(rt.state.nf.text(), "25,75");
    assert_eq!(rt.state.nf.committed_text(), Some("25,75"));
}

#[test]
fn headless_number_field_on_edit_opt_f64_some_and_same_turn_none_dismissal() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        controlled: Option<f64>,
        close_on_scrub_began: bool,
        close_on_change: bool,
        declines: usize,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        scrubs: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let mut nf = NumberField::new(snap)
            .label("Amount")
            .range(0.0..=100.0)
            .step(1.0)
            .integer()
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .decrement_button(el().key("dec").size(24.0, 28.0))
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit_opt(|a: &mut App| {
                if a.dialog.is_none() {
                    a.declines += 1;
                }
                a.dialog.as_mut()
            })
            .on_change(|a: &mut App, v| {
                a.changes.push(v);
                if a.close_on_change {
                    a.dialog = None;
                }
            })
            .on_commit(|a: &mut App, v| a.commits.push(v))
            .on_scrub(|a: &mut App, v, phase, _| {
                a.scrubs.push((v, phase));
                if a.close_on_scrub_began && phase == ScrubPhase::Began {
                    a.dialog = None;
                }
            });
        if let Some(cv) = s.controlled {
            nf = nf.controlled_value(Some(cv));
        }
        col().size(260.0, 80.0).child(nf.build()).child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .size(140.0, 28.0)
                .on_edit(|a: &mut App| &mut a.other),
        )
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(5.0))),
            fallback: NumberFieldState::new(Some(99.0)),
            other: TextEdit::new("keep"),
            controlled: Some(10.0),
            close_on_scrub_began: false,
            close_on_change: false,
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Controlled sync + stepper press when `Some`.
    let inc = rect_of(&rt, "inc");
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(11.0));
    assert_eq!(rt.state.changes, vec![Some(11.0)]);
    assert_eq!(rt.state.commits, vec![Some(11.0)]);

    // Uncontrolled typing, submit, keyboard step, scrub, and a11y when `Some`.
    rt.update(|s, _| {
        s.controlled = None;
        s.changes.clear();
        s.commits.clear();
        s.dialog.as_mut().unwrap().edit_mut().replace_text("");
    });
    rt.frame(1.0 / 60.0);
    let ir = rect_of(&rt, "input");
    rt.pointer_move(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_down(ir[0] + 10.0, ir[1] + 14.0);
    rt.pointer_up(ir[0] + 10.0, ir[1] + 14.0);
    rt.frame(1.0 / 60.0);
    for ch in "25".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(25.0));
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(26.0));

    let h = rect_of(&rt, "handle");
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(29.0));
    assert_eq!(
        rt.state.scrubs,
        vec![(26.0, ScrubPhase::Began), (29.0, ScrubPhase::Changed), (29.0, ScrubPhase::Ended)]
    );

    assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(40.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(40.0));
    assert!(rt.accessibility_action("input", Action::Increment, None));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(41.0));

    // Mid-turn dismissal inside `on_scrub` on `Began` drops trailing `Changed` without panicking.
    rt.update(|s, _| {
        s.scrubs.clear();
        s.declines = 0;
        s.close_on_scrub_began = true;
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.scrubs, vec![(41.0, ScrubPhase::Began)]);
    assert!(rt.state.declines > 0);
    assert_eq!(rt.state.fallback.value(), Some(99.0));

    // Mid-turn dismissal inside `on_change` during typing followed by submit drops cleanly.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(1.0));
        nf.edit_mut().focused = true;
        nf.edit_mut().set_caret(1);
        s.dialog = Some(nf);
        s.close_on_scrub_began = false;
        s.close_on_change = true;
        s.changes.clear();
        s.commits.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Text("2".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.changes, vec![Some(12.0)]);
    assert!(rt.state.commits.is_empty());

    // Re-open focused with `controlled_value`, then drop `dialog = None` before firing every path
    // in the same turn (typing, step, submit, stepper press, scrub drag/move, a11y, blur).
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(12.0));
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.controlled = Some(12.0);
        s.close_on_change = false;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    let root_r = rect_of(&rt, "nf-root");
    let dec = rect_of(&rt, "dec");
    let other = rect_of(&rt, "other");

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("7".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Backspace, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_move(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 26.0, hy);
    rt.pointer_up(h[0] + 26.0, hy);
    rt.pointer_move(root_r[0] + 40.0, root_r[1] + 14.0);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(50.0)));
    let _ = rt.accessibility_action("input", Action::Increment, None);
    rt.pointer_move(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_down(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_up(other[0] + 10.0, other[1] + 14.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale events must have consulted the fallible lens");
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.value(), Some(99.0));
    assert!(!rt.state.fallback.is_focused());
    assert!(rt.state.other.focused);
}

#[test]
fn headless_number_field_on_edit_opt_codec_and_from_erased_opt() {
    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        controlled_text: Option<String>,
        close_on_scrub_began: bool,
        declines: usize,
        changes: Vec<Option<String>>,
        commits: Vec<Option<String>>,
        scrubs: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let lens = NumberFieldLens::from_erased_opt(|sa| {
            let a = sa.downcast::<App>();
            if a.dialog.is_none() {
                a.declines += 1;
            }
            a.dialog.as_mut()
        });
        let mut nf = NumberField::new(snap)
            .label("Count")
            .codec(Int64Codec::new().range(0..=100))
            .scrub(true)
            .scrub_rate(4.0)
            .container(row().key("nf-root").size(220.0, 28.0))
            .scrub_target(el().key("handle").size(24.0, 28.0))
            .input(
                text_input(snap.edit(), TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("input")
                    .size(140.0, 28.0),
            )
            .decrement_button(el().key("dec").size(24.0, 28.0))
            .increment_button(el().key("inc").size(24.0, 28.0))
            .on_edit_lens(lens)
            .on_change_text(|a: &mut App, t| a.changes.push(t.map(str::to_owned)))
            .on_commit_text(|a: &mut App, t| a.commits.push(t.map(str::to_owned)))
            .on_scrub_text(|a: &mut App, t, phase, _| {
                a.scrubs.push((t.map(str::to_owned), phase));
                if a.close_on_scrub_began && phase == ScrubPhase::Began {
                    a.dialog = None;
                }
            });
        if let Some(ct) = &s.controlled_text {
            nf = nf.controlled_text(Some(ct.as_str()));
        }
        col().size(260.0, 80.0).child(nf.build()).child(
            text_input(&s.other, TextStyle::new(14.0, 400.0))
                .single_line()
                .key("other")
                .size(140.0, 28.0)
                .on_edit(|a: &mut App| &mut a.other),
        )
    }

    let codec = Int64Codec::new().range(0..=100);
    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::with_codec(Some("10"), &codec)),
            fallback: NumberFieldState::with_codec(Some("77"), &codec),
            other: TextEdit::new("other"),
            controlled_text: Some("20".to_owned()),
            close_on_scrub_began: false,
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Controlled codec sync + stepper press when `Some`.
    let inc = rect_of(&rt, "inc");
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().committed_text(), Some("21"));

    // Mid-turn dismissal inside `on_scrub_text` drops trailing codec scrub effects cleanly.
    rt.update(|s, _| {
        s.controlled_text = None;
        s.scrubs.clear();
        s.declines = 0;
        s.close_on_scrub_began = true;
    });
    rt.frame(1.0 / 60.0);
    let h = rect_of(&rt, "handle");
    let hy = h[1] + h[3] * 0.5;
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 22.0, hy);
    rt.pointer_up(h[0] + 22.0, hy);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.scrubs, vec![(Some("21".to_owned()), ScrubPhase::Began)]);
    assert!(rt.state.declines > 0);

    // Same-turn `None` dismissal across Escape, typing, step, submit, stepper, scrub, a11y, blur.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::with_codec(Some("30"), &codec);
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.controlled_text = Some("30".to_owned());
        s.close_on_scrub_began = false;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    let root_r = rect_of(&rt, "nf-root");
    let dec = rect_of(&rt, "dec");
    let other = rect_of(&rt, "other");

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("5".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_move(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_down(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_up(inc[0] + 12.0, inc[1] + 14.0);
    rt.pointer_move(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_down(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_up(dec[0] + 12.0, dec[1] + 14.0);
    rt.pointer_move(h[0] + 10.0, hy);
    rt.pointer_down(h[0] + 10.0, hy);
    rt.pointer_move(h[0] + 26.0, hy);
    rt.pointer_up(h[0] + 26.0, hy);
    rt.pointer_move(root_r[0] + 40.0, root_r[1] + 14.0);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(60.0)));
    let _ = rt.accessibility_action("input", Action::Decrement, None);
    rt.pointer_move(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_down(other[0] + 10.0, other[1] + 14.0);
    rt.pointer_up(other[0] + 10.0, other[1] + 14.0);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale codec events must have consulted the fallible lens");
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.committed_text(), Some("77"));
    assert!(rt.state.other.focused);
}
