use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, Transition, col, el, row, text};

use super::*;
use crate::root;

fn key(k: Key) -> KeyEvent {
    KeyEvent { key: k, mods: Mods::default() }
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn press_key<S: 'static>(rt: &mut Runtime<S>, k: Key) {
    rt.key(key(k));
    rt.frame(1.0 / 60.0);
}

fn find_a11y<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn find_el<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
}

#[test]
fn resolve_item_keys_handles_unique_duplicate_and_blank_ids_without_collisions() {
    let unique = vec![
        ListboxItem::new("apple", "Apple"),
        ListboxItem::new("banana", "Banana"),
        ListboxItem::new("cherry", "Cherry"),
    ];
    assert_eq!(
        resolve_item_keys("fruits", &unique),
        vec!["fruits-item-apple", "fruits-item-banana", "fruits-item-cherry"]
    );

    // Duplicates get stable occurrence suffixes that never steal a later real id like "dup#2".
    let dups = vec![
        ListboxItem::new("dup", "First"),
        ListboxItem::new("dup", "Second"),
        ListboxItem::new("dup#2", "Explicit"),
    ];
    assert_eq!(
        resolve_item_keys("list", &dups),
        vec!["list-item-dup", "list-item-dup#3", "list-item-dup#2"]
    );

    // Prepending an unrelated item keeps duplicate occurrence keys stable.
    let dups_prepended = vec![
        ListboxItem::new("top", "Top"),
        ListboxItem::new("dup", "First"),
        ListboxItem::new("dup", "Second"),
        ListboxItem::new("dup#2", "Explicit"),
    ];
    assert_eq!(
        resolve_item_keys("list", &dups_prepended),
        vec!["list-item-top", "list-item-dup", "list-item-dup#3", "list-item-dup#2"]
    );

    // Blank/whitespace ids fall back to unused numeric suffixes without stealing a real "0" id.
    let blanks = vec![
        ListboxItem::new("", "Empty"),
        ListboxItem::new("   ", "Spaces"),
        ListboxItem::new("0", "Zero"),
    ];
    assert_eq!(
        resolve_item_keys("list", &blanks),
        vec!["list-item-1", "list-item-2", "list-item-0"]
    );
}

