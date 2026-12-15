use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Align, Cx, El, Env, Runtime, Side, col, el};

use super::*;
use crate::{Kit, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn find_el<S>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn make_items(count: usize) -> Vec<PopupItem> {
    (0..count)
        .map(|i| PopupItem::new(format!("{i}"), format!("Item {i}")).disabled(i == 2))
        .collect()
}

#[test]
fn default_popup_list_hover_and_wheel_scroll_cause_zero_view_commits() {
    struct S {
        active: Option<usize>,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("def", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(200.0)
            .max_height(168.0)
            .items(make_items(40))
            .active(s.active)
            .build(&k, &mut layer);
        root(
            el().w_full().h_full().child(el().key("anchor").absolute(20.0, 20.0).size(80.0, 24.0)),
            layer,
        )
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { active: Some(0), builds: builds.clone() },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.check_live_only(false);
    let settled = builds.get();

    // Sweep pointer across enabled and disabled rows and leave the popup.
    for i in [0, 1, 2, 3, 4, 5, 1, 0] {
        let (x, y) = rt.find(&format!("def-option-{i}")).unwrap_or_else(|| panic!("row {i}"));
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_move(360.0, 360.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(builds.get(), settled, "default PopupList pointer hover must not commit");

    // Stationary-pointer wheel scroll across many rows also causes zero view commits.
    let (x, y) = rt.find("def-option-1").expect("row 1");
    let before_y = find_el(&rt, "def-option-0").expect("row 0").rect[1];
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    rt.wheel(x, y, -200.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    let moved = find_el(&rt, "def-option-0").is_none_or(|e| e.rect[1] < before_y - 10.0);
    assert!(moved, "wheel scroll should advance the viewport");
    assert_eq!(builds.get(), settled, "default PopupList wheel scroll must not commit");
    rt.check_live_only(true);

    // Keyboard/app active updates still reveal offscreen rows and update item_selected.
    rt.update(|s, _| s.active = Some(35));
    settle(&mut rt);
    let active_row = find_el(&rt, "def-option-35").expect("row 35 revealed");
    assert!(active_row.item_selected);
    assert!(active_row.fill.a > 0.0);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    let (ax, ay) = rt.find("def-option-35").expect("row 35");
    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn stationary_pointer_wheel_scroll_suppresses_hover_callbacks_and_commits() {
    struct S {
        actives: Vec<usize>,
        hovers: Vec<Option<usize>>,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("scr", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(200.0)
            .max_height(168.0)
            .items(make_items(40))
            .active(Some(0))
            .on_active(|s: &mut S, i| s.actives.push(i))
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .build(&k, &mut layer);
        root(
            el().w_full().h_full().child(el().key("anchor").absolute(20.0, 20.0).size(80.0, 24.0)),
            layer,
        )
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { actives: Vec::new(), hovers: Vec::new(), builds: builds.clone() },
        view,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.check_live_only(false);

    // Move onto row 0 -> fires once.
    let (x0, y0) = rt.find("scr-option-0").expect("row 0");
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    assert_eq!(rt.state.actives, vec![0]);
    assert_eq!(rt.state.hovers, vec![Some(0)]);

    // Intra-row 1pt wiggle without crossing rows, immediately followed by stationary wheel scroll:
    // on_scroll_offset clears the pending move flag so scrolling must still suppress hover.
    rt.pointer_move(x0 + 1.0, y0);
    rt.frame(1.0 / 60.0);
    let before_builds = builds.get();
    let before_skips = rt.live_only_events();
    rt.wheel(x0 + 1.0, y0, -240.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.state.actives, vec![0], "scroll under stationary pointer must not fire on_active");
    assert_eq!(rt.state.hovers, vec![Some(0)], "scroll under stationary pointer must not fire on_hover_change");
    assert_eq!(builds.get(), before_builds, "suppressed scroll hover must not commit the view");
    assert!(rt.live_only_events() > before_skips, "suppressed scroll hover must call tx.live_only()");
    rt.check_live_only(true);

    // After scrolling stops, a real pointer move onto a visible row fires callbacks again.
    let next_row = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "option" && !e.exiting && e.visible[3] >= 10.0)
        .find_map(|e| {
            let key = e.key?;
            let idx: usize = key.strip_prefix("scr-option-")?.parse().ok()?;
            let cy = e.visible[1] + e.visible[3] * 0.5;
            (idx > 2 && (cy - y0).abs() > 16.0).then_some((idx, e.visible[0] + 10.0, cy))
        })
        .expect("visible scrolled row away from stationary cursor");
    rt.pointer_move(next_row.1, next_row.2);
    settle(&mut rt);
    assert_eq!(rt.state.actives, vec![0, next_row.0]);
    assert_eq!(rt.state.hovers, vec![Some(0), Some(next_row.0)]);

    // Leaving the viewport still reports None.
    rt.pointer_move(360.0, 360.0);
    settle(&mut rt);
    assert_eq!(rt.state.hovers.last().copied(), Some(None));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn on_active_tx_and_on_hover_change_tx_support_live_only_without_commits() {
    struct S {
        actives: Rc<RefCell<Vec<usize>>>,
        hovers: Rc<RefCell<Vec<Option<usize>>>>,
        builds: Rc<Cell<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.set(s.builds.get() + 1);
        let k = Kit::neutral(true);
        let list = PopupList::<S>::new("txl", "")
            .max_height(200.0)
            .items(make_items(6))
            .active(Some(0))
            .on_active_tx(|s: &mut S, i, tx| {
                s.actives.borrow_mut().push(i);
                tx.live_only();
            })
            .on_hover_change_tx(|s: &mut S, h, tx| {
                s.hovers.borrow_mut().push(h);
                tx.live_only();
            })
            .build_list(&k);
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(180.0).child(list))
    }

    let builds = Rc::new(Cell::new(0));
    let actives = Rc::new(RefCell::new(Vec::new()));
    let hovers = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S { actives: actives.clone(), hovers: hovers.clone(), builds: builds.clone() },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    rt.check_live_only(false);
    let settled = builds.get();

    let (x0, y0) = rt.find("txl-option-0").expect("row 0");
    let (x2, y2) = rt.find("txl-option-2").expect("disabled row 2");
    let (x3, y3) = rt.find("txl-option-3").expect("row 3");

    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x3, y3);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(x2, y2);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(280.0, 280.0);
    rt.frame(1.0 / 60.0);
    // Re-entering at the exact same coordinates after leaving still fires.
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);

    assert_eq!(*actives.borrow(), vec![0, 3, 0]);
    assert_eq!(*hovers.borrow(), vec![Some(0), Some(3), None, None, Some(0)]);
    assert_eq!(builds.get(), settled, "_tx callbacks calling tx.live_only() must not commit");

    // Re-enable debug live_only verification across > 0.25s and confirm zero stale-view warnings.
    rt.check_live_only(true);
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    rt.pointer_move(x3, y3);
    rt.frame(1.0 / 60.0);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn clicking_disabled_row_with_on_hover_change_preserves_outside_text_edit_focus() {
    use rune::{TextEdit, TextStyle, text_input};

    struct S {
        editor: TextEdit,
        hovers: Vec<Option<usize>>,
        chosen: Vec<String>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("hov-focus", "editor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(200.0)
            .max_height(168.0)
            .items(make_items(4))
            .active(Some(0))
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        let field = text_input(&s.editor, TextStyle::new(13.0, 400.0))
            .key("editor")
            .absolute(20.0, 20.0)
            .size(180.0, 28.0)
            .single_line()
            .on_edit(|s: &mut S| &mut s.editor);
        root(el().w_full().h_full().child(field), layer)
    }

    let mut editor = TextEdit::new("hello");
    editor.focused = true;
    let mut rt = Runtime::new(
        S { editor, hovers: Vec::new(), chosen: Vec::new() },
        view,
        (320.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(rt.state.editor.focused);

    // Hover enabled row 0, then disabled row 2, then click disabled row 2:
    // hover reports None on entry, no item is chosen, and the outside TextEdit stays focused.
    let (x0, y0) = rt.find("hov-focus-option-0").expect("row 0");
    let (x2, y2) = rt.find("hov-focus-option-2").expect("disabled row 2");
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    rt.pointer_move(x2, y2);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), None]);

    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    settle(&mut rt);
    assert!(rt.state.chosen.is_empty(), "disabled row must not choose");
    assert!(rt.state.editor.focused, "clicking disabled row with on_hover_change must not blur outside TextEdit");
}