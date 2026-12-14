use rune::render::{KIND_LAYER, KIND_LAYER_END};
use rune::{Color, Cx, El, Env, Runtime, col};

use crate::headless::number_field::{
    Draft, NumberFieldSpec as Spec, format_number, parse_commit_number, parse_draft,
    round_to_decimals,
};
use super::{NumberField, NumberFieldState};
use crate::{Kit, State};

#[test]
fn parse_draft_distinguishes_empty_intermediate_valid_and_invalid() {
    assert_eq!(parse_draft("", None), Draft::Empty);
    assert_eq!(parse_draft("   ", None), Draft::Empty);
    assert_eq!(parse_draft("-", None), Draft::Intermediate);
    assert_eq!(parse_draft("+", None), Draft::Intermediate);
    assert_eq!(parse_draft(".", None), Draft::Intermediate);
    assert_eq!(parse_draft("-.", None), Draft::Intermediate);
    assert_eq!(parse_draft("1.", None), Draft::Intermediate);
    assert_eq!(parse_draft("-12.", Some(2)), Draft::Intermediate);

    assert_eq!(parse_draft("0", None), Draft::Number(0.0));
    assert_eq!(parse_draft("-0", None), Draft::Number(0.0));
    assert_eq!(parse_draft(".5", None), Draft::Number(0.5));
    assert_eq!(parse_draft("-.5", None), Draft::Number(-0.5));
    assert_eq!(parse_draft("42.75", Some(2)), Draft::Number(42.75));

    // Integer mode rejects decimal points while typing.
    assert_eq!(parse_draft(".", Some(0)), Draft::Invalid);
    assert_eq!(parse_draft("1.", Some(0)), Draft::Invalid);
    assert_eq!(parse_draft("-", Some(0)), Draft::Intermediate);

    // Non-numeric and non-finite strings are rejected.
    for bad in ["abc", "1.2.3", "--1", "NaN", "inf", "-inf", "1e5"] {
        assert_eq!(parse_draft(bad, None), Draft::Invalid, "{bad}");
        assert_eq!(parse_commit_number(bad), None, "{bad}");
    }
}

#[test]
fn format_and_rounding_avoid_negative_zero_and_float_noise() {
    assert_eq!(format_number(-0.0, None, false), "0");
    assert_eq!(format_number(-0.0001, Some(2), true), "0.00");
    assert_eq!(format_number(1.5, Some(2), false), "1.5");
    assert_eq!(format_number(1.5, Some(2), true), "1.50");
    assert_eq!(format_number(2.0, Some(2), false), "2");
    assert_eq!(format_number(2.0, Some(0), false), "2");
    assert_eq!(round_to_decimals(0.1 + 0.2, 1), 0.3);
}

#[test]
fn stepping_eliminates_binary_float_drift_and_clamps() {
    let spec = Spec::normalized(None, None, 0.1, None, None, false, true);
    let mut s = NumberFieldState::new(Some(0.1));
    spec.step_by(&mut s, 1);
    assert_eq!((s.value(), s.text()), (Some(0.2), "0.2"));
    spec.step_by(&mut s, 1);
    assert_eq!((s.value(), s.text()), (Some(0.3), "0.3"));
    spec.step_by(&mut s, -1);
    assert_eq!((s.value(), s.text()), (Some(0.2), "0.2"));
}

#[test]
fn stepping_from_empty_follows_bounds() {
    let unbounded = Spec::normalized(None, None, 0.25, None, Some(2), false, true);
    let mut s = NumberFieldState::empty();
    unbounded.step_by(&mut s, 1);
    assert_eq!((s.value(), s.text()), (Some(0.25), "0.25"));

    let mut s = NumberFieldState::empty();
    unbounded.step_by(&mut s, -1);
    assert_eq!((s.value(), s.text()), (Some(-0.25), "-0.25"));

    let bounded = Spec::normalized(Some(10.0), Some(60.0), 1.0, Some(5.0), Some(0), false, true);
    let mut s = NumberFieldState::empty();
    bounded.step_by(&mut s, 1);
    assert_eq!((s.value(), s.text()), (Some(10.0), "10"));
    bounded.step_by(&mut s, 10);
    assert_eq!((s.value(), s.text()), (Some(15.0), "15"));
}

