use rune::{Color, Cx, Env, Runtime, col};
use rune_kit::{Kit, Markdown, MarkdownStyle};

const TEXT: Color = Color { r: 0.85, g: 0.86, b: 0.88, a: 1.0 };
const MUTED: Color = Color { r: 0.45, g: 0.48, b: 0.52, a: 1.0 };
const LINK: Color = Color { r: 0.15, g: 0.52, b: 0.98, a: 1.0 };
const STRONG: Color = Color { r: 0.96, g: 0.58, b: 0.12, a: 1.0 };
const HEADING: Color = Color { r: 0.25, g: 0.82, b: 0.55, a: 1.0 };
const INLINE_CODE: Color = Color { r: 0.88, g: 0.28, b: 0.72, a: 1.0 };
const CODE_LINK: Color = Color { r: 0.22, g: 0.78, b: 0.92, a: 1.0 };
const EMPHASIS: Color = Color { r: 0.65, g: 0.42, b: 0.96, a: 1.0 };
const BULLET: Color = Color { r: 0.18, g: 0.84, b: 0.68, a: 1.0 };
const NUMBER: Color = Color { r: 0.94, g: 0.36, b: 0.32, a: 1.0 };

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

fn rect_count_in<S>(rt: &Runtime<S>, rect: [f32; 4], color: Color) -> usize {
    rt.instances
        .iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_RECT
                && i.rect[0] + i.rect[2] > rect[0] - 1.0
                && i.rect[0] < rect[0] + rect[2] + 1.0
                && i.rect[1] + i.rect[3] > rect[1] - 1.0
                && i.rect[1] < rect[1] + rect[3] + 1.0
                && close_color(i.fill, color)
        })
        .count()
}

#[test]
fn defaults_leave_emphasis_and_list_markers_unchanged() {
    const DOC: &str = concat!(
        "Plain *italic* text.\n\n",
        "- First bullet\n- Second bullet\n\n",
        "1. First numbered\n2. Second numbered\n",
    );
    let k = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&k);
    let rt = render_doc(DOC, style.clone(), None);

    let para = by_key(&rt, "b0");
    let total_para_glyphs = rt
        .instances
        .iter()
        .filter(|i| {
            i.params[1] == rune::render::KIND_GLYPH
                && i.rect[1] >= para.rect[1] - 1.0
                && i.rect[1] <= para.rect[1] + para.rect[3] + 1.0
        })
        .count();
    assert!(total_para_glyphs > 0);
    assert_eq!(
        glyph_count_in(&rt, para.rect, k.c.text_base),
        total_para_glyphs,
        "default emphasis inherits body text colour with zero overrides"
    );

    let bullets: Vec<_> = rt.elements().into_iter().filter(|e| e.text.as_deref() == Some("•")).collect();
    assert_eq!(bullets.len(), 2);
    for b in &bullets {
        assert_eq!(b.text_color, Some(k.c.text_muted), "default centred bullet uses text_muted");
    }

    let nums: Vec<_> = rt.elements().into_iter().filter(|e| e.role == "list-marker").collect();
    assert_eq!(nums.len(), 2);
    for n in &nums {
        assert_eq!(n.text_color, Some(k.c.text_muted), "default ordered marker uses text_muted");
    }

    // Outside bullet discs also default to text_muted.
    let rt_out = render_doc(DOC, style.list_markers_outside(true), None);
    let ul = by_key(&rt_out, "b1");
    assert_eq!(rect_count_in(&rt_out, ul.rect, k.c.text_muted), 2, "default outside bullet discs paint in text_muted");
}

