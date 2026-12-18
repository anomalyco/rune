//! Headless runtime tests for keyboard and assistive-technology column resizing on [`Table`].

use std::borrow::Cow;

use rune::a11y::{Action, ActionData};
use rune::rune_json::Value;
use rune::runtime::ElementInfo;
use rune::{Cx, Direction, El, Env, Key, KeyEvent, Mods, Runtime, col};

use super::{Cell, ColumnResizeMode, Table, TableColumn, TableState};
use crate::Kit;

fn assert_close(actual: f32, expected: f32, msg: &str) {
    assert!((actual - expected).abs() <= 0.5, "{msg}: expected {expected}, got {actual}");
}

fn find_el<S: 'static>(rt: &Runtime<S>, pred: impl Fn(&ElementInfo) -> bool) -> Option<ElementInfo> {
    rt.elements().into_iter().find(pred)
}

fn find_a11y<'a>(v: &'a Value, role: &str, name: &str) -> Option<&'a Value> {
    if v["role"] == role && v["name"] == name {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, role, name))
}

fn press<S: 'static>(rt: &mut Runtime<S>, key: Key, shift: bool) {
    rt.key(KeyEvent { key, mods: Mods { shift, ..Mods::default() } });
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
}

fn release<S: 'static>(rt: &mut Runtime<S>, key: Key) {
    rt.key_up(KeyEvent::from(key));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt.frame(1.0 / 60.0);
}

fn actions_of(node: &Value) -> Vec<&str> {
    node["actions"].as_array().map_or(Vec::new(), |a| a.iter().filter_map(Value::as_str).collect())
}

struct PairApp {
    table: TableState,
    keyboard_resize: bool,
    rtl: bool,
    resize_ends: Vec<Vec<(String, f32)>>,
}

fn pair_view(s: &PairApp, _: &mut Cx<PairApp>) -> El {
    let k = Kit::neutral(true);
    let tbl =
        Table::new(|s: &PairApp| &s.table, |s: &mut PairApp| &mut s.table, |_| 3, |_, i| Cow::Owned(format!("r{i}")))
            .keyboard_resize(s.keyboard_resize)
            .column(TableColumn::new("name", "Name").width(160.0).min(80.0).max(240.0))
            .column(TableColumn::new("size", "Size").width(120.0).min(60.0).max(200.0))
            .cell(|_, i, c| Cell::text(format!("{c}-{i}")))
            .on_column_resize_end(|s: &mut PairApp, cols, _| {
                s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
            })
            .build(s, &k)
            .h(240.0);
    let root = col().size(480.0, 240.0).child(tbl);
    if s.rtl { root.dir(Direction::Rtl) } else { root }
}

#[test]
fn keyboard_resize_defaults_to_false_and_exposes_separator_range_and_assistive_actions() {
    let mut rt = Runtime::new(
        PairApp { table: TableState::new(), keyboard_resize: false, rtl: false, resize_ends: Vec::new() },
        pair_view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let handle = find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Name"))
        .expect("Resize Name separator");
    assert!(!handle.focusable, "keyboard_resize defaults to false");

    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "splitter", "Resize Name").expect("splitter a11y node");
    assert_eq!(node["orientation"], "vertical");
    assert!(node.get("description").is_none(), "hint omitted when keyboard_resize is false");
    let range = node["range"].as_array().expect("range array");
    assert_eq!(range[0].as_f64(), Some(160.0));
    assert_eq!(range[1].as_f64(), Some(80.0));
    // Capped at 220 (not 240) because Size starts at 120 with min 60.
    assert_eq!(range[2].as_f64(), Some(220.0));
    assert_eq!(range[3].as_f64(), Some(16.0));
    let acts = actions_of(node);
    assert!(acts.contains(&"increment"));
    assert!(acts.contains(&"decrement"));
    assert!(acts.contains(&"set-value"));
    assert!(!acts.contains(&"focus"));

    // Tab stays on the table and never lands on a resize divider.
    press(&mut rt, Key::Tab, false);
    assert_eq!(find_el(&rt, |e| e.focused).and_then(|e| e.key).as_deref(), Some("table"));
    press(&mut rt, Key::Tab, false);
    assert!(
        find_el(&rt, |e| e.focused && e.role == "separator").is_none(),
        "divider is not a Tab stop when keyboard_resize is false"
    );

    // Assistive technology can still step and set column widths without keyboard_resize.
    assert!(rt.accessibility_action_by_role("separator", "Resize Name", Action::Increment, None).expect("increment"));
    settle(&mut rt);
    assert_close(rt.state.table.column_width("name").unwrap(), 176.0, "name +16");
    assert_close(rt.state.table.column_width("size").unwrap(), 104.0, "size -16");
    assert_eq!(rt.state.resize_ends.len(), 1);

    assert!(
        rt.accessibility_action_by_role(
            "separator",
            "Resize Name",
            Action::SetValue,
            Some(ActionData::NumericValue(190.0)),
        )
        .expect("set-value")
    );
    settle(&mut rt);
    assert_close(rt.state.table.column_width("name").unwrap(), 190.0, "name 190");
    assert_close(rt.state.table.column_width("size").unwrap(), 90.0, "size 90");
    assert_eq!(rt.state.resize_ends.len(), 2);
}

