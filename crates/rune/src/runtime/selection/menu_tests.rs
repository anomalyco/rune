use std::rc::Rc;
use std::sync::Arc;

use crate::el::Handlers;
use crate::{
    Cx, El, Env, GrowthSpec, Image, ImageCache, ImageMenu, Key, KeyEvent, Link, Mods, PopupItem,
    PopupMenu, Runtime, ScrollSpec, SelectionMenuBuildHandler, SelectionMenuPickHandler,
    SurfaceFit, TextEdit, TextStyle, TouchPhase, col, el, memo, text, text_input,
};

fn elem_rect<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element keyed {key:?}"))
        .rect
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

#[test]
fn selection_menu_container_inheritance_context_and_builtin_vs_custom_dispatch() {
    #[derive(Default)]
    struct S {
        tag: &'static str,
        picked: Vec<(String, String, Option<String>, Option<String>, [f32; 4])>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("group")
            .size(360.0, 140.0)
            .padding(10.0)
            .selection_group(true)
            .selection_menu(
                |s: &S, ctx, menu| {
                    menu.separator().item(PopupItem::new(
                        "custom-search",
                        format!("Search {}: {}", s.tag, ctx.text()),
                    ))
                },
                |s: &mut S, id, ctx, _tx| {
                    s.picked.push((
                        id.to_owned(),
                        ctx.text().to_owned(),
                        ctx.target_key().map(str::to_owned),
                        ctx.link_url().map(str::to_owned),
                        ctx.anchor_rect(),
                    ));
                },
            )
            .child(
                text("Alpha beta gamma")
                    .key("p1")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true),
            )
    }

    let clip = crate::clipboard::memory();
    let mut rt = Runtime::new(S { tag: "web", ..S::default() }, view, (360.0, 140.0), Env::new(true, 1.0));
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    // Select "Alpha" (0..5) and right-click inside p1.
    rt.update(|_, tx| tx.select_text("p1", 0..5));
    rt.frame(0.0);
    let r = elem_rect(&rt, "p1");
    let (x, y) = (r[0] + 12.0, r[1] + 10.0);
    rt.secondary_down(x, y);
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.secondary_up(x, y);
    rt.frame(0.0);

    let menu = rt.popup_menu().expect("inherited selection_menu open");
    assert_eq!(menu.find("custom-search").map(|i| i.title()), Some("Search web: Alpha"));
    assert!(menu.find("copy").is_some_and(|i| i.is_enabled()));

    // Picking built-in "copy" copies to clipboard without calling on_pick.
    rt.resolve_popup(Some("copy")).expect("copy");
    rt.frame(0.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("Alpha"));
    assert!(rt.state.picked.is_empty());

    // Re-open and pick custom item: invokes on_pick with full SelectionMenuContext.
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    rt.resolve_popup(Some("custom-search")).expect("custom pick");
    rt.frame(0.0);
    assert_eq!(rt.state.picked.len(), 1);
    let (id, txt, key, link, anchor_rect) = &rt.state.picked[0];
    assert_eq!(id, "custom-search");
    assert_eq!(txt, "Alpha");
    assert_eq!(key.as_deref(), Some("p1"));
    assert_eq!(*link, None);
    assert!(anchor_rect[2] > 5.0 && anchor_rect[3] > 5.0);
}

