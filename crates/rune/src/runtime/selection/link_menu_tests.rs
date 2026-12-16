use super::*;
use crate::el::{TextFlags, TextSpec};
use crate::{
    Cx, El, Env, Key, KeyEvent, Label, Link, Mods, PopupEntry, Runtime, TextStyle, TouchPhase, col,
    text,
};

fn item_summary(menu: &crate::PopupMenu) -> Vec<(&str, &str, bool)> {
    menu.entries()
        .iter()
        .map(|e| match e {
            PopupEntry::Item(i) => (i.id(), i.title(), i.is_enabled()),
            PopupEntry::Separator => ("---", "", false),
            PopupEntry::Submenu { title, .. } => ("submenu", title.as_str(), true),
            _ => unreachable!("unexpected PopupEntry variant"),
        })
        .collect()
}

fn plain_spec() -> TextSpec {
    let mut e = text("see https://example.com here").font(TextStyle::new(14.0, 400.0));
    e.text.take().unwrap().into_inner()
}

#[test]
fn link_address_accepts_real_urls_and_explicit_href_and_rejects_opaque_or_unsafe() {
    let mut spec = plain_spec();

    // Real openable schemes in id (including uppercase scheme normalization).
    for (url, want) in [
        ("https://example.com/a", "https://example.com/a"),
        ("HTTPS://example.com/up", "https://example.com/up"),
        ("http://example.com", "http://example.com"),
        ("mailto:hi@example.com", "mailto:hi@example.com"),
        ("  https://example.com/b  ", "https://example.com/b"),
    ] {
        let l = Link::new(0..3, url);
        assert_eq!(link_address(&spec, &l).as_deref(), Some(want), "{url}");
        assert_eq!(link_url(&spec, &l).as_deref(), Some(want), "{url}");
    }

    // Explicit Link::href on opaque internal id (absolute and relative).
    let opaque_with_href = Link::new(0..3, "doc-42").href("https://example.com/42");
    assert_eq!(link_address(&spec, &opaque_with_href).as_deref(), Some("https://example.com/42"));
    let trimmed_href = Link::new(0..3, "doc-42").href("  HTTPS://example.com/42  ");
    assert_eq!(link_address(&spec, &trimmed_href).as_deref(), Some("https://example.com/42"));
    let rel_href = Link::new(0..3, "doc-42").href("/notes/42");
    assert_eq!(link_address(&spec, &rel_href).as_deref(), Some("/notes/42"));

    // Whitespace, control characters, and unsafe schemes in href are rejected (and never fall back to id).
    for bad_href in [
        "   ",
        "https://example.com/a b",
        "https://example.com/\nfoo",
        "\x00https://example.com",
        "javascript:alert(1)",
        "JavaScript:alert(1)",
        "javascript://%0aalert(1)",
        "file:///etc/passwd",
        "data:text/html,<script>alert(1)</script>",
        "vbscript:msgbox(1)",
        "//evil.example/x",
    ] {
        let l = Link::new(0..3, "https://fallback.example").href(bad_href);
        assert_eq!(link_url(&spec, &l), None, "bad href link_url {bad_href:?}");
        assert_eq!(link_address(&spec, &l), None, "bad href link_address {bad_href:?}");
    }
    // Empty href() stores None, so openable id still resolves.
    let empty_href = Link::new(0..3, "https://example.com/ok").href("");
    assert_eq!(empty_href.href, None);
    assert_eq!(link_address(&spec, &empty_href).as_deref(), Some("https://example.com/ok"));

    // Bare opaque ids and disallowed schemes never get the default menu.
    for id in ["docs", "user:kit", "open-shifts", "mention:alex", "file:///etc/passwd", "javascript:alert(1)", "data:text/plain,hi"] {
        let l = Link::new(0..3, id);
        assert_eq!(link_address(&spec, &l), None, "id {id:?}");
    }

    // Non-link role (e.g. button chip) never gets the default menu, even with href.
    let chip = Link::new(0..3, "https://example.com").href("https://example.com").role("button");
    assert_eq!(link_address(&spec, &chip), None);
    assert_eq!(link_url(&spec, &chip), None);

    // El::link_menu(false) suppresses link_address while keeping semantic link_url.
    let real = Link::new(0..3, "https://example.com/docs");
    spec.flags.set(TextFlags::NO_LINK_MENU, true);
    assert_eq!(link_address(&spec, &real), None);
    assert_eq!(link_url(&spec, &real).as_deref(), Some("https://example.com/docs"));
    spec.flags.set(TextFlags::NO_LINK_MENU, false);

    // Redacted text never exposes link_address or link_url.
    spec.redacted = true;
    assert_eq!(link_address(&spec, &real), None);
    assert_eq!(link_url(&spec, &real), None);
    assert_eq!(link_address(&spec, &opaque_with_href), None);

    // TextSpec size invariant stays 112 bytes.
    assert_eq!(std::mem::size_of::<TextSpec>(), 112);
}

