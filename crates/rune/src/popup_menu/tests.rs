use super::*;
use crate::{Color, Cx, El, Env, el};

#[derive(Default)]
struct State { theme: String, picks: Vec<Option<String>>, anchor: Option<PopupAnchor>, hovers: Vec<bool>, extra: bool }

fn theme_menu(selected: &str) -> PopupMenu {
    PopupMenu::picker([("system", "System"), ("light", "Light"), ("dark", "Dark")], selected)
}

fn record(s: &mut State, picked: Option<&str>, _: &mut Tx) {
    s.picks.push(picked.map(str::to_owned));
    if let Some(id) = picked { s.theme = id.into(); }
}

fn view(s: &State, _: &mut Cx<State>) -> El {
    el()
        .child(el().key("theme").size(80.0, 20.0).pin(Some(40.0), Some(30.0), None, None)
            .on_hover_change(|s: &mut State, inside: bool, _: &mut Tx| s.hovers.push(inside))
            .on_press(|s: &mut State, tx: &mut Tx| {
                let anchor = s.anchor.clone().unwrap_or_else(|| "theme".into());
                tx.popup_menu(theme_menu(&s.theme), anchor, record);
            }))
        .children(s.extra.then(|| el().key("extra").size(30.0, 10.0).pin(Some(150.0), Some(5.0), None, None)))
        .child(el().key("canvas").size(100.0, 40.0).pin(Some(0.0), Some(60.0), None, None)
            .on_secondary_press(|_: &mut State, press: PointerPress, tx: &mut Tx| {
                let menu = PopupMenu::new().item(PopupItem::new("copy", "Copy")).separator()
                    .item(PopupItem::new("paste", "Paste").enabled(false))
                    .submenu("More", PopupMenu::new().item(PopupItem::new("share", "Share")));
                tx.popup_menu(menu, press, record);
            }))
}

fn runtime() -> Runtime<State> {
    let mut rt = Runtime::new(State { theme: "system".into(), ..State::default() }, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn click(rt: &mut Runtime<State>, key: &str) {
    let (x, y) = rt.find(key).unwrap();
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

#[test]
fn a_press_handler_asks_for_a_menu_that_opens_over_its_anchor() {
    let mut rt = runtime();
    click(&mut rt, "theme");
    assert_eq!(rt.popup_menu(), Some(&theme_menu("system")));
    let show = rt.take_popup().unwrap().unwrap();
    assert_eq!(show.positioned.as_deref(), Some("system"));
    assert_eq!((show.at, show.min_width), ((40.0, 30.0), 80.0), "the current value covers the button, at least as wide");
    assert_eq!(rt.take_popup(), None, "one menu at a time");

    rt.resolve_popup(Some("dark")).unwrap();
    assert_eq!(rt.state.picks, [Some("dark".to_owned())]);
    assert_eq!(rt.popup_menu(), None);
    rt.frame(0.0);
    assert_eq!(rt.state.theme, "dark");
}

#[test]
fn a_menu_without_a_selection_drops_down_below_its_element() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("a", "A")), "theme", record));
    let show = rt.take_popup().unwrap().unwrap();
    assert_eq!((show.at, show.positioned, show.min_width), ((40.0, 50.0), None, 80.0));
}

#[test]
fn a_context_menu_opens_at_the_press() {
    let mut rt = runtime();
    rt.secondary_down(30.0, 70.0);
    rt.secondary_up(30.0, 70.0);
    rt.frame(0.0);
    let show = rt.take_popup().unwrap().unwrap();
    assert_eq!((show.at, show.positioned, show.min_width), ((30.0, 70.0), None, 0.0));
    assert_eq!(rt.resolve_popup(Some("paste")), Err(PopupMenuError::Disabled("paste".into())));
    assert_eq!(rt.resolve_popup(Some("nope")), Err(PopupMenuError::UnknownItem("nope".into())));
    assert!(rt.popup_menu().is_some(), "a refused answer leaves the menu open");
    rt.resolve_popup(Some("share")).unwrap();
    assert_eq!(rt.state.picks, [Some("share".to_owned())], "submenu items answer too");
    assert_eq!(rt.resolve_popup(None), Err(PopupMenuError::NotOpen));
}

