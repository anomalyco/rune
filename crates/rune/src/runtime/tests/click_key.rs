use super::*;
use crate::el::{ScrollSpec, row};
use crate::text::{Link, TextHighlight};
use crate::tok::TextStyle;
use crate::{App, AppSpec, ClickError, Color, Spring, Transition, Tx, text};

#[test]
fn click_fires_on_press_on_first_frame_and_tracks_pointer() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col().size(200.0, 100.0).child(
                el().key("save")
                    .size(80.0, 32.0)
                    .on_press(|n: &mut u32| *n += 1),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    assert_eq!(rt.try_click("save"), Ok(()));
    assert_eq!(rt.state, 1);
    assert_eq!(rt.pointer(), Some((40.0, 16.0)));

    rt.click("save");
    assert_eq!(rt.state, 2);
}

#[test]
fn click_supports_keyed_suffix_paths_and_hidpi_scale() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col()
                .size(200.0, 100.0)
                .child(el().key("other").child(el().key("save").size(20.0, 20.0)))
                .child(
                    col().key("panel").child(
                        row()
                            .child(el().size(30.0, 20.0))
                            .child(
                                el().key("save")
                                    .size(40.0, 20.0)
                                    .on_press(|n: &mut u32| *n += 1),
                            ),
                    ),
                )
        },
        (200.0, 100.0),
        Env::new(true, 2.0),
    );

    rt.click("panel/save");
    assert_eq!(rt.state, 1);
    assert_eq!(rt.pointer(), Some((50.0, 30.0)));
}

#[test]
fn click_settles_spring_animation_before_clicking() {
    struct State {
        x: f32,
        clicks: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().size(260.0, 100.0).child(
            el().key("save")
                .absolute(s.x, 10.0)
                .size(40.0, 30.0)
                .on_press(|s: &mut State| s.clicks += 1),
        )
    }

    let mut rt = Runtime::new(
        State { x: 0.0, clicks: 0 },
        view,
        (260.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.x = 160.0;
        tx.motion(Spring::new(0.3, 0.0));
    });
    rt.frame(1.0 / 120.0);
    rt.frame(0.03);
    let mid_x = rt.presented("save").expect("save presented").0[0];
    assert!(
        mid_x > 0.0 && mid_x < 160.0 && rt.animating,
        "expected spring mid-flight before click, got x={mid_x}"
    );

    rt.click("save");
    assert_eq!(rt.state.clicks, 1);
    let settled_x = rt.presented("save").expect("save settled").0[0];
    assert!((settled_x - 160.0).abs() < 1e-3, "got x={settled_x}");
    assert_eq!(rt.pointer(), Some((180.0, 25.0)));
}

