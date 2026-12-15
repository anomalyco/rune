//! Tests that Markdown inline code spans in paragraphs, headings, lists, block quotes, and table
//! cells isolate from prose OpenType features while honouring explicit `code_block_font` features.

use rune::text::parley::PositionedLayoutItem;
use rune::text::{Ink, RichLayoutOptions, TextSystem};
use rune::{Cx, Env, PaintCommand, Runtime};

use super::*;

const INTER: &[u8] = include_bytes!("../../../rune/assets/Inter-Regular.ttf");
const PLEX: &[u8] = include_bytes!("../../../rune/assets/IBMPlexMono-Regular.ttf");

fn glyph_ids_in(layout: &rune::text::parley::Layout<Ink>, range: Range<usize>) -> Vec<u32> {
    let mut ids = Vec::new();
    for line in layout.lines() {
        for item in line.items() {
            let PositionedLayoutItem::GlyphRun(gr) = item else { continue };
            let run = gr.run();
            let r = run.text_range();
            if r.start < range.end && range.start < r.end {
                for cluster in run.visual_clusters() {
                    let cr = cluster.text_range();
                    if cr.start >= range.start && cr.end <= range.end {
                        ids.extend(cluster.glyphs().map(|g| g.id));
                    }
                }
            }
        }
    }
    ids
}

fn shape_inline(
    ts: &mut TextSystem,
    renderer: &Renderer<'_>,
    inl: &Inline,
    font: TextStyle,
) -> (String, Rc<rune::text::parley::Layout<Ink>>) {
    let (resolved, code_ranges) = renderer.resolve_links_with_code(inl);
    let shortcuts = renderer.shortcut_hits(&resolved);
    let link_pills = renderer.resolve_link_pills(&resolved);
    let (spans, span_styles) =
        renderer.spans_resolved_with_shortcuts(&resolved, &code_ranges, &shortcuts, &link_pills, font);
    let layout = ts.layout_rich_styled(
        &resolved.text,
        &spans,
        &span_styles,
        font,
        1.0,
        None,
        RichLayoutOptions::default(),
    );
    (resolved.text.clone(), layout)
}