#[test]
fn keyboard_resize_pair_mode_steps_clamps_escapes_resets_and_commits_once() {
    let mut rt = Runtime::new(
        PairApp { table: TableState::new(), keyboard_resize: true, rtl: false, resize_ends: Vec::new() },
        pair_view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let tree = rt.accessibility_json();
    let node = find_a11y(&tree, "splitter", "Resize Name").expect("splitter a11y node");
    assert!(actions_of(node).contains(&"focus"));
    assert!(
        node["description"].as_str().is_some_and(|s| !s.is_empty()),
        "keyboard_resize exposes usage hint description"
    );

    // First Tab focuses the table; second Tab focuses the first resize divider.
    press(&mut rt, Key::Tab, false);
    press(&mut rt, Key::Tab, false);
    let focused = find_el(&rt, |e| e.focused).expect("focused divider");
    assert_eq!(focused.role, "separator");
    assert_eq!(focused.label.as_deref(), Some("Resize Name"));

    // Held ArrowRight (press + repeat) resizes immediately but commits only once on key-up.
    press(&mut rt, Key::Right, false);
    rt.repeat_key(KeyEvent::from(Key::Right));
    settle(&mut rt);
    assert_close(rt.state.table.column_width("name").unwrap(), 192.0, "name +32");
    assert_close(rt.state.table.column_width("size").unwrap(), 88.0, "size -32");
    assert!(rt.state.resize_ends.is_empty(), "on_column_resize_end must not fire before key-up or blur");
    release(&mut rt, Key::Right);
    assert_eq!(rt.state.resize_ends.len(), 1);
    assert_close(rt.state.resize_ends[0][0].1, 192.0, "commit name");
    assert_close(rt.state.resize_ends[0][1].1, 88.0, "commit size");

    // Blurring after key-up does not emit a duplicate commit.
    press(&mut rt, Key::Tab, false);
    assert_eq!(rt.state.resize_ends.len(), 1);

    // Re-focus Name divider: Shift+Left steps coarse (-64), End/Home clamp to paired bounds.
    assert!(rt.accessibility_action_by_role("separator", "Resize Name", Action::Focus, None).expect("refocus"));
    settle(&mut rt);
    press(&mut rt, Key::Left, true);
    assert_close(rt.state.table.column_width("name").unwrap(), 128.0, "name -64");
    assert_close(rt.state.table.column_width("size").unwrap(), 152.0, "size +64");
    release(&mut rt, Key::Left);
    assert_eq!(rt.state.resize_ends.len(), 2);

    press(&mut rt, Key::End, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 220.0, "End name max");
    assert_close(rt.state.table.column_width("size").unwrap(), 60.0, "End size min");
    release(&mut rt, Key::End);
    assert_eq!(rt.state.resize_ends.len(), 3);

    press(&mut rt, Key::Home, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 80.0, "Home name min");
    assert_close(rt.state.table.column_width("size").unwrap(), 200.0, "Home size max");
    release(&mut rt, Key::Home);
    assert_eq!(rt.state.resize_ends.len(), 4);

    // Escape restores the widths captured when the divider received focus (192 / 88).
    press(&mut rt, Key::Escape, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 192.0, "Escape name");
    assert_close(rt.state.table.column_width("size").unwrap(), 88.0, "Escape size");
    assert_eq!(rt.state.resize_ends.len(), 4);

    // Enter without a fit handler resets both paired column overrides.
    press(&mut rt, Key::Enter, false);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);

    // Uncommitted step followed by Escape restores without firing on_column_resize_end.
    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 176.0, "temp +16");
    press(&mut rt, Key::Escape, false);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
    assert_eq!(rt.state.resize_ends.len(), 4);

    // Uncommitted step followed by blur (without key-up) commits once.
    press(&mut rt, Key::Right, false);
    press(&mut rt, Key::Tab, false);
    assert_eq!(rt.state.resize_ends.len(), 5);
    assert_close(rt.state.resize_ends[4][0].1, 176.0, "blur commit name");
}

