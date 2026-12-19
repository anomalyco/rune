use super::*;
use super::super::page_with_count;
use crate::{Cx, El, Env, Link, Runtime, SurfaceFit, TextEdit, TextStyle, col, el, rich, row, text, text_input};

fn demo_page(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("root")
        .w_full()
        .role("main")
        .fill(crate::color::hex("#0b0d12").unwrap())
        .padding(20.0)
        .gap(12.0)
        .child(
            text("Dashboard")
                .key("heading")
                .role("heading")
                .level(1)
                .font(crate::tok::type_::TITLE)
                .color(crate::Color::WHITE),
        )
        .child(
            rich("Read the <docs> & 'guide'.", vec![])
                .key("lede")
                .font(crate::tok::type_::BODY)
                .link(Link::new(9..15, "https://example.com/docs?a=1&b=2")),
        )
        .child(
            row()
                .key("nav")
                .role("navigation")
                .label("Primary")
                .gap(8.0)
                .child(row().key("home").href("/home").child(text("Home")))
                .child(row().key("settings").href("/settings").child(text("Settings"))),
        )
        .child(
            el().key("hero")
                .size(120.0, 60.0)
                .label("Hero Banner")
                .web_image_fit("https://cdn.example.com/hero.webp", SurfaceFit::Fill),
        )
        .child(col().key("hidden-pane").opacity(0.0).child(text("Invisible")))
}

