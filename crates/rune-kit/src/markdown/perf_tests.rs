//! Regression and scaling tests for Markdown linear parsing, link-span merging, block-key
//! resolution, tabbed code highlight shifting, and outside-list spacing.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune::{Env, LinkPaint, Runtime, col};

use super::parser::{
    BREAK_CLOSE, CLOSE, LINK_CLOSE, backward_scan_steps, parse_doc, reset_backward_scan_steps,
};
use super::*;

#[test]
fn backward_code_pad_scan_is_linear_at_100k_and_preserves_nested_cjk_breaks() {
    let n = 100_000;
    let src = "**a** ".repeat(n);
    reset_backward_scan_steps();
    let (blocks, ..) = parse_doc(&src, true);
    let steps = backward_scan_steps();
    assert_eq!(blocks.len(), 1);
    assert!(
        steps <= 4 * n,
        "backward span scan must stay O(n): got {steps} steps for n={n} (cap {})",
        4 * n
    );

    // Neighbouring cases: plain and outer-formatted inline code before CJK / em-dash extend the
    // closing `CodePad` with `\u{200b}` (`BREAK_CLOSE`), while inline code inside a link keeps
    // `LINK_CLOSE`, and a link opened right after `CLOSE` shifts its start past `\u{200b}`.
    for md in ["`code`漢字", "**`code`**（漢字）", "**`code`**—tail", "*`code`*—tail"] {
        let (b, ..) = parse_doc(md, true);
        let Block::Para(inl) = &b[0] else { panic!("expected para for {md}") };
        let close_pads: Vec<&str> = inl
            .spans
            .iter()
            .filter(|s| s.2 == Style::CodePad)
            .map(|s| &inl.text[s.0..s.1])
            .collect();
        assert_eq!(close_pads.len(), 2, "{md}: {close_pads:?}");
        assert_eq!(close_pads[1], BREAK_CLOSE, "{md} must extend closing CodePad to BREAK_CLOSE");
    }

    let (plain_ascii, ..) = parse_doc("**`code`** plain", true);
    let Block::Para(inl_ascii) = &plain_ascii[0] else { panic!() };
    let ascii_pads: Vec<&str> = inl_ascii
        .spans
        .iter()
        .filter(|s| s.2 == Style::CodePad)
        .map(|s| &inl_ascii.text[s.0..s.1])
        .collect();
    assert_eq!(ascii_pads[1], CLOSE, "space after code needs no zero-width break");

    let (in_link, ..) = parse_doc("[`code`](https://example.com)漢字", true);
    let Block::Para(inl_link) = &in_link[0] else { panic!() };
    let link_pads: Vec<&str> = inl_link
        .spans
        .iter()
        .filter(|s| s.2 == Style::CodePad)
        .map(|s| &inl_link.text[s.0..s.1])
        .collect();
    assert_eq!(link_pads[1], LINK_CLOSE, "code inside a link keeps LINK_CLOSE");

    let (before_link, ..) = parse_doc("*outer **`code`**[漢字](https://example.com)*", true);
    let Block::Para(inl_bl) = &before_link[0] else { panic!() };
    assert_eq!(inl_bl.links.len(), 1);
    let (la, lb, _) = inl_bl.links[0];
    assert_eq!(&inl_bl.text[la..lb], "漢字", "link opened after CLOSE starts after \u{200b}");
}