#[test]
fn listbox_active_id_and_callbacks_survive_reorder_insert_and_filter() {
    struct Entry {
        id: &'static str,
        label: &'static str,
        disabled: bool,
    }

    struct App {
        entries: Vec<Entry>,
        active_id: Option<String>,
        active_indices: Vec<usize>,
        active_ids: Vec<String>,
        tx_seen_ids: Vec<String>,
        chosen: Option<(usize, String)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(8.0).child(
            Listbox::new("files")
                .label("Files")
                .active_id(s.active_id.as_deref())
                .items(
                    s.entries
                        .iter()
                        .map(|e| ListboxItem::new(e.id, e.label).disabled(e.disabled)),
                )
                .render_item(|st| {
                    row()
                        .size(160.0, 24.0)
                        .fill(if st.active {
                            Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 }
                        } else {
                            Color::TRANSPARENT
                        })
                        .child(text(st.label))
                })
                .on_active(|s: &mut App, idx| s.active_indices.push(idx))
                .on_active_id_tx(|s: &mut App, id, tx| {
                    s.active_id = Some(id.to_owned());
                    s.active_ids.push(id.to_owned());
                    if let Some(focused) = tx.focused() {
                        s.tx_seen_ids.push(focused.to_owned());
                    }
                })
                .on_choose(|s: &mut App, idx, id| s.chosen = Some((idx, id.to_owned())))
                .build(),
        )
    }

    let mut rt = Runtime::new(
        App {
            entries: vec![
                Entry { id: "alpha", label: "Alpha", disabled: false },
                Entry { id: "beta", label: "Beta", disabled: true },
                Entry { id: "gamma", label: "Gamma", disabled: false },
                Entry { id: "delta", label: "Delta", disabled: false },
            ],
            active_id: Some("gamma".into()),
            active_indices: Vec::new(),
            active_ids: Vec::new(),
            tx_seen_ids: Vec::new(),
            chosen: None,
        },
        view,
        (240.0, 220.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Initial active_id resolves to "gamma" with id-derived key and activeDescendant.
    let tree = rt.accessibility_json();
    let list = find_a11y(&tree, "files").unwrap();
    assert_eq!(list["activeDescendant"], Listbox::item_key("files", "gamma"));
    assert!(find_a11y(&tree, "files-item-0").is_none(), "positional index keys must not be used");

    // Focus "gamma", then prepend and reorder items: "gamma" moves from index 2 to index 3,
    // keeps focus, element key, and activeDescendant.
    rt.update(|_, tx| tx.focus("files-item-gamma", true));
    rt.frame(0.0);
    assert!(find_el(&rt, "files-item-gamma").focused);

    rt.update(|s, _| {
        s.entries = vec![
            Entry { id: "zero", label: "Zero", disabled: false },
            Entry { id: "delta", label: "Delta", disabled: false },
            Entry { id: "alpha", label: "Alpha", disabled: false },
            Entry { id: "gamma", label: "Gamma", disabled: false },
        ];
    });
    settle(&mut rt);

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "files").unwrap()["activeDescendant"], "files-item-gamma");
    assert!(find_el(&rt, "files-item-gamma").focused, "focus must stay attached to item id after reorder");

    // Pressing Up from "gamma" (now index 3) moves to "alpha" (index 2) and invokes both
    // index and id callbacks.
    press_key(&mut rt, Key::Up);
    assert_eq!(rt.state.active_id.as_deref(), Some("alpha"));
    assert_eq!(rt.state.active_indices, vec![2]);
    assert_eq!(rt.state.active_ids, vec!["alpha"]);
    assert_eq!(rt.state.tx_seen_ids, vec!["files-item-gamma"]);
    assert!(find_el(&rt, "files-item-alpha").focused);

    // Live filter removes "zero" and "delta", shifting "alpha" from index 2 to index 0.
    rt.update(|s, _| {
        s.entries = vec![
            Entry { id: "alpha", label: "Alpha", disabled: false },
            Entry { id: "gamma", label: "Gamma", disabled: false },
        ];
    });
    settle(&mut rt);
    assert!(find_el(&rt, "files-item-alpha").focused);
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-alpha");

    // Enter activates "alpha" at its new index 0.
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen, Some((0, "alpha".into())));

    // Filtering out the active item falls back cleanly to the first enabled item ("gamma").
    rt.update(|s, _| {
        s.entries = vec![
            Entry { id: "disabled", label: "Disabled", disabled: true },
            Entry { id: "gamma", label: "Gamma", disabled: false },
            Entry { id: "omega", label: "Omega", disabled: false },
        ];
    });
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-gamma");

    // Setting active_id to a disabled item also falls back to the first enabled item.
    rt.update(|s, _| s.active_id = Some("disabled".into()));
    settle(&mut rt);
    assert_eq!(find_a11y(&rt.accessibility_json(), "files").unwrap()["activeDescendant"], "files-item-gamma");
}