#[test]
fn runtime_snapshot_matches_cli_html_export_and_template_handoff() {
    let mut rt = Runtime::new((), demo_page, (400.0, 600.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    rt.frame(0.0);

    let snap = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("runtime snapshot should succeed");
    let (cli_body, cli_css, cli_count) = page_with_count(&[(400.0, rt.export_nodes())]);

    assert_eq!(snap.body, cli_body, "runtime body must match CLI --html byte-for-byte");
    assert_eq!(snap.css, cli_css, "runtime CSS must match CLI --html byte-for-byte");
    assert_eq!(snap.element_count, cli_count);
    assert_eq!(snap.viewport, (400.0, 600.0));
    assert_eq!(snap.scroll_y, 0.0);
    assert!(snap.scroll_x.is_empty());
    assert_eq!(snap.redacted_secure_count, 0);

    assert!(snap.body.starts_with("<main data-rune-static"), "{}", snap.body);
    assert!(snap.css.starts_with(super::super::page::BASE_CSS), "{}", snap.css);
    let style_tag = snap.style_tag();
    assert!(style_tag.starts_with("<style data-rune-static>"));
    assert!(style_tag.ends_with("</style>"));
    let fragment = snap.to_fragment();
    assert_eq!(fragment.len(), snap.byte_len());
    assert!(fragment.starts_with("<style data-rune-static>"));
    assert!(fragment.contains("<main data-rune-static"));
    assert!(!fragment.contains("Invisible"));

    let tpl = "<html><head><!-- rune:css --></head><body><!-- rune:body --></body></html>";
    let filled = snap.into_template(tpl);
    assert_eq!(filled, fill_template(tpl, &cli_css, &cli_body));
    assert!(filled.contains("<style data-rune-static>"));
    assert!(filled.contains("<main data-rune-static"));
}

#[test]
fn runtime_snapshot_redacts_el_secure_unconditionally_in_both_modes() {
    struct State {
        pw: TextEdit,
        plain: TextEdit,
        revealed: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .key("root")
            .w_full()
            .role("main")
            .child(text("Sign in").key("title"))
            .child(
                text_input(&s.pw, crate::tok::type_::BODY)
                    .key("pw-input")
                    .single_line()
                    .label("Password")
                    .w(200.0),
            )
            .child(
                text_input(&s.plain, crate::tok::type_::BODY)
                    .key("sec-el-input")
                    .single_line()
                    .w(200.0)
                    .h(32.0)
                    .secure(),
            )
            .child(text("top-secret-label").key("sec-lbl").secure().revealed(s.revealed))
            .child(
                col()
                    .key("sec-box")
                    .w(160.0)
                    .h(40.0)
                    .secure()
                    .label("Secret Box Label")
                    .child(text("nested-secret-value")),
            )
    }

    let pw = TextEdit::new("super-secret-password").secure();
    let plain = TextEdit::new("secure-wrapped-token");
    let mut rt = Runtime::new(
        State { pw, plain, revealed: false },
        view,
        (400.0, 320.0),
        Env::default(),
    );
    rt.page_mode();

    let secrets = [
        "super-secret-password",
        "secure-wrapped-token",
        "top-secret-label",
        "nested-secret-value",
        "Secret Box Label",
    ];

    for revealed in [false, true] {
        rt.update(|s, _| {
            s.revealed = revealed;
            s.pw.set_revealed(revealed);
        });
        rt.frame(0.0);

        for exclude_secure in [true, false] {
            let snap = rt
                .snapshot_static_html(StaticHtmlOptions::new().exclude_secure(exclude_secure))
                .expect("snapshot with secure fields should succeed");
            let fragment = snap.to_fragment();
            assert!(snap.body.contains("Sign in"), "{}", snap.body);
            assert_eq!(snap.redacted_secure_count, 4, "all 4 visible secure subtrees must be counted");
            assert!(!fragment.contains('•'), "snapshot leaked mask character: {fragment}");
            for secret in secrets {
                assert!(
                    !fragment.contains(secret),
                    "snapshot leaked secure content {secret:?} (revealed={revealed}, exclude_secure={exclude_secure}): {fragment}"
                );
            }
            if exclude_secure {
                assert!(!snap.body.contains("aria-hidden=\"true\""), "{}", snap.body);
            } else {
                assert!(
                    snap.body.contains("aria-hidden=\"true\""),
                    "placeholder mode emits inert aria-hidden box without secrets: {}",
                    snap.body
                );
            }
        }
    }
}

#[test]
fn runtime_snapshot_escapes_html_attrs_css_and_blocks_xss_urls() {
    fn malicious_view(_: &(), _: &mut Cx<()>) -> El {
        let mut bad_font = TextStyle::new(14.0, 400.0);
        bad_font.family = crate::Family::Named("Evil\";}\nbody{color:red}</style><script>alert(1)</script>");
        col()
            .key("root")
            .w_full()
            .role("main")
            .child(
                text("<script>alert('xss')</script> & \"quotes\" 'apos'")
                    .key("xss-text")
                    .font(bad_font),
            )
            .child(
                text("Styled span")
                    .key("xss-span")
                    .font(TextStyle::new(14.0, 400.0))
                    .span_family(0..6, "Inter;background:url(javascript:alert(1))</style>")
                    .span_feature(0..6, *b"'\"<;", 1),
            )
            .child(
                el().key("xss-attrs")
                    .size(40.0, 20.0)
                    .role("button")
                    .label("\"><img src=x onerror=alert(1)>'&<script>")
                    .role_description("card'\"<script>alert(1)</script>")
                    .test_id("id\"'<>onmouseover=alert(1)"),
            )
            .child(row().key("js-link").href("javascript:alert(1)").child(text("Bad JS")))
            .child(row().key("js-upper").href("JAVASCRIPT:alert(1)").child(text("Bad JS Upper")))
            .child(row().key("data-link").href("data:text/html,<script>alert(1)</script>").child(text("Bad Data")))
            .child(row().key("vbs-link").href("vbscript:msgbox(1)").child(text("Bad VBS")))
            .child(
                rich("Click evil link", vec![])
                    .key("inline-js")
                    .link(Link::new(0..15, "javascript:alert('inline')")),
            )
            .child(
                el().key("bad-img")
                    .size(50.0, 50.0)
                    .label("BadImg")
                    .web_image("javascript:alert(1)"),
            )
    }

    let mut rt = Runtime::new((), malicious_view, (420.0, 300.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);

    let snap = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("escaped snapshot should succeed");
    let fragment = snap.to_fragment();
    let lower = fragment.to_ascii_lowercase();

    assert!(!lower.contains("<script"), "raw <script> leaked: {fragment}");
    assert!(!lower.contains("javascript:"), "javascript: URL leaked: {fragment}");
    assert!(!lower.contains("vbscript:"), "vbscript: URL leaked: {fragment}");
    assert!(!lower.contains("data:text/html"), "data: URL leaked: {fragment}");
    assert!(!lower.contains("<img"), "blocked javascript web_image or injected img leaked: {fragment}");
    assert!(!lower.contains("body{color:red}"), "CSS rule breakout leaked: {fragment}");
    assert!(!snap.css.to_ascii_lowercase().contains("</style"), "CSS closed style tag: {}", snap.css);
    assert!(!snap.css.contains('\n'), "CSS contained raw newline: {}", snap.css);
    assert!(
        !snap.body.contains("font-feature-settings:"),
        "malicious span feature tag must be rejected: {}",
        snap.body
    );

    assert!(
        snap.body.contains("&lt;script&gt;alert(&#39;xss&#39;)&lt;/script&gt; &amp; &quot;quotes&quot; &#39;apos&#39;"),
        "expected full HTML entity escaping (&, <, >, \", '): {}",
        snap.body
    );
    assert!(
        snap.body.contains("&quot;&gt;&lt;img src=x onerror=alert(1)&gt;&#39;&amp;&lt;script&gt;"),
        "expected attribute escaping: {}",
        snap.body
    );
    assert!(
        snap.body.contains("data-testid=\"id&quot;&#39;&lt;&gt;onmouseover=alert(1)\""),
        "expected test_id escaping: {}",
        snap.body
    );

    // Defense-in-depth CSS escaping neutralizes even a manually injected </style>.
    let escaped_css = escape_style_text("body{color:red}</STYLE><script>alert(1)</script>\r\n\0");
    assert!(!escaped_css.to_ascii_lowercase().contains("</style"));
    assert!(!escaped_css.contains('<'));
    assert!(!escaped_css.contains('\0'));
    assert!(!escaped_css.contains('\n'));
    assert!(!escaped_css.contains('\r'));
}

#[test]
fn runtime_snapshot_escapes_html_entities_in_span_style_attribute() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("root").w_full().role("main").child(
            text("Entity span")
                .key("entity-span")
                .font(TextStyle::new(14.0, 400.0))
                .span_family(0..6, "Inter&quot;&#39;&#59;background&#58;red<script>alert(1)</script>"),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 200.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);

    let snap = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("snapshot with entity-laden span_family should succeed");
    assert!(
        snap.body.contains("font-family:Inter&amp;quot&amp;#39&amp;#59background&amp;#58red"),
        "HTML character references in span style must be escaped with &amp;: {}",
        snap.body
    );
    assert!(!snap.body.contains("&quot"), "unescaped &quot in style attribute: {}", snap.body);
    assert!(!snap.body.contains("&#39"), "unescaped &#39 in style attribute: {}", snap.body);
    assert!(!snap.body.contains("&#59"), "unescaped &#59 in style attribute: {}", snap.body);
    assert!(!snap.body.to_ascii_lowercase().contains("<script"), "raw <script> leaked: {}", snap.body);
}

#[test]
fn runtime_snapshot_enforces_max_bytes_and_handles_empty_scene() {
    let mut rt = Runtime::new((), demo_page, (400.0, 600.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);

    let full = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("default cap should fit demo scene");
    let exact = full.byte_len();

    let at_cap = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(exact))
        .expect("exact max_bytes cap must succeed");
    assert_eq!(at_cap.byte_len(), exact);

    let err = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(exact - 1))
        .expect_err("snapshot over max_bytes must return ExceedsMaxBytes");
    assert_eq!(
        err,
        StaticHtmlError::ExceedsMaxBytes { actual: exact, max_bytes: exact - 1 }
    );
    assert!(err.to_string().contains("exceeding max_bytes cap"));

    let zero_err = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(0))
        .expect_err("zero max_bytes must fail");
    assert!(
        matches!(zero_err, StaticHtmlError::ExceedsMaxBytes { actual, max_bytes: 0 } if actual > 0 && actual < exact),
        "zero max_bytes must abort early before serializing full snapshot: {zero_err:?}"
    );

    let css_cap = STYLE_OPEN.len() + full.css.len() + STYLE_CLOSE.len() - 1;
    let css_err = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(css_cap))
        .expect_err("cap below CSS size must abort early");
    assert!(
        matches!(css_err, StaticHtmlError::ExceedsMaxBytes { actual, max_bytes } if max_bytes == css_cap && actual > css_cap && actual < exact),
        "expected early abort during CSS serialization: {css_err:?}"
    );

    let body_cap = STYLE_OPEN.len() + full.css.len() + STYLE_CLOSE.len() + 10;
    let body_err = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(body_cap))
        .expect_err("cap mid-body must abort early");
    assert!(
        matches!(body_err, StaticHtmlError::ExceedsMaxBytes { actual, max_bytes } if max_bytes == body_cap && actual > body_cap && actual < exact),
        "expected early abort during body serialization: {body_err:?}"
    );

    let mut hidden_rt = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| col().key("root").opacity(0.0).child(text("gone")),
        (200.0, 200.0),
        Env::default(),
    );
    hidden_rt.frame(0.0);
    assert_eq!(
        hidden_rt.snapshot_static_html(StaticHtmlOptions::default()),
        Err(StaticHtmlError::Empty)
    );
    assert_eq!(
        hidden_rt.snapshot_static_html(StaticHtmlOptions::new().max_bytes(0)),
        Err(StaticHtmlError::Empty)
    );
}

