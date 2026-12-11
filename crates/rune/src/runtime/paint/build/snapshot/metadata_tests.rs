//! Unit tests for `PaintTextRun::link_url`, `PaintTextRun::marker` (rich-text bullets, numbered
//! lists, and code-block line numbers), and `PaintCommand::Caret` `CaretStyle` / `CaretKind`
//! metadata in [`Runtime::frame_snapshot`].

use std::time::Duration;

use crate::{
    Block, CaretKind, CaretStyle, CodeBlockStyle, Color, Cx, El, Env, Family, FrameSnapshot, Link,
    PaintCommand, PaintTextRun, RichStyle, Runtime, TextEdit, TextStyle, Tx, col, el, row, text,
    text_input,
};

fn assert_balanced(snap: &FrameSnapshot) {
    let mut depth: i32 = 0;
    for (idx, cmd) in snap.commands.iter().enumerate() {
        match cmd {
            PaintCommand::PushTransform(_)
            | PaintCommand::PushClip(_)
            | PaintCommand::PushOpacityGroup(_) => depth += 1,
            PaintCommand::Pop => {
                depth -= 1;
                assert!(depth >= 0, "unmatched Pop at command index {idx}");
            }
            _ => {}
        }
    }
    assert_eq!(depth, 0, "unclosed Push* commands remaining: depth={depth}");
}

fn runs_for<'a>(snap: &'a FrameSnapshot, key: &str) -> Vec<&'a PaintTextRun> {
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Text(run) if run.key.as_deref() == Some(key) => Some(run),
            _ => None,
        })
        .collect()
}

fn run_text(run: &PaintTextRun) -> &str {
    &run.display[run.bytes.clone()]
}

#[test]
fn hot_struct_sizes_stay_within_budget() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert_eq!(
        std::mem::size_of::<crate::runtime::types::Node>(),
        144,
        "Node must remain 144 bytes"
    );
    assert!(
        std::mem::size_of::<Tx>() <= 400,
        "Tx grew to {} bytes (limit 400)",
        std::mem::size_of::<Tx>()
    );
}

