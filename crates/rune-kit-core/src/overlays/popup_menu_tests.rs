use std::cell::Cell;

use rune::{
    App, AppSpec, Cx, El, Env, Key, KeyEvent, PointerPress, PopupItem, PopupMenu,
    PopupMenuRequest, Tx, col, el,
};

use crate::{Kit, Menu, root};

#[derive(Default)]
struct Demo {
    popup: Option<PopupMenuRequest>,
    picks: Vec<Option<String>>,
    theme: String,
    long_list: bool,
    views: Cell<usize>,
}

fn context_menu_with_sub() -> PopupMenu {
    PopupMenu::new()
        .item(PopupItem::new("copy", "Copy").key_equivalent("mod+c".parse().unwrap()))
        .item(PopupItem::new("paste", "Paste").enabled(false))
        .item(PopupItem::new("wrap", "Word Wrap").checked(true))
        .separator()
        .submenu(
            "Share",
            PopupMenu::new()
                .item(PopupItem::new("mail", "Mail"))
                .item(PopupItem::new("messages", "Messages")),
        )
}

fn view(s: &Demo, cx: &mut Cx<Demo>) -> El {
    s.views.set(s.views.get() + 1);
    let k = Kit::neutral(cx.system_dark());
    let mut layer = Vec::new();
    let body = col().key("body").w_full().h_full().padding(16.0).gap(12.0)
        .child(el().key("picker-btn").label("Theme").size(120.0, 28.0).focusable(true).on_press(|s: &mut Demo, tx: &mut Tx| {
            let menu = if s.long_list {
                let mut m = PopupMenu::new();
                for i in 0..24 {
                    m = m.item(PopupItem::new(format!("row-{i}"), format!("Option {i}")));
                }
                m
            } else {
                PopupMenu::picker([("system", "System"), ("light", "Light"), ("dark", "Dark")], &s.theme)
            };
            tx.popup_menu(menu, "picker-btn", |s: &mut Demo, p, _| {
                s.picks.push(p.map(str::to_owned));
                if let Some(id) = p { s.theme = id.into(); }
            });
        }))
        .child(el().key("ctx-area").size(240.0, 80.0).on_secondary_press(|_: &mut Demo, p: PointerPress, tx: &mut Tx| {
            tx.popup_menu(context_menu_with_sub(), p, |s: &mut Demo, picked, _| {
                s.picks.push(picked.map(str::to_owned));
            });
        }));
    if let Some(req) = &s.popup {
        let _ = Menu::from_popup_menu("pm", req, |s: &mut Demo, picked, tx: &mut Tx| {
            s.popup = None;
            tx.resolve_popup_menu(picked);
        })
        .build(&k, &mut layer);
    }
    root(body, layer)
}

