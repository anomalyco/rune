use super::*;
use rune::{Cx, Env, Key, KeyEvent, Mods, PillStyle, Pixels, Runtime};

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

fn make_pill_logo(r: u8, g: u8, b: u8) -> Pixels {
    let px = Pixels::new();
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    px.set(16, 16, rgba);
    px
}

fn find_a11y_role<'a>(node: &'a serde_json::Value, role: &str, out: &mut Vec<&'a serde_json::Value>) {
    if node.get("role").and_then(|v| v.as_str()) == Some(role) {
        out.push(node);
    }
    if let Some(children) = node.get("children").and_then(|v| v.as_array()) {
        for c in children {
            find_a11y_role(c, role, out);
        }
    }
}

#[test]
fn link_pill_draws_capsule_with_image_inside_and_supports_non_http_schemes() {
    const CHIP: Color = Color { r: 0.18, g: 0.42, b: 0.88, a: 0.22 };
    const BORDER: Color = Color { r: 0.25, g: 0.55, b: 0.95, a: 0.85 };
    const FG: Color = Color { r: 0.95, g: 0.97, b: 1.0, a: 1.0 };

    struct App {
        logo: Pixels,
        with_image: bool,
    }

    fn view(s: &App, _: &mut Cx<App>) -> El {
        let logo = s.logo.clone();
        let with_image = s.with_image;
        col().w(420.0).child(
            Markdown::new("[Gmail](plugin:gmail) get me my recent emails")
                .link_pill(move |url| {
                    (url == "plugin:gmail").then(|| {
                        (
                            PillStyle::new().bg(CHIP).fg(FG).ring(BORDER, 1.0).radius(999.0),
                            with_image.then(|| logo.clone()),
                        )
                    })
                })
                .render(&MarkdownStyle::neutral(true)),
        )
    }

    let mut rt = Runtime::new(
        App { logo: make_pill_logo(220, 60, 50), with_image: true },
        view,
        (440.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    let ringed: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_RECT && q.params[0] > 0.5 && q.border[3] > 0.5)
        .copied()
        .collect();
    assert_eq!(ringed.len(), 1, "one capsule pill chip: {ringed:?}");
    let chip = ringed[0];
    assert!((chip.params[0] - 1.0).abs() < 0.01);
    assert!((chip.radii[0] - chip.rect[3] * 0.5).abs() < 0.5, "capsule radius clamped to half height: {chip:?}");

    let imgs: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_IMAGE)
        .copied()
        .collect();
    assert_eq!(imgs.len(), 1, "one leading logo inside the pill: {imgs:?}");
    let img = imgs[0];
    assert!(
        img.rect[0] >= chip.rect[0] - 0.5
            && img.rect[0] + img.rect[2] <= chip.rect[0] + chip.rect[2] + 0.5
            && img.rect[1] >= chip.rect[1] - 0.5
            && img.rect[1] + img.rect[3] <= chip.rect[1] + chip.rect[3] + 0.5,
        "logo {:?} must sit inside capsule pill chip {:?}",
        img.rect,
        chip.rect,
    );

    // No default link underline should be drawn under a pill link.
    let underlines: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_RECT && q.rect[3] <= 1.5 && q.fill[3] > 0.01)
        .copied()
        .collect();
    assert!(underlines.is_empty(), "pill link must not emit default link underline: {underlines:?}");

    // Without an image (None), the pill chip still renders with zero KIND_IMAGE quads.
    rt.update(|s, _| s.with_image = false);
    rt.frame(1.0 / 60.0);
    assert!(rt.instances.iter().all(|q| q.params[1] != rune::render::KIND_IMAGE));
    let no_img_chip = rt
        .instances
        .iter()
        .find(|q| q.params[1] == rune::render::KIND_RECT && q.params[0] > 0.5 && q.border[3] > 0.5)
        .copied()
        .expect("pill without image still renders chip");
    assert!(no_img_chip.rect[2] < chip.rect[2] - 4.0, "pill with image reserves leading room");
}

