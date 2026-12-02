//! Integration tests for sticky section headers across `El::virtual_rows` and `El::virtualize`
//! (`El::virtual_sticky_headers`).
use rune::runtime::ElementInfo;
use rune::{Align, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, Side, col, el, oklch, row, text};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn find_opt<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[derive(Default)]
struct GroupedState {
    hits: Vec<String>,
}

fn grouped_view(_: &GroupedState, _: &mut Cx<GroupedState>) -> El {
    // 3,000 flat rows in 3 sections of 1,000: headers at 0, 1000, 2000 (30pt tall),
    // items 20pt tall. Tight overscan ensures headers leave the normal mounted window quickly.
    col().w_full().h_full().child(
        col()
            .key("scroll")
            .w(300.0)
            .h(200.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(
                col()
                    .key("list")
                    .w_full()
                    .growth(GrowthSpec::default())
                    .virtual_rows(
                        3000,
                        20.0,
                        |_: &GroupedState, i| {
                            if i % 1000 == 0 {
                                format!("hdr-{}", i / 1000).into()
                            } else {
                                format!("item-{i}").into()
                            }
                        },
                        |_: &GroupedState, i| {
                            if i % 1000 == 0 {
                                let sec = i / 1000;
                                let hdr_id = format!("hdr-{sec}");
                                let btn_id = format!("hdr-{sec}-btn");
                                row()
                                    .w_full()
                                    .h(30.0)
                                    .fill(oklch(0.24, 0.02, 260.0))
                                    .sticky_top(0.0)
                                    .on_press(move |s: &mut GroupedState| s.hits.push(hdr_id.clone()))
                                    .child(
                                        el().key(format!("hdr-{sec}-btn"))
                                            .w(60.0)
                                            .h(24.0)
                                            .fill(oklch(0.45, 0.12, 250.0))
                                            .on_press(move |s: &mut GroupedState| s.hits.push(btn_id.clone())),
                                    )
                                    .child(text(format!("Section {sec}")))
                            } else {
                                let item_id = format!("item-{i}");
                                el().w_full()
                                    .h(20.0)
                                    .fill(oklch(0.18, 0.01, 260.0))
                                    .on_press(move |s: &mut GroupedState| s.hits.push(item_id.clone()))
                                    .child(text(format!("Item {i}")))
                            }
                        },
                    )
                    .virtual_sticky_headers([0, 1000, 2000])
                    .virtual_overscan(0.5, 0.25),
            ),
    )
}

#[test]
fn flat_virtual_rows_sticky_headers_stay_mounted_pinned_push_out_and_scroll_back() {
    let mut rt = Runtime::new(GroupedState::default(), grouped_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // At offset 0, hdr-0 sits naturally at y=0 with stuck=0.
    let h0 = find(&rt, "hdr-0");
    assert_eq!(h0.rect, [0.0, 0.0, 300.0, 30.0]);
    assert_eq!(h0.stuck, 0.0);

    // Scroll far past section 0's header (offset = 5000, around item 250 — well outside overscan).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 5000.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}

    // Early items are unmounted, yet hdr-0 remains mounted and pinned at y=0.
    assert!(find_opt(&rt, "item-1").is_none(), "item-1 should be outside the mounted window");
    assert!(find_opt(&rt, "item-100").is_none(), "item-100 should be outside the mounted window");
    let h0 = find(&rt, "hdr-0");
    assert_eq!(h0.rect, [0.0, 0.0, 300.0, 30.0], "hdr-0 stays pinned at viewport top far into section 0");
    assert!((h0.stuck - 5000.0).abs() < 0.05, "stuck shift tracks distance from row 0: {}", h0.stuck);

    // Section 0 height: hdr-0 (30pt) + 999 items * 20pt = 20010pt.
    // At offset = 19980 (20010 - 30), hdr-1 arrives right below hdr-0 at y=30.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 19980.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h0 = find(&rt, "hdr-0");
    let h1 = find(&rt, "hdr-1");
    assert!((h0.rect[1] - 0.0).abs() < 0.05, "hdr-0 still flush at top: {:?}", h0.rect);
    assert!((h1.rect[1] - 30.0).abs() < 0.05, "hdr-1 kisses hdr-0 bottom: {:?}", h1.rect);

    // 12pt deeper (offset = 19992): hdr-1 smoothly pushes hdr-0 up to y=-12, flush against hdr-1 at y=18.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 19992.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h0 = find(&rt, "hdr-0");
    let h1 = find(&rt, "hdr-1");
    assert!((h0.rect[1] - (-12.0)).abs() < 0.05, "hdr-0 pushed up smoothly: {:?}", h0.rect);
    assert!((h1.rect[1] - 18.0).abs() < 0.05, "hdr-1 directly underneath hdr-0: {:?}", h1.rect);

    // At offset = 20010, hdr-1 reaches y=0 and takes over while hdr-0 is pushed completely off-top.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 20010.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h1 = find(&rt, "hdr-1");
    assert!((h1.rect[1] - 0.0).abs() < 0.05, "hdr-1 takes over at top: {:?}", h1.rect);

    // Far into section 1 (offset = 25000): hdr-0 is unmounted, hdr-1 stays pinned at y=0.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 25000.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(find_opt(&rt, "hdr-0").is_none(), "hdr-0 unmounts once well into section 1");
    let h1 = find(&rt, "hdr-1");
    assert_eq!(h1.rect, [0.0, 0.0, 300.0, 30.0], "hdr-1 stays pinned deep in section 1");

    // Scroll back UP into the push-back transition (offset = 19992): hdr-0 re-mounts and slides back in!
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 19992.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h0 = find(&rt, "hdr-0");
    let h1 = find(&rt, "hdr-1");
    assert!((h0.rect[1] - (-12.0)).abs() < 0.05, "hdr-0 slides back in when scrolling up: {:?}", h0.rect);
    assert!((h1.rect[1] - 18.0).abs() < 0.05, "hdr-1 backs down below hdr-0: {:?}", h1.rect);

    // Scroll back into section 0 middle (offset = 5000) and all the way back to top (offset = 0).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 5000.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert_eq!(find(&rt, "hdr-0").rect, [0.0, 0.0, 300.0, 30.0]);

    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 0.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h0 = find(&rt, "hdr-0");
    assert_eq!(h0.rect, [0.0, 0.0, 300.0, 30.0]);
    assert_eq!(h0.stuck, 0.0, "back at natural position with zero shift");
}

#[test]
fn pinned_virtual_header_hit_tests_and_paints_above_scrolled_rows() {
    let mut rt = Runtime::new(GroupedState::default(), grouped_view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Scroll far into section 0 (offset = 5000) so hdr-0 is pinned out-of-window over item-249/item-250.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 5000.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}

    // Click the button inside the pinned header (at y=12, directly over scrolled items).
    rt.pointer_down(20.0, 12.0);
    rt.pointer_up(20.0, 12.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.hits, vec!["hdr-0-btn"], "button inside pinned header wins hit test");

    // Click the pinned header body (x=200, y=15, directly over scrolled items).
    rt.pointer_down(200.0, 15.0);
    rt.pointer_up(200.0, 15.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.hits, vec!["hdr-0-btn", "hdr-0"], "pinned header body wins over scrolled row below");

    // Click below the pinned header (y=50): hits the scrolled item beneath.
    rt.pointer_down(200.0, 50.0);
    rt.pointer_up(200.0, 50.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.hits.len(), 3);
    assert!(
        rt.state.hits[2].starts_with("item-"),
        "clicking below pinned header hits scrolled item: {:?}",
        rt.state.hits
    );

    // Verify paint layering: the pinned header and its button rect must appear AFTER
    // every visible scrolled item rect in `rt.instances`.
    let last_item_idx = rt
        .instances
        .iter()
        .rposition(|inst| {
            inst.fill[3] > 0.5
                && (inst.rect[2] - 300.0).abs() < 0.5
                && (inst.rect[3] - 20.0).abs() < 0.5
        })
        .expect("visible scrolled item instances");
    let first_hdr_idx = rt
        .instances
        .iter()
        .position(|inst| {
            inst.fill[3] > 0.5
                && inst.rect[1].abs() < 0.5
                && (inst.rect[2] - 300.0).abs() < 0.5
                && (inst.rect[3] - 30.0).abs() < 0.5
        })
        .expect("pinned header background instance");
    let first_hdr_btn_idx = rt
        .instances
        .iter()
        .position(|inst| {
            inst.fill[3] > 0.5
                && inst.rect[1].abs() < 0.5
                && (inst.rect[2] - 60.0).abs() < 0.5
                && (inst.rect[3] - 24.0).abs() < 0.5
        })
        .expect("pinned header button instance");
    assert!(
        first_hdr_idx > last_item_idx && first_hdr_btn_idx > first_hdr_idx,
        "pinned header ({first_hdr_idx}) and button ({first_hdr_btn_idx}) must paint above scrolled rows ({last_item_idx})"
    );
}

#[test]
fn virtual_sticky_headers_respect_inset_padding_gap_banner_and_default_sticky() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        // 60pt banner above a virtual_rows list with px(12), pt(10), gap(4).
        // Header 0 explicitly sets sticky_top(8.0); header 1 omits sticky_top (defaults to 0.0).
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w(300.0)
                .h(200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col()
                        .w_full()
                        .child(el().key("banner").w_full().h(60.0))
                        .child(
                            col()
                                .key("list")
                                .w_full()
                                .px(12.0)
                                .pt(10.0)
                                .gap(4.0)
                                .growth(GrowthSpec::default())
                                .virtual_rows(
                                    200,
                                    20.0,
                                    |_: &(), i| {
                                        if i == 0 {
                                            "hdr-0".into()
                                        } else if i == 100 {
                                            "hdr-1".into()
                                        } else {
                                            format!("r{i}").into()
                                        }
                                    },
                                    |_: &(), i| {
                                        if i == 0 {
                                            el().w_full().h(30.0).sticky_top(8.0)
                                        } else if i == 100 {
                                            // No explicit .sticky_top(..) — virtual_sticky_headers defaults it to 0.0.
                                            el().w_full().h(26.0)
                                        } else {
                                            el().w_full().h(20.0)
                                        }
                                    },
                                )
                                .virtual_sticky_headers([100, 0, 100, 9999])
                                .virtual_overscan(0.25, 0.1),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // At offset 0, hdr-0 sits at banner(60) + pad_top(10) = 70, x=12, width=276.
    let h0 = find(&rt, "hdr-0");
    assert_eq!(h0.rect, [12.0, 70.0, 276.0, 30.0]);
    assert_eq!(h0.stuck, 0.0);

    // Scroll deep into section 0 (offset = 1000): hdr-0 is pinned out-of-window at y=8, x=12, width=276.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1000.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(find_opt(&rt, "r1").is_none(), "r1 unmounted");
    let h0 = find(&rt, "hdr-0");
    assert_eq!(h0.rect, [12.0, 8.0, 276.0, 30.0], "pinned header keeps exact px(12) content width and inset 8");

    // Section 0 rows 0..100 span: hdr-0 (30) + 99 * (4 + 20) = 30 + 2376 = 2406.
    // With banner(60) + pad_top(10) = 70, section 0 ends at 2476, and hdr-1 starts at 2480 (after 4pt gap).
    // At offset = 2448, box_bottom = 2476 - 2448 = 28, so hdr-0 (h=30) is pushed to y = -2,
    // while hdr-1 sits at 2480 - 2448 = 32 (keeping the 4pt gap).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 2448.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    let h0 = find(&rt, "hdr-0");
    let h1 = find(&rt, "hdr-1");
    assert!((h0.rect[1] - (-2.0)).abs() < 0.05, "hdr-0 pushed up with 4pt gap preserved: {:?}", h0.rect);
    assert!((h1.rect[1] - 32.0).abs() < 0.05, "hdr-1 sits 4pt below hdr-0 bottom: {:?}", h1.rect);

    // Scroll deep into section 1 (offset = 3200): hdr-1 (no explicit sticky_top) defaults to y=0, x=12, w=276.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 3200.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(find_opt(&rt, "hdr-0").is_none());
    let h1 = find(&rt, "hdr-1");
    assert_eq!(h1.rect, [12.0, 0.0, 276.0, 26.0], "default sticky_top(0.0) pins hdr-1 cleanly");
}

#[test]
fn eager_virtualize_supports_virtual_sticky_headers_and_anchored_overlay() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut children = Vec::with_capacity(120);
        for i in 0..120 {
            if i == 0 {
                children.push(el().key("hdr-0").w_full().h(30.0).sticky_top(0.0));
            } else if i == 60 {
                children.push(el().key("hdr-1").w_full().h(30.0).sticky_top(0.0));
            } else {
                children.push(el().key(format!("row-{i}")).w_full().h(20.0));
            }
        }
        col()
            .w_full()
            .h_full()
            .child(
                col()
                    .key("scroll")
                    .w(300.0)
                    .h(200.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col()
                            .key("list")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtualize(20.0)
                            .virtual_sticky_headers([0, 60])
                            .virtual_overscan(0.25, 0.1)
                            .children(children),
                    ),
            )
            .child(
                el().key("tip")
                    .size(80.0, 20.0)
                    .anchored("hdr-0", Side::Bottom, Align::Start, 4.0),
            )
    }

    let mut rt = Runtime::new((), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Scroll far into section 0 (offset = 600): row-1 unmounted, hdr-0 pinned at y=0, tip follows hdr-0 at y=34.
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 600.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!(find_opt(&rt, "row-1").is_none());
    assert_eq!(find(&rt, "hdr-0").rect, [0.0, 0.0, 300.0, 30.0]);
    let tip = find(&rt, "tip");
    assert!((tip.rect[1] - 34.0).abs() < 0.05, "anchored overlay tracks pinned header: {:?}", tip.rect);

    // Push-out at section 1 (section 0 ends at 30 + 59*20 = 1210; at offset = 1190, hdr-0 sits at y = -10).
    rt.update(|_, tx| tx.scroll_to_instant("scroll", 0.0, 1190.0));
    rt.frame(1.0 / 120.0);
    while rt.frame(1.0 / 120.0) {}
    assert!((find(&rt, "hdr-0").rect[1] - (-10.0)).abs() < 0.05);
    assert!((find(&rt, "hdr-1").rect[1] - 20.0).abs() < 0.05);
    let tip = find(&rt, "tip");
    assert!((tip.rect[1] - 24.0).abs() < 0.05, "anchored overlay follows pushed-out header: {:?}", tip.rect);
}
