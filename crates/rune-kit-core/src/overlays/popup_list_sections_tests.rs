use std::cell::RefCell;
use std::rc::Rc;

use rune::{Align, Cx, El, Env, PointerButton, Runtime, ScrollPos, Side, el, row, text};

use super::*;
use crate::{Button, Kit, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) && rt.wake_deadline().is_none() {
            break;
        }
    }
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::ElementInfo> {
    rt.elements().into_iter().find(|e| !e.exiting && e.key.as_deref() == Some(key))
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node.get("key").and_then(|v| v.as_str()) == Some(key) {
        return Some(node);
    }
    node.get("children")
        .and_then(|c| c.as_array())?
        .iter()
        .find_map(|c| find_a11y(c, key))
}

fn contains_role(node: &rune::rune_json::Value, role: &str) -> bool {
    if node.get("role").and_then(|v| v.as_str()) == Some(role) {
        return true;
    }
    node.get("children")
        .and_then(|c| c.as_array())
        .is_some_and(|cs| cs.iter().any(|c| contains_role(c, role)))
}

#[test]
fn section_headers_dividers_option_positions_and_is_selectable() {
    assert!(PopupItem::new("a", "Alpha").is_selectable());
    assert!(!PopupItem::new("b", "Beta").disabled(true).is_selectable());
    assert!(!PopupItem::section_header("h1", "Recent").is_selectable());
    assert!(!PopupItem::section_header("h2", "Recent").disabled(false).is_selectable());
    assert!(!PopupItem::divider("d1").is_selectable());

    struct S {
        active: Option<usize>,
        chosen: Vec<String>,
        hovers: Vec<Option<usize>>,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("cmd", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(240.0)
            .items([
                PopupItem::section_header("recent", "Recent"),
                PopupItem::new("open", "Open file"),
                PopupItem::new("locked", "Locked").disabled(true),
                PopupItem::divider("sep"),
                PopupItem::section_header("more", "More"),
                PopupItem::new("save", "Save"),
            ])
            .active(s.active)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .build(&k, &mut layer);
        root(
            el().size(400.0, 320.0).child(el().key("anc").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    // Active pointing at a section header (index 0) or divider (index 3) clamps to None.
    let mut rt = Runtime::new(
        S { active: Some(0), chosen: Vec::new(), hovers: Vec::new() },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    assert!(live_el(&rt, "cmd-header-recent").is_some());
    assert!(live_el(&rt, "cmd-divider-sep").is_some());
    assert_eq!(live_el(&rt, "cmd-header-recent").unwrap().role, "none");
    assert_eq!(live_el(&rt, "cmd-divider-sep").unwrap().role, "separator");
    assert!(!live_el(&rt, "cmd-option-open").unwrap().item_selected);

    // Accessibility tree: divider is hidden, the keyed `rows` group owns `setSize` (matching
    // `combobox-open.json` and `a11y/overlays.rs`) counting only the 3 options (2 enabled + 1
    // disabled), and positions are 1, 2, 3 (skipping headers & dividers).
    let tree = rt.accessibility_json();
    assert!(find_a11y(&tree, "cmd-divider-sep").is_none(), "divider is a11y_hidden");
    assert!(find_a11y(&tree, "viewport").is_some(), "listbox viewport");
    let rows = find_a11y(&tree, "rows").expect("listbox rows group");
    assert_eq!(rows["setSize"], 3, "setSize counts selectable + disabled options only");
    assert_eq!(find_a11y(&tree, "cmd-option-open").unwrap()["position"], 1);
    assert_eq!(find_a11y(&tree, "cmd-option-locked").unwrap()["position"], 2);
    assert_eq!(find_a11y(&tree, "cmd-option-save").unwrap()["position"], 3);

    // Clicking header or divider does not fire on_choose.
    for non_sel in ["cmd-header-recent", "cmd-divider-sep"] {
        let (x, y) = rt.find(non_sel).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
    }
    assert!(rt.state.chosen.is_empty());

    // Hovering option then moving onto section header reports Some(1) -> None.
    let (ox, oy) = rt.find("cmd-option-open").unwrap();
    rt.pointer_move(ox, oy);
    settle(&mut rt);
    let (hx, hy) = rt.find("cmd-header-recent").unwrap();
    rt.pointer_move(hx, hy);
    settle(&mut rt);
    assert_eq!(rt.state.hovers, vec![Some(1), None]);

    // Active index on a divider clamps to None; on option index 5 selects Save.
    rt.update(|s, _| s.active = Some(3));
    settle(&mut rt);
    assert!(!live_el(&rt, "cmd-option-save").unwrap().item_selected);
    rt.update(|s, _| s.active = Some(5));
    settle(&mut rt);
    assert!(live_el(&rt, "cmd-option-save").unwrap().item_selected);
}

#[test]
fn composite_rows_place_trailing_actions_outside_option_with_distinct_keys_and_reveal() {
    struct S {
        active: Option<usize>,
        chosen: Vec<String>,
        pinned: Vec<String>,
        deleted: Vec<String>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let items: Vec<PopupItem> = (0..30)
            .map(|i| {
                let id = format!("tab-{i}");
                let base = PopupItem::new(id.clone(), format!("Tab {i}"));
                if i == 0 || i == 25 {
                    let pin_id = id.clone();
                    let del_id = id.clone();
                    base.trailing_action(
                        Button::new("Pin")
                            .on_press(move |s: &mut S| s.pinned.push(pin_id.clone()))
                            .build(&k)
                            .key(format!("pin-{i}")),
                    )
                    .trailing_actions([Button::new("Del")
                        .on_press(move |s: &mut S| s.deleted.push(del_id.clone()))
                        .build(&k)
                        .key(format!("del-{i}"))])
                } else {
                    base
                }
            })
            .collect();

        PopupList::<S>::new("tabs", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(260.0)
            .max_height(150.0)
            .items(items)
            .active(s.active)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()))
            .build(&k, &mut layer);
        root(
            el().size(400.0, 320.0).child(el().key("anc").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    let mut rt = Runtime::new(
        S { active: Some(0), chosen: Vec::new(), pinned: Vec::new(), deleted: Vec::new() },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Composite row 0: outer keyed `tabs-row-tab-0`, inner option keyed `tabs-option-tab-0`.
    let outer0 = live_el(&rt, "tabs-row-tab-0").expect("composite outer row");
    let opt0 = live_el(&rt, "tabs-option-tab-0").expect("composite inner option");
    assert_eq!(outer0.role, "none");
    assert_eq!(opt0.role, "option");
    assert!(opt0.item_selected);
    // Ordinary row 1: single El keyed `tabs-option-tab-1`, no `-row-` wrapper.
    assert!(live_el(&rt, "tabs-row-tab-1").is_none());
    assert_eq!(live_el(&rt, "tabs-option-tab-1").expect("plain option").role, "option");

    // Accessibility tree: trailing action buttons MUST NOT be nested inside `role="option"`.
    let tree = rt.accessibility_json();
    let opt0_a11y = find_a11y(&tree, "tabs-option-tab-0").expect("opt0 in a11y");
    assert!(!contains_role(opt0_a11y, "button"), "no button nested inside role=option: {opt0_a11y}");
    assert_eq!(find_a11y(&tree, "pin-0").expect("pin button")["role"], "button");
    assert_eq!(find_a11y(&tree, "del-0").expect("del button")["role"], "button");

    // Clicking a trailing action invokes ONLY that action (not on_choose).
    let (px, py) = rt.find("pin-0").expect("pin-0");
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    settle(&mut rt);
    assert_eq!(rt.state.pinned, vec!["tab-0"]);
    assert!(rt.state.chosen.is_empty());

    let (dx, dy) = rt.find("del-0").expect("del-0");
    rt.pointer_down(dx, dy);
    rt.pointer_up(dx, dy);
    settle(&mut rt);
    assert_eq!(rt.state.deleted, vec!["tab-0"]);
    assert!(rt.state.chosen.is_empty());

    // Clicking the option target fires on_choose (not trailing actions).
    let (ox, oy) = rt.find("tabs-option-tab-0").expect("opt0");
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["tab-0"]);
    assert_eq!(rt.state.pinned.len(), 1);

    // Moving `active` to offscreen composite row 25 reveals it via `virtual_selected_row("tabs-row-tab-25")`.
    rt.update(|s, _| s.active = Some(25));
    settle(&mut rt);
    assert!(live_el(&rt, "tabs-row-tab-25").is_some(), "offscreen composite row revealed");
    assert!(live_el(&rt, "tabs-option-tab-25").expect("opt25").item_selected);
}

#[test]
fn header_footer_slots_dividers_viewport_key_reveal_and_scroll_offset_compose() {
    struct S {
        header_div: bool,
        footer_div: bool,
        reveal: bool,
        active: Option<usize>,
        header_clicks: usize,
        footer_clicks: usize,
        hovers: Vec<Option<usize>>,
        scrolls: Rc<RefCell<Vec<ScrollPos>>>,
        closes: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let composer = el()
            .key("composer")
            .absolute(16.0, 16.0)
            .size(120.0, 28.0)
            .focusable(true);
        let scrolls = Rc::clone(&s.scrolls);
        let items: Vec<PopupItem> = (0..30).map(|i| PopupItem::new(format!("i-{i}"), format!("Item {i}"))).collect();

        PopupList::<S>::new("pal", "composer")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(240.0)
            .max_height(120.0)
            .padding(8.0)
            .header(
                row()
                    .key("hdr-slot")
                    .w_full()
                    .h(28.0)
                    .px(8.0)
                    .center_y()
                    .on_press(|s: &mut S| s.header_clicks += 1)
                    .child(text("Search")),
            )
            .footer(
                row()
                    .key("ftr-slot")
                    .w_full()
                    .h(24.0)
                    .px(8.0)
                    .center_y()
                    .on_press(|s: &mut S| s.footer_clicks += 1)
                    .child(text("Esc to close")),
            )
            .header_divider(s.header_div)
            .footer_divider(s.footer_div)
            .viewport_key("pal-vp")
            .reveal_selected(s.reveal)
            .active(s.active)
            .items(items)
            .non_blocking_dismiss(true)
            .on_close(|s: &mut S| s.closes += 1)
            .on_hover_change(|s: &mut S, h| s.hovers.push(h))
            .on_scroll_offset(move |pos| scrolls.borrow_mut().push(pos))
            .build(&k, &mut layer);
        root(el().size(400.0, 320.0).child(composer), layer)
    }

    let scrolls = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S {
            header_div: true,
            footer_div: true,
            reveal: false,
            active: Some(0),
            header_clicks: 0,
            footer_clicks: 0,
            hovers: Vec::new(),
            scrolls: Rc::clone(&scrolls),
            closes: 0,
        },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.update(|_, tx| tx.focus("composer", true));
    settle(&mut rt);

    // Custom viewport_key is mounted; edge-to-edge dividers match `{key}-content` width while
    // list wrapper carries `padding(8.0)`.
    assert!(live_el(&rt, "pal-vp").is_some());
    let content = live_el(&rt, "pal-content").expect("content").rect;
    let hdiv = live_el(&rt, "header-divider").expect("header divider").rect;
    let fdiv = live_el(&rt, "footer-divider").expect("footer divider").rect;
    let vp = live_el(&rt, "pal-vp").expect("viewport").rect;
    assert!((hdiv[2] - content[2]).abs() < 0.5, "header divider spans edge-to-edge: {hdiv:?} vs {content:?}");
    assert!((fdiv[2] - content[2]).abs() < 0.5, "footer divider spans edge-to-edge: {fdiv:?} vs {content:?}");
    assert!((vp[0] - (content[0] + 8.0)).abs() < 0.5, "list padding moved onto list wrapper");

    // Clicking header/footer fires their handlers, does NOT dismiss, and preserves focus on composer.
    for k in ["hdr-slot", "ftr-slot"] {
        let (x, y) = rt.find(k).unwrap();
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        settle(&mut rt);
    }
    assert_eq!((rt.state.header_clicks, rt.state.footer_clicks, rt.state.closes), (1, 1, 0));
    assert_eq!(rt.presented_focus_key(), Some("composer"));

    // Turning dividers off unmounts them cleanly.
    rt.update(|s, _| {
        s.header_div = false;
        s.footer_div = false;
    });
    settle(&mut rt);
    assert!(live_el(&rt, "header-divider").is_none());
    assert!(live_el(&rt, "footer-divider").is_none());

    // With `reveal_selected(false)`, changing active to row 25 does NOT auto-scroll.
    rt.update(|s, _| s.active = Some(25));
    settle(&mut rt);
    assert!(live_el(&rt, "pal-option-i-0").is_some(), "reveal_selected(false) keeps scroll at top");

    // Chained `on_scroll_offset` receives scroll updates while `HoverGate` still suppresses
    // stationary-pointer hover during wheel scroll.
    let (x0, y0) = rt.find("pal-option-i-0").expect("row 0");
    rt.pointer_move(x0, y0);
    settle(&mut rt);
    let hovers_before = rt.state.hovers.len();
    scrolls.borrow_mut().clear();
    rt.wheel(x0, y0, -200.0);
    for _ in 0..30 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        scrolls.borrow().iter().any(|p| p.offset[1] > 10.0),
        "on_scroll_offset must fire on wheel scroll: {:?}",
        *scrolls.borrow()
    );
    assert_eq!(
        rt.state.hovers.len(),
        hovers_before,
        "HoverGate must keep suppressing stationary-pointer hover while on_scroll_offset is chained"
    );

    // Re-enabling `reveal_selected(true)` scrolls to a newly selected active row.
    rt.update(|s, _| {
        s.reveal = true;
        s.active = Some(29);
    });
    settle(&mut rt);
    assert!(live_el(&rt, "pal-option-i-29").is_some());
}

#[test]
fn popup_list_anchor_and_key_exclusion_opt_in_preserves_default_contract() {
    struct S {
        open: bool,
        exclude_anchor: bool,
        exclude_extra: bool,
        closes: usize,
        outside_events: Vec<PointerButton>,
        anchor_clicks: usize,
        extra_clicks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let anchor = row()
            .key("toggle-anchor")
            .absolute(180.0, 16.0)
            .size(100.0, 28.0)
            .on_press(|s: &mut S| {
                s.anchor_clicks += 1;
                s.open = !s.open;
            })
            .child(text("Toggle").key("anchor-text"));
        let extra = el()
            .key("aux-btn")
            .absolute(16.0, 16.0)
            .size(80.0, 28.0)
            .on_press(|s: &mut S| s.extra_clicks += 1);

        let mut list = PopupList::<S>::new("pl", "toggle-anchor")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(180.0)
            .open(s.open)
            .items([PopupItem::new("a", "Alpha")])
            .non_blocking_dismiss(true)
            .exclude_anchor_press(s.exclude_anchor)
            .on_outside_press(|s: &mut S, btn, _, _| s.outside_events.push(btn))
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            });
        if s.exclude_extra {
            list = list.exclude_dismiss_keys(["aux-btn"]);
        }
        list.build(&k, &mut layer);
        root(el().size(400.0, 280.0).child(extra).child(anchor), layer)
    }

    // 1. Default (`exclude_anchor_press = false`): anchor click fires on_outside_press + on_close.
    let mut rt = Runtime::new(
        S {
            open: true,
            exclude_anchor: false,
            exclude_extra: false,
            closes: 0,
            outside_events: Vec::new(),
            anchor_clicks: 0,
            extra_clicks: 0,
        },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let (ax, ay) = rt.find("anchor-text").unwrap();
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle(&mut rt);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.outside_events, vec![PointerButton::Primary]);
    assert_eq!(rt.state.anchor_clicks, 1);

    // 2. Opt-in `exclude_anchor_press(true)` + `exclude_dismiss_keys(["aux-btn"])`:
    //    nested anchor press closes cleanly once without firing on_close/on_outside_press.
    rt.update(|s, _| {
        s.open = true;
        s.exclude_anchor = true;
        s.exclude_extra = true;
        s.closes = 0;
        s.outside_events.clear();
        s.anchor_clicks = 0;
        s.extra_clicks = 0;
    });
    settle(&mut rt);
    let (ex, ey) = rt.find("aux-btn").unwrap();
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    settle(&mut rt);
    assert!(rt.state.open, "excluded extra key must keep PopupList open");
    assert_eq!((rt.state.extra_clicks, rt.state.closes), (1, 0));
    assert!(rt.state.outside_events.is_empty());

    let (ax, ay) = rt.find("anchor-text").unwrap();
    rt.pointer_down(ax, ay);
    rt.pointer_up(ax, ay);
    settle(&mut rt);
    assert!(!rt.state.open, "excluded anchor toggle closes cleanly once");
    assert_eq!((rt.state.anchor_clicks, rt.state.closes), (1, 0));
    assert!(rt.state.outside_events.is_empty());

    // Clicking empty background outside excluded targets fires both on_outside_press and on_close.
    rt.update(|s, _| s.open = true);
    settle(&mut rt);
    rt.pointer_down(20.0, 240.0);
    rt.pointer_up(20.0, 240.0);
    settle(&mut rt);
    assert!(!rt.state.open);
    assert_eq!(rt.state.closes, 1);
    assert_eq!(rt.state.outside_events, vec![PointerButton::Primary]);
}

#[test]
fn lazy_from_count_and_from_count_keyed_stay_lazy_with_row_is_option_and_row_is_composite() {
    use std::cell::Cell;

    struct S {
        keyed: bool,
        count: usize,
        mixed: bool,
        offscreen_divider: Option<usize>,
        active: Option<usize>,
        built: Rc<Cell<usize>>,
        chosen: Vec<String>,
        pinned: Vec<String>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let built = Rc::clone(&s.built);
        let mixed = s.mixed;
        let offscreen_divider = s.offscreen_divider;
        let build_item = {
            let k = k.clone();
            move |i: usize| {
                built.set(built.get() + 1);
                if offscreen_divider == Some(i) {
                    return PopupItem::divider(format!("div-{i}"));
                }
                if !mixed {
                    let item = PopupItem::new(format!("item-{i}"), format!("Item {i}"));
                    return if offscreen_divider.is_some() && i == 1 {
                        item.trailing_action(
                            Button::new("Pin")
                                .on_press(|s: &mut S| s.pinned.push("item-1".into()))
                                .build(&k)
                                .key("lazy-pin-1"),
                        )
                    } else {
                        item
                    };
                }
                match i {
                    0 => PopupItem::section_header("hdr-0", "Recent"),
                    1 => PopupItem::new("item-1", "First").trailing_action(
                        Button::new("Pin")
                            .on_press(|s: &mut S| s.pinned.push("item-1".into()))
                            .build(&k)
                            .key("lazy-pin-1"),
                    ),
                    2 => PopupItem::divider("div-2"),
                    _ => PopupItem::new(format!("item-{i}"), format!("Item {i}")),
                }
            }
        };

        let mut list = PopupList::<S>::new("lz", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(240.0)
            .max_height(180.0)
            .active(s.active)
            .on_choose(|s: &mut S, id, _| s.chosen.push(id.to_owned()));
        list = if s.keyed {
            list.from_count_keyed(
                s.count,
                move |i| match (mixed, i) {
                    (true, 0) => "hdr-0".into(),
                    (true, 2) => "div-2".into(),
                    _ => format!("item-{i}"),
                },
                build_item,
            )
        } else {
            list.from_count(s.count, build_item)
        };
        if mixed {
            list = list
                .row_is_option(|i| i != 0 && i != 2)
                .row_is_composite(|i| i == 1);
        } else if let Some(div_idx) = offscreen_divider {
            list = list
                .row_is_option(move |i| i != div_idx)
                .row_is_composite(|i| i == 1);
        }
        list.build(&k, &mut layer);
        root(
            el().size(400.0, 320.0).child(el().key("anc").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    // 1. 1,000-row option-only lazy `from_count`:
    //    100% lazy (builds only mounted window << 1,000) AND reports exact `setSize = 1000`.
    let built = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        S {
            keyed: false,
            count: 1_000,
            mixed: false,
            offscreen_divider: None,
            active: Some(0),
            built: Rc::clone(&built),
            chosen: Vec::new(),
            pinned: Vec::new(),
        },
        view,
        (400.0, 320.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    assert!(built.get() > 0 && built.get() < 40, "1000-row option-only list must stay lazy, built={}", built.get());
    let opt_only_tree = rt.accessibility_json();
    assert_eq!(find_a11y(&opt_only_tree, "rows").unwrap()["setSize"], 1_000);
    assert_eq!(find_a11y(&opt_only_tree, "lz-option-0").unwrap()["position"], 1);
    assert_eq!(find_a11y(&opt_only_tree, "lz-option-1").unwrap()["position"], 2);

    // 2. 60-row lazy `from_count` with offscreen divider at index 40 + composite row 1
    //    via `row_is_option(|i| i != 40)` + `row_is_composite(|i| i == 1)`:
    //    - 100% lazy (`built < 35`, never builds all 60 rows!)
    //    - row 0 reports exact `setSize = 59` (NOT `60`!)
    //    - composite row 1 has canonical outer `lz-row-1` + inner `role="option"` `lz-option-1`.
    built.set(0);
    rt.update(|s, _| {
        s.keyed = false;
        s.mixed = false;
        s.offscreen_divider = Some(40);
        s.count = 60;
        s.active = Some(1);
    });
    settle(&mut rt);
    assert!(built.get() > 0 && built.get() < 35, "60-row mixed lazy list must stay lazy, built={}", built.get());
    assert_eq!(live_el(&rt, "lz-row-1").expect("lazy composite outer").role, "none");
    let opt1 = live_el(&rt, "lz-option-1").expect("lazy composite inner");
    assert_eq!(opt1.role, "option");
    assert!(opt1.item_selected);
    let div40_tree = rt.accessibility_json();
    assert_eq!(
        find_a11y(&div40_tree, "rows").unwrap()["setSize"],
        59,
        "60-row lazy list with divider at index 40 must report setSize = 59, not 60"
    );
    assert_eq!(find_a11y(&div40_tree, "lz-option-0").unwrap()["position"], 1);
    assert_eq!(find_a11y(&div40_tree, "lz-option-1").unwrap()["position"], 2);

    // 3. Mixed `from_count_keyed` with header (0), composite row with trailing action (1), divider (2):
    //    - canonical `lz-row-item-1` outer + `lz-option-item-1` inner (no `-inner` suffix)
    //    - active on header (0) clamps to None
    //    - trailing action sits outside `role="option"`, fires pin without on_choose; option fires on_choose.
    built.set(0);
    rt.update(|s, _| {
        s.keyed = true;
        s.mixed = true;
        s.offscreen_divider = None;
        s.count = 60;
        s.active = Some(0);
    });
    settle(&mut rt);
    assert!(built.get() > 0 && built.get() < 35, "keyed mixed lazy list must stay lazy, built={}", built.get());
    assert_eq!(live_el(&rt, "lz-option-hdr-0").expect("lazy header").role, "none");
    assert_eq!(live_el(&rt, "lz-option-div-2").expect("lazy divider").role, "separator");
    assert_eq!(live_el(&rt, "lz-row-item-1").expect("keyed composite outer").role, "none");
    let inner = live_el(&rt, "lz-option-item-1").expect("keyed composite inner");
    assert_eq!(inner.role, "option");
    assert!(!inner.item_selected, "active on section header must clamp to None");

    let mixed_tree = rt.accessibility_json();
    assert_eq!(find_a11y(&mixed_tree, "rows").unwrap()["setSize"], 58);
    let opt1_a11y = find_a11y(&mixed_tree, "lz-option-item-1").expect("composite option in a11y");
    assert_eq!(opt1_a11y["position"], 1);
    assert_eq!(find_a11y(&mixed_tree, "lz-option-item-3").unwrap()["position"], 2);
    assert!(!contains_role(opt1_a11y, "button"), "trailing action must sit outside role=option");
    assert!(find_a11y(&mixed_tree, "lz-option-div-2").is_none(), "lazy divider is a11y_hidden");

    let (px, py) = rt.find("lazy-pin-1").expect("lazy-pin-1");
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    settle(&mut rt);
    assert_eq!(rt.state.pinned, vec!["item-1"]);
    assert!(rt.state.chosen.is_empty());

    let (ox, oy) = rt.find("lz-option-item-1").expect("option-item-1");
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    settle(&mut rt);
    assert_eq!(rt.state.chosen, vec!["item-1"]);
}

#[test]
fn virtual_row_heights_none_preserves_section_header_and_divider_default_heights() {
    struct S;
    fn view(_: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        PopupList::<S>::new("vh", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(220.0)
            .items([
                PopupItem::section_header("h", "Heading"),
                PopupItem::new("a", "Alpha"),
                PopupItem::divider("d"),
                PopupItem::new("b", "Beta"),
            ])
            .virtual_row_heights(|_: &S, _| None::<f32>)
            .build(&k, &mut layer);
        root(
            el().size(400.0, 280.0).child(el().key("anc").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    let mut rt = Runtime::new(S, view, (400.0, 280.0), Env::new(true, 1.0));
    settle(&mut rt);
    let hdr = live_el(&rt, "vh-header-h").expect("header").rect;
    let div = live_el(&rt, "vh-divider-d").expect("divider").rect;
    assert!((hdr[3] - 24.0).abs() < 0.5, "header must keep default 24pt height when callback returns None: {hdr:?}");
    assert!((div[3] - 9.0).abs() < 0.5, "divider must keep default 9pt height when callback returns None: {div:?}");
}

#[test]
fn lazy_from_count_with_offscreen_active_and_reveal_selected_false_never_builds_active_row() {
    struct S {
        active: Option<usize>,
        built_indices: Rc<RefCell<Vec<usize>>>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let built_indices = Rc::clone(&s.built_indices);
        PopupList::<S>::new("offact", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(220.0)
            .max_height(160.0)
            .reveal_selected(false)
            .active(s.active)
            .from_count(1_000, move |i| {
                built_indices.borrow_mut().push(i);
                PopupItem::new(format!("r-{i}"), format!("Row {i}"))
            })
            .build(&k, &mut layer);
        root(
            el().size(400.0, 280.0).child(el().key("anc").absolute(16.0, 16.0).size(80.0, 24.0)),
            layer,
        )
    }

    let built_indices = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        S { active: Some(500), built_indices: Rc::clone(&built_indices) },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let built = built_indices.borrow();
    assert!(!built.is_empty() && built.len() < 40, "must stay lazy, built={}", built.len());
    assert!(
        !built.contains(&500),
        "offscreen active row 500 must never be built when reveal_selected(false): {:?}",
        *built
    );
}

#[test]
fn non_blocking_popup_list_ignores_back_forward_and_other_for_close() {
    struct S {
        open: bool,
        exclude_anchor: bool,
        with_outside_cb: bool,
        closes: usize,
        outside_events: Vec<PointerButton>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let anchor = el().key("anc").absolute(200.0, 16.0).size(60.0, 28.0);
        let mut list = PopupList::<S>::new("nb-nav", "anc")
            .side(Side::Bottom)
            .align(Align::Start)
            .width(160.0)
            .open(s.open)
            .items([PopupItem::new("a", "Alpha")])
            .non_blocking_dismiss(true)
            .exclude_anchor_press(s.exclude_anchor)
            .on_close(|s: &mut S| {
                s.open = false;
                s.closes += 1;
            });
        if s.with_outside_cb {
            list = list.on_outside_press(|s: &mut S, btn, _, _| s.outside_events.push(btn));
        }
        list.build(&k, &mut layer);
        root(el().size(400.0, 280.0).child(anchor), layer)
    }

    let mut rt = Runtime::new(
        S {
            open: true,
            exclude_anchor: false,
            with_outside_cb: false,
            closes: 0,
            outside_events: Vec::new(),
        },
        view,
        (400.0, 280.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let ignored = [PointerButton::Back, PointerButton::Forward, PointerButton::Other(6)];
    for exclude_anchor in [false, true] {
        for with_outside_cb in [false, true] {
            rt.update(|s, _| {
                s.open = true;
                s.exclude_anchor = exclude_anchor;
                s.with_outside_cb = with_outside_cb;
                s.closes = 0;
                s.outside_events.clear();
            });
            settle(&mut rt);
            assert!(live_el(&rt, "nb-nav-content").is_some());

            for btn in ignored {
                rt.button_down(20.0, 220.0, btn);
                rt.button_up(20.0, 220.0, btn);
                settle(&mut rt);
                assert!(
                    rt.state.open,
                    "outside {btn:?} must not close PopupList (exclude_anchor={exclude_anchor}, with_outside_cb={with_outside_cb})"
                );
                assert_eq!(rt.state.closes, 0);
            }
            if with_outside_cb {
                assert_eq!(rt.state.outside_events, ignored);
            } else {
                assert!(rt.state.outside_events.is_empty());
            }

            rt.pointer_down(20.0, 220.0);
            rt.pointer_up(20.0, 220.0);
            settle(&mut rt);
            assert!(!rt.state.open);
            assert_eq!(rt.state.closes, 1);
        }
    }
}
