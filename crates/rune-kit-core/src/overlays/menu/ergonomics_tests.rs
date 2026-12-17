//! Unit tests for `Menu` and `MenuItem` ergonomics: `on_submenu_tx` (#6418),
//! `submenu_gutter` (#6419), leading check column and check ink tokens (#6420),
//! `wrap` (#6421), `on_hover` (#6422), and `selected` row state (#6423).

use rune::{Color, Cx, El, Env, Key, KeyEvent, Mods, Runtime, Tx, col, row, text};
use rune::rune_json::Value;

use crate::{Button, Kit, Menu, MenuCheckPlacement, MenuEntry, MenuItem, MenuMetrics, State, root};

const CUSTOM_CHECK: Color = Color { r: 0.12, g: 0.72, b: 0.45, a: 1.0 };
const CUSTOM_SELECTED: Color = Color { r: 0.22, g: 0.44, b: 0.88, a: 0.25 };

fn settled<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El, size: (f32, f32)) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
    rt
}

fn find_key<S>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
        .unwrap_or_else(|| panic!("missing live element key `{key}`"))
}

fn find_under<S>(rt: &Runtime<S>, row_key: &str, child_key: &str) -> Option<rune::runtime::ElementInfo> {
    let prefix = format!("{}/", find_key(rt, row_key).path);
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(child_key) && e.path.starts_with(&prefix))
}

fn check_glyph<S>(rt: &Runtime<S>, row_key: &str) -> rune::runtime::ElementInfo {
    let ind = find_under(rt, row_key, "indicator").expect("indicator");
    let prefix = format!("{}/", ind.path);
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.path.starts_with(&prefix))
        .unwrap_or_else(|| panic!("missing check glyph inside `{row_key}`"))
}

fn center<S>(rt: &Runtime<S>, key: &str) -> (f32, f32) {
    let r = find_key(rt, key).target;
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

fn focused<S>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn tick<S>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn press<S>(rt: &mut Runtime<S>, key: Key) {
    rt.key(KeyEvent { key, mods: Mods::default() });
    tick(rt, 3);
}

fn find_a11y<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
}

fn has_a11y_state(node: &Value, state: &str) -> bool {
    node["states"].as_array().is_some_and(|s| s.iter().any(|v| v == state))
}

fn color_near(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 0.002
        && (a.g - b.g).abs() < 0.002
        && (a.b - b.b).abs() < 0.002
        && (a.a - b.a).abs() < 0.002
}

// ── #6418: MenuItem::on_submenu_tx ──────────────────────────────────────────

#[derive(Default)]
struct SubTxState {
    menu_open: bool,
    sub_open: bool,
    events: Vec<bool>,
}