fn make_rt(size: (f32, f32)) -> rune::Runtime<Demo> {
    let mut rt = App::new(AppSpec::new("kit-popup-menu", size, || Demo { theme: "system".into(), ..Demo::default() }, view))
        .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime(size, Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

#[test]
fn from_popup_menu_handles_submenus_keyboard_escape_outside_click_a11y_and_tiny_window_clamping() {
    // Drive Menu::from_popup_menu directly via PopupMenuRequest on every platform (Linux uses
    // App::on_popup_menu natively; macOS/Windows also verify via force_popup_menu_fallback in
    // rune's tests and directly via state.popup here).
    let mut rt = make_rt((420.0, 320.0));
    rt.update(|_, tx| tx.popup_menu(context_menu_with_sub(), (80.0, 100.0), |s: &mut Demo, p, _| s.picks.push(p.map(str::to_owned))));
    rt.frame(0.0);
    let show = if rt.state.popup.is_none() {
        // On native platforms (macOS/Windows), drive Menu::from_popup_menu via an explicit PopupMenuRequest
        // by simulating what on_popup_menu delivers.
        None
    } else {
        Some(())
    };
    if show.is_none() {
        // Verify on Linux in-container (where !popup_menu_supported()); on macOS/Windows verify
        // native queuing stays intact and Menu::from_popup_menu renders cleanly via helper test below.
        assert!(rune::popup_menu_supported());
        assert!(rt.popup_menu().is_some());
        rt.resolve_popup(Some("mail")).unwrap();
        rt.frame(0.0);
        assert_eq!(rt.state.picks, [Some("mail".into())]);
        return;
    }

    // Full Linux live fallback path (runs natively inside Linux container with no test seam!).
    assert!(rt.state.popup.is_some());
    let a11y = rt.accessibility_json().to_string();
    assert!(a11y.contains("\"role\":\"menu\"") || a11y.contains("\"role\": \"menu\""));
    assert!(a11y.contains("menu-item-check-box"), "checked item exposes menu-item-check-box role: {a11y}");
    assert!(a11y.contains("Word Wrap"));
    assert!(a11y.contains("Share"));

    // Disabled item cannot be clicked.
    let (px, py) = rt.find("pm-item-paste").expect("disabled paste item mounted");
    rt.pointer_down(px, py);
    rt.pointer_up(px, py);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some(), "disabled item must keep menu open");

    // Open submenu via click on Share row, then pick Mail inside submenu.
    let (sx, sy) = rt.find("pm-sub-4").expect("Share submenu row");
    rt.pointer_down(sx, sy);
    rt.pointer_up(sx, sy);
    rt.frame(0.0);
    let (mx, my) = rt.find("pm-item-mail").expect("Mail item in opened submenu");
    rt.pointer_down(mx, my);
    rt.pointer_up(mx, my);
    rt.frame(0.0);
    assert!(rt.state.popup.is_none());
    assert_eq!(rt.state.picks, [Some("mail".into())]);

    // Escape dismisses with None.
    let (cx, cy) = rt.find("ctx-area").unwrap();
    rt.secondary_down(cx, cy);
    rt.secondary_up(cx, cy);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some());
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);
    assert!(rt.state.popup.is_none());
    assert_eq!(rt.state.picks, [Some("mail".into()), None]);

    // Outside click dismisses with None.
    rt.secondary_down(cx, cy);
    rt.secondary_up(cx, cy);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some());
    rt.pointer_down(5.0, 5.0);
    rt.pointer_up(5.0, 5.0);
    rt.frame(0.0);
    assert!(rt.state.popup.is_none());
    assert_eq!(rt.state.picks, [Some("mail".into()), None, None]);

    // Keyboard navigation (first Down reveals hidden focus on checked item "system", second
    // Down moves to "light") + Enter picks "light"; then type-ahead "d" + Enter picks "dark".
    let (bx, by) = rt.find("picker-btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some());
    rt.key(KeyEvent::from(Key::Down));
    rt.key(KeyEvent::from(Key::Down));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert!(rt.state.popup.is_none());
    assert_eq!(rt.state.theme, "light");
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    rt.key(KeyEvent::from(Key::Text("d".into())));
    rt.key(KeyEvent::from(Key::Enter));
    rt.frame(0.0);
    assert!(rt.state.popup.is_none());
    assert_eq!(rt.state.theme, "dark");

    // Tiny window: 24-row menu clamps inside 240x180 viewport and resize relayout runs 0 view builds (#2308).
    let mut tiny = make_rt((240.0, 180.0));
    tiny.update(|s, _| s.long_list = true);
    tiny.frame(0.0);
    let (tbx, tby) = tiny.find("picker-btn").unwrap();
    tiny.pointer_down(tbx, tby);
    tiny.pointer_up(tbx, tby);
    tiny.frame(0.0);
    assert!(tiny.state.popup.is_some());
    let rect = tiny.presented("pm-menu").expect("clamped menu rect").0;
    assert!(rect[0] >= 0.0 && rect[1] >= 0.0 && rect[0] + rect[2] <= 240.0 && rect[1] + rect[3] <= 180.0, "clamped inside tiny window: {rect:?}");
    let views_before = tiny.state.views.get();
    tiny.set_viewport((260.0, 160.0), 1.0);
    tiny.frame(1.0 / 60.0);
    assert_eq!(tiny.state.views.get(), views_before, "resize with open Menu::from_popup_menu must relayout with 0 view rebuilds (#2308)");
    let rect2 = tiny.presented("pm-menu").expect("re-clamped menu rect").0;
    assert!(rect2[1] + rect2[3] <= 160.0, "re-clamped to new 160pt height: {rect2:?}");
}