#[test]
fn empty_is_distinct_from_zero_and_required_reverts() {
    let optional = Spec::normalized(None, None, 1.0, None, None, false, true);
    let mut s = NumberFieldState::new(Some(0.0));
    assert_eq!(s.value(), Some(0.0));
    assert!(!s.is_empty());

    s.edit_mut().replace_text("");
    assert_eq!(optional.apply_input_change(&mut s), Some(None));
    assert_eq!(s.value(), None);
    assert!(s.is_empty());

    s.edit_mut().replace_text("0");
    assert_eq!(optional.apply_input_change(&mut s), Some(Some(0.0)));
    assert_eq!(s.value(), Some(0.0));

    let required = Spec::normalized(Some(1.0), Some(10.0), 1.0, None, Some(0), false, false);
    let mut r = NumberFieldState::new(Some(5.0));
    r.edit_mut().replace_text("");
    assert_eq!(required.apply_input_change(&mut r), None);
    assert!(r.is_invalid());
    assert_eq!(r.value(), Some(5.0));
    let out = required.commit(&mut r, true);
    assert_eq!(out.committed, Some(Some(5.0)));
    assert_eq!((r.value(), r.text(), r.is_invalid()), (Some(5.0), "5", false));
}

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("no element with key {key:?}"))
}

fn find_path<S: 'static>(rt: &Runtime<S>, suffix: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("no element ending with {suffix:?}"))
}

fn has_outline<S: 'static>(rt: &Runtime<S>, key: &str, color: Color) -> bool {
    let r = find(rt, key).rect;
    let want = [color.r, color.g, color.b, color.a];
    rt.instances.iter().any(|i| {
        let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
        cx >= r[0] && cx <= r[0] + r[2] && cy >= r[1] && cy <= r[1] + r[3] && i.border == want
    })
}

fn box_ink<S: 'static>(rt: &Runtime<S>, key: &str) -> usize {
    let r = find(rt, key).rect;
    rt.instances
        .iter()
        .filter(|i| {
            i.params[1] != KIND_LAYER
                && i.params[1] != KIND_LAYER_END
                && {
                    let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
                    cx >= r[0] && cx <= r[0] + r[2] && cy >= r[1] && cy <= r[1] + r[3] && i.rect[2] >= r[2] - 0.5
                }
        })
        .count()
}

fn glyph_opacity<S: 'static>(rt: &Runtime<S>, path_suffix: &str) -> f32 {
    let r = find_path(rt, path_suffix).rect;
    let glyph = rt
        .instances
        .iter()
        .find(|i| {
            // Match by glyph centre: DirectWrite ClearType 3x1 masks add a 1 px left filter apron
            // (`bounds.left == -1`), placing the first glyph's quad left edge at `r[0] - 1`.
            i.params[1] == rune::render::KIND_GLYPH && {
                let (cx, cy) = (i.rect[0] + i.rect[2] * 0.5, i.rect[1] + i.rect[3] * 0.5);
                cx >= r[0] && cx < r[0] + r[2] && cy >= r[1] && cy < r[1] + r[3]
            }
        })
        .unwrap_or_else(|| panic!("no glyph inside {path_suffix:?}"));
    let mut opacity = vec![1.0f32];
    for i in rt.instances.iter().take_while(|i| !std::ptr::eq(*i, glyph)) {
        if i.params[1] == KIND_LAYER {
            opacity.push(opacity.last().unwrap() * i.fill[3]);
        }
        if i.params[1] == KIND_LAYER_END {
            opacity.pop();
        }
    }
    glyph.fill[3] * opacity.last().unwrap()
}