#[test]
fn listbox_uncontrolled_focus_and_scroll_follow_item_across_insert_and_reorder() {
    struct App {
        items: Vec<(&'static str, &'static str)>,
        chosen: Option<(usize, String)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().size(200.0, 80.0).scroll(ScrollSpec::default()).child(
            Listbox::new("pick")
                .items(s.items.iter().map(|&(id, label)| ListboxItem::new(id, label)))
                .render_item(|st| row().size(180.0, 28.0).child(text(st.label)))
                .on_choose(|s: &mut App, idx, id| s.chosen = Some((idx, id.to_owned())))
                .build(),
        )
    }

    let mut rt = Runtime::new(
        App {
            items: vec![
                ("a", "Apple"),
                ("b", "Banana"),
                ("c", "Cherry"),
                ("d", "Date"),
                ("e", "Elderberry"),
            ],
            chosen: None,
        },
        view,
        (220.0, 100.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Move focus uncontrolled to "b", then insert a new row above it and reorder rows below it.
    rt.update(|_, tx| tx.focus("pick-item-a", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Down);
    assert!(find_el(&rt, "pick-item-b").focused);

    rt.update(|s, _| {
        s.items = vec![
            ("x", "Xigua"),
            ("y", "Yuzu"),
            ("b", "Banana"),
            ("e", "Elderberry"),
            ("c", "Cherry"),
        ];
    });
    settle(&mut rt);

    // Uncontrolled focus remained on "pick-item-b" (now index 2), so Down lands on "e" (index 3),
    // not the old index 2.
    assert!(find_el(&rt, "pick-item-b").focused);
    press_key(&mut rt, Key::Down);
    assert!(find_el(&rt, "pick-item-e").focused);
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen, Some((3, "e".into())));
}

#[test]
fn listbox_hover_and_transition_identity_follow_item_on_filter() {
    struct App {
        items: Vec<(&'static str, &'static str)>,
        hovered: Option<String>,
        active_id: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(8.0).child(
            Listbox::new("picker")
                .active_id(s.active_id.as_deref())
                .items(s.items.iter().map(|&(id, label)| ListboxItem::new(id, label)))
                .render_item(|st| {
                    let id = st.id.to_owned();
                    row()
                        .size(160.0, 24.0)
                        .transition(Transition::opacity())
                        .fill(if st.active {
                            Color { r: 0.1, g: 0.5, b: 0.9, a: 1.0 }
                        } else {
                            Color::TRANSPARENT
                        })
                        .on_hover_change(move |s: &mut App, inside, _| {
                            if inside {
                                s.hovered = Some(id.clone());
                            } else if s.hovered.as_deref() == Some(id.as_str()) {
                                s.hovered = None;
                            }
                        })
                        .child(text(st.label))
                })
                .on_active_id(|s: &mut App, id| s.active_id = Some(id.to_owned()))
                .build(),
        )
    }

    let mut rt = Runtime::new(
        App {
            items: vec![("apple", "Apple"), ("banana", "Banana"), ("cherry", "Cherry")],
            hovered: None,
            active_id: Some("banana".into()),
        },
        view,
        (220.0, 140.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let banana_rect = find_el(&rt, "picker-item-banana").rect;
    rt.pointer_move(banana_rect[0] + 10.0, banana_rect[1] + 10.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.hovered.as_deref(), Some("banana"));

    // Filter out "apple" so "banana" shifts to index 0: its element key stays "picker-item-banana"
    // rather than colliding with the old index-0 element ("picker-item-apple").
    rt.update(|s, _| {
        s.items = vec![("banana", "Banana"), ("cherry", "Cherry")];
    });
    settle(&mut rt);

    let banana_after = find_el(&rt, "picker-item-banana");
    assert_eq!(banana_after.label.as_deref(), Some("Banana"));
    assert!(rt.elements().iter().all(|e| e.key.as_deref() != Some("picker-item-apple")));
    assert_eq!(find_a11y(&rt.accessibility_json(), "picker").unwrap()["activeDescendant"], "picker-item-banana");
}

#[test]
fn listbox_duplicate_and_blank_ids_remain_navigable() {
    struct App {
        active: Option<usize>,
        chosen: Vec<(usize, String)>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        col().padding(8.0).child(
            Listbox::new("edge")
                .active(s.active)
                .item(ListboxItem::new("", "Blank One"))
                .item(ListboxItem::new("0", "Real Zero"))
                .item(ListboxItem::new("dup", "Dup One"))
                .item(ListboxItem::new("dup", "Dup Two"))
                .render_item(|st| row().size(140.0, 24.0).child(text(st.label)))
                .on_active(|s: &mut App, i| s.active = Some(i))
                .on_choose(|s: &mut App, i, id| s.chosen.push((i, id.to_owned())))
                .build(),
        )
    }

    let mut rt = Runtime::new(App { active: Some(0), chosen: Vec::new() }, view, (220.0, 160.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Every row has a distinct key and real id "0" is preserved.
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "edge").unwrap()["activeDescendant"], "edge-item-1");
    assert!(find_a11y(&tree, "edge-item-1").is_some());
    assert!(find_a11y(&tree, "edge-item-0").is_some());
    assert!(find_a11y(&tree, "edge-item-dup").is_some());
    assert!(find_a11y(&tree, "edge-item-dup#2").is_some());

    rt.update(|_, tx| tx.focus("edge-item-1", true));
    rt.frame(0.0);

    // Arrow through all 4 rows without collision.
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active, Some(1));
    assert!(find_el(&rt, "edge-item-0").focused);

    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active, Some(2));
    assert!(find_el(&rt, "edge-item-dup").focused);

    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.active, Some(3));
    assert!(find_el(&rt, "edge-item-dup#2").focused);

    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen, vec![(3, "dup".into())]);
}