#[test]
fn from_popup_menu_clamps_under_roomy_menu_metrics() {
    if rune::popup_menu_supported() {
        return;
    }
    fn roomy_view(s: &Demo, cx: &mut Cx<Demo>) -> El {
        let mut k = Kit::neutral(cx.system_dark());
        k.metrics.menu = Some(crate::MenuMetrics { padding: 12.0, separator_above: 8.0, separator_below: 8.0, ..crate::MenuMetrics::kit(&k) });
        k.metrics.popup_row = Some(crate::PopupRowMetrics { height: 34.0, ..crate::PopupRowMetrics::kit(&k) });
        let mut layer = Vec::new();
        let body = el().key("body").w_full().h_full();
        if let Some(req) = &s.popup {
            let _ = Menu::from_popup_menu("pm", req, |s: &mut Demo, picked, tx: &mut Tx| {
                s.popup = None;
                tx.resolve_popup_menu(picked);
            })
            .build(&k, &mut layer);
        }
        root(body, layer)
    }
    let mut rt = App::new(AppSpec::new("kit-popup-roomy", (260.0, 200.0), Demo::default, roomy_view))
        .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((260.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        let mut m = PopupMenu::new();
        for i in 0..10 {
            if i == 4 { m = m.separator(); }
            m = m.item(PopupItem::new(format!("i{i}"), format!("Item {i}")));
        }
        tx.popup_menu(m, (220.0, 170.0), |_: &mut Demo, _, _| {});
    });
    rt.frame(0.0);
    assert!(rt.state.popup.is_some());
    let rect = rt.presented("pm-menu").expect("roomy clamped menu").0;
    assert!(rect[0] >= 0.0 && rect[1] >= 0.0 && rect[0] + rect[2] <= 260.5 && rect[1] + rect[3] <= 200.5, "clamped: {rect:?}");
}

#[test]
fn rtl_with_anchor_rect_and_positioned_anchor_open_from_start_edge() {
    use crate::{MenuItem, Placement};
    #[derive(Default)]
    struct S { positioned: bool }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut layer = Vec::new();
        let body = el().key("body").w_full().h_full();
        let anchor = if s.positioned { [420.0, 60.0, 120.0, 0.0] } else { [420.0, 60.0, 120.0, 28.0] };
        let gutter = if s.positioned { 0.0 } else { 4.0 };
        let _ = Menu::new("rtl-anchor")
            .with_anchor_rect(anchor)
            .placement(Placement::BottomStart)
            .gutter(gutter)
            .item(MenuItem::new("First"))
            .item(MenuItem::new("Second"))
            .open(true)
            .build(&k, &mut layer);
        root(body, layer).dir(rune::Direction::Rtl)
    }

    // Dropdown anchor_rect: physical [420..540, 60..88] in a 600pt RTL window must NOT mirror
    // to [60..180]; the menu's right edge aligns with the anchor's right (start) edge (540).
    let mut rt = rune::Runtime::new(S { positioned: false }, view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let proxy = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("rtl-anchor-anchor")).unwrap();
    assert!((proxy.rect[0] - 420.0).abs() < 0.5, "anchor proxy must stay unmirrored at x=420: {:?}", proxy.rect);
    let menu = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("rtl-anchor-menu")).unwrap();
    assert!((menu.rect[0] + menu.rect[2] - 540.0).abs() < 1.0, "RTL dropdown aligns right edge with anchor start edge 540: {:?}", menu.rect);
    assert!((menu.rect[1] - 92.0).abs() < 1.0, "dropdown opens below anchor + gutter: {:?}", menu.rect);

    // Positioned anchor_rect: [420, 60, 120, 0] covers from top of anchor, right edge at 540.
    let mut rt = rune::Runtime::new(S { positioned: true }, view, (600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let menu = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("rtl-anchor-menu")).unwrap();
    assert!((menu.rect[0] + menu.rect[2] - 540.0).abs() < 1.0, "RTL positioned menu aligns right edge with anchor start edge 540: {:?}", menu.rect);
    assert!((menu.rect[1] - 60.0).abs() < 1.0, "positioned menu opens at anchor top y=60: {:?}", menu.rect);
}

