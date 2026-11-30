//! Headless integration tests for `SplitPane` and `SplitAxis`: nested horizontal/vertical
//! splits (`A | (B / C)`), drag + per-side minimum point clamping, pointer shielding over child
//! panes during drags, double-press balance callback, fine/coarse keyboard stepping and opt-in
//! `tab_stop`, `separator` accessibility role/orientation/label/range, and lost-release recovery.

use rune::accesskit::{Action, ActionData};
use rune::{Color, Cursor, Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, el};
use rune_kit::{Kit, SplitAxis, SplitPane};

use crate::support::find;

struct App {
    outer: f32,
    inner: f32,
    show_inner: bool,
    tab_stop: bool,
    rtl: bool,
    outer_resets: usize,
    inner_resets: usize,
    pane_a_moves: usize,
    pane_b_moves: usize,
    pane_c_moves: usize,
}

impl Default for App {
    fn default() -> Self {
        Self {
            outer: 0.4,
            inner: 0.5,
            show_inner: true,
            tab_stop: false,
            rtl: false,
            outer_resets: 0,
            inner_resets: 0,
            pane_a_moves: 0,
            pane_b_moves: 0,
            pane_c_moves: 0,
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let k = Kit::neutral(true);
    let pane_a = el()
        .key("pane-a")
        .hit()
        .cursor(Cursor::Pointer)
        .fill(Color::TRANSPARENT)
        .on_pointer_move_local(|s: &mut App, _, tx| {
            s.pane_a_moves += 1;
            tx.live_only();
        });
    let right = if s.show_inner {
        let pane_b = el()
            .key("pane-b")
            .hit()
            .cursor(Cursor::Pointer)
            .fill(Color::TRANSPARENT)
            .on_pointer_move_local(|s: &mut App, _, tx| {
                s.pane_b_moves += 1;
                tx.live_only();
            });
        let pane_c = el()
            .key("pane-c")
            .hit()
            .cursor(Cursor::Pointer)
            .fill(Color::TRANSPARENT)
            .on_pointer_move_local(|s: &mut App, _, tx| {
                s.pane_c_moves += 1;
                tx.live_only();
            });
        SplitPane::vertical(s.inner, pane_b, pane_c)
            .key("inner-split")
            .min_sizes(80.0, 90.0)
            .label("Resize top and bottom panes")
            .tab_stop(s.tab_stop)
            .step(0.05, 0.20)
            .on_change(|s: &mut App, r| s.inner = r)
            .on_double_press(|s: &mut App| {
                s.inner_resets += 1;
                s.inner = 0.62;
            })
            .build(&k)
    } else {
        el().key("pane-right-solo").hit().fill(Color::TRANSPARENT)
    };

    let root = SplitPane::new(SplitAxis::Horizontal, s.outer, pane_a, right)
        .key("outer-split")
        .min_sizes(120.0, 150.0)
        .label("Resize left and right panes")
        .tab_stop(s.tab_stop)
        .step(0.05, 0.20)
        .on_change(|s: &mut App, r| s.outer = r)
        .on_double_press(|s: &mut App| {
            s.outer_resets += 1;
            s.outer = 0.38;
        })
        .build(&k);

    if s.rtl { root.dir(Direction::Rtl) } else { root }
}

fn mount(s: App) -> Runtime<App> {
    let mut rt = Runtime::new(s, view, (601.0, 401.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn find_a11y<'a>(node: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(|c| c.as_array())
        .into_iter()
        .flatten()
        .find_map(|child| find_a11y(child, key))
}

fn press_key(rt: &mut Runtime<App>, key: Key, shift: bool) {
    let mods = Mods { shift, ..Mods::default() };
    rt.key(KeyEvent { key, mods });
    rt.frame(1.0 / 60.0);
}

#[test]
fn nested_horizontal_and_vertical_splits_lay_out_and_set_cursors() {
    let mut rt = mount(App::default());

    let a = find(&rt, "pane-a").rect;
    let b = find(&rt, "pane-b").rect;
    let c = find(&rt, "pane-c").rect;

    // 601 px total minus 1 px divider = 600 px available: 0.4 * 600 = 240, 0.6 * 600 = 360.
    assert!((a[2] - 240.0).abs() < 0.5, "pane A width={}", a[2]);
    assert!((a[3] - 401.0).abs() < 0.5, "pane A height={}", a[3]);
    // Inner right split is 360 x 401; minus 1 px horizontal divider = 400 px: 200 / 200.
    assert!((b[0] - 241.0).abs() < 0.5, "pane B x={}", b[0]);
    assert!((b[2] - 360.0).abs() < 0.5, "pane B width={}", b[2]);
    assert!((b[3] - 200.0).abs() < 0.5, "pane B height={}", b[3]);
    assert!((c[1] - 201.0).abs() < 0.5, "pane C y={}", c[1]);
    assert!((c[3] - 200.0).abs() < 0.5, "pane C height={}", c[3]);

    // Hovering each divider handle reports the axis-specific resize cursor.
    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_move(ox, oy);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeEw);

    let (ix, iy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_move(ix, iy);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNs);
}

#[test]
fn dragging_dividers_updates_ratios_and_clamps_to_per_side_minimums() {
    let mut rt = mount(App::default());

    // Drag outer horizontal handle +60 pt right (240 -> 300 out of 600 = 0.5).
    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_down(ox, oy);
    rt.frame(0.0);
    rt.pointer_move(ox + 60.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.5).abs() < 1e-3, "outer={}", rt.state.outer);

    // Push past right min_second (150 pt out of 600 -> max ratio 0.75).
    rt.pointer_move(ox + 500.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.75).abs() < 1e-3, "clamped max outer={}", rt.state.outer);
    assert!((find(&rt, "pane-b").rect[2] - 150.0).abs() < 0.5);

    // Push past left min_first (120 pt out of 600 -> min ratio 0.20).
    rt.pointer_move(ox - 500.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.20).abs() < 1e-3, "clamped min outer={}", rt.state.outer);
    assert!((find(&rt, "pane-a").rect[2] - 120.0).abs() < 0.5);
    rt.pointer_up(ox - 500.0, oy);
    rt.frame(0.0);

