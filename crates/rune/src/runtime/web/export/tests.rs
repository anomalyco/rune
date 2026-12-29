use super::*;
use super::super::test_fixtures::{inline_bad, inline_good, link_rows};

fn site(_: &(), cx: &mut Cx<()>) -> El {
    let wide = cx.layout_size("root").is_some_and(|s| s[0] >= 700.0);
    let cards = if wide { crate::row() } else { crate::col() };
    crate::col().key("root").w_full().role("main").fill(crate::color::hex("#0b0d12").unwrap()).padding(24.0).gap(16.0)
        .child(crate::text("Rune").key("title").role("heading").level(1).font(crate::tok::type_::TITLE).color(crate::Color::WHITE))
        .child(crate::rich("Read the <docs> & more.", vec![]).font(crate::tok::type_::BODY)
            .link(crate::Link::new(9..15, "https://example.com/docs?a=1&b=2")))
        .child(cards.key("views").role("region").label("Views").gap(12.0)
            .child(crate::col().key("a").grow(1.0).radius(12.0).border(1.0, crate::color::hex("#2a2f3a").unwrap()).child(crate::text("Plain Rust")))
            .child(crate::col().key("b").grow(1.0).child(crate::text("Tested")))
            .children(wide.then(|| crate::col().key("c").grow(1.0).child(crate::text("Wide only")))))
        .child(crate::row().key("gh").href("https://github.com/example/rune").child(crate::text("GitHub")))
        .child(crate::col().key("idle").opacity(0.0).child(crate::text("Hidden")))
}

fn taken(rt: &mut Runtime<()>, w: f32) -> Vec<ExportNode> {
    rt.set_viewport((w, 600.0), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    rt.export_nodes()
}

#[test]
fn exports_landmarks_headings_links_and_text_with_their_css() {
    let mut rt = Runtime::new((), site, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let tags: Vec<&str> = nodes.iter().map(|n| n.tag).collect();
    assert_eq!(tags[..2], ["main", "h1"]);
    assert!(nodes.iter().any(|n| n.tag == "section" && n.attrs.contains("id=\"views\"")), "{tags:?}");
    let link = nodes.iter().find(|n| n.tag == "a").expect("href element");
    assert!(link.attrs.contains("href=\"https://github.com/example/rune\"") && link.attrs.contains("id=\"gh\""));
    let lede = nodes.iter().find(|n| n.inner.contains("docs")).expect("rich text");
    assert_eq!(lede.inner, "Read the <a href=\"https://example.com/docs?a=1&amp;b=2\">&lt;docs&gt;</a> &amp; more.");
    assert!(!nodes.iter().any(|n| n.inner.contains("Hidden")), "an invisible subtree is left out");
    let root = &nodes[0].decls;
    assert!(root.contains(&("flex-direction", "column".into())) && root.contains(&("width", "100%".into())));
    assert!(root.contains(&("padding", "24px".into())) && root.contains(&("row-gap", "16px".into())));
    let card = nodes.iter().find(|n| n.path.ends_with("a") && n.decls.iter().any(|d| d.0 == "border-radius")).expect("card");
    assert!(card.decls.contains(&("border-radius", "12px".into())));
    assert!(card.decls.iter().any(|d| d.0 == "box-shadow" && d.1.starts_with("inset 0 0 0 1px")), "a paint-only border is an inset shadow");
    let title = &nodes[1];
    assert!(title.decls.contains(&("color", "#ffffff".into())) && title.decls.iter().any(|d| d.0 == "font-size"));
    assert!(!nodes.iter().any(|n| n.tag != "a" && n.decls.iter().any(|d| d.0 == "user-select")), "page text selects");
    assert!(link.decls.contains(&("user-select", "none".into())), "as the live mirror's, a link's text doesn't");
}

#[test]
fn folds_widths_into_media_rules_and_hides_what_a_width_lacks() {
    let mut rt = Runtime::new((), site, (400.0, 600.0), Env::default());
    rt.page_mode();
    let narrow = taken(&mut rt, 400.0);
    let wide = taken(&mut rt, 900.0);
    let (body, css) = page(&[(400.0, narrow), (900.0, wide.clone())]);
    assert!(body.starts_with("<main data-rune-static"));
    assert!(css.starts_with(page::BASE_CSS));
    let (base, media) = css.split_once("@media (min-width:900px){").expect("a wide block");
    assert!(media.contains("flex-direction:row"), "{media}");
    assert!(body.contains("Wide only"), "wide-only element must be included in merged body: {body}");
    assert!(base.contains("display:none"), "wide-only element must be hidden at base width: {base}");
    assert!(media.contains("display:flex") && media.contains("display:block"), "wide-only branch must be shown at 900px: {media}");
    assert!(wide.iter().any(|n| n.inner == "Wide only"));
    assert!(css.contains(".t *{display:inline;position:static}"), "a text element's inline runs and nested spans stay inline: {css}");
    assert!(body.contains("<p class=\"t"), "{body}");
    let opened = body.matches('<').count() - body.matches("</").count();
    assert_eq!(opened, body.matches("</").count(), "every element closes: {body}");
}

#[test]
fn a_node_missing_at_a_wider_width_is_hidden_there() {
    let narrow = vec![ExportNode { path: "0".into(), depth: 0, tag: "div", attrs: "".into(), inner: String::new(), decls: vec![], width: 100.0, text: false },
        ExportNode { path: "0.1".into(), depth: 1, tag: "p", attrs: "".into(), inner: "x".into(), decls: vec![("color", "#fff".into())], width: 100.0, text: true }];
    let wide = vec![narrow[0].clone()];
    let (body, css) = page(&[(360.0, narrow), (800.0, wide)]);
    assert_eq!(body, "<div data-rune-static><p class=\"t a0 b0\">x</p></div>");
    assert!(css.ends_with(".a0{color:#fff;display:flex}@media (min-width:800px){.b0{display:none}}"), "{css}");
}

#[test]
fn radial_gradients_scale_with_the_box_and_soft_clips_become_masks() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let black = crate::Color::BLACK;
        crate::col().key("root").w_full().role("main")
            .child(crate::col().key("vignette").w(200.0).h(100.0).fill(black)
                .radial_gradient([0.5, 0.5], [100.0, 50.0], [(0.58, crate::Color::TRANSPARENT), (1.0, black)]))
            .child(crate::row().key("trace").w(200.0).h(20.0).clip_fade_linear(40.0, 0.0, 0.0, 0.0)
                .child(crate::text("x")))
    }
    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decl = |prop: &str| nodes.iter().flat_map(|n| &n.decls).find(|d| d.0 == prop).map(|d| d.1.clone()).unwrap_or_default();
    assert_eq!(decl("background"), "radial-gradient(50% 50% at 50% 50%,#00000000 58%,#000000 100%),#000000");
    assert_eq!(decl("mask-image"), "linear-gradient(to right,transparent 0,#000 40px,#000 100%)");
}

