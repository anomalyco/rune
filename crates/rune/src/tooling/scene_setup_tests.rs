//! Tests for `rune::scene_hover`, `rune::scene_focus` and `--script` `focus_key`.

use rune_json::{Value, json};

use crate::tooling::{Kind, ScriptEvent, parse_script, script_input, tree_rune_json};
use crate::{Anim, App, AppSpec, Color, Curve, Cx, Easing, El, Env, Playground, Runtime, Transition, Tx, col, el, row};

#[derive(Default)]
struct ListState {
    hovered_row: Option<usize>,
    focused_row: Option<usize>,
}

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn list_view(s: &ListState, cx: &mut Cx<ListState>) -> El {
    cx.focus_ring(2.0, 2.0, rgb(0.23, 0.51, 0.96));
    let slow = Anim::from(Curve::tween(0.25, Easing::EASE_OUT));
    col()
        .key("root")
        .w_full()
        .h_full()
        .fill(rgb(0.07, 0.07, 0.07))
        .children((0..3).map(|i| {
            let mut r = row()
                .key(format!("row-{i}"))
                .w(240.0)
                .h(40.0)
                .fill(rgb(0.13, 0.13, 0.13))
                .hover(Color::WHITE.alpha(0.25))
                .hover_motion(slow, slow)
                .hover_group()
                .focusable(true)
                .on_hover_change(move |st: &mut ListState, inside: bool, _: &mut Tx| {
                    if inside {
                        st.hovered_row = Some(i);
                    } else if st.hovered_row == Some(i) {
                        st.hovered_row = None;
                    }
                })
                .on_focus_change(move |st: &mut ListState, focused: bool, _: &mut Tx| {
                    if focused {
                        st.focused_row = Some(i);
                    } else if st.focused_row == Some(i) {
                        st.focused_row = None;
                    }
                })
                .child(
                    el().key(format!("toolbar-{i}"))
                        .size(24.0, 24.0)
                        .fill(rgb(0.13, 0.77, 0.37))
                        .group_opacity(0.0, 1.0)
                        .group_motion(slow, slow),
                );
            if s.hovered_row == Some(i) {
                r = r.child(
                    el().key(format!("badge-{i}"))
                        .size(16.0, 16.0)
                        .fill(rgb(0.96, 0.62, 0.04))
                        .transition(Transition::opacity()),
                );
            }
            r
        }))
}

fn list_spec() -> AppSpec<ListState> {
    AppSpec {
        scenes: &[
            ("hover-row-1", |_: &mut ListState| {
                crate::scene_hover("row-1");
            }),
            ("focus-row-2-ring", |_: &mut ListState| {
                crate::scene_focus("row-2", true);
            }),
            ("focus-row-2-no-ring", |_: &mut ListState| {
                crate::scene_focus("row-2", false);
            }),
            ("hover-and-focus", |_: &mut ListState| {
                crate::scene_hover("row-0");
                crate::scene_focus("row-2", true);
            }),
            ("unknown-keys", |_: &mut ListState| {
                crate::scene_hover("does-not-exist");
                crate::scene_focus("also-missing", true);
            }),
            ("override-order", |_: &mut ListState| {
                crate::scene_hover("row-0");
                crate::scene_hover("row-2");
                crate::scene_focus("row-0", false);
                crate::scene_focus("row-1", true);
            }),
        ],
        ..AppSpec::new("List", (300.0, 200.0), ListState::default, list_view)
    }
}

fn runtime_for_scene(scene: Option<&str>) -> Runtime<ListState> {
    let (spec, state, _, runtime) = App::new(list_spec()).into_parts(scene);
    *crate::tooling::runtime_for_configured(
        &spec,
        state,
        spec.size,
        Env::new(true, 1.0),
        std::sync::Arc::new(|| {}),
        Some(runtime),
    )
}

