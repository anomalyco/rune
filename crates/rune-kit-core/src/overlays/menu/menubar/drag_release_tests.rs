use rune::{
    Cx, El, Env, HasPopup, MenuItem as NativeMenuItem, Runtime, TextEdit, TextStyle, col, el,
    text_input,
};

use super::{Menubar, MenubarMenu, MenubarState};
use crate::{Kit, Menu, MenuEntry, MenuItem, root};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(0.0);
}

fn dwell<S: 'static>(rt: &mut Runtime<S>, frames: usize) {
    for _ in 0..frames {
        rt.frame(1.0 / 60.0);
    }
}

fn live_el<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting)
}

fn focused_key<S: 'static>(rt: &Runtime<S>) -> Option<String> {
    rt.elements().into_iter().find(|e| e.focused).and_then(|e| e.key)
}

fn drag_to<S: 'static>(rt: &mut Runtime<S>, from: (f32, f32), key: &str) -> (f32, f32) {
    let to = rt.find(key).unwrap_or_else(|| panic!("missing element `{key}`"));
    for step in 1..=8 {
        let t = step as f32 / 8.0;
        rt.pointer_move(from.0 + (to.0 - from.0) * t, from.1 + (to.1 - from.1) * t);
        rt.frame(1.0 / 60.0);
    }
    to
}

struct DragApp {
    open: Option<String>,
    share_open: bool,
    cloud_open: bool,
    dual_open: bool,
    wrap: bool,
    sort_by_name: bool,
    keyboard_focus_only: bool,
    return_to_editor: bool,
    editor: TextEdit,
    ran: Vec<&'static str>,
    canvas_clicks: usize,
}

impl Default for DragApp {
    fn default() -> Self {
        Self {
            open: None,
            share_open: false,
            cloud_open: false,
            dual_open: false,
            wrap: false,
            sort_by_name: false,
            keyboard_focus_only: false,
            return_to_editor: false,
            editor: TextEdit::new("hello"),
            ran: Vec::new(),
            canvas_clicks: 0,
        }
    }
}

fn drag_view(s: &DragApp, cx: &mut Cx<DragApp>) -> El {
    if s.keyboard_focus_only {
        cx.keyboard_focus_only();
    }
    let k = Kit::neutral(true);
    let mut layer = Vec::new();

    let cloud = vec![MenuEntry::item(
        MenuItem::new("Drive").key("cloud-drive").on_select(|s: &mut DragApp| {
            s.ran.push("cloud-drive");
            s.open = None;
        }),
    )];
    let share = vec![
        MenuEntry::item(MenuItem::new("Mail").key("share-mail").on_select(|s: &mut DragApp| {
            s.ran.push("share-mail");
            s.open = None;
        })),
        MenuEntry::item(
            MenuItem::new("Cloud")
                .key("share-cloud")
                .submenu(cloud, s.cloud_open)
                .on_submenu(|s: &mut DragApp, open| s.cloud_open = open),
        ),
    ];
    let dual_sub = vec![MenuEntry::item(
        MenuItem::new("Child").key("dual-child").on_select(|s: &mut DragApp| {
            s.ran.push("dual-child");
            s.open = None;
        }),
    )];

    let file = Menu::new("file")
        .item(MenuItem::new("New").key("file-new").on_select(|s: &mut DragApp| {
            s.ran.push("file-new");
            s.open = None;
        }))
        .separator_keyed("file-sep")
        .item(
            MenuItem::new("Read-only")
                .key("file-disabled")
                .disabled(true)
                .on_select(|s: &mut DragApp| s.ran.push("file-disabled")),
        )
        .item(
            MenuItem::new("Unavailable")
                .key("file-aria-disabled")
                .aria_disabled(true)
                .on_select(|s: &mut DragApp| s.ran.push("file-aria-disabled")),
        )
        .item(
            MenuItem::new("Share")
                .key("file-share")
                .submenu(share, s.share_open)
                .on_submenu(|s: &mut DragApp, open| s.share_open = open),
        )
        .item(
            MenuItem::new("Dual")
                .key("file-dual")
                .submenu(dual_sub, s.dual_open)
                .on_submenu(|s: &mut DragApp, open| s.dual_open = open)
                .on_select(|s: &mut DragApp| s.ran.push("file-dual")),
        );

    let edit = Menu::new("edit").item(MenuItem::new("Undo").key("edit-undo").on_select(
        |s: &mut DragApp| {
            s.ran.push("edit-undo");
            s.open = None;
        },
    ));

    let view_menu = Menu::new("view")
        .item(
            MenuItem::new("Word Wrap")
                .key("view-wrap")
                .checked(s.wrap)
                .on_select(|s: &mut DragApp| {
                    s.wrap = !s.wrap;
                    s.ran.push("view-wrap");
                    s.open = None;
                }),
        )
        .item(
            MenuItem::new("Sort by Name")
                .key("view-sort")
                .radio(s.sort_by_name)
                .on_select(|s: &mut DragApp| {
                    s.sort_by_name = true;
                    s.ran.push("view-sort");
                    s.open = None;
                }),
        );

    let mut bar = Menubar::new("bar")
        .open(s.open.as_deref())
        .on_open_change(|s: &mut DragApp, open| s.open = open.map(str::to_owned))
        .menu(MenubarMenu::new("File", file))
        .menu(MenubarMenu::new("Edit", edit))
        .menu(MenubarMenu::new("View", view_menu));
    if s.return_to_editor {
        bar = bar.focus_return("editor");
    }
    let bar_el = bar.build(&k, &mut layer);

    let editor = text_input(&s.editor, TextStyle::new(13.0, 400.0))
        .key("editor")
        .size(200.0, 28.0)
        .single_line()
        .on_edit(|s: &mut DragApp| &mut s.editor);
    let canvas = el()
        .key("canvas")
        .size(640.0, 300.0)
        .on_press(|s: &mut DragApp| s.canvas_clicks += 1);

    root(col().size(640.0, 420.0).child(bar_el).child(editor).child(canvas), layer)
}

