use rune::{Color, Cx, Env, Runtime, col};
use rune_kit::{Kit, Markdown, MarkdownStyle};

const TEXT: Color = Color { r: 0.85, g: 0.86, b: 0.88, a: 1.0 };
const MUTED: Color = Color { r: 0.45, g: 0.48, b: 0.52, a: 1.0 };
const LINK: Color = Color { r: 0.15, g: 0.52, b: 0.98, a: 1.0 };
const STRONG: Color = Color { r: 0.96, g: 0.58, b: 0.12, a: 1.0 };
const HEADING: Color = Color { r: 0.25, g: 0.82, b: 0.55, a: 1.0 };
const INLINE_CODE: Color = Color { r: 0.88, g: 0.28, b: 0.72, a: 1.0 };
const CODE_LINK: Color = Color { r: 0.22, g: 0.78, b: 0.92, a: 1.0 };

fn by_key<S>(rt: &Runtime<S>, key: &str) -> rune::runtime::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
}

fn close_color(got: [f32; 4], want: Color) -> bool {
    let w = want.premul(1.0);
    got.iter().zip(w).all(|(a, b)| (a - b).abs() < 1e-2)
}

fn glyph_count_in<S>(rt: &Runtime<S>, rect: [f32; 4], color: Color) -> usize {
    rt.instances
        .iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[0] + i.rect[2] > rect[0] - 1.0
                && i.rect[0] < rect[0] + rect[2] + 1.0
                && i.rect[1] + i.rect[3] > rect[1] - 1.0
                && i.rect[1] < rect[1] + rect[3] + 1.0
                && close_color(i.fill, color)
        })
        .count()
}

type DocState = (&'static str, MarkdownStyle, Option<Color>);

fn render_doc(doc: &'static str, style: MarkdownStyle, code_link: Option<Color>) -> Runtime<DocState> {
    let mut rt = Runtime::new(
        (doc, style, code_link),
        |(doc, st, code_link): &DocState, _: &mut Cx<DocState>| {
            let mut md = Markdown::new(*doc);
            if let Some(c) = *code_link {
                md = md.code_link(c, |code| code.ends_with(".rs").then(|| format!("file://{code}")));
            }
            col().w(560.0).child(md.render(st).key("md"))
        },
        (560.0, 1200.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

#[test]
fn defaults_leave_headings_and_strong_unchanged() {
    const DOC: &str = concat!(
        "# One\n\n",
        "## Two\n\n",
        "### Three\n\n",
        "#### Four\n\n",
        "##### Five\n\n",
        "###### Six\n\n",
        "Plain **strong** text.\n",
    );
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k);
    let rt = render_doc(DOC, style, None);

    for key in ["b0", "b1", "b2"] {
        assert_eq!(by_key(&rt, key).text_color, Some(k.c.text_base), "{key} defaults to text_base");
    }
    for key in ["b3", "b4", "b5"] {
        assert_eq!(by_key(&rt, key).text_color, Some(k.c.text_muted), "{key} defaults to text_muted");
    }
    let para = by_key(&rt, "b6");
    assert_eq!(para.text_color, Some(k.c.text_base));
    let total_glyphs = rt
        .instances
        .iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[1] >= para.rect[1] - 1.0
                && i.rect[1] <= para.rect[1] + para.rect[3] + 1.0
        })
        .count();
    assert!(total_glyphs > 0);
    assert_eq!(
        glyph_count_in(&rt, para.rect, k.c.text_base),
        total_glyphs,
        "default strong text inherits body text colour with zero overrides"
    );
}

#[test]
fn heading_color_overrides_all_heading_levels_and_keeps_paragraphs_untouched() {
    const DOC: &str = concat!(
        "# One\n\n",
        "## Two\n\n",
        "### Three\n\n",
        "#### Four\n\n",
        "##### Five\n\n",
        "###### Six\n\n",
        "Plain body paragraph.\n\n",
        "> ## Quoted heading\n",
    );
    let style = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED).heading_color(HEADING);
    let rt = render_doc(DOC, style, None);

    for key in ["b0", "b1", "b2", "b3", "b4", "b5"] {
        let info = by_key(&rt, key);
        assert_eq!(info.text_color, Some(HEADING), "{key} should use heading_color");
        assert!(glyph_count_in(&rt, info.rect, HEADING) > 0, "{key} glyphs paint in heading_color");
        assert_eq!(glyph_count_in(&rt, info.rect, TEXT), 0);
        assert_eq!(glyph_count_in(&rt, info.rect, MUTED), 0);
    }

    let para = by_key(&rt, "b6");
    assert_eq!(para.text_color, Some(TEXT), "body paragraph stays on text colour");
    assert!(glyph_count_in(&rt, para.rect, TEXT) > 0);
    assert_eq!(glyph_count_in(&rt, para.rect, HEADING), 0);

    let quoted_h = rt
        .elements()
        .into_iter()
        .find(|e| e.role == "heading" && e.text.as_deref() == Some("Quoted heading"))
        .expect("quoted heading");
    assert_eq!(quoted_h.text_color, Some(HEADING));
}