#[test]
fn from_popup_menu_formats_keycaps_and_positions_from_start_edge_in_rtl() {
    if rune::popup_menu_supported() {
        return;
    }
    fn rtl_view(s: &Demo, cx: &mut Cx<Demo>) -> El {
        let k = Kit::neutral(cx.system_dark());
        let mut layer = Vec::new();
        let body = col().key("body").w_full().h_full().padding(20.0)
            .child(el().key("picker-btn").size(120.0, 28.0).focusable(true).on_press(|s: &mut Demo, tx: &mut Tx| {
                let menu = PopupMenu::picker([("a", "Alpha"), ("b", "Beta")], &s.theme);
                tx.popup_menu(menu, "picker-btn", |_: &mut Demo, _, _| {});
            }))
            .child(el().key("ctx-btn").size(120.0, 28.0).on_press(|_: &mut Demo, tx: &mut Tx| {
                let menu = PopupMenu::new().item(PopupItem::new("reset", "Reset Zoom").key_equivalent("ctrl+alt+0".parse().unwrap()));
                tx.popup_menu(menu, (400.0, 80.0), |_: &mut Demo, _, _| {});
            }));
        if let Some(req) = &s.popup {
            let _ = Menu::from_popup_menu("pm", req, |s: &mut Demo, picked, tx: &mut Tx| {
                s.popup = None;
                tx.resolve_popup_menu(picked);
            }).build(&k, &mut layer);
        }
        root(body, layer).dir(rune::Direction::Rtl)
    }
    let mut rt = App::new(AppSpec::new("kit-popup-rtl", (600.0, 300.0), || Demo { theme: "a".into(), ..Demo::default() }, rtl_view))
        .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((600.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);

    // 1. Positioned picker opens from the trigger's start (right) edge in RTL.
    let btn = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("picker-btn")).unwrap();
    let (bx, by) = rt.find("picker-btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    rt.frame(0.0);
    let menu = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pm-menu")).unwrap();
    let btn_right = btn.rect[0] + btn.rect[2];
    let menu_right = menu.rect[0] + menu.rect[2];
    assert!((menu_right - btn_right).abs() < 1.5, "RTL positioned popup right edge {menu_right} should match trigger start edge {btn_right}");
    rt.key(KeyEvent::from(Key::Escape));
    rt.frame(0.0);

    // 2. Shortcut displays formatted keycaps (not raw accelerator string "ctrl+alt+0").
    let (cx, cy) = rt.find("ctx-btn").unwrap();
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(0.0);
    let shortcut_el = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("shortcut")).expect("shortcut text mounted");
    let expected = "ctrl+alt+0".parse::<rune::Shortcut>().unwrap().menu_keycaps().join(if cfg!(target_os = "macos") { "" } else { "+" });
    assert_eq!(shortcut_el.text.as_deref(), Some(expected.as_str()));
    assert_ne!(shortcut_el.text.as_deref(), Some("ctrl+alt+0"));
}
#[test]
fn from_popup_menu_auto_unmounts_on_blur_and_deferred_pick_without_clearing_state() {
    #[derive(Default)]
    struct KeepState {
        popup: Option<PopupMenuRequest>,
        picks: Vec<Option<String>>,
    }

    fn keep_view(s: &KeepState, cx: &mut Cx<KeepState>) -> El {
        let k = Kit::neutral(cx.system_dark());
        let mut layer = Vec::new();
        if let Some(req) = &s.popup {
            // Deliberately keep `s.popup = Some(..)` to verify `Menu::from_popup_menu` tracks `req.is_open()`.
            Menu::from_popup_menu("pm", req, |_: &mut KeepState, picked, tx: &mut Tx| {
                tx.resolve_popup_menu(picked);
            })
            .build_overlay(&k, &mut layer);
        }
        root(col().key("body").w_full().h_full(), layer)
    }

    let has_item = |rt: &rune::Runtime<KeepState>, key: &str| {
        rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some(key))
    };

    let mut rt = App::new(AppSpec::new("kit-popup-auto-close", (420.0, 320.0), KeepState::default, keep_view))
        .in_window_popup_menus(true)
        .on_popup_menu(|s: &mut KeepState, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((420.0, 320.0), Env::new(true, 1.0));
    rt.window_focus(true);
    rt.frame(0.0);

    // 1. Window blur auto-unmounts the fallback menu even though `s.popup` stays `Some`.
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("copy", "Copy")), (60.0, 60.0), |s: &mut KeepState, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    assert!(rt.state.popup.as_ref().is_some_and(PopupMenuRequest::is_open));
    assert!(has_item(&rt, "pm-item-copy"), "menu item mounts while request is open");

    rt.window_focus(false);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some(), "stored request was not cleared manually");
    assert!(!rt.state.popup.as_ref().unwrap().is_open());
    assert!(!has_item(&rt, "pm-item-copy"), "stale Menu::from_popup_menu unmounts on window blur");
    assert_eq!(rt.state.picks, [None]);

    // 2. Picking an item without clearing `s.popup` still unmounts the modal during DeferredPick and resolves.
    rt.window_focus(true);
    rt.update(|_, tx| {
        tx.popup_menu(PopupMenu::new().item(PopupItem::new("copy", "Copy")), (60.0, 60.0), |s: &mut KeepState, p, _| {
            s.picks.push(p.map(str::to_owned));
        });
    });
    rt.frame(0.0);
    let (ix, iy) = rt.find("pm-item-copy").expect("reopened menu item mounted");
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(0.0);
    assert!(rt.state.popup.is_some());
    assert!(!rt.state.popup.as_ref().unwrap().is_open());
    assert!(!has_item(&rt, "pm-item-copy"), "modal Menu::from_popup_menu unmounts on deferred pick");
    assert_eq!(rt.state.picks, [None, Some("copy".into())]);
}