fn collect_inlines<'a>(
    blocks: &'a [Block],
    r: &Renderer<'_>,
    s: &MarkdownStyle,
    out: &mut Vec<(&'static str, &'a Inline, TextStyle)>,
) {
    for b in blocks {
        match b {
            Block::Heading(lvl, inl) => {
                out.push(("heading", inl, s.headings[(*lvl as usize).clamp(1, 4) - 1]));
            }
            Block::Para(inl) => out.push(("para", inl, s.body)),
            Block::List { items, .. } => {
                for item in items {
                    collect_inlines(item, r, s, out);
                }
            }
            Block::Quote(inner) => collect_inlines(inner, r, s, out),
            Block::Table(t) => {
                for cell in &t.head {
                    out.push(("table_head", cell, r.head_font()));
                }
                for row in &t.rows {
                    for cell in row {
                        out.push(("table_cell", cell, r.body_font()));
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn markdown_inline_code_isolates_prose_features_across_blocks_and_tables() {
    let _fonts = rune::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    const DOC: &str = concat!(
        "# Head l `head_code_0`\n\n",
        "Para l `para_code_0` tail\n\n",
        "- List l `list_code_0`\n\n",
        "> Quote l `quote_code_0`\n\n",
        "| Col l `th_code_0` |\n",
        "|---|\n",
        "| Cell l `td_code_0` |\n\n",
        "```\nfence_code_0\n```\n",
    );

    // 1. Frame snapshot check: prose runs carry `'cv05' 1`, while inline code runs across
    //    heading, paragraph, list, quote, table header, and table cell report `Family::Mono`
    //    with empty `features` (matching fenced code).
    let cv05_body = TextStyle::new(14.0, 400.0).lh(22.0).features("'cv05' 1");
    let cv05_head = TextStyle::new(18.0, 600.0).lh(24.0).features("'cv05' 1");
    let cv05_table = TextStyle::new(13.0, 400.0).lh(18.0).features("'cv05' 1");
    let mono_block = TextStyle::new(13.0, 400.0).mono().lh(20.0);
    let snap_style = MarkdownStyle::neutral(true)
        .body_font(cv05_body)
        .heading_font(1, cv05_head)
        .table_font(cv05_table)
        .code_block_font(mono_block);

    fn view(st: &MarkdownStyle, _: &mut Cx<MarkdownStyle>) -> El {
        col().w(640.0).child(Markdown::new(DOC).render(st).key("md"))
    }

    let ts_rt = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let mut rt = Runtime::with_text(snap_style, view, (640.0, 900.0), Env::new(true, 1.0), ts_rt);
    let out = rt.frame_snapshot(0.0);
    let text_runs: Vec<_> = out
        .snapshot
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Text(run) => Some(run),
            _ => None,
        })
        .collect();

    for token in [
        "head_code_0",
        "para_code_0",
        "list_code_0",
        "quote_code_0",
        "th_code_0",
        "td_code_0",
        "fence_code_0",
    ] {
        let run = text_runs
            .iter()
            .find(|r| r.display[r.bytes.clone()].contains(token))
            .unwrap_or_else(|| panic!("missing snapshot run for {token:?}"));
        assert_eq!(run.style.family, Family::Mono, "{token} must render in Family::Mono");
        assert!(
            run.style.features.is_empty(),
            "{token} must not inherit prose OpenType features, got {:?}",
            run.style.features,
        );
    }
    for prose in ["Head l", "Para l", "List l", "Quote l", "Col l", "Cell l"] {
        let run = text_runs
            .iter()
            .find(|r| r.display[r.bytes.clone()].contains(prose))
            .unwrap_or_else(|| panic!("missing snapshot run for {prose:?}"));
        assert_eq!(run.style.family, Family::Sans, "{prose} must stay Family::Sans");
        assert!(
            run.style.features.contains("cv05"),
            "{prose} must retain prose cv05 feature, got {:?}",
            run.style.features,
        );
    }

    // 2. Shaped HarfBuzz glyph ID check using `'ss04' 1` (changes `l` in Inter and `0` in IBM
    //    Plex Mono): every block's prose `l` takes Inter's `ss04=1` glyph while its inline code
    //    `0` keeps IBM Plex Mono's default `0` glyph (matching a fenced code block).
    let ss04_body = TextStyle::new(14.0, 400.0).lh(22.0).features("'ss04' 1");
    let ss04_head = TextStyle::new(18.0, 600.0).lh(24.0).features("'ss04' 1");
    let ss04_table = TextStyle::new(13.0, 400.0).lh(18.0).features("'ss04' 1");
    let style = MarkdownStyle::neutral(true)
        .body_font(ss04_body)
        .heading_font(1, ss04_head)
        .table_font(ss04_table)
        .code_block_font(mono_block);

    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let inter_plain_l = glyph_ids_in(&ts.layout_rich("l", &[], TextStyle::new(14.0, 400.0), 1.0, None), 0..1);
    let inter_ss04_l = glyph_ids_in(&ts.layout_rich("l", &[], ss04_body, 1.0, None), 0..1);
    let plex_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], mono_block, 1.0, None), 0..1);
    let plex_ss04_0 = glyph_ids_in(&ts.layout_rich("0", &[], mono_block.features("'ss04' 1"), 1.0, None), 0..1);
    assert_ne!(inter_plain_l, inter_ss04_l);
    assert_ne!(plex_plain_0, plex_ss04_0);

    let (blocks, sources, tasks, _, _) = doc_cached(DOC);
    let cfg = Markdown::new(DOC);
    let renderer = test_renderer(&cfg, &style, sources, tasks);
    let mut inlines = Vec::new();
    collect_inlines(&blocks, &renderer, &style, &mut inlines);
    assert_eq!(inlines.len(), 6, "expected heading, para, list, quote, table_head, table_cell");

    for (label, inl, font) in inlines {
        let (shown, layout) = shape_inline(&mut ts, &renderer, inl, font);
        let prose_l = shown.find(" l ").expect("prose ' l '");
        let code_0 = shown.find("_0").expect("code '_0'") + 1;
        assert_eq!(
            glyph_ids_in(&layout, prose_l + 1..prose_l + 2),
            inter_ss04_l,
            "{label} prose 'l' must keep ss04=1",
        );
        assert_eq!(
            glyph_ids_in(&layout, code_0..code_0 + 1),
            plex_plain_0,
            "{label} inline code '0' must not inherit prose ss04=1",
        );
    }
}

#[test]
fn markdown_inline_code_applies_explicit_code_block_features_without_leaking_prose_features() {
    let _fonts = rune::text::with_fonts(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));

    const DOC: &str = concat!(
        "# Head 3 `a0`\n\n",
        "Para 3 `a0` tail\n\n",
        "- List 3 `a0`\n\n",
        "> Quote 3 `a0`\n\n",
        "| Col 3 `a0` |\n",
        "|---|\n",
        "| Cell 3 `a0` |\n",
    );

    let ss01_body = TextStyle::new(14.0, 400.0).lh(22.0).features("'ss01' 1");
    let ss01_head = TextStyle::new(18.0, 600.0).lh(24.0).features("'ss01' 1");
    let ss01_table = TextStyle::new(13.0, 400.0).lh(18.0).features("'ss01' 1");
    let mono_plain = TextStyle::new(13.0, 400.0).mono().lh(20.0);
    let mono_zero = mono_plain.features("'zero' 1");

    let base_style = MarkdownStyle::neutral(true)
        .body_font(ss01_body)
        .heading_font(1, ss01_head)
        .table_font(ss01_table)
        .code_block_font(mono_plain);
    let zero_style = base_style.clone().code_block_font(mono_zero);
    assert_ne!(hash_of(&base_style), hash_of(&zero_style), "code_block features must affect style hash");

    let mut ts = TextSystem::new(&[INTER, PLEX], ("Inter", "IBM Plex Mono"));
    let inter_ss01_3 = glyph_ids_in(&ts.layout_rich("3", &[], ss01_body, 1.0, None), 0..1);
    let inter_tnum_3 = glyph_ids_in(&ts.layout_rich("3", &[], ss01_table.features("'tnum' 1"), 1.0, None), 0..1);
    let inter_ss01_tnum_3 =
        glyph_ids_in(&ts.layout_rich("3", &[], ss01_table.features("'ss01' 1, 'tnum' 1"), 1.0, None), 0..1);
    assert_ne!(inter_tnum_3, inter_ss01_tnum_3, "Inter '3' must distinguish ss01=1 under tnum=1");
    let plex_plain_a = glyph_ids_in(&ts.layout_rich("a", &[], mono_plain, 1.0, None), 0..1);
    let plex_ss01_a = glyph_ids_in(&ts.layout_rich("a", &[], mono_plain.features("'ss01' 1"), 1.0, None), 0..1);
    let plex_plain_0 = glyph_ids_in(&ts.layout_rich("0", &[], mono_plain, 1.0, None), 0..1);
    let plex_zero_0 = glyph_ids_in(&ts.layout_rich("0", &[], mono_zero, 1.0, None), 0..1);
    assert_ne!(plex_plain_a, plex_ss01_a);
    assert_ne!(plex_plain_0, plex_zero_0);

    let (blocks, sources, tasks, _, _) = doc_cached(DOC);
    let cfg = Markdown::new(DOC);
    let renderer = test_renderer(&cfg, &zero_style, sources, tasks);
    let mut inlines = Vec::new();
    collect_inlines(&blocks, &renderer, &zero_style, &mut inlines);
    assert_eq!(inlines.len(), 6);

    for (label, inl, font) in inlines {
        let (shown, layout) = shape_inline(&mut ts, &renderer, inl, font);
        let prose_3 = shown.find(" 3 ").expect("prose ' 3 '") + 1;
        let code_a0 = shown.find("a0").expect("code 'a0'");
        let expected_3 = if label.starts_with("table") { &inter_ss01_tnum_3 } else { &inter_ss01_3 };
        assert_eq!(&glyph_ids_in(&layout, prose_3..prose_3 + 1), expected_3, "{label} prose '3' keeps ss01=1");
        assert_eq!(glyph_ids_in(&layout, code_a0..code_a0 + 1), plex_plain_a, "{label} inline code 'a' must not inherit prose ss01=1");
        assert_eq!(glyph_ids_in(&layout, code_a0 + 1..code_a0 + 2), plex_zero_0, "{label} inline code '0' must apply code_block zero=1");
    }
}