#[test]
fn on_submenu_tx_receives_tx_for_open_close_and_focus_overrides() {
    fn view(s: &SubTxState, _: &mut Cx<SubTxState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![
            MenuEntry::item(MenuItem::new("First").key("sub-first")),
            MenuEntry::item(MenuItem::new("Second").key("sub-second")),
        ];
        let trigger = Menu::new("file")
            .trigger(Button::new("File").build(&k))
            .item(MenuItem::new("Plain").key("plain"))
            .item(
                MenuItem::new("Export")
                    .key("export")
                    .submenu(sub, s.sub_open)
                    .on_submenu_tx(|s: &mut SubTxState, open: bool, tx: &mut Tx| {
                        s.sub_open = open;
                        s.events.push(open);
                        if open {
                            tx.focus_when_shown("sub-second", true);
                        } else {
                            tx.focus("plain", true);
                        }
                    }),
            )
            .open(s.menu_open)
            .on_close(|s: &mut SubTxState| s.menu_open = false)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let mut rt = settled(SubTxState { menu_open: true, ..SubTxState::default() }, view, (640.0, 400.0));
    let (ex, ey) = center(&rt, "export");
    rt.pointer_move(ex, ey);
    rt.frame(1.0 / 60.0);
    assert_eq!(focused(&rt).as_deref(), Some("export"));

    // Keyboard Right opens via `on_submenu_tx`; its `tx.focus_when_shown("sub-second", true)`
    // takes precedence over the default first-item focus.
    press(&mut rt, Key::Right);
    assert!(rt.state.sub_open);
    assert_eq!(rt.state.events, vec![true]);
    assert_eq!(focused(&rt).as_deref(), Some("sub-second"));

    // Keyboard Left closes via `on_submenu_tx`; its `tx.focus("plain", true)` runs in the same tx.
    press(&mut rt, Key::Left);
    assert!(!rt.state.sub_open);
    assert_eq!(rt.state.events, vec![true, false]);
    assert_eq!(focused(&rt).as_deref(), Some("plain"));

    // Re-open via click, then click outside on the scrim so `Menu::on_close` calls
    // `close_submenus` with `tx`.
    rt.pointer_move(ex, ey);
    rt.pointer_down(ex, ey);
    rt.pointer_up(ex, ey);
    tick(&mut rt, 3);
    assert!(rt.state.sub_open);
    rt.pointer_move(4.0, 4.0);
    rt.pointer_down(4.0, 4.0);
    rt.pointer_up(4.0, 4.0);
    tick(&mut rt, 3);
    assert!(!rt.state.menu_open);
    assert!(!rt.state.sub_open);
    assert_eq!(rt.state.events, vec![true, false, true, false]);
}

// ── #6419: MenuItem::submenu_gutter ─────────────────────────────────────────

#[test]
fn submenu_gutter_offsets_positive_negative_and_sanitizes_non_finite() {
    #[derive(Clone, Copy)]
    struct GutterState {
        gutter: f32,
    }

    fn view(s: &GutterState, _: &mut Cx<GutterState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("PDF").key("pdf"))];
        let trigger = Menu::new("file")
            .trigger(Button::new("File").build(&k))
            .item(
                MenuItem::new("Export")
                    .key("export")
                    .submenu(sub, true)
                    .submenu_gutter(s.gutter),
            )
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(row().pl(120.0).child(trigger)), layer)
    }

    for (gutter, expected) in [(0.0, 0.0), (8.0, 8.0), (-4.0, -4.0), (f32::NAN, 0.0), (f32::INFINITY, 0.0)] {
        let rt = settled(GutterState { gutter }, view, (800.0, 400.0));
        let item = find_key(&rt, "export").target;
        let sub = find_key(&rt, "export-sub-menu").target;
        let gap = sub[0] - (item[0] + item[2]);
        assert!(
            (gap - expected).abs() < 0.5,
            "submenu_gutter({gutter:?}) produced gap {gap}, expected {expected}"
        );
    }
}

// ── #6420: Leading check column & check ink tokens ──────────────────────────