#[test]
fn a_point_anchor_with_a_selection_puts_that_item_under_the_point() {
    let mut rt = runtime();
    rt.state.anchor = Some((5.0, 6.0).into());
    click(&mut rt, "theme");
    let show = rt.take_popup().unwrap().unwrap();
    assert_eq!((show.at, show.positioned.as_deref(), show.min_width), ((5.0, 6.0), Some("system"), 0.0));
}

#[test]
fn a_menu_that_cannot_open_answers_none() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), "missing", record));
    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("a", "A")).item(PopupItem::new("a", "B")), "theme", record));
    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("", "Blank")), "theme", record));
    rt.update(|_, tx| tx.popup_menu(theme_menu("light"), "theme", record));
    rt.open_popup_headless();
    assert_eq!(rt.state.picks, [None, None, None], "a missing anchor, a repeated id and an empty id each answer None");
    assert_eq!(rt.popup_menu(), Some(&theme_menu("light")), "the next valid menu opens");
    assert!(rt.host.popup_is_open());
}

#[test]
fn menus_asked_for_together_open_one_after_another() {
    let mut rt = runtime();
    rt.update(|_, tx| {
        tx.popup_menu(theme_menu("system"), "theme", record);
        tx.popup_menu(theme_menu("dark"), "theme", record);
    });
    rt.open_popup_headless();
    rt.resolve_popup(None).unwrap();
    assert_eq!(rt.popup_menu(), Some(&theme_menu("dark")));
    assert!(!rt.host.popup_is_open(), "the next waits for the host to open it");
    rt.open_popup_headless();
    rt.resolve_popup(Some("light")).unwrap();
    assert_eq!(rt.state.picks, [None, Some("light".to_owned())]);
}

#[test]
fn a_pick_can_ask_for_the_next_menu() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), "theme", |s: &mut State, picked, tx: &mut Tx| {
        record(s, picked, tx);
        tx.popup_menu(theme_menu("dark"), "theme", record);
    }));
    rt.open_popup_headless();
    rt.resolve_popup(Some("dark")).unwrap();
    assert_eq!(rt.popup_menu(), Some(&theme_menu("dark")));
}

#[test]
fn clones_of_a_tx_share_one_request() {
    let mut tx = Tx::default();
    tx.popup_menu(theme_menu("system"), "theme", record);
    let clone = tx.clone();
    assert!(clone.cold().unwrap().popups[0].take().is_some());
    assert!(tx.cold().unwrap().popups[0].take().is_none(), "taken once, whichever clone the runtime reads");
}

#[test]
fn the_tree_shows_the_open_menu() {
    let mut rt = runtime();
    assert!(crate::tooling::tree_json(&rt, 0.0).get("popupMenu").is_none());
    rt.update(|_, tx| tx.popup_menu(PopupMenu::new().item(PopupItem::new("copy", "Copy").checked(true).symbol("doc.on.doc")
        .key_equivalent("super+c".parse().unwrap())).separator(), (3.0, 4.0), record));
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), "theme", record));
    rt.open_popup_headless();
    let tree = crate::tooling::tree_json(&rt, 0.0);
    let menu = &tree["popupMenu"];
    assert_eq!(menu["open"], true);
    assert_eq!(menu["queued"], 1);
    assert_eq!(menu["anchor"], json!({ "x": 3.0, "y": 4.0 }));
    assert_eq!(menu["items"][0]["id"], "copy");
    assert_eq!(menu["items"][0]["checked"], true);
    assert_eq!(menu["items"][0]["symbol"], "doc.on.doc");
    assert!(menu["items"][0]["keyEquivalent"].is_string());
    assert_eq!(menu["items"][1], json!({ "separator": true }));
}

#[test]
fn a_window_going_away_answers_every_waiting_menu_none_once() {
    let mut rt = runtime();
    let mut presenter = Presenter::default();
    rt.update(|_, tx| {
        tx.popup_menu(theme_menu("system"), "theme", record);
        // A dismissal that asks again is answered too.
        tx.popup_menu(theme_menu("dark"), "theme", |s: &mut State, picked, tx: &mut Tx| {
            record(s, picked, tx);
            tx.popup_menu(theme_menu("light"), "theme", record);
        });
    });
    rt.open_popup_headless();
    // The menu that was showing gives its answer only after the window went away.
    let showing = Rc::new(Session::default());
    presenter.session = Some(Box::new(showing.clone()));
    presenter.cancel(&mut rt);
    assert_eq!(rt.state.picks, [None, None, None]);
    assert_eq!(rt.popup_menu(), None);
    assert!(!rt.host.popup_is_open());
    assert!(showing.is_cancelled(), "a tracking menu stops, and one not yet up never opens");

    showing.resolve(Some("dark".into()), None);
    assert!(!presenter.answer(&mut rt), "a late answer doesn't call back a second time");
    presenter.cancel(&mut rt);
    assert_eq!(rt.state.picks, [None, None, None]);
}

