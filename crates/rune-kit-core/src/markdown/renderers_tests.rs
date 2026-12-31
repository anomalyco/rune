use rune::{Cx, El, Env, InlineImage, Pixels, Runtime, col, el, text};

use super::*;

fn custom_diagram_fn(src: &str, ctx: &FenceContext<'_>) -> Option<El> {
    if src.trim().starts_with("flowchart") {
        Some(
            col()
                .key("custom-diagram")
                .role("figure")
                .label(format!("diagram:{}:{}", ctx.language, src.trim()))
                .child(text(format!("DIAG {}", src.trim()))),
        )
    } else {
        None
    }
}

fn custom_math_fn(src: &str, ctx: &FenceContext<'_>) -> Option<El> {
    if src.trim().contains("ERR") {
        return None;
    }
    Some(
        el().key("custom-math")
            .role("img")
            .label(format!("math:{}:{}", ctx.language, src.trim()))
            .child(text(format!("MATH {}", src.trim()))),
    )
}

fn custom_inline_math_fn(raw: &str, _ctx: &InlineMathContext<'_>) -> Option<InlineImage> {
    if raw.contains("ERR") {
        return None;
    }
    let pixels = Pixels::new();
    pixels.set(4, 4, vec![255u8; 4 * 4 * 4]);
    Some(InlineImage::new(pixels, 14.0, 10.0, 2.0).label(format!("inline:{raw}")))
}

fn custom_chart_fn(src: &str, _ctx: &FenceContext<'_>) -> Option<El> {
    Some(
        el().key("custom-chart")
            .role("figure")
            .label(format!("chart:{}", src.trim()))
            .child(text(format!("CHART {}", src.trim()))),
    )
}

fn chart_placeholder_fn(_src: &str, _ctx: &FenceContext<'_>) -> Option<El> {
    Some(
        el().key("chart-loading")
            .role("status")
            .label("Loading chart")
            .child(text("Loading chart...")),
    )
}

#[test]
fn per_instance_diagram_renderer_renders_with_frame_and_falls_back_on_none() {
    let doc = "```mermaid\nflowchart LR\n  A --> B\n```\n\n```mermaid\nunsupported\n```\n".to_owned();

    fn view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        let diagram_fn: FenceRendererFn = custom_diagram_fn;
        col().w(680.0).child(
            Markdown::new(src)
                .diagram_renderer(diagram_fn)
                .diagram_frame(|card, frame| col().key(format!("framed-{}", frame.index)).child(card))
                .render(&st)
                .key("md"),
        )
    }

    let mut rt = Runtime::new(doc, view, (680.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let elements = rt.elements();
    let keys: Vec<&str> = elements.iter().filter_map(|e| e.key.as_deref()).collect();
    assert!(keys.contains(&"framed-0"), "diagram_frame wrapped rendered diagram: {keys:?}");
    assert!(keys.contains(&"custom-diagram"), "custom diagram renderer mounted: {keys:?}");
    assert!(keys.contains(&"source"), "None return falls back to source code block: {keys:?}");
    assert!(
        elements.iter().any(|e| {
            e.role == "figure"
                && e.label
                    .as_deref()
                    .is_some_and(|l| l.starts_with("diagram:mermaid:flowchart"))
        }),
        "figure label reflects runtime diagram output"
    );
}

#[test]
fn per_instance_math_and_inline_math_renderers_render_and_fall_back_on_none() {
    let doc = concat!(
        "Inline $x^2$ and broken $ERR$.\n\n",
        "```math\nE = mc^2\n```\n\n",
        "```latex\nERR\n```\n\n",
        "$$\na + b\n$$\n"
    )
    .to_owned();

    fn view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        let math_fn: FenceRendererFn = custom_math_fn;
        let inline_fn: InlineMathRendererFn = custom_inline_math_fn;
        let bundle = MarkdownRenderers::new()
            .with_math(math_fn)
            .with_inline_math(inline_fn);
        assert!(!bundle.is_empty());
        assert_ne!(bundle.id(), 0);
        col()
            .w(680.0)
            .child(Markdown::new(src).renderers(bundle).render(&st).key("md"))
    }

    let mut rt = Runtime::new(doc, view, (680.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let elements = rt.elements();
    let math_labels: Vec<&str> = elements
        .iter()
        .filter(|e| e.key.as_deref() == Some("custom-math"))
        .filter_map(|e| e.label.as_deref())
        .collect();
    assert_eq!(math_labels, ["math:math:E = mc^2", "math:math:a + b"]);
    assert!(
        elements.iter().any(|e| e.role == "code"),
        "math renderer returning None falls back to code block"
    );
    let para_text = elements
        .iter()
        .filter_map(|e| e.text.as_deref())
        .find(|t| t.contains("Inline"))
        .expect("paragraph element present");
    assert!(
        para_text.contains("$ERR$"),
        "inline math returning None keeps source text: {para_text:?}"
    );
    let a11y = rt.a11y_json();
    assert!(
        a11y.contains("inline:$x^2$"),
        "rendered inline math applies InlineImage label in accessibility tree: {a11y}"
    );
}

#[test]
fn per_instance_custom_fence_and_placeholder_fallback_work() {
    let doc = "```chart\n1,2,3\n```\n".to_owned();

    fn placeholder_view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        col().w(480.0).child(
            Markdown::new(src)
                .fence_placeholder("chart", chart_placeholder_fn)
                .render(&st)
                .key("md"),
        )
    }

    fn rendered_view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        col().w(480.0).child(
            Markdown::new(src)
                .fence_placeholder("chart", chart_placeholder_fn)
                .fence_renderer("chart", custom_chart_fn)
                .render(&st)
                .key("md"),
        )
    }

    let mut rt_ph =
        Runtime::new(doc.clone(), placeholder_view, (480.0, 400.0), Env::new(false, 1.0));
    rt_ph.frame(0.0);
    assert!(
        rt_ph.elements().iter().any(|e| e.key.as_deref() == Some("chart-loading")),
        "placeholder renders when fence renderer is absent"
    );

    let mut rt_ok = Runtime::new(doc, rendered_view, (480.0, 400.0), Env::new(false, 1.0));
    rt_ok.frame(0.0);
    assert!(
        rt_ok.elements().iter().any(|e| e.key.as_deref() == Some("custom-chart")),
        "installed fence renderer supersedes placeholder"
    );
    assert!(
        !rt_ok.elements().iter().any(|e| e.key.as_deref() == Some("chart-loading")),
        "placeholder disappears once renderer is installed"
    );
}