#[test]
fn five_thousand_links_in_one_paragraph_merge_spans_linearly_and_keep_precedence() {
    let n = 5_000;
    let mut src = String::with_capacity(n * 36);
    for i in 0..n {
        if i % 5 == 0 {
            src.push_str(&format!("**[link-{i}](https://example.com/{i})** "));
        } else if i % 5 == 1 {
            src.push_str(&format!("[**bold-{i}** *em*](https://example.com/{i}) "));
        } else if i % 5 == 2 {
            src.push_str(&format!("https://example.com/auto-{i} "));
        } else if i % 5 == 3 {
            src.push_str(&format!("`path_{i}.rs` "));
        } else {
            src.push_str(&format!("[plain-{i}](https://example.com/{i}) "));
        }
    }

    let strong_ink = Color { r: 0.9, g: 0.7, b: 0.2, a: 1.0 };
    let code_link_ink = Color { r: 0.2, g: 0.8, b: 0.5, a: 1.0 };
    let custom_link_ink = Color { r: 0.3, g: 0.6, b: 1.0, a: 1.0 };
    let style = MarkdownStyle::neutral(true).strong_color(strong_ink);

    let (blocks, sources, tasks, ..) = doc_cached(&src);
    let Block::Para(inl) = &blocks[0] else { panic!("expected single paragraph") };
    let cl: CodeLink = (
        Rc::new(|code: &str| code.ends_with(".rs").then(|| format!("file:{code}"))),
        code_link_ink,
    );
    let look: LinkLook = Rc::new(move |url: &str| {
        url.contains("/1").then(|| (Span::new(0, 0).color(custom_link_ink).weight(500.0), LinkPaint::new()))
    });
    let r = Renderer {
        s: style.clone(),
        highlights: Vec::new(),
        reveal: -1.0,
        streaming: false,
        on_link: None,
        on_link_secondary: None,
        on_link_hover: None,
        link_menu: true,
        link_look: Some(look),
        link_help: None,
        on_task: None,
        tasks_read_only: false,
        link_ring: None,
        code_link: Some(cl),
        selectable: false,
        scroll_wide: false,
        wrap_anywhere: false,
        hard_breaks: false,
        tentative: None,
        highlighter: Highlighter::builtin(),
        sources,
        next_source: Cell::new(0),
        next_diff: Cell::new(0),
        tasks,
        next_task: Cell::new(0),
        current_block_key: RefCell::new("b0".into()),
        #[cfg(feature = "mermaid")]
        diagram_frame: None,
        code_frame: None,
        diff_frame: None,
        quote_frame: None,
        link_favicon: None,
        emoji: None,
        images: None,
        on_image: None,
        missing_image: MissingImage::Glyph,
        trailing_last_line: RefCell::new(None),
        flow: Cell::default(),
    };

    let spans = r.spans(inl, style.body);
    assert!(spans.len() >= n, "expected at least {n} spans, got {}", spans.len());

    // Verify inner strong inside `[**bold-1** *em*](https://example.com/1)` sits AFTER its link
    // span so strong's weight (default > 500) wins over the link's custom 500 weight, while keeping
    // the link's custom ink.
    let target = "bold-1";
    let t_start = inl.text.find(target).unwrap() as u32;
    let t_end = t_start + target.len() as u32;
    let link_pos = spans
        .iter()
        .position(|sp| sp.start <= t_start && t_end <= sp.end && sp.color == Some(custom_link_ink))
        .unwrap();
    let strong_pos = spans
        .iter()
        .position(|sp| sp.start == t_start && sp.end == t_end && sp.weight == Some(style.strong_weight))
        .unwrap();
    assert!(link_pos < strong_pos, "link span must precede nested strong span: {link_pos} vs {strong_pos}");

    // Plain disjoint links keep strictly non-overlapping byte order (`disjoint_spans`).
    let mut plain_links = String::with_capacity(n * 28);
    for i in 0..n {
        plain_links.push_str(&format!("[w{i}](https://example.com/{i}) "));
    }
    let (pblocks, psources, ptasks, ..) = doc_cached(&plain_links);
    let Block::Para(pinl) = &pblocks[0] else { panic!() };
    let r_plain = Renderer {
        s: MarkdownStyle::neutral(true),
        sources: psources,
        tasks: ptasks,
        link_look: None,
        code_link: None,
        ..r
    };
    let pspans = r_plain.spans(pinl, style.body);
    assert_eq!(pspans.len(), n);
    assert!(
        pspans.windows(2).all(|w| w[0].start < w[0].end && w[0].end <= w[1].start),
        "disjoint links must emit sorted non-overlapping spans"
    );
}

#[test]
fn block_keys_first_offset_wins_and_five_thousand_adversarial_keys_resolve_linearly() {
    // Duplicate source offsets keep the first caller key; forward-colliding `b{i}` keys never
    // get stolen by earlier fallback blocks.
    let src = "Alpha\n\nBeta\n\nGamma\n\nDelta";
    let beta_at = src.find("Beta").unwrap();
    let gamma_at = src.find("Gamma").unwrap();
    let mut rt = Runtime::new(
        (src, beta_at, gamma_at),
        |&(src, beta_at, gamma_at), _| {
            col().w(320.0).child(
                Markdown::new(src)
                    .block_keys([
                        (0, ""),
                        (beta_at, "b0"),
                        (beta_at, "second-ignored"),
                        (gamma_at, "b0"),
                    ])
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (320.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let top_keys: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| !e.exiting && e.path.contains("/md/") && e.path.matches('/').count() == 2)
        .filter_map(|e| e.key)
        .collect();
    assert_eq!(top_keys, ["b1", "b0", "b2", "b3"]);

    // 5,000 blocks where the first half are empty fallbacks and the second half claim `b0..b2499`.
    let count = 5_000usize;
    let keys: Vec<String> = (0..count)
        .map(|i| if i < count / 2 { String::new() } else { format!("b{}", i - count / 2) })
        .collect();
    let resolved = rendered_keys(count, &keys);
    assert_eq!(resolved.len(), count);
    assert_eq!(resolved[0], format!("b{}", count / 2));
    assert_eq!(resolved[count / 2 - 1], format!("b{}", count - 1));
    assert_eq!(resolved[count / 2], "b0");
    assert_eq!(resolved[count - 1], format!("b{}", count / 2 - 1));
}

#[test]
fn tabbed_non_mono_code_shifts_highlights_without_losing_keys_or_styles() {
    let src = "```text\n\talpha\tbeta\n```";
    let a_at = src.find("alpha").unwrap();
    let b_at = src.find("beta").unwrap();
    let ring_c = Color { r: 1.0, g: 0.5, b: 0.0, a: 1.0 };
    let mut style = MarkdownStyle::neutral(true);
    style.code_block.family = Family::Sans;

    let mut rt = Runtime::new(
        (src, a_at, b_at, ring_c, style),
        |(src, a_at, b_at, ring_c, style), _| {
            col().w(400.0).child(
                Markdown::new(*src)
                    .highlights([
                        (*a_at..*a_at + 5, Highlight::new().key("hl-alpha").ring(*ring_c, 1.5)),
                        (*b_at..*b_at + 4, Highlight::new().key("hl-beta").current_match(true)),
                    ])
                    .render(style),
            )
        },
        (400.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let marks: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.role == "mark")
        .map(|e| (e.key.unwrap_or_default(), e.label.unwrap_or_default()))
        .collect();
    assert_eq!(
        marks,
        vec![
            ("hl-alpha".to_owned(), "alpha".to_owned()),
            ("hl-beta".to_owned(), "beta".to_owned()),
        ]
    );
}