#[test]
fn a_callback_that_always_asks_again_cannot_hold_a_closing_window() {
    fn again(s: &mut State, picked: Option<&str>, tx: &mut Tx) {
        record(s, picked, tx);
        tx.popup_menu(theme_menu("system"), "theme", again);
    }
    let mut rt = runtime();
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), "theme", again));
    rt.cancel_popups();
    assert_eq!(rt.state.picks.len(), 64);
    assert_eq!(rt.popup_menu(), None);
}

#[test]
fn a_menu_from_a_press_ends_the_hover_in_that_frame() {
    let mut rt = runtime();
    let (x, y) = rt.find("theme").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.hovers, [true]);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    assert!(rt.popup_menu().is_some());
    assert_eq!(rt.state.hovers, [true, false], "the hover ends with the frame that asked for the menu");
    assert_eq!((rt.pointer(), rt.pressing()), (None, false), "nothing draws hovered or pressed under the menu");
}

#[test]
fn a_menu_from_an_update_ends_the_hover_when_it_opens() {
    let mut rt = runtime();
    let (x, y) = rt.find("theme").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.0);
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), (x, y), record));
    rt.open_popup_headless();
    assert_eq!(rt.pointer(), None);
    rt.frame(0.0);
    assert_eq!(rt.state.hovers, [true, false]);
}

#[test]
fn a_menu_a_pick_asks_for_waits_for_the_element_the_pick_mounts() {
    let mut rt = runtime();
    rt.update(|_, tx| tx.popup_menu(theme_menu("system"), "theme", |s: &mut State, picked, tx: &mut Tx| {
        record(s, picked, tx);
        s.extra = true;
        tx.popup_menu(theme_menu("dark"), "extra", record);
    }));
    rt.frame(0.0);
    assert!(!rt.popup_waits_for_layout(), "the frame committed");
    rt.open_popup_headless();
    rt.resolve_popup(Some("dark")).unwrap();
    assert!(rt.popup_waits_for_layout(), "\"extra\" mounts with the next commit");
    rt.frame(0.0);
    assert!(!rt.popup_waits_for_layout());
    let show = rt.take_popup().unwrap().unwrap();
    assert_eq!((show.at, show.min_width), ((150.0, 5.0), 30.0));
    assert_eq!(rt.state.picks, [Some("dark".to_owned())]);
}

#[test]
fn support_is_macos_and_windows() {
    assert_eq!(popup_menu_supported(), cfg!(any(target_os = "macos", target_os = "windows")));
}

#[test]
fn a_session_cancelled_before_it_opens_never_opens_or_answers() {
    let session = Session::default();
    assert!(session.cancel().is_none(), "nothing tracks yet, so nothing stops");
    assert!(!session.begin(), "a cancelled menu never comes up");
    assert!(!session.resolve(Some("dark".into()), Some((1.0, 2.0))), "its late answer is dropped");
    assert!(session.take_answer().is_none());
}

#[test]
fn a_resolved_session_hands_over_its_answer_and_pointer_once() {
    let session = Session::default();
    assert!(session.begin());
    assert!(!session.begin(), "it comes up once");
    session.tracking(None);
    assert!(session.resolve(Some("dark".into()), Some((3.0, 4.0))));
    assert!(!session.resolve(None, None), "the first answer stands");
    assert_eq!(session.take_answer(), Some((Some("dark".into()), Some((3.0, 4.0)))));
    assert!(session.take_answer().is_none() && session.is_cancelled());
    assert!(session.cancel().is_none(), "a closed menu has nothing to stop");
}