    // Drag inner vertical handle down past min_second (90 pt out of 400 -> max ratio 0.775)
    // and up past min_first (80 pt out of 400 -> min ratio 0.20).
    let (ix, iy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_down(ix, iy);
    rt.frame(0.0);
    rt.pointer_move(ix, iy + 300.0);
    rt.frame(0.0);
    assert!((rt.state.inner - 0.775).abs() < 1e-3, "clamped max inner={}", rt.state.inner);
    assert!((find(&rt, "pane-c").rect[3] - 90.0).abs() < 0.5);

    rt.pointer_move(ix, iy - 300.0);
    rt.frame(0.0);
    assert!((rt.state.inner - 0.20).abs() < 1e-3, "clamped min inner={}", rt.state.inner);
    assert!((find(&rt, "pane-b").rect[3] - 80.0).abs() < 0.5);
    rt.pointer_up(ix, iy - 300.0);
    rt.frame(0.0);
}

#[test]
fn pointer_moves_during_divider_drag_never_leak_into_sibling_panes() {
    let mut rt = mount(App::default());

    // At rest, moving over pane A reaches its on_pointer_move_local handler.
    let (ax, ay) = rt.find("pane-a").expect("pane a");
    rt.pointer_move(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.pane_a_moves, 1);

    // Start dragging the inner vertical divider and sweep the pointer across panes A, B, and C.
    let (ix, iy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_down(ix, iy);
    rt.frame(0.0);
    let before = (rt.state.pane_a_moves, rt.state.pane_b_moves, rt.state.pane_c_moves);

    let (bx, by) = rt.find("pane-b").expect("pane b");
    let (cx, cy) = rt.find("pane-c").expect("pane c");
    rt.pointer_move(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.cursor(), Cursor::ResizeNs, "resize cursor holds over sibling pane A");
    rt.pointer_move(bx, by);
    rt.frame(0.0);
    rt.pointer_move(cx, cy);
    rt.frame(0.0);
    assert_eq!(
        (rt.state.pane_a_moves, rt.state.pane_b_moves, rt.state.pane_c_moves),
        before,
        "child panes must receive zero pointer moves while any split divider is dragged",
    );

    // Releasing the drag removes the shields so panes receive pointer moves again.
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    rt.pointer_move(ax + 5.0, ay + 5.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pane_a_moves, before.0 + 1);
}

#[test]
fn double_press_invokes_app_balance_callback_independently_per_handle() {
    let mut rt = mount(App::default());

    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(0.02);
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(0.02);
    assert_eq!(rt.state.outer_resets, 1);
    assert_eq!(rt.state.inner_resets, 0);
    assert!((rt.state.outer - 0.38).abs() < 1e-6, "app callback chose 0.38, not hardcoded 0.5");

    let (ix, iy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(0.02);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(0.02);
    assert_eq!(rt.state.inner_resets, 1);
    assert!((rt.state.inner - 0.62).abs() < 1e-6);
}

#[test]
fn tab_stop_defaults_to_false_and_enables_fine_coarse_arrow_steps_when_opted_in() {
    // Default tab_stop is false: Tab does not focus either divider handle.
    let mut rt = mount(App::default());
    press_key(&mut rt, Key::Tab, false);
    let focused = rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key);
    assert_ne!(focused.as_deref(), Some("outer-split-handle"));
    assert_ne!(focused.as_deref(), Some("inner-split-handle"));

    // Opt in to tab_stop(true): Tab focuses handles, arrows step fine/coarse, Home/End clamp,
    // and Enter/Space trigger on_double_press.
    let mut rt = mount(App { tab_stop: true, ..App::default() });
    assert!(rt.accessibility_action("outer-split-handle", Action::Focus, None));
    rt.frame(0.0);
    assert!(find(&rt, "outer-split-handle").focused);

    press_key(&mut rt, Key::Right, false);
    assert!((rt.state.outer - 0.45).abs() < 1e-4, "fine right step: {}", rt.state.outer);

    press_key(&mut rt, Key::Right, true);
    assert!((rt.state.outer - 0.65).abs() < 1e-4, "coarse shift+right step: {}", rt.state.outer);

    press_key(&mut rt, Key::End, false);
    assert!((rt.state.outer - 0.75).abs() < 1e-3, "End clamps to max_ratio: {}", rt.state.outer);

    press_key(&mut rt, Key::Home, false);
    assert!((rt.state.outer - 0.20).abs() < 1e-3, "Home clamps to min_ratio: {}", rt.state.outer);

    press_key(&mut rt, Key::Enter, false);
    assert_eq!(rt.state.outer_resets, 1);
    assert!((rt.state.outer - 0.38).abs() < 1e-6);

    // Focus inner vertical handle and verify Up/Down fine & coarse steps + Space reset.
    assert!(rt.accessibility_action("inner-split-handle", Action::Focus, None));
    rt.frame(0.0);
    assert!(find(&rt, "inner-split-handle").focused);

    press_key(&mut rt, Key::Down, false);
    assert!((rt.state.inner - 0.55).abs() < 1e-4, "fine down step: {}", rt.state.inner);

    press_key(&mut rt, Key::Up, true);
    assert!((rt.state.inner - 0.35).abs() < 1e-4, "coarse shift+up step: {}", rt.state.inner);

    press_key(&mut rt, Key::Text(" ".into()), false);
    assert_eq!(rt.state.inner_resets, 1);
    assert!((rt.state.inner - 0.62).abs() < 1e-6);
}

#[test]
fn accessibility_exposes_separator_role_orientation_label_and_range_actions() {
    let mut rt = mount(App::default());
    let tree = rt.accessibility_json();

    let outer = find_a11y(&tree, "outer-split-handle").expect("outer a11y node");
    assert_eq!(outer["role"], "splitter");
    assert_eq!(outer["name"], "Resize left and right panes");
    assert_eq!(outer["orientation"], "vertical");
    let range = outer["range"].as_array().expect("range array");
    assert!((range[0].as_f64().unwrap() - 0.4).abs() < 1e-3);
    assert!((range[1].as_f64().unwrap() - 0.2).abs() < 1e-3);
    assert!((range[2].as_f64().unwrap() - 0.75).abs() < 1e-3);
    assert!((range[3].as_f64().unwrap() - 0.05).abs() < 1e-3);
    let actions = outer["actions"].as_array().expect("actions");
    assert!(actions.iter().any(|a| a == "increment"));
    assert!(actions.iter().any(|a| a == "set-value"));
    assert!(!actions.iter().any(|a| a == "focus"), "tab_stop defaults to false");

    let inner = find_a11y(&tree, "inner-split-handle").expect("inner a11y node");
    assert_eq!(inner["role"], "splitter");
    assert_eq!(inner["name"], "Resize top and bottom panes");
    assert_eq!(inner["orientation"], "horizontal");

    // Assistive technology adjusts ratios even when tab_stop is false.
    assert!(rt.accessibility_action("outer-split-handle", Action::Increment, None));
    rt.frame(0.0);
    assert!((rt.state.outer - 0.45).abs() < 1e-4);

    assert!(rt.accessibility_action("inner-split-handle", Action::SetValue, Some(ActionData::NumericValue(0.95))));
    rt.frame(0.0);
    assert!((rt.state.inner - 0.775).abs() < 1e-3, "SetValue clamps to min_second");
}

#[test]
fn lost_release_on_window_blur_and_escape_recovers_cleanly() {
    let mut rt = mount(App::default());

    // 1. Window loses focus while pointer is held outside the window (lost release).
    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_down(ox, oy);
    rt.frame(0.0);
    rt.pointer_move(ox + 90.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.55).abs() < 1e-3);

    rt.pointer_leave();
    rt.window_focus(false);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.40).abs() < 1e-3, "cancelled drag restores starting ratio");

    // Refocus and verify the drag shield is gone: pane A receives pointer moves again and a fresh drag works.
    rt.window_focus(true);
    let (ax, ay) = rt.find("pane-a").expect("pane a");
    let before_a = rt.state.pane_a_moves;
    rt.pointer_move(ax, ay);
    rt.frame(0.0);
    assert_eq!(rt.state.pane_a_moves, before_a + 1, "shield cleared after lost release");

    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_down(ox, oy);
    rt.frame(0.0);
    rt.pointer_move(ox + 60.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.50).abs() < 1e-3);

    // 2. Pressing Escape mid-drag cancels cleanly and removes the shield.
    press_key(&mut rt, Key::Escape, false);
    assert!((rt.state.outer - 0.40).abs() < 1e-3);
    let before_a = rt.state.pane_a_moves;
    rt.pointer_move(ax + 4.0, ay + 4.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pane_a_moves, before_a + 1, "shield cleared after Escape cancel");

    // 3. Unmounting a nested split mid-drag recovers cleanly with no stuck shield on remaining panes.
    let (ix, iy) = rt.find("inner-split-handle").expect("inner handle");
    rt.pointer_down(ix, iy);
    rt.frame(0.0);
    rt.pointer_move(ix, iy + 40.0);
    rt.frame(0.0);
    rt.update(|s, _| s.show_inner = false);
    rt.frame(0.0);
    rt.frame(0.0);
    let before_a = rt.state.pane_a_moves;
    rt.pointer_move(ax + 8.0, ay + 8.0);
    rt.frame(0.0);
    assert_eq!(rt.state.pane_a_moves, before_a + 1, "shield cleared after unmounting inner split");
}