#[test]
fn link_pill_replaces_link_icons_link_style_and_link_ring_leaving_other_links_unchanged() {
    const PILL_BG: Color = Color { r: 0.15, g: 0.45, b: 0.9, a: 0.25 };
    const PILL_RING: Color = Color { r: 0.2, g: 0.6, b: 1.0, a: 1.0 };
    const OTHER_BG: Color = Color { r: 0.85, g: 0.4, b: 0.1, a: 0.3 };
    const OTHER_RING: Color = Color { r: 0.9, g: 0.5, b: 0.15, a: 1.0 };

    struct App {
        pill_logo: Pixels,
        fav_logo: Pixels,
        fav_asked: Rc<RefCell<Vec<String>>>,
    }

    let fav_asked: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        App {
            pill_logo: make_pill_logo(230, 50, 40),
            fav_logo: make_pill_logo(40, 200, 90),
            fav_asked: fav_asked.clone(),
        },
        |s: &App, _: &mut Cx<App>| {
            let pill_logo = s.pill_logo.clone();
            let fav_logo = s.fav_logo.clone();
            let asked = s.fav_asked.clone();
            let style = MarkdownStyle::neutral(true).link_icons(16.0, 3.0);
            col().w(520.0).child(
                Markdown::new("[Gmail](https://app.chip/plugin:gmail) and [Docs](https://docs.example.com)")
                    .link_pill(move |url| {
                        url.starts_with("https://app.chip/plugin:").then(|| {
                            (PillStyle::new().bg(PILL_BG).ring(PILL_RING, 1.0).radius(999.0), Some(pill_logo.clone()))
                        })
                    })
                    .link_style(|_| Some((Span::new(0, 0).bg(OTHER_BG, 2.0), LinkPaint::new().underline(OTHER_RING))))
                    .link_ring(|_| Some((OTHER_RING, 1.0)))
                    .link_favicon(move |url| {
                        asked.borrow_mut().push(url.to_owned());
                        Some(fav_logo.clone())
                    })
                    .on_link(|_: &mut App, _| {})
                    .render(&style),
            )
        },
        (540.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);

    // link_favicon must NOT be queried for the pill link, only for the regular https link.
    let asked = fav_asked.borrow().clone();
    assert!(!asked.is_empty());
    assert!(asked.iter().all(|u| u == "https://docs.example.com"), "pill link must not query link_favicon: {asked:?}");

    let pill_ring_premul = PILL_RING.premul(1.0);
    let other_ring_premul = OTHER_RING.premul(1.0);
    let has_border = |want: [f32; 4]| {
        rt.instances.iter().any(|q| {
            q.params[1] == rune::render::KIND_RECT
                && q.params[0] > 0.5
                && (0..4).all(|k| (q.border[k] - want[k]).abs() < 0.02)
        })
    };
    assert!(has_border(pill_ring_premul), "matched link draws pill ring");
    assert!(has_border(other_ring_premul), "unmatched link keeps link_style + link_ring");

    // Hovering the pill link must not leak link_style's hover underline.
    let (px, py) = rt.find("https://app.chip/plugin:gmail").expect("pill link");
    rt.pointer_move(px, py);
    rt.frame(1.0 / 60.0);
    let underlines: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_RECT && q.rect[3] <= 1.5 && q.fill[3] > 0.01)
        .copied()
        .collect();
    assert!(underlines.is_empty(), "hovering pill link must not leak link_style underline: {underlines:?}");

    // Default link parity when link_pill is not set: standard accent + underline span, zero pills.
    let style = MarkdownStyle::neutral(true);
    let blocks = parse("[Gmail](https://app.chip/plugin:gmail) and [Docs](https://docs.example.com)");
    let Block::Para(inl) = &blocks[0] else { panic!() };
    let md_default = Markdown::new("");
    let r_default = test_renderer(&md_default, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let spans = r_default.spans(inl, style.body);
    assert_eq!(
        spans.iter().filter(|sp| sp.color == Some(style.accent) && sp.underline == Some(style.link_underline)).count(),
        2,
        "default link rendering stays 100% unchanged when link_pill is unset: {spans:?}",
    );
}