#[test]
fn build_context_menu_covers_every_target_combination() {
    let _guard = crate::labels::test_lock();

    let target = |has_link, has_on_link, selectable, copy_enabled| ContextMenuTarget {
        has_link, has_on_link, image: None, selectable, copy_enabled,
    };

    // Link + on_link + selectable + copy enabled.
    let m = build_context_menu(target(true, true, true, true)).unwrap();
    assert_eq!(item_summary(&m), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", true),
    ]);
    assert_eq!(m.find("copy").and_then(|i| i.key_equivalent_shortcut()).cloned(), "mod+c".parse::<crate::Shortcut>().ok());

    // Link + on_link + selectable + copy disabled.
    let m = build_context_menu(target(true, true, true, false)).unwrap();
    assert_eq!(item_summary(&m), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", false),
    ]);

    // Link + no on_link + selectable + copy enabled.
    let m = build_context_menu(target(true, false, true, true)).unwrap();
    assert_eq!(item_summary(&m), [
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", true),
    ]);

    // Link + no on_link + selectable + copy disabled.
    let m = build_context_menu(target(true, false, true, false)).unwrap();
    assert_eq!(item_summary(&m), [
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", false),
    ]);

    // Link + on_link + non-selectable.
    let m = build_context_menu(target(true, true, false, false)).unwrap();
    assert_eq!(item_summary(&m), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
    ]);

    // Link + no on_link + non-selectable.
    let m = build_context_menu(target(true, false, false, false)).unwrap();
    assert_eq!(item_summary(&m), [
        ("copy-link", "Copy Link", true),
    ]);

    // No link + selectable (with and without selection).
    let m = build_context_menu(target(false, false, true, true)).unwrap();
    assert_eq!(item_summary(&m), [("copy", "Copy", true)]);
    let m = build_context_menu(target(false, false, true, false)).unwrap();
    assert_eq!(item_summary(&m), [("copy", "Copy", false)]);

    // Nothing under pointer.
    assert!(build_context_menu(target(false, false, false, false)).is_none());
}

#[derive(Default)]
struct App {
    selectable: bool,
    with_on_link: bool,
    link_menu_on: bool,
    with_link_secondary: bool,
    with_ancestor_secondary: bool,
    with_self_secondary: bool,
    opened: Vec<(String, Option<[f32; 4]>)>,
    link_secondary: Vec<String>,
    ancestor_secondary: usize,
    self_secondary: usize,
}

fn scene_view(s: &App, _: &mut Cx<App>) -> El {
    let body = "Read Rune Docs or open key or bad scheme or chip here.";
    // "Rune Docs" = 5..14, "open key" = 18..26, "bad scheme" = 30..40, "chip" = 44..48
    let mut t = text(body)
        .key("doc")
        .font(TextStyle::new(14.0, 400.0).lh(20.0))
        .w(420.0)
        .selectable(s.selectable)
        .link_menu(s.link_menu_on)
        .link(Link::new(5..14, "https://example.com/docs"))
        .link(Link::new(18..26, "doc-42").href("https://example.com/doc-42"))
        .link(Link::new(30..40, "internal-key"))
        .link(Link::new(44..48, "https://example.com/chip").role("button"));
    if s.with_on_link {
        t = t.on_link(|s: &mut App, id, tx| s.opened.push((id.to_owned(), tx.link_rect())));
    }
    if s.with_link_secondary {
        t = t.on_link_secondary(|s: &mut App, id, _, _| s.link_secondary.push(id.to_owned()));
    }
    if s.with_self_secondary {
        t = t.on_secondary_press(|s: &mut App, _, _| s.self_secondary += 1);
    }
    let mut wrap = col().key("row").size(460.0, 120.0).padding(12.0).child(t);
    if s.with_ancestor_secondary {
        wrap = wrap.on_secondary_press(|s: &mut App, _, _| s.ancestor_secondary += 1);
    }
    wrap
}

