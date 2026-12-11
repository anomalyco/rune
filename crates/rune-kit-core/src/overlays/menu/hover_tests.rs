use std::cell::Cell;
use std::rc::Rc;

use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, col, row};

use crate::{Button, Kit, Menu, MenuEntry, MenuItem, root};

struct HoverState {
    menu_open: bool,
    export_open: bool,
    builds: Rc<Cell<usize>>,
}

fn menu_view(s: &HoverState, _: &mut Cx<HoverState>) -> El {
    s.builds.set(s.builds.get() + 1);
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let sub = vec![
        MenuEntry::item(MenuItem::new("PDF").key("pdf")),
        MenuEntry::item(MenuItem::new("PNG").key("png")),
    ];
    let mut menu = Menu::new("file")
        .trigger(Button::new("File").build(&k))
        .item(MenuItem::new("Row 0").key("r0"))
        .item(
            MenuItem::new("Export")
                .key("export")
                .submenu(sub, s.export_open)
                .on_submenu(|s: &mut HoverState, open| s.export_open = open),
        )
        .item(MenuItem::new("Locked").key("locked").disabled(true));
    for i in 1..8 {
        menu = menu.item(MenuItem::new(format!("Row {i}")).key(format!("r{i}")));
    }
    let trigger = menu.open(s.menu_open).on_close(|s: &mut HoverState| s.menu_open = false).build(&k, &mut layer);
    root(col().w_full().h_full().child(row().w_full().child(trigger)), layer)
}

fn mount() -> Runtime<HoverState> {
    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        HoverState { menu_open: true, export_open: false, builds },
        menu_view,
        (800.0, 480.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn center<S>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .target;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn dwell<S>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn press<S>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    dwell(rt, 3);
}

fn focused<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

#[test]
fn submenu_row_hover_uses_live_only_when_no_submenu_changes() {
    let mut rt = mount();
    rt.check_live_only(false);

    // Dwelling past SUBMENU_HOVER_DELAY on plain sibling rows when no submenu is open must skip
    // full-view commits via tx.live_only().
    for key in ["r0", "r1", "r2", "r3"] {
        let (x, y) = center(&rt, key);
        rt.pointer_move(x, y);
        rt.frame(0.0);
        let (b, skips) = (rt.state.builds.get(), rt.live_only_events());
        dwell(&mut rt, 20);
        assert_eq!(rt.state.builds.get(), b, "{key} dwell must not commit the view");
        assert_eq!(rt.live_only_events(), skips + 1, "{key} dwell must call tx.live_only()");
        assert!(!rt.state.export_open);
    }

    // Dwelling on and leaving a disabled sibling (no focus_highlight) must do zero view commits.
    let (lx, ly) = center(&rt, "locked");
    rt.pointer_move(lx, ly);
    rt.frame(0.0);
    let (b, skips) = (rt.state.builds.get(), rt.live_only_events());
    dwell(&mut rt, 20);
    assert_eq!(rt.state.builds.get(), b, "disabled row dwell must not commit");
    assert_eq!(rt.live_only_events(), skips + 1, "disabled row dwell must call tx.live_only()");

    let (b, skips) = (rt.state.builds.get(), rt.live_only_events());
    rt.pointer_move(700.0, 400.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.builds.get(), b, "hover leave must not commit");
    assert_eq!(rt.live_only_events(), skips + 1, "hover leave must call tx.live_only()");

    // Dwelling on the closed submenu trigger still opens its submenu after the hover delay.
    let (ex, ey) = center(&rt, "export");
    rt.pointer_move(ex, ey);
    rt.frame(0.05);
    assert!(!rt.state.export_open, "brief pass must not open submenu");
    dwell(&mut rt, 20);
    assert!(rt.state.export_open, "resting on submenu trigger must open it");

    // Moving into the open submenu calls tx.live_only() for the parent row leave and keeps it open.
    let (px, py) = center(&rt, "pdf");
    let skips = rt.live_only_events();
    rt.pointer_move(px, py);
    rt.frame(0.0);
    assert!(rt.live_only_events() > skips, "leaving open submenu row must call tx.live_only()");
    assert!(rt.state.export_open);

    // Dwelling again on the already-open submenu trigger must skip committing via tx.live_only().
    rt.pointer_move(ex, ey);
    rt.frame(0.0);
    let (b, skips) = (rt.state.builds.get(), rt.live_only_events());
    dwell(&mut rt, 20);
    assert_eq!(rt.state.builds.get(), b, "re-dwelling on open submenu row must not commit");
    assert_eq!(rt.live_only_events(), skips + 1);
    assert!(rt.state.export_open);

    // Dwelling on a sibling row still closes the open submenu.
    let (r1x, r1y) = center(&rt, "r1");
    rt.pointer_move(r1x, r1y);
    dwell(&mut rt, 20);
    assert!(!rt.state.export_open, "resting on sibling must close open submenu");

    // Dwelling on a disabled sibling row also closes an open submenu.
    rt.update(|s, _| s.export_open = true);
    rt.frame(0.0);
    rt.pointer_move(lx, ly);
    dwell(&mut rt, 20);
    assert!(!rt.state.export_open, "resting on disabled sibling must close open submenu");
}

#[test]
fn submenu_hover_live_only_emits_zero_stale_view_warnings() {
    let mut rt = mount();
    for key in ["r0", "locked", "r4"] {
        let (x, y) = center(&rt, key);
        rt.pointer_move(x, y);
        dwell(&mut rt, 24);
    }
    rt.pointer_move(700.0, 400.0);
    dwell(&mut rt, 4);
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn keyboard_submenu_navigation_stays_open_while_pointer_rests_on_sibling() {
    let mut rt = mount();
    let (x, y) = center(&rt, "r0");
    rt.pointer_move(x, y);
    dwell(&mut rt, 20);
    assert_eq!(focused(&rt).as_deref(), Some("r0"));

    press(&mut rt, Key::Down);
    assert_eq!(focused(&rt).as_deref(), Some("export"));
    press(&mut rt, Key::Right);
    assert!(rt.state.export_open);
    assert_eq!(focused(&rt).as_deref(), Some("pdf"));

    // Pointer was already resting on r0 before the submenu opened by keyboard: must not spuriously
    // close the submenu after another hover delay.
    dwell(&mut rt, 24);
    assert!(rt.state.export_open, "stationary pointer on sibling must not close keyboard submenu");

    press(&mut rt, Key::Left);
    assert!(!rt.state.export_open);
    assert_eq!(focused(&rt).as_deref(), Some("export"));
}

/// A submenu row's highlight lands at once when the pointer arrives and stays lit, on every
/// frame, as its submenu opens: the open row's fill must not restart from transparent and fade
/// back in under a pointer that never left it.
#[test]
fn submenu_row_highlight_holds_steady_as_its_submenu_opens() {
    let mut rt = mount();
    let lit = |rt: &Runtime<HoverState>| {
        let row = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("export") && !e.exiting).expect("export row");
        row.effective_fill.map_or(0.0, |c| c.a)
    };
    let (x, y) = center(&rt, "export");
    rt.pointer_move(x, y);
    rt.frame(1.0 / 60.0);
    let on = lit(&rt);
    assert!(on > 0.0, "the row lights as the pointer arrives");
    for frame in 0..40 {
        rt.frame(1.0 / 60.0);
        let a = lit(&rt);
        assert!((a - on).abs() < 1e-3, "frame {frame}: the row's highlight went from {on} to {a} (submenu open: {})", rt.state.export_open);
    }
    assert!(rt.state.export_open, "resting on the row opens its submenu");
}