#[test]
fn keyboard_resize_single_mode_unbounded_max_and_fit_handler() {
    struct SingleApp {
        table: TableState,
        fits: Vec<String>,
        resize_ends: Vec<Vec<(String, f32)>>,
    }

    fn view(s: &SingleApp, _: &mut Cx<SingleApp>) -> El {
        let k = Kit::neutral(true);
        col().size(480.0, 240.0).child(
            Table::new(
                |s: &SingleApp| &s.table,
                |s: &mut SingleApp| &mut s.table,
                |_| 2,
                |_, i| Cow::Owned(format!("r{i}")),
            )
            .scroll_wide(true)
            .resize_mode(ColumnResizeMode::Single)
            .keyboard_resize(true)
            .column(TableColumn::new("c0", "Col 0").width(140.0).min(80.0).max(200.0))
            .column(TableColumn::new("c1", "Col 1").width(140.0).min(80.0))
            .cell(|_, i, c| Cell::text(format!("{c}-{i}")))
            .on_column_fit(|s: &mut SingleApp, col_id, _| s.fits.push(col_id.to_owned()))
            .on_column_resize_end(|s: &mut SingleApp, cols, _| {
                s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
            })
            .build(s, &k)
            .h(240.0),
        )
    }

    let mut rt = Runtime::new(
        SingleApp { table: TableState::new(), fits: Vec::new(), resize_ends: Vec::new() },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(rt.accessibility_action_by_role("separator", "Resize Col 0", Action::Focus, None).expect("focus c0"));
    settle(&mut rt);
    press(&mut rt, Key::Right, true);
    assert_close(rt.state.table.column_width("c0").unwrap(), 200.0, "c0 clamped max");
    assert_eq!(rt.state.table.column_width("c1"), None, "Single leaves neighbour alone");
    release(&mut rt, Key::Right);
    assert_eq!(rt.state.resize_ends.len(), 1);
    assert_eq!(rt.state.resize_ends[0].len(), 1);
    assert_eq!(rt.state.resize_ends[0][0].0, "c0");

    press(&mut rt, Key::Home, false);
    assert_close(rt.state.table.column_width("c0").unwrap(), 80.0, "c0 min");
    press(&mut rt, Key::Enter, false);
    assert_eq!(rt.state.fits, ["c0"]);
    // Enter clears the pending keyboard session so key-up does not emit a stale commit.
    release(&mut rt, Key::Home);
    assert_eq!(rt.state.resize_ends.len(), 1);

    // Unbounded c1 omits finite max (null in range, no set-value action) and ignores End.
    let tree = rt.accessibility_json();
    let c1_node = find_a11y(&tree, "splitter", "Resize Col 1").expect("c1 splitter");
    let range = c1_node["range"].as_array().expect("c1 range");
    assert_eq!(range[0].as_f64(), Some(140.0));
    assert_eq!(range[1].as_f64(), Some(80.0));
    assert!(range[2].is_null());
    assert_eq!(range[3].as_f64(), Some(16.0));
    let acts = actions_of(c1_node);
    assert!(acts.contains(&"focus"));
    assert!(acts.contains(&"increment"));
    assert!(acts.contains(&"decrement"));
    assert!(!acts.contains(&"set-value"));

    assert!(rt.accessibility_action_by_role("separator", "Resize Col 1", Action::Focus, None).expect("focus c1"));
    settle(&mut rt);
    press(&mut rt, Key::End, false);
    assert_eq!(rt.state.table.column_width("c1"), None);
    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("c1").unwrap(), 156.0, "c1 +16");
}

#[test]
fn keyboard_resize_mirrors_arrow_direction_under_rtl() {
    let mut rt = Runtime::new(
        PairApp { table: TableState::new(), keyboard_resize: true, rtl: true, resize_ends: Vec::new() },
        pair_view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(rt.accessibility_action_by_role("separator", "Resize Name", Action::Focus, None).expect("focus rtl"));
    settle(&mut rt);
    // Under RTL, Left moves the divider visually left, widening the leading Name column.
    press(&mut rt, Key::Left, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 176.0, "rtl Left widens");
    assert_close(rt.state.table.column_width("size").unwrap(), 104.0, "rtl Left shrinks");
    press(&mut rt, Key::Right, false);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
}