fn link_box<S>(rt: &Runtime<S>, id: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("missing link {id}"))
        .rect
}

fn center(r: [f32; 4]) -> (f32, f32) {
    (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
}

#[test]
fn right_click_opens_default_link_menu_runs_open_copy_link_and_preserves_selection() {
    let _guard = crate::labels::test_lock();
    let clip = crate::clipboard::memory();
    let mut rt = Runtime::new(
        App { selectable: true, with_on_link: true, link_menu_on: true, ..App::default() },
        scene_view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    // 1. Right-click real URL link with no selection: Open Link + Copy Link + --- + Copy (disabled).
    // Selection must remain empty (no macOS word selection on link right-click).
    let docs = link_box(&rt, "https://example.com/docs");
    let (x, y) = center(docs);
    rt.secondary_down(x, y);
    // Web claim must not be "app" for default link menu on selectable text.
    assert_eq!(rt.core().secondary_claim(), "text");
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert!(rt.selected_text().is_none(), "link right-click must not select a word on macOS");
    let menu = rt.popup_menu().expect("default link menu");
    assert_eq!(item_summary(menu), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", false),
    ]);

    // Picking "open-link" runs on_link with Tx::link_rect matching the drawn line box.
    rt.resolve_popup(Some("open-link")).unwrap();
    rt.frame(0.0);
    assert_eq!(rt.state.opened.len(), 1);
    assert_eq!(rt.state.opened[0].0, "https://example.com/docs");
    let got_rect = rt.state.opened[0].1.expect("tx.link_rect on open-link");
    assert!((got_rect[0] - docs[0]).abs() < 0.5 && (got_rect[1] - docs[1]).abs() < 0.5, "{got_rect:?} vs {docs:?}");
    // Idle after resolve: no extra frames requested.
    assert!(!rt.frame(1.0 / 60.0), "idle after resolving link menu");

    // 2. Right-click opaque id with Link::href: Copy Link writes href, NOT the opaque id.
    let href_link = link_box(&rt, "doc-42");
    let (hx, hy) = center(href_link);
    rt.secondary_down(hx, hy);
    rt.secondary_up(hx, hy);
    rt.frame(0.0);
    rt.resolve_popup(Some("copy-link")).unwrap();
    rt.frame(0.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("https://example.com/doc-42"));

    // 3. With an active selection spanning the link, right-clicking keeps the selection intact;
    // Copy copies selected text + HTML, and Copy Link copies the link URL.
    rt.update(|_, tx| tx.select_text("doc", 0..14));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("Read Rune Docs"));
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("Read Rune Docs"), "selection preserved on link right-click");
    let menu = rt.popup_menu().expect("link menu with selection");
    assert_eq!(item_summary(menu), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", true),
    ]);
    rt.resolve_popup(Some("copy")).unwrap();
    rt.frame(0.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("Read Rune Docs"));
    assert!(clip.content().and_then(|c| c.html().map(str::to_owned)).is_some(), "Copy copies rich HTML alongside plain text");

    // 4. Bare opaque id and role("button") chip fall back to Copy-only selection menu.
    for id in ["internal-key", "https://example.com/chip"] {
        let r = link_box(&rt, id);
        let (bx, by) = center(r);
        rt.secondary_down(bx, by);
        rt.secondary_up(bx, by);
        rt.frame(0.0);
        let menu = rt.popup_menu().unwrap_or_else(|| panic!("selection menu for {id}"));
        assert_eq!(item_summary(menu).iter().map(|i| i.0).collect::<Vec<_>>(), ["copy"], "{id} must not get link items");
        rt.resolve_popup(None).unwrap();
        rt.frame(0.0);
    }

    // 5. Non-selectable text with real URL still opens [open-link, copy-link] and claims "" on web.
    rt.update(|s, _| s.selectable = false);
    rt.frame(0.0);
    let docs = link_box(&rt, "https://example.com/docs");
    let (x, y) = center(docs);
    rt.secondary_down(x, y);
    assert_eq!(rt.core().secondary_claim(), "");
    rt.secondary_up(x, y);
    rt.frame(0.0);
    let menu = rt.popup_menu().expect("non-selectable link menu");
    assert_eq!(item_summary(menu), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
    ]);
    rt.resolve_popup(None).unwrap();
    rt.frame(0.0);

    // 6. Without on_link, only Copy Link appears.
    rt.update(|s, _| s.with_on_link = false);
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(item_summary(rt.popup_menu().unwrap()), [("copy-link", "Copy Link", true)]);
    rt.resolve_popup(None).unwrap();
    rt.frame(0.0);

    // 7. link_menu(false) disables default link menu (nothing opens on non-selectable text).
    rt.update(|s, _| s.link_menu_on = false);
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert!(rt.popup_menu().is_none());
}

