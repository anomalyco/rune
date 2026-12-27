//! `Markdown::justify` and `Markdown::reveal_lines`.

use rune::{Cx, Env, Runtime, col};

use super::render::{ParaJustify, capture_para_justifies, tail_para_closed};
use super::*;

pub(super) fn capture_frame<S: 'static>(rt: &mut Runtime<S>, dt: f64) -> (bool, Vec<(String, ParaJustify)>) {
    let before = rt.stats.commits;
    let (_, log) = capture_para_justifies(|| rt.frame(dt));
    (rt.stats.commits > before, log)
}

const PARA: &str = "Locking lines while text streams in loses most of total-fit's advantage. Justification needs the whole paragraph, so finished text sets each paragraph with total-fit, and streaming text holds each paragraph until it ends, then reveals it line by line in its final positions.";

const SETTLED_PARA: &str = "Earlier paragraphs already settled before the live tail began. Their line breaks come from the global total-fit solver and stay cached across subsequent streamed token appends.";

fn height(src: String, justify: bool, reveal: Option<f32>) -> f32 {
    struct State {
        src: String,
        justify: bool,
        reveal: Option<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w(320.0).child(Markdown::new(s.src.clone()).justify(s.justify).reveal_lines(s.reveal).render(&MarkdownStyle::neutral(true)).key("md"))
    }
    let mut rt = Runtime::new(State { src, justify, reveal }, view, (360.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some("md")).expect("markdown").rect[3]
}

fn last_inline_map(map: &BlockMap) -> Option<&SpanMap> {
    match map {
        BlockMap::Inline(m) => Some(m),
        BlockMap::Quote(inner, _) => inner.last().and_then(last_inline_map),
        BlockMap::List(items) => items.last().and_then(|item| item.last()).and_then(last_inline_map),
        _ => None,
    }
}

fn render_justifies(md: Markdown, style: &MarkdownStyle) -> Vec<(String, ParaJustify)> {
    let (el, log) = capture_para_justifies(|| md.render(style));
    drop(el);
    log
}

fn word_prefixes(s: &str) -> Vec<&str> {
    let mut out = Vec::new();
    for (i, b) in s.bytes().enumerate() {
        if b == b' ' && i > 0 {
            out.push(&s[..i]);
        }
    }
    out.push(s);
    out
}

struct StreamState {
    src: String,
    width: f32,
    streaming: bool,
    justify: bool,
    reveal: Option<f32>,
}

fn stream_view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
    let style = MarkdownStyle::neutral(true);
    col().w(s.width).child(
        Markdown::new(s.src.as_str())
            .key("md")
            .streaming(s.streaming)
            .justify(s.justify)
            .reveal_lines(s.reveal)
            .render(&style),
    )
}

fn strip_isolates(s: &str) -> String {
    s.chars().filter(|c| !('\u{2066}'..='\u{2069}').contains(c)).collect()
}

fn text_line_starts<S: 'static>(rt: &Runtime<S>, expected_text: &str, line_px: f32) -> (Vec<usize>, f32) {
    let expected_plain = strip_isolates(expected_text);
    let Some(info) = rt.elements().into_iter().find(|e| {
        !e.exiting
            && e.text
                .as_deref()
                .is_some_and(|t| t == expected_text || strip_isolates(t) == expected_plain)
    }) else {
        panic!("missing text element for {expected_text:?}");
    };
    let actual_text = info.text.as_deref().unwrap_or("");
    let n = (info.rect[3] / line_px).round().max(1.0) as usize;
    let mut starts = Vec::with_capacity(n);
    for k in 0..n {
        let y = info.rect[1] + (k as f32 + 0.5) * line_px;
        let Some(at) = rt.text_offset_at(&info.path, info.rect[0], y) else {
            panic!("missing text_offset_at on line {k} of {:?}", info.path);
        };
        let at = actual_text.floor_char_boundary(at.min(actual_text.len()));
        starts.push(strip_isolates(&actual_text[..at]).len());
    }
    (starts, info.rect[3])
}