#[test]
fn conic_gradient_css_export() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let red = crate::Color { r: 1.0, g: 0.0, b: 0.0, a: 1.0 };
        let blue = crate::Color { r: 0.0, g: 0.0, b: 1.0, a: 1.0 };
        crate::col().key("root").w_full().role("main")
            .child(crate::col().key("zero").w(100.0).h(100.0)
                .conic_gradient([0.5, 0.5], 0.0, [(0.0, red), (1.0, blue)]))
            .child(crate::col().key("rot").w(100.0).h(100.0)
                .conic_gradient([0.25, 0.75], std::f32::consts::FRAC_PI_2, [(0.0, red), (0.5, blue), (1.0, red)]))
    }
    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let bgs: Vec<&str> = nodes
        .iter()
        .flat_map(|n| n.decls.iter())
        .filter(|(k, _)| *k == "background")
        .map(|(_, v)| v.as_ref())
        .collect();
    assert_eq!(bgs, vec![
        "conic-gradient(from 0rad at 50% 50%,#ff0000 0%,#0000ff 100%)",
        "conic-gradient(from 1.57rad at 25% 75%,#ff0000 0%,#0000ff 50%,#ff0000 100%)",
    ]);
}

#[test]
fn text_that_wraps_anywhere_breaks_inside_a_long_word() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::row().key("root").w_full().role("main")
            .child(crate::text("crates/rune-motion/tests/spring.rs:124").key("path").wrap_anywhere().shrink())
            .child(crate::text("words that wrap at spaces").key("prose").wrap())
    }
    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 120.0);
    let decls = |text: &str| nodes.iter().find(|n| n.inner.starts_with(text)).map(|n| n.decls.clone()).unwrap_or_default();
    assert!(decls("crates/").contains(&("overflow-wrap", "anywhere".into())), "{:?}", decls("crates/"));
    assert!(!decls("words").iter().any(|d| d.0 == "overflow-wrap"));
}

#[test]
fn mono_tab_columns_exports_css_tab_size_only_for_non_default_mono() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mono = crate::TextStyle::new(13.0, 400.0).family(crate::Family::Mono);
        let two = std::num::NonZeroU8::new(2).unwrap();
        crate::col().key("root").w_full().role("main")
            .child(crate::text("\tcustom").key("c").font(mono).mono_tab_columns(two))
            .child(crate::text("\tdefault").key("d").font(mono))
            .child(crate::text("\tprose").key("p").mono_tab_columns(two))
    }
    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decls = |needle: &str| nodes.iter().find(|n| n.inner.contains(needle)).map(|n| n.decls.clone()).unwrap_or_default();
    assert!(decls("custom").contains(&("tab-size", "2".into())), "{:?}", decls("custom"));
    assert!(!decls("default").iter().any(|d| d.0 == "tab-size"), "{:?}", decls("default"));
    assert!(!decls("prose").iter().any(|d| d.0 == "tab-size"), "{:?}", decls("prose"));
}

#[test]
fn an_image_source_set_gets_sizes_from_every_width() {
    let img = |w: f32| ExportNode { path: "0.0".into(), depth: 1, tag: "img", attrs: " src=\"a-640.avif\" srcset=\"a-640.avif 640w, a-1280.avif 1280w\"".into(), inner: String::new(), decls: vec![], width: w, text: false };
    let root = ExportNode { path: "0".into(), depth: 0, tag: "div", attrs: "".into(), inner: String::new(), decls: vec![], width: 0.0, text: false };
    let (body, css) = page(&[(360.0, vec![root.clone(), img(328.0)]), (1000.0, vec![root, img(500.0)])]);
    assert!(body.contains(" sizes=\"(min-width:1000px) 50vw,92vw\">"), "{body}");
    // The `height` attribute is the size it was laid out at; at any other width its class's
    // `aspect-ratio` or height decides, so the reset sits under every class (`:where`).
    assert!(css.contains(":where([data-rune-static]) img{height:auto}"), "{css}");
}

#[test]
fn html_export_blocks_unsafe_hrefs_and_sanitizes_named_fonts() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut bad_font = crate::tok::type_::BODY;
        bad_font.family = crate::tok::Family::Named("Bad\";\\}\nbody{color:red}</style>");
        let mut good_font = crate::tok::type_::BODY;
        good_font.family = crate::tok::Family::Named("Inter");
        link_rows(crate::col().key("root").w_full().role("main"))
            .child(inline_bad())
            .child(inline_good())
            .child(crate::text("bad font").key("bad-font").font(bad_font))
            .child(crate::text("good font").key("good-font").font(good_font))
    }

    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let (body, css) = page(&[(400.0, nodes.clone())]);

    let lower_body = body.to_ascii_lowercase();
    for forbidden in ["javascript:", "data:", "vbscript:", "//evil.example"] {
        assert!(!lower_body.contains(forbidden), "exported HTML leaked {forbidden}: {body}");
    }
    for bad in ["bad-js", "bad-data", "bad-vbs", "bad-proto"] {
        let node = nodes.iter().find(|n| n.path.ends_with(bad)).expect(bad);
        assert_ne!(node.tag, "a", "refused href must not export as <a>: {node:?}");
        assert!(!node.attrs.contains("href="), "refused href must not write href attr: {node:?}");
    }
    let ibad = nodes.iter().find(|n| n.path.ends_with("inline-bad")).expect("inline-bad");
    assert_eq!(ibad.inner, "a b c d e f", "refused inline links export as plain text");

    for expected in [
        "href=\"http://example.com/a\"",
        "href=\"https://example.com/b\"",
        "href=\"mailto:a@example.com\"",
        "href=\"/docs\"",
        "href=\"#install\"",
        "href=\"notes/42\"",
        "<a href=\"http://example.com/1\">one</a>",
        "<a href=\"https://example.com/2\">two</a>",
        "<a href=\"mailto:a@example.com\">three</a>",
        "<a href=\"/guide\">four</a>",
        "<a href=\"#top\">five</a>",
    ] {
        assert!(body.contains(expected), "missing safe link {expected} in {body}");
    }

    assert!(css.contains("font-family:\"Inter\""), "normal named font preserved: {css}");
    assert!(!css.contains("</style>"), "CSS must not contain closing style tag: {css}");
    assert!(!css.contains('\n'), "CSS must not contain raw newlines: {css}");
    assert!(!css.contains("body{color:red}"), "CSS must not allow rule breakout: {css}");
}