fn draft_invalid_state() -> NumberFieldState {
    let spec = Spec::normalized(None, None, 1.0, None, None, false, true);
    let mut s = NumberFieldState::new(Some(5.0));
    s.edit_mut().replace_text("abc");
    assert_eq!(spec.apply_input_change(&mut s), None);
    assert!(s.is_invalid());
    s
}

#[test]
fn plain_number_field_neighbor_states_unchanged() {
    struct S {
        rest: NumberFieldState,
        hover: NumberFieldState,
        invalid: NumberFieldState,
        draft_invalid: NumberFieldState,
        disabled: NumberFieldState,
        focused: NumberFieldState,
        forced: Option<Color>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.invalid_text = false;
        k.forced = s.forced;
        col()
            .padding(12.0)
            .gap(12.0)
            .child(NumberField::new(&s.rest).plain().build(&k).key("rest"))
            .child(NumberField::new(&s.hover).plain().state(State::Hover).build(&k).key("hover"))
            .child(NumberField::new(&s.invalid).plain().invalid(true).state(State::Hover).build(&k).key("invalid"))
            .child(NumberField::new(&s.draft_invalid).plain().build(&k).key("draft-invalid"))
            .child(
                NumberField::new(&s.disabled)
                    .plain()
                    .invalid(true)
                    .state(State::Focus)
                    .disabled(true)
                    .build(&k)
                    .key("disabled"),
            )
            .child(NumberField::new(&s.focused).plain().build(&k).key("focused"))
    }

    let mut focused = NumberFieldState::new(Some(42.0));
    focused.edit_mut().focused = true;
    let mut disabled = NumberFieldState::new(Some(7.0));
    disabled.edit_mut().focused = true;
    let mut rt = Runtime::new(
        S {
            rest: NumberFieldState::new(Some(1.0)),
            hover: NumberFieldState::new(Some(2.0)),
            invalid: NumberFieldState::new(Some(3.0)),
            draft_invalid: draft_invalid_state(),
            disabled,
            focused,
            forced: None,
        },
        view,
        (360.0, 360.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Without forced colors, plain NumberField draws no box chrome in any state.
    for key in ["rest", "hover", "invalid", "draft-invalid", "disabled", "focused"] {
        assert_eq!(box_ink(&rt, key), 0, "{key} plain NumberField draws no box chrome without forced colors");
    }
    assert_eq!(find_path(&rt, "rest/value/input").text_color, Some(k.c.text_base));
    assert_eq!(find_path(&rt, "hover/value/input").text_color, Some(k.c.text_base));
    assert_eq!(find_path(&rt, "invalid/value/input").text_color, Some(k.c.danger.fg));
    assert_eq!(find_path(&rt, "draft-invalid/value/input").text_color, Some(k.c.danger.fg));
    assert_eq!(find_path(&rt, "disabled/value/input").text_color, Some(k.c.text_base));
    assert_eq!(find_path(&rt, "focused/value/input").text_color, Some(k.c.text_base));
    assert!((glyph_opacity(&rt, "disabled/value/input") - 0.5).abs() < 0.01);

    // In forced-colors mode, rest/hover/invalid/draft-invalid/disabled draw no outline; live focused draws it.
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.instant();
    });
    rt.frame(0.0);
    for key in ["rest", "hover", "invalid", "draft-invalid", "disabled"] {
        assert!(!has_outline(&rt, key, highlight), "{key} plain NumberField must not draw forced outline");
        assert_eq!(box_ink(&rt, key), 0, "{key} plain NumberField must draw no box ink in forced colors");
    }
    assert!(has_outline(&rt, "focused", highlight), "live focused plain NumberField draws forced outline");
}