#[test]
fn emphasis_color_applies_to_italic_text_and_respects_heading_link_code_and_strong_precedence() {
    const DOC: &str = concat!(
        "# Heading *italic*\n\n",
        "Plain *violet* words.\n\n",
        "[*emlink*](https://example.com)\n\n",
        "*[linkem](https://example.com)*\n\n",
        "*pre [mid](https://example.com) post*\n\n",
        "*see https://example.com now*\n\n",
        "*em `code` and `src/lib.rs`*\n\n",
        "[*em `code`*](https://example.com)\n\n",
        "| Head |\n|---|\n| *cell* |\n\n",
        "**bold *inner* bold** and *outer **strong** outer*\n",
    );

    let styled = MarkdownStyle::neutral(true)
        .text(TEXT)
        .muted(MUTED)
        .link(LINK)
        .heading_color(HEADING)
        .strong_color(STRONG)
        .emphasis_color(EMPHASIS);
    let rt = render_doc(DOC, styled.clone(), Some(CODE_LINK));

    // b0: `# Heading *italic*` -> Heading in HEADING, italic in EMPHASIS.
    let b0 = by_key(&rt, "b0");
    assert!(glyph_count_in(&rt, b0.rect, HEADING) > 0);
    assert!(glyph_count_in(&rt, b0.rect, EMPHASIS) > 0, "emphasis inside heading paints in emphasis_color");

    // b1: `Plain *violet* words.` -> plain in TEXT, violet in EMPHASIS.
    let b1 = by_key(&rt, "b1");
    assert!(glyph_count_in(&rt, b1.rect, TEXT) > 0);
    assert!(glyph_count_in(&rt, b1.rect, EMPHASIS) > 0);

    // b2: `[*emlink*](https://example.com)` -> LINK only.
    let b2 = by_key(&rt, "b2");
    assert!(glyph_count_in(&rt, b2.rect, LINK) > 0);
    assert_eq!(glyph_count_in(&rt, b2.rect, EMPHASIS), 0);

    // b3: `*[linkem](https://example.com)*` -> LINK only.
    let b3 = by_key(&rt, "b3");
    assert!(glyph_count_in(&rt, b3.rect, LINK) > 0);
    assert_eq!(glyph_count_in(&rt, b3.rect, EMPHASIS), 0);

    // b4: `*pre [mid](https://example.com) post*` -> EMPHASIS + LINK.
    let b4 = by_key(&rt, "b4");
    assert!(glyph_count_in(&rt, b4.rect, EMPHASIS) > 0);
    assert!(glyph_count_in(&rt, b4.rect, LINK) > 0);

    // b5: `*see https://example.com now*` -> EMPHASIS + LINK.
    let b5 = by_key(&rt, "b5");
    assert!(glyph_count_in(&rt, b5.rect, EMPHASIS) > 0);
    assert!(glyph_count_in(&rt, b5.rect, LINK) > 0);

    // b6: `*em `code` and `src/lib.rs`*` -> default inline code inherits EMPHASIS, code_link keeps CODE_LINK.
    let b6 = by_key(&rt, "b6");
    assert!(glyph_count_in(&rt, b6.rect, EMPHASIS) > 0);
    assert!(glyph_count_in(&rt, b6.rect, CODE_LINK) > 0);

    // b7: `[*em `code`*](https://example.com)` -> LINK only.
    let b7 = by_key(&rt, "b7");
    assert!(glyph_count_in(&rt, b7.rect, LINK) > 0);
    assert_eq!(glyph_count_in(&rt, b7.rect, EMPHASIS), 0);

    // b8: table body cell `*cell*` paints in EMPHASIS.
    let b8 = by_key(&rt, "b8");
    assert!(glyph_count_in(&rt, b8.rect, EMPHASIS) > 0, "emphasis inside table cell paints in emphasis_color");

    // b9: nested strong/emphasis paints both STRONG and EMPHASIS glyphs.
    let b9 = by_key(&rt, "b9");
    assert!(glyph_count_in(&rt, b9.rect, STRONG) > 0);
    assert!(glyph_count_in(&rt, b9.rect, EMPHASIS) > 0);

    // With explicit inline_code_text(INLINE_CODE), inline code inside emphasis uses INLINE_CODE.
    let rt_code = render_doc(DOC, styled.inline_code_text(INLINE_CODE), Some(CODE_LINK));
    let b6_code = by_key(&rt_code, "b6");
    assert!(glyph_count_in(&rt_code, b6_code.rect, EMPHASIS) > 0);
    assert!(glyph_count_in(&rt_code, b6_code.rect, INLINE_CODE) > 0, "inline_code_text overrides emphasis_color on code span");
    assert!(glyph_count_in(&rt_code, b6_code.rect, CODE_LINK) > 0);
}