#[test]
fn runtime_snapshot_preserves_scroll_metadata_without_mutating_runtime() {
    fn tall_page(_: &(), _: &mut Cx<()>) -> El {
        let mut root = col().key("root").w_full().role("main").gap(8.0);
        for i in 0..30 {
            root = root.child(
                col()
                    .key(format!("sec-{i}"))
                    .role("region")
                    .h(48.0)
                    .child(text(format!("Section {i}"))),
            );
        }
        root
    }

    let mut rt = Runtime::new((), tall_page, (360.0, 240.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    rt.set_page_scroll(240.0);
    rt.frame(0.0);

    let scroll_before = rt.page_scroll_y();
    assert_eq!(scroll_before, 240.0);

    let snap = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("scrolled page snapshot should succeed");
    assert_eq!(snap.scroll_y, 240.0);
    assert!(
        snap.body.starts_with("<main data-rune-static data-rune-scroll-y=\"240\""),
        "expected scroll metadata on root: {}",
        snap.body
    );
    assert_eq!(rt.page_scroll_y(), scroll_before, "snapshot must not mutate scroll");

    let without_scroll_attr = rt
        .snapshot_static_html(StaticHtmlOptions::new().include_scroll_metadata(false))
        .expect("snapshot without scroll attr should succeed");
    assert_eq!(without_scroll_attr.scroll_y, 240.0);
    assert!(!without_scroll_attr.body.contains("data-rune-scroll-y"));
    assert!(without_scroll_attr.body.starts_with("<main data-rune-static"));
}

#[test]
fn tx_snapshot_static_html_runs_synchronously_and_respects_live_only() {
    use std::cell::Cell;

    thread_local! {
        static VIEW_CALLS: Cell<u32> = const { Cell::new(0) };
    }
    VIEW_CALLS.with(|c| c.set(0));

    #[derive(Default)]
    struct State {
        captured: Option<StaticHtmlSnapshot>,
        erased_len: usize,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        VIEW_CALLS.with(|c| c.set(c.get() + 1));
        col()
            .key("root")
            .w_full()
            .role("main")
            .child(text("Instant Resume").key("hdr"))
            .child(text("secret-value").key("sec").secure())
    }

    let mut rt = Runtime::new(State::default(), view, (320.0, 200.0), Env::default());
    rt.page_mode();
    rt.frame(0.0);
    let builds_before = VIEW_CALLS.with(Cell::get);

    // Synchronous capture path (same path App::on_quit / web pagehide runs).
    let stale = rt.update_if(|_, tx| {
        tx.snapshot_static_html(StaticHtmlOptions::default(), |s: &mut State, res, tx| {
            tx.live_only();
            s.captured = res.ok();
        });
        false
    });
    assert!(!stale, "live_only snapshot capture must not mark view stale");
    let snap = rt.state.captured.as_ref().expect("snapshot delivered synchronously");
    assert!(snap.body.contains("data-rune-static"));
    assert!(snap.body.contains("Instant Resume"));
    assert!(!snap.to_fragment().contains("secret-value"));
    assert_eq!(snap.redacted_secure_count, 1);
    let captured_len = snap.byte_len();

    // Erased variant delivers synchronously without triggering a rebuild.
    let stale_erased = rt.update_if(|_, tx| {
        tx.snapshot_static_html_erased(StaticHtmlOptions::default(), |state, res, tx| {
            tx.live_only();
            if let Some(s) = state.cast::<State>() {
                s.erased_len = res.map(|snap| snap.byte_len()).unwrap_or(0);
            }
        });
        false
    });
    assert!(!stale_erased);
    assert_eq!(rt.state.erased_len, captured_len);
    assert!(
        crate::runtime::web_export::static_html_snapshot_hook_registered(),
        "Tx::snapshot_static_html must register STATIC_HTML_SNAPSHOT_HOOK"
    );
    let direct = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("direct Runtime::snapshot_static_html must match Tx snapshot");
    assert_eq!(direct.byte_len(), captured_len);

    rt.frame(0.0);
    assert_eq!(VIEW_CALLS.with(Cell::get), builds_before, "live_only captures must not rebuild view");
}

#[test]
fn runtime_snapshot_aborts_early_inside_single_large_rich_text_node() {
    // 1. Single huge rich-text node with hundreds of styled spans and inline links.
    let mut rich_str = String::new();
    let mut spans = Vec::new();
    let mut links = Vec::new();
    for i in 0..400usize {
        let start = rich_str.len();
        let word = format!("item-{i:03} ");
        rich_str.push_str(&word);
        let end = start + word.len() - 1;
        if i % 2 == 0 {
            spans.push(crate::Span::new(start, end).bold());
        } else {
            links.push(Link::new(start..end, format!("https://example.com/item/{i}")));
        }
    }

    let mut rich_el = rich(rich_str.clone(), spans.clone()).font(crate::tok::type_::BODY);
    for link in &links {
        rich_el = rich_el.link(link.clone());
    }
    let rich_spec = rich_el.text.as_deref().expect("rich element carries TextSpec");
    let full_inner = css::text_html(rich_spec, None);
    assert!(full_inner.len() > 15_000, "expected large rich inner HTML, got {}", full_inner.len());

    // Direct bounded writer check: aborts partway through the single rich-text node.
    let mut bounded = super::super::page::BoundedWriter::new(0, Some(256));
    let inner_err = css::text_html_bounded(rich_spec, None, &mut bounded)
        .expect_err("tight budget must abort partway through rich text");
    assert!(
        inner_err > 256 && inner_err < 1024,
        "expected incremental abort near 256B, got {inner_err} (full inner: {})",
        full_inner.len()
    );

    // End-to-end runtime snapshot check on the single large rich-text node.
    struct RichState {
        text: String,
        spans: Vec<crate::Span>,
        links: Vec<Link>,
    }
    fn rich_view(s: &RichState, _: &mut Cx<RichState>) -> El {
        let mut node = rich(s.text.clone(), s.spans.clone())
            .key("huge-rich")
            .font(crate::tok::type_::BODY);
        for link in &s.links {
            node = node.link(link.clone());
        }
        col().key("root").w_full().role("main").child(node)
    }

    let mut rt = Runtime::new(
        RichState { text: rich_str, spans, links },
        rich_view,
        (400.0, 600.0),
        Env::default(),
    );
    rt.page_mode();
    rt.frame(0.0);

    let full = rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("default 512 KiB cap must fit rich-text scene");
    let exact = full.byte_len();
    assert!(exact > 15_000, "expected >15 KiB snapshot, got {exact}");

    let cap = 2048;
    let err = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(cap))
        .expect_err("snapshot must abort inside single large rich-text node");
    assert!(
        matches!(err, StaticHtmlError::ExceedsMaxBytes { actual, max_bytes } if max_bytes == cap && actual > cap && actual < exact / 4),
        "expected early incremental abort inside rich-text node (exact={exact}): {err:?}"
    );

    let at_cap = rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(exact))
        .expect("exact max_bytes cap must succeed for rich-text node");
    assert_eq!(at_cap.byte_len(), exact);

    // 2. Single text node whose raw length fits the cap, but HTML entity escaping overflows it.
    let entity_raw = "<&>\"'".repeat(2_000);
    let entity_el = text(entity_raw).font(crate::tok::type_::BODY);
    let entity_spec = entity_el.text.as_deref().expect("text element carries TextSpec");
    let mut entity_writer = super::super::page::BoundedWriter::new(0, Some(12_000));
    let entity_err = css::text_html_bounded(entity_spec, None, &mut entity_writer)
        .expect_err("entity expansion must abort incrementally before escaping full string");
    assert!(
        entity_err > 12_000 && entity_err <= 12_006,
        "expected abort on the exact entity crossing 12000B, got {entity_err}"
    );

    // 3. Single text node whose raw plain-text length already exceeds max_bytes aborts before
    // building the full snapshot (and still succeeds at the exact cap).
    let plain_raw = "a".repeat(20_000);
    let mut plain_rt = Runtime::new(
        plain_raw,
        |s: &String, _: &mut Cx<String>| {
            col()
                .key("root")
                .w_full()
                .role("main")
                .child(text(s.clone()).key("huge-plain").font(crate::tok::type_::BODY))
        },
        (400.0, 600.0),
        Env::default(),
    );
    plain_rt.page_mode();
    plain_rt.frame(0.0);
    let plain_full = plain_rt
        .snapshot_static_html(StaticHtmlOptions::default())
        .expect("default cap must fit 20 KiB plain text");
    let plain_exact = plain_full.byte_len();
    let plain_err = plain_rt
        .snapshot_static_html(StaticHtmlOptions::new().max_bytes(1024))
        .expect_err("20 KiB single text node must fail under 1 KiB cap");
    assert!(
        matches!(plain_err, StaticHtmlError::ExceedsMaxBytes { actual, max_bytes: 1024 } if actual > 1024 && actual < plain_exact),
        "expected early abort before full CSS/class serialization (exact={plain_exact}): {plain_err:?}"
    );

    // 4. URL-backed `<img>` leaf with huge rich text skips `text_html` and never trips `max_bytes`.
    let mut img_rt = Runtime::new(
        RichState { text: rt.state.text.clone(), spans: rt.state.spans.clone(), links: rt.state.links.clone() },
        |s: &RichState, _: &mut Cx<RichState>| {
            let mut node = rich(s.text.clone(), s.spans.clone()).key("img-rich").size(120.0, 60.0).web_image("https://cdn.example.com/leaf.webp");
            for link in &s.links { node = node.link(link.clone()); }
            col().key("root").w_full().role("main").child(node)
        },
        (400.0, 600.0),
        Env::default(),
    );
    img_rt.page_mode();
    img_rt.frame(0.0);
    assert!(img_rt.export_nodes().iter().any(|n| n.tag == "img" && n.inner.is_empty()));
    let img_snap = img_rt.snapshot_static_html(StaticHtmlOptions::new().max_bytes(2048)).expect("img leaf must skip text_html and fit cap");
    assert!(img_snap.body.contains("<img") && !img_snap.body.contains("item-000"));
}