fn layout_once(src: &str, expected_text: &str, width: f32, streaming: bool, justify: bool, reveal: Option<f32>) -> (Vec<usize>, f32) {
    let line_px = MarkdownStyle::neutral(true).body.line_px();
    let mut rt = Runtime::new(
        StreamState { src: src.to_owned(), width, streaming, justify, reveal },
        stream_view,
        (width + 40.0, 2000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    text_line_starts(&rt, expected_text, line_px)
}

#[test]
fn atoms_keep_inline_code_with_its_padding_and_links_whole() {
    let blocks = parse_doc_with("Run `bun run check` and read [the docs](https://example.com) first.", Dialect::default()).0;
    let [Block::Para(inl)] = blocks.as_slice() else { panic!("{blocks:?}") };
    let atoms = super::render::atoms_of(inl);
    assert_eq!(atoms.len(), 2, "{atoms:?} in {:?}", inl.text);
    assert!(inl.text[atoms[0].clone()].contains("bun run check"));
    assert_eq!(&inl.text[atoms[1].clone()], "the docs");
}

#[test]
fn justified_prose_renders_every_kind_of_block() {
    let src = format!("# A heading that is long enough to wrap onto a second line here\n\n{PARA}\n\n- {PARA}\n- short item\n\n> {PARA} With `code` in it.\n\n```\nlet x = 1;\n```\n\nOne line.");
    let ragged = height(src.clone(), false, None);
    let justified = height(src, true, None);
    // Total fit may set a paragraph a line shorter, never longer than greedy plus a line.
    assert!((justified - ragged).abs() <= 3.0 * 22.4 + 0.5, "ragged {ragged}, justified {justified}");
}

#[test]
fn reveal_lines_shows_the_last_paragraphs_first_lines_and_grows_with_them() {
    let src = format!("Intro.\n\n{PARA}");
    let full = height(src.clone(), true, None);
    let line = MarkdownStyle::neutral(true).body.line_px();
    let one = height(src.clone(), true, Some(1.0));
    let two = height(src.clone(), true, Some(2.0));
    let half = height(src.clone(), true, Some(1.5));
    assert!((two - one - line).abs() < 0.5, "a line more shows a line taller: {one} {two} ({line})");
    assert!(half > one && half < two, "a fraction shows part of the next line: {one} {half} {two}");
    assert_eq!(height(src, true, Some(100.0)), full, "more lines than it has shows it all");
}

#[test]
fn tail_para_closed_distinguishes_open_continuations_from_blank_lines() {
    let open_cases = [
        ("Hello world", false),
        ("Hello world\n", false),
        ("Hello world\n   ", false),
        ("Hello world\\\n", false),
        ("Hello world  \n", false),
        ("Hello *world", false),
        ("Hello *world*", false),
        ("Hello `code`", false),
        ("Hello **", false),
        ("Hello world\n| a", false),
        ("Hello world\n| a |\n", false),
        ("- Hello world\n", false),
        ("> Hello world\n", true),
        ("> Hello world\n>", true),
    ];
    for (src, quoted) in open_cases {
        let maps = parse_streaming_with(src, Dialect::default()).5;
        let map = maps.last().and_then(last_inline_map);
        assert!(!tail_para_closed(src, map, quoted), "expected open tail for {src:?} (quoted={quoted})");
    }

    let closed_cases = [
        ("Hello world\n\n", false),
        ("Hello world\r\n\r\n", false),
        ("Hello world\n  \t \n", false),
        ("Hello world\n\n   ", false),
        ("Hello *world*\n\n", false),
        ("Hello `code`\n\n", false),
        ("Hello [docs](https://example.com)\n\n", false),
        ("Hello world\\\n\n", false),
        ("Hello world\n\n| a", false),
        ("Hello world\n\n| a |\n", false),
        ("Hello world\n\n**", false),
        ("- Hello world\n\n", false),
        ("- Hello world\n\n  ", false),
        ("> Hello world\n>\n", true),
        ("> Hello world\n>   \r\n", true),
        ("> Hello world\n\n", true),
    ];
    for (src, quoted) in closed_cases {
        let maps = parse_streaming_with(src, Dialect::default()).5;
        let map = maps.last().and_then(last_inline_map);
        assert!(tail_para_closed(src, map, quoted), "expected closed tail for {src:?} (quoted={quoted})");
    }

    let synthetic = SpanMap::from_ranges(vec![(0..11, 0..11)]);
    assert!(!tail_para_closed("Hello world\n>\n", Some(&synthetic), false));
    assert!(!tail_para_closed("Hello world\n\n", None, false));
    assert!(!tail_para_closed("Hello world\n\n", Some(&SpanMap::default()), false));
    assert!(!tail_para_closed("hi", Some(&SpanMap::from_ranges(vec![(0..99, 0..2)])), false));
    assert!(!tail_para_closed("é\n\n", Some(&SpanMap::from_ranges(vec![(0..1, 0..1)])), false));
}

#[test]
fn streaming_justify_dispatches_greedy_only_on_active_open_tail() {
    let style = MarkdownStyle::neutral(true);

    // Default unjustified streaming stays ragged everywhere.
    let ragged = render_justifies(
        Markdown::new("Unjust settled one two.\n\nUnjust live three four").streaming(true),
        &style,
    );
    assert_eq!(
        ragged,
        vec![
            ("Unjust settled one two.".to_owned(), ParaJustify::Ragged),
            ("Unjust live three four".to_owned(), ParaJustify::Ragged),
        ]
    );

    // Static justified document keeps total-fit on eligible prose and ragged on headings/single-word/code-quotes.
    let static_log = render_justifies(
        Markdown::new("# Static heading words\n\nStatic body words\n\nSolo\n\n> Plain quote words\n\n> Quote with `x` code")
            .justify(true),
        &style,
    );
    assert_eq!(static_log[0].1, ParaJustify::Ragged);
    assert_eq!(static_log[1].1, ParaJustify::TotalFit);
    assert_eq!(static_log[2].1, ParaJustify::Ragged);
    assert_eq!(static_log[3].1, ParaJustify::TotalFit);
    assert_eq!(static_log[4].1, ParaJustify::Ragged);

    // Streaming justified document: settled block uses total-fit, open tail uses greedy.
    let split = render_justifies(
        Markdown::new("Guard settled alpha beta.\n\nGuard open gamma delta")
            .streaming(true)
            .justify(true),
        &style,
    );
    assert_eq!(
        split,
        vec![
            ("Guard settled alpha beta.".to_owned(), ParaJustify::TotalFit),
            ("Guard open gamma delta".to_owned(), ParaJustify::Greedy),
        ]
    );

    // Single trailing newline keeps greedy; blank line closes the tail into total-fit.
    let soft = render_justifies(
        Markdown::new("Guard soft newline alpha beta\n").streaming(true).justify(true),
        &style,
    );
    assert_eq!(soft, vec![("Guard soft newline alpha beta".to_owned(), ParaJustify::Greedy)]);

    let blank = render_justifies(
        Markdown::new("Guard blank line alpha beta\n\n").streaming(true).justify(true),
        &style,
    );
    assert_eq!(blank, vec![("Guard blank line alpha beta".to_owned(), ParaJustify::TotalFit)]);

    // List items and block quotes guard only the deepest active tail paragraph.
    let list_log = render_justifies(
        Markdown::new("- Guard list settled alpha beta\n- Guard list open gamma delta")
            .streaming(true)
            .justify(true),
        &style,
    );
    assert_eq!(
        list_log,
        vec![
            ("Guard list settled alpha beta".to_owned(), ParaJustify::TotalFit),
            ("Guard list open gamma delta".to_owned(), ParaJustify::Greedy),
        ]
    );
    let list_closed = render_justifies(
        Markdown::new("- Guard list closed alpha beta\n\n").streaming(true).justify(true),
        &style,
    );
    assert_eq!(list_closed, vec![("Guard list closed alpha beta".to_owned(), ParaJustify::TotalFit)]);

    let quote_log = render_justifies(
        Markdown::new("> Guard quote settled alpha beta\n>\n> Guard quote open gamma delta")
            .streaming(true)
            .justify(true),
        &style,
    );
    assert_eq!(
        quote_log,
        vec![
            ("Guard quote settled alpha beta".to_owned(), ParaJustify::TotalFit),
            ("Guard quote open gamma delta".to_owned(), ParaJustify::Greedy),
        ]
    );
    let quote_closed = render_justifies(
        Markdown::new("> Guard quote closed alpha beta\n>\n").streaming(true).justify(true),
        &style,
    );
    assert_eq!(quote_closed, vec![("Guard quote closed alpha beta".to_owned(), ParaJustify::TotalFit)]);

    let quote_code = render_justifies(
        Markdown::new("> Guard quote code `x` tail").streaming(true).justify(true),
        &style,
    );
    assert_eq!(quote_code.len(), 1);
    assert_eq!(quote_code[0].1, ParaJustify::Ragged);

    // An empty unclosed code fence after a paragraph closes that paragraph.
    let before_fence = render_justifies(
        Markdown::new("Guard fence settled alpha beta\n```\n").streaming(true).justify(true),
        &style,
    );
    assert_eq!(before_fence, vec![("Guard fence settled alpha beta".to_owned(), ParaJustify::TotalFit)]);

    // Explicit `reveal_lines` preserves total-fit on the last paragraph even when `streaming(true)`.
    let reveal_log = render_justifies(
        Markdown::new("Guard reveal intro words.\n\nGuard reveal tail alpha beta gamma")
            .streaming(true)
            .justify(true)
            .reveal_lines(Some(1.5)),
        &style,
    );
    assert_eq!(
        reveal_log,
        vec![
            ("Guard reveal intro words.".to_owned(), ParaJustify::TotalFit),
            ("Guard reveal tail alpha beta gamma".to_owned(), ParaJustify::TotalFit),
        ]
    );

    // With an active `InputTransform`, trailing raw blank lines stay conservative until settled.
    let identity = InputTransform::new(|_: &str| Vec::<InputEdit>::new()).key(4684u64);
    let tx_tail = render_justifies(
        Markdown::new("Guard transform tail alpha beta\n\n")
            .streaming(true)
            .justify(true)
            .input_transform(identity.clone()),
        &style,
    );
    assert_eq!(tx_tail, vec![("Guard transform tail alpha beta".to_owned(), ParaJustify::Greedy)]);

    let tx_split = render_justifies(
        Markdown::new("Guard transform settled alpha beta\n\nGuard transform next gamma delta")
            .streaming(true)
            .justify(true)
            .input_transform(identity.clone()),
        &style,
    );
    assert_eq!(
        tx_split,
        vec![
            ("Guard transform settled alpha beta".to_owned(), ParaJustify::TotalFit),
            ("Guard transform next gamma delta".to_owned(), ParaJustify::Greedy),
        ]
    );

    let tx_done = render_justifies(
        Markdown::new("Guard transform done alpha beta\n\n")
            .streaming(false)
            .justify(true)
            .input_transform(identity),
        &style,
    );
    assert_eq!(tx_done, vec![("Guard transform done alpha beta".to_owned(), ParaJustify::TotalFit)]);
}

#[test]
fn streaming_justify_keeps_settled_blocks_memoized_and_chunked_tail_greedy() {
    let settled_count = render::LEAF_SIZE + 2;
    let mut initial_src: String = (0..settled_count)
        .map(|i| format!("Chunked justify guard paragraph {i:03} with words.\n\n"))
        .collect();
    initial_src.push_str("Chunked justify live tail one two");

    let mut rt = Runtime::new(
        StreamState { src: initial_src, width: 320.0, streaming: true, justify: true, reveal: None },
        stream_view,
        (360.0, 2000.0),
        Env::new(true, 1.0),
    );
    let (drew_initial, initial) = capture_frame(&mut rt, 0.0);
    assert!(drew_initial);
    assert_eq!(initial.len(), settled_count + 1);
    assert!(initial[..settled_count].iter().all(|(_, m)| *m == ParaJustify::TotalFit));
    assert_eq!(initial[settled_count].1, ParaJustify::Greedy);

    rt.update(|s, tx| {
        s.src.push_str(" three");
        tx.instant();
    });
    let (drew_grown, grown) = capture_frame(&mut rt, 1.0 / 60.0);
    assert!(drew_grown);
    assert_eq!(grown, vec![("Chunked justify live tail one two three".to_owned(), ParaJustify::Greedy)]);

    rt.update(|s, tx| {
        s.src.push_str("\n\n");
        tx.instant();
    });
    let (drew_closed, closed) = capture_frame(&mut rt, 1.0 / 60.0);
    assert!(drew_closed);
    assert_eq!(closed, vec![("Chunked justify live tail one two three".to_owned(), ParaJustify::TotalFit)]);
}

#[test]
fn streaming_justify_keeps_closed_line_starts_stable_and_upgrades_on_close() {
    let line_px = MarkdownStyle::neutral(true).body.line_px();
    let prefixes = word_prefixes(PARA);

    for width in [200.0f32, 240.0, 280.0] {
        let static_fit = layout_once(PARA, PARA, width, false, true, None);
        let reveal_fit = layout_once(PARA, PARA, width, true, true, Some(100.0));
        assert_eq!(reveal_fit, static_fit, "width={width}: reveal_lines must keep total-fit");

        let mut rt = Runtime::new(
            StreamState { src: prefixes[0].to_owned(), width, streaming: true, justify: true, reveal: None },
            stream_view,
            (width + 40.0, 2000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let mut prev = text_line_starts(&rt, prefixes[0], line_px).0;

        for &prefix in &prefixes[1..] {
            rt.update(|s, tx| {
                s.src.clear();
                s.src.push_str(prefix);
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            let (cur, cur_h) = text_line_starts(&rt, prefix, line_px);
            assert!(cur.windows(2).all(|w| w[0] < w[1]), "width={width}: strictly increasing line starts {cur:?}");
            if prev.len() >= 2 {
                let closed = prev.len() - 1;
                assert!(
                    cur.len() >= prev.len() && cur[..closed] == prev[..closed],
                    "width={width}: closed line starts shifted on {prefix:?}: prev={prev:?} cur={cur:?}",
                );
            }
            let (greedy, greedy_h) = layout_once(prefix, prefix, width, true, false, None);
            assert_eq!(cur, greedy, "width={width}: live tail must match greedy breaks on {prefix:?}");
            assert!((cur_h - greedy_h).abs() < 0.01, "width={width}: live tail height {cur_h} != greedy {greedy_h}");
            prev = cur;
        }
        assert!(prev.len() >= 3, "width={width}: expected multi-line wrap, got {prev:?}");

        // Closing the tail with a blank line upgrades it to total-fit while still streaming.
        rt.update(|s, tx| {
            s.src.push_str("\n\n");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let closed_blank = text_line_starts(&rt, PARA, line_px);
        assert_eq!(closed_blank, static_fit, "width={width}: blank line should upgrade tail to total-fit");

        // Starting a new paragraph leaves the just-closed paragraph untouched.
        rt.update(|s, tx| {
            s.src.push_str("Following live tail.");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let after_next = text_line_starts(&rt, PARA, line_px);
        assert_eq!(after_next, static_fit, "width={width}: settled paragraph must remain total-fit");

        // Flipping `streaming(false)` directly without a blank line keeps the already-drawn
        // greedy layout so line breaks and paragraph height never jump on the idle settle commit.
        let mut direct = Runtime::new(
            StreamState { src: PARA.to_owned(), width, streaming: true, justify: true, reveal: None },
            stream_view,
            (width + 40.0, 2000.0),
            Env::new(true, 1.0),
        );
        direct.frame(0.0);
        let before_settle = text_line_starts(&direct, PARA, line_px);
        direct.update(|s, tx| {
            s.streaming = false;
            tx.instant();
        });
        direct.frame(1.0 / 60.0);
        assert_eq!(
            text_line_starts(&direct, PARA, line_px),
            before_settle,
            "width={width}: streaming(false) must preserve already-drawn greedy breaks without jumping",
        );
    }
}

#[test]
fn streaming_justify_keeps_atoms_whole_and_nested_tails_stable() {
    let line_px = MarkdownStyle::neutral(true).body.line_px();
    let atom_src = "Streamed line keeping `bun run check` and [the docs](https://example.com) whole while words keep arriving";
    let blocks = parse_streaming_with(atom_src, Dialect::default()).0;
    let [Block::Para(inl)] = blocks.as_slice() else { panic!("expected single para: {blocks:?}") };
    let atoms: Vec<_> = super::render::atoms_of(inl)
        .into_iter()
        .map(|r| strip_isolates(&inl.text[..r.start]).len()..strip_isolates(&inl.text[..r.end]).len())
        .collect();
    assert_eq!(atoms.len(), 2);

    for width in [180.0f32, 210.0, 240.0, 270.0] {
        let (starts, _) = layout_once(atom_src, &inl.text, width, true, true, None);
        for &at in &starts {
            for r in &atoms {
                assert!(
                    !(at > r.start && at < r.end),
                    "width={width}: line start {at} split atom {r:?} in {:?}",
                    inl.text,
                );
            }
        }
    }

    let prefixes = word_prefixes(PARA);
    let width = 260.0;

    // Nested list: settled first item stays total-fit; active last item keeps closed breaks stable.
    let list_settled_fit = layout_once(
        &format!("- {SETTLED_PARA}\n- placeholder"),
        SETTLED_PARA,
        width,
        false,
        true,
        None,
    );
    let mut list_rt = Runtime::new(
        StreamState { src: format!("- {SETTLED_PARA}\n- {}", prefixes[0]), width, streaming: true, justify: true, reveal: None },
        stream_view,
        (width + 40.0, 2000.0),
        Env::new(true, 1.0),
    );
    list_rt.frame(0.0);
    let mut prev_list = text_line_starts(&list_rt, prefixes[0], line_px).0;
    for &prefix in &prefixes[1..] {
        list_rt.update(|s, tx| {
            s.src = format!("- {SETTLED_PARA}\n- {prefix}");
            tx.instant();
        });
        list_rt.frame(1.0 / 60.0);
        assert_eq!(text_line_starts(&list_rt, SETTLED_PARA, line_px), list_settled_fit);
        let cur = text_line_starts(&list_rt, prefix, line_px).0;
        if prev_list.len() >= 2 {
            let closed = prev_list.len() - 1;
            assert!(cur.len() >= prev_list.len() && cur[..closed] == prev_list[..closed]);
        }
        prev_list = cur;
    }
    assert!(prev_list.len() >= 3);

    // Nested block quote: settled first paragraph stays total-fit; active tail keeps closed breaks stable.
    let quote_settled_fit = layout_once(
        &format!("> {SETTLED_PARA}\n>\n> placeholder"),
        SETTLED_PARA,
        width,
        false,
        true,
        None,
    );
    let mut quote_rt = Runtime::new(
        StreamState { src: format!("> {SETTLED_PARA}\n>\n> {}", prefixes[0]), width, streaming: true, justify: true, reveal: None },
        stream_view,
        (width + 40.0, 2000.0),
        Env::new(true, 1.0),
    );
    quote_rt.frame(0.0);
    let mut prev_quote = text_line_starts(&quote_rt, prefixes[0], line_px).0;
    for &prefix in &prefixes[1..] {
        quote_rt.update(|s, tx| {
            s.src = format!("> {SETTLED_PARA}\n>\n> {prefix}");
            tx.instant();
        });
        quote_rt.frame(1.0 / 60.0);
        assert_eq!(text_line_starts(&quote_rt, SETTLED_PARA, line_px), quote_settled_fit);
        let cur = text_line_starts(&quote_rt, prefix, line_px).0;
        if prev_quote.len() >= 2 {
            let closed = prev_quote.len() - 1;
            assert!(cur.len() >= prev_quote.len() && cur[..closed] == prev_quote[..closed]);
        }
        prev_quote = cur;
    }
    assert!(prev_quote.len() >= 3);
}

#[test]
fn streaming_to_settled_preserves_paragraph_breaks_height_and_code_clip_topology() {
    use rune::render::{KIND_GLYPH, KIND_LAYER, unpack_clip_radii};

    struct SettleState {
        src: String,
        streaming: bool,
    }

    const CODE_RADIUS: f32 = 10.0;
    const WIDTH: f32 = 240.0;
    let doc = format!("{SETTLED_PARA}\n\n```rust\nfn settle() -> usize {{\n    42\n}}\n```\n\n{PARA}");
    let style = MarkdownStyle::neutral(true).code_block_radius(CODE_RADIUS);
    let line_px = style.body.line_px();

    let view = |s: &SettleState, _: &mut Cx<SettleState>| {
        let style = MarkdownStyle::neutral(true).code_block_radius(CODE_RADIUS);
        col().w(WIDTH).child(
            Markdown::new(s.src.as_str())
                .key("md")
                .streaming(s.streaming)
                .justify(true)
                .render(&style),
        )
    };

    let mut rt = Runtime::new(
        SettleState { src: doc.clone(), streaming: true },
        view,
        (WIDTH + 40.0, 2000.0),
        Env::new(true, 1.0),
    );
    let (drew_stream, log_stream) = capture_frame(&mut rt, 0.0);
    assert!(drew_stream);
    assert_eq!(
        log_stream,
        vec![
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
    );

    let snapshot = |rt: &Runtime<SettleState>| {
        let md_h = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some("md"))
            .expect("md root")
            .rect[3];
        let code_rect = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && e.role == "code")
            .expect("code card")
            .rect;
        let code_glyphs: Vec<([f32; 4], [u32; 4])> = rt
            .instances
            .iter()
            .filter(|i| {
                i.params[1] == KIND_GLYPH
                    && i.rect[0] >= code_rect[0] - 1.0
                    && i.rect[1] >= code_rect[1] - 1.0
                    && i.rect[0] + i.rect[2] <= code_rect[0] + code_rect[2] + 1.0
                    && i.rect[1] + i.rect[3] <= code_rect[1] + code_rect[3] + 1.0
            })
            .map(|i| (i.clip, i.fade))
            .collect();
        let layer_count = rt.instances.iter().filter(|i| i.params[1] == KIND_LAYER).count();
        (
            md_h,
            text_line_starts(rt, SETTLED_PARA, line_px),
            text_line_starts(rt, PARA, line_px),
            code_rect,
            code_glyphs,
            layer_count,
        )
    };

    let before = snapshot(&rt);
    assert!(!before.4.is_empty(), "expected painted code glyphs inside code card");
    assert!(
        before.4.iter().all(|(_, f)| unpack_clip_radii(f[3]) == [(CODE_RADIUS - 1.0).max(0.0); 4]),
        "streaming code block must clip glyphs with inner code_block_radius (1pt border inset)",
    );

    // Flipping streaming(true) -> streaming(false) must keep paragraph line breaks, heights,
    // total document height, code rounded clip radii, and layer count identical.
    rt.update(|s, tx| {
        s.streaming = false;
        tx.instant();
    });
    let (drew_settled, log_settled) = capture_frame(&mut rt, 1.0 / 60.0);
    assert!(drew_settled);
    assert_eq!(
        log_settled,
        vec![
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
    );
    let after = snapshot(&rt);
    assert_eq!(after.0, before.0, "markdown root height jumped on streaming(true) -> streaming(false)");
    assert_eq!(after.1, before.1, "settled paragraph shifted on streaming(true) -> streaming(false)");
    assert_eq!(after.2, before.2, "trailing paragraph re-broke or changed height on settle");
    assert_eq!(after.3, before.3, "code card rect changed on settle");
    assert_eq!(after.4, before.4, "code block clip/fade topology changed on streaming(true) -> streaming(false)");
    assert_eq!(after.5, before.5, "layer topology count changed on streaming(true) -> streaming(false)");

    // Subsequent settled re-renders (unchanged or with trailing whitespace) must stay stable.
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let after_rerender = snapshot(&rt);
    assert_eq!(after_rerender.2, before.2, "settled trailing paragraph must stay greedy on re-render");
    assert_eq!(after_rerender.4, before.4, "code block clip topology must stay stable on re-render");

    rt.update(|s, tx| {
        s.src.push_str("\n\n");
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let after_trailing_ws = snapshot(&rt);
    assert_eq!(after_trailing_ws.2, before.2, "settled trailing paragraph must stay greedy with trailing blank line");
    assert_eq!(after_trailing_ws.4, before.4, "code block clip topology must stay stable with trailing blank line");

    // A fresh static runtime that never streamed still renders the trailing paragraph with TotalFit.
    let mut static_rt = Runtime::new(
        SettleState { src: doc, streaming: false },
        view,
        (WIDTH + 40.0, 2000.0),
        Env::new(true, 1.0),
    );
    let (_, static_log) = capture_frame(&mut static_rt, 0.0);
    assert_eq!(
        static_log,
        vec![
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "fresh static runtime must remain unaffected by another runtime's streamed greedy paragraphs",
    );
}

#[test]
fn same_runtime_unrelated_static_markdown_never_inherits_greedy_wrapping() {
    struct DualState {
        stream_src: String,
        static_src: String,
        streaming: bool,
        show_late_static: bool,
        stream_buf: AppendableSource,
    }
    // Shared helper gives keyed docs the same call site so isolation relies on document key identity.
    fn keyed_md(key: &str, src: &str, streaming: bool, style: &MarkdownStyle) -> El {
        Markdown::new(src).key(key).streaming(streaming).justify(true).render(style)
    }
    let view = |s: &DualState, _: &mut Cx<DualState>| {
        let style = MarkdownStyle::neutral(true);
        let mut root = col()
            .w(240.0)
            .child(keyed_md("stream-doc", &s.stream_src, s.streaming, &style))
            .child(keyed_md("static-doc", &s.static_src, false, &style))
            .child(
                Markdown::for_stream(s.stream_buf.stream_key())
                    .streaming(s.streaming)
                    .justify(true)
                    .render_str(&style, s.stream_buf.as_str())
                    .key("keyed-stream"),
            )
            .child(Markdown::new(s.static_src.as_str()).justify(true).render(&style).key("unkeyed-static"));
        if s.show_late_static {
            root = root.child(keyed_md("late-static", &s.static_src, false, &style));
        }
        root
    };
    let mut rt = Runtime::new(
        DualState {
            stream_src: PARA.to_owned(),
            static_src: PARA.to_owned(),
            streaming: true,
            show_late_static: false,
            stream_buf: AppendableSource::with_text(9001, PARA),
        },
        view,
        (280.0, 2000.0),
        Env::new(true, 1.0),
    );
    let (drew0, log0) = capture_frame(&mut rt, 0.0);
    assert!(drew0);
    assert_eq!(
        log0,
        vec![
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "same-runtime static Markdown docs with identical text must render TotalFit alongside active streams",
    );
    assert!(rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("stream-doc")));

    // Settling keeps Greedy only for streamed docs; unrelated static docs stay TotalFit.
    rt.update(|s, tx| {
        s.streaming = false;
        s.show_late_static = true;
        tx.instant();
    });
    let (drew1, log1) = capture_frame(&mut rt, 1.0 / 60.0);
    assert!(drew1);
    assert_eq!(
        log1,
        vec![
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::Greedy),
            (PARA.to_owned(), ParaJustify::TotalFit),
        ],
        "settled streams keep Greedy while unrelated static docs in the same runtime stay TotalFit",
    );

    // Replacing the settled stream doc's text clears its stale greedy record.
    rt.update(|s, tx| {
        s.stream_src = SETTLED_PARA.to_owned();
        tx.instant();
    });
    let (drew2, log2) = capture_frame(&mut rt, 1.0 / 60.0);
    assert!(drew2);
    assert_eq!(
        log2,
        vec![
            (SETTLED_PARA.to_owned(), ParaJustify::TotalFit),
            (PARA.to_owned(), ParaJustify::Greedy),
        ],
        "replacing a settled document's text must clear its stale greedy record",
    );
}

#[test]
fn atoms_keep_touching_links_separate_while_joining_code_padding() {
    let parse_para = |src: &str| {
        let blocks = parse_doc_with(src, Dialect::default()).0;
        let [Block::Para(inl)] = blocks.as_slice() else { panic!("{src:?}: {blocks:?}") };
        inl.clone()
    };

    let cjk = parse_para("[中文](https://a.example)[日本](https://b.example)");
    assert_eq!(cjk.text, "中文日本");
    let cjk_atoms = super::render::atoms_of(&cjk);
    assert_eq!(cjk_atoms, vec![0..6, 6..12], "{cjk_atoms:?} in {:?}", cjk.text);

    // Adjacent links containing inline code exercise the out-of-order span path.
    let linked_code = parse_para("[`a`](https://a.example)[`b`](https://b.example)");
    let lc_atoms = super::render::atoms_of(&linked_code);
    assert_eq!(lc_atoms, vec![0..7, 7..14], "{lc_atoms:?} in {:?}", linked_code.text);
    assert_eq!(lc_atoms.iter().map(|r| unpadded(&linked_code.text[r.clone()])).collect::<Vec<_>>(), vec!["a", "b"]);

    // Inline code immediately adjacent to a link stays a separate atom in both orders.
    let code_then_link = parse_para("`src/net.rs`[文档](https://example.com)");
    let ctl_atoms = super::render::atoms_of(&code_then_link);
    assert_eq!(ctl_atoms, vec![0..31, 31..37], "{ctl_atoms:?} in {:?}", code_then_link.text);
    let link_then_code = parse_para("[文档](https://example.com)`src/net.rs`");
    let ltc_atoms = super::render::atoms_of(&link_then_code);
    assert_eq!(ltc_atoms, vec![0..6, 9..37], "{ltc_atoms:?} in {:?}", link_then_code.text);

    // Two touching padded code spans do not merge across adjacent closing/opening CodePads.
    let two_codes = Inline {
        text: "abcdef".into(),
        spans: vec![
            (0, 1, Style::CodePad),
            (1, 2, Style::Code),
            (2, 3, Style::CodePad),
            (3, 4, Style::CodePad),
            (4, 5, Style::Code),
            (5, 6, Style::CodePad),
        ],
        links: vec![],
    };
    assert_eq!(super::render::atoms_of(&two_codes), vec![0..3, 3..6]);
}

#[test]
fn atoms_exclude_leading_zwsp_break_before_inline_code() {
    let parse_para = |src: &str| {
        let blocks = parse_doc_with(src, Dialect::default()).0;
        let [Block::Para(inl)] = blocks.as_slice() else { panic!("{src:?}: {blocks:?}") };
        inl.clone()
    };

    for (src, want_zwsp, want_range) in [
        ("入口：`code`", 9usize, 12usize..34usize),
        ("查看`code`", 6, 9..31),
        ("入口：`code`和", 9, 12..37),
        ("入口：`code` and more", 9, 12..34),
    ] {
        let inl = parse_para(src);
        let zwsp = inl.text.find('\u{200b}').unwrap_or_else(|| panic!("{src:?}: missing U+200B in {:?}", inl.text));
        assert_eq!(zwsp, want_zwsp, "{src:?}: {:?}", inl.text);
        let atoms = super::render::atoms_of(&inl);
        assert_eq!(atoms, vec![want_range.clone()], "{src:?}: {atoms:?} in {:?}", inl.text);
        let slice = &inl.text[atoms[0].clone()];
        assert!(!slice.starts_with('\u{200b}'), "{src:?}: atom must not include leading U+200B: {slice:?}");
        assert!(slice.starts_with(super::parser::OPEN), "{src:?}: {slice:?}");
        assert_eq!(unpadded(slice), "code", "{src:?}");
        // Every U+200B break opportunity (which sits *after* U+200B per UAX #14) stays outside.
        for (idx, _) in inl.text.match_indices('\u{200b}') {
            let br = idx + '\u{200b}'.len_utf8();
            assert!(!(atoms[0].start < br && br < atoms[0].end), "{src:?}: break {br} trapped inside {:?}", atoms[0]);
        }
    }

    let only_zwsp = Inline {
        text: "\u{200b}x".into(),
        spans: vec![(0, 3, Style::CodePad), (3, 4, Style::Code)],
        links: vec![],
    };
    assert_eq!(super::render::atoms_of(&only_zwsp), vec![3..4]);
}
