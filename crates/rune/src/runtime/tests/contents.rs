//! `El::contents()` / `El::set_contents`: CSS `display: contents` layout-box removal with
//! preserved tree/accessibility hierarchy, union bounds, and skipped box paint/hit-testing.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use std::collections::HashMap as StdHashMap;

use crate::el::row;
use crate::{Color, Direction, Key, KeyEvent, Mods, TextEdit, text_input};
use rune_a11y::{Node as AkNode, NodeId as AkId, Role};

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn ak_map<S>(rt: &Runtime<S>) -> StdHashMap<AkId, AkNode> {
    rt.accessibility_tree().nodes.into_iter().collect()
}

fn ak_by_key<'a>(map: &'a StdHashMap<AkId, AkNode>, key: &str) -> (AkId, &'a AkNode) {
    map.iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(&id, n)| (id, n))
        .unwrap_or_else(|| panic!("missing AccessKit node for key {key:?}"))
}

fn ak_parent(map: &StdHashMap<AkId, AkNode>, child: AkId) -> Option<AkId> {
    map.iter().find(|(_, n)| n.children().contains(&child)).map(|(&id, _)| id)
}

fn ak_world_bounds(map: &StdHashMap<AkId, AkNode>, id: AkId) -> (f64, f64, f64, f64) {
    let b = map[&id].bounds().expect("node bounds");
    let (mut tx, mut ty) = (0.0, 0.0);
    let mut cur = Some(id);
    while let Some(c) = cur {
        if let Some(t) = map[&c].transform() {
            let k = t.as_coeffs();
            tx += k[4];
            ty += k[5];
        }
        cur = ak_parent(map, c);
    }
    (b.x0 + tx, b.y0 + ty, b.x1 + tx, b.y1 + ty)
}