#[test]
fn entries_and_selected_id_expose_items_separators_submenus_and_metadata() {
    let empty = PopupMenu::new();
    assert!(empty.entries().is_empty());
    assert_eq!(empty.selected_id(), None);

    let shortcut: Shortcut = "mod+c".parse().unwrap();
    let nested = PopupMenu::new().item(PopupItem::new("deep", "Deep"));
    let menu = PopupMenu::new()
        .items([PopupItem::new("copy", "Copy").checked(true).key_equivalent(shortcut.clone()).symbol("doc.on.doc")])
        .separator()
        .item(PopupItem::new("paste", "Paste").enabled(false))
        .submenu("More", PopupMenu::new().item(PopupItem::new("share", "Share")).submenu("Nested", nested))
        .submenu_enabled("Disabled", PopupMenu::new().item(PopupItem::new("hidden", "Hidden")), false)
        .selected("copy");

    assert_eq!(menu.selected_id(), Some("copy"));
    assert_eq!(menu.entries().len(), 5);
    match &menu.entries()[0] {
        PopupEntry::Item(item) => {
            assert_eq!(item.id(), "copy");
            assert_eq!(item.title(), "Copy");
            assert!(item.is_enabled());
            assert!(item.is_checked());
            assert_eq!(item.key_equivalent_shortcut(), Some(&shortcut));
            assert_eq!(item.symbol_name(), Some("doc.on.doc"));
        }
        other => panic!("expected item at index 0, got {other:?}"),
    }
    assert_eq!(menu.entries()[1], PopupEntry::Separator);
    match &menu.entries()[2] {
        PopupEntry::Item(item) => {
            assert_eq!(item.id(), "paste");
            assert!(!item.is_enabled());
            assert!(!item.is_checked());
            assert_eq!(item.key_equivalent_shortcut(), None);
            assert_eq!(item.symbol_name(), None);
        }
        other => panic!("expected item at index 2, got {other:?}"),
    }
    match &menu.entries()[3] {
        PopupEntry::Submenu { title, menu: sub, enabled } => {
            assert_eq!(title, "More");
            assert!(*enabled);
            assert_eq!(sub.entries().len(), 2);
            assert!(matches!(&sub.entries()[0], PopupEntry::Item(i) if i.id() == "share"));
            assert!(matches!(&sub.entries()[1], PopupEntry::Submenu { title, menu, enabled: true } if title == "Nested" && menu.entries().len() == 1));
        }
        other => panic!("expected enabled submenu at index 3, got {other:?}"),
    }
    match &menu.entries()[4] {
        PopupEntry::Submenu { title, menu: sub, enabled } => {
            assert_eq!(title, "Disabled");
            assert!(!*enabled);
            assert_eq!(sub.entries().len(), 1);
        }
        other => panic!("expected disabled submenu at index 4, got {other:?}"),
    }
}

#[test]
fn headless_runtime_can_inspect_open_popup_menu_entries_and_selected_id() {
    let mut rt = runtime();
    click(&mut rt, "theme");
    let picker = rt.popup_menu().expect("picker menu open");
    assert_eq!(picker.selected_id(), Some("system"));
    let picker_items: Vec<(&str, &str, bool, bool)> = picker.entries().iter().filter_map(|e| match e {
        PopupEntry::Item(i) => Some((i.id(), i.title(), i.is_enabled(), i.is_checked())),
        _ => None,
    }).collect();
    assert_eq!(picker_items, [
        ("system", "System", true, true),
        ("light", "Light", true, false),
        ("dark", "Dark", true, false),
    ]);
    rt.resolve_popup(None).unwrap();

    rt.secondary_down(30.0, 70.0);
    rt.secondary_up(30.0, 70.0);
    rt.frame(0.0);
    let ctx = rt.popup_menu().expect("context menu open");
    assert_eq!(ctx.selected_id(), None);
    assert_eq!(ctx.entries().len(), 4);
    assert!(matches!(&ctx.entries()[0], PopupEntry::Item(i) if i.id() == "copy" && i.is_enabled()));
    assert!(matches!(&ctx.entries()[1], PopupEntry::Separator));
    assert!(matches!(&ctx.entries()[2], PopupEntry::Item(i) if i.id() == "paste" && !i.is_enabled()));
    assert!(matches!(&ctx.entries()[3], PopupEntry::Submenu { title, menu, enabled: true }
        if title == "More" && matches!(menu.entries(), [PopupEntry::Item(i)] if i.id() == "share")));
    rt.resolve_popup(Some("copy")).unwrap();
    assert!(rt.popup_menu().is_none());
}

