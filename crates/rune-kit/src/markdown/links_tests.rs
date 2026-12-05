use super::*;
use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime};

#[test]
fn link_targets_default_keeps_all_destinations() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        Markdown::new("[site](https://example.com), [hosts](file:///etc/hosts), [run](javascript:alert(1)).")
            .on_link(|_: &mut (), _| {})
            .render(&MarkdownStyle::neutral(true))
    }

    let mut rt = Runtime::new((), view, (480.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "link")
        .filter_map(|e| e.key)
        .collect();
    assert_eq!(keys, ["https://example.com", "file:///etc/hosts", "javascript:alert(1)"]);
}

#[test]
fn link_targets_filters_written_reference_autolink_interaction_tooltip_and_tab_stops() {
    #[derive(Default)]
    struct App {
        opened: Vec<String>,
        secondary: Vec<String>,
        hovered: Vec<String>,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let src = concat!(
            "[site](https://example.com), [hosts](file:///etc/hosts), [run](javascript:alert(1)), [card](parcel:42).\n\n",
            "[ok][r1] and [no][r2], <https://angle.example>, <mailto:a@example.com>, https://bare.example and http://blocked.example.\n\n",
            "[r1]: https://ref.example\n",
            "[r2]: file:///etc/passwd\n",
        );
        col().w_full().child(
            Markdown::new(src)
                .link_targets(|url| {
                    url.starts_with("https:") || url.starts_with("parcel:")
                })
                .link_help(|url| Some(format!("open {url}")))
                .on_link(|s: &mut App, url| s.opened.push(url.to_owned()))
                .on_link_secondary(|s: &mut App, url, _, _| s.secondary.push(url.to_owned()))
                .on_link_hover(|s: &mut App, url, _, _| {
                    if let Some(u) = url {
                        s.hovered.push(u.to_owned());
                    }
                })
                .render(&MarkdownStyle::neutral(true)),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (600.0, 320.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let links: Vec<(String, Option<String>)> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "link")
        .map(|e| (e.key.unwrap_or_default(), e.help))
        .collect();
    assert_eq!(
        links,
        [
            ("https://example.com".into(), Some("open https://example.com".into())),
            ("parcel:42".into(), Some("open parcel:42".into())),
            ("https://ref.example".into(), Some("open https://ref.example".into())),
            ("https://angle.example".into(), Some("open https://angle.example".into())),
            ("https://bare.example".into(), Some("open https://bare.example".into())),
        ]
    );

    // The refused link labels still render in the paragraph text.
    let all_text: String = rt.elements().into_iter().filter_map(|e| e.text).collect::<Vec<_>>().join("\n");
    assert!(all_text.contains("hosts"), "refused inline label kept: {all_text:?}");
    assert!(all_text.contains("run"), "refused javascript label kept: {all_text:?}");
    assert!(all_text.contains("no"), "refused reference label kept: {all_text:?}");
    assert!(all_text.contains("a@example.com"), "refused mailto label kept: {all_text:?}");
    assert!(all_text.contains("http://blocked.example"), "refused autolink label kept: {all_text:?}");

    // Tab stops visit only the 5 allowed links and never stop on refused links.
    let mut visited = Vec::new();
    for _ in 0..6 {
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.0);
        if let Some(el) = rt.elements().into_iter().find(|e| e.focused) {
            if let Some(key) = el.key {
                visited.push(key);
            }
        }
    }
    assert_eq!(
        visited,
        [
            "https://example.com",
            "parcel:42",
            "https://ref.example",
            "https://angle.example",
            "https://bare.example",
            "https://example.com",
        ]
    );

    // Clicking, right-clicking and hovering an allowed link fire handlers; refused links do not exist as link targets.
    let (x, y) = rt.find("parcel:42").expect("allowed link exists");
    rt.pointer_move(x, y);
    rt.frame(0.0);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
    rt.secondary_down(x, y);
    rt.secondary_up(x, y);
    rt.frame(0.0);
    assert_eq!(rt.state.opened, ["parcel:42"]);
    assert_eq!(rt.state.secondary, ["parcel:42"]);
    assert_eq!(rt.state.hovered, ["parcel:42"]);
    assert!(rt.find("file:///etc/hosts").is_none());
    assert!(rt.find("javascript:alert(1)").is_none());
}

#[test]
fn link_targets_refused_link_preserves_inner_emphasis_and_inline_code_without_link_look() {
    let strong_ink = Color { r: 0.9, g: 0.4, b: 0.1, a: 1.0 };
    let code_ink = Color { r: 0.2, g: 0.8, b: 0.4, a: 1.0 };
    let style = MarkdownStyle::neutral(true).strong_color(strong_ink).inline_code_text(code_ink);
    let blocks = parse("[**bold** *em* `code`](javascript:alert(1)) and [ok](https://example.com)");
    let Block::Para(inl) = &blocks[0] else { panic!() };

    let md = Markdown::new("").link_targets(|url| url.starts_with("https:"));
    let r = test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let spans = r.spans(inl, style.body);

    // Refused link has no link colour or underline, while the allowed link does.
    let ok_start = inl.text.find("ok").unwrap() as u32;
    let ok_end = ok_start + 2;
    assert!(spans.iter().any(|sp| sp.start == ok_start && sp.end == ok_end && sp.color == Some(style.accent) && sp.underline == Some(style.link_underline)));
    assert!(!spans.iter().any(|sp| sp.end <= ok_start && (sp.color == Some(style.accent) || sp.underline == Some(style.link_underline))), "refused link must not receive link styling: {spans:?}");

    // Inner bold, italic and inline code keep their styles, and inline code gets its chip.
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "bold" && sp.weight == Some(style.strong_weight) && sp.color == Some(strong_ink)));
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "em" && sp.italic));
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "code" && sp.mono && sp.color == Some(code_ink) && sp.bg == Some(style.code_bg)));
}