#[test]
fn leading_check_column_and_check_color_align_unchecked_and_preserve_a11y() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.menu = Some(MenuMetrics {
            check_placement: MenuCheckPlacement::Leading,
            check_color: Some(CUSTOM_CHECK),
            ..MenuMetrics::kit(&k)
        });
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("Child").key("sub-child").checked(true))];
        let menu = Menu::new("view")
            .trigger(text("View"))
            .item(MenuItem::new("Checked").key("checked").checked(true).shortcut("Ctrl+1"))
            .item(MenuItem::new("Unchecked").key("unchecked").checked(false).shortcut("Ctrl+2"))
            .item(MenuItem::new("Plain").key("plain").shortcut("Ctrl+3"))
            .item(MenuItem::new("More").key("more").shortcut("Ctrl+4").submenu(sub, true))
            .open(true)
            .build(&k, &mut layer);
        let plain_only = Menu::new("edit")
            .trigger(text("Edit"))
            .item(MenuItem::new("Copy").key("copy").shortcut("Ctrl+C"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(row().gap(420.0).child(menu).child(plain_only)), layer)
    }

    let rt = settled((), view, (800.0, 480.0));

    // Leading check column sits before content on checked, unchecked, plain, and submenu rows.
    let ind_checked = find_under(&rt, "checked", "indicator").expect("checked indicator");
    let ind_unchecked = find_under(&rt, "unchecked", "indicator").expect("unchecked indicator");
    let slot_plain = find_under(&rt, "plain", "indicator-slot").expect("plain leading slot");
    let slot_more = find_under(&rt, "more", "indicator-slot").expect("submenu leading slot");

    let content_x = find_under(&rt, "checked", "content").expect("checked content").rect[0];
    assert!(
        ind_checked.rect[0] + ind_checked.rect[2] <= content_x + 0.01,
        "leading indicator must precede content"
    );
    for (name, r) in [
        ("unchecked", ind_unchecked.rect),
        ("plain", slot_plain.rect),
        ("more", slot_more.rect),
    ] {
        assert!((r[0] - ind_checked.rect[0]).abs() < 0.01, "{name} leading column misaligned");
    }
    for key in ["unchecked", "plain", "more"] {
        let x = find_under(&rt, key, "content").expect("content").rect[0];
        assert!((x - content_x).abs() < 0.01, "content in `{key}` misaligned: {x} vs {content_x}");
    }

    // Check glyph carries configured check_color and unchecked hides via opacity 0.
    let on_glyph = check_glyph(&rt, "checked");
    let off_glyph = check_glyph(&rt, "unchecked");
    assert_eq!(on_glyph.opacity, 1.0);
    assert_eq!(off_glyph.opacity, 0.0);
    assert!(
        on_glyph.text_color.is_some_and(|c| color_near(c, CUSTOM_CHECK)),
        "expected check_color {CUSTOM_CHECK:?}, got {:?}",
        on_glyph.text_color
    );

    // Trailing shortcuts still align cleanly across plain, checkable, and submenu items.
    let more_sc = find_under(&rt, "more", "shortcut").expect("more shortcut").rect;
    let expected_right = more_sc[0] + more_sc[2];
    for key in ["checked", "unchecked", "plain"] {
        let sc = find_under(&rt, key, "shortcut").expect("shortcut").rect;
        assert!(
            ((sc[0] + sc[2]) - expected_right).abs() < 0.01,
            "trailing shortcut in `{key}` misaligned"
        );
    }

    // ARIA checkbox semantics stay intact under leading placement.
    assert_eq!(find_key(&rt, "checked").role, "menuitemcheckbox");
    assert_eq!(find_key(&rt, "unchecked").role, "menuitemcheckbox");
    assert_eq!(find_key(&rt, "plain").role, "menuitem");
    let a11y = rt.accessibility_json();
    assert!(has_a11y_state(find_a11y(&a11y, "checked").expect("a11y checked"), "checked"));
    assert!(!has_a11y_state(find_a11y(&a11y, "unchecked").expect("a11y unchecked"), "checked"));

    // A menu with zero checkable items reserves no leading slot.
    assert!(find_under(&rt, "copy", "indicator-slot").is_none());

    // Open submenu inherits leading check placement & check ink.
    let sub_ind = find_under(&rt, "sub-child", "indicator").expect("sub leading indicator");
    let sub_content = find_under(&rt, "sub-child", "content").expect("sub content");
    assert!(sub_ind.rect[0] + sub_ind.rect[2] <= sub_content.rect[0] + 0.01);
    assert!(check_glyph(&rt, "sub-child").text_color.is_some_and(|c| color_near(c, CUSTOM_CHECK)));
}

#[test]
fn menu_per_instance_check_placement_and_color_override_theme() {
    const OVERRIDE_INK: Color = Color { r: 0.9, g: 0.3, b: 0.2, a: 1.0 };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("custom")
            .trigger(text("Custom"))
            .check_placement(MenuCheckPlacement::Leading)
            .check_color(OVERRIDE_INK)
            .item(MenuItem::new("Active").key("active").checked(true))
            .item(MenuItem::new("Other").key("other"))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let rt = settled((), view, (480.0, 320.0));
    let ind = find_under(&rt, "active", "indicator").expect("indicator");
    let content = find_under(&rt, "active", "content").expect("content");
    assert!(ind.rect[0] + ind.rect[2] <= content.rect[0] + 0.01);
    assert!(find_under(&rt, "other", "trailing-slot").is_none());
    assert!(find_under(&rt, "other", "indicator-slot").is_some());
    assert!(check_glyph(&rt, "active").text_color.is_some_and(|c| color_near(c, OVERRIDE_INK)));
}

// ── #6421: MenuItem::wrap ───────────────────────────────────────────────────