#[test]
fn a_style_reaches_the_menu_json_with_only_what_it_sets() {
    let plain = PopupMenu::new().item(PopupItem::new("open", "Open"));
    assert!(plain.to_json().get("style").is_none());
    let style = PopupMenuStyle::new().background(Color::BLACK).highlight(Color::WHITE.alpha(0.5))
        .font_family("  \"Inter, sans-serif ").corner_radius(0.0).padding(-2.0).font_size(f32::NAN).line_height(0.0);
    let inner = PopupMenu::new().item(PopupItem::new("share", "Share")).style(PopupMenuStyle::new().text(Color::BLACK));
    let v = plain.submenu("More", inner).style(style).to_json();
    assert_eq!(v["style"], rune_json::json!({
        "bg": "#000000ff", "hover": "#ffffff80", "fontFamily": "\"Inter, sans-serif", "padding": 0.0, "radius": 0.0,
    }));
    // A submenu draws with the top menu's style, so its own isn't sent.
    assert!(v["items"][1]["menu"].get("style").is_none());
}

#[test]
fn popup_menu_dark_scheme_honors_color_scheme_when_root_has_no_opaque_fill() {
    // Root has no fill (as with rune_kit::root) and OS is dark: ColorScheme::Light must win.
    let mut rt = runtime();
    assert_eq!(rt.backdrop_dark(), None);
    assert!(rt.surface_dark(), "System scheme with no root fill follows system_dark=true");

    rt.update(|_, tx| {
        tx.set_color_scheme(crate::ColorScheme::Light);
        tx.popup_menu(theme_menu("light"), "theme", record);
    });
    assert!(!rt.surface_dark(), "popup menu must open light under ColorScheme::Light without an opaque root fill");
    assert!(rt.take_popup().unwrap().is_some());
    rt.resolve_popup(None).unwrap();

    // Transparent window (Mica/Acrylic/vibrancy) on a light OS with ColorScheme::Dark: must open dark.
    rt.set_system_dark(false);
    rt.core_mut().transparent = true;
    rt.update(|_, tx| {
        tx.set_color_scheme(crate::ColorScheme::Dark);
        tx.popup_menu(theme_menu("dark"), "theme", record);
    });
    assert_eq!(rt.backdrop_dark(), None);
    assert!(rt.surface_dark(), "popup menu on transparent window must open dark under ColorScheme::Dark");
    assert!(rt.take_popup().unwrap().is_some());
    rt.resolve_popup(None).unwrap();

    // Opaque painted root under ColorScheme::System still steers popup polarity to match the canvas.
    let mut painted = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| el().w_full().h_full().fill(Color { r: 0.95, g: 0.95, b: 0.96, a: 1.0 }),
        (200.0, 120.0),
        Env::new(true, 1.0),
    );
    painted.frame(0.0);
    assert_eq!(painted.backdrop_dark(), Some(false));
    assert!(!painted.surface_dark());
}

