use std::cell::Cell;

use super::*;
use crate::text::{Icon, IconSource, OwnedIcon};
use crate::{Color, Cx, El, Env, LargeContentSpec, Runtime, ScrollSpec, TouchPhase, col, el, icon, memo, row, text};

static HOME_ICON: Icon = Icon {
    name: "test-home",
    view: 24.0,
    body: r#"<path d="M3 10L12 3L21 10V20H3Z" fill="currentColor"/>"#,
};

static SEARCH_ICON: Icon = Icon {
    name: "test-search",
    view: 24.0,
    body: r#"<circle cx="11" cy="11" r="6" fill="none" stroke="currentColor" stroke-width="2"/>"#,
};

#[test]
fn el_and_node_sizes_unchanged_and_cold_allocation_discipline() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 B");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
        assert!(std::mem::size_of::<crate::el::ElCold>() <= 160);
        assert!(std::mem::size_of::<crate::runtime::types::NodeCold>() <= 160);
    }

    let plain = el().size(48.0, 48.0);
    assert!(plain.cold.is_empty());
    assert!(plain.large_content_ref().is_none());

    // Setting an empty title with no icon on an unset element allocates nothing.
    let empty_lc = el().size(48.0, 48.0).large_content("", None);
    assert!(empty_lc.cold.is_empty());
    assert!(empty_lc.large_content_ref().is_none());

    // Setting a title/icon allocates ElRare only for that element, and clearing restores None.
    let with_lc = el()
        .size(48.0, 48.0)
        .large_content("Home", Some(IconSource::from(&HOME_ICON)));
    let spec = with_lc.large_content_ref().expect("large_content set");
    assert_eq!(spec.title(), Some("Home"));
    assert_eq!(spec.icon(), Some(&IconSource::from(&HOME_ICON)));
    assert!(!spec.is_empty());

    let cleared = with_lc.large_content("", None);
    assert!(cleared.large_content_ref().is_none());

    let static_spec = LargeContentSpec::from_static("Search", Some(IconSource::from(&SEARCH_ICON)));
    assert_eq!(static_spec.title(), Some("Search"));
    assert_eq!(static_spec.icon(), Some(&IconSource::from(&SEARCH_ICON)));
    assert!(LargeContentSpec::from_static("", None).is_empty());
}

