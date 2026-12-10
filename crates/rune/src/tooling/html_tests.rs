use super::*;

#[test]
fn fills_the_markers_or_the_head_and_body() {
    let marked = "<head><!-- rune:css --></head><body><nav></nav><!-- rune:body --></body>";
    assert_eq!(fill(marked, ".a{}", "<main></main>"), "<head><style data-rune-static>.a{}</style></head><body><nav></nav><main></main></body>");
    let plain = "<html><head><title>x</title></head><body class=\"k\"></body></html>";
    assert_eq!(
        fill(plain, ".a{}", "<main></main>"),
        "<html><head><title>x</title><style data-rune-static>.a{}</style></head><body class=\"k\"><main></main></body></html>",
    );
}

#[test]
fn the_default_page_has_both_markers() {
    assert!(DEFAULT_TEMPLATE.contains(CSS_MARK) && DEFAULT_TEMPLATE.contains(BODY_MARK));
}

#[test]
fn multi_window_html_exports_the_selected_window_and_reports_write_errors() {
    fn window_spec(key: &str, label: &'static str) -> crate::WindowSpec<&'static str> {
        let spec = AppSpec::new("win", (240.0, 120.0), || "", |s, _| {
            crate::el().key("root").size(240.0, 120.0).child(crate::text(*s).key("label"))
        });
        crate::WindowSpec::from_app(key, crate::App::new(spec).init(move || label))
    }

    let dir = std::env::temp_dir().join(format!("rune-html-multi-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("second.html");

    crate::try_run_windows_with_args(
        crate::RunOptions::default(),
        ["--html", out.to_str().unwrap(), "--window", "second"].map(String::from),
        |_| [window_spec("first", "alpha window"), window_spec("second", "beta window")],
    ).unwrap();

    let html = std::fs::read_to_string(&out).expect("--html must write the output file");
    assert!(html.contains("beta window"), "selected window content missing: {html}");
    assert!(!html.contains("alpha window"), "unselected window content leaked: {html}");

    let bad = dir.join("missing-dir").join("out.html");
    let err = crate::try_run_windows_with_args(
        crate::RunOptions::default(),
        ["--html", bad.to_str().unwrap(), "--window", "second"].map(String::from),
        |_| [window_spec("first", "alpha window"), window_spec("second", "beta window")],
    ).unwrap_err();
    assert!(err.contains("--html"), "expected write error, got: {err}");

    let app_out = dir.join("secondary.html");
    let main_spec = AppSpec::new("main", (240.0, 120.0), || "main window", |s, _| {
        crate::el().key("root").size(240.0, 120.0).child(crate::text(*s).key("label"))
    });
    let mut app = crate::App::new(main_spec);
    app.window(window_spec("second", "attached secondary"));
    app.args(["--html", app_out.to_str().unwrap(), "--window", "second"].map(String::from))
        .try_run()
        .unwrap();

    let app_html = std::fs::read_to_string(&app_out).expect("--html must write the secondary window");
    assert!(app_html.contains("attached secondary"), "secondary window content missing: {app_html}");
    assert!(!app_html.contains("main window"), "main window content leaked: {app_html}");

    std::fs::remove_dir_all(&dir).unwrap();
}

struct DemoState {
    label: &'static str,
}

#[derive(Default)]
struct BadgeState {
    label: &'static str,
}

#[allow(clippy::type_complexity)]
static DEMO_SCENES: &[(&str, fn(&mut DemoState))] = &[
    ("Scenes/Banner", |s| s.label = "banner base"),
];

fn playground_demo_app() -> crate::App<DemoState> {
    let mut spec = AppSpec::new(
        "demo",
        (240.0, 120.0),
        || DemoState { label: "default main view" },
        |s, cx| {
            let box_w = if cx.window_size().0 >= 640.0 { 200.0 } else { 100.0 };
            crate::el()
                .key("root")
                .w_full()
                .h_full()
                .child(crate::el().key("box").w(box_w).h(20.0))
                .child(crate::text(s.label).key("label"))
        },
    );
    spec.scenes = DEMO_SCENES;

    let badge = crate::Story::new("Cards/Badge", BadgeState::default, |p, _| {
        crate::el().key("badge-root").w_full().h_full().child(crate::text(p.label).key("badge-label"))
    })
    .variant("Solid", |p| p.label = "badge solid")
    .variant("Outline", |p| p.label = "badge outline");

    let triggered = crate::Story::new("Cards/Trigger", || BadgeState { label: "before trigger" }, |p, _| {
        crate::el().key("trig-root").w_full().h_full().child(crate::text(p.label).key("trig-label"))
    })
    .trigger('r', "Ready", |p, _| p.label = "triggered ready");

    let sized = crate::Story::new("Layout/Box", || (), |_, cx| {
        let (w, h) = cx.window_size();
        crate::el()
            .key("size-root")
            .w_full()
            .h_full()
            .child(crate::text(format!("{}x{}", w.round() as i32, h.round() as i32)).key("size-label"))
    })
    .stage(crate::Stage::Fill);

    let playground = crate::Playground::<DemoState>::new()
        .enabled(true)
        .bar(true)
        .variant("Banner", "Compact", |s| s.label = "banner compact")
        .variant("Banner", "Wide", |s| s.label = "banner wide")
        .story(badge)
        .story(triggered)
        .story(sized)
        .page("Pages/Live", |s, _| {
            crate::el()
                .key("page-root")
                .w_full()
                .h_full()
                .child(crate::text(format!("live:{}", s.label)).key("page-label"))
        });

    crate::App::new(spec).playground(playground)
}

#[test]
fn html_exports_selected_playground_story_and_variant_without_chrome() {
    let dir = std::env::temp_dir().join(format!("rune-html-playground-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let export = |name: &str, extra: &[&str]| -> String {
        let out = dir.join(name);
        let mut argv = vec!["--html".to_owned(), out.to_str().unwrap().to_owned()];
        argv.extend(extra.iter().map(|s| (*s).to_owned()));
        playground_demo_app().args(argv).try_run().unwrap();
        std::fs::read_to_string(&out).expect("--html must write output")
    };

    let plain = export("plain.html", &[]);
    assert!(plain.contains("default main view"), "default window missing: {plain}");
    assert!(!plain.contains("banner"), "unexpected scene content: {plain}");
    assert!(!plain.contains("Playground"), "playground bar leaked into plain export: {plain}");

    let scene_default = export("scene-default.html", &["--playground", "Scenes/Banner"]);
    assert!(scene_default.contains("banner compact"), "first variant missing: {scene_default}");
    assert!(!scene_default.contains("default main view"), "default window leaked: {scene_default}");
    assert!(!scene_default.contains("banner wide"), "wrong variant leaked: {scene_default}");
    assert!(!scene_default.contains("Badge"), "playground sidebar leaked: {scene_default}");
    assert!(!scene_default.contains("Wide"), "playground side column leaked: {scene_default}");

    let by_name = export("scene-wide.html", &["--playground", "Scenes/Banner", "--variant", "wide"]);
    assert!(by_name.contains("banner wide"), "named variant missing: {by_name}");
    assert!(!by_name.contains("banner compact"), "first variant leaked: {by_name}");

    let by_index = export("scene-index.html", &["--playground", "banner", "--variant", "2"]);
    assert!(by_index.contains("banner wide"), "indexed variant missing: {by_index}");

    let own_story = export("badge-outline.html", &["--playground", "cards-badge", "--variant", "Outline"]);
    assert!(own_story.contains("badge outline"), "own-state story variant missing: {own_story}");
    assert!(!own_story.contains("badge solid"), "first story variant leaked: {own_story}");
    assert!(!own_story.contains("default main view"), "default window leaked: {own_story}");

    let bare = export("bare.html", &["--playground"]);
    assert!(bare.contains("banner compact"), "bare --playground should open first story: {bare}");
    assert!(!bare.contains("default main view"), "default window leaked: {bare}");

    let triggered = export("trigger.html", &["--playground", "Cards/Trigger"]);
    assert!(triggered.contains("triggered ready"), "immediate 'r' trigger should run before export: {triggered}");

    let live_page = export("live-page.html", &["--scene", "Scenes/Banner", "--playground", "Pages/Live"]);
    assert!(live_page.contains("live:banner base"), "live page should observe --scene state: {live_page}");

    let responsive = export("responsive.html", &["--playground", "Scenes/Banner", "--html-widths", "320,640"]);
    assert!(responsive.contains("width:100px"), "narrow stage width missing: {responsive}");
    assert!(responsive.contains("@media (min-width:640px)"), "responsive media query missing: {responsive}");
    assert!(responsive.contains("width:200px"), "wide stage width missing: {responsive}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn html_playground_uses_stage_dimensions_and_handles_narrow_sizes() {
    let dir = std::env::temp_dir().join(format!("rune-html-playground-stage-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let stage_out = dir.join("stage.html");
    playground_demo_app()
        .args(["--html", stage_out.to_str().unwrap(), "--playground", "Layout/Box", "--stage", "420x310"].map(String::from))
        .try_run()
        .unwrap();
    let stage_html = std::fs::read_to_string(&stage_out).unwrap();
    assert!(stage_html.contains("420x310"), "expected 420x310 stage size: {stage_html}");

    let narrow_out = dir.join("narrow.html");
    playground_demo_app()
        .args(["--html", narrow_out.to_str().unwrap(), "--playground", "Layout/Box", "--size", "120x90"].map(String::from))
        .try_run()
        .unwrap();
    let narrow_html = std::fs::read_to_string(&narrow_out).unwrap();
    assert!(narrow_html.contains("120x90"), "expected narrow 120x90 stage size without sidebar crush: {narrow_html}");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn html_playground_rejects_unknown_targets_and_unavailable_playground() {
    let dir = std::env::temp_dir().join(format!("rune-html-playground-err-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let bad_story = dir.join("bad-story.html");
    let err = playground_demo_app()
        .args(["--html", bad_story.to_str().unwrap(), "--playground", "Missing"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains(r#"no story "Missing""#), "unexpected error: {err}");
    assert!(!bad_story.exists(), "failed export must not create output file");

    let bad_variant = dir.join("bad-variant.html");
    let err = playground_demo_app()
        .args(["--html", bad_variant.to_str().unwrap(), "--playground", "Scenes/Banner", "--variant", "Missing"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains(r#"no variant "Missing""#), "unexpected error: {err}");
    assert!(!bad_variant.exists(), "failed export must not create output file");

    let bare_variant = dir.join("bare-variant.html");
    let err = playground_demo_app()
        .args(["--html", bare_variant.to_str().unwrap(), "--variant", "1"].map(String::from))
        .try_run()
        .unwrap_err();
    assert!(err.contains("--variant needs --playground"), "unexpected error: {err}");
    assert!(!bare_variant.exists(), "failed export must not create output file");

    let plain_spec = || AppSpec::new("plain", (200.0, 100.0), || (), |_, _| crate::el());
    for (name, app) in [
        ("absent.html", crate::App::new(plain_spec())),
        ("disabled.html", crate::App::new(plain_spec()).playground(crate::Playground::new().enabled(false))),
    ] {
        let out = dir.join(name);
        let err = app
            .args(["--html", out.to_str().unwrap(), "--playground", "Scenes/Banner"].map(String::from))
            .try_run()
            .unwrap_err();
        assert!(err.contains("--playground requires an enabled App::playground"), "{name}: unexpected error: {err}");
        assert!(!out.exists(), "{name}: failed export must not create output file");
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn html_exports_more_than_six_widths_sorted_and_deduplicated() {
    let dir = std::env::temp_dir().join(format!("rune-html-many-widths-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("many.html");

    let spec = AppSpec::new("widths", (320.0, 120.0), || (), |_, cx| {
        let w = cx.window_size().0;
        crate::el()
            .key("root")
            .w_full()
            .h_full()
            .child(crate::el().key("box").w(w * 0.5).h(20.0))
    });
    crate::App::new(spec)
        .args(
            [
                "--html",
                out.to_str().unwrap(),
                "--html-widths",
                "1920,600,320,1440,400,1280,480,600,768,960,1600,1280",
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap();

    let html = std::fs::read_to_string(&out).expect("--html must write output");
    assert!(!html.contains("@media (min-width:320px)"), "narrowest width is base, not media: {html}");
    assert!(html.contains("width:160px"), "base width style missing: {html}");

    let expected_media = [
        (400, 200),
        (480, 240),
        (600, 300),
        (768, 384),
        (960, 480),
        (1280, 640),
        (1440, 720),
        (1600, 800),
        (1920, 960),
    ];
    let mut prev = 0usize;
    for (viewport, box_w) in expected_media {
        let query = format!("@media (min-width:{viewport}px){{");
        assert_eq!(html.matches(&query).count(), 1, "expected single {query} in {html}");
        let pos = html.find(&query).expect("media query present");
        assert!(pos > prev, "{query} out of sorted order in {html}");
        prev = pos;
        let rest = &html[pos..];
        let end = rest.find("}}").expect("media block closes");
        let decl = format!("width:{box_w}px");
        assert!(rest[..end].contains(&decl), "missing {decl} inside {query}: {}", &rest[..end]);
    }

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn html_exports_elements_only_present_at_wider_and_narrower_viewports() {
    let dir = std::env::temp_dir().join(format!("rune-html-resp-struct-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let out = dir.join("responsive.html");

    let spec = AppSpec::new("resp", (360.0, 240.0), || (), |_, cx| {
        let wide = cx.window_size().0 >= 700.0;
        crate::row()
            .key("root")
            .role("main")
            .w_full()
            .h_full()
            .children(wide.then(|| {
                crate::col()
                    .key("sidebar")
                    .role("complementary")
                    .label("Sidebar")
                    .w(240.0)
                    .child(crate::text("Wide sidebar").key("sidebar-title"))
                    .child(
                        crate::row()
                            .key("docs-link")
                            .href("https://example.com/docs")
                            .child(crate::text("Docs")),
                    )
            }))
            .children((!wide).then(|| {
                crate::row()
                    .key("mobile-menu")
                    .role("button")
                    .label("Menu")
                    .w(44.0)
                    .child(crate::text("Compact menu"))
            }))
            .child(
                crate::col()
                    .key("content")
                    .role("region")
                    .label("Content")
                    .grow(1.0)
                    .child(crate::text("Shared body")),
            )
    });

    crate::App::new(spec)
        .args(["--html", out.to_str().unwrap(), "--html-widths", "360,1000"].map(String::from))
        .try_run()
        .unwrap();

    let html = std::fs::read_to_string(&out).expect("--html must write output");
    let after_static_style = html
        .split_once("<style data-rune-static>")
        .expect("static style block opens")
        .1;
    let (style_part, body) = after_static_style
        .split_once("</style>")
        .expect("static style block closes");
    let (base_css, wide_css) = style_part
        .split_once("@media (min-width:1000px){")
        .expect("wide media query present");

    assert!(body.contains("Shared body"), "shared element missing: {body}");
    assert!(body.contains("Compact menu"), "narrow-only element missing: {body}");
    assert!(body.contains("Wide sidebar"), "wide-only element missing: {body}");
    assert!(body.contains("id=\"sidebar\""), "sidebar id missing: {body}");
    assert!(body.contains("aria-label=\"Sidebar\""), "sidebar label missing: {body}");
    assert!(body.contains("href=\"https://example.com/docs\""), "sidebar link missing: {body}");

    let sidebar_pos = body.find("<aside ").expect("complementary sidebar tag");
    let content_pos = body.find("id=\"content\"").expect("content landmark");
    assert!(sidebar_pos < content_pos, "sidebar should precede content in DOM order: {body}");

    fn class_of(body: &str, tag_start: usize) -> Vec<&str> {
        let tag_end = tag_start + body[tag_start..].find('>').expect("closing >");
        let tag = &body[tag_start..tag_end];
        let cls_start = tag.find("class=\"").expect("class attr") + 7;
        let cls_end = cls_start + tag[cls_start..].find('"').expect("closing quote");
        tag[cls_start..cls_end].split(' ').collect()
    }

    let sidebar_classes = class_of(body, sidebar_pos);
    let base_sidebar = sidebar_classes.iter().find(|c| c.starts_with('a')).expect("base class");
    let wide_sidebar = sidebar_classes.iter().find(|c| c.starts_with('b')).expect("wide class");
    assert!(
        base_css.contains(&format!(".{base_sidebar}{{display:none}}")),
        "sidebar must be hidden at base width: {base_css}",
    );
    let wide_rule_start = wide_css
        .find(&format!(".{wide_sidebar}{{"))
        .expect("wide sidebar rule");
    let wide_rule_end = wide_rule_start + wide_css[wide_rule_start..].find('}').expect("rule end");
    let wide_rule = &wide_css[wide_rule_start..wide_rule_end];
    assert!(
        wide_rule.contains("display:flex") && wide_rule.contains("width:240px"),
        "sidebar must restore display:flex and width:240px at 1000px: {wide_rule}",
    );

    let menu_pos = body[..body.find("aria-label=\"Menu\"").expect("menu label")]
        .rfind('<')
        .expect("menu open tag");
    let menu_classes = class_of(body, menu_pos);
    let wide_menu = menu_classes.iter().find(|c| c.starts_with('b')).expect("wide menu class");
    assert!(
        wide_css.contains(&format!(".{wide_menu}{{display:none}}")),
        "narrow-only menu must hide at 1000px: {wide_css}",
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn html_window_root_keeps_size_height_and_inert_spacers_while_fit_content_omits_height() {
    let dir = std::env::temp_dir().join(format!("rune-html-window-spacers-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();

    let make_spec = || {
        AppSpec::new("shell", (960.0, 720.0), || (), |_, cx| {
            let sidebar_w = if cx.window_size().0 >= 1200.0 { 260.0 } else { 200.0 };
            crate::row()
                .key("root")
                .w_full()
                .h_full()
                .child(crate::el().key("sidebar-slot").w(sidebar_w).h_full().inert())
                .child(
                    crate::col()
                        .key("panel")
                        .grow(1.0)
                        .h_full()
                        .child(crate::text("Shell panel").key("title")),
                )
        })
    };

    let win_out = dir.join("window.html");
    crate::App::new(make_spec())
        .args(
            [
                "--html",
                win_out.to_str().unwrap(),
                "--size",
                "960x720",
                "--html-widths",
                "960,1280",
            ]
            .map(String::from),
        )
        .try_run()
        .unwrap();
    let win_html = std::fs::read_to_string(&win_out).expect("window html written");
    let (style_part, body) = win_html
        .split_once("<style data-rune-static>")
        .expect("static style opens")
        .1
        .split_once("</style>")
        .expect("static style closes");
    let (base_css, wide_css) = style_part
        .split_once("@media (min-width:1280px){")
        .expect("wide media query");

    assert!(base_css.contains("height:720px"), "window root missing --size height: {base_css}");
    assert!(base_css.contains("width:200px"), "narrow inert spacer missing: {base_css}");
    assert!(wide_css.contains("width:260px"), "wide inert spacer override missing: {wide_css}");
    let spacer_pos = body.find("aria-hidden=\"true\"").expect("inert spacer emitted in body");
    let panel_pos = body.find("Shell panel").expect("panel text in body");
    assert!(spacer_pos < panel_pos, "inert sidebar spacer must precede panel: {body}");

    let fit_out = dir.join("fit.html");
    crate::App::new(make_spec())
        .fit_content_height()
        .args(["--html", fit_out.to_str().unwrap(), "--size", "960x720"].map(String::from))
        .try_run()
        .unwrap();
    let fit_html = std::fs::read_to_string(&fit_out).expect("fit html written");
    assert!(!fit_html.contains("height:720px"), "fit_content_height must omit fixed root height: {fit_html}");

    // Playground Stage::Scroll omits fixed root height, while Stage::Fill preserves stage height.
    let make_pg = || {
        let scroll_story = crate::Story::new("Pages/Scroll", || (), |_, _| {
            crate::col().key("scroll-root").w_full().child(crate::text("Long page").key("scroll-txt"))
        })
        .stage(crate::Stage::Scroll);
        let fill_story = crate::Story::new("Pages/Fill", || (), |_, _| {
            crate::row()
                .key("fill-root")
                .w_full()
                .h_full()
                .child(crate::el().key("slot").w(180.0).h_full().inert())
                .child(crate::col().key("main").grow(1.0).h_full().child(crate::text("Filled stage")))
        })
        .stage(crate::Stage::Fill);
        let pg = crate::Playground::<()>::new()
            .enabled(true)
            .story(scroll_story)
            .story(fill_story);
        crate::App::new(AppSpec::new("pg", (640.0, 480.0), || (), |_, _| crate::el())).playground(pg)
    };

    let fill_out = dir.join("stage-fill.html");
    make_pg()
        .args(
            ["--html", fill_out.to_str().unwrap(), "--playground", "Pages/Fill", "--stage", "640x480"]
                .map(String::from),
        )
        .try_run()
        .unwrap();
    let fill_html = std::fs::read_to_string(&fill_out).unwrap();
    assert!(fill_html.contains("height:480px"), "Stage::Fill must preserve stage height: {fill_html}");
    assert!(fill_html.contains("width:180px"), "Stage::Fill must preserve inert spacer: {fill_html}");

    let scroll_out = dir.join("stage-scroll.html");
    make_pg()
        .args(
            ["--html", scroll_out.to_str().unwrap(), "--playground", "Pages/Scroll", "--stage", "640x480"]
                .map(String::from),
        )
        .try_run()
        .unwrap();
    let scroll_html = std::fs::read_to_string(&scroll_out).unwrap();
    assert!(!scroll_html.contains("height:480px"), "Stage::Scroll must not lock stage height: {scroll_html}");

    std::fs::remove_dir_all(&dir).unwrap();
}