#[test]
fn in_window_field_menu_keeps_text_input_selection_across_submenu_escape_copy_and_cut() {
    use rune::{Color, PaintCommand, SelectionStyle, TextEdit};
    use crate::TextInput;

    const ACTIVE: Color = Color { r: 0.14, g: 0.44, b: 0.90, a: 1.0 };
    const INACTIVE: Color = Color { r: 0.56, g: 0.56, b: 0.56, a: 1.0 };

    struct FieldApp {
        edit: TextEdit,
        popup: Option<PopupMenuRequest>,
        custom_picks: usize,
    }

    fn field_view(s: &FieldApp, cx: &mut Cx<FieldApp>) -> El {
        let k = Kit::neutral(cx.system_dark());
        let mut layer = Vec::new();
        let body = col().key("body").w_full().h_full().padding(16.0).child(
            TextInput::new(&s.edit)
                .width(Some(240.0))
                .selection_style(
                    SelectionStyle::new(ACTIVE)
                        .ink(Color::WHITE)
                        .inactive(INACTIVE, Some(Color::BLACK)),
                )
                .on_edit(|s: &mut FieldApp| &mut s.edit)
                .field_menu(
                    |_: &mut FieldApp, _, menu: PopupMenu| {
                        menu.separator().submenu(
                            "More",
                            PopupMenu::new().item(PopupItem::new("app:mark", "Mark")),
                        )
                    },
                    |s: &mut FieldApp, id, _, _| {
                        if id == "app:mark" {
                            s.custom_picks += 1;
                        }
                    },
                )
                .build(&k)
                .key("field"),
        );
        if let Some(req) = &s.popup {
            let _ = Menu::from_popup_menu("pm", req, |s: &mut FieldApp, picked, tx: &mut Tx| {
                s.popup = None;
                tx.resolve_popup_menu(picked);
            })
            .build(&k, &mut layer);
        }
        root(body, layer)
    }

    let sel_fills = |rt: &mut rune::Runtime<FieldApp>| -> Vec<([f32; 4], Color)> {
        rt.frame_snapshot(0.0)
            .snapshot
            .commands
            .into_iter()
            .filter_map(|cmd| match cmd {
                PaintCommand::Fill { role: "selection", shape, color, .. } => Some((shape.rect, color)),
                _ => None,
            })
            .collect()
    };
    let caret_count = |rt: &mut rune::Runtime<FieldApp>| -> usize {
        rt.frame_snapshot(0.0)
            .snapshot
            .commands
            .iter()
            .filter(|cmd| matches!(cmd, PaintCommand::Caret { .. }))
            .count()
    };
    let approx_c = |a: Color, b: Color| {
        (a.r - b.r).abs() < 1e-3 && (a.g - b.g).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3
    };
    let right_click_sel = |rt: &mut rune::Runtime<FieldApp>, r: [f32; 4]| {
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
    };
    let click_key = |rt: &mut rune::Runtime<FieldApp>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing {key}"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        rt.frame(0.0);
    };

    let board = rune::clipboard::memory();
    let mut rt = App::new(AppSpec::new(
        "kit-field-menu-selection",
        (460.0, 320.0),
        || FieldApp { edit: TextEdit::new("hello world"), popup: None, custom_picks: 0 },
        field_view,
    ))
    .in_window_popup_menus(true)
    .on_popup_menu(|s: &mut FieldApp, req: PopupMenuRequest, _| s.popup = Some(req))
    .headless_runtime((460.0, 320.0), Env::new(true, 1.0));
    rt.use_clipboard(&board);
    rt.window_focus(true);
    rt.frame(0.0);

    // Focus TextInput and select "hello" (0..5).
    let tb = rt.elements().into_iter().find(|e| e.role == "textbox").expect("textbox");
    rt.pointer_down(tb.rect[0] + 6.0, tb.rect[1] + tb.rect[3] * 0.5);
    rt.pointer_up(tb.rect[0] + 6.0, tb.rect[1] + tb.rect[3] * 0.5);
    rt.frame(0.0);
    rt.update(|s, _| s.edit.set_selection(0, 5));
    rt.frame(0.0);
    let active_fills = sel_fills(&mut rt);
    assert_eq!(active_fills.len(), 1);
    assert!(approx_c(active_fills[0].1, ACTIVE));
    let sel_rect = active_fills[0].0;

    // 1. Right-click inside selection opens in-window Menu::from_popup_menu while keeping selection.
    right_click_sel(&mut rt, sel_rect);
    assert!(rt.state.popup.is_some());
    assert!(!rt.state.edit.focused, "in-window menu takes focus");
    let open_fills = sel_fills(&mut rt);
    assert_eq!(open_fills.len(), 1, "selection remains visible while field menu is open");
    assert!(approx_c(open_fills[0].1, INACTIVE), "selection paints with inactive pair");
    assert_eq!(caret_count(&mut rt), 0, "no caret while menu is open");

    // 2. Opening and focusing the anchored submenu still keeps the field's selection visible.
    let sub_key = rt
        .elements()
        .into_iter()
        .find_map(|e| e.key.filter(|k| k.starts_with("pm-sub-")))
        .expect("More submenu trigger");
    click_key(&mut rt, &sub_key);
    assert!(rt.find("pm-item-app:mark").is_some(), "submenu item mounted");
    rt.update(|_, tx| tx.focus("pm-item-app:mark", true));
    rt.frame(0.0);
    let sub_fills = sel_fills(&mut rt);
    assert_eq!(sub_fills.len(), 1, "selection remains visible while submenu holds focus");
    assert!(approx_c(sub_fills[0].1, INACTIVE));
    assert_eq!(caret_count(&mut rt), 0);

    // 3. Escape closes submenu/menu and returns focus to TextInput with active selection.
    for _ in 0..2 {
        if rt.state.popup.is_none() {
            break;
        }
        rt.key(KeyEvent::from(Key::Escape));
        rt.frame(0.0);
    }
    assert!(rt.state.popup.is_none());
    assert!(rt.state.edit.focused);
    assert_eq!(rt.state.edit.range(), (0, 5));
    assert!(approx_c(sel_fills(&mut rt)[0].1, ACTIVE));

    // 4. Right-click -> Copy copies "hello" and returns focus with selection intact.
    right_click_sel(&mut rt, sel_rect);
    click_key(&mut rt, "pm-item-copy");
    assert!(rt.state.popup.is_none());
    assert!(rt.state.edit.focused);
    assert_eq!(board.content().as_ref().map(|c| c.text()), Some("hello"));
    assert_eq!(rt.state.edit.text, "hello world");
    assert_eq!(rt.state.edit.range(), (0, 5));

    // 5. Right-click -> Cut removes "hello", copies it, and clears the selection fill.
    right_click_sel(&mut rt, sel_rect);
    click_key(&mut rt, "pm-item-cut");
    assert!(rt.state.popup.is_none());
    assert!(rt.state.edit.focused);
    assert_eq!(board.content().as_ref().map(|c| c.text()), Some("hello"));
    assert_eq!(rt.state.edit.text, " world");
    assert!(sel_fills(&mut rt).is_empty());
}

