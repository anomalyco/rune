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