fn mount(app: DragApp) -> Runtime<DragApp> {
    let mut rt = Runtime::new(app, drag_view, (640.0, 420.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt
}

fn press_trigger(rt: &mut Runtime<DragApp>, key: &str) -> (f32, f32) {
    let pt = rt.find(key).unwrap_or_else(|| panic!("missing trigger `{key}`"));
    rt.pointer_move(pt.0, pt.1);
    settle(rt);
    rt.pointer_down(pt.0, pt.1);
    settle(rt);
    assert!(rt.pressing(), "primary button must stay held");
    pt
}

#[test]
fn press_drag_release_runs_top_level_submenu_nested_and_switched_commands() {
    let mut rt = mount(DragApp::default());

    // Top-level command.
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-new");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new"]);
    assert_eq!(rt.state.open, None);

    // Submenu command.
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-share");
    dwell(&mut rt, 20);
    assert!(rt.state.share_open);
    let at = drag_to(&mut rt, at, "share-mail");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new", "share-mail"]);
    assert_eq!(rt.state.open, None);
    assert!(!rt.state.share_open);

    // Nested submenu command.
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-share");
    dwell(&mut rt, 20);
    let at = drag_to(&mut rt, at, "share-cloud");
    dwell(&mut rt, 20);
    assert!(rt.state.cloud_open);
    let at = drag_to(&mut rt, at, "cloud-drive");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new", "share-mail", "cloud-drive"]);
    assert_eq!(rt.state.open, None);
    assert!(!rt.state.share_open && !rt.state.cloud_open);

    // Slide to a sibling menu bar title, then drag down and release on its command.
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "edit-trigger");
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("edit"));
    let at = drag_to(&mut rt, at, "edit-undo");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new", "share-mail", "cloud-drive", "edit-undo"]);
    assert_eq!(rt.state.open, None);

    // Checkbox and radio menu items also activate on press-drag-release.
    let start = press_trigger(&mut rt, "view-trigger");
    let at = drag_to(&mut rt, start, "view-wrap");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert!(rt.state.wrap);

    let start = press_trigger(&mut rt, "view-trigger");
    let at = drag_to(&mut rt, start, "view-sort");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert!(rt.state.sort_by_name);
}

#[test]
fn press_drag_release_ignores_trigger_disabled_separator_submenu_and_outside() {
    // Normal click-and-release on the trigger keeps the menu open.
    let mut rt = mount(DragApp::default());
    let start = press_trigger(&mut rt, "file-trigger");
    rt.pointer_up(start.0, start.1);
    settle(&mut rt);
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.ran.is_empty());

    // Disabled, aria-disabled, separator, and dual submenu+on_select rows do not fire or close.
    for target in ["file-disabled", "file-aria-disabled", "file-sep", "file-dual"] {
        let mut rt = mount(DragApp::default());
        let start = press_trigger(&mut rt, "file-trigger");
        let at = drag_to(&mut rt, start, target);
        rt.pointer_up(at.0, at.1);
        settle(&mut rt);
        assert!(rt.state.ran.is_empty(), "releasing on `{target}` must not run a command");
        assert_eq!(rt.state.open.as_deref(), Some("file"), "releasing on `{target}` must keep menu open");
    }

    // Releasing on an already-open submenu trigger keeps both the menu and submenu open.
    let mut rt = mount(DragApp::default());
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-share");
    dwell(&mut rt, 20);
    assert!(rt.state.share_open);
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert!(rt.state.ran.is_empty());
    assert_eq!(rt.state.open.as_deref(), Some("file"));
    assert!(rt.state.share_open && live_el(&rt, "share-mail").is_some());

    // Dragging to a command and then back onto the trigger before releasing does not run it.
    let mut rt = mount(DragApp::default());
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-new");
    let back = drag_to(&mut rt, at, "file-trigger");
    rt.pointer_up(back.0, back.1);
    settle(&mut rt);
    assert!(rt.state.ran.is_empty());
    assert_eq!(rt.state.open.as_deref(), Some("file"));

    // Dragging outside onto the canvas does not click the canvas.
    let mut rt = mount(DragApp::default());
    let start = press_trigger(&mut rt, "file-trigger");
    rt.pointer_move(start.0 + 400.0, start.1 + 300.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(start.0 + 400.0, start.1 + 300.0);
    settle(&mut rt);
    assert_eq!(rt.state.canvas_clicks, 0);
    assert!(rt.state.ran.is_empty());
}

