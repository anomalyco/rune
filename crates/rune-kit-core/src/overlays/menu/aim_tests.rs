use rune::{Cx, Direction, El, Env, Runtime, col, el, row};

use crate::{Button, Kit, Menu, MenuEntry, MenuItem, Placement, root};

struct AimState {
    menu_open: bool,
    export_open: bool,
    share_open: bool,
    right_edge: bool,
    rtl: bool,
    left_placement: bool,
}

impl Default for AimState {
    fn default() -> Self {
        Self {
            menu_open: true,
            export_open: false,
            share_open: false,
            right_edge: false,
            rtl: false,
            left_placement: false,
        }
    }
}

fn aim_view(s: &AimState, _: &mut Cx<AimState>) -> El {
    let k = Kit::neutral(true);
    let mut layer = Vec::new();
    let export_sub = vec![
        MenuEntry::item(MenuItem::new("PDF").key("sub-pdf")),
        MenuEntry::item(MenuItem::new("PNG").key("sub-png")),
        MenuEntry::item(MenuItem::new("SVG").key("sub-svg")),
        MenuEntry::item(MenuItem::new("WebP").key("sub-webp")),
        MenuEntry::item(MenuItem::new("EPS").key("sub-eps")),
        MenuEntry::item(MenuItem::new("TIFF").key("sub-tiff")),
    ];
    let share_sub = vec![
        MenuEntry::item(MenuItem::new("Mail").key("share-mail")),
        MenuEntry::item(MenuItem::new("Link").key("share-link")),
    ];
    let mut export = MenuItem::new("Export")
        .key("export")
        .submenu(export_sub, s.export_open)
        .on_submenu(|s: &mut AimState, open| s.export_open = open);
    if s.left_placement {
        export = export.submenu_placement(Placement::LeftStart);
    }
    let mut menu = Menu::new("file")
        .trigger(Button::new("File").build(&k))
        .item(MenuItem::new("Row 0").key("r0"))
        .item(export)
        .item(MenuItem::new("Locked").key("locked").disabled(true))
        .item(MenuItem::new("Row 1").key("r1"))
        .item(MenuItem::new("Row 2").key("r2"))
        .item(MenuItem::new("Row 3").key("r3"))
        .item(
            MenuItem::new("Share")
                .key("share")
                .submenu(share_sub, s.share_open)
                .on_submenu(|s: &mut AimState, open| s.share_open = open),
        )
        .open(s.menu_open)
        .on_close(|s: &mut AimState| s.menu_open = false);
    if s.right_edge {
        menu = menu.placement(Placement::BottomEnd);
    }
    let trigger = menu.build(&k, &mut layer);
    let bar = if s.right_edge {
        row().w_full().child(el().grow(1.0)).child(trigger)
    } else if s.left_placement {
        row().w_full().child(el().w(300.0)).child(trigger)
    } else {
        row().w_full().child(trigger)
    };
    let content = root(col().w_full().h_full().padding(16.0).child(bar), layer);
    if s.rtl { content.dir(Direction::Rtl) } else { content }
}

