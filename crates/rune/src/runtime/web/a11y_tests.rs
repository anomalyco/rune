#[allow(unused_imports)]
use crate::runtime::web_ext::*;
use super::*;
use super::super::test_fixtures::{inline_bad, inline_good, link_rows};
use rune_json::json;

#[path = "a11y/containers_tests.rs"]
mod containers;
#[path = "a11y_roles_tests.rs"]
mod roles;

#[test]
fn mirrors_headings_inline_links_and_buttons_and_skips_idle_frames() {
    fn view(open: &(bool, usize), _: &mut Cx<(bool, usize)>) -> El {
        let mut body = crate::rich("Read spec for details.", vec![]).font(crate::tok::type_::BODY)
            .link(crate::Link::new(5..9, "https://example.com/spec"))
            .on_link(|s: &mut (bool, usize), _, _| s.1 += 1);
        body = body.selectable(true);
        let toggle = crate::row().key("fold").role("button").label(if open.0 { "Hide details" } else { "Show details" })
            .expanded(open.0)
            .on_press(|s: &mut (bool, usize)| s.0 = !s.0)
            .child(crate::text("Details"));
        crate::col().w_full().gap(8.0)
            .child(crate::text("Release notes").role("heading").level(1).font(crate::tok::type_::TITLE))
            .child(body)
            .child(toggle)
    }
    let mut rt = Runtime::new((false, 0usize), view, (480.0, 320.0), Env::default());
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    let first = rt.web_a11y(&mut mirror).expect("initial tree").to_owned();
    assert!(rt.web_a11y(&mut mirror).is_none(), "unchanged frame emits nothing");

    let items = rt.web_a11y_items();
    assert_eq!(items.len(), 3);
    assert_eq!((items[0].kind, items[0].level, items[0].text.as_str()), ("heading", Some(1), "Release notes"));
    assert_eq!(items[1].kind, "text");
    assert_eq!(items[1].runs.len(), 3);
    assert_eq!((items[1].runs[1].text.as_str(), items[1].runs[1].href.as_deref()), ("spec", Some("https://example.com/spec")));
    assert_eq!((items[2].kind, items[2].text.as_str(), items[2].expanded), ("button", "Show details", Some(false)));
    assert!(items[1].font.is_some(), "text carries its font, so Find highlights land on the glyphs");
    assert!(!items[1].selectable, "outside a page the canvas selects text itself");

    let btn_path = items[2].path.clone();
    let link_path = items[1].path.clone();
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": btn_path})));
    rt.frame(0.0);
    assert!(rt.state.0);
    let updated = rt.web_a11y(&mut mirror).expect("button flip updates expanded state");
    assert_ne!(first, updated);
    assert!(updated.contains("Hide details"));

    assert!(rt.web_a11y_action(&json!({"kind": "a11y_link", "path": link_path, "link": 0})));
    rt.frame(0.0);
    assert_eq!(rt.state.1, 1);
}

#[test]
fn inline_link_help_mirrors_as_description_on_runs_and_focus_proxy() {
    use crate::{Key, KeyEvent, Mods};

    fn view(_: &(), _: &mut Cx<()>) -> El {
        let key_help = format!("Open{}Enter", crate::el::HELP_KEY);
        let body = crate::rich("Open Local app Dup Blank Docs Shortcuts", vec![])
            .key("links")
            .font(crate::tok::type_::BODY)
            .link(crate::Link::new(5..14, "http://localhost:8123/").help("This address opens on your device."))
            .link(crate::Link::new(15..18, "https://example.com/dup").help("Dup"))
            .link(crate::Link::new(19..24, "https://example.com/blank").help("   "))
            .link(crate::Link::new(25..29, "https://example.com/docs"))
            .link(crate::Link::new(30..39, "/keys").help(key_help))
            .on_link(|_: &mut (), _, _| {});
        crate::col().w_full().child(body)
    }

    let mut rt = Runtime::new((), view, (480.0, 200.0), Env::default());
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let item_links: Vec<_> = items[0].runs.iter().filter(|r| r.href.is_some()).collect();
    assert_eq!(item_links.len(), 5);
    assert_eq!(item_links[0].description.as_deref(), Some("This address opens on your device."));
    assert_eq!(item_links[1].description, None);
    assert_eq!(item_links[2].description, None);
    assert_eq!(item_links[3].description, None);
    assert_eq!(item_links[4].description.as_deref(), Some("Open Enter"));

    let json_items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).unwrap().into_array().unwrap();
    let runs = json_items[0]["u"].as_array().expect("inline link runs");
    let link_runs: Vec<_> = runs.iter().filter(|r| r.get("h").is_some()).collect();
    assert_eq!(link_runs.len(), 5);
    assert_eq!(link_runs[0]["t"], "Local app");
    assert_eq!(link_runs[0]["h"], "http://localhost:8123/");
    assert_eq!(link_runs[0]["d"], "This address opens on your device.");
    assert_eq!(link_runs[1]["t"], "Dup");
    assert_eq!(link_runs[1].get("d"), None, "exact duplicate of link label must be omitted");
    assert_eq!(link_runs[2]["t"], "Blank");
    assert_eq!(link_runs[2].get("d"), None, "whitespace-only help must be omitted");
    assert_eq!(link_runs[3]["t"], "Docs");
    assert_eq!(link_runs[3].get("d"), None, "link without help has no description");
    assert_eq!(link_runs[4]["t"], "Shortcuts");
    assert_eq!(link_runs[4]["h"], "/keys");
    assert_eq!(link_runs[4]["d"], "Open Enter");

    // Web focus proxy exposes the focused inline link's role, label, and help description,
    // and updates as Tab moves between links in the same text node.
    let mut mirror = A11yMirror::default();
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let f0: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("focus proxy update for link 0"),
    ).unwrap();
    assert_eq!(f0["o"], "link");
    assert_eq!(f0["t"], "Local app");
    assert_eq!(f0["d"], "This address opens on your device.");

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let f1: Value = rune_json::parse_owned(
        rt.core().web_a11y_focus(&mut mirror).expect("focus proxy update for link 1"),
    ).unwrap();
    assert_eq!(f1["o"], "link");
    assert_eq!(f1["t"], "Dup");
    assert_eq!(f1.get("d"), None);
}