#[test]
fn static_html_snapshot_preserves_el_and_node_size_invariants() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<crate::runtime::Node>() <= 104, "Node must remain <= 104 bytes");
}

#[test]
fn feature_disabled_error_display_and_default_web_hooks_fallback() {
    assert_ne!(StaticHtmlError::FeatureDisabled, StaticHtmlError::Empty);
    assert_eq!(
        StaticHtmlError::FeatureDisabled.to_string(),
        "static HTML snapshot exporter is not compiled in; enable the `static-html-snapshot` Cargo feature on `rune`"
    );
    let mut rt = Runtime::new((), demo_page, (800.0, 600.0), Env::default());
    rt.frame(0.0);
    let err = (rune_runtime::runtime::web::hooks::DEFAULT_WEB_HOOKS.snapshot_static_html)(
        rt.core(),
        StaticHtmlOptions::default(),
    );
    assert_eq!(err, Err(StaticHtmlError::FeatureDisabled));
}

#[test]
fn static_html_snapshot_feature_manifest_hygiene() {
    use std::collections::{BTreeMap, BTreeSet};

    fn parse_features(manifest: &str) -> BTreeMap<String, Vec<String>> {
        let section = manifest
            .split("[features]\n")
            .nth(1)
            .expect("manifest must define [features]")
            .split("\n[")
            .next()
            .unwrap_or("");
        let mut out = BTreeMap::new();
        let mut lines = section.lines();
        while let Some(line) = lines.next() {
            let code = line.split('#').next().unwrap_or(line).trim();
            if code.is_empty() {
                continue;
            }
            let (name, rest) = code
                .split_once('=')
                .unwrap_or_else(|| panic!("expected `feature = [...]` line, got: {code}"));
            let mut joined = rest.trim().to_string();
            while !joined.ends_with(']') {
                let next = lines
                    .next()
                    .unwrap_or_else(|| panic!("unterminated feature `{}`", name.trim()));
                let part = next.split('#').next().unwrap_or(next).trim();
                joined.push_str(part);
            }
            let inner = joined
                .strip_prefix('[')
                .and_then(|s| s.strip_suffix(']'))
                .unwrap_or_else(|| panic!("malformed feature `{}`: {joined}", name.trim()));
            let entries = inner
                .split(',')
                .map(|entry| entry.trim().trim_matches('"').to_string())
                .filter(|entry| !entry.is_empty())
                .collect();
            out.insert(name.trim().to_string(), entries);
        }
        out
    }

    let manifests = [
        ("rune", "Cargo.toml"),
        ("rune-el", "../rune-el/Cargo.toml"),
        ("rune-runtime", "../rune-runtime/Cargo.toml"),
        ("rune-runtime-a11y", "../rune-runtime-a11y/Cargo.toml"),
    ];
    let mut tables: BTreeMap<&str, BTreeMap<String, Vec<String>>> = BTreeMap::new();
    for (krate, rel) in manifests {
        let path = format!("{}/{rel}", env!("CARGO_MANIFEST_DIR"));
        let manifest = std::fs::read_to_string(&path)
            .unwrap_or_else(|err| panic!("read {path}: {err}"))
            .replace("\r\n", "\n");
        let parsed = parse_features(&manifest);
        let headless = parsed
            .get("headless")
            .unwrap_or_else(|| panic!("{rel}: missing feature `headless`"));
        assert!(
            headless.iter().any(|entry| entry == "static-html-snapshot"),
            "{rel}: `headless` must imply `static-html-snapshot`, got {headless:?}"
        );
        tables.insert(krate, parsed);
    }

    let forbidden = [
        "headless",
        "devtools",
        "tooling",
        "uber-shaders",
        "json",
        "a11y-tree",
        "accessibility",
        "dep:rune-preview",
    ];
    let mut visited: BTreeSet<(String, String)> = BTreeSet::new();
    let mut stack = vec![("rune".to_string(), "static-html-snapshot".to_string())];
    visited.insert(stack[0].clone());
    while let Some((krate, feat)) = stack.pop() {
        let entries = tables
            .get(krate.as_str())
            .and_then(|t| t.get(&feat))
            .unwrap_or_else(|| panic!("missing feature `{krate}/{feat}`"));
        for entry in entries {
            if let Some((target, target_feat)) = entry.split_once('/') {
                let target_crate = target.trim_end_matches('?');
                assert!(
                    !forbidden.contains(&target_feat) && !forbidden.contains(&entry.as_str()),
                    "`rune/static-html-snapshot` transitively implies forbidden `{entry}` via `{krate}/{feat}`"
                );
                if tables.contains_key(target_crate) {
                    let key = (target_crate.to_string(), target_feat.to_string());
                    if visited.insert(key.clone()) {
                        stack.push(key);
                    }
                }
            } else {
                assert!(
                    !forbidden.contains(&entry.as_str()),
                    "`rune/static-html-snapshot` transitively implies forbidden `{krate}/{entry}` via `{krate}/{feat}`"
                );
                if !entry.starts_with("dep:") {
                    let key = (krate.clone(), entry.clone());
                    if visited.insert(key.clone()) {
                        stack.push(key);
                    }
                }
            }
        }
    }

    for (krate, feat) in [
        ("rune", "full-runtime"),
        ("rune-el", "static-html-snapshot"),
        ("rune-runtime", "static-html-snapshot"),
        ("rune-runtime-a11y", "static-html-snapshot"),
    ] {
        assert!(
            visited.contains(&(krate.to_string(), feat.to_string())),
            "`rune/static-html-snapshot` closure must reach `{krate}/{feat}`, got {visited:?}"
        );
    }

    let web_browser = tables
        .get("rune")
        .and_then(|t| t.get("web-browser"))
        .expect("Cargo.toml: missing feature `web-browser`");
    assert!(
        !web_browser
            .iter()
            .any(|entry| entry == "static-html-snapshot" || entry == "headless"),
        "Cargo.toml: `web-browser` must not imply `static-html-snapshot` or `headless`, got {web_browser:?}"
    );
}