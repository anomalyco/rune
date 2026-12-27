//! Regression tests verifying `Runtime::settle_all` lands hover fades (#12769).

use rune::{Color, Curve, Cx, Easing, El, Env, Runtime, col, el};

fn hover_of<S: 'static>(rt: &Runtime<S>, key: &str) -> f32 {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .hover
}

fn default_row_view(_: &(), _: &mut Cx<()>) -> El {
    el().key("row")
        .size(240.0, 30.0)
        .on_press(|_: &mut ()| {})
        .hover_fill(Color::WHITE)
}

fn custom_row_view(_: &(), _: &mut Cx<()>) -> El {
    let enter = Curve::linear(0.4);
    let exit = Curve::tween(0.5, Easing::EASE_OUT);
    el().key("row")
        .size(240.0, 30.0)
        .on_press(|_: &mut ()| {})
        .hover_fill(Color::WHITE)
        .hover_motion(enter, exit)
}

#[test]
fn settle_all_lands_default_hover_fade_out() {
    let mut rt = Runtime::new((), default_row_view, (240.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.pointer_move(60.0, 15.0);
    rt.frame(1.0);
    assert_eq!(hover_of(&rt, "row"), 1.0);

    rt.pointer_leave();
    rt.frame(0.0);
    assert!(rt.animating(), "default hover exit should still animate before settle_all");

    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.animating(), "default hover fade stayed active after settle_all");
    assert_eq!(hover_of(&rt, "row"), 0.0);
}

#[test]
fn settle_all_lands_custom_hover_motion_enter_and_exit() {
    let mut rt = Runtime::new((), custom_row_view, (240.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);

    rt.pointer_move(60.0, 15.0);
    rt.frame(0.0);
    assert!(rt.animating(), "custom hover enter should animate before settle_all");

    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.animating(), "custom hover enter stayed active after settle_all");
    assert_eq!(hover_of(&rt, "row"), 1.0);

    rt.pointer_leave();
    rt.frame(0.0);
    assert!(rt.animating(), "custom hover exit should animate before settle_all");

    rt.settle_all();
    rt.frame(0.0);
    assert!(!rt.animating(), "custom hover exit stayed active after settle_all");
    assert_eq!(hover_of(&rt, "row"), 0.0);
}

#[test]
fn settle_all_lands_hover_started_by_layout_under_resting_pointer() {
    fn view(show_spacer: &bool, _: &mut Cx<bool>) -> El {
        let curve = Curve::linear(0.4);
        let mut root = col().size(240.0, 150.0);
        if *show_spacer {
            root = root.child(el().key("spacer").size(240.0, 60.0));
        }
        root.child(
            el().key("row")
                .size(240.0, 30.0)
                .on_press(|_: &mut bool| {})
                .hover_fill(Color::WHITE)
                .hover_motion(curve, curve),
        )
    }

    let mut rt = Runtime::new(true, view, (240.0, 150.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Rest the pointer above `row` (over `spacer`).
    rt.pointer_move(60.0, 15.0);
    rt.frame(1.0);
    assert_eq!(hover_of(&rt, "row"), 0.0);

    // Removing `spacer` and settling moves `row` under the resting pointer.
    rt.update(|show_spacer, _| *show_spacer = false);
    rt.settle_all();
    for _ in 0..4 {
        rt.frame(0.0);
    }
    assert!(!rt.animating(), "hover started by settle stayed active");
    assert_eq!(hover_of(&rt, "row"), 1.0);
}