#[test]
fn precedence_yields_to_on_link_secondary_and_element_or_ancestor_on_secondary_press() {
    let _guard = crate::labels::test_lock();

    // Ancestor on_secondary_press wins over default link menu (pointer and keyboard).
    let mut rt = Runtime::new(
        App {
            selectable: true,
            with_on_link: true,
            link_menu_on: true,
            with_ancestor_secondary: true,
            ..App::default()
        },
        scene_view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let (x, y) = center(link_box(&rt, "https://example.com/docs"));
    rt.secondary_down(x, y);
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.ancestor_secondary, 1);
    assert!(rt.popup_menu().is_none());

    rt.update(|_, tx| tx.focus("https://example.com/docs", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(rt.state.ancestor_secondary, 2, "Menu key also yields to ancestor on_secondary_press");
    assert!(rt.popup_menu().is_none());

    // Element's own on_secondary_press wins over default link menu.
    rt.update(|s, _| { s.with_ancestor_secondary = false; s.with_self_secondary = true; });
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.self_secondary, 1);
    assert!(rt.popup_menu().is_none());

    // Explicit on_link_secondary wins over ancestor on_secondary_press and default link menu.
    rt.update(|s, _| { s.with_self_secondary = false; s.with_ancestor_secondary = true; s.with_link_secondary = true; });
    rt.frame(0.0);
    rt.secondary_down(x, y);
    assert_eq!(rt.core().secondary_claim(), "app");
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.link_secondary, ["https://example.com/docs"]);
    assert_eq!(rt.state.ancestor_secondary, 2);
    assert!(rt.popup_menu().is_none());
}