#[test]
fn text_runs_expose_inline_element_and_ancestor_link_urls_and_respect_redaction() {
    struct State {
        secret: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let style = TextStyle::new(14.0, 400.0);
        col()
            .size(360.0, 320.0)
            .child(
                text("Visit docs today")
                    .key("inline-abs")
                    .font(style)
                    .color(Color::WHITE)
                    .link(Link::new(6..10, "https://example.com")),
            )
            .child(
                text("Docs")
                    .key("inline-href")
                    .font(style)
                    .color(Color::WHITE)
                    .link(Link::new(0..4, "doc-42").href("/docs/42")),
            )
            .child(
                text("Item")
                    .key("inline-opaque")
                    .font(style)
                    .color(Color::WHITE)
                    .link(Link::new(0..4, "notes/42")),
            )
            .child(
                text("Chip")
                    .key("inline-button")
                    .font(style)
                    .color(Color::WHITE)
                    .link(Link::new(0..4, "https://example.com").role("button")),
            )
            .child(
                text("Direct")
                    .key("el-href")
                    .font(style)
                    .color(Color::WHITE)
                    .href("https://rune.dev"),
            )
            .child(
                row().href("https://rune.dev/guide").child(
                    text("Guide")
                        .key("anc-href")
                        .font(style)
                        .color(Color::WHITE),
                ),
            )
            .child(
                row().href("https://rune.dev/base").child(
                    text("See docs")
                        .key("anc-override")
                        .font(style)
                        .color(Color::WHITE)
                        .link(Link::new(4..8, "https://docs.rune.dev")),
                ),
            )
            .child(
                row().href("https://rune.dev/secret").child(
                    text_input(&s.secret, style)
                        .key("secret-in-href")
                        .size(200.0, 28.0)
                        .color(Color::WHITE)
                        .on_edit(|st: &mut State| &mut st.secret),
                ),
            )
            .child(
                text("Plain")
                    .key("plain")
                    .font(style)
                    .color(Color::WHITE),
            )
    }

    let secret = TextEdit::new("s3cr3t").secure();
    let mut rt = Runtime::new(State { secret }, view, (360.0, 320.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);

    // Inline absolute link splits a single glyph run on link byte boundaries.
    let abs_parts: Vec<(&str, Option<&str>)> = runs_for(snap, "inline-abs")
        .into_iter()
        .map(|r| {
            assert!(!r.marker);
            (run_text(r), r.link_url.as_deref())
        })
        .collect();
    assert_eq!(
        abs_parts,
        vec![
            ("Visit ", None),
            ("docs", Some("https://example.com")),
            (" today", None),
        ]
    );

    // Explicit Link::href preserves safe relative paths.
    let href_runs = runs_for(snap, "inline-href");
    assert_eq!(href_runs.len(), 1);
    assert_eq!(href_runs[0].link_url.as_deref(), Some("/docs/42"));

    // Opaque Link::id without explicit href stays None.
    let opaque_runs = runs_for(snap, "inline-opaque");
    assert_eq!(opaque_runs.len(), 1);
    assert_eq!(opaque_runs[0].link_url, None);

    // Non-link role chips stay None.
    let btn_runs = runs_for(snap, "inline-button");
    assert_eq!(btn_runs.len(), 1);
    assert_eq!(btn_runs[0].link_url, None);

    // Element-level El::href populates link_url.
    let el_href_runs = runs_for(snap, "el-href");
    assert_eq!(el_href_runs.len(), 1);
    assert_eq!(el_href_runs[0].link_url.as_deref(), Some("https://rune.dev"));

    // Ancestor wrapper El::href propagates to descendant text runs.
    let anc_runs = runs_for(snap, "anc-href");
    assert_eq!(anc_runs.len(), 1);
    assert_eq!(anc_runs[0].link_url.as_deref(), Some("https://rune.dev/guide"));

    // Inline link overrides ancestor El::href on its byte range while surrounding text inherits it.
    let override_parts: Vec<(&str, Option<&str>)> = runs_for(snap, "anc-override")
        .into_iter()
        .map(|r| (run_text(r), r.link_url.as_deref()))
        .collect();
    assert_eq!(
        override_parts,
        vec![
            ("See ", Some("https://rune.dev/base")),
            ("docs", Some("https://docs.rune.dev")),
        ]
    );

    // Secure / redacted text never emits link URLs even inside an href ancestor.
    let secret_runs = runs_for(snap, "secret-in-href");
    assert!(!secret_runs.is_empty());
    for r in secret_runs {
        assert!(r.redacted);
        assert_eq!(r.link_url, None);
    }

    // Plain text has no link URL and is not a marker.
    let plain_runs = runs_for(snap, "plain");
    assert_eq!(plain_runs.len(), 1);
    assert_eq!(plain_runs[0].link_url, None);
    assert!(!plain_runs[0].marker);
    assert!(!plain_runs[0].placeholder);
}

#[test]
fn rich_text_bullets_numbers_and_code_line_numbers_emit_marker_text_runs_without_warnings() {
    struct State {
        edit: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(360.0, 320.0)
            .child(el().key("spacer").size(20.0, 10.0))
            .child(
                text_input(&s.edit, TextStyle::new(14.0, 400.0))
                    .key("rich-ed")
                    .size(340.0, 300.0)
                    .color(Color::WHITE)
                    .rich_style(RichStyle::default())
                    .code_block_style(CodeBlockStyle::new().line_numbers(true))
                    .on_edit(|st: &mut State| &mut st.edit),
            )
    }

    let doc = concat!(
        "top item\n",
        "nested\n",
        "deep\n",
        "first\n",
        "second\n",
        "sub\n",
        "break\n",
        "restart\n",
        "let a = 1;\n",
        "let b = 2;",
    );
    let blocks = vec![
        Block::Bullet(0),
        Block::Bullet(1),
        Block::Bullet(2),
        Block::Numbered(0),
        Block::Numbered(0),
        Block::Numbered(1),
        Block::Paragraph,
        Block::Numbered(0),
        Block::Code,
        Block::Code,
    ];
    let edit = TextEdit::from_parts(doc, Vec::new(), blocks);
    let mut rt = Runtime::new(State { edit }, view, (360.0, 320.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert_eq!(rt.core().text.atlas.rasterized(), 0);
    assert!(
        !snap.diagnostics.iter().any(|d| d.feature == "block_marker"),
        "block markers must not emit dropped diagnostics: {:?}",
        snap.diagnostics
    );

    let els = rt.elements();
    let ed_idx = els
        .iter()
        .position(|e| e.key.as_deref() == Some("rich-ed"))
        .expect("editor element");

    let all_runs = runs_for(snap, "rich-ed");
    let markers: Vec<&PaintTextRun> = all_runs.iter().copied().filter(|r| r.marker).collect();
    let content: Vec<&PaintTextRun> = all_runs.iter().copied().filter(|r| !r.marker).collect();

    let got_markers: Vec<(usize, &str)> = markers
        .iter()
        .map(|r| {
            assert_eq!(r.element_index, Some(ed_idx));
            assert_eq!(r.link_url, None);
            assert!(!r.placeholder);
            assert!(!r.redacted);
            assert!(!r.clusters.is_empty());
            (r.line_index, run_text(r))
        })
        .collect();
    assert_eq!(
        got_markers,
        vec![
            (8, "1"),
            (9, "2"),
            (0, "•"),
            (1, "◦"),
            (2, "▪"),
            (3, "1."),
            (4, "2."),
            (5, "1."),
            (7, "1."),
        ]
    );

    // Code-block line numbers use the monospace family.
    for m in markers.iter().filter(|r| r.line_index == 8 || r.line_index == 9) {
        assert_eq!(m.style.family, Family::Mono);
    }

    // Every marker sits to the left of its line's content on the same baseline.
    for m in &markers {
        let body = content
            .iter()
            .find(|r| r.line_index == m.line_index)
            .unwrap_or_else(|| panic!("missing content run on line {}", m.line_index));
        assert!(
            m.baseline_origin[0] < body.baseline_origin[0],
            "marker {:?} on line {} must sit left of body ({} vs {})",
            run_text(m),
            m.line_index,
            m.baseline_origin[0],
            body.baseline_origin[0]
        );
        assert!(
            (m.baseline_origin[1] - body.baseline_origin[1]).abs() <= 1.0,
            "marker {:?} on line {} baseline mismatch ({} vs {})",
            run_text(m),
            m.line_index,
            m.baseline_origin[1],
            body.baseline_origin[1]
        );
    }
}

#[test]
fn empty_rich_blocks_emit_initial_markers_without_warnings() {
    struct State {
        bullet: TextEdit,
        code: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(260.0, 120.0)
            .child(
                text_input(&s.bullet, TextStyle::new(14.0, 400.0))
                    .key("empty-bullet")
                    .size(240.0, 40.0)
                    .color(Color::WHITE)
                    .on_edit(|st: &mut State| &mut st.bullet),
            )
            .child(
                text_input(&s.code, TextStyle::new(14.0, 400.0))
                    .key("empty-code")
                    .size(240.0, 40.0)
                    .color(Color::WHITE)
                    .code_block_style(CodeBlockStyle::new().line_numbers(true))
                    .on_edit(|st: &mut State| &mut st.code),
            )
    }

    let bullet = TextEdit::from_parts("", Vec::new(), vec![Block::Bullet(0)]);
    let code = TextEdit::from_parts("", Vec::new(), vec![Block::Code]);
    let mut rt = Runtime::new(State { bullet, code }, view, (260.0, 120.0), Env::new(true, 1.0));
    let out = rt.frame_snapshot(0.0);
    let snap = &out.snapshot;
    assert_balanced(snap);
    assert!(!snap.diagnostics.iter().any(|d| d.feature == "block_marker"));

    let b_markers: Vec<_> = runs_for(snap, "empty-bullet").into_iter().filter(|r| r.marker).collect();
    assert_eq!(b_markers.len(), 1);
    assert_eq!(b_markers[0].line_index, 0);
    assert_eq!(run_text(b_markers[0]), "•");

    let c_markers: Vec<_> = runs_for(snap, "empty-code").into_iter().filter(|r| r.marker).collect();
    assert_eq!(c_markers.len(), 1);
    assert_eq!(c_markers[0].line_index, 0);
    assert_eq!(run_text(c_markers[0]), "1");
}

#[test]
fn carets_report_style_kind_and_element_index_for_primary_secondary_and_browse() {
    const MULTI_STYLE: CaretStyle = CaretStyle::new()
        .width(3.5)
        .inset(1.5)
        .radius(1.75)
        .pulse(Duration::from_millis(900));
    const BROWSE_STYLE: CaretStyle = CaretStyle::new().width(2.5).inset(1.0).radius(1.25);
    const CARET_COLOR: Color = Color { r: 1.0, g: 0.2, b: 0.2, a: 1.0 };
    const SEL_COLOR: Color = Color { r: 0.2, g: 0.4, b: 0.9, a: 0.3 };

    struct State {
        default_field: TextEdit,
        multi_field: TextEdit,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(280.0, 180.0)
            .child(el().key("lead").size(20.0, 10.0))
            .child(
                text_input(&s.default_field, TextStyle::new(14.0, 400.0).lh(20.0))
                    .key("default-field")
                    .size(240.0, 32.0)
                    .color(Color::WHITE)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .on_edit(|st: &mut State| &mut st.default_field),
            )
            .child(
                text_input(&s.multi_field, TextStyle::new(14.0, 400.0).lh(22.0))
                    .key("multi-field")
                    .size(240.0, 36.0)
                    .color(Color::WHITE)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(MULTI_STYLE)
                    .on_edit(|st: &mut State| &mut st.multi_field),
            )
            .child(
                text("browseable read-only text")
                    .key("browse-text")
                    .font(TextStyle::new(14.0, 400.0).lh(20.0))
                    .color(Color::WHITE)
                    .selectable(true)
                    .caret_browsing(true)
                    .caret(CARET_COLOR, SEL_COLOR)
                    .caret_style(BROWSE_STYLE),
            )
    }

    let mut default_field = TextEdit::new("hello");
    default_field.focused = true;
    default_field.set_selection(2, 2);

    let mut multi_field = TextEdit::new("alpha beta gamma");
    multi_field.focused = false;
    multi_field.set_selection(2, 2);
    assert!(multi_field.add_caret(10));

    let mut rt = Runtime::new(
        State { default_field, multi_field },
        view,
        (280.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.window_focus(true);

    // 1. Default primary caret reports CaretStyle::DEFAULT and CaretKind::Primary.
    let out1 = rt.frame_snapshot(0.0);
    assert_balanced(&out1.snapshot);
    let els1 = rt.elements();
    let def_idx = els1.iter().position(|e| e.key.as_deref() == Some("default-field")).unwrap();
    let carets1: Vec<(Option<usize>, CaretStyle, CaretKind)> = out1
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match *c {
            PaintCommand::Caret { element_index, style, kind, .. } => Some((element_index, style, kind)),
            _ => None,
        })
        .collect();
    assert_eq!(carets1, vec![(Some(def_idx), CaretStyle::DEFAULT, CaretKind::Primary)]);

    // 2. Multi-cursor field emits Primary + Secondary with exact custom CaretStyle & element_index.
    rt.update(|s, _| {
        s.default_field.focused = false;
        s.multi_field.focused = true;
    });
    let out2 = rt.frame_snapshot(0.0);
    let els2 = rt.elements();
    let multi_idx = els2.iter().position(|e| e.key.as_deref() == Some("multi-field")).unwrap();
    let carets2: Vec<(Option<usize>, CaretStyle, CaretKind)> = out2
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match *c {
            PaintCommand::Caret { element_index, style, kind, .. } => Some((element_index, style, kind)),
            _ => None,
        })
        .collect();
    assert_eq!(
        carets2,
        vec![
            (Some(multi_idx), MULTI_STYLE, CaretKind::Primary),
            (Some(multi_idx), MULTI_STYLE, CaretKind::Secondary),
        ]
    );

    // 3. When primary has a range selection and secondary is collapsed, only Secondary emits.
    rt.update(|s, _| {
        s.multi_field.set_selection(0, 5);
        assert!(s.multi_field.add_caret(10));
    });
    let out3 = rt.frame_snapshot(0.0);
    let carets3: Vec<(Option<usize>, CaretStyle, CaretKind)> = out3
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match *c {
            PaintCommand::Caret { element_index, style, kind, .. } => Some((element_index, style, kind)),
            _ => None,
        })
        .collect();
    assert_eq!(carets3, vec![(Some(multi_idx), MULTI_STYLE, CaretKind::Secondary)]);

    // 4. Read-only selectable text with caret_browsing emits CaretKind::Browse + BROWSE_STYLE.
    rt.update(|s, _| {
        s.multi_field.focused = false;
    });
    assert_balanced(&rt.frame_snapshot(0.0).snapshot);
    let browse_el = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("browse-text"))
        .unwrap();
    let browse_idx = rt
        .elements()
        .iter()
        .position(|e| e.key.as_deref() == Some("browse-text"))
        .unwrap();
    let r = browse_el.rect;
    rt.pointer_down(r[0] + 2.0, r[1] + r[3] * 0.5);
    rt.pointer_up(r[0] + 2.0, r[1] + r[3] * 0.5);
    let out4 = rt.frame_snapshot(0.0);
    let carets4: Vec<(Option<usize>, CaretStyle, CaretKind)> = out4
        .snapshot
        .commands
        .iter()
        .filter_map(|c| match *c {
            PaintCommand::Caret { element_index, style, kind, .. } => Some((element_index, style, kind)),
            _ => None,
        })
        .collect();
    assert_eq!(carets4, vec![(Some(browse_idx), BROWSE_STYLE, CaretKind::Browse)]);
}