#[test]
fn list_bullet_color_and_list_number_color_override_centered_and_outside_markers_independently() {
    const DOC: &str = concat!(
        "- Outer bullet\n",
        "  - Nested bullet\n",
        "  1. Nested number\n\n",
        "1. Outer one\n",
        "2. Outer two\n",
    );

    // 1. Bullet colour only (centred): unordered bullets use BULLET, ordered numbers stay MUTED.
    let bullet_only = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED).list_bullet_color(BULLET);
    let rt_b = render_doc(DOC, bullet_only.clone(), None);
    let bullets_b: Vec<_> = rt_b.elements().into_iter().filter(|e| e.text.as_deref() == Some("•")).collect();
    assert_eq!(bullets_b.len(), 2);
    for b in &bullets_b {
        assert_eq!(b.text_color, Some(BULLET));
        assert!(glyph_count_in(&rt_b, b.rect, BULLET) > 0);
    }
    let nums_b: Vec<_> = rt_b.elements().into_iter().filter(|e| e.role == "list-marker").collect();
    assert_eq!(nums_b.len(), 3);
    for n in &nums_b {
        assert_eq!(n.text_color, Some(MUTED), "list_bullet_color must not affect ordered numbers");
    }

    // 2. Number colour only (centred): ordered numbers use NUMBER, unordered bullets stay MUTED.
    let num_only = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED).list_number_color(NUMBER);
    let rt_n = render_doc(DOC, num_only, None);
    let bullets_n: Vec<_> = rt_n.elements().into_iter().filter(|e| e.text.as_deref() == Some("•")).collect();
    assert_eq!(bullets_n.len(), 2);
    for b in &bullets_n {
        assert_eq!(b.text_color, Some(MUTED), "list_number_color must not affect unordered bullets");
    }
    let nums_n: Vec<_> = rt_n.elements().into_iter().filter(|e| e.role == "list-marker").collect();
    assert_eq!(nums_n.len(), 3);
    for n in &nums_n {
        assert_eq!(n.text_color, Some(NUMBER));
        assert!(glyph_count_in(&rt_n, n.rect, NUMBER) > 0);
    }

    // 3. Both colours with list_markers_outside(true): outside discs fill with BULLET, numbers paint NUMBER.
    let outside_both = bullet_only.list_number_color(NUMBER).list_markers_outside(true);
    let rt_o = render_doc(DOC, outside_both, None);
    let ul = by_key(&rt_o, "b0");
    assert_eq!(rect_count_in(&rt_o, ul.rect, BULLET), 2, "both outer and nested outside bullet discs fill with BULLET");
    assert_eq!(rect_count_in(&rt_o, ul.rect, MUTED), 0);
    let nums_o: Vec<_> = rt_o.elements().into_iter().filter(|e| e.role == "list-marker").collect();
    assert_eq!(nums_o.len(), 3);
    for n in &nums_o {
        assert_eq!(n.text_color, Some(NUMBER));
        assert!(glyph_count_in(&rt_o, n.rect, NUMBER) > 0);
    }
}

#[test]
fn toggling_emphasis_and_list_marker_colors_updates_painted_output() {
    struct State {
        em: Option<Color>,
        bullet: Option<Color>,
        number: Option<Color>,
    }
    let mut rt = Runtime::new(
        State { em: None, bullet: None, number: None },
        |s: &State, _: &mut Cx<State>| {
            let mut st = MarkdownStyle::neutral(true).text(TEXT).muted(MUTED).list_markers_outside(true);
            if let Some(c) = s.em {
                st = st.emphasis_color(c);
            }
            if let Some(c) = s.bullet {
                st = st.list_bullet_color(c);
            }
            if let Some(c) = s.number {
                st = st.list_number_color(c);
            }
            col().w(480.0).child(Markdown::new("Body *em*.\n\n- item\n\n1. step\n").render(&st).key("md"))
        },
        (480.0, 320.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    assert!(!rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, EMPHASIS)));
    assert!(!rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_RECT && close_color(i.fill, BULLET)));
    assert!(!rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, NUMBER)));

    rt.update(|s, tx| {
        tx.instant();
        s.em = Some(EMPHASIS);
        s.bullet = Some(BULLET);
        s.number = Some(NUMBER);
    });
    rt.frame(1.0 / 60.0);
    assert!(rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, EMPHASIS)));
    assert!(rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_RECT && close_color(i.fill, BULLET)));
    assert!(rt.instances.iter().any(|i| i.params[1] == rune::render::KIND_GLYPH && close_color(i.fill, NUMBER)));
}