#[test]
fn wrap_allows_long_labels_to_expand_vertically_inside_max_width() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let long = "Synchronize workspace configuration and automatically reload local extensions";
        let trigger = Menu::new("narrow")
            .trigger(text("Narrow"))
            .max_width(180.0)
            .item(MenuItem::new(long).key("clipped"))
            .item(MenuItem::new(long).key("wrapped").wrap(true))
            .item(MenuItem::new("Short").key("short-wrapped").wrap(true))
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let rt = settled((), view, (480.0, 400.0));
    let surface = find_key(&rt, "narrow-menu").rect;
    assert!(surface[2] <= 180.5, "menu exceeded max_width: {}", surface[2]);

    let clipped_row = find_key(&rt, "clipped").rect;
    let clipped_lbl = find_under(&rt, "clipped", "label").expect("clipped label");
    assert_eq!(clipped_row[3], 28.0);
    assert!(clipped_lbl.truncate && !clipped_lbl.wrap && clipped_lbl.text_cut);

    let wrapped_row = find_key(&rt, "wrapped").rect;
    let wrapped_lbl = find_under(&rt, "wrapped", "label").expect("wrapped label");
    assert!(wrapped_lbl.wrap && !wrapped_lbl.truncate && !wrapped_lbl.text_cut);
    assert!(
        wrapped_row[3] > 28.0,
        "wrapped multi-line item must grow past 28 pt, got {}",
        wrapped_row[3]
    );

    let short_row = find_key(&rt, "short-wrapped").rect;
    assert_eq!(short_row[3], 28.0, "single-line wrapped item keeps min_h(row_m.height)");
}

// ── #6422: MenuItem::on_hover ───────────────────────────────────────────────

#[derive(Default)]
struct HoverPreviewState {
    sub_open: bool,
    log: Vec<(&'static str, bool)>,
}

#[test]
fn on_hover_fires_enter_and_leave_and_composes_with_submenu_hover() {
    fn view(s: &HoverPreviewState, _: &mut Cx<HoverPreviewState>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let sub = vec![MenuEntry::item(MenuItem::new("PDF").key("pdf"))];
        let trigger = Menu::new("themes")
            .trigger(Button::new("Themes").build(&k))
            .item(
                MenuItem::new("Light")
                    .key("light")
                    .on_hover(|s: &mut HoverPreviewState, on: bool, _: &mut Tx| s.log.push(("light", on))),
            )
            .item(
                MenuItem::new("Export")
                    .key("export")
                    .submenu(sub, s.sub_open)
                    .on_submenu(|s: &mut HoverPreviewState, open| s.sub_open = open)
                    .on_hover(|s: &mut HoverPreviewState, on: bool, _: &mut Tx| s.log.push(("export", on))),
            )
            .item(
                MenuItem::new("Locked")
                    .key("locked")
                    .disabled(true)
                    .on_hover(|s: &mut HoverPreviewState, on: bool, _: &mut Tx| s.log.push(("locked", on))),
            )
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let mut rt = settled(HoverPreviewState::default(), view, (640.0, 400.0));

    // Entering a plain sibling fires immediately (without waiting for submenu hover delay).
    let (lx, ly) = center(&rt, "light");
    rt.pointer_move(lx, ly);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![("light", true)]);

    // Moving onto the submenu trigger fires leave on `light` and enter on `export` immediately,
    // before SUBMENU_HOVER_DELAY opens the submenu.
    let (ex, ey) = center(&rt, "export");
    rt.pointer_move(ex, ey);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![("light", true), ("light", false), ("export", true)]);
    assert!(!rt.state.sub_open, "submenu must still respect SUBMENU_HOVER_DELAY");

    // Dwelling past SUBMENU_HOVER_DELAY still opens the submenu cleanly.
    tick(&mut rt, 20);
    assert!(rt.state.sub_open, "resting on submenu trigger must open submenu");

    // Moving onto a disabled item fires leave on `export` and never fires `locked`'s on_hover.
    let (dx, dy) = center(&rt, "locked");
    rt.pointer_move(dx, dy);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.log,
        vec![("light", true), ("light", false), ("export", true), ("export", false)]
    );
}