#[test]
fn contents_tag_field_wraps_field_onto_last_chip_line_and_keeps_a11y_list_sibling() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    }
    let mut plain = el();
    plain.set_contents(false);
    assert!(plain.cold.is_empty(), "set_contents(false) must not allocate ElCold");

    struct State {
        chips: usize,
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let chip_els = (0..s.chips).map(|i| {
            el().key(format!("c{i}"))
                .role("listitem")
                .label(format!("Tag {i}"))
                .size(80.0, 24.0)
        });
        col().child(
            row()
                .key("field-box")
                .w(220.0)
                .px(10.0)
                .py(6.0)
                .flex_wrap()
                .gap(8.0)
                .child(
                    el().key("chips")
                        .role("list")
                        .label("Tags")
                        .contents()
                        // Own box sizing/padding/paint must be ignored.
                        .size(500.0, 500.0)
                        .px(40.0)
                        .py(40.0)
                        .fill(Color::WHITE)
                        .border(4.0, Color::BLACK)
                        .children(chip_els),
                )
                .child(
                    text_input(&s.edit, crate::tok::type_::BODY)
                        .key("input")
                        .label("Add tag")
                        .single_line()
                        .grow(1.0)
                        .min_w(40.0)
                        .h(24.0)
                        .on_edit(|s: &mut State| &mut s.edit),
                ),
        )
    }

    let mut rt = Runtime::new(
        State { chips: 3, edit: TextEdit::new("") },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Content width is 220 - 20 = 200 starting at (10, 6).
    // Line 1: c0 [10..90], gap 8, c1 [98..178] (c2=80 wraps).
    // Line 2 (y = 6 + 24 + 8 = 38): c2 [10..90], gap 8, input [98..210] (w = 112).
    assert_eq!(rt.presented("c0").unwrap().0, [10.0, 6.0, 80.0, 24.0]);
    assert_eq!(rt.presented("c1").unwrap().0, [98.0, 6.0, 80.0, 24.0]);
    assert_eq!(rt.presented("c2").unwrap().0, [10.0, 38.0, 80.0, 24.0]);
    assert_eq!(rt.presented("input").unwrap().0, [98.0, 38.0, 112.0, 24.0]);
    // Union bounds of c0, c1, c2: x [10..178] (w=168), y [6..62] (h=56).
    assert_eq!(rt.presented("chips").unwrap().0, [10.0, 6.0, 168.0, 56.0]);

    // AccessKit: `list` holds the 3 `listitem`s with union bounds; `textbox` is its sibling.
    let map = ak_map(&rt);
    let (list_id, list_node) = ak_by_key(&map, "chips");
    let (c0_id, c0_node) = ak_by_key(&map, "c0");
    let (c1_id, c1_node) = ak_by_key(&map, "c1");
    let (c2_id, c2_node) = ak_by_key(&map, "c2");
    let (input_id, input_node) = ak_by_key(&map, "input");
    assert_eq!(list_node.role(), Role::List);
    assert_eq!(list_node.label(), Some("Tags"));
    assert_eq!(c0_node.role(), Role::ListItem);
    assert_eq!(c1_node.role(), Role::ListItem);
    assert_eq!(c2_node.role(), Role::ListItem);
    assert_eq!(input_node.role(), Role::TextInput);
    assert_eq!(list_node.children(), &[c0_id, c1_id, c2_id]);
    assert_eq!(ak_parent(&map, list_id), ak_parent(&map, input_id));
    assert_eq!(ak_world_bounds(&map, list_id), (10.0, 6.0, 178.0, 62.0));

    // Shrink to 1 chip: input moves onto line 1 beside c0.
    rt.update(|s, tx| {
        tx.instant();
        s.chips = 1;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("c0").unwrap().0, [10.0, 6.0, 80.0, 24.0]);
    assert_eq!(rt.presented("input").unwrap().0, [98.0, 6.0, 112.0, 24.0]);
    assert_eq!(rt.presented("chips").unwrap().0, [10.0, 6.0, 80.0, 24.0]);

    // Empty contents list: takes no box/gap, input fills the full 200 pt line.
    rt.update(|s, tx| {
        tx.instant();
        s.chips = 0;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("chips").unwrap().0, [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(rt.presented("input").unwrap().0, [10.0, 6.0, 200.0, 24.0]);

    // Re-add 3 chips: layout and union bounds restore cleanly.
    rt.update(|s, tx| {
        tx.instant();
        s.chips = 3;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("input").unwrap().0, [98.0, 38.0, 112.0, 24.0]);
    assert_eq!(rt.presented("chips").unwrap().0, [10.0, 6.0, 168.0, 56.0]);
}

#[test]
fn contents_skips_own_paint_and_hit_box_while_keeping_children_interactive_and_focusable() {
    #[derive(Default)]
    struct State {
        lead: u32,
        wrapper: u32,
        c0: u32,
        c1: u32,
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        // `lead` sits at [0, 0, 80, 24], `c0` at [88, 0, 80, 24], `c1` wraps to [0, 32, 80, 24].
        // `wrap`'s union rect is [0, 0, 168, 56], overlapping `lead` which precedes it in paint
        // order; because `wrap` has no box, it must neither paint nor intercept clicks on `lead`.
        col().child(
            row()
                .w(200.0)
                .flex_wrap()
                .gap(8.0)
                .child(
                    el().key("lead")
                        .role("button")
                        .label("Lead")
                        .size(80.0, 24.0)
                        .focusable(true)
                        .on_press(|s: &mut State| s.lead += 1),
                )
                .child(
                    el().key("wrap")
                        .role("list")
                        .contents()
                        .fill(Color::WHITE)
                        .border(2.0, Color::BLACK)
                        .on_press(|s: &mut State| s.wrapper += 1)
                        .child(
                            el().key("c0")
                                .role("button")
                                .label("C0")
                                .size(80.0, 24.0)
                                .focusable(true)
                                .on_press(|s: &mut State| s.c0 += 1),
                        )
                        .child(
                            el().key("c1")
                                .role("button")
                                .label("C1")
                                .size(80.0, 24.0)
                                .focusable(true)
                                .on_press(|s: &mut State| s.c1 += 1),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (240.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    assert_eq!(rt.presented("wrap").unwrap().0, [0.0, 0.0, 168.0, 56.0]);
    assert!(rt.instances.is_empty(), "contents wrapper must not paint its own fill or border");

    assert_eq!(rt.try_click("lead"), Ok(()));
    assert_eq!(rt.try_click("c0"), Ok(()));
    assert_eq!(rt.try_click("c1"), Ok(()));
    assert_eq!((rt.state.lead, rt.state.wrapper, rt.state.c0, rt.state.c1), (1, 0, 1, 1));

    // Tab order traverses lead -> c0 -> c1.
    rt.update(|_, tx| tx.focus("lead", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("c0"));
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("c1"));

    // Static HTML export emits `display: contents` rather than `display: none`.
    let exported = rt.export_nodes();
    let wrap_node = exported.iter().find(|n| n.path.ends_with("wrap")).expect("exported wrap");
    assert!(
        wrap_node.decls.contains(&("display", "contents".into())),
        "expected display: contents in {:?}",
        wrap_node.decls
    );
}

#[test]
fn contents_supports_grid_nested_wrappers_rtl_hidden_and_toggle() {
    struct State {
        hide_nested: bool,
        use_contents: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut toggle = row()
            .key("toggle")
            .px(12.0)
            .py(10.0)
            .child(el().key("t0").size(30.0, 20.0))
            .child(el().key("t1").size(30.0, 20.0));
        toggle.set_contents(s.use_contents);

        col()
            .w(200.0)
            .child(
                el().key("grid")
                    .equal_columns(2)
                    .w(200.0)
                    .child(
                        el().key("gwrap")
                            .contents()
                            .child(el().key("g0").h(20.0))
                            .child(el().key("g1").h(20.0)),
                    )
                    .child(el().key("g2").h(20.0)),
            )
            .child(
                row()
                    .key("nested-row")
                    .w(200.0)
                    .gap(10.0)
                    .child(el().key("na").size(20.0, 20.0))
                    .child(
                        el().key("outer")
                            .contents()
                            .hidden(s.hide_nested)
                            .child(
                                el().key("inner")
                                    .contents()
                                    .child(el().key("nb").size(30.0, 20.0))
                                    .child(el().key("nc").size(40.0, 20.0)),
                            )
                            .child(el().key("nd").size(25.0, 20.0)),
                    )
                    .child(el().key("ne").size(15.0, 20.0)),
            )
            .child(
                row()
                    .key("rtl-row")
                    .w(200.0)
                    .dir(Direction::Rtl)
                    .child(
                        el().key("rwrap")
                            .contents()
                            .child(el().key("r0").size(60.0, 20.0))
                            .child(el().key("r1").size(40.0, 20.0)),
                    )
                    .child(el().key("r2").size(20.0, 20.0)),
            )
            .child(row().key("toggle-row").w(200.0).gap(10.0).child(toggle))
    }

    let mut rt = Runtime::new(
        State { hide_nested: false, use_contents: false },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Grid: g0 and g1 fill row 0, g2 lands in row 1 col 0.
    assert_eq!(rt.presented("g0").unwrap().0, [0.0, 0.0, 100.0, 20.0]);
    assert_eq!(rt.presented("g1").unwrap().0, [100.0, 0.0, 100.0, 20.0]);
    assert_eq!(rt.presented("g2").unwrap().0, [0.0, 20.0, 100.0, 20.0]);
    assert_eq!(rt.presented("gwrap").unwrap().0, [0.0, 0.0, 200.0, 20.0]);

    // Nested contents inside a row (y = 40): na [0..20], nb [30..60], nc [70..110], nd [120..145], ne [155..170].
    assert_eq!(rt.presented("nb").unwrap().0, [30.0, 40.0, 30.0, 20.0]);
    assert_eq!(rt.presented("nc").unwrap().0, [70.0, 40.0, 40.0, 20.0]);
    assert_eq!(rt.presented("nd").unwrap().0, [120.0, 40.0, 25.0, 20.0]);
    assert_eq!(rt.presented("ne").unwrap().0, [155.0, 40.0, 15.0, 20.0]);
    assert_eq!(rt.presented("inner").unwrap().0, [30.0, 40.0, 80.0, 20.0]);
    assert_eq!(rt.presented("outer").unwrap().0, [30.0, 40.0, 115.0, 20.0]);

    // RTL (y = 60): r0 [140..200], r1 [100..140], r2 [80..100], rwrap [100..200].
    assert_eq!(rt.presented("r0").unwrap().0, [140.0, 60.0, 60.0, 20.0]);
    assert_eq!(rt.presented("r1").unwrap().0, [100.0, 60.0, 40.0, 20.0]);
    assert_eq!(rt.presented("r2").unwrap().0, [80.0, 60.0, 20.0, 20.0]);
    assert_eq!(rt.presented("rwrap").unwrap().0, [100.0, 60.0, 100.0, 20.0]);

    // Toggle starts as a normal padded box (y = 80): t0 at x=12, t1 at x=42 (no parent gap).
    assert_eq!(rt.presented("t0").unwrap().0, [12.0, 90.0, 30.0, 20.0]);
    assert_eq!(rt.presented("t1").unwrap().0, [42.0, 90.0, 30.0, 20.0]);

    // Hide nested contents & turn on `set_contents(true)` on `toggle`.
    rt.update(|s, tx| {
        tx.instant();
        s.hide_nested = true;
        s.use_contents = true;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("ne").unwrap().0, [30.0, 40.0, 15.0, 20.0]);
    assert_eq!(rt.presented("t0").unwrap().0, [0.0, 80.0, 30.0, 20.0]);
    assert_eq!(rt.presented("t1").unwrap().0, [40.0, 80.0, 30.0, 20.0]);
    let toggle_node = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("toggle"))
        .unwrap();
    assert_eq!(rt.tree.geom(&rt.commit.layout).inset(toggle_node), [0.0; 4]);

    // Unhide nested contents: children reflow back into the parent row.
    rt.update(|s, tx| {
        tx.instant();
        s.hide_nested = false;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("ne").unwrap().0, [155.0, 40.0, 15.0, 20.0]);
    assert_eq!(rt.presented("outer").unwrap().0, [30.0, 40.0, 115.0, 20.0]);
}