#[test]
fn plain_number_field_state_focus_draws_forced_colors_outline() {
    struct S {
        nf: NumberFieldState,
        nf_invalid: NumberFieldState,
        nf_disabled: NumberFieldState,
        forced: Option<Color>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.forced = s.forced;
        col()
            .padding(12.0)
            .gap(12.0)
            .child(NumberField::new(&s.nf).plain().state(State::Focus).build(&k).key("nf-focus"))
            .child(
                NumberField::new(&s.nf_invalid)
                    .plain()
                    .invalid(true)
                    .state(State::Focus)
                    .build(&k)
                    .key("nf-focus-invalid"),
            )
            .child(
                NumberField::new(&s.nf_disabled)
                    .plain()
                    .state(State::Focus)
                    .disabled(true)
                    .build(&k)
                    .key("nf-disabled"),
            )
    }

    let mut rt = Runtime::new(
        S {
            nf: NumberFieldState::new(Some(15.0)),
            nf_invalid: NumberFieldState::new(Some(99.0)),
            nf_disabled: NumberFieldState::new(Some(7.0)),
            forced: None,
        },
        view,
        (360.0, 280.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Without forced colors, State::Focus plain NumberField draws no box chrome.
    assert_eq!(box_ink(&rt, "nf-focus"), 0, "plain NumberField State::Focus draws no outline when forced is None");
    assert_eq!(box_ink(&rt, "nf-focus-invalid"), 0, "invalid plain NumberField State::Focus draws no outline when forced is None");
    assert_eq!(box_ink(&rt, "nf-disabled"), 0, "disabled plain NumberField draws no outline when forced is None");

    // In forced-colors mode, State::Focus plain NumberField draws the highlight outline
    // (matching TextInput::plain and TextArea::plain), while disabled stays without an outline.
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.instant();
    });
    rt.frame(0.0);
    assert!(
        has_outline(&rt, "nf-focus", highlight),
        "plain NumberField State::Focus must draw forced-colors outline"
    );
    assert!(
        has_outline(&rt, "nf-focus-invalid", highlight),
        "invalid plain NumberField State::Focus must draw forced-colors outline"
    );
    assert_eq!(find_path(&rt, "nf-focus-invalid/value/input").text_color, Some(k.c.danger.fg));
    assert!(
        !has_outline(&rt, "nf-disabled", highlight),
        "disabled plain NumberField must not draw forced-colors outline"
    );
    assert_eq!(box_ink(&rt, "nf-disabled"), 0, "disabled plain NumberField draws no box ink in forced colors");
}

