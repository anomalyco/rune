use std::cell::Cell;

use rune::{Cx, Env, Key, KeyEvent, Mods, PointerButton, PointerEvent, Runtime};

use super::*;
use crate::root;

/// 500 rows that count the items asked for, as the list builds them.
struct Counting {
    items: Vec<PopupItem>,
    built: Rc<Cell<usize>>,
}

impl PopupRows for Counting {
    fn len(&self) -> usize { self.items.len() }
    fn id(&self, i: usize) -> Cow<'_, str> { Cow::Borrowed(&self.items[i].id) }
    fn disabled(&self, i: usize) -> bool { self.items[i].disabled }
    fn item(&self, i: usize) -> Cow<'_, PopupItem> {
        self.built.set(self.built.get() + 1);
        Cow::Borrowed(&self.items[i])
    }
}

struct App {
    built: Rc<Cell<usize>>,
    active: Option<usize>,
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let items = (0..500).map(|i| PopupItem::new(format!("{i}"), format!("Item {i}"))).collect();
    let mut list = PopupListCore::new("big".into(), String::new());
    list.rows = Some(Rc::new(Counting { items, built: s.built.clone() }));
    list.active = s.active;
    let handlers = PopupHandlers::<App> {
        on_active: None,
        on_hover_change: None,
        on_choose: None,
        on_close: None,
    };
    col().w_full().h_full().child(list.build_list(&Kit::neutral(true), &handlers))
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn options<S: 'static>(rt: &Runtime<S>) -> Vec<rune::ElementInfo> {
    rt.elements().into_iter().filter(|e| !e.exiting && e.role == "option").collect()
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

#[test]
fn a_500_item_list_builds_only_the_rows_it_mounts() {
    let mut rt = Runtime::new(App { built: Rc::new(Cell::new(0)), active: None }, view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);
    let row_h = Kit::neutral(true).popup_row_metrics().height;
    // The 240 point viewport and two viewports' overscan below it.
    let window = (3.0 * 240.0 / row_h).ceil() as usize + 1;
    rt.state.built.set(0);
    rt.update(|_, _| {});
    settle(&mut rt);
    let built = rt.state.built.get();
    assert!(built > 0 && built <= window, "a commit built {built} rows of 500 (window {window})");
    let mounted = options(&rt);
    assert!(mounted.len() <= window && mounted.len() < 500);
    let first = mounted.iter().find(|e| e.key.as_deref() == Some("big-option-0")).expect("the first row");
    assert_eq!(first.label.as_deref(), Some("Item 0"));
}

#[test]
fn moving_the_active_row_far_down_reveals_it_without_building_the_rest() {
    let mut rt = Runtime::new(App { built: Rc::new(Cell::new(0)), active: Some(0) }, view, (400.0, 600.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.state.built.set(0);
    rt.update(|s, _| s.active = Some(400));
    settle(&mut rt);
    let row = options(&rt).into_iter().find(|e| e.key.as_deref() == Some("big-option-400")).expect("the active row is built");
    let list = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("viewport")).expect("viewport").rect;
    assert!(row.rect[1] >= list[1] - 0.5 && row.rect[1] + row.rect[3] <= list[1] + list[3] + 0.5, "{:?} in {:?}", row.rect, list);
    assert!(rt.state.built.get() < 250, "built {}", rt.state.built.get());
}

#[test]
fn from_count_builds_only_mounted_rows_and_passes_item_id_to_on_choose() {
    struct S {
        count: usize,
        active: Option<usize>,
        built: Rc<Cell<usize>>,
        chosen: Vec<String>,
        tick: u32,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let built = s.built.clone();
        PopupList::<S>::new("lazy", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .open(true)
            .from_count(s.count, move |i| {
                built.set(built.get() + 1);
                PopupItem::new(format!("entity-{i}"), format!("Entity {i}")).disabled(i == 1)
            })
            .active(s.active)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        root(
            el().w_full().h_full().child(el().key("anchor").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    let built = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { count: 2_000, active: None, built: built.clone(), chosen: Vec::new(), tick: 0 },
        v,
        (400.0, 500.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let row_h = Kit::neutral(true).popup_row_metrics().height;
    let window = (3.0 * 240.0 / row_h).ceil() as usize + 1;

    // Initial state update with unchanged count builds only mounted rows (never all 2,000).
    built.set(0);
    rt.update(|s, _| s.tick += 1);
    settle(&mut rt);
    let n = built.get();
    assert!(n > 0 && n <= window, "from_count built {n} of 2000 rows (window {window})");

    // Clicking row 2 delivers the item's own `id` ("entity-2"), not the row index key "2".
    let (x2, y2) = rt.find("lazy-option-2").expect("row 2 mounted");
    rt.pointer_down(x2, y2);
    rt.pointer_up(x2, y2);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["entity-2"]);

    // Disabled active index is ignored.
    rt.update(|s, _| s.active = Some(1));
    settle(&mut rt);
    assert!(!live_el(&rt, "lazy-option-1").expect("row 1").item_selected);

    // Moving active far down reveals row 800 without materializing all rows.
    built.set(0);
    rt.update(|s, _| s.active = Some(800));
    settle(&mut rt);
    let r800 = live_el(&rt, "lazy-option-800").expect("row 800 mounted");
    assert!(r800.item_selected);
    assert_eq!(r800.label.as_deref(), Some("Entity 800"));
    assert!(built.get() < 250, "reveal built {} of 2000 rows", built.get());

    // Out-of-bounds active index and empty count never invoke row_fn out of bounds.
    built.set(0);
    rt.update(|s, _| {
        s.count = 0;
        s.active = Some(9_999);
    });
    settle(&mut rt);
    assert_eq!(built.get(), 0);
    assert_eq!(live_el(&rt, "empty").expect("empty").opacity, 1.0);
}

#[test]
fn from_count_keyed_uses_custom_keys_without_building_unmounted_rows() {
    struct S {
        built: Rc<Cell<usize>>,
        chosen: Vec<String>,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let built = s.built.clone();
        let list = PopupList::<S>::new("keyed", "")
            .from_count_keyed(
                500,
                |i| format!("ent-{i}"),
                move |i| {
                    built.set(built.get() + 1);
                    PopupItem::new(format!("ent-{i}"), format!("Node {i}"))
                },
            )
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .build_list(&k);
        col().w_full().h_full().child(list)
    }

    let built = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S { built: built.clone(), chosen: Vec::new() },
        v,
        (320.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let row_h = Kit::neutral(true).popup_row_metrics().height;
    let window = (3.0 * 240.0 / row_h).ceil() as usize + 1;
    built.set(0);
    rt.update(|_, _| {});
    settle(&mut rt);
    assert!(built.get() > 0 && built.get() <= window, "built {} (window {window})", built.get());
    let first = live_el(&rt, "keyed-option-ent-0").expect("custom keyed row 0");
    assert_eq!(first.label.as_deref(), Some("Node 0"));

    let (x, y) = rt.find("keyed-option-ent-0").expect("row 0 pos");
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["ent-0"]);
}

#[test]
fn items_and_from_count_replace_each_other() {
    struct S {
        mode: u8,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let list = match s.mode {
            0 => PopupList::<S>::new("swap", "")
                .items([PopupItem::new("old", "Old")])
                .from_count(2, |i| PopupItem::new(format!("lazy-{i}"), format!("Lazy {i}")))
                .build_list(&k),
            1 => PopupList::<S>::new("swap", "")
                .from_count(2, |i| PopupItem::new(format!("lazy-{i}"), format!("Lazy {i}")))
                .items([PopupItem::new("eager", "Eager")])
                .build_list(&k),
            _ => PopupList::<S>::new("swap", "")
                .from_count(2, |i| PopupItem::new(format!("lazy-{i}"), format!("Lazy {i}")))
                .item(PopupItem::new("single", "Single"))
                .build_list(&k),
        };
        col().w_full().h_full().child(list)
    }

    let mut rt = Runtime::new(S { mode: 0 }, v, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    assert!(live_el(&rt, "swap-option-0").is_some());
    assert!(live_el(&rt, "swap-option-old").is_none());

    rt.update(|s, _| s.mode = 1);
    settle(&mut rt);
    assert!(live_el(&rt, "swap-option-eager").is_some());
    assert!(live_el(&rt, "swap-option-0").is_none());

    rt.update(|s, _| s.mode = 2);
    settle(&mut rt);
    assert!(live_el(&rt, "swap-option-single").is_some());
    assert!(live_el(&rt, "swap-option-0").is_none());
}

#[test]
fn boundary_flips_popup_list_inside_named_pane_and_empty_clears_it() {
    struct S {
        boundary: Option<&'static str>,
        clear_after: bool,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let pane = el()
            .key("pane")
            .absolute(100.0, 0.0)
            .size(400.0, 600.0)
            .child(el().key("anchor").absolute(300.0, 100.0).size(80.0, 30.0));
        let drawer = el().key("drawer").absolute(500.0, 0.0).size(300.0, 600.0);
        let mut list = PopupList::<S>::new("pick", "anchor")
            .side(Side::Right)
            .align(Align::Start)
            .gutter(8.0)
            .width(220.0)
            .open(true)
            .items([PopupItem::new("a", "Alpha"), PopupItem::new("b", "Beta")]);
        if let Some(b) = s.boundary {
            list = list.boundary(b);
        }
        if s.clear_after {
            list = list.boundary("");
        }
        list.build(&k, &mut layer);
        root(el().size(800.0, 600.0).child(pane).child(drawer), layer)
    }

    // Without boundary: sits right of anchor (x = 488), spilling into the drawer (x = 500..800).
    let mut rt = Runtime::new(
        S { boundary: None, clear_after: false },
        v,
        (800.0, 600.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let r = live_el(&rt, "pick-content").expect("unbounded popup").rect;
    assert!(r[0] >= 480.0, "expected popup on right without boundary, got {r:?}");

    // With boundary("pane"): flips left to stay within [108, 492].
    rt.update(|s, _| s.boundary = Some("pane"));
    settle(&mut rt);
    let r = live_el(&rt, "pick-content").expect("bounded popup").rect;
    assert!(r[0] >= 108.0 - 0.5 && r[0] + r[2] <= 492.0 + 0.5, "expected popup inside pane [108, 492], got {r:?}");
    assert!(r[0] + r[2] <= 400.0, "expected popup flipped left of anchor (x=400), got {r:?}");

    // Empty string clears a previously configured boundary.
    rt.update(|s, _| s.clear_after = true);
    settle(&mut rt);
    let r = live_el(&rt, "pick-content").expect("cleared boundary popup").rect;
    assert!(r[0] >= 480.0, "expected cleared boundary to clamp to window, got {r:?}");

    // Missing boundary key falls back to window clamping.
    rt.update(|s, _| {
        s.clear_after = false;
        s.boundary = Some("no-such-pane");
    });
    settle(&mut rt);
    let r = live_el(&rt, "pick-content").expect("fallback popup").rect;
    assert!(r[0] >= 480.0, "expected missing boundary to fall back to window, got {r:?}");
}

#[test]
fn on_hover_change_tracks_enter_switch_disabled_leave_and_unmount() {
    struct S {
        open: bool,
        actives: Vec<usize>,
        hovers: Vec<Option<usize>>,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("hl", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(180.0)
            .open(s.open)
            .items([
                PopupItem::new("0", "Zero"),
                PopupItem::new("1", "One").disabled(true),
                PopupItem::new("2", "Two"),
                PopupItem::new("3", "Three"),
            ])
            .on_active(|s: &mut S, i| s.actives.push(i))
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .build(&k, &mut layer);
        root(
            el().w_full().h_full().child(el().key("anchor").absolute(20.0, 20.0).size(80.0, 24.0)),
            layer,
        )
    }

    let mut rt = Runtime::new(
        S { open: true, actives: Vec::new(), hovers: Vec::new() },
        v,
        (400.0, 400.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let (x0, y0) = rt.find("hl-option-0").expect("row 0");
    let (x1, y1) = rt.find("hl-option-1").expect("row 1");
    let (x2, y2) = rt.find("hl-option-2").expect("row 2");
    let (x3, y3) = rt.find("hl-option-3").expect("row 3");

    // Enter enabled row 0 -> Some(0).
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0)]);
    assert_eq!(rt.state.actives, vec![0]);

    // Move directly to enabled row 2 -> Some(2) with no intervening None.
    rt.pointer_move(x2, y2);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), Some(2)]);
    assert_eq!(rt.state.actives, vec![0, 2]);

    // Move onto disabled row 1 -> clears hover to None without calling on_active.
    rt.pointer_move(x1, y1);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), Some(2), None]);
    assert_eq!(rt.state.actives, vec![0, 2]);

    // Move onto enabled row 3 -> Some(3).
    rt.pointer_move(x3, y3);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), Some(2), None, Some(3)]);
    assert_eq!(rt.state.actives, vec![0, 2, 3]);