#[test]
fn html_export_splits_and_quotes_named_font_family_lists() {
    fn styled(key: &'static str, name: &'static str) -> El {
        let mut font = crate::tok::type_::BODY;
        font.family = crate::tok::Family::Named(name);
        crate::text(key).key(key).font(font)
    }
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().role("main")
            .child(styled("f-list", "Georgia, Gelasio, serif"))
            .child(styled("f-quoted", "\"Iosevka\", 'JetBrains Mono'"))
            .child(styled(
                "f-generics",
                "\"Font, With Comma\", \"ui-monospace\", ui-monospace, system-ui, ui-sans-serif, monospace, SANS-SERIF",
            ))
            .child(styled("f-empty", " , \"\" , '   ' , "))
            .child(styled("f-inject", "Bad\\, \"Evil\\\";}\nbody{color:red}</style>, serif"))
            .child(styled("f-unicode", "Noto Sans 日本語, sans-serif"))
            .child(styled("f-single", "Inter"))
            .child(styled("f-single-generic", "serif"))
    }

    let mut rt = Runtime::new((), view, (400.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let (_, css) = page(&[(400.0, nodes.clone())]);

    let family_of = |key: &str| -> String {
        let node = nodes.iter().find(|n| n.path.ends_with(key)).expect(key);
        node.decls
            .iter()
            .find(|(k, _)| *k == "font-family")
            .map(|(_, v)| v.to_string())
            .expect("font-family decl")
    };

    assert_eq!(family_of("f-list"), "\"Georgia\",\"Gelasio\",serif,var(--rune-sans)");
    assert_eq!(family_of("f-quoted"), "\"Iosevka\",\"JetBrains Mono\",var(--rune-sans)");
    assert_eq!(
        family_of("f-generics"),
        "\"Font, With Comma\",\"ui-monospace\",ui-monospace,system-ui,ui-sans-serif,monospace,sans-serif,var(--rune-sans)",
    );
    assert_eq!(family_of("f-empty"), "var(--rune-sans)");
    assert_eq!(family_of("f-inject"), "\"Bad\",\"Evilbodycolor:red/style\",serif,var(--rune-sans)");
    assert_eq!(family_of("f-unicode"), "\"Noto Sans 日本語\",sans-serif,var(--rune-sans)");
    assert_eq!(family_of("f-single"), "\"Inter\"");
    assert_eq!(family_of("f-single-generic"), "\"serif\"");

    assert!(css.contains("font-family:\"Georgia\",\"Gelasio\",serif,var(--rune-sans)"), "{css}");
    assert!(!css.contains("</style>"), "CSS must not contain closing style tag: {css}");
    assert!(!css.contains('\n'), "CSS must not contain raw newlines: {css}");
    assert!(!css.contains("body{color:red}"), "CSS must not allow rule breakout: {css}");
}

#[test]
fn html_export_omits_secure_fields_labels_and_containers() {
    struct S {
        pw: crate::TextEdit,
        revealed: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        crate::col().key("root").w_full().role("main")
            .child(crate::text("Visible heading").key("hdr"))
            .child(crate::text_input(&s.pw, crate::tok::type_::BODY).key("pw").single_line().label("Password").w(200.0))
            .child(crate::text("export-label-secret").key("lbl").secure().revealed(s.revealed))
            .child(crate::col().key("box").secure().child(crate::text("export-boxed-secret")))
    }
    let pw = crate::TextEdit::new("export-field-secret").secure();
    let mut rt = Runtime::new(S { pw, revealed: false }, view, (400.0, 300.0), Env::default());
    rt.page_mode();
    for revealed in [false, true] {
        rt.update(|s, _| {
            s.revealed = revealed;
            s.pw.set_revealed(revealed);
        });
        rt.frame(0.0);
        let nodes = rt.export_nodes();
        let (body, css) = page(&[(400.0, nodes)]);
        assert!(body.contains("Visible heading"), "{body}");
        assert!(!body.contains('•'), "html export leaked mask: {body}");
        for secret in ["export-field-secret", "export-label-secret", "export-boxed-secret"] {
            assert!(!body.contains(secret) && !css.contains(secret), "html export leaked {secret}: {body}");
        }
    }
}

#[test]
fn html_export_emits_fit_content_height_fraction_and_self_auto() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().h(200.0).role("main")
            .child(crate::row().key("pill").w_fit().child(crate::text("Badge")))
            .child(crate::col().key("chip").h_fit().child(crate::text("Chip")))
            .child(crate::el().key("frac").h_frac(0.4))
            .child(crate::el().key("fixed").size(20.0, 20.0).self_start())
            .child(crate::el().key("reset").size(20.0, 20.0).self_start().self_auto())
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decls = |key: &str| nodes.iter().find(|n| n.path.ends_with(key)).expect(key).decls.clone();
    assert!(decls("pill").contains(&("width", "fit-content".into())), "{:?}", decls("pill"));
    assert!(!decls("pill").iter().any(|d| d.0 == "align-self"), "{:?}", decls("pill"));
    assert!(decls("chip").contains(&("height", "fit-content".into())), "{:?}", decls("chip"));
    assert!(decls("frac").contains(&("height", "40%".into())), "{:?}", decls("frac"));
    assert!(decls("fixed").contains(&("align-self", "flex-start".into())), "{:?}", decls("fixed"));
    assert!(!decls("reset").iter().any(|d| d.0 == "align-self"), "{:?}", decls("reset"));
}