#[test]
fn boxed_number_field_neighbor_chrome_unchanged() {
    struct S {
        rest: NumberFieldState,
        hover: NumberFieldState,
        focus: NumberFieldState,
        live_focus: NumberFieldState,
        invalid: NumberFieldState,
        draft_invalid: NumberFieldState,
        disabled: NumberFieldState,
        forced: Option<Color>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.forced = s.forced;
        col()
            .padding(12.0)
            .gap(8.0)
            .child(NumberField::new(&s.rest).build(&k).key("nf-rest"))
            .child(NumberField::new(&s.hover).state(State::Hover).build(&k).key("nf-hover"))
            .child(NumberField::new(&s.focus).state(State::Focus).build(&k).key("nf-focus"))
            .child(NumberField::new(&s.live_focus).build(&k).key("nf-live-focus"))
            .child(NumberField::new(&s.invalid).invalid(true).build(&k).key("nf-invalid"))
            .child(NumberField::new(&s.draft_invalid).build(&k).key("nf-draft-invalid"))
            .child(
                NumberField::new(&s.disabled)
                    .invalid(true)
                    .state(State::Focus)
                    .disabled(true)
                    .build(&k)
                    .key("nf-disabled"),
            )
    }

    let mut live_focus = NumberFieldState::new(Some(10.0));
    live_focus.edit_mut().focused = true;
    let mut disabled = NumberFieldState::new(Some(7.0));
    disabled.edit_mut().focused = true;
    let mut rt = Runtime::new(
        S {
            rest: NumberFieldState::new(Some(1.0)),
            hover: NumberFieldState::new(Some(2.0)),
            focus: NumberFieldState::new(Some(3.0)),
            live_focus,
            invalid: NumberFieldState::new(Some(4.0)),
            draft_invalid: draft_invalid_state(),
            disabled,
            forced: None,
        },
        view,
        (360.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    assert_eq!(find(&rt, "nf-rest").fill, k.c.bg_base);
    assert_eq!(find(&rt, "nf-hover").fill, rune::theme::with_blend(false, || crate::over(k.c.hover, k.c.bg_base)));
    assert!(has_outline(&rt, "nf-focus", k.c.border_focus), "boxed Focus draws border_focus outline");
    assert!(has_outline(&rt, "nf-live-focus", k.c.border_focus), "boxed live focus draws border_focus outline");
    assert!(has_outline(&rt, "nf-invalid", k.c.danger.fg), "boxed Invalid draws danger.fg outline");
    assert!(has_outline(&rt, "nf-draft-invalid", k.c.danger.fg), "boxed draft invalid draws danger.fg outline");
    assert!(!has_outline(&rt, "nf-disabled", k.c.danger.fg), "boxed Disabled drops invalid outline");
    assert!(!has_outline(&rt, "nf-disabled", k.c.border_focus), "boxed Disabled drops focus outline");
    assert!((glyph_opacity(&rt, "nf-disabled/value/input") - 0.5).abs() < 0.01);

    // Forced-colors mode keeps exact boxed behavior across all states.
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.instant();
    });
    rt.frame(0.0);
    assert_eq!(find(&rt, "nf-rest").border_color, Some(k.c.text_base));
    assert!(!has_outline(&rt, "nf-rest", highlight));
    assert!(!has_outline(&rt, "nf-hover", highlight));
    assert!(has_outline(&rt, "nf-focus", highlight), "boxed forced-colors Focus draws highlight outline");
    assert!(has_outline(&rt, "nf-live-focus", highlight), "boxed forced-colors live focus draws highlight outline");
    assert_eq!(find(&rt, "nf-invalid").border_color, Some(k.c.text_base));
    assert!(!has_outline(&rt, "nf-invalid", highlight));
    assert_eq!(find(&rt, "nf-draft-invalid").border_color, Some(k.c.text_base));
    assert!(!has_outline(&rt, "nf-draft-invalid", highlight));
    assert!(!has_outline(&rt, "nf-disabled", highlight), "boxed forced-colors Disabled draws no highlight outline");
}

#[test]
fn kit_number_field_forwards_decimal_separator_and_preserves_exact_value() {
    use rune::{Key, KeyEvent, Mods};

    struct App {
        nf: NumberFieldState,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().child(
            NumberField::new(&s.nf)
                .label("Width")
                .decimals(3)
                .step(0.25)
                .decimal_separator(',')
                .allow_empty(false)
                .on_edit(|a: &mut App| &mut a.nf)
                .on_change(|a: &mut App, v| a.changes.push(v))
                .on_commit(|a: &mut App, v| a.commits.push(v))
                .on_commit_text(|a: &mut App, t| a.commit_texts.push(t.map(str::to_owned)))
                .build(&k)
                .key("nf"),
        )
    }

    let exact = 141.421_356;
    let mut nf = NumberFieldState::empty();
    nf.set_value_formatted(Some(exact), "141,421");
    let mut rt = Runtime::new(
        App { nf, changes: vec![], commits: vec![], commit_texts: vec![] },
        view,
        (240.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let r = find_path(&rt, "nf/value/input").rect;
    rt.pointer_move(r[0] + 8.0, r[1] + r[3] * 0.5);
    rt.pointer_down(r[0] + 8.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 8.0, r[1] + r[3] * 0.5);
    rt.frame(1.0 / 60.0);

    // Unedited Enter preserves exact value, suppresses on_change, fires on_commit.
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(exact));
    assert_eq!(rt.state.nf.text(), "141,421");
    assert!(rt.state.changes.is_empty());
    assert_eq!(rt.state.commits, vec![Some(exact)]);
    assert_eq!(rt.state.commit_texts, vec![Some("141,421".to_owned())]);

    // Typing comma decimal and stepping formats with ','.
    rt.update(|s, _| s.nf.edit_mut().replace_text(""));
    rt.frame(1.0 / 60.0);
    for ch in "12,5".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(12.5));
    assert_eq!(rt.state.nf.committed_text(), Some("12,5"));
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(12.75));
    assert_eq!(rt.state.nf.text(), "12,75");

    // Typing ASCII dot normalizes to ',' on commit.
    rt.update(|s, _| s.nf.edit_mut().replace_text(""));
    rt.frame(1.0 / 60.0);
    for ch in "9.125".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.value(), Some(9.125));
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.nf.text(), "9,125");
}