#[test]
fn menu_inline_and_anchored_use_item_ids_and_active_id_callbacks() {
    struct App {
        open: bool,
        inline_active: Option<String>,
        anchored_active: Option<String>,
        anchored_items: Vec<(&'static str, &'static str)>,
        chosen: Option<String>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let mut layer = Vec::new();
        let inline = Menu::new("inline")
            .label("Inline actions")
            .active_id(s.inline_active.as_deref())
            .item(MenuItem::new("cut", "Cut"))
            .item(MenuItem::new("copy", "Copy"))
            .item(MenuItem::new("paste", "Paste"))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_active_id(|s: &mut App, id| s.inline_active = Some(id.to_owned()))
            .build();

        let anchored = Menu::new("ctx")
            .label("Context actions")
            .trigger(el().key("ctx-btn").size(80.0, 24.0).child(text("More")))
            .open(s.open)
            .active_id(s.anchored_active.as_deref())
            .items(s.anchored_items.iter().map(|&(id, label)| MenuItem::new(id, label)))
            .render_item(|st| row().size(120.0, 24.0).child(text(st.label)))
            .on_active_id_tx(|s: &mut App, id, _| s.anchored_active = Some(id.to_owned()))
            .on_choose(|s: &mut App, _, id| {
                s.chosen = Some(id.to_owned());
                s.open = false;
            })
            .build_anchored(&mut layer);

        root(col().padding(12.0).gap(8.0).child(inline).child(anchored), layer)
    }

    let mut rt = Runtime::new(
        App {
            open: false,
            inline_active: Some("copy".into()),
            anchored_active: Some("share".into()),
            anchored_items: vec![("edit", "Edit"), ("share", "Share"), ("archive", "Archive")],
            chosen: None,
        },
        view,
        (300.0, 240.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Inline menu uses "{key}-menu-item-{id}".
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "inline-menu").unwrap()["activeDescendant"], "inline-menu-item-copy");
    rt.update(|_, tx| tx.focus("inline-menu-item-copy", true));
    rt.frame(0.0);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.inline_active.as_deref(), Some("paste"));
    assert!(find_el(&rt, "inline-menu-item-paste").focused);

    // Open anchored menu: uses "{key}-content-item-{id}" and preserves active_id across insertion.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "ctx-content").unwrap()["activeDescendant"], "ctx-content-item-share");

    rt.update(|_, tx| tx.focus("ctx-content-item-share", true));
    rt.frame(0.0);
    rt.update(|s, _| {
        s.anchored_items = vec![
            ("pin", "Pin"),
            ("edit", "Edit"),
            ("share", "Share"),
            ("archive", "Archive"),
        ];
    });
    settle(&mut rt);
    assert!(find_el(&rt, "ctx-content-item-share").focused);
    press_key(&mut rt, Key::Down);
    assert_eq!(rt.state.anchored_active.as_deref(), Some("archive"));
    press_key(&mut rt, Key::Enter);
    assert_eq!(rt.state.chosen.as_deref(), Some("archive"));
}