fn mount(state: AimState) -> Runtime<AimState> {
    let mut rt = Runtime::new(state, aim_view, (800.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn rect<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element `{key}`"))
        .target
}

fn center<S>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = rect(rt, key);
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn contains(r: [f32; 4], x: f32, y: f32) -> bool {
    (r[0]..=r[0] + r[2]).contains(&x) && (r[1]..=r[1] + r[3]).contains(&y)
}

fn dwell<S>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn open_export_at(rt: &mut Runtime<AimState>, x: f32, y: f32) {
    rt.pointer_move(x, y);
    dwell(rt, 16);
    assert!(rt.state.export_open, "hovering export must open submenu");
    // Deliver layout report for the newly mounted submenu surface.
    rt.frame(1.0 / 60.0);
}

#[test]
fn diagonal_move_across_siblings_toward_right_submenu_keeps_submenu_open_past_hover_delay() {
    let mut rt = mount(AimState::default());
    let exp = rect(&rt, "export");
    let start = (exp[0] + exp[2] * 0.2, exp[1] + exp[3] * 0.5);
    open_export_at(&mut rt, start.0, start.1);

    let sub = rect(&rt, "export-sub-menu");
    assert!(sub[0] >= exp[0] + exp[2] - 1.0, "expected right-side submenu: sub={sub:?}, exp={exp:?}");
    let locked = rect(&rt, "locked");
    let r1 = rect(&rt, "r1");
    let r2 = rect(&rt, "r2");
    let end = (sub[0] + sub[2] * 0.3, sub[1] + sub[3] * 0.78);

    // 10 steps * 40 ms = 400 ms total (> 200 ms SUBMENU_HOVER_DELAY) crossing sibling rows.
    let mut crossed_sibling = false;
    let steps = 10usize;
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let x = start.0 + (end.0 - start.0) * t;
        let y = start.1 + (end.1 - start.1) * t;
        if contains(locked, x, y) || contains(r1, x, y) || contains(r2, x, y) {
            crossed_sibling = true;
        }
        rt.pointer_move(x, y);
        rt.frame(0.04);
        assert!(rt.state.export_open, "submenu closed on diagonal step {step}/{steps} at ({x}, {y})");
    }
    assert!(crossed_sibling, "diagonal path must cross at least one sibling row");
    dwell(&mut rt, 15);
    assert!(rt.state.export_open, "submenu stays open once pointer lands inside it");
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn diagonal_move_across_siblings_toward_rtl_left_submenu_keeps_submenu_open() {
    let mut rt = mount(AimState { rtl: true, ..AimState::default() });
    let exp = rect(&rt, "export");
    let start = (exp[0] + exp[2] * 0.8, exp[1] + exp[3] * 0.5);
    open_export_at(&mut rt, start.0, start.1);

    let sub = rect(&rt, "export-sub-menu");
    assert!(sub[0] + sub[2] <= exp[0] + 1.0, "expected RTL left-side submenu: sub={sub:?}, exp={exp:?}");
    let locked = rect(&rt, "locked");
    let r1 = rect(&rt, "r1");
    let r2 = rect(&rt, "r2");
    let end = (sub[0] + sub[2] * 0.7, sub[1] + sub[3] * 0.78);

    let mut crossed_sibling = false;
    let steps = 10usize;
    for step in 1..=steps {
        let t = step as f32 / steps as f32;
        let x = start.0 + (end.0 - start.0) * t;
        let y = start.1 + (end.1 - start.1) * t;
        if contains(locked, x, y) || contains(r1, x, y) || contains(r2, x, y) {
            crossed_sibling = true;
        }
        rt.pointer_move(x, y);
        rt.frame(0.04);
        assert!(rt.state.export_open, "RTL submenu closed on diagonal step {step}/{steps} at ({x}, {y})");
    }
    assert!(crossed_sibling, "RTL diagonal path must cross at least one sibling row");
    dwell(&mut rt, 15);
    assert!(rt.state.export_open, "RTL submenu stays open once pointer lands inside it");
}

#[test]
fn diagonal_move_across_siblings_toward_flipped_and_left_placed_submenus_keeps_submenu_open() {
    for state in [
        AimState { right_edge: true, ..AimState::default() },
        AimState { left_placement: true, ..AimState::default() },
    ] {
        let mut rt = mount(state);
        let exp = rect(&rt, "export");
        let start = (exp[0] + exp[2] * 0.8, exp[1] + exp[3] * 0.5);
        open_export_at(&mut rt, start.0, start.1);

        let sub = rect(&rt, "export-sub-menu");
        assert!(sub[0] + sub[2] <= exp[0] + 1.0, "expected left-side submenu: sub={sub:?}, exp={exp:?}");
        let end = (sub[0] + sub[2] * 0.7, sub[1] + sub[3] * 0.78);

        let steps = 10usize;
        for step in 1..=steps {
            let t = step as f32 / steps as f32;
            let x = start.0 + (end.0 - start.0) * t;
            let y = start.1 + (end.1 - start.1) * t;
            rt.pointer_move(x, y);
            rt.frame(0.04);
            assert!(rt.state.export_open, "left-side submenu closed on diagonal step {step}/{steps}");
        }
        dwell(&mut rt, 15);
        assert!(rt.state.export_open);
    }
}

#[test]
fn moving_outside_triangle_or_away_from_submenu_switches_promptly() {
    let mut rt = mount(AimState::default());
    let (ex, ey) = center(&rt, "export");
    open_export_at(&mut rt, ex, ey);

    // Move away (leftward and down) onto sibling row r1: outside the aim triangle.
    let r1 = rect(&rt, "r1");
    rt.pointer_move(r1[0] + r1[2] * 0.2, r1[1] + r1[3] * 0.5);
    // Switches promptly after the short switch delay (~100 ms), well under the old 200 ms dwell.
    dwell(&mut rt, 9);
    assert!(!rt.state.export_open, "moving outside aim triangle must close submenu promptly");

    // Re-open export, enter the submenu, then move back left onto a sibling row: must close cleanly.
    open_export_at(&mut rt, ex, ey);
    let (sx, sy) = center(&rt, "sub-pdf");
    rt.pointer_move(sx, sy);
    rt.frame(0.02);
    assert!(rt.state.export_open);

    let (r1x, r1y) = center(&rt, "r1");
    rt.pointer_move(r1x, r1y);
    dwell(&mut rt, 9);
    assert!(!rt.state.export_open, "moving back from submenu onto sibling must close submenu");

    // Moving straight down onto another submenu trigger switches cleanly to that sibling submenu.
    open_export_at(&mut rt, ex, ey);
    let (shx, shy) = center(&rt, "share");
    rt.pointer_move(shx, shy);
    dwell(&mut rt, 9);
    assert!(!rt.state.export_open, "old submenu must close on sibling submenu hover");
    assert!(rt.state.share_open, "sibling submenu must open promptly");
}

#[test]
fn pausing_on_sibling_inside_triangle_closes_submenu_after_rest_timeout() {
    let mut rt = mount(AimState::default());
    let exp = rect(&rt, "export");
    let start = (exp[0] + exp[2] * 0.2, exp[1] + exp[3] * 0.5);
    open_export_at(&mut rt, start.0, start.1);

    let r1 = rect(&rt, "r1");
    let target = (r1[0] + r1[2] * 0.65, r1[1] + r1[3] * 0.5);

    // Move diagonally onto r1 inside the aim triangle over 160 ms (4 steps * 40 ms).
    for step in 1..=4 {
        let t = step as f32 / 4.0;
        let x = start.0 + (target.0 - start.0) * t;
        let y = start.1 + (target.1 - start.1) * t;
        rt.pointer_move(x, y);
        rt.frame(0.04);
        assert!(rt.state.export_open, "submenu must stay open while moving diagonally toward it");
    }

    // Now stop moving on r1: rest timeout expires and closes the open submenu cleanly.
    dwell(&mut rt, 10);
    assert!(!rt.state.export_open, "resting on a sibling inside the triangle must eventually close submenu");
}

#[test]
fn bounded_max_stall_still_unlocks_creeping_pointer_on_sibling() {
    let mut rt = mount(AimState::default());
    let exp = rect(&rt, "export");
    let start = (exp[0] + exp[2] * 0.15, exp[1] + exp[3] * 0.5);
    open_export_at(&mut rt, start.0, start.1);

    let r1 = rect(&rt, "r1");
    let mut x = r1[0] + r1[2] * 0.55;
    let y = r1[1] + r1[3] * 0.5;
    rt.pointer_move(x, y);
    rt.frame(0.04);
    assert!(rt.state.export_open);

    // Keep creeping 1 pt right every 40 ms on r1 without ever entering the submenu.
    for step in 1..=32 {
        x += 1.0;
        rt.pointer_move(x, y);
        rt.frame(0.04);
        if step <= 6 {
            assert!(rt.state.export_open, "slow diagonal creep stays open during normal grace ({step})");
        }
    }
    assert!(!rt.state.export_open, "bounded max-stall timeout must unlock a pointer creeping on a sibling");
}

#[test]
fn alternating_jitter_on_sibling_still_switches_after_max_stall() {
    let mut rt = mount(AimState::default());
    let exp = rect(&rt, "export");
    let start = (exp[0] + exp[2] * 0.15, exp[1] + exp[3] * 0.5);
    open_export_at(&mut rt, start.0, start.1);

    let share = rect(&rt, "share");
    let base_x = share[0] + share[2] * 0.55;
    let y = share[1] + share[3] * 0.5;
    // Land on sibling submenu row `share`, then arm aim-cone grace with a horizontal move toward
    // the open submenu before the initial 100 ms switch delay fires.
    rt.pointer_move(base_x - 2.0, y);
    rt.frame(0.02);
    rt.pointer_move(base_x, y);
    rt.frame(0.02);
    assert!(rt.state.export_open);
    assert!(!rt.state.share_open);

    // Alternate Away (-2 pt) and TowardSubmenu (+2 pt) before each 40 ms frame (1.4 s total).
    // Even though each Away clears `grace_until`, `lock_started` stays monotonic so the sibling
    // switches once `AIM_MAX_STALL` (1 s) elapses.
    for step in 1..=35 {
        rt.pointer_move(base_x - 2.0, y);
        rt.pointer_move(base_x, y);
        rt.frame(0.04);
        if step <= 6 {
            assert!(
                rt.state.export_open && !rt.state.share_open,
                "jitter inside original AIM_MAX_STALL stays on export during normal grace ({step})",
            );
        }
    }
    assert!(!rt.state.export_open, "alternating jitter must not reset AIM_MAX_STALL indefinitely");
    assert!(rt.state.share_open, "sibling submenu must open once AIM_MAX_STALL elapses");
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn safe_triangle_state_is_isolated_across_runtimes_on_same_thread() {
    let mut rt_a = mount(AimState::default());
    let mut rt_b = mount(AimState::default());

    let exp_a = rect(&rt_a, "export");
    let start_a = (exp_a[0] + exp_a[2] * 0.2, exp_a[1] + exp_a[3] * 0.5);
    open_export_at(&mut rt_a, start_a.0, start_a.1);

    let (eb_x, eb_y) = center(&rt_b, "export");
    open_export_at(&mut rt_b, eb_x, eb_y);

    // Arm aim-cone grace in rt_a via diagonal move onto r1.
    let r1_a = rect(&rt_a, "r1");
    rt_a.pointer_move(r1_a[0] + r1_a[2] * 0.6, r1_a[1] + r1_a[3] * 0.5);
    rt_a.frame(0.04);
    assert!(rt_a.state.export_open);

    // rt_b moves straight down onto r1: rt_a's active aim grace must not leak into rt_b.
    let (r1b_x, r1b_y) = center(&rt_b, "r1");
    rt_b.pointer_move(r1b_x, r1b_y);
    dwell(&mut rt_b, 9);
    assert!(!rt_b.state.export_open, "rt_a aim grace must not affect rt_b");
}

#[test]
fn aim_store_rest_clears_stale_state_and_isolates_sibling_runtimes() {
    use std::cell::{OnceCell, RefCell};
    use std::rc::Rc;

    struct ProbeState {
        open: bool,
        slot: OnceCell<Rc<RefCell<super::aim::MenuAimStore>>>,
    }

    fn probe_view(s: &ProbeState, _: &mut Cx<ProbeState>) -> El {
        s.slot.get_or_init(|| super::aim::aim_store().0);
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        if s.open {
            let sub = vec![MenuEntry::item(MenuItem::new("PDF").key("p-pdf"))];
            drop(
                Menu::new("file")
                    .open(true)
                    .item(MenuItem::new("Export").key("export").submenu(sub, true).on_submenu(|_: &mut ProbeState, _| {}))
                    .build(&k, &mut layer),
            );
        }
        root(col().w_full().h_full(), layer)
    }

    let make = || {
        let mut rt = Runtime::new(
            ProbeState { open: true, slot: OnceCell::new() },
            probe_view,
            (480.0, 320.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let slot = rt.state.slot.get().expect("aim slot").clone();
        {
            let mut g = slot.borrow_mut();
            g.record_layout("file", [0.0, 0.0, 160.0, 200.0]);
            g.record_layout("export-sub", [160.0, 40.0, 160.0, 160.0]);
            g.sync_open_sub("file", Some("export-sub"));
            g.record_pointer_move("file", None, [40.0, 100.0], 1.0);
            g.record_pointer_move("file", None, [80.0, 100.0], 1.02);
        }
        (rt, slot)
    };

    let settle = |rt: &mut Runtime<ProbeState>| {
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);
    };

    let (mut rt_a, slot_a) = make();
    let (mut rt_b, slot_b) = make();
    assert!(!Rc::ptr_eq(&slot_a, &slot_b));
    let live_a = slot_a.borrow().live_holders();
    let live_b = slot_b.borrow().live_holders();
    assert!(live_a > 0 && live_b > 0);
    assert!(slot_a.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_some());
    assert!(slot_b.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_some());

    rt_a.rest();
    assert_eq!(slot_a.borrow().live_holders(), live_a, "active menu aim state survives rest");
    assert!(slot_a.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_some());

    rt_a.update(|s, _| s.open = false);
    settle(&mut rt_a);
    rt_a.rest();
    assert_eq!(slot_a.borrow().live_holders(), 0, "unmounted menu aim store resets on rest");
    assert!(slot_a.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_none());
    assert_eq!(slot_b.borrow().live_holders(), live_b, "resting rt_a must not wipe sibling rt_b");
    assert!(slot_b.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_some());

    rt_b.rest();
    assert_eq!(slot_b.borrow().live_holders(), live_b);
    rt_b.update(|s, _| s.open = false);
    settle(&mut rt_b);
    rt_b.rest();
    assert_eq!(slot_b.borrow().live_holders(), 0);
    assert!(slot_b.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_none());
}

#[test]
fn aim_store_rest_preserves_memoized_open_menu_across_outer_commit() {
    use std::cell::{Cell, OnceCell, RefCell};
    use std::rc::Rc;

    struct MemoProbe {
        open: bool,
        tick: usize,
        builds: Rc<Cell<usize>>,
        slot: OnceCell<Rc<RefCell<super::aim::MenuAimStore>>>,
    }

    fn view(s: &MemoProbe, _: &mut Cx<MemoProbe>) -> El {
        s.slot.get_or_init(|| super::aim::aim_store().0);
        let k = Kit::neutral(true);
        let open = s.open;
        let builds = s.builds.clone();
        let overlay = rune::memo("aim-memo-menu", open, move || {
            builds.set(builds.get() + 1);
            let mut layer = Vec::new();
            if open {
                let sub = vec![MenuEntry::item(MenuItem::new("PDF").key("m-pdf"))];
                drop(
                    Menu::new("file")
                        .open(true)
                        .item(MenuItem::new("Export").key("export").submenu(sub, true).on_submenu(|_: &mut MemoProbe, _| {}))
                        .build(&k, &mut layer),
                );
            }
            col().children(layer)
        });
        root(col().w_full().h_full().child(el().w(s.tick as f32)), vec![overlay])
    }

    let builds = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        MemoProbe { open: true, tick: 0, builds: builds.clone(), slot: OnceCell::new() },
        view,
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(builds.get(), 1);
    let slot = rt.state.slot.get().expect("aim slot").clone();
    {
        let mut g = slot.borrow_mut();
        g.record_layout("file", [0.0, 0.0, 160.0, 200.0]);
        g.record_layout("export-sub", [160.0, 40.0, 160.0, 160.0]);
        g.sync_open_sub("file", Some("export-sub"));
        g.record_pointer_move("file", None, [40.0, 100.0], 1.0);
        g.record_pointer_move("file", None, [80.0, 100.0], 1.02);
    }

    rt.update(|s, _| s.tick += 1);
    rt.frame(0.0);
    assert_eq!(builds.get(), 1, "unrelated outer commit must reuse memoized menu");
    rt.rest();
    assert!(slot.borrow().live_holders() > 0, "memoized open menu holder survives rest");
    assert!(slot.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_some());

    rt.update(|s, _| s.open = false);
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
    rt.rest();
    assert_eq!(slot.borrow().live_holders(), 0, "unmounted memoized menu drops holder on rest");
    assert!(slot.borrow_mut().remaining_grace("file", "export-sub", 1.03).is_none());
}