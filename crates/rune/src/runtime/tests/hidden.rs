//! `El::hidden(bool)` / `El::set_hidden`: `Display::None` layout removal with retained mounted
//! state (scroll offsets, memo caches, virtual list measurements, text fields) and exclusion from
//! paint, loops, hit-testing, focus/Tab order, modals, AccessKit, web a11y mirror, and HTML export.

#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use crate::el::{GrowthSpec, ScrollSpec, row};
use crate::memo::memo;
use crate::{Color, Cycle, Key, KeyEvent, Mods, Spring, TextEdit, text, text_input};

fn scroll_state<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a ScrollState {
    let n = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some(key)).expect("scroll node");
    rt.scroll.scrolls.get(&n.id).expect("scroll state")
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn has_ak_key<S>(rt: &Runtime<S>, key: &str) -> bool {
    rt.accessibility_tree().nodes.iter().any(|(_, n)| n.author_id() == Some(key))
}

#[test]
fn size_invariants_hold_with_hidden() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
        assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    }
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx must remain <= 400 bytes, got {}",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn hidden_panel_takes_zero_layout_space_reflows_siblings_and_restores_grid() {
    struct State {
        hide_panel: bool,
        hide_grid: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut grid_box = el()
            .key("grid")
            .hidden(s.hide_grid)
            .equal_columns(2)
            .w(200.0)
            .child(el().key("g0").h(20.0))
            .child(el().key("g1").h(20.0));
        // Exercise in-place set_hidden(false) preserving Display::Grid.
        if !s.hide_grid {
            grid_box.set_hidden(false);
        }
        col()
            .w(300.0)
            .h(200.0)
            .child(
                row()
                    .key("bar")
                    .w(300.0)
                    .h(40.0)
                    .gap(16.0)
                    .child(el().key("left").w(80.0).h(40.0))
                    .child(el().key("panel").w(100.0).h(40.0).hidden(s.hide_panel))
                    .child(el().key("right").w(60.0).h(40.0)),
            )
            .child(grid_box)
    }

    let mut rt = Runtime::new(
        State { hide_panel: false, hide_grid: false },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Visible: left [0..80], gap 16, panel [96..196], gap 16, right [212..272].
    assert_eq!(rt.presented("panel").unwrap().0, [96.0, 0.0, 100.0, 40.0]);
    assert_eq!(rt.presented("right").unwrap().0, [212.0, 0.0, 60.0, 40.0]);
    assert_eq!(rt.presented("g0").unwrap().0[2], 100.0);
    assert_eq!(rt.presented("g1").unwrap().0[0], 100.0);

    // Hide both panel and grid: zero space, sibling reflows with single gap (80 + 16 = 96).
    rt.update(|s, tx| {
        tx.instant();
        s.hide_panel = true;
        s.hide_grid = true;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("panel").unwrap().0, [0.0, 0.0, 0.0, 0.0]);
    assert_eq!(rt.presented("right").unwrap().0, [96.0, 0.0, 60.0, 40.0]);
    assert_eq!(rt.presented("grid").unwrap().0, [0.0, 0.0, 0.0, 0.0]);

    // Un-hide: panel and grid layout restore completely (Display::Grid preserved).
    rt.update(|s, tx| {
        tx.instant();
        s.hide_panel = false;
        s.hide_grid = false;
    });
    rt.frame(0.0);
    assert_eq!(rt.presented("panel").unwrap().0, [96.0, 0.0, 100.0, 40.0]);
    assert_eq!(rt.presented("right").unwrap().0, [212.0, 0.0, 60.0, 40.0]);
    assert_eq!(rt.presented("g0").unwrap().0[2], 100.0);
    assert_eq!(rt.presented("g1").unwrap().0[0], 100.0);
}

#[test]
fn hidden_scrollable_list_preserves_scroll_offsets_and_halts_momentum() {
    struct State {
        hidden: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = col().w(600.0).children(
            (0..30).map(|i| el().key(format!("r{i}")).w(600.0).h(40.0)),
        );
        col().size(200.0, 200.0).child(
            col()
                .key("panel")
                .size(200.0, 200.0)
                .hidden(s.hidden)
                .child(
                    col()
                        .key("vp")
                        .size(200.0, 200.0)
                        .scroll_xy()
                        .child(rows),
                ),
        )
    }

    let mut rt = Runtime::new(State { hidden: false }, view, (200.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("vp", 90.0, 240.0));
    rt.frame(0.0);
    assert!((scroll_state(&rt, "vp").offset - 240.0).abs() < 1e-3);
    assert!((scroll_state(&rt, "vp").x.offset - 90.0).abs() < 1e-3);

    // Start a smooth glide right before hiding; hiding must halt it without resetting offsets.
    rt.update(|_, tx| tx.scroll_to_with("vp", 90.0, 400.0, Spring::new(0.4, 0.0)));
    rt.frame(1.0 / 60.0);
    let saved_y = scroll_state(&rt, "vp").offset;
    let saved_x = scroll_state(&rt, "vp").x.offset;
    assert!(saved_y >= 240.0);

    rt.update(|s, _| s.hidden = true);
    for _ in 0..5 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        (scroll_state(&rt, "vp").offset - saved_y).abs() < 1e-3,
        "vertical scroll offset must survive while hidden"
    );
    assert!(
        (scroll_state(&rt, "vp").x.offset - saved_x).abs() < 1e-3,
        "horizontal scroll offset must survive while hidden"
    );
    assert!(!scroll_state(&rt, "vp").moving(), "momentum/glide must halt while hidden");

    // Un-hiding keeps the exact scroll offsets.
    rt.update(|s, _| s.hidden = false);
    rt.frame(0.0);
    assert!(
        (scroll_state(&rt, "vp").offset - saved_y).abs() < 1e-3,
        "vertical scroll offset must restore on un-hide"
    );
    assert!(
        (scroll_state(&rt, "vp").x.offset - saved_x).abs() < 1e-3,
        "horizontal scroll offset must restore on un-hide"
    );
}

#[test]
fn hidden_preserves_memo_caches_and_virtual_list_measurements() {
    struct State {
        hidden: bool,
        tick: u32,
        builds: Rc<Cell<u32>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let builds = Rc::clone(&s.builds);
        let panel_body = memo("memo-body", 1u32, move || {
            builds.set(builds.get() + 1);
            col()
                .key("inner")
                .w(200.0)
                .h(40.0)
                .child(text("Cached content"))
        });
        let vlist = col()
            .key("vlist")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(2.0, 1.75)
            .virtual_rows(
                80,
                30.0,
                |_: &State, i| Cow::Owned(format!("vr-{i}")),
                |_: &State, i| el().w_full().h(36.0).child(text(format!("Row {i}"))),
            );
        col()
            .size(240.0, 240.0)
            .child(text(format!("tick {}", s.tick)).key("tick"))
            .child(
                col()
                    .key("panel")
                    .size(200.0, 200.0)
                    .hidden(s.hidden)
                    .child(panel_body)
                    .child(
                        col()
                            .key("vscroll")
                            .size(200.0, 160.0)
                            .scroll(ScrollSpec { stick_bottom: false })
                            .child(vlist),
                    ),
            )
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State { hidden: false, tick: 0, builds: Rc::clone(&builds) },
        view,
        (240.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    // Settle Frame-0 deferred overscan so rows above the target offset are measured before scrolling.
    while rt.frame(1.0 / 60.0) {}
    assert_eq!(builds.get(), 1, "memo builds once initially");

    // Scroll the virtual list and verify real measured viewport and row heights.
    rt.update(|_, tx| tx.scroll_to_instant("vscroll", 0.0, 420.0));
    rt.frame(0.0);
    let saved_offset = scroll_state(&rt, "vscroll").offset;
    assert!((saved_offset - 420.0).abs() < 1e-3);
    let vlist_path = rt
        .tree
        .walk_nodes()
        .map(|(_, n)| n)
        .find(|n| n.key.as_deref() == Some("vlist"))
        .unwrap()
        .path
        .to_string();
    let saved_vp = rt.commit.virtuals[&vlist_path].viewport;
    assert!((saved_vp - 160.0).abs() < 1e-3);

    // Hide the panel, trigger unrelated commits while hidden, then un-hide.
    rt.update(|s, _| s.hidden = true);
    rt.frame(0.0);
    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(builds.get(), 1, "memo must not rebuild while hidden");
    assert!(
        (rt.commit.virtuals[&vlist_path].viewport - saved_vp).abs() < 1e-3,
        "hidden virtual list must not overwrite cached viewport with 0"
    );

    rt.update(|s, _| s.hidden = false);
    rt.frame(0.0);
    assert_eq!(builds.get(), 1, "memo must not cold-rebuild on hidden(true) -> hidden(false)");
    assert!(
        (scroll_state(&rt, "vscroll").offset - saved_offset).abs() < 1e-3,
        "virtual list scroll offset must survive hidden toggle"
    );
    assert!(
        (rt.commit.virtuals[&vlist_path].viewport - 160.0).abs() < 1e-3,
        "virtual list viewport must remain intact on reveal"
    );
}

#[test]
fn hidden_skips_paint_loops_hits_focus_and_accessibility_and_restores_snapped() {
    struct State {
        hidden: bool,
        hidden_clicks: u32,
        under_clicks: u32,
        edit: TextEdit,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let cycle = Cycle {
            period: 1.0,
            phase: 0.0,
            stops: &[(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)],
            still: 0.4,
            fps: 30.0,
        };
        col()
            .key("root")
            .size(300.0, 220.0)
            .motion(Spring::new(0.4, 0.0))
            .child(
                el().key("under")
                    .role("button")
                    .label("Under")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_press(|s: &mut State| s.under_clicks += 1),
            )
            .child(
                col()
                    .key("panel")
                    .size(120.0, 120.0)
                    .fill(Color::WHITE)
                    .hidden(s.hidden)
                    .child(
                        el().key("secret-btn")
                            .role("button")
                            .label("Secret")
                            .size(100.0, 30.0)
                            .fill(Color::BLACK)
                            .focusable(true)
                            .cycle(cycle)
                            .on_press(|s: &mut State| s.hidden_clicks += 1),
                    )
                    .child(
                        text_input(&s.edit, crate::tok::type_::BODY)
                            .key("secret-edit")
                            .label("Secret field")
                            .single_line()
                            .w(100.0)
                            .h(28.0)
                            .on_edit(|s: &mut State| &mut s.edit),
                    ),
            )
            .child(
                el().key("after")
                    .role("button")
                    .label("After")
                    .size(100.0, 40.0)
                    .focusable(true),
            )
    }

    let mut rt = Runtime::new(
        State {
            hidden: false,
            hidden_clicks: 0,
            under_clicks: 0,
            edit: TextEdit::new("draft"),
        },
        view,
        (300.0, 220.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Focus the text input inside the panel before hiding.
    rt.update(|_, tx| tx.focus("secret-edit", true));
    rt.frame(0.0);
    assert_eq!(focused_key(&rt).as_deref(), Some("secret-edit"));
    assert!(rt.state.edit.focused);
    assert!(!rt.instances.is_empty());
    assert!(rt.wake_deadline().is_some(), "visible cycle arms loop wake");
    assert!(has_ak_key(&rt, "secret-btn"));
    assert!(rt.web_a11y_items().iter().any(|it| it.text == "Secret"));
    assert!(rt.export_nodes().iter().any(|n| n.path.ends_with("panel")));

    // Hide the panel: zero paint instances, no loop wake, focus ejected,
    // excluded from hit-testing, Tab order, AccessKit, web a11y, HTML export.
    rt.update(|s, _| s.hidden = true);
    rt.frame(0.0);
    assert!(rt.instances.is_empty(), "hidden panel must emit zero paint instances");
    assert_eq!(rt.wake_deadline(), None, "hidden cycle must not arm loop wake");
    assert_eq!(focused_key(&rt), None, "focus inside hidden subtree must be blurred");
    assert!(!rt.state.edit.focused, "TextEdit::focused must clear when hidden");
    assert!(rt.try_click("secret-btn").is_err(), "hidden button cannot be clicked");
    assert_eq!(rt.state.hidden_clicks, 0);

    // Visible sibling stays clickable while panel is hidden.
    assert_eq!(rt.try_click("under"), Ok(()));
    assert_eq!(rt.state.under_clicks, 1);

    // Tab order skips hidden controls completely ("under" <-> "after").
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let first_tab = focused_key(&rt);
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let second_tab = focused_key(&rt);
    assert_ne!(first_tab.as_deref(), Some("secret-btn"));
    assert_ne!(first_tab.as_deref(), Some("secret-edit"));
    assert_ne!(second_tab.as_deref(), Some("secret-btn"));
    assert_ne!(second_tab.as_deref(), Some("secret-edit"));
    assert!(
        matches!(
            (first_tab.as_deref(), second_tab.as_deref()),
            (Some("under"), Some("after")) | (Some("after"), Some("under"))
        ),
        "Tab must cycle only visible controls, got {first_tab:?} -> {second_tab:?}"
    );

    // Omitted from AccessKit, web a11y mirror, and static HTML export.
    assert!(!has_ak_key(&rt, "secret-btn"), "hidden node omitted from AccessKit");
    assert!(!has_ak_key(&rt, "secret-edit"), "hidden field omitted from AccessKit");
    assert!(
        !rt.web_a11y_items().iter().any(|it| it.text == "Secret"),
        "hidden node omitted from web a11y mirror"
    );
    assert!(
        !rt.export_nodes().iter().any(|n| n.path.ends_with("panel")),
        "hidden subtree omitted from static HTML export"
    );

    // Un-hide: panel snaps straight to its restored rect (not springing from 0x0), while
    // visible sibling `after` still springs smoothly with `.motion(...)`.
    rt.update(|s, _| s.hidden = false);
    rt.frame(0.0);
    assert_eq!(
        rt.presented("panel").unwrap().0,
        [0.0, 40.0, 120.0, 120.0],
        "revealed panel must snap immediately to its restored rect instead of springing from 0x0"
    );
    assert!(
        rt.presented("after").unwrap().0[1] < 160.0,
        "visible sibling should still animate its reflow on reveal"
    );
    assert!(!rt.instances.is_empty(), "revealed panel paints immediately");
    assert!(rt.wake_deadline().is_some(), "revealed cycle resumes loop wake");
    assert!(has_ak_key(&rt, "secret-btn"), "revealed node returns to AccessKit");
    assert!(
        rt.web_a11y_items().iter().any(|it| it.text == "Secret"),
        "revealed node returns to web a11y mirror"
    );
    assert!(
        rt.export_nodes().iter().any(|n| n.path.ends_with("panel")),
        "revealed subtree returns to static HTML export"
    );
    assert_eq!(rt.state.edit.text, "draft", "TextEdit contents preserved across hide/show");

    // Settle sibling spring and confirm revealed button is interactive again.
    rt.frame(1.0);
    assert_eq!(rt.try_click("secret-btn"), Ok(()));
    assert_eq!(rt.state.hidden_clicks, 1);
}

#[test]
fn hidden_modal_does_not_trap_focus_or_block_clicks() {
    struct State {
        hidden: bool,
        bg_clicks: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 200.0)
            .child(
                el().key("bg")
                    .role("button")
                    .label("Background")
                    .size(100.0, 40.0)
                    .focusable(true)
                    .on_press(|s: &mut State| s.bg_clicks += 1),
            )
            .child(
                col()
                    .key("wrap")
                    .hidden(s.hidden)
                    .child(
                        el().key("dlg")
                            .size(120.0, 80.0)
                            .modal(false, |_: &mut State| {})
                            .child(el().key("dlg-btn").size(60.0, 30.0).focusable(true)),
                    ),
            )
    }

    let mut rt = Runtime::new(
        State { hidden: true, bg_clicks: 0 },
        view,
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rt.core().active_modal().is_none(), "hidden modal must not activate");
    assert_eq!(rt.try_click("bg"), Ok(()));
    assert_eq!(rt.state.bg_clicks, 1);
}

#[test]
fn hidden_clears_selection_and_suppresses_spurious_far_from_bottom_and_reveal() {
    struct State {
        hidden: bool,
        far_reports: Vec<bool>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let font = crate::TextStyle::new(14.0, 400.0);
        let mut rows = col().w(200.0);
        for i in 0..15 {
            rows = rows.child(el().key(format!("r{i}")).size(200.0, 40.0));
        }
        col().key("root").size(240.0, 320.0).child(
            col()
                .key("panel")
                .size(240.0, 320.0)
                .hidden(s.hidden)
                .child(
                    col()
                        .key("rows")
                        .selection_group(true)
                        .child(text("Selectable text").key("txt").font(font).w(200.0).selectable(true)),
                )
                .child(
                    col()
                        .key("vp")
                        .size(200.0, 200.0)
                        .scroll(ScrollSpec { stick_bottom: false })
                        .on_far_from_bottom(40.0, |s: &mut State, far| s.far_reports.push(far))
                        .child(rows),
                ),
        )
    }

    let txt_idx = |rt: &Runtime<State>| {
        rt.tree.find_slot(|n| n.key.as_deref() == Some("txt")).expect("text node")
    };

    let mut rt = Runtime::new(
        State { hidden: false, far_reports: Vec::new() },
        view,
        (240.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far_reports, vec![true], "initial top offset is far from bottom");

    // Scroll close enough to bottom that `max - offset` (100) <= viewport (200) -> far = false,
    // while still > `min` (40) so a zeroed hidden viewport height would spuriously flip far = true.
    rt.update(|_, tx| tx.scroll_to_instant("vp", 0.0, 300.0));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far_reports, vec![true, false]);
    assert!((scroll_state(&rt, "vp").max - 400.0).abs() < 1e-3);

    // Select text inside the subtree before hiding.
    rt.update(|_, tx| tx.select_all_text("rows"));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("Selectable text"));
    assert!(!rt.core().is_text_hidden(txt_idx(&rt)));

    // Hide the subtree: active selection clears, is_text_hidden reports true,
    // on_far_from_bottom does not fire spuriously, and scroll_into_view does not zero scroll.max.
    rt.update(|s, _| s.hidden = true);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.selected_text(), None, "hiding a subtree must clear active selection");
    assert!(rt.core().is_text_hidden(txt_idx(&rt)), "hidden text must report is_text_hidden");
    assert_eq!(
        rt.state.far_reports,
        vec![true, false],
        "hiding viewport must not fire spurious on_far_from_bottom(true)"
    );
    rt.update(|_, tx| tx.scroll_into_view("r0"));
    rt.frame(0.0);
    assert!(
        (scroll_state(&rt, "vp").max - 400.0).abs() < 1e-3,
        "scroll_into_view on hidden viewport must not overwrite scroll.max"
    );
    assert!(
        (scroll_state(&rt, "vp").offset - 300.0).abs() < 1e-3,
        "scroll_into_view on hidden viewport must not move saved offset"
    );

    // Un-hiding restores layout cleanly without spurious far_from_bottom transitions.
    rt.update(|s, _| s.hidden = false);
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.far_reports, vec![true, false]);
    assert!((scroll_state(&rt, "vp").offset - 300.0).abs() < 1e-3);
    assert!((scroll_state(&rt, "vp").max - 400.0).abs() < 1e-3);
}