#[test]
fn press_drag_release_works_with_from_menu_items_bar() {
    #[derive(Default)]
    struct App {
        menus: MenubarState,
        ran: Vec<&'static str>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let right = NativeMenuItem::new("Align right edges", |s: &mut App, _| {
            s.ran.push("right");
        })
        .id("right");
        let items = [
            NativeMenuItem::new("Group", |s: &mut App, _| s.ran.push("group"))
                .id("group")
                .menu("Arrange"),
            NativeMenuItem::submenu("Align", [right]).menu("Arrange"),
        ];
        let mut layer = Vec::new();
        let bar = Menubar::from_menu_items("bar", &items, &s.menus, |s: &mut App| &mut s.menus)
            .build(&Kit::neutral(true), &mut layer);
        root(col().size(400.0, 300.0).child(bar), layer)
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 300.0), Env::new(true, 1.0));
    settle(&mut rt);

    // Top-level command in `from_menu_items`.
    let start = rt.find("bar-menu-Arrange-trigger").expect("Arrange trigger");
    rt.pointer_move(start.0, start.1);
    rt.pointer_down(start.0, start.1);
    settle(&mut rt);
    let at = drag_to(&mut rt, start, "bar-item-group");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["group"]);
    assert!(!rt.state.menus.is_open());

    // Submenu command in `from_menu_items`.
    rt.pointer_move(start.0, start.1);
    rt.pointer_down(start.0, start.1);
    settle(&mut rt);
    let at = drag_to(&mut rt, start, "bar-sub-0-1");
    dwell(&mut rt, 20);
    let at = drag_to(&mut rt, at, "bar-item-right");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["group", "right"]);
    assert!(!rt.state.menus.is_open());
}

#[test]
fn press_drag_release_respects_focus_return_and_keyboard_focus_only() {
    let mut rt = mount(DragApp { keyboard_focus_only: true, ..DragApp::default() });
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-new");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new"]);
    assert_eq!(focused_key(&rt), None);

    let mut rt = mount(DragApp { return_to_editor: true, ..DragApp::default() });
    rt.update(|_, tx| tx.focus("editor", true));
    settle(&mut rt);
    let start = press_trigger(&mut rt, "file-trigger");
    let at = drag_to(&mut rt, start, "file-new");
    rt.pointer_up(at.0, at.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, ["file-new"]);
    assert_eq!(focused_key(&rt).as_deref(), Some("editor"));
}

#[test]
fn non_menu_press_on_down_and_lost_release_do_not_run_menu_items() {
    #[derive(Default)]
    struct S {
        ran: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().key("tab").role("tab").size(80.0, 24.0).press_on_down().on_press(|_: &mut S| {}))
            .child(
                el().key("menu-btn")
                    .role("button")
                    .has_popup(HasPopup::Menu)
                    .size(80.0, 24.0)
                    .press_on_down()
                    .on_press(|_: &mut S| {}),
            )
            .child(
                col().role("menu").child(
                    el().key("item")
                        .role("menuitem")
                        .size(80.0, 24.0)
                        .on_press(|s: &mut S| s.ran += 1),
                ),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (200.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    let tab = rt.find("tab").unwrap();
    let btn = rt.find("menu-btn").unwrap();
    let item = rt.find("item").unwrap();

    // Non-menu `press_on_down` (no `HasPopup::Menu`) must not trigger an inline menu item.
    rt.pointer_move(tab.0, tab.1);
    rt.pointer_down(tab.0, tab.1);
    rt.pointer_move(item.0, item.1);
    rt.pointer_up(item.0, item.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, 0);

    // A lost platform release from a menu trigger must not invoke the command under the pointer.
    rt.pointer_move(btn.0, btn.1);
    rt.pointer_down(btn.0, btn.1);
    rt.pointer_move(item.0, item.1);
    rt.pointer_release_lost(item.0, item.1);
    settle(&mut rt);
    assert_eq!(rt.state.ran, 0);
}