    // Leave the popup list -> None.
    rt.pointer_move(360.0, 360.0);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), Some(2), None, Some(3), None]);

    // Enter row 0 then leave the window -> None.
    rt.state.hovers.clear();
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    rt.pointer_leave();
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), None]);

    // Enter row 0 then close (unmount) the popup -> None.
    rt.state.hovers.clear();
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    rt.update(|s, _| s.open = false);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), None]);
}

#[test]
fn on_hover_change_works_in_embedded_build_list() {
    struct S {
        hovers: Vec<Option<usize>>,
    }
    fn v(_: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let list = PopupList::<S>::new("emb", "")
            .items([PopupItem::new("a", "A"), PopupItem::new("b", "B")])
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .build_list(&k);
        el().w_full().h_full().child(col().absolute(10.0, 10.0).w(160.0).child(list))
    }

    let mut rt = Runtime::new(S { hovers: Vec::new() }, v, (300.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);
    let (xa, ya) = rt.find("emb-option-a").expect("row a");
    rt.pointer_move(xa, ya);
    settle(&mut rt);
    rt.pointer_move(260.0, 260.0);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(0), None]);
}

#[test]
fn non_blocking_dismiss_closes_on_outside_press_and_passes_clicks_through() {
    struct S {
        open: bool,
        non_blocking: bool,
        with_close: bool,
        closes: usize,
        toolbar_clicks: usize,
        keep_focus_clicks: usize,
        bg_secondary: usize,
        chosen: Vec<String>,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let bg = el()
            .key("bg")
            .absolute(0.0, 0.0)
            .size(480.0, 320.0)
            .on_secondary_press(|s: &mut S, _, _| s.bg_secondary += 1);
        let toolbar_btn = el()
            .key("toolbar-btn")
            .absolute(16.0, 16.0)
            .size(100.0, 32.0)
            .role("button")
            .label("Tool")
            .on_press(|s: &mut S| s.toolbar_clicks += 1);
        let keep_focus_btn = el()
            .key("keep-focus-btn")
            .absolute(16.0, 64.0)
            .size(100.0, 32.0)
            .preserve_focus_on_press(true)
            .on_press(|s: &mut S| s.keep_focus_clicks += 1);
        let composer = el()
            .key("composer")
            .absolute(200.0, 16.0)
            .size(140.0, 28.0)
            .role("button")
            .label("Composer")
            .focusable(true)
            .child(text("Composer"));

        // Configure `non_blocking_dismiss` before `on_close` to verify order independence.
        let mut popup = PopupList::<S>::new("pick", "composer")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(180.0)
            .padding(8.0)
            .open(s.open)
            .items([
                PopupItem::new("one", "One"),
                PopupItem::new("two", "Two").disabled(true),
            ])
            .non_blocking_dismiss(s.non_blocking)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()));
        if s.with_close {
            popup = popup.on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            });
        }
        popup.build(&k, &mut layer);

        root(
            el().size(480.0, 320.0)
                .child(bg)
                .child(toolbar_btn)
                .child(keep_focus_btn)
                .child(composer),
            layer,
        )
    }

    // Default (blocking scrim): scrim is mounted and swallows the toolbar click.
    let mut rt = Runtime::new(
        S {
            open: true,
            non_blocking: false,
            with_close: true,
            closes: 0,
            toolbar_clicks: 0,
            keep_focus_clicks: 0,
            bg_secondary: 0,
            chosen: Vec::new(),
        },
        v,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_full_keyboard_access(true);
    settle(&mut rt);
    assert!(live_el(&rt, "pick-scrim").is_some());
    let (tx, ty) = rt.find("toolbar-btn").expect("toolbar");
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.toolbar_clicks, 0);

    // Non-blocking dismiss: no scrim mounted.
    rt.update(|s, _| {
        s.open = true;
        s.non_blocking = true;
        s.closes = 0;
    });
    settle(&mut rt);
    assert!(live_el(&rt, "pick-scrim").is_none());

    // Clicking inside on enabled row chooses without dismissing via outside press.
    let (r0x, r0y) = rt.find("pick-option-one").expect("row one");
    rt.pointer_down(r0x, r0y);
    rt.pointer_up(r0x, r0y);
    settle(&mut rt);
    assert!(rt.state.open);
    assert_eq!(rt.state.closes, 0);
    assert_eq!(rt.state.chosen, vec!["one"]);

    // Clicking inside on disabled row and popup padding keeps popup open.
    let (r1x, r1y) = rt.find("pick-option-two").expect("row two");
    rt.pointer_down(r1x, r1y);
    rt.pointer_up(r1x, r1y);
    settle(&mut rt);
    let content = live_el(&rt, "pick-content").expect("content").rect;
    rt.pointer_down(content[0] + 2.0, content[1] + 2.0);
    rt.pointer_up(content[0] + 2.0, content[1] + 2.0);
    settle(&mut rt);
    assert!(rt.state.open);
    assert_eq!(rt.state.closes, 0);

    // Primary-clicking outside toolbar button dismisses popup AND clicks the button in one click.
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.toolbar_clicks, 1);

    // Secondary-clicking outside dismisses popup AND delivers secondary press underneath.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.secondary_down(40.0, 240.0);
    rt.secondary_up(40.0, 240.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 2);
    assert_eq!(rt.state.bg_secondary, 1);

    // Middle-clicking outside dismisses popup as well.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.button_down(40.0, 240.0, PointerButton::Middle);
    rt.button_up(40.0, 240.0, PointerButton::Middle);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 3);

    // Pressing a preserve_focus_on_press button keeps keyboard focus on the outside composer.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    assert_eq!(rt.presented_focus_key(), Some("composer"));
    let (kx, ky) = rt.find("keep-focus-btn").expect("keep focus btn");
    rt.pointer_down(kx, ky);
    rt.pointer_up(kx, ky);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 4);
    assert_eq!(rt.state.keep_focus_clicks, 1);
    assert_eq!(rt.presented_focus_key(), Some("composer"));

    // Without `on_close`, `non_blocking_dismiss(true)` is a no-op and mounts no scrim.
    rt.update(|s, _| {
        s.open = true;
        s.with_close = false;
    });
    settle(&mut rt);
    assert!(live_el(&rt, "pick-scrim").is_none());
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    settle(&mut rt);
    assert!(rt.state.open);
    assert_eq!(rt.state.toolbar_clicks, 2);
}
#[test]
fn non_blocking_dismiss_preserves_caller_on_any_press_on_returned_surface() {
    struct S {
        open: bool,
        closes: usize,
        chosen: Vec<String>,
        surface_presses: Vec<(PointerButton, PointerEvent, bool)>,
        events: Vec<&'static str>,
        swallow_canvas: bool,
        canvas_clicks: usize,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let canvas = el()
            .key("canvas")
            .absolute(0.0, 0.0)
            .size(480.0, 320.0)
            .on_press(|s: &mut S| {
                if std::mem::take(&mut s.swallow_canvas) {
                    s.events.push("canvas:swallowed");
                } else {
                    s.canvas_clicks += 1;
                    s.events.push("canvas:click");
                }
            });
        let anchor = el().key("anchor").absolute(200.0, 16.0).size(140.0, 28.0);
        PopupList::<S>::new("pick", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(180.0)
            .padding(8.0)
            .open(s.open)
            .items([PopupItem::new("one", "One")])
            .non_blocking_dismiss(true)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
                s.events.push("close");
            })
            .build(&k, &mut layer);
        if s.open {
            assert_eq!(layer.len(), 1, "non-blocking PopupList pushes only its surface");
            let surface = layer.pop().expect("surface").on_any_press(|s: &mut S, btn, p, _| {
                let outside = p.x < 0.0 || p.y < 0.0 || p.x > p.w || p.y > p.h;
                s.surface_presses.push((btn, p, outside));
                if outside {
                    s.swallow_canvas = true;
                    s.events.push("surface:outside");
                } else {
                    s.events.push("surface:inside");
                }
            });
            layer.push(surface);
        } else {
            assert!(layer.is_empty());
        }
        root(el().size(480.0, 320.0).child(canvas).child(anchor), layer)
    }

    let mut rt = Runtime::new(
        S {
            open: true,
            closes: 0,
            chosen: Vec::new(),
            surface_presses: Vec::new(),
            events: Vec::new(),
            swallow_canvas: false,
            canvas_clicks: 0,
        },
        v,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Hidden observer matches the full surface layout box (including padding and visual border).
    let content = live_el(&rt, "pick-content").expect("content").rect;
    let observer = live_el(&rt, "dismiss-observer").expect("observer").rect;
    for i in 0..4 {
        assert!((observer[i] - content[i]).abs() < 0.01, "observer {observer:?} vs content {content:?}");
    }

    // Pressing inside a row chooses it and notifies caller `on_any_press` without dismissing.
    let (rx, ry) = rt.find("pick-option-one").expect("row one");
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    settle(&mut rt);
    assert!(rt.state.open);
    assert_eq!(rt.state.closes, 0);
    assert_eq!(rt.state.chosen, vec!["one"]);
    assert_eq!(rt.state.events, vec!["surface:inside"]);
    assert_eq!(rt.state.surface_presses.last().map(|&(b, _, o)| (b, o)), Some((PointerButton::Primary, false)));

    // Pressing on the 1pt painted border inside the surface box does not dismiss.
    rt.state.events.clear();
    rt.pointer_down(content[0] + 0.5, content[1] + 0.5);
    rt.pointer_up(content[0] + 0.5, content[1] + 0.5);
    settle(&mut rt);
    assert!(rt.state.open);
    assert_eq!(rt.state.closes, 0);
    assert_eq!(rt.state.events, vec!["surface:inside"]);

    // Primary press just outside runs both internal dismiss and caller's surface `on_any_press`
    // before the underlying canvas handler.
    rt.state.events.clear();
    let (ox, oy) = (content[0] - 1.0, content[1] + 10.0);
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.canvas_clicks, 0);
    assert_eq!(rt.state.events, vec!["close", "surface:outside", "canvas:swallowed"]);
    let (btn, p, outside) = *rt.state.surface_presses.last().expect("outside press");
    assert_eq!((btn, outside), (PointerButton::Primary, true));
    assert!((p.x - (-1.0)).abs() < 0.01 && (p.y - 10.0).abs() < 0.01);
    assert!((p.window_x - ox).abs() < 0.01 && (p.window_y - oy).abs() < 0.01);

    // Secondary and middle outside presses also preserve both handlers.
    for (i, expected) in [(2, PointerButton::Secondary), (3, PointerButton::Middle)] {
        rt.update(|s, _| s.open = true);
        settle(&mut rt);
        rt.button_down(40.0, 200.0, expected);
        rt.button_up(40.0, 200.0, expected);
        settle(&mut rt);
        assert!(!rt.state.open);
        assert_eq!(rt.state.closes, i);
        assert_eq!(rt.state.surface_presses.last().map(|&(b, _, o)| (b, o)), Some((expected, true)));
        rt.state.swallow_canvas = false;
    }

    // Once closed, no observer remains mounted and normal canvas clicks land.
    assert!(live_el(&rt, "dismiss-observer").is_none());
    rt.pointer_down(40.0, 200.0);
    rt.pointer_up(40.0, 200.0);
    settle(&mut rt);
    assert_eq!(rt.state.canvas_clicks, 1);
}

