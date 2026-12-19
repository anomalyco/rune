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