fn find_el<'a>(tree: &'a Value, key: &str) -> &'a Value {
    tree["elements"]
        .as_array()
        .unwrap()
        .iter()
        .find(|e| e["key"].as_str() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?} in tree"))
}

#[test]
fn scene_setup_buffer_is_scoped_and_restores_on_panic() {
    let (_, outer) = crate::with_scene_setup(|| {
        crate::scene_hover("outer-row");
        let panicked = std::panic::catch_unwind(|| {
            crate::with_scene_setup(|| {
                crate::scene_hover("inner-row");
                crate::scene_focus("inner-btn", true);
                panic!("scene failed");
            })
        });
        assert!(panicked.is_err());
        crate::scene_focus("outer-btn", false);
    });
    assert_eq!(outer.hover.as_deref(), Some("outer-row"));
    assert_eq!(outer.focus, Some(("outer-btn".into(), false)));

    let (_, clean) = crate::with_scene_setup(|| {});
    assert!(clean.is_empty(), "outer setup must not leak into subsequent scopes");
}

#[test]
fn scene_hover_places_pointer_settles_tracks_and_fires_on_hover_change_on_frame_0() {
    let mut rt = runtime_for_scene(Some("hover-row-1"));
    rt.frame(0.0);

    assert_eq!(rt.state.hovered_row, Some(1), "on_hover_change fired for row-1");
    assert!(!rt.animating, "slow hover_motion and group_motion tracks settled on frame 0");
    let tree = tree_rune_json(&rt, 0.0);
    assert!(tree["pointer"]["at"].is_array(), "pointer placed at shown centre of row-1");
    let row0 = find_el(&tree, "row-0");
    let row1 = find_el(&tree, "row-1");
    assert!(row0["hover"].is_null(), "unhovered row stays at rest");
    assert_eq!(row1["hover"].as_f64(), Some(1.0), "row-1 hover track settled to 1.0");
    assert_eq!(find_el(&tree, "toolbar-0")["opacity"].as_f64(), Some(0.0));
    assert_eq!(find_el(&tree, "toolbar-1")["opacity"].as_f64(), Some(1.0), "hover_group child toolbar visible on frame 0");
    assert_eq!(find_el(&tree, "badge-1")["opacity"].as_f64(), Some(1.0), "on_hover_change mounted badge landed settled");
}

#[test]
fn scene_focus_applies_focus_and_respects_ring_flag() {
    let mut rt_ring = runtime_for_scene(Some("focus-row-2-ring"));
    rt_ring.frame(0.0);
    assert_eq!(rt_ring.state.focused_row, Some(2));
    let tree_ring = tree_rune_json(&rt_ring, 0.0);
    let row2 = find_el(&tree_ring, "row-2");
    assert_eq!(row2["focused"], true);
    assert_eq!(row2["focusVisible"], true);
    assert_eq!(find_el(&tree_ring, "row-1")["focused"], false);

    let mut rt_no_ring = runtime_for_scene(Some("focus-row-2-no-ring"));
    rt_no_ring.frame(0.0);
    assert_eq!(rt_no_ring.state.focused_row, Some(2));
    let tree_no_ring = tree_rune_json(&rt_no_ring, 0.0);
    let row2_no = find_el(&tree_no_ring, "row-2");
    assert_eq!(row2_no["focused"], true);
    assert_eq!(row2_no["focusVisible"], false);
}

#[test]
fn scene_hover_and_scene_focus_compose_and_last_call_wins() {
    let mut rt = runtime_for_scene(Some("hover-and-focus"));
    rt.frame(0.0);
    assert_eq!(rt.state.hovered_row, Some(0));
    assert_eq!(rt.state.focused_row, Some(2));
    let tree = tree_rune_json(&rt, 0.0);
    assert_eq!(find_el(&tree, "row-0")["hover"].as_f64(), Some(1.0));
    assert_eq!(find_el(&tree, "row-0")["focused"], false);
    assert_eq!(find_el(&tree, "row-2")["focused"], true);
    assert_eq!(find_el(&tree, "row-2")["focusVisible"], true);

    let mut overridden = runtime_for_scene(Some("override-order"));
    overridden.frame(0.0);
    assert_eq!(overridden.state.hovered_row, Some(2));
    assert_eq!(overridden.state.focused_row, Some(1));
    let otree = tree_rune_json(&overridden, 0.0);
    assert_eq!(find_el(&otree, "row-2")["hover"].as_f64(), Some(1.0));
    assert_eq!(find_el(&otree, "row-1")["focused"], true);
    assert_eq!(find_el(&otree, "row-1")["focusVisible"], true);
}

