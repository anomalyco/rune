use rune::accesskit::{Action, ActionData};
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, TextStyle, el, row, text_input};

use super::{
    DEFAULT_SCRUB_RATE, Draft, DraftEvent, DraftState, NumberField, NumberFieldSpec,
    NumberFieldState, ScrubContext, ScrubEffect, ScrubEvent, ScrubPhase, ScrubState,
    format_number, parse_commit_number, parse_draft, round_to_decimals, step_draft, step_scrub,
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