#[test]
fn from_popup_menu_nested_submenu_reclick_stays_open_and_a11y_click_focuses() {
    use rune::a11y::Action;

    let menu = PopupMenu::new()
        .submenu(
            "Share",
            PopupMenu::new()
                .submenu("More", PopupMenu::new().item(PopupItem::new("fax", "Fax")))
                .item(PopupItem::new("mail", "Mail")),
        )
        .submenu("Export", PopupMenu::new().item(PopupItem::new("pdf", "PDF")));

    let mut rt = App::new(AppSpec::new("kit-popup-submenu-reclick", (640.0, 360.0), Demo::default, view))
        .in_window_popup_menus(true)
        .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
        .headless_runtime((640.0, 360.0), Env::new(true, 1.0));
    rt.set_full_keyboard_access(true);
    rt.window_focus(true);
    rt.frame(0.0);

    let tick = |rt: &mut rune::Runtime<Demo>| {
        for _ in 0..4 {
            rt.frame(0.0);
        }
    };
    let click = |rt: &mut rune::Runtime<Demo>, key: &str| {
        let (x, y) = rt.find(key).unwrap_or_else(|| panic!("missing `{key}`"));
        rt.pointer_down(x, y);
        rt.pointer_up(x, y);
        tick(rt);
    };
    let mounted = |rt: &rune::Runtime<Demo>, key: &str| {
        rt.elements().into_iter().any(|e| e.key.as_deref() == Some(key) && !e.exiting)
    };
    let focused = |rt: &rune::Runtime<Demo>| {
        rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
    };

    rt.update(move |_, tx| {
        tx.popup_menu(menu.clone(), (24.0, 24.0), |s: &mut Demo, p, _| s.picks.push(p.map(str::to_owned)));
    });
    tick(&mut rt);

    click(&mut rt, "pm-sub-0");
    assert!(mounted(&rt, "pm-sub-0-0"));
    click(&mut rt, "pm-sub-0-0");
    assert!(mounted(&rt, "pm-item-fax"));

    // Re-clicking open nested or parent submenu rows keeps them open.
    click(&mut rt, "pm-sub-0-0");
    assert!(mounted(&rt, "pm-item-fax"), "re-clicking nested submenu must keep it open");
    click(&mut rt, "pm-sub-0");
    assert!(mounted(&rt, "pm-sub-0-0") && mounted(&rt, "pm-item-fax"));

    // Clicking a sibling submenu closes the previous branch and opens the sibling.
    click(&mut rt, "pm-sub-1");
    assert!(mounted(&rt, "pm-item-pdf") && !mounted(&rt, "pm-sub-0-0"));

    // Park pointer outside menus and exercise assistive Action::Click focus routing.
    rt.pointer_move(620.0, 340.0);
    tick(&mut rt);
    assert!(rt.accessibility_action("pm-sub-0", Action::Click, None));
    tick(&mut rt);
    assert!(mounted(&rt, "pm-sub-0-0") && !mounted(&rt, "pm-item-pdf"));
    assert_eq!(focused(&rt).as_deref(), Some("pm-sub-0-0"));

    assert!(rt.accessibility_action("pm-sub-0-0", Action::Click, None));
    tick(&mut rt);
    assert!(mounted(&rt, "pm-item-fax"));
    assert_eq!(focused(&rt).as_deref(), Some("pm-item-fax"));

    assert!(rt.accessibility_action("pm-sub-0-0", Action::Click, None));
    tick(&mut rt);
    assert!(!mounted(&rt, "pm-item-fax") && mounted(&rt, "pm-sub-0-0"));
    assert_eq!(focused(&rt).as_deref(), Some("pm-sub-0-0"));
    assert!(rt.live_only_warnings().is_empty(), "{:?}", rt.live_only_warnings());
}