#[test]
fn link_targets_filters_code_links_and_does_not_relink_code_inside_refused_links() {
    let cl_color = Color { r: 0.7, g: 0.3, b: 0.9, a: 1.0 };
    let style = MarkdownStyle::neutral(true);
    let src = "See `ok.rs`, `bad.rs`, and [`in_refused.rs`](javascript:alert(1)).";
    let blocks = parse(src);
    let Block::Para(inl) = &blocks[0] else { panic!() };

    let md = Markdown::new("")
        .code_link(cl_color, |code| match code {
            "ok.rs" => Some("parcel:ok.rs".into()),
            "bad.rs" => Some("file:///bad.rs".into()),
            "in_refused.rs" => Some("parcel:in_refused.rs".into()),
            _ => None,
        })
        .link_targets(|url| url.starts_with("parcel:"));
    let r = test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let spans = r.spans(inl, style.body);

    // `ok.rs` becomes a code link in `cl_color` with no code chip.
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "ok.rs" && sp.color == Some(cl_color) && sp.bg.is_none()));
    // `bad.rs` was refused by `link_targets` and stays a plain inline code chip.
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "bad.rs" && sp.bg == Some(style.code_bg) && sp.color != Some(cl_color)));
    // `in_refused.rs` was inside a refused written link and stays plain inline code (not re-linked by `code_link`).
    assert!(spans.iter().any(|sp| &inl.text[sp.start as usize..sp.end as usize] == "in_refused.rs" && sp.bg == Some(style.code_bg) && sp.color != Some(cl_color)));

    // Same check at runtime for role="link" elements.
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let cl_color = Color { r: 0.7, g: 0.3, b: 0.9, a: 1.0 };
        Markdown::new("See `ok.rs`, `bad.rs`, and [`in_refused.rs`](javascript:alert(1)).")
            .code_link(cl_color, |code| match code {
                "ok.rs" => Some("parcel:ok.rs".into()),
                "bad.rs" => Some("file:///bad.rs".into()),
                "in_refused.rs" => Some("parcel:in_refused.rs".into()),
                _ => None,
            })
            .link_targets(|url| url.starts_with("parcel:"))
            .on_link(|_: &mut (), _| {})
            .render(&MarkdownStyle::neutral(true))
    }

    let mut rt = Runtime::new((), view, (480.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "link")
        .filter_map(|e| e.key)
        .collect();
    assert_eq!(keys, ["parcel:ok.rs"]);
}