#[test]
fn click_settles_entering_sliding_dialog_chain() {
    #[derive(Default)]
    struct State {
        open: bool,
        saved: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(260.0, 120.0).child(
            el().key("open")
                .size(60.0, 24.0)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.open = true;
                    tx.motion(Spring::new(0.3, 0.0));
                }),
        );
        if s.open {
            root = root.child(
                col()
                    .key("dialog")
                    .absolute(20.0, 40.0)
                    .size(100.0, 40.0)
                    .transition(Transition::offset(120.0, 0.0))
                    .child(
                        el().key("save")
                            .size(80.0, 32.0)
                            .on_press(|s: &mut State| s.saved += 1),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (260.0, 120.0), Env::new(true, 1.0));
    rt.click("open");
    assert!(rt.state.open);
    let mid_x = rt.presented("save").expect("dialog save mid-enter").0[0];
    assert!(mid_x > 25.0, "expected dialog still sliding in, got x={mid_x}");

    rt.click("save");
    assert_eq!(rt.state.saved, 1);
    let final_x = rt.presented("save").expect("dialog save settled").0[0];
    assert!((final_x - 20.0).abs() < 1e-3, "got x={final_x}");
    assert_eq!(rt.pointer(), Some((60.0, 56.0)));
}

#[test]
fn click_settles_fading_in_element() {
    #[derive(Default)]
    struct State {
        shown: bool,
        confirmed: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = col().size(200.0, 100.0).child(
            el().key("show")
                .size(60.0, 24.0)
                .on_press(|s: &mut State, tx: &mut Tx| {
                    s.shown = true;
                    tx.motion(Spring::new(0.3, 0.0));
                }),
        );
        if s.shown {
            root = root.child(
                el().key("confirm")
                    .size(80.0, 30.0)
                    .transition(Transition::opacity())
                    .on_press(|s: &mut State| s.confirmed += 1),
            );
        }
        root
    }

    let mut rt = Runtime::new(State::default(), view, (200.0, 100.0), Env::new(true, 1.0));
    rt.click("show");
    let (_, opacity) = rt.presented("confirm").expect("confirm fading in");
    assert!(opacity < 1.0, "expected fade mid-flight, got opacity={opacity}");

    rt.click("confirm");
    assert_eq!(rt.state.confirmed, 1);
    let (_, settled_opacity) = rt.presented("confirm").expect("confirm settled");
    assert!((settled_opacity - 1.0).abs() < 1e-3, "got opacity={settled_opacity}");
}

#[test]
fn click_hits_visible_centre_of_partially_clipped_scroll_row() {
    #[derive(Default)]
    struct State {
        row2_clicks: u32,
        tall_clicks: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let rows = (0..10).map(|i| {
            let item = el().key(format!("row-{i}")).size(100.0, 20.0);
            if i == 2 {
                item.on_press(|s: &mut State| s.row2_clicks += 1)
            } else {
                item
            }
        });
        col()
            .size(100.0, 80.0)
            .child(el().key("header").size(100.0, 20.0))
            .child(
                col()
                    .key("viewport")
                    .size(100.0, 50.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .key("list")
                            .on_press(|s: &mut State| s.tall_clicks += 1)
                            .children(rows),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (100.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    // Viewport covers y in [20, 70); row-2 spans y in [60, 80), so its raw centre (70) is clipped
    // out, while its visible slice [60, 70) centres at y = 65.
    assert_eq!(rt.find("row-2"), Some((50.0, 70.0)));
    rt.click("row-2");
    assert_eq!(rt.state.row2_clicks, 1);
    assert_eq!(rt.pointer(), Some((50.0, 65.0)));

    // list spans y in [20, 220), so raw centre (120) is below the window; visible centre is y = 45.
    rt.click("list");
    assert_eq!(rt.state.tall_clicks, 1);
    assert_eq!(rt.pointer(), Some((50.0, 45.0)));
}

#[test]
fn try_click_rejects_clipped_scroll_row_without_moving_pointer() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            let list = col().children((0..40).map(|i| {
                el().key(format!("row-{i}"))
                    .size(100.0, 20.0)
                    .on_press(|n: &mut u32| *n += 1)
            }));
            col()
                .size(100.0, 80.0)
                .child(el().key("top").size(100.0, 20.0))
                .child(
                    col()
                        .key("viewport")
                        .size(100.0, 50.0)
                        .scroll(ScrollSpec::default())
                        .child(list),
                )
        },
        (100.0, 80.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(12.0, 8.0);

    let err = rt.try_click("row-30").expect_err("row-30 is scrolled out");
    assert_eq!(
        err,
        ClickError::NotVisible {
            key: String::from("row-30"),
            rect: [0.0, 620.0, 100.0, 20.0],
            visible_within: [0.0, 20.0, 100.0, 50.0],
        }
    );
    let msg = err.to_string();
    assert!(msg.contains("\"row-30\"") && msg.contains("clipped"), "{msg}");
    assert_eq!(rt.state, 0);
    assert_eq!(rt.pointer(), Some((12.0, 8.0)));
}

#[test]
fn try_click_rejects_offscreen_element_outside_window() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col().size(200.0, 100.0).child(
                el().key("far")
                    .absolute(400.0, 10.0)
                    .size(50.0, 30.0)
                    .on_press(|n: &mut u32| *n += 1),
            )
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    let err = rt.try_click("far").expect_err("far is off-screen");
    assert_eq!(
        err,
        ClickError::NotVisible {
            key: String::from("far"),
            rect: [400.0, 10.0, 50.0, 30.0],
            visible_within: [0.0, 0.0, 200.0, 100.0],
        }
    );
    assert_eq!(rt.state, 0);
    assert_eq!(rt.pointer(), None);
}

#[test]
fn try_click_rejects_zero_size_elements() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col()
                .size(200.0, 100.0)
                .child(el().key("zero-w").size(0.0, 20.0).on_press(|n: &mut u32| *n += 1))
                .child(el().key("zero-h").size(20.0, 0.0).on_press(|n: &mut u32| *n += 1))
                .child(el().key("zero-both").size(0.0, 0.0).on_press(|n: &mut u32| *n += 1))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );

    for key in ["zero-w", "zero-h", "zero-both"] {
        let err = rt.try_click(key).expect_err("zero-size element is not clickable");
        assert!(matches!(err, ClickError::ZeroSize { key: ref k, .. } if k == key), "{err:?}");
        assert!(err.to_string().contains("zero"), "{err}");
    }
    assert_eq!(rt.state, 0);
    assert_eq!(rt.pointer(), None);
}

#[test]
fn try_click_rejects_missing_empty_and_exiting_keys() {
    let mut rt = Runtime::new(
        true,
        |shown: &bool, _: &mut Cx<bool>| {
            col().size(200.0, 100.0).children(shown.then(|| {
                el().key("sheet")
                    .size(80.0, 40.0)
                    .transition(Transition::opacity())
            }))
        },
        (200.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert_eq!(
        rt.try_click("missing"),
        Err(ClickError::NotFound { key: String::from("missing") })
    );
    assert_eq!(
        rt.try_click(""),
        Err(ClickError::NotFound { key: String::new() })
    );

    // Start exiting transition, then try_click settles and reports NotFound.
    rt.update(|shown, tx| {
        *shown = false;
        tx.motion(Spring::new(0.3, 0.0));
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.try_click("sheet"),
        Err(ClickError::NotFound { key: String::from("sheet") })
    );
    assert_eq!(rt.pointer(), None);
}

#[test]
#[should_panic(expected = "cannot click \"missing\": no live element with that key")]
fn click_panics_with_clear_message_for_missing_key() {
    let mut rt = Runtime::new((), |_: &(), _: &mut Cx<()>| el().size(100.0, 100.0), (100.0, 100.0), Env::new(true, 1.0));
    rt.click("missing");
}

#[test]
#[should_panic(expected = "cannot click \"hidden\": element box")]
fn click_panics_with_clear_message_for_clipped_key() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(100.0, 100.0).child(el().key("hidden").absolute(250.0, 0.0).size(40.0, 20.0))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.click("hidden");
}

#[test]
#[should_panic(expected = "cannot click \"empty\": element has zero or non-finite size")]
fn click_panics_with_clear_message_for_zero_size_key() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            col().size(100.0, 100.0).child(el().key("empty").size(0.0, 20.0))
        },
        (100.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.click("empty");
}

#[test]
fn click_handles_visible_and_clipped_inline_links_and_highlights() {
    #[derive(Default)]
    struct State {
        links: Vec<String>,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(240.0, 100.0)
            .child(
                text("Open docs or mark here")
                    .font(style)
                    .link(Link::new(5..9, "docs"))
                    .text_highlight(TextHighlight::new(13..17, Color::WHITE).key("mark"))
                    .on_link(|s: &mut State, id, _| s.links.push(id.to_owned())),
            )
            .child(
                col()
                    .size(240.0, 40.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        col()
                            .child(el().size(240.0, 200.0))
                            .child(
                                text("Hidden link and note")
                                    .font(style)
                                    .link(Link::new(7..11, "hidden-link"))
                                    .text_highlight(TextHighlight::new(16..20, Color::WHITE).key("hidden-mark"))
                                    .on_link(|s: &mut State, id, _| s.links.push(id.to_owned())),
                            ),
                    ),
            )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 100.0), Env::new(true, 1.0));
    rt.click("docs");
    assert_eq!(rt.state.links, vec!["docs"]);
    assert_eq!(rt.try_click("mark"), Ok(()));

    assert!(matches!(
        rt.try_click("hidden-link"),
        Err(ClickError::NotVisible { ref key, .. }) if key == "hidden-link"
    ));
    assert!(matches!(
        rt.try_click("hidden-mark"),
        Err(ClickError::NotVisible { ref key, .. }) if key == "hidden-mark"
    ));
    assert_eq!(rt.state.links, vec!["docs"]);
}

#[test]
fn click_handles_visible_and_clipped_rotated_element() {
    let mut rt = Runtime::new(
        0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col()
                .size(200.0, 120.0)
                .child(
                    el().key("tilted")
                        .absolute(40.0, 30.0)
                        .size(60.0, 40.0)
                        .rotate(0.4)
                        .on_press(|n: &mut u32| *n += 1),
                )
                .child(
                    el().key("tilted-off")
                        .absolute(400.0, 30.0)
                        .size(60.0, 40.0)
                        .rotate(0.4)
                        .on_press(|n: &mut u32| *n += 1),
                )
        },
        (200.0, 120.0),
        Env::new(true, 1.0),
    );

    rt.click("tilted");
    assert_eq!(rt.state, 1);
    assert!(matches!(
        rt.try_click("tilted-off"),
        Err(ClickError::NotVisible { ref key, .. }) if key == "tilted-off"
    ));
    assert_eq!(rt.state, 1);
}

#[test]
fn click_works_with_app_headless_runtime() {
    let spec = AppSpec::new(
        "click-test",
        (160.0, 80.0),
        || 0u32,
        |_: &u32, _: &mut Cx<u32>| {
            col().size(160.0, 80.0).child(
                el().key("go")
                    .size(60.0, 28.0)
                    .on_press(|n: &mut u32| *n += 1),
            )
        },
    );
    let mut rt = App::new(spec).headless_runtime((160.0, 80.0), Env::new(true, 1.0));
    rt.click("go");
    assert_eq!(rt.state, 1);
}