#[test]
fn exports_compound_shape_fill_rules_to_svg() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let ring = crate::Path::new()
            .move_to([0.0, 0.0]).line_to([40.0, 0.0]).line_to([40.0, 40.0]).line_to([0.0, 40.0]).close()
            .move_to([10.0, 10.0]).line_to([30.0, 10.0]).line_to([30.0, 30.0]).line_to([10.0, 30.0]).close();
        let a = crate::Path::new()
            .move_to([0.0, 0.0]).line_to([20.0, 0.0]).line_to([20.0, 20.0]).line_to([0.0, 20.0]).close();
        let b = crate::Path::new()
            .move_to([10.0, 10.0]).line_to([30.0, 10.0]).line_to([30.0, 30.0]).line_to([10.0, 30.0]).close();
        let c = crate::Color::WHITE;
        crate::col().key("root").w_full().role("main")
            .child(crate::canvas(crate::Shape::new().fill_path(&ring, c)).key("nz").size(40.0, 40.0))
            .child(crate::canvas(crate::Shape::new().fill_path_with(&ring, crate::FillRule::EvenOdd, c)).key("eo").size(40.0, 40.0))
            .child(crate::canvas(crate::Shape::new().fill_path_with(&a, crate::FillRule::EvenOdd, c).fill_path_with(&b, crate::FillRule::EvenOdd, c)).key("two").size(40.0, 40.0))
            .child(crate::canvas(crate::Shape::new().fill_area(&crate::Area::new(&ring, crate::FillRule::EvenOdd), c)).key("area").size(40.0, 40.0))
    }
    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let nz = nodes.iter().find(|n| n.path.ends_with("nz")).expect("nz");
    assert!(nz.inner.contains("<path fill=\"#ffffff\" d=\"M0,0L40,0L40,40L0,40ZM10,10L30,10L30,30L10,30Z\"/>"), "{}", nz.inner);
    assert!(!nz.inner.contains("fill-rule"), "default nonzero omits fill-rule: {}", nz.inner);
    let eo = nodes.iter().find(|n| n.path.ends_with("eo")).expect("eo");
    assert!(eo.inner.contains("<path fill=\"#ffffff\" fill-rule=\"evenodd\" d=\"M0,0L40,0L40,40L0,40ZM10,10L30,10L30,30L10,30Z\"/>"), "{}", eo.inner);
    let two = nodes.iter().find(|n| n.path.ends_with("two")).expect("two");
    assert_eq!(two.inner.matches("<path ").count(), 2, "separate compound fills must not merge into one path: {}", two.inner);
    let area = nodes.iter().find(|n| n.path.ends_with("area")).expect("area");
    assert!(area.inner.contains("<path fill=\"#ffffff\" fill-rule=\"evenodd\" d=\"M0,0L40,0L40,40L0,40ZM10,10L30,10L30,30L10,30Z\"/>"), "{}", area.inner);
}

#[test]
fn html_export_emits_pixelated_image_rendering_for_nearest_filter() {
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let linear_img = cache.url("a.png", 32.0, 1.0);
    let nearest_img = cache.url("b.png", 32.0, 1.0);

    let mut rt = Runtime::new(
        (linear_img, nearest_img),
        |(a, b), _| {
            crate::col().key("root").w_full().role("main")
                .child(crate::el().key("lin").size(32.0, 32.0).pixels(a.pixels()))
                .child(crate::el().key("near").size(32.0, 32.0).pixels(b.pixels()).image_filter(crate::ImageFilter::Nearest))
        },
        (400.0, 200.0),
        Env::default(),
    );
    rt.page_mode();
    rt.set_viewport((400.0, 200.0), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    let nodes = rt.export_nodes();
    let lin = nodes.iter().find(|n| n.path.ends_with("lin")).expect("lin");
    let near = nodes.iter().find(|n| n.path.ends_with("near")).expect("near");
    assert!(!lin.decls.iter().any(|d| d.0 == "image-rendering"), "{:?}", lin.decls);
    assert!(near.decls.contains(&("image-rendering", "pixelated".into())), "{:?}", near.decls);
}

#[test]
fn html_export_emits_background_for_pixels_tile_and_wrap() {
    let cache = crate::ImageCache::new(std::sync::Arc::new(|| {}));
    let tile_img = cache.url("tile.png", 24.0, 1.0);
    let photo_img = cache.url("photo.png", 64.0, 1.0);
    let plain_img = cache.url("plain.png", 32.0, 1.0);

    let mut rt = Runtime::new(
        (tile_img, photo_img, plain_img),
        |(t, p, pl), _| {
            crate::col().key("root").w_full().role("main")
                .child(crate::el().key("tiled").size(120.0, 80.0).pixels_tile(t.pixels(), [24.0, 32.0]).image_filter(crate::ImageFilter::Nearest))
                .child(crate::el().key("mirrored").size(120.0, 80.0).pixels_wrap(p.pixels(), [20.0, 10.0, 64.0, 60.0], crate::PixelsWrap::Mirror))
                .child(crate::el().key("plain").size(32.0, 32.0).pixels(pl.pixels()))
        },
        (400.0, 300.0),
        Env::default(),
    );
    rt.page_mode();
    rt.set_viewport((400.0, 300.0), 2.0);
    rt.frame(0.0);
    rt.frame(0.0);
    let nodes = rt.export_nodes();
    let tiled = nodes.iter().find(|n| n.path.ends_with("tiled")).expect("tiled");
    let mirrored = nodes.iter().find(|n| n.path.ends_with("mirrored")).expect("mirrored");
    let plain = nodes.iter().find(|n| n.path.ends_with("plain")).expect("plain");
    assert_eq!(tiled.tag, "div");
    assert!(tiled.decls.contains(&("background", "url(\"tile.png\") 0 0 / 24px 32px repeat".into())), "{:?}", tiled.decls);
    assert!(tiled.decls.contains(&("image-rendering", "pixelated".into())), "{:?}", tiled.decls);
    assert_eq!(mirrored.tag, "div");
    assert!(mirrored.decls.contains(&("background", "url(\"photo.png\") 20px 10px / 64px 60px no-repeat".into())), "{:?}", mirrored.decls);
    assert!(!mirrored.decls.iter().any(|d| d.0 == "image-rendering"), "{:?}", mirrored.decls);
    assert_eq!(plain.tag, "img");
}

#[test]
fn exports_grid_template_columns_for_auto_fit_auto_fill_and_equal_columns() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            crate::col().key("root").w_full().role("main")
                .child(crate::el().key("fit").w_full().auto_fit_columns(240.0).gap(12.0).child(crate::el().h(40.0)))
                .child(crate::el().key("fill").w_full().auto_fill_columns(180.5).gap(8.0).child(crate::el().h(40.0)))
                .child(crate::el().key("eq").w_full().equal_columns(3).child(crate::el().h(40.0)))
        },
        (800.0, 400.0),
        Env::default(),
    );
    rt.page_mode();
    let nodes = taken(&mut rt, 800.0);
    let fit = nodes.iter().find(|n| n.path.ends_with("fit")).expect("fit");
    let fill = nodes.iter().find(|n| n.path.ends_with("fill")).expect("fill");
    let eq = nodes.iter().find(|n| n.path.ends_with("eq")).expect("eq");
    assert!(fit.decls.contains(&("display", "grid".into())), "{:?}", fit.decls);
    assert!(fit.decls.contains(&("grid-template-columns", "repeat(auto-fit,minmax(240px,1fr))".into())), "{:?}", fit.decls);
    assert!(fill.decls.contains(&("grid-template-columns", "repeat(auto-fill,minmax(180.5px,1fr))".into())), "{:?}", fill.decls);
    assert!(eq.decls.contains(&("grid-template-columns", "1fr 1fr 1fr".into())), "{:?}", eq.decls);
}