#[test]
fn link_pill_hit_tests_image_and_label_keeps_hover_secondary_help_keyboard_a11y_and_copy() {
    const CHIP: Color = Color { r: 0.2, g: 0.45, b: 0.9, a: 0.25 };
    const BORDER: Color = Color { r: 0.3, g: 0.6, b: 1.0, a: 0.9 };

    #[derive(Default)]
    struct App {
        logo: Pixels,
        opened: Vec<String>,
        secondary: Vec<String>,
        hovered: Vec<(Option<String>, Option<[f32; 4]>)>,
    }

    let mut rt = Runtime::new(
        App { logo: make_pill_logo(230, 70, 50), ..Default::default() },
        |s: &App, _: &mut Cx<App>| {
            let logo = s.logo.clone();
            col().w(420.0).child(
                Markdown::new("Ask [Gmail](plugin:gmail) now.")
                    .selectable(true)
                    .link_pill(move |url| {
                        (url == "plugin:gmail").then(|| {
                            (PillStyle::new().bg(CHIP).ring(BORDER, 1.0).radius(999.0), Some(logo.clone()))
                        })
                    })
                    .link_help(|url| Some(format!("Open {url}")))
                    .on_link(|st: &mut App, url| st.opened.push(url.to_owned()))
                    .on_link_secondary(|st: &mut App, url, _, _| st.secondary.push(url.to_owned()))
                    .on_link_hover(|st: &mut App, url, rect, _| st.hovered.push((url.map(str::to_owned), rect)))
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (440.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let chip = rt
        .instances
        .iter()
        .find(|q| q.params[1] == rune::render::KIND_RECT && q.params[0] > 0.5)
        .copied()
        .expect("pill chip");
    let img = rt
        .instances
        .iter()
        .find(|q| q.params[1] == rune::render::KIND_IMAGE)
        .copied()
        .expect("pill image");

    let link_el = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "link" && e.key.as_deref() == Some("plugin:gmail"))
        .expect("link element");
    assert_eq!(link_el.label.as_deref(), Some("Gmail"));
    assert_eq!(link_el.help.as_deref(), Some("Open plugin:gmail"));
    assert!(
        link_el.rect[0] <= img.rect[0] + 0.5 && link_el.rect[0] + link_el.rect[2] >= chip.rect[0] + chip.rect[2] - 0.5,
        "link rect {:?} covers pill chip {:?} including image {:?}",
        link_el.rect,
        chip.rect,
        img.rect,
    );

    // Clicking, right-clicking, and hovering directly on the logo inside the pill all hit the link!
    let (ix, iy) = (img.rect[0] + img.rect[2] * 0.5, img.rect[1] + img.rect[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.frame(1.0 / 60.0);
    let (h_url, h_rect) = rt.state.hovered.last().cloned().expect("hover fired");
    assert_eq!(h_url.as_deref(), Some("plugin:gmail"));
    let h_rect = h_rect.expect("hover rect");
    assert!(h_rect[0] <= img.rect[0] + 0.5 && h_rect[0] + h_rect[2] >= chip.rect[0] + chip.rect[2] - 0.5);

    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(2.0 / 60.0);
    assert_eq!(rt.state.opened, ["plugin:gmail"]);

    rt.secondary_down(ix, iy);
    rt.secondary_up(ix, iy);
    rt.frame(3.0 / 60.0);
    assert_eq!(rt.state.secondary, ["plugin:gmail"]);

    // Moving onto surrounding plain text ("Ask") leaves link hover.
    rt.pointer_move(4.0, iy);
    rt.frame(4.0 / 60.0);
    assert_eq!(rt.state.hovered.last().map(|(u, _)| u.as_deref()), Some(None));

    // Keyboard navigation: Tab focuses the pill link and Enter activates it.
    rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
    rt.frame(5.0 / 60.0);
    assert!(
        rt.elements().into_iter().any(|e| e.focused && e.key.as_deref() == Some("plugin:gmail")),
        "Tab must focus pill link",
    );
    rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
    rt.frame(6.0 / 60.0);
    assert_eq!(rt.state.opened, ["plugin:gmail", "plugin:gmail"]);

    // Accessibility tree exposes the link with label "Gmail" and no duplicate image node.
    let tree = rt.accessibility_json();
    let mut a11y_links = Vec::new();
    let mut a11y_images = Vec::new();
    find_a11y_role(&tree, "link", &mut a11y_links);
    find_a11y_role(&tree, "image", &mut a11y_images);
    assert_eq!(a11y_links.len(), 1);
    assert_eq!(a11y_links[0]["name"].as_str(), Some("Gmail"));
    assert!(a11y_images.is_empty(), "pill logo stays decorative in accessibility tree: {a11y_images:?}");

    // Selection + copy copies clean plain text without Markdown syntax or placeholder chars.
    rt.pointer_move(2.0, iy);
    rt.pointer_down(2.0, iy);
    rt.pointer_up(2.0, iy);
    rt.frame(7.0 / 60.0);
    let cmd = Mods { cmd: true, ..Mods::default() };
    rt.key(KeyEvent { key: Key::Command('a'), mods: cmd });
    rt.frame(8.0 / 60.0);
    rt.key(KeyEvent { key: Key::Command('c'), mods: cmd });
    rt.frame(9.0 / 60.0);
    assert_eq!(rt.copy_request.as_deref(), Some("Ask Gmail now."));
}

#[test]
fn link_pill_wraps_whole_in_narrow_container_and_widens_table_column() {
    const CHIP: Color = Color { r: 0.2, g: 0.5, b: 0.9, a: 0.22 };
    const BORDER: Color = Color { r: 0.3, g: 0.6, b: 1.0, a: 0.85 };

    struct WrapApp {
        logo: Pixels,
        opened: Vec<String>,
    }

    let mut rt = Runtime::new(
        WrapApp { logo: make_pill_logo(200, 50, 50), opened: Vec::new() },
        |s: &WrapApp, _: &mut Cx<WrapApp>| {
            let logo = s.logo.clone();
            col().w(125.0).child(
                Markdown::new("Please open [Gmail](plugin:gmail) right away.")
                    .link_pill(move |url| {
                        (url == "plugin:gmail").then(|| {
                            (PillStyle::new().bg(CHIP).ring(BORDER, 1.0).radius(999.0), Some(logo.clone()))
                        })
                    })
                    .on_link(|st: &mut WrapApp, url| st.opened.push(url.to_owned()))
                    .render(&MarkdownStyle::neutral(true)),
            )
        },
        (140.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let chips: Vec<_> = rt
        .instances
        .iter()
        .filter(|q| q.params[1] == rune::render::KIND_RECT && q.params[0] > 0.5)
        .copied()
        .collect();
    assert_eq!(chips.len(), 1, "wrapped pill moves whole onto its line without splitting: {chips:?}");
    let img = rt
        .instances
        .iter()
        .find(|q| q.params[1] == rune::render::KIND_IMAGE)
        .copied()
        .expect("wrapped pill image");
    assert!(
        img.rect[0] >= chips[0].rect[0] - 0.5 && img.rect[0] + img.rect[2] <= chips[0].rect[0] + chips[0].rect[2] + 0.5,
        "wrapped logo stays inside chip",
    );
    // Clicking the wrapped pill's image still activates on_link.
    let (ix, iy) = (img.rect[0] + img.rect[2] * 0.5, img.rect[1] + img.rect[3] * 0.5);
    rt.pointer_move(ix, iy);
    rt.pointer_down(ix, iy);
    rt.pointer_up(ix, iy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.opened, ["plugin:gmail"]);

    // Table column measurement accounts for the pill's horizontal padding + image room.
    struct TableApp {
        logo: Pixels,
        as_pill: bool,
    }
    let table_src = "| App | Action |\n| --- | --- |\n| [Gmail](plugin:gmail) | Inbox |";
    let measure_col0 = |as_pill: bool| -> f32 {
        let mut rt = Runtime::new(
            TableApp { logo: make_pill_logo(220, 60, 50), as_pill },
            move |s: &TableApp, _: &mut Cx<TableApp>| {
                let logo = s.logo.clone();
                let mut md = Markdown::new(table_src);
                if s.as_pill {
                    md = md.link_pill(move |url| {
                        (url == "plugin:gmail").then(|| {
                            (PillStyle::new().bg(CHIP).ring(BORDER, 1.0).radius(999.0), Some(logo.clone()))
                        })
                    });
                }
                col().w(480.0).child(md.render(&MarkdownStyle::neutral(true)))
            },
            (500.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.elements()
            .into_iter()
            .find(|e| e.role == "cell" && e.key.as_deref() == Some("c0"))
            .expect("first body cell")
            .rect[2]
    };
    let plain_w = measure_col0(false);
    let pill_w = measure_col0(true);
    assert!(
        pill_w > plain_w + 15.0,
        "table column with link_pill ({pill_w}) must widen past plain link column ({plain_w})",
    );
}

#[test]
fn link_pill_respects_link_targets_refusal() {
    let seen: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    struct App {
        logo: Pixels,
        seen: Rc<RefCell<Vec<String>>>,
    }

    let mut rt = Runtime::new(
        App { logo: make_pill_logo(40, 180, 90), seen: seen.clone() },
        |s: &App, _: &mut Cx<App>| {
            let logo = s.logo.clone();
            let seen = s.seen.clone();
            Markdown::new("[Ok](plugin:ok) and [No](plugin:blocked)")
                .link_targets(|url| url == "plugin:ok")
                .link_pill(move |url| {
                    seen.borrow_mut().push(url.to_owned());
                    Some((PillStyle::new().bg(Color::WHITE.alpha(0.2)).radius(999.0), Some(logo.clone())))
                })
                .on_link(|_: &mut App, _| {})
                .render(&MarkdownStyle::neutral(true))
        },
        (420.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let urls = seen.borrow().clone();
    assert!(!urls.is_empty());
    assert!(urls.iter().all(|u| u == "plugin:ok"), "refused link must not invoke link_pill: {urls:?}");
    assert_eq!(rt.instances.iter().filter(|q| q.params[1] == rune::render::KIND_IMAGE).count(), 1);
}

#[test]
fn link_pill_key_keeps_streaming_chunks_memoised_and_invalidates_only_link_chunks() {
    use super::render::{memo_lookups, reset_memo_lookups};

    struct State {
        src: String,
        pill_key: u32,
        pill_calls: Rc<Cell<usize>>,
        keyed: bool,
        style: MarkdownStyle,
    }

    let mut src = String::from("Open [Gmail](plugin:gmail) in c0.\n\n");
    for i in 1..66 {
        src.push_str(&format!("Settled paragraph {i} with plain prose.\n\n"));
    }
    src.push_str("Streaming tail");

    let pill_calls = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        State {
            src,
            pill_key: 1,
            pill_calls: pill_calls.clone(),
            keyed: true,
            style: MarkdownStyle::neutral(true),
        },
        |s: &State, _| {
            let pk = s.pill_key;
            let pc = s.pill_calls.clone();
            let px = make_pill_logo((pk * 40) as u8, 80, 180);
            let mut md = Markdown::new(&s.src)
                .streaming(true)
                .on_link(|_: &mut State, _| {})
                .link_pill(move |url| {
                    pc.set(pc.get() + 1);
                    (url == "plugin:gmail").then(|| {
                        (
                            PillStyle::new()
                                .bg(Color { r: 0.2, g: 0.4, b: 0.9, a: 0.2 + 0.05 * pk as f32 })
                                .radius(999.0),
                            Some(px.clone()),
                        )
                    })
                });
            if s.keyed {
                md = md.link_pill_key(pk);
            }
            col().w(640.0).child(md.render(&s.style).key("md"))
        },
        (680.0, 3200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(pill_calls.get() > 0);

    // Streaming token append: ZERO settled block rebuilds and ZERO link_pill re-queries.
    reset_block_builds();
    reset_memo_lookups();
    pill_calls.set(0);
    rt.update(|s, _| s.src.push_str(" token1"));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled pill-link chunks stay memoised across streaming tokens");
    assert_eq!(memo_lookups(), 4, "c0 (with pill link) + c1 (plain) + b64 + b65 = 4 memo lookups");
    assert_eq!(pill_calls.get(), 0, "keyed link_pill must not re-run on memo hit");

    // Changing link_pill_key invalidates ONLY link-bearing chunk c0 (32 blocks; c1 stays cached).
    reset_block_builds();
    pill_calls.set(0);
    rt.update(|s, _| s.pill_key = 2);
    rt.frame(2.0 / 60.0);
    assert_eq!(block_builds(), 32, "only link-bearing chunk c0 rebuilds on link_pill_key change");
    assert!(pill_calls.get() > 0);

    // Unkeyed link_pill also detects closure output changes on settled blocks.
    rt.update(|s, _| {
        s.keyed = false;
        s.pill_key = 3;
    });
    rt.frame(3.0 / 60.0);
    reset_block_builds();
    rt.update(|s, _| s.pill_key = 4);
    rt.frame(4.0 / 60.0);
    assert!(block_builds() >= 1, "unkeyed link_pill rebuilds settled block when output changes");
}