#[test]
fn hit_test_resolves_deepest_large_content_and_respects_occlusion_and_modals() {
    #[derive(Default)]
    struct S {
        show_popover: bool,
        show_modal: bool,
        show_transparent_overlay: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col()
            .key("root")
            .size(300.0, 200.0)
            .child(
                row()
                    .key("tab-bar")
                    .size(300.0, 56.0)
                    .child(
                        col()
                            .key("tab-home")
                            .size(100.0, 56.0)
                            .large_content("Home", Some(IconSource::from(&HOME_ICON)))
                            .child(icon(&HOME_ICON, 20.0).key("home-icon"))
                            .child(text("Home").key("home-text")),
                    )
                    .child(
                        col()
                            .key("tab-nested")
                            .size(100.0, 56.0)
                            .large_content("Outer", None)
                            .child(
                                el().key("tab-inner")
                                    .size(40.0, 40.0)
                                    .large_content("Inner", Some(IconSource::from(&SEARCH_ICON))),
                            ),
                    )
                    .child(
                        el().key("tab-inert")
                            .size(50.0, 56.0)
                            .inert()
                            .large_content("Inert", None),
                    )
                    .child(
                        el().key("tab-hidden")
                            .size(50.0, 56.0)
                            .opacity(0.0)
                            .large_content("Invisible", None),
                    ),
            );
        if s.show_transparent_overlay {
            root = root.child(
                el().key("transparent-pass")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)),
            );
        }
        if s.show_popover {
            root = root.child(
                el().key("opaque-popover")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .fill(Color { r: 0.1, g: 0.1, b: 0.1, a: 1.0 }),
            );
        }
        if s.show_modal {
            root = root.child(
                col()
                    .key("modal")
                    .pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0))
                    .modal(true, |_: &mut S| {})
                    .child(
                        el().key("modal-action")
                            .size(80.0, 44.0)
                            .large_content("Modal Action", None),
                    ),
            );
        }
        root
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 200.0), Env::new(true, 2.0));
    rt.frame(0.0);

    // Hitting child icon/text inside `tab-home` resolves `tab-home`.
    let home = rt.large_content_at(20.0, 10.0).expect("home tab hit");
    assert_eq!(home.key(), Some("tab-home"));
    assert_eq!(home.title(), Some("Home"));
    assert_eq!(home.icon(), Some(&IconSource::from(&HOME_ICON)));

    // Nested large_content resolves deepest (`tab-inner`), while area outside inner resolves `tab-nested`.
    let inner = rt.large_content_at(115.0, 15.0).expect("inner hit");
    assert_eq!(inner.key(), Some("tab-inner"));
    assert_eq!(inner.title(), Some("Inner"));
    assert_eq!(inner.icon(), Some(&IconSource::from(&SEARCH_ICON)));

    let outer = rt.large_content_at(180.0, 45.0).expect("outer hit");
    assert_eq!(outer.key(), Some("tab-nested"));
    assert_eq!(outer.title(), Some("Outer"));
    assert_eq!(outer.icon(), None);

    // Inert, opacity-0, outside viewport, and non-finite coordinates all yield None.
    assert!(rt.large_content_at(225.0, 20.0).is_none());
    assert!(rt.large_content_at(275.0, 20.0).is_none());
    assert!(rt.large_content_at(20.0, 120.0).is_none());
    assert!(rt.large_content_at(-10.0, 10.0).is_none());
    assert!(rt.large_content_at(f32::NAN, 10.0).is_none());
    assert!(rt.large_content_at(10.0, f32::INFINITY).is_none());

    // A transparent non-interactive overlay wrapper does not occlude the bar below it.
    rt.update(|s, _| s.show_transparent_overlay = true);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.large_content_at(20.0, 10.0).as_ref().and_then(LargeContentItem::key),
        Some("tab-home")
    );

    // An opaque popover painted above the tab bar blocks hitting through to `tab-home`.
    rt.update(|s, _| s.show_popover = true);
    rt.frame(2.0 / 60.0);
    assert!(rt.large_content_at(20.0, 10.0).is_none());

    // Active modal blocks background items outside modal, while items inside the modal still hit.
    rt.update(|s, _| {
        s.show_popover = false;
        s.show_modal = true;
    });
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.large_content_at(20.0, 20.0).as_ref().and_then(LargeContentItem::key),
        Some("modal-action")
    );
    assert!(rt.large_content_at(180.0, 45.0).is_none());
}

