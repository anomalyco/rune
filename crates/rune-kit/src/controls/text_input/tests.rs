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
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[0] >= r[0]
                && i.rect[0] < r[0] + r[2]
                && i.rect[1] >= r[1]
                && i.rect[1] < r[1] + r[3]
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
                TextInput::new(&s.ti_disabled)
                    .plain()
                    .state(State::Focus)
                    .disabled(true)
                    .build(&k)
                    .key("ti-disabled"),
            )
    }

    let mut rt = Runtime::new(
        S {
            ti: TextEdit::new("hello"),
            ta: TextEdit::new("hello"),
            ti_disabled: TextEdit::new("off"),
            forced: None,
        },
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
