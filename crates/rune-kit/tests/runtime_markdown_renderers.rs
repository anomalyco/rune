//! End-to-end integration tests for process-wide runtime Markdown diagram/math/fence renderers
//! and non-generic GPU effect entry points in `rune-kit`.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::{Color, Cx, El, Env, InlineImage, Pixels, Runtime, col, el, text};
use rune_kit::fx::{self, Fx, FxFn};
use rune_kit::markdown::{
    FenceContext, InlineMathContext, MarkdownStyle, RendererClient, has_diagram_renderer,
    has_fence_renderer, has_inline_math_renderer, has_math_renderer, install_diagram_renderer,
    install_fence, install_fence_placeholder, install_inline_math_renderer, install_math_renderer,
    renderer_generation, uninstall_diagram_renderer, uninstall_fence, uninstall_fence_placeholder,
    uninstall_inline_math_renderer, uninstall_math_renderer,
};
use rune_kit::Markdown;

fn runtime_diagram(src: &str, ctx: &FenceContext<'_>) -> Option<El> {
    if src.trim().starts_with("flowchart") {
        Some(
            col()
                .key("runtime-diagram")
                .role("figure")
                .label(format!("rt-diagram:{}:{}", ctx.language, src.trim()))
                .child(text(format!("RT_DIAG {}", src.trim()))),
        )
    } else {
        None
    }
}

fn runtime_math(src: &str, ctx: &FenceContext<'_>) -> Option<El> {
    if src.trim().contains("BAD") {
        return None;
    }
    Some(
        el().key("runtime-math")
            .role("img")
            .label(format!("rt-math:{}:{}", ctx.language, src.trim()))
            .child(text(format!("RT_MATH {}", src.trim()))),
    )
}

fn runtime_inline_math(raw: &str, _ctx: &InlineMathContext<'_>) -> Option<InlineImage> {
    let pixels = Pixels::new();
    pixels.set(4, 4, vec![255u8; 4 * 4 * 4]);
    Some(InlineImage::new(pixels, 12.0, 9.0, 2.0).label(format!("rt-inline:{raw}")))
}

fn runtime_chart(src: &str, _ctx: &FenceContext<'_>) -> Option<El> {
    Some(
        el().key("runtime-chart")
            .role("figure")
            .label(format!("rt-chart:{}", src.trim()))
            .child(text(format!("RT_CHART {}", src.trim()))),
    )
}

fn runtime_placeholder(_src: &str, ctx: &FenceContext<'_>) -> Option<El> {
    Some(
        el().key(format!("pending-{}", ctx.language))
            .role("status")
            .label(format!("Pending {}", ctx.language))
            .child(text("Pending...")),
    )
}

