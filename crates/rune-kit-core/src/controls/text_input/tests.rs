use rune::render::{KIND_LAYER, KIND_LAYER_END};
use rune::{Color, Cx, El, Env, Runtime, TextEdit, col};

use super::*;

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
            i.params[1] != KIND_LAYER && i.params[1] != KIND_LAYER_END && {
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

#[test]
fn plain_text_input_neighbor_states_unchanged() {
    struct S {
        rest: TextEdit,
        hover: TextEdit,
        invalid: TextEdit,
        disabled: TextEdit,
        focused: TextEdit,
        forced: Option<Color>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.invalid_text = false;
        k.forced = s.forced;
        col()
            .padding(12.0)
            .gap(12.0)
            .child(TextInput::new(&s.rest).plain().build(&k).key("rest"))
            .child(TextInput::new(&s.hover).plain().state(State::Hover).build(&k).key("hover"))
            .child(TextInput::new(&s.invalid).plain().invalid(true).state(State::Hover).build(&k).key("invalid"))
            .child(
                TextInput::new(&s.disabled)
                    .plain()
                    .invalid(true)
                    .state(State::Focus)
                    .disabled(true)
                    .build(&k)
                    .key("disabled"),
            )
            .child(TextInput::new(&s.focused).plain().build(&k).key("focused"))
    }

    let mut focused = TextEdit::new("live");
    focused.focused = true;
    let mut disabled = TextEdit::new("off");
    disabled.focused = true;
    let mut rt = Runtime::new(
        S {
            rest: TextEdit::new("ok"),
            hover: TextEdit::new("hov"),
            invalid: TextEdit::new("bad"),
            disabled,
            focused,
            forced: None,
        },
        view,
        (360.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Without forced colors, plain TextInput paints no box chrome in any state.
    for key in ["rest", "hover", "invalid", "disabled", "focused"] {
        assert_eq!(box_ink(&rt, key), 0, "{key} plain TextInput draws no box chrome without forced colors");
    }
    assert_eq!(find_path(&rt, "rest/value/input").text_color, Some(k.c.text_base));
    assert_eq!(find_path(&rt, "hover/value/input").text_color, Some(k.c.text_base));
    assert_eq!(find_path(&rt, "invalid/value/input").text_color, Some(k.c.danger.fg));
    assert_eq!(find_path(&rt, "disabled/value/input").text_color, Some(k.c.text_base));
    assert!((glyph_opacity(&rt, "disabled/value/input") - 0.5).abs() < 0.01);

    // In forced-colors mode, rest/hover/invalid/disabled still draw no outline; live focused draws it.
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.instant();
    });
    rt.frame(0.0);
    for key in ["rest", "hover", "invalid", "disabled"] {
        assert!(!has_outline(&rt, key, highlight), "{key} plain TextInput must not draw forced outline");
        assert_eq!(box_ink(&rt, key), 0, "{key} plain TextInput must draw no box ink in forced colors");
    }
    assert!(has_outline(&rt, "focused", highlight), "live focused plain TextInput draws forced outline");
}

#[test]
fn plain_text_input_state_focus_draws_forced_colors_outline() {
    struct S {
        ti: TextEdit,
        ta: TextEdit,
        ti_disabled: TextEdit,
        forced: Option<Color>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut k = Kit::neutral(true);
        k.forced = s.forced;
        col()
            .padding(12.0)
            .gap(12.0)
            .child(TextInput::new(&s.ti).plain().state(State::Focus).build(&k).key("ti-focus"))
            .child(TextArea::new(&s.ta).plain().state(State::Focus).build(&k).key("ta-focus"))
            .child(
                TextInput::new(&s.ti_disabled).plain().state(State::Focus).disabled(true).build(&k).key("ti-disabled"),
            )
    }

    let mut rt = Runtime::new(
        S { ti: TextEdit::new("hello"), ta: TextEdit::new("hello"), ti_disabled: TextEdit::new("off"), forced: None },
        view,
        (360.0, 280.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    // Without forced colors, State::Focus plain fields still draw no outline.
    assert_eq!(box_ink(&rt, "ti-focus"), 0, "plain TextInput State::Focus draws no outline when forced is None");
    assert_eq!(box_ink(&rt, "ta-focus"), 0, "plain TextArea State::Focus draws no outline when forced is None");

    // In forced-colors mode, State::Focus plain TextInput matches TextArea and draws the highlight outline,
    // while disabled plain TextInput stays without an outline.
    let highlight = Color { r: 0.2, g: 0.8, b: 1.0, a: 1.0 };
    rt.update(|s, tx| {
        s.forced = Some(highlight);
        tx.instant();
    });
    rt.frame(0.0);
    assert!(has_outline(&rt, "ta-focus", highlight), "plain TextArea State::Focus draws forced-colors outline");
    assert!(
        has_outline(&rt, "ti-focus", highlight),
        "plain TextInput State::Focus must draw forced-colors outline matching TextArea"
    );
    assert!(
        !has_outline(&rt, "ti-disabled", highlight),
        "disabled plain TextInput must not draw forced-colors outline"
    );
}

#[test]
fn boxed_text_input_and_text_field_neighbor_chrome_unchanged() {
    struct S {
        rest: TextEdit,
        hover: TextEdit,
        focus: TextEdit,
        invalid: TextEdit,
        disabled: TextEdit,
        tf_norm: TextEdit,
        tf_err: TextEdit,
        tf_ghost: TextEdit,
        tf_dis: TextEdit,
        copied: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col()
            .padding(12.0)
            .gap(8.0)
            .child(TextInput::new(&s.rest).build(&k).key("ti-rest"))
            .child(TextInput::new(&s.hover).state(State::Hover).build(&k).key("ti-hover"))
            .child(TextInput::new(&s.focus).state(State::Focus).build(&k).key("ti-focus"))
            .child(TextInput::new(&s.invalid).invalid(true).build(&k).key("ti-invalid"))
            .child(TextInput::new(&s.disabled).invalid(true).disabled(true).build(&k).key("ti-disabled"))
            .child(
                TextField::new("Normal", &s.tf_norm)
                    .copyable()
                    .on_action(|s: &mut S, _| s.copied += 1)
                    .build(&k)
                    .key("tf-norm"),
            )
            .child(TextField::new("Err", &s.tf_err).error("Bad").build(&k).key("tf-err"))
            .child(TextField::new("Ghost", &s.tf_ghost).ghost().build(&k).key("tf-ghost"))
            .child(
                TextField::new("Off", &s.tf_dis)
                    .copyable()
                    .disabled(true)
                    .on_action(|s: &mut S, _| s.copied += 10)
                    .build(&k)
                    .key("tf-dis"),
            )
    }

    let mut rt = Runtime::new(
        S {
            rest: TextEdit::new("r"),
            hover: TextEdit::new("h"),
            focus: TextEdit::new("f"),
            invalid: TextEdit::new("i"),
            disabled: TextEdit::new("d"),
            tf_norm: TextEdit::new("n"),
            tf_err: TextEdit::new("e"),
            tf_ghost: TextEdit::new("g"),
            tf_dis: TextEdit::new("x"),
            copied: 0,
        },
        view,
        (360.0, 560.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    // Boxed TextInput states.
    assert_eq!(find(&rt, "ti-rest").fill, k.c.bg_base);
    assert_eq!(find(&rt, "ti-hover").fill, rune::theme::with_blend(false, || crate::over(k.c.hover, k.c.bg_base)));
    assert!(has_outline(&rt, "ti-focus", k.c.border_focus), "boxed Focus draws border_focus outline");
    assert!(has_outline(&rt, "ti-invalid", k.c.danger.fg), "boxed Invalid draws danger.fg outline");
    assert!(!has_outline(&rt, "ti-disabled", k.c.danger.fg), "boxed Disabled drops error outline");
    assert!((glyph_opacity(&rt, "ti-disabled/value/input") - 0.5).abs() < 0.01);

    // TextField states: transparent bordered, danger fill+border on error, ghost borderless,
    // and single-dimmed (0.5, not double-dimmed 0.25) when disabled.
    let norm_w = find_path(&rt, "tf-norm/wrapper");
    assert_eq!(norm_w.fill, Color::TRANSPARENT);
    assert_eq!(norm_w.border_color, Some(k.c.border_weak));
    let err_w = find_path(&rt, "tf-err/wrapper");
    assert_eq!(err_w.fill, k.c.danger.bg);
    assert_eq!(err_w.border_color, Some(k.c.danger.border));
    let ghost_w = find_path(&rt, "tf-ghost/wrapper");
    assert_eq!(ghost_w.fill, Color::TRANSPARENT);
    assert_eq!(ghost_w.border_color, None);
    assert!(
        (glyph_opacity(&rt, "tf-dis/wrapper/input") - 0.5).abs() < 0.01,
        "disabled TextField dims once to 0.5 (never double-dimmed)"
    );

    // Enabled TextField copy button fires on_action; disabled TextField copy button drops it.
    let copy_r = find_path(&rt, "tf-norm/wrapper/copy").rect;
    rt.pointer_down(copy_r[0] + copy_r[2] * 0.5, copy_r[1] + copy_r[3] * 0.5);
    rt.pointer_up(copy_r[0] + copy_r[2] * 0.5, copy_r[1] + copy_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.copied, 1);

    let dis_copy_r = find_path(&rt, "tf-dis/wrapper/copy").rect;
    rt.pointer_down(dis_copy_r[0] + dis_copy_r[2] * 0.5, dis_copy_r[1] + dis_copy_r[3] * 0.5);
    rt.pointer_up(dis_copy_r[0] + dis_copy_r[2] * 0.5, dis_copy_r[1] + dis_copy_r[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.copied, 1, "disabled TextField copy button ignores presses");
}

fn caret_fill<S: 'static>(rt: &Runtime<S>, path_suffix: &str) -> [f32; 4] {
    let caret = find_path(rt, path_suffix).caret.unwrap_or_else(|| panic!("no caret on {path_suffix:?}"));
    rt.instances
        .iter()
        .find(|i| {
            i.params[1] == rune::render::KIND_RECT
                && i.rect[2] <= 2.5
                && (i.rect[0] - caret[0]).abs() <= 1.0
                && i.rect[1] >= caret[1] - 0.5
                && i.rect[1] + i.rect[3] <= caret[1] + caret[3] + 0.5
        })
        .unwrap_or_else(|| panic!("no caret rect instance near {caret:?} for {path_suffix:?}"))
        .fill
}

fn has_selection_fill<S: 'static>(rt: &Runtime<S>, path_suffix: &str, expected: [f32; 4]) -> bool {
    let r = find_path(rt, path_suffix).rect;
    rt.instances.iter().any(|i| {
        i.params[1] == rune::render::KIND_RECT
            && i.rect[2] > 3.0
            && i.rect[0] >= r[0] - 0.5
            && i.rect[0] + i.rect[2] <= r[0] + r[2] + 0.5
            && i.rect[1] >= r[1] - 0.5
            && i.rect[1] + i.rect[3] <= r[1] + r[3] + 0.5
            && (0..4).all(|k| (i.fill[k] - expected[k]).abs() < 0.01)
    })
}

#[test]
fn kit_fields_caret_and_selection_colors() {
    use crate::{NumberField, NumberFieldState};

    const ACCENT: Color = Color { r: 0.9, g: 0.2, b: 0.4, a: 1.0 };
    const CUSTOM_SEL: Color = Color { r: 0.1, g: 0.7, b: 0.3, a: 0.35 };
    const STYLED_SEL: Color = Color { r: 0.8, g: 0.5, b: 0.1, a: 0.4 };
    const STYLED_INK: Color = Color { r: 0.05, g: 0.05, b: 0.05, a: 1.0 };

    struct S {
        ti_default: TextEdit,
        ti_caret: TextEdit,
        ti_blink_off: TextEdit,
        ti_both: TextEdit,
        ti_styled: TextEdit,
        ta_caret: TextEdit,
        tf_caret: TextEdit,
        nf_caret: NumberFieldState,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let sel_style = rune::SelectionStyle::new(STYLED_SEL).ink(STYLED_INK);
        col()
            .padding(12.0)
            .gap(8.0)
            .child(
                TextInput::new(&s.ti_default)
                    .label("Default")
                    .on_edit(|s: &mut S| &mut s.ti_default)
                    .build(&k)
                    .key("ti-default"),
            )
            .child(
                TextInput::new(&s.ti_caret)
                    .label("Caret")
                    .caret_color(ACCENT)
                    .on_edit(|s: &mut S| &mut s.ti_caret)
                    .build(&k)
                    .key("ti-caret"),
            )
            .child(
                TextInput::new(&s.ti_blink_off)
                    .label("Blink off")
                    .caret_color(Color::TRANSPARENT)
                    .on_edit(|s: &mut S| &mut s.ti_blink_off)
                    .build(&k)
                    .key("ti-blink-off"),
            )
            .child(
                TextInput::new(&s.ti_both)
                    .label("Both")
                    .selection_color(CUSTOM_SEL)
                    .caret_color(ACCENT)
                    .on_edit(|s: &mut S| &mut s.ti_both)
                    .build(&k)
                    .key("ti-both"),
            )
            .child(
                TextInput::new(&s.ti_styled)
                    .label("Styled")
                    .selection_style(sel_style)
                    .on_edit(|s: &mut S| &mut s.ti_styled)
                    .build(&k)
                    .key("ti-styled"),
            )
            .child(
                TextArea::new(&s.ta_caret)
                    .label("Area")
                    .caret_color(ACCENT)
                    .selection_color(CUSTOM_SEL)
                    .rows(1)
                    .on_edit(|s: &mut S| &mut s.ta_caret)
                    .build(&k)
                    .key("ta-caret"),
            )
            .child(
                TextField::new("Name", &s.tf_caret)
                    .caret_color(ACCENT)
                    .selection_color(CUSTOM_SEL)
                    .on_edit(|s: &mut S| &mut s.tf_caret)
                    .build(&k)
                    .key("tf-caret"),
            )
            .child(
                NumberField::new(&s.nf_caret)
                    .label("Amount")
                    .caret_color(ACCENT)
                    .selection_color(CUSTOM_SEL)
                    .on_edit(|s: &mut S| &mut s.nf_caret)
                    .build(&k)
                    .key("nf-caret"),
            )
    }

    let mut rt = Runtime::new(
        S {
            ti_default: TextEdit::new("hello"),
            ti_caret: TextEdit::new("hello"),
            ti_blink_off: TextEdit::new("hello"),
            ti_both: TextEdit::new("hello"),
            ti_styled: TextEdit::new("hello"),
            ta_caret: TextEdit::new("hello"),
            tf_caret: TextEdit::new("hello"),
            nf_caret: NumberFieldState::new(Some(42.0)),
        },
        view,
        (360.0, 640.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    let k = rune::theme::with_blend(false, || Kit::neutral(true));

    let focus_field = |rt: &mut Runtime<S>, path_suffix: &str, select: bool| {
        let r = find_path(rt, path_suffix).rect;
        rt.pointer_down(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_up(r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.frame(0.0);
        rt.update(|s, tx| {
            for e in [
                &mut s.ti_default,
                &mut s.ti_caret,
                &mut s.ti_blink_off,
                &mut s.ti_both,
                &mut s.ti_styled,
                &mut s.ta_caret,
                &mut s.tf_caret,
                s.nf_caret.edit_mut(),
            ] {
                if e.focused {
                    if select {
                        e.anchor = 0;
                        e.focus = e.text.len();
                    } else {
                        e.anchor = e.text.len();
                        e.focus = e.text.len();
                    }
                }
            }
            tx.instant();
        });
        rt.frame(0.0);
    };

    // Default TextInput keeps its text colour for the caret and Kit::selection() for selection.
    focus_field(&mut rt, "ti-default/value/input", false);
    assert_eq!(caret_fill(&rt, "ti-default/value/input"), k.c.text_base.premul(1.0));
    focus_field(&mut rt, "ti-default/value/input", true);
    assert!(
        has_selection_fill(&rt, "ti-default/value/input", k.selection().premul(1.0)),
        "default TextInput keeps Kit::selection()"
    );

    // caret_color alone overrides only the caret and preserves Kit::selection().
    focus_field(&mut rt, "ti-caret/value/input", false);
    assert_eq!(caret_fill(&rt, "ti-caret/value/input"), ACCENT.premul(1.0));
    focus_field(&mut rt, "ti-caret/value/input", true);
    assert!(
        has_selection_fill(&rt, "ti-caret/value/input", k.selection().premul(1.0)),
        "caret_color alone must preserve Kit::selection()"
    );

    // Transparent caret_color (app-side blink off) paints transparent while keeping caret geometry.
    focus_field(&mut rt, "ti-blink-off/value/input", false);
    assert_eq!(caret_fill(&rt, "ti-blink-off/value/input"), Color::TRANSPARENT.premul(1.0));

    // caret_color + selection_color work together on TextInput, TextArea, TextField, and NumberField.
    for path in ["ti-both/value/input", "ta-caret/input", "tf-caret/wrapper/input", "nf-caret/value/input"] {
        focus_field(&mut rt, path, false);
        assert_eq!(caret_fill(&rt, path), ACCENT.premul(1.0), "{path} caret_color");
        focus_field(&mut rt, path, true);
        assert!(has_selection_fill(&rt, path, CUSTOM_SEL.premul(1.0)), "{path} selection_color");
    }

    // selection_style reaches the inner editor.
    focus_field(&mut rt, "ti-styled/value/input", true);
    assert!(
        has_selection_fill(&rt, "ti-styled/value/input", STYLED_SEL.premul(1.0)),
        "selection_style should paint active highlight on TextInput"
    );
}

#[test]
fn caret_blink_opt_out_reaches_all_kit_text_fields() {
    use crate::{NumberField, NumberFieldState, TextArea, TextField, TextInput};

    struct State {
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        nf: NumberFieldState,
        blink: bool,
    }

    let mut state = State {
        ti: TextEdit::new("one"),
        ta: TextEdit::new("two"),
        tf: TextEdit::new("three"),
        nf: NumberFieldState::new(Some(42.0)),
        blink: true,
    };
    state.ti.focused = true;

    let mut rt = Runtime::new(
        state,
        |s: &State, _| {
            let k = Kit::neutral(true);
            col()
                .size(360.0, 260.0)
                .child(
                    TextInput::new(&s.ti)
                        .label("TI")
                        .caret_blink(s.blink)
                        .on_edit(|s: &mut State| &mut s.ti)
                        .build(&k)
                        .key("ti"),
                )
                .child(
                    TextArea::new(&s.ta)
                        .label("TA")
                        .caret_blink(s.blink)
                        .rows(1)
                        .on_edit(|s: &mut State| &mut s.ta)
                        .build(&k)
                        .key("ta"),
                )
                .child(
                    TextField::new("TF", &s.tf)
                        .caret_blink(s.blink)
                        .on_edit(|s: &mut State| &mut s.tf)
                        .build(&k)
                        .key("tf"),
                )
                .child(
                    NumberField::new(&s.nf)
                        .label("NF")
                        .caret_blink(s.blink)
                        .on_edit(|s: &mut State| &mut s.nf)
                        .build(&k)
                        .key("nf"),
                )
        },
        (360.0, 260.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);
    assert!(rt.wake_deadline().is_some(), "focused kit TextInput blinks by default");

    // Opting out via .caret_blink(false) stops blink wakes on TextInput, TextArea, TextField, and NumberField.
    rt.update(|s, _| s.blink = false);
    for path in ["ti/value/input", "ta/input", "tf/wrapper/input", "nf/value/input"] {
        rt.update(move |_, tx| tx.focus(path, false));
        rt.frame(0.5);
        assert_eq!(rt.wake_deadline(), None, "kit field {path} with caret_blink(false) must schedule zero wakes");
    }
}

#[test]
fn caret_style_reaches_all_kit_text_fields() {
    #[cfg(feature = "code-editor")]
    use crate::CodeEditor;
    use crate::{NumberField, NumberFieldState, TextArea, TextField, TextInput};
    use std::time::Duration;

    const ACCENT: Color = Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
    const STYLE: rune::CaretStyle =
        rune::CaretStyle::new().width(4.0).inset(1.0).radius(2.0).pulse(Duration::from_secs(1));

    struct State {
        ti: TextEdit,
        ta: TextEdit,
        tf: TextEdit,
        nf: NumberFieldState,
        #[cfg(feature = "code-editor")]
        ce: TextEdit,
    }

    let mut state = State {
        ti: TextEdit::new("one"),
        ta: TextEdit::new("two"),
        tf: TextEdit::new("three"),
        nf: NumberFieldState::new(Some(42.0)),
        #[cfg(feature = "code-editor")]
        ce: TextEdit::new("let x = 1;"),
    };
    state.ti.focused = true;

    let mut rt = Runtime::new(
        state,
        |s: &State, _| {
            let k = Kit::neutral(true);
            let root = col()
                .size(360.0, 420.0)
                .child(
                    TextInput::new(&s.ti)
                        .label("TI")
                        .caret_color(ACCENT)
                        .caret_style(STYLE)
                        .on_edit(|s: &mut State| &mut s.ti)
                        .build(&k)
                        .key("ti"),
                )
                .child(
                    TextArea::new(&s.ta)
                        .label("TA")
                        .caret_color(ACCENT)
                        .caret_style(STYLE)
                        .rows(1)
                        .on_edit(|s: &mut State| &mut s.ta)
                        .build(&k)
                        .key("ta"),
                )
                .child(
                    TextField::new("TF", &s.tf)
                        .caret_color(ACCENT)
                        .caret_style(STYLE)
                        .on_edit(|s: &mut State| &mut s.tf)
                        .build(&k)
                        .key("tf"),
                )
                .child(
                    NumberField::new(&s.nf)
                        .label("NF")
                        .caret_color(ACCENT)
                        .caret_style(STYLE)
                        .on_edit(|s: &mut State| &mut s.nf)
                        .build(&k)
                        .key("nf"),
                );
            #[cfg(feature = "code-editor")]
            let root = root.child(
                CodeEditor::new(&s.ce)
                    .caret_color(ACCENT)
                    .caret_style(STYLE)
                    .rows(1)
                    .on_edit(|s: &mut State| &mut s.ce)
                    .build(&k)
                    .key("ce"),
            );
            root
        },
        (360.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);
    rt.frame(0.0);

    let paths = vec![
        "ti/value/input".to_owned(),
        "ta/input".to_owned(),
        "tf/wrapper/input".to_owned(),
        "nf/value/input".to_owned(),
    ];
    #[cfg(feature = "code-editor")]
    let paths = {
        let mut paths = paths;
        let ce_path = rt
            .elements()
            .into_iter()
            .find(|e| e.path.split('/').any(|seg| seg == "ce") && e.key.as_deref() == Some("input"))
            .expect("CodeEditor inner input element")
            .path;
        paths.push(ce_path);
        paths
    };

    for path in paths {
        let target = path.clone();
        rt.update(move |_, tx| tx.focus(&target, false));
        rt.frame(0.0);
        let q = rt
            .instances
            .iter()
            .find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && (i.rect[2] - 4.0).abs() < 0.01
                    && (i.radii[0] - 2.0).abs() < 0.01
                    && i.fill[0] > 0.9
                    && i.fill[1] < 0.01
            })
            .unwrap_or_else(|| panic!("kit field {path} did not paint styled 4pt pill caret"));
        assert_eq!(q.radii, [2.0; 4], "{path} radii");
        assert!(rt.animating, "{path} pulse should animate continuously");
    }
}

#[test]
fn kit_text_controls_on_edit_opt_edits_some_and_drops_none() {
    struct State {
        ti: Option<TextEdit>,
        ta: Option<TextEdit>,
        tf: Option<TextEdit>,
        #[cfg(feature = "extra-widgets")]
        fb: Option<TextEdit>,
        #[cfg(feature = "code-editor")]
        ce: Option<TextEdit>,
        snap: TextEdit,
        #[cfg(feature = "extra-widgets")]
        steps: usize,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true);
        let root = col()
            .size(320.0, 420.0)
            .child(
                TextInput::new(s.ti.as_ref().unwrap_or(&s.snap))
                    .on_edit_opt(|s: &mut State| s.ti.as_mut())
                    .build(&k)
                    .key("ti"),
            )
            .child(
                TextArea::new(s.ta.as_ref().unwrap_or(&s.snap))
                    .on_edit_opt(|s: &mut State| s.ta.as_mut())
                    .build(&k)
                    .key("ta"),
            )
            .child(
                TextField::new("Label", s.tf.as_ref().unwrap_or(&s.snap))
                    .on_edit_opt(|s: &mut State| s.tf.as_mut())
                    .build(&k)
                    .key("tf"),
            );
        #[cfg(feature = "extra-widgets")]
        let root = root.child(
            crate::FindBar::new(s.fb.as_ref().unwrap_or(&s.snap))
                .on_edit_opt(|s: &mut State| s.fb.as_mut())
                .on_step(|s: &mut State, _, _| s.steps += 1)
                .build(&k)
                .key("fb"),
        );
        #[cfg(feature = "code-editor")]
        let root = root.child(
            crate::CodeEditor::new(s.ce.as_ref().unwrap_or(&s.snap))
                .on_edit_opt(|s: &mut State| s.ce.as_mut())
                .build(&k)
                .key("ce"),
        );
        root
    }
    let mut ti = TextEdit::new("ok");
    ti.focused = true;
    ti.set_caret(2);
    let mut rt = Runtime::new(
        State {
            ti: Some(ti),
            ta: Some(TextEdit::new("a")),
            tf: Some(TextEdit::new("b")),
            #[cfg(feature = "extra-widgets")]
            fb: Some(TextEdit::new("q")),
            #[cfg(feature = "code-editor")]
            ce: Some(TextEdit::new("fn main() {}")),
            snap: TextEdit::new("snap"),
            #[cfg(feature = "extra-widgets")]
            steps: 0,
        },
        view,
        (320.0, 420.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.key(rune::KeyEvent { key: rune::Key::Text("!".into()), mods: rune::Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.ti.as_ref().unwrap().text, "ok!");

    rt.state.ti = None;
    rt.state.ta = None;
    rt.state.tf = None;
    #[cfg(feature = "extra-widgets")]
    {
        rt.state.fb = None;
    }
    #[cfg(feature = "code-editor")]
    {
        rt.state.ce = None;
    }
    rt.key(rune::KeyEvent { key: rune::Key::Text("?".into()), mods: rune::Mods::default() });
    rt.paste("dropped");
    rt.frame(0.0);
    assert_eq!(rt.state.snap.text, "snap");
    assert!(!rt.state.snap.focused);
    #[cfg(feature = "extra-widgets")]
    assert_eq!(rt.state.steps, 0);
}

#[test]
fn an_empty_text_area_grows_to_hold_its_wrapped_placeholder_at_every_text_scale() {
    const HINT: &str = "Describe what changed, why it changed, and how a reviewer can check it";
    struct Form {
        scale: f32,
        filled: bool,
        hint: &'static str,
    }
    fn form(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.scale);
        let edit = TextEdit::new(if s.filled { HINT } else { "" });
        col()
            .items_start()
            .child(TextArea::new(&edit).placeholder(s.hint).width(Some(200.0)).build(&k).key("area"))
            .child(rune::el().key("below").size(200.0, 20.0))
    }
    let measure = |scale: f32, filled: bool, hint: &'static str| {
        let mut rt = Runtime::new(Form { scale, filled, hint }, form, (400.0, 2000.0), Env::new(true, 1.0));
        rt.frame(0.0);
        (find(&rt, "area").rect, find(&rt, "below").rect)
    };

    for scale in [1.0, 1.6, 2.5] {
        let (area, below) = measure(scale, false, HINT);
        let (filled, _) = measure(scale, true, HINT);
        assert_eq!(area[3], filled[3], "scale {scale}: empty area must match same words typed");
        assert!(below[1] >= area[1] + area[3], "scale {scale}: row below overlapped area: {area:?} vs {below:?}");
    }
    let (short_25, _) = measure(2.5, false, "Notes");
    let (long_25, _) = measure(2.5, false, HINT);
    assert!(
        long_25[3] > short_25[3],
        "at text scale 2.5 wrapped placeholder ({}) should outgrow minimum ({})",
        long_25[3],
        short_25[3]
    );
}

#[test]
fn an_empty_text_area_measures_again_when_its_placeholder_changes() {
    const HINT: &str = "Describe what changed, why it changed, and how a reviewer can check it";
    struct Form {
        hint: &'static str,
    }
    fn form(s: &Form, _: &mut Cx<Form>) -> El {
        let k = Kit::neutral(true).with_text_scale(2.5);
        let edit = TextEdit::new("");
        col().items_start().child(TextArea::new(&edit).placeholder(s.hint).width(Some(200.0)).build(&k).key("area"))
    }
    let mut rt = Runtime::new(Form { hint: "Notes" }, form, (400.0, 2000.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let short = find(&rt, "area").rect[3];
    rt.update(|s, _| s.hint = HINT);
    rt.frame(1.0 / 60.0);
    rt.settle_all();
    let long = find(&rt, "area").rect[3];
    assert!(long > short, "a longer placeholder left the area at {short}");
    rt.update(|s, _| s.hint = "Notes");
    rt.frame(2.0 / 60.0);
    rt.settle_all();
    assert_eq!(find(&rt, "area").rect[3], short);
}
