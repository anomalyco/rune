use super::*;
use rune::{Cx, Env, Key, KeyEvent, Mods, PillStyle, Pixels, Runtime};

fn make_pill_logo(r: u8, g: u8, b: u8) -> Pixels {
    let px = Pixels::new();
    let mut rgba = Vec::with_capacity(16 * 16 * 4);
    for _ in 0..(16 * 16) {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    px.set(16, 16, rgba);
    px
}

fn find_a11y_role<'a>(node: &'a rune::rune_json::Value, role: &str, out: &mut Vec<&'a rune::rune_json::Value>) {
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
    const TABLE_SRC: &str = "| App | Action |\n| --- | --- |\n| [Gmail](plugin:gmail) | Inbox |";
    let measure_col0 = |as_pill: bool| -> f32 {
        let mut rt = Runtime::new(
            TableApp { logo: make_pill_logo(220, 60, 50), as_pill },
            |s: &TableApp, _: &mut Cx<TableApp>| {
                let logo = s.logo.clone();
                let mut md = Markdown::new(TABLE_SRC);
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

#[test]
fn link_pill_content_widths_include_per_side_rounding_headroom() {
    let style = MarkdownStyle::neutral(true);
    let font = style.body;

    // 3.5 pt per side is 7.0 pt unrounded, but rounds to 4.0 + 4.0 = 8.0 pt at 1x scale.
    let half_px = PillStyle::new().pad_x(3.5).margin_x(0.0);
    assert!((half_px.extra_width(font.size, false) - 7.0).abs() < 1e-4);

    let blocks = parse("[Gmail](plugin:gmail)");
    let Block::Para(inl) = &blocks[0] else { panic!("expected paragraph") };
    let md = Markdown::new("").link_pill(move |_| Some((half_px, None)));
    let r = test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let (resolved, code_ranges) = r.resolve_links_with_code(inl);
    let pills = r.resolve_link_pills(&resolved);
    let (spans, _) = r.spans_resolved_with_shortcuts(&resolved, &code_ranges, &[], &pills, font);
    let (base_min, base_max) = rune::text::content_widths(&resolved.text, &spans, font);
    let label_w = rune::text::measure(&resolved.text, &spans, font, None).0;
    let (min, max) = r.link_pill_content_widths(&resolved, &spans, &pills, font, (base_min, base_max));
    assert!(
        min >= label_w + 8.0 - 1e-4,
        "min width ({min}) must cover label ({label_w}) plus rounded 8.0 pt padding",
    );
    assert!(
        (max - (base_max.max(label_w) + 8.0)).abs() < 1e-4,
        "max width ({max}) must include 1.0 pt rounding headroom over 7.0 pt padding",
    );

    // Multiple pills on one line each round both sides independently.
    let two_blocks = parse("[One](plugin:a) [Two](plugin:b)");
    let Block::Para(two_inl) = &two_blocks[0] else { panic!("expected paragraph") };
    let (two_res, two_code) = r.resolve_links_with_code(two_inl);
    let two_pills = r.resolve_link_pills(&two_res);
    let (two_spans, _) = r.spans_resolved_with_shortcuts(&two_res, &two_code, &[], &two_pills, font);
    let (two_base_min, two_base_max) = rune::text::content_widths(&two_res.text, &two_spans, font);
    let (_, two_max) = r.link_pill_content_widths(&two_res, &two_spans, &two_pills, font, (two_base_min, two_base_max));
    assert!(
        (two_max - (two_base_max + 16.0)).abs() < 1e-4,
        "two pills must reserve 16.0 pt total (got {})",
        two_max - two_base_max,
    );

    // Zero-padding pills without a leading visual add no rounding slack.
    let flush = PillStyle::new().pad_x(0.0).margin_x(0.0);
    let md_flush = Markdown::new("").link_pill(move |_| Some((flush, None)));
    let r_flush = test_renderer(&md_flush, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
    let flush_pills = r_flush.resolve_link_pills(&resolved);
    let (_, flush_max) =
        r_flush.link_pill_content_widths(&resolved, &spans, &flush_pills, font, (base_min, base_max));
    assert!(
        (flush_max - base_max.max(label_w)).abs() < 1e-4,
        "zero-padding pill must not add rounding headroom: {flush_max} vs {}",
        base_max.max(label_w),
    );
}

#[test]
fn link_pill_table_cell_keeps_half_pixel_padded_pills_on_one_line() {
    const CHIP: Color = Color { r: 0.2, g: 0.5, b: 0.9, a: 0.22 };
    const BORDER: Color = Color { r: 0.3, g: 0.6, b: 1.0, a: 0.85 };
    const TABLE_SRC: &str = "| A | B |\n| --- | --- |\n| [One](plugin:a) [Two](plugin:b) | ok |";

    // At 1.0x, 3.5 pt rounds to 4 px (+0.5 pt/side). At 1.25x, 2.0 pt = 2.5 px rounds to 3 px (+0.4 pt/side).
    for (scale, pad_x) in [(1.0, 3.5), (1.25, 2.0)] {
        let mut rt = Runtime::new(
            pad_x,
            |&pad: &f32, _: &mut Cx<f32>| {
                col().w(600.0).child(
                    Markdown::new(TABLE_SRC)
                        .link_pill(move |_| {
                            Some((PillStyle::new().bg(CHIP).ring(BORDER, 1.0).pad_x(pad).margin_x(0.0), None))
                        })
                        .render(&MarkdownStyle::neutral(true)),
                )
            },
            (640.0, 200.0),
            Env::new(true, scale),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);

        let want_border = BORDER.premul(1.0);
        let chips: Vec<_> = rt
            .instances
            .iter()
            .filter(|q| {
                q.params[1] == rune::render::KIND_RECT
                    && q.params[0] > 0.5
                    && (0..4).all(|k| (q.border[k] - want_border[k]).abs() < 0.02)
            })
            .copied()
            .collect();
        assert_eq!(chips.len(), 2, "expected two pill chips at scale {scale}: {chips:?}");
        assert!(
            (chips[0].rect[1] - chips[1].rect[1]).abs() < 0.5,
            "pills wrapped onto separate lines at scale {scale} (pad_x={pad_x}): {:?} vs {:?}",
            chips[0].rect,
            chips[1].rect,
        );
    }
}