#[test]
fn on_outside_press_runs_before_on_close_and_supports_conditional_dismiss() {
    struct S {
        open: bool,
        non_blocking: bool,
        with_close: bool,
        with_surface_observer: bool,
        swallow_canvas: bool,
        events: Vec<String>,
        seen: Vec<(PointerButton, PointerButton, PointerEvent, bool)>,
    }
    fn v(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let toolbar = el()
            .key("toolbar")
            .absolute(16.0, 16.0)
            .size(100.0, 32.0)
            .on_press(|s: &mut S| s.events.push("toolbar".into()));
        let canvas = el()
            .key("canvas")
            .absolute(0.0, 60.0)
            .size(480.0, 260.0)
            .on_press(|s: &mut S| {
                if std::mem::take(&mut s.swallow_canvas) {
                    s.events.push("canvas:swallowed".into());
                } else {
                    s.events.push("canvas".into());
                }
            });
        let anchor = el().key("anchor").absolute(200.0, 16.0).size(140.0, 28.0);
        let with_close = s.with_close;
        // Register `on_outside_press` before `non_blocking_dismiss` and `on_close` for order independence.
        let mut popup = PopupList::<S>::new("pick", "anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(180.0)
            .padding(8.0)
            .open(s.open)
            .items([
                PopupItem::new("one", "One"),
                PopupItem::new("two", "Two").disabled(true),
            ])
            .on_outside_press(move |s: &mut S, btn, p, tx| {
                let open_before = s.open;
                s.seen.push((btn, tx.button(), p, open_before));
                s.events.push(format!("outside:{btn:?}"));
                if btn == PointerButton::Primary && p.window_y >= 60.0 {
                    s.swallow_canvas = true;
                }
                if !with_close && btn == PointerButton::Primary {
                    s.open = false;
                }
            })
            .non_blocking_dismiss(s.non_blocking);
        if s.with_close {
            popup = popup.on_close(|s: &mut S| {
                s.open = false;
                s.events.push("close".into());
            });
        }
        popup.build(&k, &mut layer);
        if s.open && s.with_surface_observer {
            let surface = layer.pop().expect("surface").on_any_press(|s: &mut S, btn, _, _| {
                s.events.push(format!("surface:{btn:?}"));
            });
            layer.push(surface);
        }
        root(el().size(480.0, 320.0).child(canvas).child(toolbar).child(anchor), layer)
    }

    // Blocking mode: scrim intercepts outside click; `on_outside_press` is not invoked.
    let mut rt = Runtime::new(
        S {
            open: true,
            non_blocking: false,
            with_close: true,
            with_surface_observer: false,
            swallow_canvas: false,
            events: Vec::new(),
            seen: Vec::new(),
        },
        v,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(live_el(&rt, "dismiss-observer").is_none());
    rt.pointer_down(40.0, 180.0);
    rt.pointer_up(40.0, 180.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.events, vec!["close"]);
    assert!(rt.state.seen.is_empty());
    assert!(!rt.state.swallow_canvas);

    // Non-blocking mode: inside clicks do not fire `on_outside_press` or `on_close`.
    rt.update(|s, _| {
        s.open = true;
        s.non_blocking = true;
        s.events.clear();
    });
    settle(&mut rt);
    let content = live_el(&rt, "pick-content").expect("content").rect;
    for (x, y) in [
        rt.find("pick-option-one").expect("row one"),
        rt.find("pick-option-two").expect("row two"),
        (content[0] + 2.0, content[1] + 2.0),
    ] {
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
    }
    assert!(rt.state.open);
    assert!(rt.state.events.is_empty());
    assert!(rt.state.seen.is_empty());

    // Outside click on canvas: `on_outside_press` runs while `s.open` is still true, before
    // `on_close` and before canvas `on_press`, with surface-relative and window coordinates.
    rt.pointer_down(40.0, 180.0);
    rt.pointer_up(40.0, 180.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.events, vec!["outside:Primary", "close", "canvas:swallowed"]);
    let (btn, tx_btn, p, open_before) = rt.state.seen.pop().expect("recorded");
    assert_eq!((btn, tx_btn, open_before, p.pressing), (PointerButton::Primary, PointerButton::Primary, true, true));
    assert!((p.window_x - 40.0).abs() < 0.01 && (p.window_y - 180.0).abs() < 0.01);
    assert!((p.x - (40.0 - content[0])).abs() < 0.01 && (p.y - (180.0 - content[1])).abs() < 0.01);
    assert!((p.w - content[2]).abs() < 0.01 && (p.h - content[3]).abs() < 0.01);

    // Composes with both `on_close` and a caller `on_any_press` on the returned surface;
    // toolbar click above the canvas passes through unswallowed.
    rt.update(|s, _| {
        s.open = true;
        s.with_surface_observer = true;
        s.events.clear();
    });
    settle(&mut rt);
    let (tx, ty) = rt.find("toolbar").expect("toolbar");
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.events, vec!["outside:Primary", "close", "surface:Primary", "toolbar"]);

    // Secondary and middle outside presses report their exact button and `tx.button()`.
    rt.update(|s, _| s.with_surface_observer = false);
    for expected in [PointerButton::Secondary, PointerButton::Middle] {
        rt.update(|s, _| {
            s.open = true;
            s.events.clear();
            s.seen.clear();
        });
        settle(&mut rt);
        rt.button_down(40.0, 200.0, expected);
        rt.button_up(40.0, 200.0, expected);
        settle(&mut rt);
        assert!(!rt.state.open);
        assert_eq!(rt.state.seen.last().map(|&(b, tb, _, o)| (b, tb, o)), Some((expected, expected, true)));
    }

    // Without `on_close`, `on_outside_press` still fires for conditional dismissal.
    rt.update(|s, _| {
        s.open = true;
        s.with_close = false;
        s.events.clear();
        s.seen.clear();
    });
    settle(&mut rt);
    rt.button_down(40.0, 200.0, PointerButton::Middle);
    rt.button_up(40.0, 200.0, PointerButton::Middle);
    settle(&mut rt);
    assert!(rt.state.open, "middle click kept popup open via conditional handler");
    assert_eq!(rt.state.events, vec!["outside:Middle"]);

    rt.state.events.clear();
    rt.pointer_down(40.0, 200.0);
    rt.pointer_up(40.0, 200.0);
    settle(&mut rt);
    assert!(!rt.state.open, "primary click dismissed popup inside `on_outside_press`");
    assert_eq!(rt.state.events, vec!["outside:Primary", "canvas:swallowed"]);
}

#[test]
fn popup_list_matches_headless_listbox_roles_positions_and_disabled_skip() {
    struct Local { active: Option<usize>, chosen: Vec<String> }
    fn find_node<'a>(v: &'a serde_json::Value, key: &str) -> Option<&'a serde_json::Value> {
        if v["key"] == key { return Some(v); }
        v["children"].as_array()?.iter().find_map(|c| find_node(c, key))
    }
    fn has_st(n: &serde_json::Value, st: &str) -> bool {
        n["states"].as_array().is_some_and(|a| a.iter().any(|s| s == st))
    }
    fn view(s: &Local, _: &mut Cx<Local>) -> El {
        let k = Kit::neutral(true);
        let styled = PopupList::<Local>::new("cmd", "").label("Commands").active(s.active)
            .items([PopupItem::new("open", "Open").description("Open file"), PopupItem::new("locked", "Locked").disabled(true), PopupItem::new("save", "Save")])
            .on_choose(|s: &mut Local, id, _| s.chosen.push(id.to_owned())).build_list(&k);
        let raw = headless::Listbox::new("hl").label("Commands")
            .items([headless::ListboxItem::new("open", "Open").description("Open file"), headless::ListboxItem::new("locked", "Locked").disabled(true), headless::ListboxItem::new("save", "Save")])
            .render_item(|st| row().size(120.0, 20.0).child(text(st.label)))
            .build();
        col().size(320.0, 240.0).child(styled).child(raw)
    }
    let mut rt = Runtime::new(Local { active: Some(0), chosen: Vec::new() }, view, (320.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tree = rt.accessibility_json();
    let vp = find_node(&tree, "viewport").expect("styled listbox viewport");
    let hl = find_node(&tree, "hl").expect("headless listbox");
    assert_eq!((&vp["role"], &vp["name"]), (&hl["role"], &hl["name"]));
    assert!(vp.get("orientation").is_none() && vp.get("activeDescendant").is_none(), "preserve golden shape");
    let open = find_node(&tree, "cmd-option-open").unwrap();
    let locked = find_node(&tree, "cmd-option-locked").unwrap();
    let save = find_node(&tree, "cmd-option-save").unwrap();
    assert_eq!(open["role"], find_node(&tree, "hl-item-open").unwrap()["role"]);
    assert_eq!((&open["position"], &open["description"]), (&serde_json::json!(1), &serde_json::json!("Open file")));
    assert!(has_st(open, "selected") && !has_st(save, "unselected") && has_st(locked, "disabled"));
    assert!(open["actions"].as_array().is_none_or(|a| !a.iter().any(|v| v == "focus")));
    rt.update(|s, _| s.active = Some(1));
    settle(&mut rt);
    assert!(!has_st(find_node(&rt.accessibility_json(), "cmd-option-locked").unwrap(), "selected"));
    let (lx, ly) = rt.find("cmd-option-locked").unwrap();
    rt.pointer_down(lx, ly);
    rt.pointer_up(lx, ly);
    let (sx, sy) = rt.find("cmd-option-save").unwrap();
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["save"]);
}
