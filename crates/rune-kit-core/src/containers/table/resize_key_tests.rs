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

#[test]
fn keyboard_resize_escape_bubbles_after_returning_to_original_widths() {
    struct EscApp {
        table: TableState,
        parent_escapes: usize,
        resize_ends: Vec<Vec<(String, f32)>>,
    }

    fn view(s: &EscApp, _: &mut Cx<EscApp>) -> El {
        let k = Kit::neutral(true);
        col()
            .size(480.0, 240.0)
            .on_key(|s: &mut EscApp, ev: &KeyEvent, _| {
                if ev.key == Key::Escape {
                    s.parent_escapes += 1;
                    true
                } else {
                    false
                }
            })
            .child(
                Table::new(
                    |s: &EscApp| &s.table,
                    |s: &mut EscApp| &mut s.table,
                    |_| 2,
                    |_, i| Cow::Owned(format!("r{i}")),
                )
                .keyboard_resize(true)
                .column(TableColumn::new("name", "Name").width(160.0))
                .column(TableColumn::new("size", "Size").width(120.0))
                .cell(|_, i, c| Cell::text(format!("{c}-{i}")))
                .on_column_resize_end(|s: &mut EscApp, cols, _| {
                    s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
                })
                .build(s, &k)
                .h(240.0),
            )
    }

    let mut rt = Runtime::new(
        EscApp { table: TableState::new(), parent_escapes: 0, resize_ends: Vec::new() },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(rt.accessibility_action_by_role("separator", "Resize Name", Action::Focus, None).expect("focus"));
    settle(&mut rt);

    // Escape before any resize bubbles to the parent.
    press(&mut rt, Key::Escape, false);
    assert_eq!(rt.state.parent_escapes, 1);

    // Right then Escape restores and consumes Escape without firing on_column_resize_end.
    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 176.0, "+16");
    press(&mut rt, Key::Escape, false);
    assert_eq!(rt.state.parent_escapes, 1);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
    assert!(rt.state.resize_ends.is_empty());

    // Right then Left back to original widths: Escape bubbles with no spurious restore or commit.
    press(&mut rt, Key::Right, false);
    press(&mut rt, Key::Left, false);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
    press(&mut rt, Key::Escape, false);
    assert_eq!(rt.state.parent_escapes, 2);
    release(&mut rt, Key::Left);
    assert!(rt.state.resize_ends.is_empty());

    // Committed Right then committed Left back to original widths: Escape still bubbles.
    press(&mut rt, Key::Right, false);
    release(&mut rt, Key::Right);
    assert_eq!(rt.state.resize_ends.len(), 1);
    press(&mut rt, Key::Left, false);
    release(&mut rt, Key::Left);
    assert_eq!(rt.state.resize_ends.len(), 2);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
    press(&mut rt, Key::Escape, false);
    assert_eq!(rt.state.parent_escapes, 3);
    assert_eq!(rt.state.resize_ends.len(), 2);
}

#[test]
fn keyboard_resize_pair_flex_uses_current_widths_after_viewport_reflow() {
    struct ReflowApp {
        table: TableState,
        width: f32,
    }

    fn view(s: &ReflowApp, _: &mut Cx<ReflowApp>) -> El {
        let k = Kit::neutral(true);
        // Wrap the sized box because root sizing pins the root element to the 600pt viewport.
        col().child(col().size(s.width, 240.0).child(
            Table::new(
                |s: &ReflowApp| &s.table,
                |s: &mut ReflowApp| &mut s.table,
                |_| 2,
                |_, i| Cow::Owned(format!("r{i}")),
            )
            .keyboard_resize(true)
            .column(TableColumn::new("name", "Name").flex(1.0))
            .column(TableColumn::new("size", "Size").flex(1.0))
            .cell(|_, i, c| Cell::text(format!("{c}-{i}")))
            .build(s, &k)
            .h(240.0),
        ))
    }

    let mut rt =
        Runtime::new(ReflowApp { table: TableState::new(), width: 400.0 }, view, (600.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    let col_w = |rt: &Runtime<ReflowApp>, id: &str| {
        find_el(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id)).expect(id).rect[2]
    };
    assert_close(col_w(&rt, "name"), 200.0, "initial name");
    assert_close(col_w(&rt, "size"), 200.0, "initial size");

    assert!(rt.accessibility_action_by_role("separator", "Resize Name", Action::Focus, None).expect("focus"));
    settle(&mut rt);

    // Reflow both flex columns from 200/200 to 250/250 while the divider stays focused.
    rt.update(|s, tx| { s.width = 500.0; tx.instant(); });
    settle(&mut rt);
    assert_close(col_w(&rt, "name"), 250.0, "reflowed name");
    assert_close(col_w(&rt, "size"), 250.0, "reflowed size");
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);

    // ArrowRight (+16) steps from current 250/250 -> 266/234, not stale 266/134.
    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("name").unwrap(), 266.0, "name 266");
    assert_close(rt.state.table.column_width("size").unwrap(), 234.0, "size 234");

    // ArrowLeft (-16) returns to the reflowed unoverridden flex policy.
    press(&mut rt, Key::Left, false);
    assert_eq!(rt.state.table.column_width("name"), None);
    assert_eq!(rt.state.table.column_width("size"), None);
}