#[test]
fn from_popup_menu_forwards_badge_and_leaves_plain_items_unchanged() {
    use rune::rune_json::Value;

    fn find_a11y<'a>(node: &'a Value, key: &str) -> Option<&'a Value> {
        if node.get("key").and_then(Value::as_str) == Some(key) {
            return Some(node);
        }
        node.get("children")
            .and_then(Value::as_array)
            .and_then(|kids| kids.iter().find_map(|child| find_a11y(child, key)))
    }

    let open_menu = |menu: PopupMenu| {
        let mut rt = App::new(AppSpec::new("kit-popup-badge", (480.0, 320.0), Demo::default, view))
            .in_window_popup_menus(true)
            .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
            .headless_runtime((480.0, 320.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.update(move |_, tx| {
            tx.popup_menu(menu.clone(), (24.0, 24.0), |s: &mut Demo, p, _| {
                s.picks.push(p.map(str::to_owned));
            });
        });
        for _ in 0..4 {
            rt.frame(0.0);
        }
        rt
    };
    let snapshot = |rt: &rune::Runtime<Demo>| {
        rt.elements().into_iter().map(|e| (e.path, e.key, e.text)).collect::<Vec<_>>()
    };

    let plain_rt = open_menu(PopupMenu::new().item(PopupItem::new("host", "prod-db")));
    let empty_rt = open_menu(PopupMenu::new().item(PopupItem::new("host", "prod-db").badge("")));
    assert_eq!(snapshot(&plain_rt), snapshot(&empty_rt), "empty badge must match unset badge");
    assert_eq!(plain_rt.accessibility_json(), empty_rt.accessibility_json());
    assert!(!plain_rt.elements().iter().any(|e| e.key.as_deref() == Some("badge")));

    let badged_rt = open_menu(
        PopupMenu::new()
            .item(PopupItem::new("host", "prod-db").badge("offline"))
            .item(PopupItem::new("plain", "Plain")),
    );
    let els = badged_rt.elements();
    let host_row = els.iter().find(|e| e.key.as_deref() == Some("pm-item-host")).expect("host row");
    let plain_row = els.iter().find(|e| e.key.as_deref() == Some("pm-item-plain")).expect("plain row");
    let host_badge = els
        .iter()
        .find(|e| e.key.as_deref() == Some("badge") && e.path.starts_with(&host_row.path))
        .expect("badge chip mounted on host row");
    assert!(
        els.iter().any(|e| e.text.as_deref() == Some("offline") && e.path.starts_with(&host_badge.path)),
        "badge text rendered inside badge chip",
    );
    assert!(
        !els.iter().any(|e| e.key.as_deref() == Some("badge") && e.path.starts_with(&plain_row.path)),
        "plain item must not mount a badge chip",
    );
    let tree = badged_rt.accessibility_json();
    assert_eq!(
        find_a11y(&tree, "pm-item-host").and_then(|n| n.get("description")).and_then(Value::as_str),
        Some("offline"),
    );
    assert_eq!(
        find_a11y(&tree, "pm-item-plain").and_then(|n| n.get("description")).and_then(Value::as_str),
        None,
    );
}

#[test]
fn from_popup_menu_forwards_destructive_to_danger_ink() {
    for dark in [true, false] {
        let mut rt = App::new(AppSpec::new("kit-popup-destructive", (480.0, 320.0), Demo::default, view))
            .in_window_popup_menus(true)
            .on_popup_menu(|s: &mut Demo, req: PopupMenuRequest, _| s.popup = Some(req))
            .headless_runtime((480.0, 320.0), Env::new(dark, 1.0));
        rt.frame(0.0);

        let menu = PopupMenu::new()
            .item(PopupItem::new("copy", "Copy"))
            .item(PopupItem::new("delete", "Delete").destructive(true))
            .item(PopupItem::new("destroy", "Destroy").destructive(true).enabled(false))
            .submenu(
                "More",
                PopupMenu::new()
                    .item(PopupItem::new("export", "Export"))
                    .item(PopupItem::new("reset", "Reset").destructive(true)),
            );
        rt.update(move |_, tx| {
            tx.popup_menu(menu.clone(), (24.0, 24.0), |s: &mut Demo, p, _| {
                s.picks.push(p.map(str::to_owned));
            });
        });
        for _ in 0..4 {
            rt.frame(0.0);
        }

        // Open the "More" submenu via a real pointer click so nested destructive items mount too.
        let (sx, sy) = rt.find("pm-sub-3").expect("More submenu trigger mounted");
        rt.pointer_down(sx, sy);
        rt.pointer_up(sx, sy);
        for _ in 0..4 {
            rt.frame(0.0);
        }

        let kit = Kit::neutral(dark);
        assert_ne!(kit.c.danger.fg, kit.c.text_base, "danger ink must differ from default text ink");
        let els = rt.elements();
        let label_color = |id: &str| {
            let row_key = format!("pm-item-{id}");
            let row = els
                .iter()
                .find(|e| e.key.as_deref() == Some(row_key.as_str()))
                .unwrap_or_else(|| panic!("missing row `{row_key}`"));
            els.iter()
                .find(|e| e.key.as_deref() == Some("label") && e.path.starts_with(&row.path))
                .unwrap_or_else(|| panic!("missing label under `{row_key}`"))
                .text_color
        };

        assert_eq!(label_color("copy"), Some(kit.c.text_base), "dark={dark}: plain item keeps default ink");
        assert_eq!(label_color("delete"), Some(kit.c.danger.fg), "dark={dark}: destructive item uses danger ink");
        assert_eq!(label_color("destroy"), Some(kit.c.text_base), "dark={dark}: disabled destructive item stays muted");
        assert_eq!(label_color("export"), Some(kit.c.text_base), "dark={dark}: plain submenu item keeps default ink");
        assert_eq!(label_color("reset"), Some(kit.c.danger.fg), "dark={dark}: destructive submenu item uses danger ink");
    }
}