#[test]
fn global_runtime_markdown_renderers_wake_and_redraw_open_document() {
    let client = RendererClient::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_cb = Arc::clone(&wakes);
    client.set_waker(Arc::new(move || {
        wakes_cb.fetch_add(1, Ordering::SeqCst);
    }));
    assert!(!client.changed());

    let doc = concat!(
        "Equation $e^x$ inline.\n\n",
        "```mermaid\nflowchart TD\n  A --> B\n```\n\n",
        "```mermaid\nunknown_kind\n```\n\n",
        "```math\nx^2 + y^2\n```\n\n",
        "```latex\nBAD\n```\n\n",
        "```chart\n10,20,30\n```\n"
    )
    .to_owned();

    #[allow(clippy::ptr_arg)]
    fn view(src: &String, _: &mut Cx<String>) -> El {
        let st = MarkdownStyle::neutral(false);
        col().w(680.0).child(Markdown::new(src).render(&st).key("md"))
    }

    install_fence_placeholder("chart", runtime_placeholder);
    let mut rt = Runtime::new(doc, view, (680.0, 900.0), Env::new(false, 1.0));
    rt.frame(0.0);

    let before_keys: Vec<String> = rt.elements().into_iter().filter_map(|e| e.key).collect();
    assert!(before_keys.iter().any(|k| k == "pending-chart"), "placeholder before install: {before_keys:?}");
    assert!(!before_keys.iter().any(|k| k == "runtime-diagram"));
    assert!(!before_keys.iter().any(|k| k == "runtime-math"));
    assert!(!before_keys.iter().any(|k| k == "runtime-chart"));

    let gen_before = renderer_generation();
    install_diagram_renderer(runtime_diagram);
    install_math_renderer(runtime_math);
    install_inline_math_renderer(runtime_inline_math);
    install_fence("chart", runtime_chart);

    assert!(renderer_generation() > gen_before);
    assert!(has_diagram_renderer());
    assert!(has_math_renderer());
    assert!(has_inline_math_renderer());
    assert!(has_fence_renderer("CHART"));
    assert!(client.changed());
    assert!(!client.changed());
    assert!(wakes.load(Ordering::SeqCst) >= 4);

    rt.invalidate();
    rt.frame(1.0 / 60.0);

    let after = rt.elements();
    let after_keys: Vec<&str> = after.iter().filter(|e| !e.exiting).filter_map(|e| e.key.as_deref()).collect();
    assert!(after_keys.contains(&"runtime-diagram"), "mermaid redrawn: {after_keys:?}");
    assert!(after_keys.contains(&"source"), "unsupported mermaid falls back to code: {after_keys:?}");
    assert!(after_keys.contains(&"runtime-math"), "math fence redrawn: {after_keys:?}");
    assert!(after_keys.contains(&"runtime-chart"), "chart fence redrawn: {after_keys:?}");
    assert!(!after_keys.contains(&"pending-chart"), "placeholder replaced after install");
    assert!(
        after.iter().any(|e| e.role == "code"),
        "BAD latex fence returned None and fell back to code block"
    );
    let a11y = rt.a11y_json();
    assert!(
        a11y.contains("rt-inline:$e^x$"),
        "inline math redrawn with runtime InlineImage: {a11y}"
    );

    assert!(uninstall_diagram_renderer());
    assert!(uninstall_math_renderer());
    assert!(uninstall_inline_math_renderer());
    assert!(uninstall_fence("chart"));
    assert!(uninstall_fence_placeholder("chart"));
    assert!(!has_diagram_renderer());
    assert!(!has_math_renderer());
    assert!(!has_inline_math_renderer());
    assert!(!has_fence_renderer("chart"));

    rt.invalidate();
    rt.frame(2.0 / 60.0);
    let final_keys: Vec<String> = rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.key).collect();
    assert!(!final_keys.iter().any(|k| k == "runtime-diagram"));
    assert!(!final_keys.iter().any(|k| k == "runtime-math"));
    assert!(!final_keys.iter().any(|k| k == "runtime-chart"));
}

#[test]
fn non_generic_fx_entry_matches_direct_el_effect() {
    const MARK: u32 = 777;

    fn decorate(node: El) -> El {
        node.effect(MARK)
            .effect_bleed(6.0)
            .effect_data([2.0, 4.0, 6.0, 8.0])
            .effect_fallback(Color::WHITE)
    }

    fn fx_view(_: &(), _: &mut Cx<()>) -> El {
        let entry: FxFn = decorate;
        let wrapper = Fx::from_fn(entry);
        col().size(160.0, 80.0).child(wrapper.apply(el().size(64.0, 32.0)))
    }

    fn direct_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(160.0, 80.0).child(
            el().size(64.0, 32.0)
                .effect(MARK)
                .effect_bleed(6.0)
                .effect_data([2.0, 4.0, 6.0, 8.0])
                .effect_fallback(Color::WHITE),
        )
    }

    let mut rt_fx = Runtime::new((), fx_view, (160.0, 80.0), Env::new(true, 1.0));
    let mut rt_direct = Runtime::new((), direct_view, (160.0, 80.0), Env::new(true, 1.0));
    rt_fx.frame(0.0);
    rt_direct.frame(0.0);

    let a = rt_fx.effect_slot(MARK).expect("fx slot");
    let b = rt_direct.effect_slot(MARK).expect("direct slot");
    assert_eq!(a.mark, b.mark);
    assert_eq!(a.rect, b.rect);
    assert_eq!(a.data, b.data);
    assert_eq!(a.scale, b.scale);

    fx::install_fn("kit-test-glow", decorate);
    assert!(fx::is_installed("kit-test-glow"));
    assert!(fx::uninstall("kit-test-glow"));
}