#[test]
fn keyboard_resize_virtual_columns_pins_focused_divider_on_horizontal_scroll() {
    struct VirtApp {
        table: TableState,
    }

    fn view(s: &VirtApp, _: &mut Cx<VirtApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &VirtApp| &s.table,
            |s: &mut VirtApp| &mut s.table,
            |_| 3,
            |_, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .virtual_columns(true)
        .virtual_overscan(0.25, 0.1)
        .keyboard_resize(true);
        for c in 0..30 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(120.0));
        }
        col().size(480.0, 240.0).child(t.cell(|_, i, c| Cell::text(format!("{c}-{i}"))).build(s, &k).h(240.0))
    }

    let mut rt =
        Runtime::new(VirtApp { table: TableState::new().key("virt") }, view, (480.0, 240.0), Env::new(true, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }

    assert!(
        rt.accessibility_action_by_role("separator", "Resize Col 0", Action::Focus, None).expect("focus c0 divider")
    );
    settle(&mut rt);
    assert!(
        find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Col 0") && e.focused).is_some()
    );

    // Scroll far past c0..c1; unpinned c5 unmounts while c0's divider and Pair neighbour c1 stay mounted.
    rt.update(|_, tx| tx.scroll_to_x("virt/viewport", 2000.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        find_el(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("c5")).is_none(),
        "unpinned off-screen column c5 should unmount"
    );
    assert!(
        find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Col 0") && e.focused).is_some(),
        "focused resize divider must stay mounted and focused across horizontal scroll"
    );
    assert!(
        find_el(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("c1")).is_some(),
        "paired right neighbour c1 must stay mounted while c0 divider is focused"
    );

    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("c0").unwrap(), 136.0, "c0 +16");
    assert_close(rt.state.table.column_width("c1").unwrap(), 104.0, "c1 -16");
    assert!(rt.live_only_warnings().is_empty(), "live_only warnings: {:?}", rt.live_only_warnings());
}

#[test]
fn keyboard_resize_virtual_columns_stays_pinned_after_fit_reset_until_blur() {
    struct VirtApp {
        table: TableState,
    }

    fn view(s: &VirtApp, _: &mut Cx<VirtApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &VirtApp| &s.table,
            |s: &mut VirtApp| &mut s.table,
            |_| 3,
            |_, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .virtual_columns(true)
        .virtual_overscan(0.25, 0.1)
        .keyboard_resize(true);
        for c in 0..30 {
            t = t.column(TableColumn::new(format!("c{c}"), format!("Col {c}")).width(120.0));
        }
        col().size(480.0, 240.0).child(t.cell(|_, i, c| Cell::text(format!("{c}-{i}"))).build(s, &k).h(240.0))
    }

    let mut rt =
        Runtime::new(VirtApp { table: TableState::new().key("virt") }, view, (480.0, 240.0), Env::new(true, 1.0));
    for _ in 0..6 {
        rt.frame(1.0 / 60.0);
    }

    assert!(
        rt.accessibility_action_by_role("separator", "Resize Col 0", Action::Focus, None).expect("focus c0 divider")
    );
    settle(&mut rt);

    // Resize then press Enter to reset (clearing the transient key_resize session while focused).
    press(&mut rt, Key::Right, false);
    assert_close(rt.state.table.column_width("c0").unwrap(), 136.0, "c0 +16");
    press(&mut rt, Key::Enter, false);
    assert_eq!(rt.state.table.column_width("c0"), None);
    assert_eq!(rt.state.table.column_width("c1"), None);

    // Horizontal scrolling still keeps the focused divider and Pair neighbour pinned.
    rt.update(|_, tx| tx.scroll_to_x("virt/viewport", 2000.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        find_el(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("c5")).is_none(),
        "unpinned c5 should unmount"
    );
    assert!(
        find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Col 0") && e.focused).is_some(),
        "focused divider must remain pinned after Enter reset"
    );
    assert!(
        find_el(&rt, |e| e.role == "columnheader" && e.key.as_deref() == Some("c1")).is_some(),
        "paired neighbour c1 must remain pinned after Enter reset"
    );

    // Assistive Increment also clears key_resize without dropping the focus pin.
    assert!(
        rt.accessibility_action_by_role("separator", "Resize Col 0", Action::Increment, None).expect("increment c0")
    );
    rt.update(|_, tx| tx.scroll_to_x("virt/viewport", 2400.0));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Col 0") && e.focused).is_some(),
        "focused divider must remain pinned after assistive adjustment"
    );

    // Blurring the divider releases the pin so the off-screen column unmounts cleanly.
    assert!(rt.accessibility_action("virt", Action::Focus, None));
    for _ in 0..10 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        find_el(&rt, |e| e.role == "separator" && e.label.as_deref() == Some("Resize Col 0")).is_none(),
        "off-screen divider should unmount once blurred"
    );
    assert!(rt.live_only_warnings().is_empty(), "live_only warnings: {:?}", rt.live_only_warnings());
}