#[test]
fn unset_renderers_preserve_code_and_text_fallbacks() {
    let doc = "Inline $a + b$.\n\n```chart\n7,8,9\n```\n".to_owned();

    fn view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        col().w(480.0).child(Markdown::new(src).render(&st).key("md"))
    }

    let mut rt = Runtime::new(doc, view, (480.0, 400.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let elements = rt.elements();
    assert!(elements.iter().any(|e| e.role == "code"), "unset fence falls back to code block");
    assert!(
        elements
            .iter()
            .filter_map(|e| e.text.as_deref())
            .any(|t| t.contains("$a + b$")),
        "unset inline math preserves literal text"
    );
}

#[test]
fn scan_source_hints_matches_individual_checks_and_early_exits() {
    let huge = format!("```mermaid\n$x | y\n{}\n", "a".repeat(65_536));
    let cases = [
        "",
        "plain prose without any markers at all",
        "two backticks `` and two tildes ~~ only",
        "trailing backslash \\",
        "```",
        "~~~",
        "```rust",
        "```rust\nlet x = &y;\nlet s = \"\\math\";\n```\n",
        "```diff\n-old & a\n+new\n```\n",
        "```math\nx + 1\n```",
        "~~~LATEX\nx\n~~~",
        "```MaTh,numbered\nx\n```",
        "````math\nx\n````",
        "~~~  \t latex\nx\n~~~",
        "```m&#97;th\nx\n```",
        "```\\math\nx\n```",
        "~~~l&#x61;tex\nx\n~~~",
        "```rust ~~~math\n",
        "```rust ```math\n",
        "~~~rust ~~~latex\n",
        "```rust\n~~~math\n",
        "```rust\r\n~~~math\r\n",
        "```mermaid\nflowchart LR\n```",
        "mermermaid",
        "mer",
        "MERMAID",
        "costs $5",
        "$$x^2$$",
        "a \\(x\\) b",
        "a \\[x\\] b",
        "a \\\\(x\\\\) b",
        "a \\x b",
        "| a | b |",
        "a|b",
        "```é\n你好 $x | mermaid\n```",
        huge.as_str(),
    ];
    for src in cases {
        let got = renderers::scan_source_hints(src);
        assert_eq!(got.has_fence(), src.contains("```") || src.contains("~~~"), "has_fence mismatch for {src:?}");
        assert_eq!(got.may_have_math(), renderers::may_have_math(src), "may_have_math mismatch for {src:?}");
        assert_eq!(got.has_mermaid(), src.contains("mermaid"), "has_mermaid mismatch for {src:?}");
        assert_eq!(got.has_pipe(), src.contains('|'), "has_pipe mismatch for {src:?}");
    }
    let all = renderers::scan_source_hints(&huge);
    assert!(all.has_fence() && all.may_have_math() && all.has_mermaid() && all.has_pipe());
}

fn scan_hints_oracle(src: &str, check_mermaid: bool) -> (bool, bool, bool, bool) {
    let bytes = src.as_bytes();
    let len = bytes.len();
    let (mut fence, mut math, mut mermaid, mut pipe) = (false, false, false, false);
    let (mut seen_bt, mut seen_tilde) = (false, false);
    let mut i = 0;
    while i < len {
        match bytes[i] {
            b'\n' => {
                seen_bt = false;
                seen_tilde = false;
                i += 1;
            }
            b'$' => {
                math = true;
                i += 1;
            }
            b'\\' if i + 1 < len && matches!(bytes[i + 1], b'(' | b'[') => {
                math = true;
                i += 2;
            }
            b'|' => {
                pipe = true;
                i += 1;
            }
            b'm' if check_mermaid && bytes[i..].starts_with(b"mermaid") => {
                mermaid = true;
                i += b"mermaid".len();
            }
            b @ (b'`' | b'~') if i + 2 < len && bytes[i + 1] == b && bytes[i + 2] == b => {
                fence = true;
                let mut j = i + 3;
                while j < len && bytes[j] == b {
                    j += 1;
                }
                let seen = if b == b'`' { &mut seen_bt } else { &mut seen_tilde };
                if !math && !*seen {
                    *seen = true;
                    let line_end = bytes[j..].iter().position(|&c| c == b'\n').map_or(len, |p| j + p);
                    let word = src[j..line_end]
                        .trim()
                        .split(|c: char| c.is_whitespace() || c == ',')
                        .next()
                        .unwrap_or("");
                    if word.contains(['&', '\\'])
                        || word.eq_ignore_ascii_case("latex")
                        || word.eq_ignore_ascii_case("math")
                    {
                        math = true;
                    }
                }
                i = j;
            }
            _ => i += 1,
        }
    }
    (fence, math, mermaid, pipe)
}

#[test]
fn scan_source_hints_swar_matches_byte_oracle_across_alignments() {
    let as_tuple = |h: renderers::SourceHints| (h.has_fence(), h.may_have_math(), h.has_mermaid(), h.has_pipe());
    let markers = [
        "",
        "\n",
        "```",
        "~~~",
        "``",
        "~~",
        "```rust\n",
        "```math\n",
        "~~~latex\n",
        "```rust ~~~math\n",
        "```rust ```math\n",
        "|",
        "|}",
        "$",
        "$%",
        "\\",
        "\\x",
        "\\(",
        "\\[",
        "\\]",
        "mermaid",
        "mermermaid",
        "ml",
        "```é\n你好 $x | mermaid\n```",
        "\u{0080}\u{00ff}🦀",
    ];
    for pad in 0..=31 {
        let prefix = "a".repeat(pad);
        for marker in markers {
            let src = format!("{prefix}{marker}");
            let with_m = renderers::scan_source_hints_with::<true>(&src);
            let without_m = renderers::scan_source_hints_with::<false>(&src);
            assert_eq!(as_tuple(with_m), scan_hints_oracle(&src, true), "with_mermaid mismatch pad={pad} {src:?}");
            assert_eq!(
                as_tuple(without_m),
                scan_hints_oracle(&src, false),
                "without_mermaid mismatch pad={pad} {src:?}"
            );
            assert_eq!(
                renderers::scan_cache_source_hints(&src),
                if cfg!(feature = "mermaid") { with_m } else { without_m }
            );
        }
    }
    for pad in 0..=10 {
        let prefix = "é".repeat(pad);
        for marker in ["```rust\n", "$x", "|", "mermaid", "你好"] {
            let src = format!("{prefix}{marker}");
            assert_eq!(
                as_tuple(renderers::scan_source_hints_with::<true>(&src)),
                scan_hints_oracle(&src, true)
            );
            assert_eq!(
                as_tuple(renderers::scan_source_hints_with::<false>(&src)),
                scan_hints_oracle(&src, false)
            );
        }
    }
}

#[test]
fn src_hints_cache_hit_eviction_large_parity_and_collision_safety() {
    let mut c = cache::SrcHintsCache::default();
    let sample = "```rust\nlet x = 1;\n```";
    let hints = renderers::scan_cache_source_hints(sample);
    let digest = cache::compute_src_digest(sample);
    assert_eq!(digest, rune::memo::digest(sample));
    assert_eq!(c.get(sample, 42), None);
    c.insert(sample, 42, hints, digest);
    assert_eq!(c.get(sample, 42), Some((hints, digest)));
    assert_eq!(c.bytes(), sample.len());

    // Distinct strings of the same length sharing the exact same 64-bit hash never alias.
    let (a, b) = ("same-len-a", "same-len-b");
    let (ha, hb) = (renderers::scan_cache_source_hints(a), renderers::scan_cache_source_hints(b));
    let (da, db) = (cache::compute_src_digest(a), cache::compute_src_digest(b));
    c.insert(a, 0x1234, ha, da);
    c.insert(b, 0x1234, hb, db);
    assert_eq!(c.get(a, 0x1234), Some((ha, da)));
    assert_eq!(c.get(b, 0x1234), Some((hb, db)));
    assert_eq!(c.get("same-len-c", 0x1234), None);

    // 5-way set eviction on set 7: touching k0 keeps it and evicts k1 (LRU).
    let keys: Vec<String> = (0..=cache::SRC_HINTS_WAYS).map(|i| format!("evict-key-{i}")).collect();
    let hashes: Vec<u64> = (0..=cache::SRC_HINTS_WAYS).map(|i| 7 + (i as u64) * cache::SRC_HINTS_SETS as u64).collect();
    let vals: Vec<_> = keys.iter().map(|k| (renderers::scan_cache_source_hints(k), cache::compute_src_digest(k))).collect();
    for i in 0..cache::SRC_HINTS_WAYS {
        c.insert(&keys[i], hashes[i], vals[i].0, vals[i].1);
    }
    assert_eq!(c.get(&keys[0], hashes[0]), Some(vals[0]));
    c.insert(&keys[4], hashes[4], vals[4].0, vals[4].1);
    assert_eq!(c.get(&keys[1], hashes[1]), None, "LRU entry k1 must be evicted");
    for i in [0, 2, 3, 4] {
        assert_eq!(c.get(&keys[i], hashes[i]), Some(vals[i]));
    }
    assert_eq!(cache::compute_src_digest(&keys[1]), vals[1].1, "evicted digest must stay identical");

    // Re-inserting an existing key does not duplicate its byte count.
    let before_dup = c.bytes();
    c.insert(&keys[0], hashes[0], vals[0].0, vals[0].1);
    assert_eq!(c.bytes(), before_dup);

    c.clear();
    assert_eq!(c.bytes(), 0);
    assert_eq!(c.get(&keys[0], hashes[0]), None);

    // Global byte cap (<= 2 MiB) holds when inserting many 64 KiB entries.
    for i in 0..40usize {
        let mut s = "x".repeat(cache::SRC_HINTS_MAX_LEN);
        let tag = format!("{i:04}");
        s.replace_range(0..4, &tag);
        c.insert(&s, (i as u64) * 3, hints, digest);
    }
    assert!(c.bytes() <= 2 << 20, "cache bytes exceeded 2 MiB cap: {}", c.bytes());

    // Strings > 64 KiB bypass caching and produce the exact same 128-bit digest.
    let big = "a".repeat(cache::SRC_HINTS_MAX_LEN + 17);
    assert_eq!(cache::lookup_src_hints(&big), (None, None));
    assert_eq!(cache::compute_src_digest(&big), rune::memo::digest(big.as_str()));

    // In-place `String` mutation at the same length and allocation invalidates the memo hit.
    CACHE.with_borrow_mut(|cache| cache.rest());
    fn view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        col().w(480.0).child(Markdown::borrowed().render_str(&st, src.as_str()).key("md"))
    }
    let mut rt = Runtime::new(String::from("note alpha 1"), view, (480.0, 200.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let r0 = RENDERS.with(Cell::get);
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    assert_eq!(RENDERS.with(Cell::get), r0, "unchanged borrowed source must hit memo");
    rt.update(|s, _| {
        let ptr = s.as_ptr();
        s.replace_range(11..12, "2");
        assert_eq!(s.as_ptr(), ptr);
    });
    rt.frame(1.0 / 60.0);
    assert!(RENDERS.with(Cell::get) > r0, "in-place mutated source must miss memo");
    assert!(rt.elements().iter().filter_map(|e| e.text.as_deref()).any(|t| t.contains("note alpha 2")));
    assert!(cache::lookup_src_hints("note alpha 2").1.is_some());
    CACHE.with_borrow_mut(|cache| cache.rest());
    assert!(cache::lookup_src_hints("note alpha 2").1.is_none());
}

#[test]
fn packed_memo_digest_changes_for_every_field_and_defers_view_doc_hash() {
    use std::any::TypeId;
    use std::collections::HashSet;

    let style = MarkdownStyle::neutral(false);
    let dark = MarkdownStyle::neutral(true);
    let mut style_w1 = MarkdownStyle::neutral(false);
    style_w1.text_width = Some(320.0);
    let mut style_w2 = MarkdownStyle::neutral(false);
    style_w2.text_width = Some(640.0);
    let src_d = (0x1111_2222_3333_4444, 0x5555_6666_7777_8888);
    let digest_of = |m: &Markdown, st: &MarkdownStyle, len, sd, itw, rk, doc, sgt, rg| {
        m.memo_digest(len, sd, st, itw, rk, doc, sgt, rg)
    };
    let base_md = Markdown::new("hello");
    let base = digest_of(&base_md, &style, 5, src_d, false, None, None, false, 0);
    assert_eq!(base, digest_of(&base_md, &style, 5, src_d, false, None, Some(42), false, 0));

    let seen = RefCell::new(HashSet::new());
    seen.borrow_mut().insert(base);
    let push = |label: &str, d: (u64, u64)| {
        assert!(seen.borrow_mut().insert(d), "packed digest collided on {label}");
    };
    let flip = |label: &str, f: fn(&mut Markdown)| {
        let mut m = Markdown::new("hello");
        f(&mut m);
        push(label, digest_of(&m, &style, 5, src_d, false, None, None, false, 0));
    };

    flip("streaming_motion", |m| m.streaming_motion = !m.streaming_motion);
    flip("stable_block_paths", |m| m.stable_block_paths = !m.stable_block_paths);
    flip("tasks_read_only", |m| m.tasks_read_only = !m.tasks_read_only);
    flip("link_menu", |m| m.link_menu = !m.link_menu);
    flip("selectable", |m| m.selectable = !m.selectable);
    flip("drag_selection", |m| m.drag_selection = !m.drag_selection);
    flip("scroll_wide", |m| m.scroll_wide = !m.scroll_wide);
    flip("wrap_code", |m| m.wrap_code = !m.wrap_code);
    flip("wrap_anywhere", |m| m.wrap_anywhere = !m.wrap_anywhere);
    flip("word_break", |m| m.word_break = rune::WordBreak::KeepHangul);
    flip("justify", |m| m.justify = !m.justify);
    flip("windowed", |m| m.windowed = !m.windowed);
    push("settled_greedy_tail", digest_of(&base_md, &style, 5, src_d, false, None, None, true, 0));

    flip("dialect.autolink", |m| m.dialect.autolink = !m.dialect.autolink);
    flip("dialect.autolink_code", |m| m.dialect.autolink_code = !m.dialect.autolink_code);
    flip("dialect.hard_breaks", |m| m.dialect.hard_breaks = !m.dialect.hard_breaks);
    flip("dialect.html_as_text", |m| m.dialect.html_as_text = !m.dialect.html_as_text);
    flip("dialect.math_allow_suffix", |m| m.dialect.math_allow_suffix = !m.dialect.math_allow_suffix);
    flip("dialect.html_breaks", |m| m.dialect.html_breaks = !m.dialect.html_breaks);
    flip("dialect.alerts", |m| m.dialect.alerts = !m.dialect.alerts);
    flip("dialect.details", |m| m.dialect.details = !m.dialect.details);
    flip("dialect.footnotes", |m| m.dialect.footnotes = !m.dialect.footnotes);

    flip("reveal_unit", |m| m.reveal_unit = rune::RevealUnit::Grapheme);
    flip("missing_image.alt", |m| m.missing_image = MissingImage::AltText);
    flip("missing_image.hidden", |m| m.missing_image = MissingImage::Hidden);
    flip("tentative.ltr", |m| m.tentative = Some(rune::Direction::Ltr));
    flip("tentative.rtl", |m| m.tentative = Some(rune::Direction::Rtl));
    flip("tentative.auto", |m| m.tentative = Some(rune::Direction::Auto));
    flip("reveal.neg_zero", |m| m.reveal = -0.0);
    flip("reveal.quarter", |m| m.reveal = 0.25);
    flip("heading_offset.1", |m| m.heading_level_offset = 1);
    flip("heading_offset.128", |m| m.heading_level_offset = 0x80);
    flip("heading_offset.255", |m| m.heading_level_offset = 0xff);
    flip("preserve_list_numbers", |m| m.preserve_list_numbers = true);

    push("src_len", digest_of(&base_md, &style, 6, src_d, false, None, None, false, 0));
    push("src_digest.0", digest_of(&base_md, &style, 5, (src_d.0 ^ 1, src_d.1), false, None, None, false, 0));
    push("src_digest.1", digest_of(&base_md, &style, 5, (src_d.0, src_d.1 ^ 1), false, None, None, false, 0));
    push("style", digest_of(&base_md, &dark, 5, src_d, false, None, None, false, 0));
    push("renderer_gen", digest_of(&base_md, &style, 5, src_d, false, None, None, false, 1));

    push("include_text_width.none", digest_of(&base_md, &style, 5, src_d, true, None, None, false, 0));
    push("include_text_width.320", digest_of(&base_md, &style_w1, 5, src_d, true, None, None, false, 0));
    push("include_text_width.640", digest_of(&base_md, &style_w2, 5, src_d, true, None, None, false, 0));
    push("root_key", digest_of(&base_md, &style, 5, src_d, false, Some("k"), None, false, 0));
    push("doc_id.settled", digest_of(&base_md, &style, 5, src_d, false, None, Some(7), true, 0));
    push("doc_id.settled.2", digest_of(&base_md, &style, 5, src_d, false, None, Some(8), true, 0));
    flip("block_keys", |m| m.block_keys.push((0, String::from("b0"))));
    flip("highlights", |m| m.highlights = std::iter::once((vec![0..2], Highlight::new())).collect());
    flip("reveal_lines.0", |m| m.reveal_lines = Some(0.0));
    flip("reveal_lines.3", |m| m.reveal_lines = Some(3.0));
    flip("code_frame.1", |m| {
        m.code_frame = Some(Rc::new(|e, _| e));
        m.code_frame_key = Some(1);
    });
    flip("code_frame.2", |m| {
        m.code_frame = Some(Rc::new(|e, _| e));
        m.code_frame_key = Some(2);
    });
    flip("diagram_frame", |m| {
        m.diagram_frame = Some(Rc::new(|e, _| e));
        m.diagram_frame_key = Some(1);
    });
    flip("code_wrap", |m| {
        m.code_wrap = Some(Rc::new(|_, _| false));
        m.code_wrap_key = Some(1);
    });
    flip("alert_title.1", |m| {
        m.alert_title = Some(AlertTitleWire { run: Rc::new(|e, _| e), type_id: TypeId::of::<u8>() });
        m.alert_title_key = Some(1);
    });
    flip("alert_title.2", |m| {
        m.alert_title = Some(AlertTitleWire { run: Rc::new(|e, _| e), type_id: TypeId::of::<u8>() });
        m.alert_title_key = Some(2);
    });
    flip("alert_title.type", |m| {
        m.alert_title = Some(AlertTitleWire { run: Rc::new(|e, _| e), type_id: TypeId::of::<u16>() });
        m.alert_title_key = Some(1);
    });
    flip("on_link", |m| {
        m.on_link = Some(LinkWire { wire: Rc::new(|e| e), type_id: TypeId::of::<u8>(), captures: false });
        m.link_keys.on_link = Some(1);
    });
    flip("on_link_secondary", |m| {
        m.on_link_secondary = Some(LinkWire { wire: Rc::new(|e| e), type_id: TypeId::of::<u16>(), captures: false });
    });
    flip("on_link_hover", |m| {
        m.on_link_hover = Some(LinkWire { wire: Rc::new(|e| e), type_id: TypeId::of::<u32>(), captures: false });
    });
    flip("link_help", |m| {
        m.link_help = Some((Rc::new(|_| None), TypeId::of::<u64>()));
        m.link_keys.link_help = Some(1);
    });
    flip("link_favicon", |m| {
        m.link_favicon = Some((Rc::new(|_| None), TypeId::of::<i8>()));
        m.link_keys.link_favicon = Some(1);
    });
    flip("link_mark", |m| {
        m.link_mark = Some((Rc::new(|_| None), TypeId::of::<i32>()));
        m.link_keys.link_mark = Some(1);
    });
    flip("on_visible_blocks.1", |m| {
        m.on_visible_blocks = Some(VisibleBlocksWire {
            handler: rune::VisibleRowsHandler::any(|_| false),
            type_id: TypeId::of::<i16>(),
            captures: false,
        });
        m.on_visible_blocks_key = Some(1);
    });
    flip("on_visible_blocks.2", |m| {
        m.on_visible_blocks = Some(VisibleBlocksWire {
            handler: rune::VisibleRowsHandler::any(|_| false),
            type_id: TypeId::of::<i16>(),
            captures: false,
        });
        m.on_visible_blocks_key = Some(2);
    });

    // Deferred view_doc_id matches the original hash and preserves per-pass sibling ordinals.
    assert_eq!(render::next_view_doc_slot(), None);
    assert_eq!(render::finish_view_doc_id((11, 22, 3)), crate::syntax::hash_of((4u8, 11u64, 22u64, 3u32)));

    #[derive(Default)]
    struct SlotLog(Rc<RefCell<Vec<(u32, u32)>>>);
    fn slot_view(s: &SlotLog, _: &mut Cx<SlotLog>) -> El {
        let a = render::next_view_doc_slot();
        let b = render::next_view_doc_slot();
        if let (Some(sa), Some(sb)) = (a, b) {
            assert_eq!((sa.0, sa.1), (sb.0, sb.1));
            s.0.borrow_mut().push((sa.2, sb.2));
        }
        el().size(10.0, 10.0)
    }
    let log = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(SlotLog(log.clone()), slot_view, (100.0, 100.0), Env::new(false, 1.0));
    rt.frame(0.0);
    rt.update(|_, _| {});
    rt.frame(1.0 / 60.0);
    let recorded = log.borrow();
    assert!(recorded.len() >= 2 && recorded.iter().all(|&pair| pair == (0, 1)));
}

#[test]
fn wide_inline_math_clips_horizontally_to_column_and_keeps_vertical_open() {
    fn wide_inline_math(raw: &str, _ctx: &InlineMathContext<'_>) -> Option<InlineImage> {
        let w = if raw.contains("short") { 20u32 } else { 900u32 };
        let h = 12u32;
        let pixels = Pixels::new();
        pixels.set(w, h, vec![255u8; (w * h * 4) as usize]);
        Some(InlineImage::new(pixels, w as f32, 10.0, 2.0).bleed(2.0))
    }

    // 1. Plain paragraph stays unwrapped; heading and paragraph with wide inline math clip X to
    //    the 240 pt column (offset at x = 20, y = 40) while keeping Y bounds open and preserving
    //    `trailing_on_last_line`.
    let doc = "Plain text.\n\n# Head $wide$\n\nLong formula: $wide$ end".to_owned();
    let mut rt = Runtime::new(
        doc,
        |src, _| {
            let st = MarkdownStyle::neutral(false);
            col().size(800.0, 400.0).pl(20.0).pt(40.0).child(
                col().w(240.0).child(
                    Markdown::new(src)
                        .inline_math_renderer(wide_inline_math)
                        .trailing_on_last_line(8.0, text("12:34").key("stamp"))
                        .render(&st)
                        .key("md"),
                ),
            )
        },
        (800.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);

    let els = rt.elements();
    let plain = els.iter().find(|e| e.path.ends_with("md/b0")).expect("plain b0");
    assert_eq!(plain.text.as_deref(), Some("Plain text."), "plain paragraph stays unwrapped");
    assert!(els.iter().any(|e| e.key.as_deref() == Some("stamp")), "trailing_on_last_line stays attached");

    let imgs: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_IMAGE).collect();
    assert_eq!(imgs.len(), 2, "expected heading and paragraph inline math images");
    for img in imgs {
        assert!(img.rect[2] > 500.0, "expected wide inline math quad: {:?}", img.rect);
        assert!(img.clip[0] >= 19.5 && img.clip[2] <= 260.5, "inline math must clip to [20, 260]: {:?}", img.clip);
        assert!(img.clip[1] <= 0.0 && img.clip[3] >= 400.0, "vertical clip must stay open: {:?}", img.clip);
    }

    // 2. Centered prose measure caps the clip to the 240 pt prose column, not the 600 pt outer box.
    let mut rt_prose = Runtime::new(
        "Long $wide$ end".to_owned(),
        |src, _| {
            let st = MarkdownStyle::neutral(false).prose_width(240.0).prose_center(true);
            col().w(600.0).child(
                Markdown::new(src).inline_math_renderer(wide_inline_math).render(&st).key("md"),
            )
        },
        (600.0, 200.0),
        Env::new(false, 1.0),
    );
    rt_prose.frame(0.0);
    let img = rt_prose.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("prose image");
    assert!(img.clip[2] - img.clip[0] <= 240.5, "prose-capped clip width must be <= 240: {:?}", img.clip);
    assert!(img.clip[0] >= 179.5 && img.clip[2] <= 420.5, "centered prose clip: {:?}", img.clip);

    // 3. Shrink-to-fit bubble (`max_w(240)`): wide math stays <= 240 and short math does not collapse.
    for (src, expect_wide) in [("Hi $wide$", true), ("Hi $short$", false)] {
        let mut rt_bubble = Runtime::new(
            src.to_owned(),
            |s, _| {
                let st = MarkdownStyle::neutral(false);
                col().size(600.0, 200.0).child(
                    col().max_w(240.0).key("bubble").child(
                        Markdown::new(s).inline_math_renderer(wide_inline_math).render(&st).key("md"),
                    ),
                )
            },
            (600.0, 200.0),
            Env::new(false, 1.0),
        );
        rt_bubble.frame(0.0);
        let bubble = rt_bubble.elements().into_iter().find(|e| e.key.as_deref() == Some("bubble")).expect("bubble");
        assert!(bubble.rect[2] <= 240.5, "{src}: bubble widened past max_w: {:?}", bubble.rect);
        assert!(bubble.rect[2] >= 20.0, "{src}: bubble collapsed: {:?}", bubble.rect);
        let img = rt_bubble.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("bubble image");
        if expect_wide {
            assert!(img.clip[2] <= bubble.rect[0] + bubble.rect[2] + 0.5, "{src}: clip {:?}", img.clip);
        } else {
            assert!(img.rect[0] + img.rect[2] <= img.clip[2] + 2.5, "{src}: short math clipped: rect={:?} clip={:?}", img.rect, img.clip);
        }
    }

    // 4. Windowed Markdown also clips wide inline math horizontally.
    let mut win_doc = String::from("First $wide$ end\n\n");
    for i in 0..40 {
        win_doc.push_str(&format!("Paragraph {i}.\n\n"));
    }
    let mut rt_win = Runtime::new(
        win_doc,
        |src, _| {
            let st = MarkdownStyle::neutral(false);
            col().size(600.0, 300.0).scroll(rune::ScrollSpec::default()).child(
                col().w(240.0).child(
                    Markdown::new(src).windowed(true).inline_math_renderer(wide_inline_math).render(&st).key("md"),
                ),
            )
        },
        (600.0, 300.0),
        Env::new(false, 1.0),
    );
    rt_win.frame(0.0);
    let win_img = rt_win.instances.iter().find(|i| i.params[1] == rune::render::KIND_IMAGE).expect("windowed image");
    assert!(win_img.clip[2] <= 240.5, "windowed inline math must clip to 240: {:?}", win_img.clip);
}