#[test]
fn exports_grid_template_rows_for_explicit_equal_auto_fit_and_auto_fill() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            crate::col().key("root").w_full().role("main")
                .child(crate::el().key("fit").w_full().h(300.0).auto_fit_rows(120.0).child(crate::el()))
                .child(crate::el().key("fill").w_full().h(300.0).auto_fill_rows(90.5).child(crate::el()))
                .child(crate::el().key("eq").w_full().h(300.0).equal_rows(3).child(crate::el()))
                .child(
                    crate::el().key("tracks").w_full().h(300.0)
                        .grid_rows(&[crate::GridTrack::fixed(40.0), crate::GridTrack::new(80.0, 1.0), crate::GridTrack::new(0.0, 2.0)])
                        .child(crate::el()),
                )
        },
        (800.0, 400.0),
        Env::default(),
    );
    rt.page_mode();
    let nodes = taken(&mut rt, 800.0);
    let decls = |key: &str| nodes.iter().find(|n| n.path.ends_with(key)).expect(key).decls.clone();
    assert!(decls("fit").contains(&("display", "grid".into())), "{:?}", decls("fit"));
    assert!(decls("fit").contains(&("grid-template-rows", "repeat(auto-fit,minmax(120px,1fr))".into())), "{:?}", decls("fit"));
    assert!(decls("fill").contains(&("grid-template-rows", "repeat(auto-fill,minmax(90.5px,1fr))".into())), "{:?}", decls("fill"));
    assert!(decls("eq").contains(&("grid-template-rows", "1fr 1fr 1fr".into())), "{:?}", decls("eq"));
    assert!(decls("tracks").contains(&("grid-template-rows", "40px minmax(80px,1fr) minmax(0,2fr)".into())), "{:?}", decls("tracks"));
}

#[test]
fn html_export_keeps_numeric_leading_and_punctuation_anchor_ids_and_styles_them_via_classes() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().role("main")
            .child(
                crate::col().key("100-overview").role("region").label("Overview")
                    .child(
                        crate::text("3D Device View")
                            .key("3d-device-view")
                            .role("heading")
                            .level(2)
                            .font(crate::tok::type_::TITLE)
                            .color(crate::Color::WHITE),
                    )
                    .child(
                        crate::row()
                            .key("42-jump")
                            .href("#3d-device-view")
                            .child(crate::text("Jump to 3D")),
                    )
                    .child(crate::text("Zero").key("0").role("heading").level(3))
                    .child(crate::text("Dash").key("--html").role("heading").level(3))
                    .child(crate::text("Under").key("_intro").role("heading").level(3))
                    .child(crate::text("Bad space").key("3d view").role("heading").level(3))
                    .child(crate::text("Bad quote").key("3d\"view").role("heading").level(3))
                    .child(crate::text("Bad dup").key("3d#dup1").role("heading").level(3))
                    .child(crate::text("Empty key").key("").role("heading").level(3)),
            )
    }
    let mut rt = Runtime::new((), view, (480.0, 600.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 480.0);
    let (body, css) = page(&[(480.0, nodes.clone())]);

    for expected in [
        "id=\"100-overview\"",
        "id=\"3d-device-view\"",
        "id=\"42-jump\" href=\"#3d-device-view\"",
        "id=\"0\"",
        "id=\"--html\"",
        "id=\"_intro\"",
    ] {
        assert!(body.contains(expected), "missing {expected} in exported HTML: {body}");
    }
    // The <h2> with numeric-leading id is styled via generated class selector (not unescaped `#3d-device-view`).
    let h2_open = body
        .split("<h2 ")
        .nth(1)
        .and_then(|s| s.split('>').next())
        .expect("exported <h2>");
    assert!(h2_open.contains("id=\"3d-device-view\""), "<h2> attrs: {h2_open}");
    let h2_classes = h2_open
        .split("class=\"")
        .nth(1)
        .and_then(|s| s.split('"').next())
        .expect("<h2> class attribute");
    let style_class = h2_classes
        .split_whitespace()
        .find(|c| *c != "t")
        .expect("generated style class for <h2>");
    assert!(
        css.contains(&format!(".{style_class}{{")),
        "stylesheet must target <h2> via class .{style_class}: {css}",
    );
    assert!(!css.contains("#3d-device-view"), "stylesheet must not emit unescaped numeric #id selectors: {css}");

    // Unsafe, whitespace, duplicate-suffix, and empty keys still emit no `id` attribute.
    for (label, key) in [
        ("Bad space", "3d view"),
        ("Bad quote", "3d\"view"),
        ("Bad dup", "3d#dup1"),
        ("Empty key", ""),
    ] {
        let node = nodes
            .iter()
            .find(|n| n.inner == label)
            .unwrap_or_else(|| panic!("missing exported node for {label} ({key:?})"));
        assert!(!node.attrs.contains(" id="), "invalid key {key:?} must not emit id: {}", node.attrs);
    }
}