#[test]
fn keyboard_resize_reconciles_pin_on_reorder_and_mode_switch_and_commits_mismatched_blur() {
    struct ModeApp {
        table: TableState,
        mode: ColumnResizeMode,
        swap_c1_c2: bool,
        resize_ends: Vec<Vec<(String, f32)>>,
    }

    fn view(s: &ModeApp, _: &mut Cx<ModeApp>) -> El {
        let k = Kit::neutral(true);
        let mut t = Table::new(
            |s: &ModeApp| &s.table,
            |s: &mut ModeApp| &mut s.table,
            |_| 3,
            |_, i| Cow::Owned(format!("r{i}")),
        )
        .scroll_wide(true)
        .virtual_columns(true)
        .virtual_overscan(0.25, 0.1)
        .resize_mode(s.mode)
        .keyboard_resize(true);
        for c in 0..30 {
            let idx = if s.swap_c1_c2 && c == 1 {
                2
            } else if s.swap_c1_c2 && c == 2 {
                1
            } else {
                c
            };
            t = t.column(TableColumn::new(format!("c{idx}"), format!("Col {idx}")).width(120.0));
        }
        col().size(480.0, 240.0).child(
            t.cell(|_, i, c| Cell::text(format!("{c}-{i}")))
                .on_column_resize_end(|s: &mut ModeApp, cols, _| {
                    s.resize_ends.push(cols.iter().map(|&(id, w)| (id.to_owned(), w)).collect());
                })
                .build(s, &k)
                .h(240.0),
        )
    }

    let mut rt = Runtime::new(
        ModeApp {
            table: TableState::new().key("virt"),
            mode: ColumnResizeMode::Pair,
            swap_c1_c2: false,
            resize_ends: Vec::new(),
        },
        view,
        (480.0, 240.0),
        Env::new(true, 1.0),
    );
    let step = |rt: &mut Runtime<ModeApp>| {
        for _ in 0..8 {
            rt.frame(1.0 / 60.0);
        }
    };
    let has_hdr = |rt: &Runtime<ModeApp>, id: &str| {
        find_el(rt, |e| e.role == "columnheader" && e.key.as_deref() == Some(id)).is_some()
    };
    step(&mut rt);

    // Focus c0 in Pair mode, dirty (c0, c1) without key-up, and scroll far right.
    assert!(rt.accessibility_action_by_role("separator", "Resize Col 0", Action::Focus, None).expect("focus c0"));
    settle(&mut rt);
    press(&mut rt, Key::Right, false);
    assert!(rt.state.resize_ends.is_empty());
    rt.update(|_, tx| tx.scroll_to_x("virt/viewport", 2000.0));
    step(&mut rt);
    assert!(has_hdr(&rt, "c0") && has_hdr(&rt, "c1") && !has_hdr(&rt, "c2"));

    // Reordering c1/c2 updates the pinned neighbor from c1 to c2 dynamically.
    rt.update(|s, _| s.swap_c1_c2 = true);
    step(&mut rt);
    assert!(has_hdr(&rt, "c0") && has_hdr(&rt, "c2") && !has_hdr(&rt, "c1"));

    // Switching Pair -> Single keeps only c0 pinned and drops c2.
    rt.update(|s, _| s.mode = ColumnResizeMode::Single);
    step(&mut rt);
    assert!(has_hdr(&rt, "c0") && !has_hdr(&rt, "c1") && !has_hdr(&rt, "c2"));

    // Blurring c0 still commits the mismatched (c0, c1) session and clears it cleanly.
    assert!(rt.accessibility_action("virt", Action::Focus, None));
    step(&mut rt);
    assert_eq!(rt.state.resize_ends.len(), 1);
    assert_eq!(rt.state.resize_ends[0][0].0, "c0");
    assert_close(rt.state.resize_ends[0][0].1, 136.0, "committed c0");
    assert_eq!(rt.state.resize_ends[0][1].0, "c1");
    assert_close(rt.state.resize_ends[0][1].1, 104.0, "committed c1");
    assert!(!has_hdr(&rt, "c0"));
    assert_eq!(rt.state.table.focused_divider, None);
    assert_eq!(rt.state.table.key_resize, None);
}