#[test]
fn selection_menu_never_fires_on_secure_or_redacted_nodes() {
    #[derive(Default)]
    struct S {
        builds: Rc<std::cell::Cell<usize>>,
        picks: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let builds_cb = Rc::clone(&s.builds);
        col()
            .key("wrap")
            .size(300.0, 120.0)
            .padding(10.0)
            .selection_group(true)
            .selection_menu(
                move |_: &S, _ctx, menu| {
                    builds_cb.set(builds_cb.get() + 1);
                    menu.item(PopupItem::new("leak", "Leak"))
                },
                |s: &mut S, _, _, _| s.picks += 1,
            )
            .child(
                text("Top secret token")
                    .key("secret")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .secure(),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let r = elem_rect(&rt, "secret");
    let (x, y) = center(r);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert!(rt.popup_menu().is_none());
    assert_eq!(rt.state.builds.get(), 0, "selection_menu must never run on secure/redacted text");

    // Direct call to queue_selection_menu on a secure node must also skip the provider.
    let secret_idx = rt
        .core()
        .tree
        .nodes
        .iter()
        .position(|n| n.key.as_deref() == Some("secret"))
        .expect("secret node");
    assert!(rt.core().is_selection_menu_blocked(secret_idx));
    assert!(rt.core().selection_menu_provider(secret_idx).is_none());
    assert_eq!(rt.state.picks, 0);
}

#[test]
fn empty_selection_menu_suppresses_popup_and_preserves_selection() {
    #[derive(Default)]
    struct S {
        outer_secondary: usize,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("outer")
            .size(300.0, 100.0)
            .on_secondary_press(|s: &mut S, _, _| s.outer_secondary += 1)
            .child(
                text("Keep selected words")
                    .key("body")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .selection_menu(|_: &S, _, _| PopupMenu::new(), |_: &mut S, _, _, _| {}),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.core_mut().host.text_menus = true;
    rt.frame(0.0);

    // Touch long press selects the word, runs selection_menu returning empty, suppresses popup,
    // keeps the word selected, and does NOT fall through to outer on_secondary_press.
    let r = elem_rect(&rt, "body");
    let (x, y) = (r[0] + 14.0, r[1] + 10.0);
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.frame(0.0);
    rt.frame(0.6);
    assert_eq!(rt.selected_text().as_deref(), Some("Keep"));
    assert!(rt.popup_menu().is_none(), "empty PopupMenu must suppress opening");
    assert_eq!(rt.state.outer_secondary, 0, "must not fall through to outer on_secondary_press");

    // Re-opening selection text menu also stays suppressed while selection remains intact.
    {
        let (core, mut app) = rt.split_mut();
        assert!(!core.open_selection_text_menu(&mut app));
    }
    assert_eq!(rt.selected_text().as_deref(), Some("Keep"));
}

#[test]
fn precedence_nearer_selection_menu_beats_outer_secondary_while_same_or_nearer_secondary_wins() {
    #[derive(Default)]
    struct S {
        outer: usize,
        same: usize,
        custom: usize,
        draft: TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("outer")
            .size(360.0, 200.0)
            .on_secondary_press(|s: &mut S, _, _| s.outer += 1)
            .child(
                col()
                    .key("inner-sm")
                    .selection_menu(
                        |_: &S, _, menu| menu.item(PopupItem::new("act", "Action")),
                        |s: &mut S, _, _, _| s.custom += 1,
                    )
                    .child(
                        text("Nearer menu")
                            .key("t1")
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .selectable(true),
                    )
                    .child(
                        text("Same node wins")
                            .key("t2")
                            .font(TextStyle::new(14.0, 400.0).lh(20.0))
                            .selectable(true)
                            .selection_menu(
                                |_: &S, _, menu| menu.item(PopupItem::new("never", "Never")),
                                |s: &mut S, _, _, _| s.custom += 100,
                            )
                            .on_secondary_press(|s: &mut S, _, _| s.same += 1),
                    )
                    .child(
                        text_input(&s.draft, TextStyle::new(14.0, 400.0).lh(20.0))
                            .key("field")
                            .size(200.0, 28.0)
                            .on_edit(|s: &mut S| &mut s.draft),
                    ),
            )
    }

    let mut rt = Runtime::new(
        S { draft: TextEdit::new("hello"), ..S::default() },
        view,
        (360.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Nearer selection_menu on inner-sm wins over outer on_secondary_press.
    let (x1, y1) = center(elem_rect(&rt, "t1"));
    rt.secondary_down(x1, y1);
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.secondary_up(x1, y1);
    rt.frame(0.0);
    assert_eq!(rt.state.outer, 0);
    rt.resolve_popup(Some("act")).expect("pick custom");
    rt.frame(0.0);
    assert_eq!(rt.state.custom, 1);

    // 2. Same-node on_secondary_press beats selection_menu.
    let (x2, y2) = center(elem_rect(&rt, "t2"));
    rt.secondary_down(x2, y2);
    rt.secondary_up(x2, y2);
    rt.frame(0.0);
    assert_eq!(rt.state.same, 1);
    assert!(rt.popup_menu().is_none());

    // 3. text_input inside a selection_menu container still reports "field", not "app".
    let (xf, yf) = center(elem_rect(&rt, "field"));
    rt.secondary_down(xf, yf);
    assert_eq!(rt.core().secondary_claim(), "field");
    rt.secondary_up(xf, yf);
    rt.frame(0.0);
}

#[test]
fn link_and_image_menus_compose_with_selection_menu() {
    struct S {
        image: Image,
        opened_links: Vec<String>,
        custom_links: Vec<(String, Option<String>)>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .key("doc")
            .size(360.0, 160.0)
            .padding(10.0)
            .selection_menu(
                |_: &S, _, menu| menu.item(PopupItem::new("bookmark", "Bookmark")),
                |s: &mut S, id, ctx, _| {
                    s.custom_links.push((id.to_owned(), ctx.link_url().map(str::to_owned)));
                },
            )
            .child(
                text("Open Docs now")
                    .key("lnk")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .link(Link::new(5..9, "https://example.com/docs"))
                    .on_link(|s: &mut S, id, _| s.opened_links.push(id.to_owned())),
            )
            .child(
                el().key("photo")
                    .size(40.0, 40.0)
                    .pixels_fit(s.image.pixels(), SurfaceFit::Fit)
                    .image_menu(ImageMenu::new(&s.image).address("https://example.com/pic.png")),
            )
    }

    let cache = ImageCache::new(Arc::new(|| {}));
    let image = cache.rgba(1, 1, vec![255, 0, 0, 255]);
    image.wait().unwrap();

    let clip = crate::clipboard::memory();
    let mut rt = Runtime::new(
        S { image, opened_links: Vec::new(), custom_links: Vec::new() },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    // Link menu includes both built-in Open/Copy Link and custom Bookmark with ctx.link_url().
    let docs = elem_rect(&rt, "https://example.com/docs");
    let (lx, ly) = center(docs);
    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    let menu = rt.popup_menu().expect("link menu");
    assert!(menu.find("open-link").is_some());
    assert!(menu.find("copy-link").is_some());
    assert!(menu.find("bookmark").is_some());
    rt.resolve_popup(Some("bookmark")).expect("pick bookmark");
    rt.frame(0.0);
    assert_eq!(
        rt.state.custom_links,
        vec![("bookmark".into(), Some("https://example.com/docs".into()))]
    );

    // Image menu includes built-in Copy Image / Copy Image Address and custom Bookmark.
    let (ix, iy) = center(elem_rect(&rt, "photo"));
    rt.secondary_down(ix, iy);
    rt.secondary_up(ix, iy);
    rt.frame(0.0);
    let menu = rt.popup_menu().expect("image menu");
    assert!(menu.find("copy-image").is_some());
    assert!(menu.find("copy-image-address").is_some());
    assert!(menu.find("bookmark").is_some());
    rt.resolve_popup(Some("copy-image-address")).expect("copy image address");
    rt.frame(0.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("https://example.com/pic.png"));

    // On iOS/touch hosts (`host.text_menus = true`), link and image menus surface via
    // `take_text_menu` instead of being dropped as non-text popups.
    rt.core_mut().host.text_menus = true;
    rt.secondary_down(lx, ly);
    rt.secondary_up(lx, ly);
    rt.frame(0.0);
    let link_show = rt.core_mut().take_text_menu().expect("iOS text menu for link");
    assert!(link_show.menu.find("open-link").is_some());
    assert!(link_show.menu.find("bookmark").is_some());
    rt.resolve_popup(None).ok();

    rt.secondary_down(ix, iy);
    rt.secondary_up(ix, iy);
    rt.frame(0.0);
    let img_show = rt.core_mut().take_text_menu().expect("iOS text menu for image");
    assert!(img_show.menu.find("copy-image").is_some());
    assert!(img_show.menu.find("bookmark").is_some());
    rt.resolve_popup(None).ok();
}

#[test]
fn caret_browsing_menu_key_and_shift_f10_open_selection_menu() {
    #[derive(Default)]
    struct S {
        picked: Vec<String>,
    }
    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("doc")
            .size(300.0, 100.0)
            .padding(10.0)
            .selection_group(true)
            .caret_browsing(true)
            .selection_menu(
                |_: &S, _, menu| menu.item(PopupItem::new("define", "Define")),
                |s: &mut S, id, ctx, _| s.picked.push(format!("{id}:{}", ctx.text())),
            )
            .child(
                text("Keyboard selectable")
                    .key("p")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.focus("doc", true);
        tx.select_text("p", 0..8);
    });
    rt.frame(0.0);

    // Shift+F10 opens the selection menu on focused caret_browsing group.
    rt.key(KeyEvent {
        key: Key::Function(10),
        mods: Mods { shift: true, ..Mods::default() },
    });
    rt.frame(0.0);
    assert!(rt.popup_menu().and_then(|m| m.find("define")).is_some());
    rt.resolve_popup(Some("define")).expect("pick define");
    rt.frame(0.0);
    assert_eq!(rt.state.picked, vec!["define:Keyboard"]);

    // ContextMenu key opens it too.
    rt.key(KeyEvent::from(Key::ContextMenu));
    rt.frame(0.0);
    assert!(rt.popup_menu().and_then(|m| m.find("define")).is_some());
}

#[test]
fn caret_browsing_shift_f10_prefers_nearer_leaf_selection_menu_over_group_secondary_press() {
    #[derive(Default)]
    struct S {
        group_secondary: usize,
        leaf_picks: Vec<String>,
    }

    fn view(_: &S, _: &mut Cx<S>) -> El {
        col()
            .key("doc")
            .size(300.0, 100.0)
            .padding(10.0)
            .selection_group(true)
            .caret_browsing(true)
            .on_secondary_press(|s: &mut S, _, _| s.group_secondary += 1)
            .child(
                text("Leaf wins keyboard menu")
                    .key("leaf")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .selectable(true)
                    .selection_menu(
                        |_: &S, _, menu| menu.item(PopupItem::new("leaf-act", "Leaf Act")),
                        |s: &mut S, id, ctx, _| s.leaf_picks.push(format!("{id}:{}", ctx.text())),
                    ),
            )
    }

    let mut rt = Runtime::new(S::default(), view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| {
        tx.focus("doc", true);
        tx.select_text("leaf", 0..4);
    });
    rt.frame(0.0);

    rt.key(KeyEvent {
        key: Key::Function(10),
        mods: Mods { shift: true, ..Mods::default() },
    });
    rt.frame(0.0);
    assert_eq!(rt.state.group_secondary, 0, "nearer leaf selection_menu must beat outer group on_secondary_press");
    assert!(rt.popup_menu().and_then(|m| m.find("leaf-act")).is_some());
    rt.resolve_popup(Some("leaf-act")).expect("pick leaf-act");
    rt.frame(0.0);
    assert_eq!(rt.state.leaf_picks, vec!["leaf-act:Leaf"]);
}

#[test]
fn selection_menu_handler_preserves_rc_zero_inline_growth_and_memo_epoch() {
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Handlers>() <= 128);
    let plain = el().on_press(|_: &mut ()| {});
    assert!(plain.handlers.get().unwrap().rare.is_empty());

    let build = SelectionMenuBuildHandler::new(|_: &(), _ctx, menu| {
        menu.item(PopupItem::new("x", "X"))
    });
    let pick = SelectionMenuPickHandler::new(|_: &mut (), _id, _ctx, _tx| {});
    let built = el().selection_menu_handler(build.clone(), pick.clone());
    let spec = built
        .handlers
        .get()
        .unwrap()
        .selection_menu
        .as_deref()
        .expect("selection_menu stored in HandlersRare");
    assert!(Rc::ptr_eq(&spec.build, &build.0));
    assert!(Rc::ptr_eq(&spec.on_pick, &pick.0));

    // Toggling selection_menu inside memo advances keep_epoch and updates menu.
    fn view(on: &bool, _: &mut Cx<bool>) -> El {
        let on = *on;
        memo("row", on, move || {
            let base = text("Memo text")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .selectable(true);
            if on {
                base.selection_menu(
                    |_: &bool, _, menu| menu.item(PopupItem::new("memo-act", "Memo Act")),
                    |_: &mut bool, _, _, _| {},
                )
            } else {
                base
            }
        })
    }

    let mut rt = Runtime::new(false, view, (240.0, 80.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_text("row", 0..4));
    rt.frame(0.0);
    let (x, y) = center(elem_rect(&rt, "row"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert!(rt.popup_menu().and_then(|m| m.find("memo-act")).is_none());
    rt.resolve_popup(None).ok();

    rt.update(|s, _| *s = true);
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert!(rt.popup_menu().and_then(|m| m.find("memo-act")).is_some());
}

#[test]
fn selection_menu_works_with_virtual_rows_and_virtual_document_copy() {
    struct S {
        keys: Vec<String>,
        lines: Rc<Vec<String>>,
        picked: Vec<String>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let copy_lines = Rc::clone(&s.lines);
        let list = col()
            .key("list")
            .w_full()
            .growth(GrowthSpec::default())
            .selection_group(true)
            .selection_menu(
                |_: &S, _, menu| menu.item(PopupItem::new("v-act", "Virtual Action")),
                |s: &mut S, id, ctx, _| s.picked.push(format!("{id}:{}", ctx.text())),
            )
            .virtual_document_copy(1, move |range| {
                let st = range.start().row_index();
                let en = range.end().row_index();
                Some(format!("vcopy:{st}..={en}:{}", copy_lines[st]))
            })
            .virtual_rows(
                s.keys.len(),
                24.0,
                |s: &S, i| s.keys[i].as_str().into(),
                |s: &S, i| {
                    text(s.lines[i].as_str())
                        .w_full()
                        .h(24.0)
                        .font(TextStyle::new(14.0, 400.0).lh(20.0))
                        .selectable(true)
                },
            );
        col().w_full().h_full().child(
            col()
                .key("scroll")
                .w_full()
                .grow(1.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(list),
        )
    }

    let state = S {
        keys: (0..20).map(|i| format!("r-{i}")).collect(),
        lines: Rc::new((0..20).map(|i| format!("row-{i:02}: selectable item")).collect()),
        picked: Vec::new(),
    };
    let mut rt = Runtime::new(state, view, (320.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.select_text("r-0", 0..6));
    rt.frame(0.0);

    let r = elem_rect(&rt, "r-0");
    let (x, y) = (r[0] + 10.0, r[1] + 10.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);

    assert!(rt.popup_menu().and_then(|m| m.find("v-act")).is_some());
    rt.resolve_popup(Some("v-act")).expect("pick v-act");
    rt.frame(0.0);
    assert_eq!(rt.state.picked, vec!["v-act:vcopy:0..=0:row-00: selectable item"]);
}