#[test]
fn styled_links_inside_paragraphs_and_headings_stay_inline_while_link_containers_keep_flex() {
    let mut rt = Runtime::new(
        (),
        |_, _| {
            let accent = crate::color::hex("#009fff").unwrap();
            crate::col().key("root").w_full().role("main")
                .child(
                    crate::rich(
                        "See the setup guide and rune_export docs for details.",
                        vec![
                            crate::Span::new(8, 19).color(accent).underline(accent),
                            crate::Span::new(24, 35).mono(),
                            crate::Span::new(36, 40).weight(700.0),
                        ],
                    )
                    .key("prose")
                    .font(crate::tok::type_::BODY)
                    .link(crate::Link::new(8..19, "https://example.com/setup"))
                    .link(crate::Link::new(24..40, "https://example.com/export")),
                )
                .child(
                    crate::rich("Read the API", vec![crate::Span::new(9, 12).color(accent)])
                        .key("heading")
                        .role("heading")
                        .level(2)
                        .font(crate::tok::type_::TITLE)
                        .link(crate::Link::new(9..12, "/api")),
                )
                .child(
                    crate::col()
                        .key("card")
                        .href("/guide")
                        .gap(8.0)
                        .child(crate::text("Guide").font(crate::tok::type_::BODY))
                        .child(
                            crate::rich("With bold copy", vec![crate::Span::new(5, 9).weight(700.0)])
                                .font(crate::tok::type_::BODY),
                        ),
                )
        },
        (600.0, 400.0),
        Env::default(),
    );
    rt.page_mode();
    let nodes = taken(&mut rt, 600.0);
    let (body, css) = page(&[(600.0, nodes.clone())]);

    // Paragraph wraps styled spans inside <a>, all under .t.
    let prose = nodes.iter().find(|n| n.path.ends_with("prose")).expect("prose");
    assert!(prose.text, "paragraph exports with class t");
    assert_eq!(
        prose.inner,
        "See the <a href=\"https://example.com/setup\"><span style=\"color:#009fff;text-decoration:underline #009fff\">setup guide</span></a> and <a href=\"https://example.com/export\"><span style=\"font-family:var(--rune-mono)\">rune_export</span> <span style=\"font-weight:700\">docs</span></a> for details.",
    );

    // Heading also exports with class t and nested <a><span>.
    let heading = nodes.iter().find(|n| n.path.ends_with("heading")).expect("heading");
    assert_eq!(heading.tag, "h2");
    assert!(heading.text, "heading exports with class t");
    assert_eq!(heading.inner, "Read the <a href=\"/api\"><span style=\"color:#009fff\">API</span></a>");

    // BASE_CSS uses a descendant selector under .t after the global flex rule so grandchildren
    // like `.t a span` get `display:inline;position:static` instead of `display:flex`.
    let base_flex = css.find("[data-rune-static] *{box-sizing:border-box;display:flex;position:relative").expect("base flex rule");
    let inline_rule = css.find("[data-rune-static] .t *{display:inline;position:static}").expect("descendant inline rule");
    assert!(inline_rule > base_flex, "inline rule must follow base flex rule: {css}");
    assert!(!css.contains(".t>*"), "direct-child selector would leave `.t a span` as display:flex: {css}");

    // Standalone link container stays outside `.t` and keeps its flex column layout; its inner
    // text children remain `.t` elements so their own styled spans stay inline.
    let card = nodes.iter().find(|n| n.path.ends_with("card")).expect("card link container");
    assert_eq!(card.tag, "a");
    assert!(!card.text, "standalone link container must not carry class t");
    assert!(card.decls.contains(&("flex-direction", "column".into())), "{:?}", card.decls);
    assert!(card.decls.contains(&("row-gap", "8px".into())), "{:?}", card.decls);
    let card_open = body.split("<a ").find(|s| s.contains("id=\"card\"")).expect("card tag");
    let card_tag = card_open.split('>').next().unwrap();
    assert!(!card_tag.contains("class=\"t ") && !card_tag.contains("class=\"t\""), "card <a> must not have class t: <a {card_tag}>");
    assert!(
        body.contains("<span class=\"t ") && body.contains("With <span style=\"font-weight:700\">bold</span> copy"),
        "rich text inside standalone link container keeps its own .t scope: {body}",
    );
}

#[test]
fn exported_text_skips_uncopied_bytes_and_says_image_labels_once() {
    let s = "run \u{202f}\u{2066}ls\u{2069}\u{202f} now";
    let (open, close, pad) = ("run ".len(), s.len() - " now".len(), "\u{202f}\u{2066}".len());
    let code = crate::text(s).uncopied(open..open + pad).uncopied(close - pad..close)
        .spans(vec![crate::Span::new(open + pad, close - pad).mono()]);
    let html = super::css::text_html(code.text.as_deref().unwrap(), None);
    assert!(!html.contains('\u{2066}') && !html.contains('\u{202f}'), "{html}");
    assert!(html.starts_with("run ") && html.ends_with(" now") && html.contains(">ls</span>"), "{html}");
    let image = crate::InlineImage::new(crate::Pixels::new(), 14.0, 9.0, 0.5).label("e to the x");
    // A bold span starting inside the image doesn't say its label twice.
    let formula = crate::text("so $e^x$ grows").inline_image(3..8, image).spans(vec![crate::Span::new(5, 14).bold()]);
    let html = super::css::text_html(formula.text.as_deref().unwrap(), None);
    assert_eq!(html.matches("e to the x").count(), 1, "{html}");
    assert!(!html.contains("$e^x$"), "{html}");
    // Plain text with a link exports as it did.
    let plain = crate::rich("Read the docs.", vec![]).link(crate::Link::new(9..13, "https://example.com/docs"));
    assert_eq!(super::css::text_html(plain.text.as_deref().unwrap(), None), "Read the <a href=\"https://example.com/docs\">docs</a>.");
}

#[test]
fn exported_cased_text_keeps_authored_html_and_emits_css_text_transform() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let code = "see \u{202f}straße\u{202f} docs";
        let open = "see ".len();
        let pad = "\u{202f}".len();
        let word_end = open + pad + "straße".len();
        crate::col().key("root").w_full().role("main")
            .child(
                crate::rich(code, vec![crate::Span::new(open + pad, word_end).bold()])
                    .key("upper")
                    .font(crate::tok::type_::BODY)
                    .text_case(crate::TextCase::Uppercase)
                    .uncopied(open..open + pad)
                    .uncopied(word_end..word_end + pad)
                    .link(crate::Link::new(word_end + pad + 1..code.len(), "https://example.com/docs")),
            )
            .child(
                crate::text("ΟΔΟΣ Ω")
                    .key("lower")
                    .font(crate::tok::type_::BODY)
                    .text_case(crate::TextCase::Lowercase),
            )
            .child(crate::text("Plain").key("plain").font(crate::tok::type_::BODY))
    }

    let mut rt = Runtime::new((), view, (420.0, 240.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 420.0);

    let upper = nodes.iter().find(|n| n.path.ends_with("upper")).expect("upper node");
    assert_eq!(
        upper.inner,
        "see <span style=\"font-weight:600\">straße</span> <a href=\"https://example.com/docs\">docs</a>"
    );
    assert!(upper.decls.contains(&("text-transform", "uppercase".into())), "{:?}", upper.decls);

    let lower = nodes.iter().find(|n| n.path.ends_with("lower")).expect("lower node");
    assert_eq!(lower.inner, "ΟΔΟΣ Ω");
    assert!(lower.decls.contains(&("text-transform", "lowercase".into())), "{:?}", lower.decls);

    let plain = nodes.iter().find(|n| n.path.ends_with("plain")).expect("plain node");
    assert_eq!(plain.inner, "Plain");
    assert!(!plain.decls.iter().any(|d| d.0 == "text-transform"), "{:?}", plain.decls);
}

#[test]
fn html_export_writes_grid_columns_and_places() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().role("main").child(
            crate::el().key("grid").w(300.0).grid_columns(&[crate::GridTrack::new(80.0, 1.0), crate::GridTrack::fixed(50.0), crate::GridTrack::new(0.0, 2.0)])
                .child(crate::el().key("wide").h(10.0).grid_place(0, 2, 1, 3))
                .child(crate::el().key("cols").equal_columns(3)),
        )
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decls = |key: &str| nodes.iter().find(|n| n.path.ends_with(key)).expect(key).decls.clone();
    assert!(decls("grid").contains(&("grid-template-columns", "minmax(80px,1fr) 50px minmax(0,2fr)".into())), "{:?}", decls("grid"));
    assert!(decls("wide").contains(&("grid-column", "1 / span 2".into())), "{:?}", decls("wide"));
    assert!(decls("wide").contains(&("grid-row", "2 / span 3".into())), "{:?}", decls("wide"));
    assert!(decls("cols").contains(&("grid-template-columns", "1fr 1fr 1fr".into())), "{:?}", decls("cols"));
}