#[test]
fn strong_color_applies_to_strong_text_and_respects_heading_link_and_code_precedence() {
    const DOC: &str = concat!(
        "# Heading **strong**\n\n",
        "Plain **amber** words.\n\n",
        "[**boldlink**](https://example.com)\n\n",
        "**[linkbold](https://example.com)**\n\n",
        "**pre [mid](https://example.com) post**\n\n",
        "**see https://example.com now**\n\n",
        "**bold `code` and `src/lib.rs`**\n\n",
        "[**bold `code`**](https://example.com)\n\n",
        "| Head |\n|---|\n| **cell** |\n",
    );

    // 1. Heading with heading_color alone: strong inside heading inherits heading_color.
    let only_heading = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED).link(LINK).heading_color(HEADING);
    let rt_h = render_doc(DOC, only_heading, None);
    let h0 = by_key(&rt_h, "b0");
    assert!(glyph_count_in(&rt_h, h0.rect, HEADING) > 0);
    assert_eq!(glyph_count_in(&rt_h, h0.rect, TEXT), 0);

    // 2. Both heading_color and strong_color (at regular weight 400).
    let styled = MarkdownStyle::neutral(true)
        .text(TEXT)
        .muted(MUTED)
        .link(LINK)
        .heading_color(HEADING)
        .strong_weight(400.0)
        .strong_color(STRONG);
    let rt = render_doc(DOC, styled.clone(), Some(CODE_LINK));

    // b0: `# Heading **strong**` -> Heading in HEADING, strong in STRONG.
    let b0 = by_key(&rt, "b0");
    assert!(glyph_count_in(&rt, b0.rect, HEADING) > 0, "plain heading words paint in heading_color");
    assert!(glyph_count_in(&rt, b0.rect, STRONG) > 0, "strong inside heading paints in strong_color");

    // b1: `Plain **amber** words.` -> plain in TEXT, amber in STRONG.
    let b1 = by_key(&rt, "b1");
    assert!(glyph_count_in(&rt, b1.rect, TEXT) > 0);
    assert!(glyph_count_in(&rt, b1.rect, STRONG) > 0);

    // b2: `[**boldlink**](https://example.com)` -> keeps LINK colour, zero STRONG glyphs.
    let b2 = by_key(&rt, "b2");
    assert!(glyph_count_in(&rt, b2.rect, LINK) > 0, "strong inside link keeps link colour");
    assert_eq!(glyph_count_in(&rt, b2.rect, STRONG), 0);

    // b3: `**[linkbold](https://example.com)**` -> keeps LINK colour, zero STRONG glyphs.
    let b3 = by_key(&rt, "b3");
    assert!(glyph_count_in(&rt, b3.rect, LINK) > 0, "link inside strong keeps link colour");
    assert_eq!(glyph_count_in(&rt, b3.rect, STRONG), 0);

    // b4: `**pre [mid](https://example.com) post**` -> pre/post in STRONG, mid in LINK.
    let b4 = by_key(&rt, "b4");
    assert!(glyph_count_in(&rt, b4.rect, STRONG) > 0, "strong text around nested link paints in strong_color");
    assert!(glyph_count_in(&rt, b4.rect, LINK) > 0, "nested link inside strong keeps link colour");

    // b5: `**see https://example.com now**` -> see/now in STRONG, bare autolink in LINK.
    let b5 = by_key(&rt, "b5");
    assert!(glyph_count_in(&rt, b5.rect, STRONG) > 0, "strong text around bare autolink paints in strong_color");
    assert!(glyph_count_in(&rt, b5.rect, LINK) > 0, "bare autolink inside strong keeps link colour");

    // b6: `**bold `code` and `src/lib.rs`**` -> default inline code inherits STRONG, code_link keeps CODE_LINK.
    let b6 = by_key(&rt, "b6");
    assert!(glyph_count_in(&rt, b6.rect, STRONG) > 0);
    assert!(glyph_count_in(&rt, b6.rect, CODE_LINK) > 0, "code_link inside strong keeps code_link colour");

    // b7: `[**bold `code`**](https://example.com)` -> all LINK, zero STRONG.
    let b7 = by_key(&rt, "b7");
    assert!(glyph_count_in(&rt, b7.rect, LINK) > 0);
    assert_eq!(glyph_count_in(&rt, b7.rect, STRONG), 0);

    // b8: table body cell `**cell**` paints in STRONG.
    let b8 = by_key(&rt, "b8");
    assert!(glyph_count_in(&rt, b8.rect, STRONG) > 0, "strong inside table cell paints in strong_color");

    // 3. With explicit inline_code_text(INLINE_CODE), inline code inside strong uses INLINE_CODE.
    let rt_code = render_doc(DOC, styled.inline_code_text(INLINE_CODE), Some(CODE_LINK));
    let b6_code = by_key(&rt_code, "b6");
    assert!(glyph_count_in(&rt_code, b6_code.rect, STRONG) > 0);
    assert!(glyph_count_in(&rt_code, b6_code.rect, INLINE_CODE) > 0, "inline_code_text overrides strong_color on code span");
    assert!(glyph_count_in(&rt_code, b6_code.rect, CODE_LINK) > 0, "code_link still wins on code_link span");
}

#[test]
fn toggling_strong_color_and_heading_color_updates_painted_glyphs() {
    struct State {
        heading: Option<Color>,
        strong: Option<Color>,
    }
    let mut rt = Runtime::new(
        State { heading: None, strong: None },
        |s: &State, _: &mut Cx<State>| {
            let mut st = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED);
            if let Some(c) = s.heading {
                st = st.heading_color(c);
            }
            if let Some(c) = s.strong {
                st = st.strong_color(c);
            }
            col().w(480.0).child(Markdown::new("# Title\n\nBody **strong**.").render(&st).key("md"))
        },
        (480.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    assert_eq!(by_key(&rt, "b0").text_color, Some(TEXT));
    assert!(!rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, STRONG)));

    rt.update(|s, tx| {
        tx.instant();
        s.heading = Some(HEADING);
        s.strong = Some(STRONG);
    });
    rt.frame(1.0 / 60.0);
    assert_eq!(by_key(&rt, "b0").text_color, Some(HEADING));
    assert!(rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, HEADING)));
    assert!(rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, STRONG)));
}