#[test]
fn link_targets_applies_to_headings_lists_quotes_tables_and_invalidates_settled_memo() {
    struct App {
        allow_parcel: bool,
        src: String,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let allow_parcel = s.allow_parcel;
        let style = MarkdownStyle::neutral(true).link_icons(14.0, 4.0);
        Markdown::new(&s.src)
            .streaming(true)
            .link_targets(move |url| url.starts_with("https://allowed.example") || (allow_parcel && url.starts_with("parcel:")))
            .on_link(|_: &mut App, _| {})
            .render(&style)
    }

    let src = concat!(
        "# [head](parcel:h) and [web](https://allowed.example/h)\n\n",
        "- [item](parcel:i) and [bad](https://blocked.example/i)\n\n",
        "> [quote](parcel:q)\n\n",
        "| [th](parcel:th) | [th-ok](https://allowed.example/th) |\n",
        "| --- | --- |\n",
        "| [td](parcel:td) | [td-bad](file:///etc/hosts) |\n\n",
        "trailing open block",
    );

    let mut rt = Runtime::new(App { allow_parcel: false, src: src.into() }, view, (600.0, 480.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let link_keys = |rt: &Runtime<App>| -> Vec<String> {
        rt.elements()
            .into_iter()
            .filter(|e| e.role == "link")
            .filter_map(|e| e.key)
            .collect()
    };

    assert_eq!(link_keys(&rt), ["https://allowed.example/h", "https://allowed.example/th"]);

    // Flipping the captured allowlist updates settled heading, list, quote and table blocks immediately.
    rt.update(|s, _| s.allow_parcel = true);
    rt.frame(0.0);
    assert_eq!(
        link_keys(&rt),
        [
            "parcel:h",
            "https://allowed.example/h",
            "parcel:i",
            "parcel:q",
            "parcel:th",
            "https://allowed.example/th",
            "parcel:td",
        ]
    );

    // Flipping back removes the parcel links again.
    rt.update(|s, _| s.allow_parcel = false);
    rt.frame(0.0);
    assert_eq!(link_keys(&rt), ["https://allowed.example/h", "https://allowed.example/th"]);
}

#[test]
fn link_targets_suppresses_link_favicon_and_icons_for_refused_https_links() {
    struct App {
        asked: Rc<RefCell<Vec<String>>>,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let asked = s.asked.clone();
        let style = MarkdownStyle::neutral(true).link_icons(14.0, 4.0);
        Markdown::new("[ok](https://allowed.example/a) and [no](https://blocked.example/b)")
            .link_targets(|url| url.starts_with("https://allowed.example/"))
            .link_favicon(move |url| {
                asked.borrow_mut().push(url.to_owned());
                None
            })
            .on_link(|_: &mut App, _| {})
            .render(&style)
    }

    let asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(App { asked: asked.clone() }, view, (480.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let urls = asked.borrow().clone();
    assert!(!urls.is_empty(), "allowed https link should query link_favicon");
    assert!(urls.iter().all(|u| u == "https://allowed.example/a"), "refused https link must not query link_favicon: {urls:?}");
}

#[test]
fn link_targets_applies_without_handlers_and_skips_link_style_ring_and_justify_atoms() {
    use std::cell::RefCell;

    let style_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let ring_seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    struct App {
        style_seen: Rc<RefCell<Vec<String>>>,
        ring_seen: Rc<RefCell<Vec<String>>>,
        allow_all: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let ss = s.style_seen.clone();
        let rs = s.ring_seen.clone();
        let allow_all = s.allow_all;
        let bg = Color { r: 0.2, g: 0.3, b: 0.9, a: 0.3 };
        Markdown::new("[allowed](https://allowed.example) and [blocked long label](javascript:alert(1))")
            .link_targets(move |url| allow_all || url.starts_with("https:"))
            .link_style(move |url| {
                ss.borrow_mut().push(url.to_owned());
                Some((Span::new(0, 0).bg(bg, 2.0), LinkPaint::new()))
            })
            .link_ring(move |url| {
                rs.borrow_mut().push(url.to_owned());
                Some((Color::WHITE, 1.0))
            })
            .render(&MarkdownStyle::neutral(true))
    }

    let mut rt = Runtime::new(
        App { style_seen: style_seen.clone(), ring_seen: ring_seen.clone(), allow_all: false },
        view,
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    assert!(style_seen.borrow().iter().all(|u| u == "https://allowed.example"), "refused link must not invoke link_style: {:?}", style_seen.borrow());
    assert!(ring_seen.borrow().iter().all(|u| u == "https://allowed.example"), "refused link must not invoke link_ring: {:?}", ring_seen.borrow());
    assert!(!style_seen.borrow().is_empty());
    assert!(!ring_seen.borrow().is_empty());

    // Refused links are no longer unbreakable justify atoms.
    let blocks = parse("[allowed](https://allowed.example) and [blocked long label](javascript:alert(1))");
    let Block::Para(inl) = &blocks[0] else { panic!() };
    let style = MarkdownStyle::neutral(true);
    let md = Markdown::new("").link_targets(|u| u.starts_with("https:"));
    let r = test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let resolved = r.resolve_links(inl);
    let ats = render::atoms_of(&resolved);
    let atom_texts: Vec<&str> = ats.iter().map(|rg| &resolved.text[rg.clone()]).collect();
    assert_eq!(atom_texts, ["allowed"]);
}