#[test]
fn submenu_open_path_is_shared_across_clones_and_ignored_by_partial_eq() {
    use crate::{App, AppSpec};

    #[derive(Default)]
    struct S {
        requests: Vec<PopupMenuRequest>,
    }

    let mut rt = App::new(AppSpec::new("submenu-path", (240.0, 160.0), S::default, |_, _| el()))
        .in_window_popup_menus(true)
        .on_popup_menu(|s: &mut S, req: PopupMenuRequest, _| s.requests.push(req))
        .headless_runtime((240.0, 160.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let open_nested = |rt: &mut Runtime<S>| {
        rt.update(|_, tx| {
            let menu = PopupMenu::new()
                .item(PopupItem::new("copy", "Copy"))
                .submenu(
                    "Export",
                    PopupMenu::new().submenu(
                        "Image",
                        PopupMenu::new().item(PopupItem::new("png", "PNG")),
                    ),
                );
            tx.popup_menu(menu, (24.0, 24.0), |_: &mut S, _, _| {});
        });
        rt.frame(0.0);
    };

    open_nested(&mut rt);
    let req1 = rt.state.requests.pop().expect("first request delivered");
    let clone1 = req1.clone();
    assert!(req1.submenu_open_path().borrow().is_empty());

    // Mutating through one clone updates the shared path seen by all clones of that request.
    req1.submenu_open_path().borrow_mut().extend_from_slice(&[1, 0]);
    assert_eq!(*clone1.submenu_open_path().borrow(), [1, 0]);
    assert_eq!(req1, clone1, "PartialEq ignores presentation-only submenu_open_path");

    // A separate delivery of the same menu starts with an independent empty path yet compares equal.
    rt.update(|_, tx| tx.resolve_popup_menu(None));
    rt.frame(0.0);
    open_nested(&mut rt);
    let req2 = rt.state.requests.pop().expect("second request delivered");
    assert!(req2.submenu_open_path().borrow().is_empty());
    assert_eq!(req1, req2, "distinct deliveries with different submenu paths still compare equal");

    // Short-lived borrows allow clean sequential reads and updates.
    let snapshot = req1.submenu_open_path().borrow().clone();
    assert_eq!(snapshot, [1, 0]);
    req1.submenu_open_path().borrow_mut().clear();
    assert!(clone1.submenu_open_path().borrow().is_empty());
}

#[test]
fn badge_builder_suppresses_empty_serializes_json_and_formats_fallback() {
    use std::borrow::Cow;

    assert_eq!(PopupItem::new("plain", "Plain").badge_text(), None);
    assert_eq!(PopupItem::new("empty", "Empty").badge("").badge_text(), None);
    assert_eq!(PopupItem::new("host", "prod-db").badge("offline").badge_text(), Some("offline"));
    assert_eq!(PopupItem::new("cleared", "Cleared").badge("offline").badge("").badge_text(), None);

    let json = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("empty", "Empty").badge(""))
        .item(PopupItem::new("host", "prod-db").badge("offline"))
        .to_json();
    let items = json["items"].as_array().expect("items array");
    assert_eq!(items[0].get("badge"), None);
    assert_eq!(items[1].get("badge"), None);
    assert_eq!(items[2]["badge"], "offline");

    assert!(matches!(format_title_with_badge("prod-db", None), Cow::Borrowed("prod-db")));
    assert!(matches!(format_title_with_badge("prod-db", Some("")), Cow::Borrowed("prod-db")));
    assert_eq!(format_title_with_badge("prod-db", Some("offline")), "prod-db (offline)");
}

#[test]
fn popup_item_shortcut_hint_is_independent_and_serializes_when_nonempty() {
    let sc: crate::Shortcut = "ctrl+shift+p".parse().unwrap();
    let both = PopupItem::new("pal", "Command Palette")
        .shortcut_hint("Ctrl+Shift+P / F1")
        .key_equivalent(sc.clone());
    assert_eq!(both.shortcut_hint_text(), Some("Ctrl+Shift+P / F1"));
    assert_eq!(both.key_equivalent_shortcut(), Some(&sc));

    let cleared = both.clone().shortcut_hint("");
    assert_eq!(cleared.shortcut_hint_text(), None);
    assert_eq!(cleared.key_equivalent_shortcut(), Some(&sc));

    let json = PopupMenu::new()
        .item(PopupItem::new("plain", "Plain"))
        .item(PopupItem::new("empty", "Empty").shortcut_hint(""))
        .item(both)
        .to_json();
    let items = json["items"].as_array().expect("items array");
    assert_eq!(items[0].get("shortcutHint"), None);
    assert_eq!(items[1].get("shortcutHint"), None);
    assert_eq!(items[2]["shortcutHint"], "Ctrl+Shift+P / F1");
    assert!(items[2]["keyEquivalent"].is_string());
}

#[test]
fn popup_submenu_and_native_menu_item_badges_normalize_and_serialize() {
    let sub = PopupMenu::new()
        .badge("offline")
        .item(PopupItem::new("reconnect", "Reconnect"));
    assert_eq!(sub.badge_text(), Some("offline"));
    assert_eq!(sub.clone().badge("").badge_text(), None);

    let json = PopupMenu::new()
        .submenu("plain", PopupMenu::new().item(PopupItem::new("a", "A")))
        .submenu("empty", PopupMenu::new().badge("").item(PopupItem::new("b", "B")))
        .submenu("prod-db", sub)
        .to_json();
    let items = json["items"].as_array().expect("items array");
    assert_eq!(items[0].get("badge"), None);
    assert_eq!(items[1].get("badge"), None);
    assert_eq!(items[2]["badge"], "offline");

    fn noop(_: &mut (), _: &mut crate::Tx) {}
    let leaf = crate::MenuItem::new("prod-db", noop).badge("unreachable");
    assert_eq!(leaf.badge_text(), Some("unreachable"));
    assert_eq!(leaf.badge("").badge_text(), None);
}