#[test]
fn scene_hover_and_scene_focus_unknown_keys_are_safe_no_ops() {
    let mut rt = runtime_for_scene(Some("unknown-keys"));
    rt.frame(0.0);
    assert_eq!(rt.state.hovered_row, None);
    assert_eq!(rt.state.focused_row, None);
    let tree = tree_rune_json(&rt, 0.0);
    assert!(tree["pointer"].is_null());
    for i in 0..3 {
        let r = find_el(&tree, &format!("row-{i}"));
        assert!(r["hover"].is_null());
        assert_eq!(r["focused"], false);
    }
}

#[test]
fn playground_applies_scene_hover_and_scene_focus() {
    let mut rt = App::new(list_spec())
        .playground(Playground::new())
        .headless_runtime((800.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.open_playground("hover-and-focus", None);

    let row0 = rt.playground_element("row-0").expect("row-0 on playground stage");
    let row2 = rt.playground_element("row-2").expect("row-2 on playground stage");
    assert!((row0.hover - 1.0).abs() < 1e-3, "Playground applied scene_hover to row-0: {}", row0.hover);
    assert!(row2.focused && row2.focus_visible, "Playground applied scene_focus(row-2, true)");
}

#[test]
fn script_focus_key_parses_defaults_ring_true_and_focuses_without_tab_counts() {
    let events = parse_script(json!([
        { "t": 0.1, "focus_key": "row-2" },
        { "t": 0.2, "focus_key": "row-1", "ring": false },
        { "t": 0.3, "focus_key": "row-0", "ring": true, "wait_s": 1.5 }
    ]));
    assert!(matches!(&events[0].kind, Kind::FocusKey { key, ring: true } if key == "row-2"));
    assert!(matches!(&events[0].public().event, ScriptEvent::FocusKey { key, ring: true } if key == "row-2"));
    assert!(matches!(&events[1].kind, Kind::FocusKey { key, ring: false } if key == "row-1"));
    assert!(matches!(&events[1].public().event, ScriptEvent::FocusKey { key, ring: false } if key == "row-1"));
    assert!(matches!(&events[2].kind, Kind::AwaitKey { key, wait_s } if key == "row-0" && (*wait_s - 1.5).abs() < 1e-9));
    assert!(matches!(&events[3].kind, Kind::FocusKey { key, ring: true } if key == "row-0"));

    // Apply via script_input on a headless Runtime: ring defaults to true, then ring=false, then unknown key no-op.
    let mut rt = runtime_for_scene(None);
    rt.frame(0.0);
    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &events[0].kind, (0.0, 0.0)));
    }
    rt.frame(0.0);
    let t0 = tree_rune_json(&rt, 0.0);
    assert_eq!(find_el(&t0, "row-2")["focused"], true);
    assert_eq!(find_el(&t0, "row-2")["focusVisible"], true);

    {
        let (core, mut app) = rt.split_mut();
        assert!(script_input(core, &mut app, &events[1].kind, (0.0, 0.0)));
    }
    rt.frame(0.0);
    let t1 = tree_rune_json(&rt, 0.0);
    assert_eq!(find_el(&t1, "row-1")["focused"], true);
    assert_eq!(find_el(&t1, "row-1")["focusVisible"], false);

    // Unknown key in focus_key leaves current focus intact or untouched without panicking.
    let missing = parse_script(json!([{ "t": 0.0, "focus_key": "no-such-row" }]));
    let mut rt_missing = runtime_for_scene(None);
    rt_missing.frame(0.0);
    {
        let (core, mut app) = rt_missing.split_mut();
        assert!(script_input(core, &mut app, &missing[0].kind, (0.0, 0.0)));
    }
    rt_missing.frame(0.0);
    let tm = tree_rune_json(&rt_missing, 0.0);
    assert_eq!(find_el(&tm, "row-0")["focused"], false);
    assert_eq!(find_el(&tm, "row-1")["focused"], false);
    assert_eq!(find_el(&tm, "row-2")["focused"], false);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn headless_scene_snap_and_script_focus_key_end_to_end() {
    if !crate::render::Gpu::test_adapter_available() { return; }
    let _turn = crate::tooling::headless_run::test_turn();
    let dir = std::env::temp_dir().join(format!("rune-scene-hover-focus-{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    std::fs::create_dir_all(&dir).unwrap();

    // 1. --scene hover-row-1 --snap --tree captures settled hover and hover_group toolbar without a script.
    let hover_snap = dir.join("hover.png");
    let hover_tree = dir.join("hover.json");
    App::new(list_spec())
        .args([
            "--scene", "hover-row-1",
            "--scale", "1",
            "--snap", hover_snap.to_str().unwrap(),
            "--tree", hover_tree.to_str().unwrap(),
        ].map(String::from))
        .try_run()
        .unwrap();
    let htree: Value = rune_json::parse_owned(&std::fs::read_to_string(&hover_tree).unwrap()).unwrap();
    assert_eq!(find_el(&htree, "row-1")["hover"].as_f64(), Some(1.0));
    assert_eq!(find_el(&htree, "toolbar-1")["opacity"].as_f64(), Some(1.0));
    assert_eq!(find_el(&htree, "badge-1")["opacity"].as_f64(), Some(1.0));
    // Verify the green toolbar inside row-1 (y = 40..80, x = 0..24) actually rendered in the PNG.
    let himg = crate::tooling::test_png::open(&hover_snap).unwrap();
    let px = himg.get_pixel(12, 52).0;
    assert!(px[1] > px[0] + 40 && px[1] > px[2] + 40, "hovered row-1 toolbar rendered green: {px:?}");

    // 2. --scene focus-row-2-ring --tree captures focused row with focus ring without a script.
    let focus_tree = dir.join("focus.json");
    App::new(list_spec())
        .args([
            "--scene", "focus-row-2-ring",
            "--scale", "1",
            "--tree", focus_tree.to_str().unwrap(),
        ].map(String::from))
        .try_run()
        .unwrap();
    let ftree: Value = rune_json::parse_owned(&std::fs::read_to_string(&focus_tree).unwrap()).unwrap();
    assert_eq!(find_el(&ftree, "row-2")["focused"], true);
    assert_eq!(find_el(&ftree, "row-2")["focusVisible"], true);

    // 3. --script with focus_key focuses row-2 at t = 0 without Tab presses.
    let script_path = dir.join("focus.script.json");
    std::fs::write(&script_path, rune_json::to_string(&json!([
        { "t": 0.0, "focus_key": "row-2" }
    ])).unwrap()).unwrap();
    let script_tree = dir.join("script_focus.json");
    App::new(list_spec())
        .args([
            "--script", script_path.to_str().unwrap(),
            "--at", "0",
            "--scale", "1",
            "--tree", script_tree.to_str().unwrap(),
        ].map(String::from))
        .try_run()
        .unwrap();
    let stree: Value = rune_json::parse_owned(&std::fs::read_to_string(&script_tree).unwrap()).unwrap();
    assert_eq!(find_el(&stree, "row-2")["focused"], true);
    assert_eq!(find_el(&stree, "row-2")["focusVisible"], true);

    std::fs::remove_dir_all(&dir).ok();
}