#[test]
fn rtl_horizontal_drag_and_arrow_keys_move_in_visual_direction() {
    let mut rt = mount(App { rtl: true, tab_stop: true, ..App::default() });
    assert!(rt.accessibility_action("outer-split-handle", Action::Focus, None));
    rt.frame(0.0);

    // In RTL, first pane sits on the right, so Left widens first pane (+ratio) and Right narrows it (-ratio).
    press_key(&mut rt, Key::Left, false);
    assert!((rt.state.outer - 0.45).abs() < 1e-4, "RTL Left widens first pane: {}", rt.state.outer);
    press_key(&mut rt, Key::Right, false);
    assert!((rt.state.outer - 0.40).abs() < 1e-4, "RTL Right narrows first pane: {}", rt.state.outer);

    // In RTL, dragging the divider left widens the first (right-hand) pane.
    let (ox, oy) = rt.find("outer-split-handle").expect("outer handle");
    rt.pointer_down(ox, oy);
    rt.frame(0.0);
    rt.pointer_move(ox - 60.0, oy);
    rt.frame(0.0);
    rt.pointer_up(ox - 60.0, oy);
    rt.frame(0.0);
    assert!((rt.state.outer - 0.50).abs() < 1e-3, "RTL drag left widens first pane: {}", rt.state.outer);
}

#[test]
fn keyless_split_pane_measures_and_clamps_via_layout_callback() {
    fn keyless_view(ratio: &f32, _: &mut Cx<f32>) -> El {
        let k = Kit::neutral(true);
        SplitPane::horizontal(*ratio, el().key("left"), el().key("right"))
            .min_sizes(100.0, 100.0)
            .on_change(|r: &mut f32, next| *r = next)
            .build(&k)
    }
    let mut rt = Runtime::new(0.5_f32, keyless_view, (401.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let (hx, hy) = rt.find("split-handle").expect("default split-handle");
    rt.pointer_down(hx, hy);
    rt.frame(0.0);
    rt.pointer_move(hx + 300.0, hy);
    rt.frame(0.0);
    rt.pointer_up(hx + 300.0, hy);
    rt.frame(0.0);
    // 401 - 1 = 400 available, min_second = 100 -> max ratio 0.75.
    assert!((rt.state - 0.75).abs() < 1e-3, "keyless clamped ratio={}", rt.state);
}