#[test]
fn html_export_writes_shrink_by_factors_including_small_positive_weights() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::row().key("root").w(300.0).role("main")
            .child(crate::el().key("default_one").w(100.0).h(10.0).shrink())
            .child(crate::el().key("slow").w(100.0).h(10.0).shrink_by(0.05))
            .child(crate::el().key("tiny").w(100.0).h(10.0).shrink_by(0.001))
            .child(crate::el().key("fast").w(100.0).h(10.0).shrink_by(3.0))
            .child(crate::el().key("none").w(100.0).h(10.0).shrink_by(0.0))
    }
    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decls = |key: &str| nodes.iter().find(|n| n.path.ends_with(key)).expect(key).decls.clone();
    assert!(!decls("default_one").iter().any(|(k, _)| *k == "flex-shrink"), "{:?}", decls("default_one"));
    assert!(decls("slow").contains(&("flex-shrink", "0.05".into())), "{:?}", decls("slow"));
    assert!(decls("tiny").contains(&("flex-shrink", "0.001".into())), "{:?}", decls("tiny"));
    assert!(decls("fast").contains(&("flex-shrink", "3".into())), "{:?}", decls("fast"));
    assert!(decls("none").contains(&("flex-shrink", "0".into())), "{:?}", decls("none"));
}
#[test]
fn text_html_exports_span_letter_spacing_and_omits_uncopied_code_pad() {
    let s = "hi \u{202f}\u{202f}\u{2066}ok\u{2069}\u{202f}\u{202f}!";
    let open = "hi ".len();
    let code = s.find("ok").unwrap();
    let close_end = s.len() - 1;
    let padded = crate::rich(s, vec![crate::Span::new(code, code + 2).mono().bg(crate::Color::BLACK, 6.0)])
        .span_style(crate::SpanStyle::new(open, open + 6).letter_spacing(1.5))
        .uncopied(open..code)
        .uncopied(code + 2..close_end);
    let html = super::css::text_html(padded.text.as_deref().unwrap(), None);
    assert!(!html.contains('\u{202f}'), "uncopied CodePad must be stripped: {html}");
    assert!(html.contains("padding:0 6px"), "code chip padding preserved: {html}");

    let spaced = crate::text("hello").span_style(crate::SpanStyle::new(1, 4).letter_spacing(2.5));
    let html_s = super::css::text_html(spaced.text.as_deref().unwrap(), None);
    assert!(html_s.contains("letter-spacing:2.5px"), "expected letter-spacing CSS: {html_s}");
}

#[test]
fn html_export_preserves_inert_layout_box_for_non_secure_text_fields() {
    struct S {
        field: crate::TextEdit,
        sec: crate::TextEdit,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let style = crate::TextStyle::new(14.0, 400.0).lh(20.0);
        let bg = crate::color::hex("#1a2030").unwrap();
        let border = crate::color::hex("#2a2f3a").unwrap();
        crate::col().key("root").w_full().role("main")
            .child(crate::text("Above").key("above"))
            .child(
                crate::text_input(&s.field, style).key("field").w(200.0).h(40.0).padding(6.0)
                    .radius(8.0).border(1.0, border).fill(bg).label("Note").help("Hint")
                    .placeholder("Enter text", crate::Color::WHITE).test_id("note-in")
                    .href("https://example.com/nope").child(crate::text("child-leak")),
            )
            .child(crate::text("Below").key("below"))
            .child(
                crate::text_input(&s.field, style).key("auto-in").w(160.0).padding(6.0)
                    .border(1.0, border).border_layout()
                    .radial_gradient([0.5, 0.5], [40.0, 17.0], [(0.0, bg), (1.0, border)]),
            )
            .child(crate::text_input(&s.field, style).key("capped-in").single_line().w(160.0).max_h(12.0))
            .child(crate::text_input(&s.field, style).key("zero-min").single_line().w(160.0).min_h(0.0))
            .child(crate::text_input(&s.field, style).key("ratio-in").w(200.0).aspect_ratio(5.0))
            .child(crate::text_input(&s.field, style).key("fit-in").w(160.0).h_fit())
            .child(
                crate::row().key("lnk").href("/go")
                    .child(crate::text_input(&s.field, style).key("inline-in").w(80.0).h(24.0)),
            )
            .child(crate::text_input(&s.sec, style).key("sec-model").w(120.0).h(30.0))
            .child(crate::text_input(&s.field, style).key("sec-el").w(120.0).h(30.0).secure())
            .child(
                crate::col().key("sec-box").secure()
                    .child(crate::text_input(&s.field, style).key("in-sec").w(120.0).h(30.0)),
            )
            .child(crate::text_input(&s.field, style).key("hidden-in").w(120.0).h(30.0).opacity(0.0))
    }

    let empty = crate::TextEdit::new("");
    assert!(empty.is_direct_display());
    let plain = crate::TextEdit::new("draft-secret-alpha\nline two\nline three");
    assert!(plain.is_direct_display());
    let mut preedit = crate::TextEdit::new("ab");
    preedit.set_selection(1, 1);
    preedit.ime(&crate::Ime::Preedit("preedit-secret".into(), Some((0, 14)), Vec::new()));
    assert!(!preedit.is_direct_display());
    let mut concealed = crate::TextEdit::new("concealed-secret-value");
    concealed.set_concealed([0..9]);
    assert!(!concealed.is_direct_display());

    let snapshot = |field: crate::TextEdit| {
        let sec = crate::TextEdit::new("sec-model-secret").secure();
        let mut rt = Runtime::new(S { field, sec }, view, (400.0, 600.0), Env::default());
        rt.page_mode();
        rt.set_viewport((400.0, 600.0), 2.0);
        rt.frame(0.0);
        rt.frame(0.0);
        let counts = rt.core().export_omitted_counts();
        let nodes = rt.export_nodes();
        let (body, css) = page(&[(400.0, nodes.clone())]);
        (counts, nodes, body, css)
    };

    let (counts, base_nodes, base_body, base_css) = snapshot(empty);
    assert_eq!(counts, (7, 3));
    for variant in [plain, preedit, concealed] {
        assert_eq!(snapshot(variant), (counts, base_nodes.clone(), base_body.clone(), base_css.clone()));
    }

    let pos = |k: &str| base_nodes.iter().position(|n| n.path.ends_with(k)).unwrap_or_else(|| panic!("missing {k}"));
    assert_eq!(pos("field"), pos("above") + 1);
    assert_eq!(pos("below"), pos("field") + 1);

    let field = &base_nodes[pos("field")];
    assert_eq!((field.tag, &*field.attrs, field.inner.as_str(), field.text, field.width), ("div", " aria-hidden=\"true\"", "", false, 0.0));
    assert!(field.decls.contains(&("width", "200px".into())), "{:?}", field.decls);
    assert!(field.decls.contains(&("height", "40px".into())), "{:?}", field.decls);
    assert!(field.decls.contains(&("padding", "6px".into())), "{:?}", field.decls);
    assert!(field.decls.contains(&("border-radius", "8px".into())), "{:?}", field.decls);
    assert!(field.decls.contains(&("background", "#1a2030".into())), "{:?}", field.decls);
    assert!(field.decls.contains(&("box-shadow", "inset 0 0 0 1px #2a2f3a".into())), "{:?}", field.decls);
    assert!(!field.decls.iter().any(|(k, _)| *k == "min-height"), "{:?}", field.decls);

    let auto_in = &base_nodes[pos("auto-in")];
    assert!(auto_in.decls.contains(&("min-height", "34px".into())), "{:?}", auto_in.decls);
    assert!(auto_in.decls.contains(&("background", "radial-gradient(25% 50% at 50% 50%,#1a2030 0%,#2a2f3a 100%)".into())), "{:?}", auto_in.decls);
    assert!(base_nodes[pos("capped-in")].decls.contains(&("min-height", "12px".into())));
    let zero_min_h: Vec<&str> = base_nodes[pos("zero-min")].decls.iter().filter(|(k, _)| *k == "min-height").map(|(_, v)| v.as_ref()).collect();
    assert_eq!(zero_min_h, vec!["0"]);
    assert!(!base_nodes[pos("ratio-in")].decls.iter().any(|(k, _)| *k == "min-height"));
    assert!(base_nodes[pos("fit-in")].decls.contains(&("height", "fit-content".into())));
    assert!(base_nodes[pos("fit-in")].decls.contains(&("min-height", "20px".into())));
    assert_eq!((base_nodes[pos("inline-in")].tag, &*base_nodes[pos("inline-in")].attrs), ("span", " aria-hidden=\"true\""));

    for omitted in ["sec-model", "sec-el", "sec-box", "in-sec", "hidden-in"] {
        assert!(!base_nodes.iter().any(|n| n.path.ends_with(omitted)), "{omitted} must stay omitted");
    }
    for leaked in [
        "draft-secret-alpha", "line two", "preedit-secret", "concealed-secret",
        "sec-model-secret", "Enter text", "child-leak", "note-in", "https://example.com/nope",
        "tabindex", "contenteditable", "role=", "aria-label", "<input", "<textarea",
    ] {
        assert!(!base_body.contains(leaked) && !base_css.contains(leaked), "leaked {leaked}: {base_body}");
    }
    let opened = base_body.matches('<').count() - base_body.matches("</").count();
    assert_eq!(opened, base_body.matches("</").count(), "every element closes: {base_body}");
}