#[test]
fn kit_number_field_on_edit_opt_edits_some_and_drops_same_turn_none() {
    use rune::accesskit::{Action, ActionData};
    use rune::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

    use super::ScrubPhase;

    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        controlled: Option<f64>,
        close_on_scrub_began: bool,
        declines: usize,
        changes: Vec<Option<f64>>,
        commits: Vec<Option<f64>>,
        scrubs: Vec<(f64, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        let mut nf = NumberField::new(snap)
            .label("Price")
            .prefix("$")
            .range(0.0..=100.0)
            .step(1.0)
            .integer()
            .stepper(true)
            .scrub(true)
            .scrub_rate(4.0)
            .on_edit_opt(|a: &mut App| {
                if a.dialog.is_none() {
                    a.declines += 1;
                }
                a.dialog.as_mut()
            })
            .on_change(|a: &mut App, v| a.changes.push(v))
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
        col()
            .gap(8.0)
            .child(nf.build(&k).key("nf"))
            .child(
                text_input(&s.other, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("other")
                    .size(160.0, 28.0)
                    .on_edit(|a: &mut App| &mut a.other),
            )
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(5.0))),
            fallback: NumberFieldState::new(Some(88.0)),
            other: TextEdit::new("other"),
            controlled: Some(10.0),
            close_on_scrub_began: false,
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Controlled sync + stepper press when `Some`.
    let inc = find_path(&rt, "nf/stepper/increment").rect;
    let (ix, iy) = (inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(11.0));

    // Typing, Enter submit, keyboard step, prefix scrub, and a11y when `Some`.
    rt.update(|s, _| {
        s.controlled = None;
        s.changes.clear();
        s.commits.clear();
        s.dialog.as_mut().unwrap().edit_mut().replace_text("");
    });
    rt.frame(1.0 / 60.0);
    let inp = find_path(&rt, "nf/value/input").rect;
    rt.pointer_move(inp[0] + 8.0, inp[1] + inp[3] * 0.5);
    rt.pointer_down(inp[0] + 8.0, inp[1] + inp[3] * 0.5);
    rt.pointer_up(inp[0] + 8.0, inp[1] + inp[3] * 0.5);
    rt.frame(1.0 / 60.0);
    for ch in "24".chars() {
        rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
    }
    rt.frame(1.0 / 60.0);
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(24.0));
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(25.0));

    let pfx = find_path(&rt, "nf/value/prefix").rect;
    let (px, py) = (pfx[0] + pfx[2] * 0.5, pfx[1] + pfx[3] * 0.5);
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_move(px + 12.0, py);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(px + 12.0, py);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(28.0));
    assert_eq!(
        rt.state.scrubs,
        vec![(25.0, ScrubPhase::Began), (28.0, ScrubPhase::Changed), (28.0, ScrubPhase::Ended)]
    );

    assert!(rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(40.0))));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().value(), Some(40.0));

    // Mid-turn dismissal inside `on_scrub` on `Began` drops trailing `Changed`.
    rt.update(|s, _| {
        s.scrubs.clear();
        s.declines = 0;
        s.close_on_scrub_began = true;
    });
    rt.frame(1.0 / 60.0);
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_move(px + 12.0, py);
    rt.pointer_up(px + 12.0, py);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.scrubs, vec![(40.0, ScrubPhase::Began)]);
    assert!(rt.state.declines > 0);

    // Same-turn `None` dismissal across typing, submit, step, steppers, scrub, a11y, and blur.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(15.0));
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.controlled = Some(15.0);
        s.close_on_scrub_began = false;
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
        s.declines = 0;
    });
    rt.frame(1.0 / 60.0);
    let dec = find_path(&rt, "nf/stepper/decrement").rect;
    let nf_r = find(&rt, "nf").rect;
    let other = find(&rt, "other").rect;

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("9".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Up, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.pointer_move(dec[0] + dec[2] * 0.5, dec[1] + dec[3] * 0.5);
    rt.pointer_down(dec[0] + dec[2] * 0.5, dec[1] + dec[3] * 0.5);
    rt.pointer_up(dec[0] + dec[2] * 0.5, dec[1] + dec[3] * 0.5);
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_move(px + 16.0, py);
    rt.pointer_up(px + 16.0, py);
    rt.pointer_move(nf_r[0] + 40.0, nf_r[1] + nf_r[3] * 0.5);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(60.0)));
    let _ = rt.accessibility_action("input", Action::Increment, None);
    rt.pointer_move(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_down(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_up(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0, "stale kit NumberField events must consult fallible lens");
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.value(), Some(88.0));
    assert!(!rt.state.fallback.is_focused());
    assert!(rt.state.other.focused);
}