fn page(_: &(), _: &mut Cx<()>) -> El {
    crate::col().w_full().role("main")
        .child(crate::col().key("intro").role("region").label("Intro").w_full().h(400.0)
            .child(crate::text("Rune").key("title").role("heading").level(1).font(crate::tok::type_::TITLE))
            .child(crate::text("A Rust UI framework.").key("lede").font(crate::tok::type_::BODY).selectable(true).padding(4.0)))
        .child(crate::col().key("links").role("navigation").w_full()
            .child(crate::row().key("gh").href("https://github.com/example/rune").child(crate::text("GitHub")))
            .child(crate::col().key("still").role("img").label("Liquid metal").w(200.0).h(100.0)))
}

#[test]
fn a_page_mirrors_landmarks_ids_links_and_images_in_document_coordinates() {
    let mut rt = Runtime::new((), page, (480.0, 300.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    rt.set_page_scroll(120.0);
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let kinds: Vec<_> = items.iter().map(|i| (i.kind, i.tag, i.parent)).collect();
    assert_eq!(kinds, [
        ("group", Some("main"), None),
        ("group", Some("section"), Some(0)),
        ("heading", None, Some(1)),
        ("text", None, Some(1)),
        ("group", Some("nav"), Some(0)),
        ("link", None, Some(4)),
        ("image", None, Some(4)),
    ]);
    assert_eq!((items[1].id.as_deref(), items[1].text.as_str()), (Some("intro"), "Intro"));
    assert_eq!(items[2].id.as_deref(), Some("title"), "a heading is an anchor");
    assert_eq!(items[3].id, None);
    assert_eq!((items[5].href.as_deref(), items[5].text.as_str()), (Some("https://github.com/example/rune"), "GitHub"));
    assert_eq!(items[6].text, "Liquid metal");
    assert_eq!(items[4].rect[1], 400.0, "rects are in the document, whatever the scroll");

    let font = items[3].font.as_ref().expect("text in a page carries its font");
    assert_eq!((font.family.as_str(), font.align), ("sans", "start"));
    assert!(items[3].selectable);
    assert!(items[2].selectable, "a page's plain text selects without asking");
    assert_eq!(items[3].rect[0], 4.0, "selectable text sits at its text box, inside the padding");
}

/// Plain text beside text inside things that take the pointer: a pressable card (holding a button,
/// so its text mirrors on its own), a draggable row, a tab, and an opted-out header.
fn controls(_: &(), _: &mut Cx<()>) -> El {
    let body = crate::tok::type_::BODY;
    crate::col().w_full().role("main")
        .child(crate::text("Plain words").key("plain").font(body))
        .child(crate::col().key("card").on_press(|_: &mut ()| {})
            .child(crate::text("Card words").key("card-words").font(body))
            .child(crate::text("Pinned words").key("pinned").font(body).selectable(true))
            .child(crate::row().key("go").on_press(|_: &mut ()| {}).child(crate::text("Go"))))
        .child(crate::row().key("drag").on_drag(|_: &mut (), _, _| {}).child(crate::text("Drag words").font(body)))
        .child(crate::row().key("tab").role("tab").child(crate::text("Tab words").font(body)))
        .child(crate::col().key("brand").unselectable()
            .child(crate::text("Brand words").font(body))
            .child(crate::text("Kept words").font(body).selectable(true)))
}

fn selectable_texts<S: 'static>(rt: &Runtime<S>) -> Vec<(String, bool)> {
    rt.web_a11y_items().into_iter().filter(|i| i.kind == "text").map(|i| (i.text, i.selectable)).collect()
}

#[test]
fn a_page_selects_its_text_but_not_text_inside_controls() {
    let mut rt = Runtime::new((), controls, (480.0, 400.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let texts = selectable_texts(&rt);
    let want = |s: &str, on: bool| (s.to_owned(), on);
    assert_eq!(texts, [
        want("Plain words", true),
        want("Card words", false),
        want("Pinned words", true),
        want("Drag words", false),
        want("Tab words", false),
        want("Brand words", false),
        want("Kept words", true),
    ]);
    let items = rt.web_a11y_items();
    assert!(items.iter().any(|i| i.kind == "button" && i.text == "Go"), "the card's button still mirrors");
    let plain = items.iter().find(|i| i.text == "Plain words").expect("plain text mirrors");
    assert_eq!(plain.to_json()["e"], json!(true), "the bridge makes it selectable");
}

#[test]
fn outside_a_page_only_selectable_text_is_marked() {
    let mut rt = Runtime::new((), controls, (480.0, 400.0), Env::default());
    rt.frame(0.0);
    assert!(selectable_texts(&rt).iter().all(|(_, on)| !on), "a full-window app's canvas selects text itself");
}

#[test]
fn a_page_mirror_does_not_change_while_the_page_scrolls() {
    let mut rt = Runtime::new((), page, (480.0, 300.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    assert!(rt.web_a11y(&mut mirror).is_some());
    rt.set_page_scroll(200.0);
    rt.frame(0.0);
    assert!(rt.web_a11y(&mut mirror).is_none(), "scrolling the page leaves the mirror alone");
}

/// A page whose only change between frames is a colour, at a document offset that sits on a
/// rounding boundary (100.05 points rounds the other way either side of it).
fn tinted(tone: &u32, _: &mut Cx<u32>) -> El {
    crate::col().w_full().role("main")
        .child(crate::col().key("intro").role("region").label("Intro").w_full().h(100.05)
            .child(crate::text("Rune").key("title").role("heading").level(1).font(crate::tok::type_::TITLE)))
        .child(crate::text("A Rust UI framework.").key("lede").font(crate::tok::type_::BODY).selectable(true)
            .fill(crate::Color::WHITE.alpha(f32::from(u8::try_from(*tone % 200).expect("byte")) / 400.0)))
}

#[test]
fn fractional_scroll_offsets_never_rewrite_a_page_mirror() {
    let mut rt = Runtime::new(0u32, tinted, (480.0, 300.0), Env::new(true, 3.0));
    rt.page_mode();
    rt.frame(0.0);
    let mut mirror = A11yMirror::default();
    assert!(rt.web_a11y(&mut mirror).is_some());
    // At `@3x` a scroll offset is a third of a pixel, so the band's offset and the document's
    // position never add back exactly in `f32`. A commit that only redraws the band used to round
    // an item's position the other way and rewrite the whole page's mirror.
    for i in 1..20u32 {
        let y = f32::from(u16::try_from(i).expect("small")) * 137.3333;
        assert!(rt.set_page_scroll(y), "each offset is a new page position");
        rt.state = i;
        rt.frame(0.0);
        assert!(rt.web_a11y(&mut mirror).is_none(), "the mirror changed at {y}");
    }
}

/// A page with a wide code snippet in a horizontal viewport, as a site puts one.
fn strip(_: &(), _: &mut Cx<()>) -> El {
    crate::col().w_full().role("main")
        .child(crate::row().key("scroll").w(200.0).h(40.0).scroll_x()
            .child(crate::text("fn main() { println!(\"hello\"); }").key("code").w(600.0).h(40.0)
                .font(crate::tok::type_::BODY).selectable(true)))
}

#[test]
fn a_page_mirrors_a_horizontal_viewport_as_a_scroller_the_browser_scrolls() {
    let mut rt = Runtime::new((), strip, (400.0, 300.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let scroll = items.iter().find(|i| i.kind == "scroll_x").expect("the strip mirrors as a scroller");
    assert_eq!((scroll.tag, scroll.rect[0], scroll.rect[2]), (Some("div"), 0.0, 200.0));
    let code = items.iter().find(|i| i.text.contains("println")).expect("the code still mirrors");
    let placed = code.rect[0];
    let mut mirror = A11yMirror::default();
    assert!(rt.web_a11y(&mut mirror).is_some());

    let path = scroll.path.clone();
    assert!(rt.set_page_scroll_x(&path, 120.0), "the browser scrolled the strip");
    rt.frame(0.0);
    assert!(rt.web_a11y(&mut mirror).is_none(), "the container's own scroll leaves the mirror alone");
    let after = rt.web_a11y_items();
    let code = after.iter().find(|i| i.text.contains("println")).expect("the code still mirrors");
    assert_eq!(code.rect[0], placed, "the text keeps its place inside the scroller");
    assert!(!rt.set_page_scroll_x(&path, 120.0), "the same offset is no change");
}

/// Code drawn one text per token, as an editor that animates tokens does, beside a gutter
/// number; then words a small gap apart, and a label and value set far apart.
fn code(_: &(), _: &mut Cx<()>) -> El {
    let mono = crate::tok::type_::BODY.mono();
    let line = |n: usize, toks: &[&str]| {
        let mut row = crate::row().key("toks");
        for (k, t) in toks.iter().enumerate() {
            row = row.child(crate::text(*t).key(format!("t{k}")).font(mono).w(t.chars().count() as f32 * 8.0).h(20.0));
        }
        crate::row().key(format!("ln{n}")).h(20.0)
            .child(crate::row().key("num").w(32.0).child(crate::text(n.to_string()).font(mono)))
            .child(row)
    };
    crate::col().w_full()
        .child(line(1, &["type", " ", "Port", " = ", "Int"]))
        .child(line(2, &["listen", "(", "port", ")"]))
        .child(crate::row().key("words").gap(4.0).child(crate::text("Hello")).child(crate::text("world")))
        .child(crate::row().key("pair").w(300.0).justify_between().child(crate::text("Name")).child(crate::text("Kit")))
}

#[test]
fn a_row_of_token_texts_mirrors_as_one_line() {
    let mut rt = Runtime::new((), code, (480.0, 300.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let texts: Vec<_> = items.iter().map(|i| (i.kind, i.text.as_str(), i.runs.len())).collect();
    assert_eq!(texts, [
        ("text", "1", 0),
        ("text", "type Port = Int", 0),
        ("text", "2", 0),
        ("text", "listen(port)", 0),
        ("text", "Hello world", 0),
        ("text", "Name", 0),
        ("text", "Kit", 0),
    ]);
    let line = &items[1];
    assert_eq!((line.rect[0], line.rect[2]), (32.0, 15.0 * 8.0), "the line's box spans its tokens");
}

#[test]
fn href_presses_open_absolute_urls() {    let mut rt = Runtime::new((), page, (480.0, 300.0), Env::default());
    rt.frame(0.0);
    let gh = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("gh")).unwrap().path.clone();
    assert_eq!(rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("gh")).unwrap().role(), "link");
    assert!(rt.web_a11y_action(&json!({"kind": "a11y_press", "path": gh.as_str()})));
    rt.frame(0.0);
    assert_eq!(rt.take_url_requests(), ["https://github.com/example/rune"]);
}

#[test]
fn mac_meta_copy_and_select_all_work_on_selectable_text() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("doc").selection_group(true)
            .child(crate::text("First paragraph").key("p1").font(crate::tok::type_::BODY).selectable(true))
            .child(crate::text("Second paragraph").key("p2").font(crate::tok::type_::BODY).selectable(true))
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    let board = crate::clipboard::memory();
    rt.use_clipboard(&board);
    rt.frame(0.0);
    rt.pointer_down(12.0, 8.0);
    rt.pointer_up(12.0, 8.0);
    rt.frame(0.0);
    // Simulate macOS browser Meta+A (meta=true, ctrl=false) then Meta+C.
    rt.web_key(&json!({"kind":"key", "key":"a", "code":"KeyA", "meta":true, "ctrl":false, "shift":false, "alt":false}));
    rt.frame(0.0);
    assert_eq!(rt.copy_text().as_deref(), Some("First paragraph\nSecond paragraph"));
    rt.web_key(&json!({"kind":"key", "key":"c", "code":"KeyC", "meta":true, "ctrl":false, "shift":false, "alt":false}));
    rt.frame(0.0);
    crate::clipboard::flush_memory(rt.core_mut());
    assert_eq!(board.text().as_deref().map(String::as_str), Some("First paragraph\nSecond paragraph"));
}

#[test]
fn exiting_children_do_not_swallow_or_misparent_live_siblings() {
    fn view(show: &bool, _: &mut Cx<bool>) -> El {
        let mut btn = crate::row().key("btn").role("button").label("Action").on_press(|_: &mut bool| {})
            .size(100.0, 24.0);
        if *show {
            btn = btn.child(crate::el().key("badge").size(10.0, 10.0).transition(crate::Transition::opacity()));
        }
        let mut box_a = crate::col().key("box-a").role("region").label("Box A").size(200.0, 40.0);
        if *show {
            box_a = box_a.child(crate::el().key("old").size(10.0, 10.0).transition(crate::Transition::opacity()));
        }
        crate::col().w_full().role("main")
            .child(btn)
            .child(crate::text("Live sibling after button").key("after-btn").font(crate::tok::type_::BODY))
            .child(box_a)
            .child(crate::col().key("box-b").role("region").label("Box B").size(200.0, 40.0)
                .child(crate::text("Box B text").font(crate::tok::type_::BODY)))
    }
    let mut rt = Runtime::new(true, view, (480.0, 300.0), Env::default());
    rt.frame(0.0);
    rt.update(|s, _| *s = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.tree.walk_nodes().any(|(i, _)| rt.core().subtree_exiting(i)), "exiting tail must be active");

    let items = rt.web_a11y_items();
    let after = items.iter().find(|it| it.text == "Live sibling after button")
        .expect("live sibling after button with exiting child must remain mirrored");
    assert_eq!(after.parent, Some(0), "sibling stays directly under main");
    let box_b = items.iter().find(|it| it.text == "Box B")
        .expect("live sibling region after exiting-child region must remain mirrored");
    assert_eq!(box_b.parent, Some(0), "Box B must remain a child of main, not mis-parented under Box A");
}

#[test]
fn rtl_horizontal_scroller_mirror_undoes_rtl_shift() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().child(
            crate::row().key("strip").dir(crate::Direction::Rtl).size(200.0, 60.0).scroll_x()
                .child(crate::row().w(600.0).h(60.0)
                    .child(crate::text("مرحبا").key("word").font(crate::tok::type_::BODY))),
        )
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let x0 = rt.web_a11y_items().into_iter().find(|it| it.text == "مرحبا").unwrap().rect[0];
    rt.wheel_xy(100.0, 30.0, 80.0, 0.0);
    rt.frame(0.0);
    let strip = rt.tree.walk_nodes().map(|(_, n)| n).find(|n| n.key.as_deref() == Some("strip")).unwrap().id;
    assert!((rt.scroll.scrolls[&strip].x.offset - 80.0).abs() < 0.5, "RTL horizontal scroll moved offset");
    let x1 = rt.web_a11y_items().into_iter().find(|it| it.text == "مرحبا").unwrap().rect[0];
    assert!((x1 - x0).abs() < 0.2, "mirror rect must stay in scroller content coordinates across RTL scroll: {x0} -> {x1}");
}

#[test]
fn a11y_mirror_strips_unsafe_hrefs_and_sanitizes_named_fonts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut bad_font = crate::tok::type_::BODY;
        bad_font.family = crate::tok::Family::Named("Bad\";\\}\n</style><script>");
        let mut good_font = crate::tok::type_::BODY;
        good_font.family = crate::tok::Family::Named("Inter");
        link_rows(crate::col().w_full().role("main"))
            .child(inline_bad())
            .child(inline_good())
            .child(crate::text("bad font").key("bad-font").font(bad_font))
            .child(crate::text("good font").key("good-font").font(good_font))
    }

    let mut rt = Runtime::new((), view, (480.0, 600.0), Env::default());
    rt.frame(0.0);
    let items = rt.web_a11y_items();
    let json = rt.a11y_json();
    let lower = json.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "//evil.example"] {
        assert!(!lower.contains(forbidden), "a11y JSON leaked {forbidden}: {json}");
    }
    let links: Vec<(&str, &str)> = items.iter()
        .filter(|i| i.kind == "link")
        .map(|i| (i.text.as_str(), i.href.as_deref().unwrap_or("")))
        .collect();
    assert_eq!(links, [
        ("good-http", "http://example.com/a"),
        ("good-https", "https://example.com/b"),
        ("good-mail", "mailto:a@example.com"),
        ("good-abs", "/docs"),
        ("good-frag", "#install"),
        ("good-rel", "notes/42"),
    ]);
    assert!(!items.iter().any(|i| i.kind == "button"), "refused hrefs must not become buttons");
    assert!(items.iter().any(|i| i.kind == "text" && i.text == "bad-js"), "refused link label still mirrors as text");

    let ibad = items.iter().find(|i| i.path.ends_with("inline-bad")).expect("inline-bad");
    assert!(ibad.runs.is_empty(), "refused inline links collapse to plain text: {:?}", ibad.runs);
    assert_eq!(ibad.text, "a b c d e f");

    let igood = items.iter().find(|i| i.path.ends_with("inline-good")).expect("inline-good");
    let run_hrefs: Vec<Option<&str>> = igood.runs.iter().filter_map(|r| r.href.as_deref().map(Some)).collect();
    assert_eq!(run_hrefs, [
        Some("http://example.com/1"),
        Some("https://example.com/2"),
        Some("mailto:a@example.com"),
        Some("/guide"),
        Some("#top"),
    ]);

    let bf = items.iter().find(|i| i.text == "bad font").unwrap().font.as_ref().unwrap();
    assert!(!bf.family.chars().any(|c| c.is_control() || matches!(c, '"' | '\'' | '\\' | ';' | '{' | '}' | '<' | '>')),
        "named font must be sanitized: {:?}", bf.family);
    let gf = items.iter().find(|i| i.text == "good font").unwrap().font.as_ref().unwrap();
    assert_eq!(gf.family, "Inter");
}

#[test]
fn web_mirror_focus_proxy_and_export_use_help_as_fallback_name() {
    use crate::{Key, KeyEvent, Mods};

    const ROTATE: crate::Icon = crate::Icon {
        name: "web-rotate",
        view: 16.0,
        body: r#"<circle cx="8" cy="8" r="5" fill="currentColor"/>"#,
    };

    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().w_full().size(480.0, 400.0)
            .child(
                crate::row().key("icon-btn").role("button").size(32.0, 32.0).focusable(true)
                    .help("Rotate")
                    .on_press(|_: &mut ()| {})
                    .child(crate::icon(&ROTATE, 16.0)),
            )
            .child(
                crate::row().key("labelled-btn").role("button").size(32.0, 32.0).focusable(true)
                    .label("Turn")
                    .help("Rotate")
                    .on_press(|_: &mut ()| {})
                    .child(crate::icon(&ROTATE, 16.0)),
            )
            .child(
                crate::row().key("text-btn").role("button").size(80.0, 32.0).focusable(true)
                    .help("Moves it to the Trash")
                    .on_press(|_: &mut ()| {})
                    .child(crate::text("Delete")),
            )
            .child(
                crate::row().key("quiet-btn").role("button").size(80.0, 32.0)
                    .label("Quiet")
                    .help("Hush")
                    .description("")
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                crate::row().key("blank-btn").role("button").size(32.0, 32.0)
                    .help("   ")
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                crate::row().key("cut-btn").role("button").size(32.0, 32.0)
                    .help_when_truncated("Full text")
                    .on_press(|_: &mut ()| {}),
            )
            .child(
                crate::row().key("icon-link").size(32.0, 32.0)
                    .href("https://example.com/repo")
                    .help("GitHub")
                    .child(crate::icon(&ROTATE, 16.0)),
            )
            .child(
                crate::el().key("help-img").role("image").size(32.0, 32.0).help("Diagram"),
            )
            .child(
                crate::el().key("help-bar").role("progressbar").size(120.0, 12.0).help("Uploading"),
            )
            .child(
                crate::text_input(&crate::edit::TextEdit::new(""), crate::tok::type_::BODY)
                    .key("help-field")
                    .size(160.0, 28.0)
                    .placeholder("Find...", crate::Color::WHITE)
                    .help("Search files"),
            )
    }

    let mut rt = Runtime::new((), view, (480.0, 400.0), Env::default());
    rt.frame(0.0);

    let items = rt.web_a11y_items();
    let by_key = |k: &str| items.iter().find(|it| it.path.ends_with(k));

    let icon_btn = by_key("icon-btn").expect("icon-only button mirrored via help name");
    assert_eq!((icon_btn.kind, icon_btn.text.as_str(), icon_btn.description.as_str()), ("button", "Rotate", ""));

    let labelled_btn = by_key("labelled-btn").expect("labelled button");
    assert_eq!((labelled_btn.kind, labelled_btn.text.as_str(), labelled_btn.description.as_str()), ("button", "Turn", "Rotate"));

    let text_btn = by_key("text-btn").expect("text button");
    assert_eq!((text_btn.kind, text_btn.text.as_str(), text_btn.description.as_str()), ("button", "Delete", "Moves it to the Trash"));

    let quiet_btn = by_key("quiet-btn").expect("quiet button");
    assert_eq!((quiet_btn.text.as_str(), quiet_btn.description.as_str()), ("Quiet", ""));

    assert!(by_key("blank-btn").is_none(), "blank tooltip does not supply a button name");
    assert!(by_key("cut-btn").is_none(), "help_when_truncated does not supply a button name");

    let icon_link = by_key("icon-link").expect("icon-only link mirrored via help name");
    assert_eq!((icon_link.kind, icon_link.text.as_str(), icon_link.description.as_str()), ("link", "GitHub", ""));

    let help_img = by_key("help-img").expect("image mirrored via help name");
    assert_eq!((help_img.kind, help_img.text.as_str(), help_img.description.as_str()), ("image", "Diagram", ""));

    let help_bar = by_key("help-bar").expect("progressbar mirrored via help name");
    assert_eq!((help_bar.kind, help_bar.text.as_str(), help_bar.description.as_str()), ("progressbar", "Uploading", ""));

    let help_field = by_key("help-field").expect("textbox mirrored via help name");
    assert_eq!((help_field.kind, help_field.text.as_str(), help_field.description.as_str()), ("textbox", "Search files", ""));
    assert_eq!(help_field.aria.placeholder.as_deref(), Some("Find..."));

    // Focus proxy matches the same name/description rules across Tab focus.
    let mut mirror = A11yMirror::default();
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let f1: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus 1")).unwrap();
    assert_eq!(f1["t"], "Rotate");
    assert_eq!(f1.get("d"), None);

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let f2: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus 2")).unwrap();
    assert_eq!(f2["t"], "Turn");
    assert_eq!(f2["d"], "Rotate");

    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(0.0);
    let f3: Value = rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus 3")).unwrap();
    assert_eq!(f3["t"], "Delete");
    assert_eq!(f3["d"], "Moves it to the Trash");

    // Static HTML export emits aria-label for icon-only button, link, and image named by help.
    let exported = rt.export_nodes();
    let exp = |k: &str| exported.iter().find(|n| n.path.ends_with(k)).unwrap_or_else(|| panic!("missing export {k}"));
    assert!(exp("icon-btn").attrs.contains(r#"aria-label="Rotate""#), "{}", exp("icon-btn").attrs);
    assert!(exp("icon-link").attrs.contains(r#"aria-label="GitHub""#), "{}", exp("icon-link").attrs);
    assert!(exp("help-img").attrs.contains(r#"role="img" aria-label="Diagram""#), "{}", exp("help-img").attrs);
    assert!(!exp("blank-btn").attrs.contains("aria-label"), "{}", exp("blank-btn").attrs);
    assert!(!exp("cut-btn").attrs.contains("aria-label"), "{}", exp("cut-btn").attrs);
    assert!(!exp("text-btn").attrs.contains("aria-label"), "{}", exp("text-btn").attrs);
}

#[test]
fn mirrors_updates_and_clears_sort_shortcut_and_cell_spans_in_web_a11y() {
    struct State {
        sorted: Option<bool>,
        shortcut: Option<&'static str>,
        row_span: Option<usize>,
        col_span: Option<usize>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut hdr = crate::el()
            .key("hdr")
            .role("columnheader")
            .label("Name")
            .sorted(s.sorted)
            .focusable(true)
            .size(120.0, 24.0);
        if let Some(sc) = s.shortcut {
            hdr = hdr.shortcut_hint(sc);
        }
        let mut save = crate::el()
            .key("save")
            .role("button")
            .label("Save")
            .focusable(true)
            .on_press(|_: &mut State| {})
            .size(80.0, 28.0);
        if let Some(sc) = s.shortcut {
            save = save.shortcut_hint(sc);
        }
        let mut merged = crate::el()
            .key("merged")
            .role("cell")
            .label("Wages")
            .row_index(1)
            .column_index(1)
            .focusable(true)
            .size(160.0, 48.0);
        if let Some(r) = s.row_span {
            merged = merged.row_span(r);
        }
        if let Some(c) = s.col_span {
            merged = merged.column_span(c);
        }
        let plain = crate::el()
            .key("plain")
            .role("cell")
            .label("Total")
            .row_index(1)
            .column_index(4)
            .row_span(0)
            .column_span(1)
            .size(80.0, 24.0);
        let blank_sc = crate::el()
            .key("blank-sc")
            .role("button")
            .label("Plain")
            .shortcut_hint("   ")
            .size(80.0, 24.0);
        crate::col()
            .key("root")
            .size(400.0, 200.0)
            .child(
                crate::col()
                    .key("tbl")
                    .role("table")
                    .label("Summary")
                    .row_count(4)
                    .column_count(4)
                    .child(hdr)
                    .child(merged)
                    .child(plain),
            )
            .child(save)
            .child(blank_sc)
    }

    let mut rt = Runtime::new(
        State {
            sorted: Some(true),
            shortcut: Some("Ctrl+S"),
            row_span: Some(2),
            col_span: Some(3),
        },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let find = |items: &[Value], key: &str| -> Value {
        let suffix = format!("/{key}");
        items
            .iter()
            .find(|v| v["p"].as_str().is_some_and(|p| p.ends_with(&suffix)))
            .unwrap_or_else(|| panic!("missing {key} in {items:?}"))
            .clone()
    };

    // 1. Initial MirrorAria & JSON: all 4 attributes set; default span=1/0 & blank shortcut omitted.
    let raw_items = rt.web_a11y_items();
    let raw_merged = raw_items.iter().find(|it| it.path.ends_with("/merged")).expect("merged item");
    assert_eq!(raw_merged.aria.row_span, std::num::NonZeroU32::new(2));
    assert_eq!(raw_merged.aria.column_span, std::num::NonZeroU32::new(3));
    let raw_hdr = raw_items.iter().find(|it| it.path.ends_with("/hdr")).expect("hdr item");
    assert_eq!(raw_hdr.aria.sorted, Some(true));
    assert_eq!(raw_hdr.aria.shortcut.as_deref(), Some("Control+S"));

    let items: Vec<Value> = rune_json::parse_owned(&rt.a11y_json()).expect("valid a11y_json").into_array().expect("a11y_json array");
    let hdr = find(&items, "hdr");
    assert_eq!((hdr.get("so"), hdr.get("ks")), (Some(&json!("ascending")), Some(&json!("Control+S"))));
    let save = find(&items, "save");
    assert_eq!((save.get("ks"), save.get("so")), (Some(&json!("Control+S")), None));
    let merged = find(&items, "merged");
    assert_eq!((merged.get("rs"), merged.get("cs")), (Some(&json!(2)), Some(&json!(3))));
    let plain = find(&items, "plain");
    assert_eq!((plain.get("so"), plain.get("ks"), plain.get("rs"), plain.get("cs")), (None, None, None, None));
    assert_eq!(find(&items, "blank-sc").get("ks"), None);

    // Seed patch cache and verify focus proxy exposes all 4 attributes.
    let mut mirror = A11yMirror::default();
    let initial_patch: Value =
        rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("initial patch")).unwrap();
    assert!(initial_patch["u"].as_array().is_some_and(|u| !u.is_empty()));

    rt.update(|_, tx| tx.focus("hdr", true));
    rt.frame(0.0);
    let focus_hdr: Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus hdr")).unwrap();
    assert_eq!((focus_hdr.get("so"), focus_hdr.get("ks")), (Some(&json!("ascending")), Some(&json!("Control+S"))));

    rt.update(|_, tx| tx.focus("merged", true));
    rt.frame(0.0);
    let focus_merged: Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("focus merged")).unwrap();
    assert_eq!((focus_merged.get("rs"), focus_merged.get("cs")), (Some(&json!(2)), Some(&json!(3))));

    // 2. Updating all 4 attributes emits incremental upserts with new values and updates focus proxy.
    rt.update(|s, _| {
        s.sorted = Some(false);
        s.shortcut = Some("⇧⌘K");
        s.row_span = Some(3);
        s.col_span = Some(4);
    });
    rt.frame(1.0 / 60.0);
    let update_patch: Value =
        rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("update patch")).unwrap();
    let upserts = update_patch["u"].as_array().expect("update upserts");
    let hdr_u = find(upserts, "hdr");
    assert_eq!((hdr_u.get("so"), hdr_u.get("ks")), (Some(&json!("descending")), Some(&json!("Shift+Meta+K"))));
    assert_eq!(find(upserts, "save").get("ks"), Some(&json!("Shift+Meta+K")));
    let merged_u = find(upserts, "merged");
    assert_eq!((merged_u.get("rs"), merged_u.get("cs")), (Some(&json!(3)), Some(&json!(4))));

    let focus_merged_u: Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("updated focus merged")).unwrap();
    assert_eq!((focus_merged_u.get("rs"), focus_merged_u.get("cs")), (Some(&json!(3)), Some(&json!(4))));

    // 3. Clearing all 4 attributes to None / default span 1 emits incremental upserts omitting them.
    rt.update(|s, tx| {
        s.sorted = None;
        s.shortcut = None;
        s.row_span = Some(1);
        s.col_span = None;
        tx.focus("hdr", true);
    });
    rt.frame(2.0 / 60.0);
    let clear_patch: Value =
        rune_json::parse_owned(rt.core().web_a11y_patch(&mut mirror).expect("clear patch")).unwrap();
    let cleared = clear_patch["u"].as_array().expect("clear upserts");
    let hdr_c = find(cleared, "hdr");
    assert_eq!((hdr_c.get("so"), hdr_c.get("ks")), (None, None));
    assert_eq!(find(cleared, "save").get("ks"), None);
    let merged_c = find(cleared, "merged");
    assert_eq!((merged_c.get("rs"), merged_c.get("cs")), (None, None));

    let focus_hdr_c: Value =
        rune_json::parse_owned(rt.core().web_a11y_focus(&mut mirror).expect("cleared focus hdr")).unwrap();
    assert_eq!((focus_hdr_c.get("so"), focus_hdr_c.get("ks")), (None, None));
}