#[test]
fn html_export_writes_align_content_justify_items_justify_self_and_grid_auto_flow() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().role("main")
            .child(
                crate::row().key("wrap").size(100.0, 100.0).flex_wrap()
                    .align_content(crate::AlignContent::SpaceBetween)
                    .child(crate::el().size(40.0, 20.0)),
            )
            .child(
                crate::el().key("g_col").w(200.0).equal_columns(2)
                    .justify_items(crate::JustifyItems::Center)
                    .grid_auto_flow(crate::GridAutoFlow::Column)
                    .child(crate::el().key("item_end").size(40.0, 20.0).justify_self(crate::JustifySelf::End)),
            )
            .child(
                crate::el().key("g_row_dense").w(200.0).equal_columns(2)
                    .grid_auto_flow(crate::GridAutoFlow::RowDense)
                    .child(crate::el().h(20.0)),
            )
            .child(
                crate::el().key("g_col_dense").w(200.0).equal_columns(2)
                    .grid_auto_flow(crate::GridAutoFlow::ColumnDense)
                    .child(crate::el().h(20.0)),
            )
    }
    let mut rt = Runtime::new((), view, (400.0, 300.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 400.0);
    let decls = |key: &str| nodes.iter().find(|n| n.path.ends_with(key)).expect(key).decls.clone();
    assert!(decls("wrap").contains(&("align-content", "space-between".into())), "{:?}", decls("wrap"));
    assert!(decls("g_col").contains(&("justify-items", "center".into())), "{:?}", decls("g_col"));
    assert!(decls("g_col").contains(&("grid-auto-flow", "column".into())), "{:?}", decls("g_col"));
    assert!(decls("item_end").contains(&("justify-self", "end".into())), "{:?}", decls("item_end"));
    assert!(decls("g_row_dense").contains(&("grid-auto-flow", "row dense".into())), "{:?}", decls("g_row_dense"));
    assert!(decls("g_col_dense").contains(&("grid-auto-flow", "column dense".into())), "{:?}", decls("g_col_dense"));
    assert!(!decls("root").iter().any(|(k, _)| matches!(*k, "align-content" | "justify-items" | "justify-self" | "grid-auto-flow")));
}

#[test]
fn html_export_writes_intrinsic_and_minmax_grid_tracks() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        crate::col().key("root").w_full().role("main")
            .child(
                crate::el().key("intrinsic").w(400.0).h(200.0)
                    .grid_columns(&[
                        crate::GridTrack::auto(),
                        crate::GridTrack::min_content(),
                        crate::GridTrack::max_content(),
                        crate::GridTrack::fit_content(200.0),
                        crate::GridTrack::fr(1.5),
                    ])
                    .grid_rows(&[
                        crate::GridTrack::minmax(crate::GridTrack::min_content(), crate::GridTrack::fr(1.0)),
                        crate::GridTrack::minmax(crate::GridTrack::fixed(80.0), crate::GridTrack::max_content()),
                        crate::GridTrack::minmax(crate::GridTrack::auto(), crate::GridTrack::fixed(160.0)),
                        crate::GridTrack::fit_content(0.0),
                    ])
                    .child(crate::el().h(10.0)),
            )
    }
    let mut rt = Runtime::new((), view, (500.0, 300.0), Env::default());
    rt.page_mode();
    let nodes = taken(&mut rt, 500.0);
    let decls = nodes.iter().find(|n| n.path.ends_with("intrinsic")).expect("intrinsic").decls.clone();
    assert!(
        decls.contains(&("grid-template-columns", "auto min-content max-content fit-content(200px) 1.5fr".into())),
        "{decls:?}"
    );
    assert!(
        decls.contains(&(
            "grid-template-rows",
            "minmax(min-content,1fr) minmax(80px,max-content) minmax(auto,160px) fit-content(0)".into(),
        )),
        "{decls:?}"
    );
}