#[test]
fn kit_number_field_on_edit_opt_codec_drops_same_turn_none() {
    use rune::accesskit::{Action, ActionData};
    use rune::{Key, KeyEvent, Mods, TextEdit, TextStyle, text_input};

    use super::{Int64Codec, ScrubPhase};

    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        declines: usize,
        changes: Vec<Option<String>>,
        commits: Vec<Option<String>>,
        scrubs: Vec<(Option<String>, ScrubPhase)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        col()
            .gap(8.0)
            .child(
                NumberField::new(snap)
                    .label("Id")
                    .codec(Int64Codec::new().range(0..=100))
                    .prefix("#")
                    .stepper(true)
                    .scrub(true)
                    .scrub_rate(4.0)
                    .on_edit_opt(|a: &mut App| {
                        if a.dialog.is_none() {
                            a.declines += 1;
                        }
                        a.dialog.as_mut()
                    })
                    .on_change_text(|a: &mut App, t| a.changes.push(t.map(str::to_owned)))
                    .on_commit_text(|a: &mut App, t| a.commits.push(t.map(str::to_owned)))
                    .on_scrub_text(|a: &mut App, t, phase, _| {
                        a.scrubs.push((t.map(str::to_owned), phase));
                    })
                    .build(&k)
                    .key("nf"),
            )
            .child(
                text_input(&s.other, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("other")
                    .size(160.0, 28.0)
                    .on_edit(|a: &mut App| &mut a.other),
            )
    }

    let codec = Int64Codec::new().range(0..=100);
    let mut nf = NumberFieldState::with_codec(Some("12"), &codec);
    nf.edit_mut().focused = true;
    let mut rt = Runtime::new(
        App {
            dialog: Some(nf),
            fallback: NumberFieldState::with_codec(Some("77"), &codec),
            other: TextEdit::new("other"),
            declines: 0,
            changes: vec![],
            commits: vec![],
            scrubs: vec![],
        },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Stepper works while `Some`.
    let inc = find_path(&rt, "nf/stepper/increment").rect;
    let (ix, iy) = (inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.dialog.as_ref().unwrap().committed_text(), Some("13"));

    // Drop `dialog = None` in the same turn and fire codec Escape, typing, submit, stepper, scrub,
    // a11y, and blur.
    rt.update(|s, _| {
        s.changes.clear();
        s.commits.clear();
        s.scrubs.clear();
    });
    rt.frame(1.0 / 60.0);
    let pfx = find_path(&rt, "nf/value/prefix").rect;
    let (px, py) = (pfx[0] + pfx[2] * 0.5, pfx[1] + pfx[3] * 0.5);
    let other = find(&rt, "other").rect;

    rt.state.dialog = None;
    rt.key(KeyEvent { key: Key::Text("5".into()), mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.pointer_move(px, py);
    rt.pointer_down(px, py);
    rt.pointer_move(px + 16.0, py);
    rt.pointer_up(px + 16.0, py);
    let _ = rt.accessibility_action("input", Action::SetValue, Some(ActionData::NumericValue(42.0)));
    let _ = rt.accessibility_action("input", Action::Decrement, None);
    rt.pointer_move(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_down(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_up(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.frame(1.0 / 60.0);

    assert!(rt.state.dialog.is_none());
    assert!(rt.state.declines > 0);
    assert!(rt.state.changes.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.scrubs.is_empty());
    assert_eq!(rt.state.fallback.committed_text(), Some("77"));
    assert!(rt.state.other.focused);
}

#[test]
fn kit_number_field_on_edit_opt_suppresses_trailing_callbacks_and_stale_focus_change() {
    use rune::{TextEdit, TextStyle, text_input};

    struct App {
        dialog: Option<NumberFieldState>,
        fallback: NumberFieldState,
        other: TextEdit,
        dismiss_on_change: bool,
        changes: Vec<Option<f64>>,
        change_texts: Vec<Option<String>>,
        commits: Vec<Option<f64>>,
        commit_texts: Vec<Option<String>>,
        focus_events: Vec<bool>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        let snap = s.dialog.as_ref().unwrap_or(&s.fallback);
        col()
            .gap(8.0)
            .child(
                NumberField::new(snap)
                    .label("Qty")
                    .range(0.0..=100.0)
                    .step(1.0)
                    .integer()
                    .stepper(true)
                    .on_edit_opt(|a: &mut App| a.dialog.as_mut())
                    .on_change(|a: &mut App, v| {
                        a.changes.push(v);
                        if a.dismiss_on_change {
                            a.dialog = None;
                        }
                    })
                    .on_change_text(|a: &mut App, t| a.change_texts.push(t.map(str::to_owned)))
                    .on_commit(|a: &mut App, v| a.commits.push(v))
                    .on_commit_text(|a: &mut App, t| a.commit_texts.push(t.map(str::to_owned)))
                    .on_focus_change(|a: &mut App, focused, _| a.focus_events.push(focused))
                    .build(&k)
                    .key("nf"),
            )
            .child(
                text_input(&s.other, TextStyle::new(14.0, 400.0))
                    .single_line()
                    .key("other")
                    .size(160.0, 28.0)
                    .on_edit(|a: &mut App| &mut a.other),
            )
    }

    let mut rt = Runtime::new(
        App {
            dialog: Some(NumberFieldState::new(Some(10.0))),
            fallback: NumberFieldState::new(Some(0.0)),
            other: TextEdit::new("other"),
            dismiss_on_change: true,
            changes: vec![],
            change_texts: vec![],
            commits: vec![],
            commit_texts: vec![],
            focus_events: vec![],
        },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Dismissing in `on_change` on stepper click suppresses `on_change_text`, `on_commit`, `on_commit_text`.
    let inc = find_path(&rt, "nf/stepper/increment").rect;
    rt.pointer_move(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_down(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.pointer_up(inc[0] + inc[2] * 0.5, inc[1] + inc[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.dialog.is_none());
    assert_eq!(rt.state.changes, vec![Some(11.0)]);
    assert!(rt.state.change_texts.is_empty());
    assert!(rt.state.commits.is_empty());
    assert!(rt.state.commit_texts.is_empty());

    // Stale blur after `dialog = None` drops `on_focus_change(false)`.
    rt.update(|s, _| {
        let mut nf = NumberFieldState::new(Some(5.0));
        nf.edit_mut().focused = true;
        s.dialog = Some(nf);
        s.dismiss_on_change = false;
        s.focus_events.clear();
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.focus_events, vec![true]);
    rt.state.focus_events.clear();
    let other = find(&rt, "other").rect;
    rt.state.dialog = None;
    rt.pointer_move(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_down(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.pointer_up(other[0] + 8.0, other[1] + other[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.other.focused);
    assert!(rt.state.focus_events.is_empty());
}