#[test]
fn hit_test_respects_scroll_clip_and_window_zoom() {
    fn view(_: &(), cx: &mut Cx<()>) -> El {
        cx.zoom(2.0);
        col()
            .key("root")
            .size(200.0, 100.0)
            .child(
                col()
                    .key("scroller")
                    .size(100.0, 40.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        el().key("row-0")
                            .size(100.0, 40.0)
                            .large_content("First", None),
                    )
                    .child(
                        el().key("row-1")
                            .size(100.0, 40.0)
                            .large_content("Second", None),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // At zoom 2.0, view point (20, 20) corresponds to window point (40, 40).
    let first = rt.large_content_at_window(40.0, 40.0).expect("window hit");
    assert_eq!(first.key(), Some("row-0"));
    assert_eq!(first.title(), Some("First"));

    // Below the 40pt scrollport clip (window y = 120 -> view y = 60), `row-1` is clipped out.
    assert!(rt.large_content_at_window(40.0, 120.0).is_none());

    // Scroll down 40pt so `row-1` enters the visible scrollport.
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 40.0));
    rt.frame(1.0 / 60.0);
    let second = rt.large_content_at_window(40.0, 40.0).expect("scrolled hit");
    assert_eq!(second.key(), Some("row-1"));
    assert_eq!(second.title(), Some("Second"));
}

#[test]
fn did_end_on_item_activates_press_and_guards_disabled_readonly_and_stale() {
    #[derive(Default)]
    struct S {
        home_presses: u32,
        last_touch_tap: bool,
        last_had_point: bool,
        nested_presses: u32,
        disabled_presses: u32,
        outer_presses: u32,
        show_home: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut bar = row().key("bar").size(320.0, 56.0);
        if s.show_home {
            bar = bar.child(
                el().key("home")
                    .size(80.0, 56.0)
                    .large_content("Home", Some(IconSource::from(&HOME_ICON)))
                    .on_press(|s: &mut S, tx: &mut crate::Tx| {
                        s.home_presses += 1;
                        s.last_touch_tap = tx.touch_tap();
                        s.last_had_point = tx.press_point().is_some();
                    }),
            );
        }
        bar = bar
            .child(
                el().key("nested-btn")
                    .size(80.0, 56.0)
                    .on_press(|s: &mut S| s.nested_presses += 1)
                    .child(
                        el().key("nested-icon")
                            .size(40.0, 40.0)
                            .large_content("Nested", Some(IconSource::from(&SEARCH_ICON))),
                    ),
            )
            .child(
                el().key("outer-wrap")
                    .size(80.0, 56.0)
                    .on_press(|s: &mut S| s.outer_presses += 1)
                    .child(
                        el().key("disabled-btn")
                            .size(80.0, 56.0)
                            .disabled(true)
                            .large_content("Disabled", None)
                            .on_press(|s: &mut S| s.disabled_presses += 1),
                    ),
            )
            .child(
                el().key("readonly")
                    .size(80.0, 56.0)
                    .large_content("Status", None),
            );
        col().key("root").size(320.0, 100.0).child(bar)
    }

    let mut rt = Runtime::new(
        S { show_home: true, ..S::default() },
        view,
        (320.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Holding touch then ending Large Content Viewer activates press once (no double press).
    rt.touch(1, TouchPhase::Started, 30.0, 28.0, 0.0);
    let home_item = rt.large_content_at(30.0, 28.0).expect("home item");
    assert!(rt.activate_large_content_item(&home_item, Some((30.0, 28.0))));
    rt.touch(1, TouchPhase::Ended, 30.0, 28.0, 0.5);
    rt.frame(0.6);
    assert_eq!(rt.state.home_presses, 1, "must fire exactly once");
    assert!(rt.state.last_touch_tap);
    assert!(rt.state.last_had_point);

    // 2. Child with large_content bubbles activation to enclosing enabled pressable button.
    let nested_item = rt.large_content_at(95.0, 20.0).expect("nested item");
    assert_eq!(nested_item.key(), Some("nested-icon"));
    assert!(rt.activate_large_content_node_window(nested_item.node_id(), (95.0, 20.0)));
    rt.frame(0.7);
    assert_eq!(rt.state.nested_presses, 1);

    // 3. Disabled button still exposes HUD metadata, but refuses activation (and never triggers outer).
    let disabled_item = rt.large_content_at(190.0, 28.0).expect("disabled item inspectable");
    assert_eq!(disabled_item.key(), Some("disabled-btn"));
    assert!(!rt.activate_large_content_item(&disabled_item, Some((190.0, 28.0))));
    rt.frame(0.8);
    assert_eq!(rt.state.disabled_presses, 0);
    assert_eq!(rt.state.outer_presses, 0);

    // 4. Read-only large_content element with no press handler cleanly returns false.
    let ro_item = rt.large_content_at(270.0, 28.0).expect("read-only item");
    assert_eq!(ro_item.key(), Some("readonly"));
    assert!(!rt.activate_large_content_item(&ro_item, Some((270.0, 28.0))));

    // 5. Removing the element invalidates stale LargeContentItem handles cleanly.
    rt.update(|s, _| s.show_home = false);
    rt.frame(0.9);
    assert!(!rt.activate_large_content_item(&home_item, Some((30.0, 28.0))));
    rt.frame(1.0);
    assert_eq!(rt.state.home_presses, 1);
}

#[test]
fn memo_reuse_and_keep_epoch_diff_parity_for_large_content() {
    let dyn_icon = OwnedIcon::from_restricted_svg(
        "dyn-star",
        r#"<svg viewBox="0 0 16 16"><circle cx="8" cy="8" r="5" fill="currentColor"/></svg>"#,
    )
    .expect("valid dynamic icon");

    #[derive(Clone)]
    struct S {
        tick: u32,
        title: &'static str,
        icon: Option<IconSource>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        // Memo has a constant key so attaching `.large_content(...)` on the memo root tests
        // `same_el_rare` memo-reuse invalidation as well as `keep_epoch` diffing.
        let mut item = memo("lc-memo", 1u32, || el().size(80.0, 44.0));
        item = item.large_content(s.title, s.icon.clone());
        col()
            .key("root")
            .size(160.0, 100.0)
            .child(item)
            .child(text(format!("t{}", s.tick)).key("tick"))
    }

    let mut rt = Runtime::new(
        S {
            tick: 0,
            title: "Home",
            icon: Some(IconSource::from(&HOME_ICON)),
        },
        view,
        (160.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let node_epoch = |rt: &Runtime<S>| -> u32 {
        rt.core()
            .tree
            .nodes
            .iter()
            .find(|n| n.key.as_deref() == Some("lc-memo"))
            .expect("lc-memo node")
            .epoch()
    };

    let initial_epoch = node_epoch(&rt);
    let initial = rt.large_content_at(20.0, 20.0).expect("initial hit");
    assert_eq!(initial.title(), Some("Home"));
    assert_eq!(initial.icon(), Some(&IconSource::from(&HOME_ICON)));

    // Unrelated tick rebuild preserves paint epoch and large_content spec.
    rt.update(|s, _| s.tick += 1);
    rt.frame(1.0 / 60.0);
    assert_eq!(node_epoch(&rt), initial_epoch, "unchanged large_content must keep epoch");
    assert_eq!(rt.large_content_at(20.0, 20.0).as_ref().and_then(LargeContentItem::title), Some("Home"));

    // Changing title invalidates memo reuse and updates epoch + hit result.
    rt.update(|s, _| s.title = "Inbox");
    rt.frame(2.0 / 60.0);
    let epoch_after_title = node_epoch(&rt);
    assert_ne!(epoch_after_title, initial_epoch, "title change must advance epoch");
    assert_eq!(rt.large_content_at(20.0, 20.0).as_ref().and_then(LargeContentItem::title), Some("Inbox"));

    // Changing icon (static -> dynamic OwnedIcon) invalidates memo reuse and updates epoch + icon.
    rt.update(|s, _| s.icon = Some(IconSource::from(dyn_icon.clone())));
    rt.frame(3.0 / 60.0);
    let epoch_after_icon = node_epoch(&rt);
    assert_ne!(epoch_after_icon, epoch_after_title, "icon change must advance epoch");
    assert_eq!(
        rt.large_content_at(20.0, 20.0).as_ref().and_then(LargeContentItem::icon),
        Some(&IconSource::from(dyn_icon))
    );

    // Clearing large_content removes it from hit-testing and advances epoch.
    rt.update(|s, _| {
        s.title = "";
        s.icon = None;
    });
    rt.frame(4.0 / 60.0);
    assert_ne!(node_epoch(&rt), epoch_after_icon, "clearing large_content must advance epoch");
    assert!(rt.large_content_at(20.0, 20.0).is_none());
}

#[test]
fn cx_large_content_viewer_enabled_defaults_false_rebuilds_memos_and_noop_on_normal_click() {
    struct S {
        views: Cell<u32>,
        seen: Cell<bool>,
        memo_builds: Cell<u32>,
        clicks: u32,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.views.set(s.views.get() + 1);
        let enabled = cx.large_content_viewer_enabled();
        s.seen.set(enabled);
        let badge = memo("lcv-badge", 0u32, || {
            s.memo_builds.set(s.memo_builds.get() + 1);
            text(if enabled { "LCV-ON" } else { "LCV-OFF" })
        });
        col()
            .key("root")
            .size(160.0, 80.0)
            .child(
                el().key("btn")
                    .size(100.0, 44.0)
                    .large_content("Settings", None)
                    .on_press(|s: &mut S| s.clicks += 1)
                    .child(badge),
            )
    }

    let mut rt = Runtime::new(
        S {
            views: Cell::new(0),
            seen: Cell::new(true),
            memo_builds: Cell::new(0),
            clicks: 0,
        },
        view,
        (160.0, 80.0),
        Env::new(true, 1.0),
    );
    assert!(!rt.large_content_viewer_enabled());
    rt.frame(0.0);
    assert!(!rt.state.seen.get());
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.memo_builds.get(), 1);

    // Setting the same value (`false`) is a no-op.
    assert!(!rt.core_mut().set_large_content_viewer_enabled(false));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.views.get(), 1);
    assert_eq!(rt.state.memo_builds.get(), 1);

    // Enabling marks the runtime dirty, updates Cx, and invalidates memos.
    rt.set_large_content_viewer_enabled(true);
    assert!(rt.large_content_viewer_enabled());
    rt.frame(2.0 / 60.0);
    assert!(rt.state.seen.get());
    assert_eq!(rt.state.memo_builds.get(), 2);

    // Disabling rebuilds again and restores false.
    rt.set_large_content_viewer_enabled(false);
    assert!(!rt.large_content_viewer_enabled());
    rt.frame(3.0 / 60.0);
    assert!(!rt.state.seen.get());
    assert_eq!(rt.state.memo_builds.get(), 3);

    // Normal desktop/non-iOS click on an element with `large_content` works as a clean no-op.
    rt.pointer_down(20.0, 20.0);
    rt.pointer_up(20.0, 20.0);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.clicks, 1);
}