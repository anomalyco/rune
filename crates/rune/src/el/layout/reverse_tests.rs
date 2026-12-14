use crate::{
    Cx, Direction, El, ElementInfo, Env, FlexDirection, Key, KeyEvent, Mods, Runtime, col_reverse,
    el, row_reverse,
};

fn by_key<'a>(els: &'a [ElementInfo], key: &str) -> &'a ElementInfo {
    els.iter().find(|e| e.key.as_deref() == Some(key)).unwrap_or_else(|| {
        panic!(
            "element {key:?} not found in {:?}",
            els.iter().map(|e| (&e.path, &e.key)).collect::<Vec<_>>()
        )
    })
}

fn assert_near(actual: f32, expected: f32, what: &str) {
    assert!((actual - expected).abs() < 0.01, "{what}: expected {expected}, got {actual}");
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn send_tab<S: 'static>(rt: &mut Runtime<S>, shift: bool) {
    rt.key(KeyEvent { key: Key::Tab, mods: Mods { shift, ..Mods::default() } });
    rt.frame(0.0);
}

#[test]
fn row_reverse_places_children_right_to_left_in_ltr_and_mirrors_in_rtl() {
    for dir in [Direction::Ltr, Direction::Rtl] {
        let mut rt = Runtime::new(
            dir,
            |&d: &Direction, _: &mut Cx<Direction>| -> El {
                row_reverse()
                    .key("rev-row")
                    .dir(d)
                    .size(300.0, 40.0)
                    .child(el().key("a").size(50.0, 40.0))
                    .child(el().key("b").size(60.0, 40.0))
                    .child(el().key("c").size(70.0, 40.0))
            },
            (300.0, 40.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();

        let (ax, bx, cx) = if dir == Direction::Ltr {
            (250.0, 190.0, 120.0)
        } else {
            (0.0, 50.0, 110.0)
        };
        assert_near(by_key(&els, "a").rect[0], ax, "row_reverse child a.x");
        assert_near(by_key(&els, "b").rect[0], bx, "row_reverse child b.x");
        assert_near(by_key(&els, "c").rect[0], cx, "row_reverse child c.x");
        assert_eq!(
            by_key(&els, "rev-row").layout.expect("row_reverse exposes flex info").direction,
            FlexDirection::RowReverse,
        );
    }
}

#[test]
fn col_reverse_places_children_bottom_to_top() {
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| -> El {
            col_reverse()
                .key("rev-col")
                .size(100.0, 200.0)
                .child(el().key("a").size(100.0, 30.0))
                .child(el().key("b").size(100.0, 40.0))
        },
        (100.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let els = rt.elements();

    assert_near(by_key(&els, "a").rect[1], 170.0, "col_reverse child a.y");
    assert_near(by_key(&els, "b").rect[1], 130.0, "col_reverse child b.y");
    assert_eq!(
        by_key(&els, "rev-col").layout.expect("col_reverse exposes flex info").direction,
        FlexDirection::ColumnReverse,
    );
}

#[test]
fn row_reverse_and_col_reverse_preserve_logical_tree_and_tab_focus_order() {
    for is_row in [true, false] {
        let mut rt = Runtime::new(
            is_row,
            |&horizontal: &bool, _: &mut Cx<bool>| -> El {
                let container = if horizontal {
                    crate::el::row_reverse().key("container").size(300.0, 60.0)
                } else {
                    crate::el::col_reverse().key("container").size(100.0, 240.0)
                };
                container
                    .child(el().key("first").size(50.0, 40.0).focusable(true).role("button"))
                    .child(el().key("second").size(50.0, 40.0).focusable(true).role("button"))
                    .child(el().key("third").size(50.0, 40.0).focusable(true).role("button"))
            },
            (300.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.set_full_keyboard_access(true);
        rt.frame(0.0);

        let els = rt.elements();
        let child_keys: Vec<&str> = els
            .iter()
            .filter_map(|e| e.key.as_deref())
            .filter(|k| matches!(*k, "first" | "second" | "third"))
            .collect();
        assert_eq!(child_keys, ["first", "second", "third"], "logical tree order stays authored");

        let axis = if is_row { 0 } else { 1 };
        let first_pos = by_key(&els, "first").rect[axis];
        let second_pos = by_key(&els, "second").rect[axis];
        let third_pos = by_key(&els, "third").rect[axis];
        assert!(
            first_pos > second_pos && second_pos > third_pos,
            "visual coordinates are reversed along axis {axis}: {first_pos}, {second_pos}, {third_pos}",
        );

        send_tab(&mut rt, false);
        assert_eq!(focused_key(&rt).as_deref(), Some("first"));
        send_tab(&mut rt, false);
        assert_eq!(focused_key(&rt).as_deref(), Some("second"));
        send_tab(&mut rt, false);
        assert_eq!(focused_key(&rt).as_deref(), Some("third"));
        send_tab(&mut rt, true);
        assert_eq!(focused_key(&rt).as_deref(), Some("second"));
        send_tab(&mut rt, true);
        assert_eq!(focused_key(&rt).as_deref(), Some("first"));
    }
}