#[test]
fn on_hover_works_in_plain_menu_without_submenus() {
    #[derive(Default)]
    struct PlainHover {
        log: Vec<(&'static str, bool)>,
    }

    fn view(_: &PlainHover, _: &mut Cx<PlainHover>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let trigger = Menu::new("plain-hover")
            .trigger(Button::new("Pick").build(&k))
            .item(
                MenuItem::new("Alpha")
                    .key("alpha")
                    .on_hover(|s: &mut PlainHover, on: bool, _: &mut Tx| s.log.push(("alpha", on))),
            )
            .item(
                MenuItem::new("Beta")
                    .key("beta")
                    .on_hover(|s: &mut PlainHover, on: bool, _: &mut Tx| s.log.push(("beta", on))),
            )
            .open(true)
            .build(&k, &mut layer);
        root(col().w_full().h_full().padding(16.0).child(trigger), layer)
    }

    let mut rt = settled(PlainHover::default(), view, (480.0, 320.0));
    let (ax, ay) = center(&rt, "alpha");
    rt.pointer_move(ax, ay);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![("alpha", true)]);

    let (bx, by) = center(&rt, "beta");
    rt.pointer_move(bx, by);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.log, vec![("alpha", true), ("alpha", false), ("beta", true)]);

    rt.pointer_move(450.0, 300.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(
        rt.state.log,
        vec![("alpha", true), ("alpha", false), ("beta", true), ("beta", false)]
    );
}

// ── #6423: MenuItem::selected ───────────────────────────────────────────────

#[test]
fn selected_paints_persistent_fill_distinct_from_hover_and_checked() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut k = Kit::neutral(true);
        let mut layer = Vec::new();
        let default_menu = Menu::new("presets")
            .trigger(text("Presets"))
            .item(MenuItem::new("Plain").key("plain"))
            .item(MenuItem::new("Active").key("selected").selected(true))
            .item(MenuItem::new("Hovered").key("hovered").state(State::Hover))
            .item(MenuItem::new("Both").key("selected-hovered").selected(true).state(State::Hover))
            .open(true)
            .build(&k, &mut layer);

        k.metrics.menu = Some(MenuMetrics {
            selected_fill: Some(CUSTOM_SELECTED),
            ..MenuMetrics::kit(&k)
        });
        let themed_menu = Menu::new("themed")
            .trigger(text("Themed"))
            .item(MenuItem::new("Theme Active").key("themed-selected").selected(true))
            .open(true)
            .build(&k, &mut layer);

        root(
            col().w_full().h_full().padding(16.0).child(row().gap(240.0).child(default_menu).child(themed_menu)),
            layer,
        )
    }

    let mut rt = settled((), view, (720.0, 400.0));
    let k = Kit::neutral(true);

    let plain = find_key(&rt, "plain");
    let sel = find_key(&rt, "selected");
    let hov = find_key(&rt, "hovered");
    let both = find_key(&rt, "selected-hovered");
    let themed = find_key(&rt, "themed-selected");

    assert!(plain.effective_fill.is_none());
    assert!(sel.effective_fill.is_some_and(|c| color_near(c, k.c.pressed)));
    assert!(hov.effective_fill.is_some_and(|c| color_near(c, k.c.hover)));
    assert_ne!(sel.effective_fill, hov.effective_fill, "selected fill must differ from hover fill");
    assert_eq!(sel.role, "menuitem", "selected must not alter role to menuitemcheckbox");
    assert!(find_under(&rt, "selected", "indicator").is_none());

    let expected_both = crate::over(k.c.hover, k.c.pressed);
    assert!(
        both.effective_fill.is_some_and(|c| color_near(c, expected_both)),
        "selected + State::Hover must composite hover over selected fill"
    );
    assert!(
        themed.effective_fill.is_some_and(|c| color_near(c, CUSTOM_SELECTED)),
        "MenuMetrics::selected_fill must override selected row fill"
    );

    // Live pointer hover over a selected row composites highlight on top and restores selected
    // fill when the pointer leaves.
    let (sx, sy) = center(&rt, "selected");
    rt.pointer_move(sx, sy);
    rt.frame(1.0 / 60.0);
    let live_hovered = find_key(&rt, "selected").effective_fill.expect("hovered selected fill");
    assert!(
        color_near(live_hovered, expected_both),
        "live hover over selected row expected {expected_both:?}, got {live_hovered:?}"
    );

    rt.pointer_move(680.0, 380.0);
    rt.frame(1.0 / 60.0);
    let restored = find_key(&rt, "selected").effective_fill.expect("restored selected fill");
    assert!(
        color_near(restored, k.c.pressed),
        "leaving selected row must restore persistent selected fill"
    );
}