#[test]
fn keyboard_touch_accesskit_and_labels_drive_the_default_link_menu() {
    let _guard = crate::labels::test_lock();
    let clip = crate::clipboard::memory();
    let mut rt = Runtime::new(
        App { selectable: true, with_on_link: true, link_menu_on: true, ..App::default() },
        scene_view,
        (460.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.use_clipboard(&clip);
    rt.frame(0.0);

    // 1. ContextMenu key on focused link opens the default link menu.
    rt.update(|_, tx| tx.focus("doc-42", true));
    rt.frame(0.0);
    rt.key(KeyEvent { key: Key::ContextMenu, mods: Mods::default() });
    rt.frame(0.0);
    assert_eq!(item_summary(rt.popup_menu().expect("Menu key link menu")), [
        ("open-link", "Open Link", true),
        ("copy-link", "Copy Link", true),
        ("---", "", false),
        ("copy", "Copy", false),
    ]);
    rt.resolve_popup(Some("copy-link")).unwrap();
    rt.frame(0.0);
    assert_eq!(clip.text().as_deref().map(String::as_str), Some("https://example.com/doc-42"));

    // 2. Shift+F10 on focused link opens the same menu and runs on_link.
    rt.key(KeyEvent { key: Key::Function(10), mods: Mods { shift: true, ..Mods::default() } });
    rt.frame(0.0);
    assert!(rt.popup_menu().is_some(), "Shift+F10 opens default link menu");
    rt.resolve_popup(Some("open-link")).unwrap();
    rt.frame(0.0);
    assert_eq!(rt.state.opened.len(), 1);
    assert_eq!(rt.state.opened[0].0, "doc-42");

    // 3. Touch long-press on a link opens the default link menu.
    let (x, y) = center(link_box(&rt, "https://example.com/docs"));
    rt.touch(1, TouchPhase::Started, x, y, 0.0);
    rt.frame(0.0);
    rt.frame(0.6);
    assert!(rt.popup_menu().is_some(), "touch long-press opens default link menu");
    rt.resolve_popup(None).unwrap();
    rt.touch(1, TouchPhase::Ended, x, y, 0.6);
    rt.frame(0.0);

    // 4. AccessKit exposes url from Link::href and ShowContextMenu action on eligible links,
    //    and executing ShowContextMenu opens the default link menu.
    let tree = rt.accessibility_tree();
    let href_node = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("doc-42")).expect("doc-42 a11y node");
    assert_eq!(href_node.1.url(), Some("https://example.com/doc-42"));
    assert!(href_node.1.supports_action(rune_a11y::Action::ShowContextMenu));
    let opaque_node = tree.nodes.iter().find(|(_, n)| n.author_id() == Some("internal-key")).expect("opaque a11y node");
    assert_eq!(opaque_node.1.url(), None);
    assert!(!opaque_node.1.supports_action(rune_a11y::Action::ShowContextMenu));

    let req = rune_a11y::ActionRequest {
        action: rune_a11y::Action::ShowContextMenu,
        target_tree: rune_a11y::TreeId::ROOT,
        target_node: href_node.0,
        data: None,
    };
    assert!(rt.core_mut().a11y_action(&req));
    rt.frame(0.0);
    assert!(rt.popup_menu().is_some(), "AccessKit ShowContextMenu opens default link menu");
    rt.resolve_popup(None).unwrap();
    rt.frame(0.0);

    // 5. set_labels localises OpenLink and CopyLink.
    crate::set_labels(|l| match l {
        Label::OpenLink => Some("Ouvrir le lien".into()),
        Label::CopyLink => Some("Copier le lien".into()),
        Label::Copy => Some("Copier".into()),
        _ => None,
    });
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(item_summary(rt.popup_menu().expect("localised menu")), [
        ("open-link", "Ouvrir le lien", true),
        ("copy-link", "Copier le lien", true),
        ("---", "", false),
        ("copy", "Copier", false),
    ]);
    rt.resolve_popup(None).unwrap();
    rt.frame(0.0);
}


#[test]
fn accesskit_and_context_menu_reject_unsafe_href_and_id_schemes() {
    let _guard = crate::labels::test_lock();
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let body = "good mail badjs badfile badid fallback";
        // good: 0..4, mail: 5..9, badjs: 10..15, badfile: 16..23, badid: 24..29, fallback: 30..38
        col().size(460.0, 120.0).padding(12.0).child(
            text(body)
                .key("links")
                .font(TextStyle::new(14.0, 400.0).lh(20.0))
                .w(420.0)
                .link(Link::new(0..4, "doc-ok").href("https://example.com/ok"))
                .link(Link::new(5..9, "mailto:hi@example.com"))
                .link(Link::new(10..15, "bad-js").href("javascript:alert(1)"))
                .link(Link::new(16..23, "bad-file").href("file:///etc/passwd"))
                .link(Link::new(24..29, "file:///etc/shadow"))
                .link(Link::new(30..38, "https://example.com/fallback").href("javascript:void(0)")),
        )
    }

    let mut rt = Runtime::new((), view, (460.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let node_of = |id: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(id))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing a11y node {id}"))
    };

    // Safe https: and mailto: URLs resolve and expose ShowContextMenu.
    assert_eq!(node_of("doc-ok").url(), Some("https://example.com/ok"));
    assert!(node_of("doc-ok").supports_action(rune_a11y::Action::ShowContextMenu));
    assert_eq!(node_of("mailto:hi@example.com").url(), Some("mailto:hi@example.com"));
    assert!(node_of("mailto:hi@example.com").supports_action(rune_a11y::Action::ShowContextMenu));

    // Unsafe javascript:/file: hrefs and ids expose neither AccessKit url nor ShowContextMenu.
    for id in ["bad-js", "bad-file", "file:///etc/shadow", "https://example.com/fallback"] {
        let node = node_of(id);
        assert_eq!(node.url(), None, "unsafe link {id} must not expose AccessKit url");
        assert!(!node.supports_action(rune_a11y::Action::ShowContextMenu), "unsafe link {id} must not expose ShowContextMenu");

        let (x, y) = center(link_box(&rt, id));
        rt.secondary_down(x, y);
        rt.secondary_up(x, y);
        rt.frame(0.0);
        assert!(rt.popup_menu().is_none(), "unsafe link {id} must not open default Copy Link menu");
    }
}
