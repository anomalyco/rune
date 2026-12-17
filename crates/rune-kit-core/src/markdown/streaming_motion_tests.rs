//! Tests decoupling structural streaming from streaming visual motion via
//! [`Markdown::streaming_motion`] (`anomalyco/rune#5099`).

use std::cell::Cell;
use std::rc::Rc;

use rune::{Env, GrowthSpec, Runtime, col};

use super::memo::{block_builds, reset_block_builds};
use super::render::test_renderer;
use super::*;

struct StreamState {
    src: String,
    motion: bool,
}

fn assert_still<S: 'static>(rt: &Runtime<S>, context: &str) {
    assert!(!rt.animating, "{context}: runtime must not animate");
    for e in rt.elements().into_iter().filter(|e| !e.exiting) {
        assert!(!e.moving, "{context}: element {:?} ({}) must not be moving", e.key, e.path);
        assert!(!e.revealing, "{context}: element {:?} ({}) must not be revealing", e.key, e.path);
        // A drawing's pieces are placed by an offset inside its fit: the presented rect includes
        // that offset while the layout target does not, so motion above is the check that counts.
        if e.path.contains("/diagram/fit/") {
            continue;
        }
        for axis in 0..4 {
            assert!(
                (e.rect[axis] - e.target[axis]).abs() < 1e-2,
                "{context}: element {:?} ({}) rect {:?} must match target {:?}",
                e.key,
                e.path,
                e.rect,
                e.target,
            );
        }
    }
}

#[cfg(feature = "mermaid")]
#[test]
fn streaming_without_motion_holds_open_mermaid_fence_and_renders_still_diagram() {
    let run = |motion: bool| {
        let mut rt = Runtime::new(
            StreamState { src: "```mermaid\nflowchart TD\n".to_owned(), motion },
            |s: &StreamState, _| {
                col().size(680.0, 800.0).child(
                    Markdown::new(s.src.as_str())
                        .streaming(true)
                        .streaming_motion(s.motion)
                        .render(&MarkdownStyle::neutral(true))
                        .key("md"),
                )
            },
            (720.0, 800.0),
            Env::new(true, 1.0),
        );

        // Phase 1: open undrawable Mermaid fence holds an empty placeholder (never flashes source).
        rt.frame(0.0);
        let keys0: Vec<String> = rt.elements().into_iter().filter(|e| !e.exiting).filter_map(|e| e.key).collect();
        assert!(!keys0.iter().any(|k| k == "source"), "motion={motion}: open undrawable fence must not flash raw source: {keys0:?}");
        assert!(!keys0.iter().any(|k| k == "diagram" || k == "card"), "motion={motion}: undrawable fence must stay empty: {keys0:?}");

        // Phase 2: first drawable edge arrives.
        rt.update(|s, _| s.src.push_str("  A[Start] --> B[Next]\n"));
        let anim_mount = rt.frame(1.0 / 60.0);
        let elems1 = rt.elements();
        assert!(elems1.iter().any(|e| !e.exiting && e.key.as_deref() == Some("card")), "motion={motion}: drawable fence mounts card");
        assert!(elems1.iter().any(|e| !e.exiting && e.key.as_deref() == Some("diagram")), "motion={motion}: drawable fence mounts diagram");
        assert!(!elems1.iter().any(|e| !e.exiting && e.key.as_deref() == Some("source")), "motion={motion}: drawable fence never falls back to source");

        if !motion {
            assert!(!anim_mount, "streaming_motion(false) must not animate diagram mount");
            let card = elems1.iter().find(|e| !e.exiting && e.key.as_deref() == Some("card")).expect("card");
            let diag = elems1.iter().find(|e| !e.exiting && e.key.as_deref() == Some("diagram")).expect("diagram");
            assert_eq!(card.opacity, 1.0, "still diagram card must mount at full opacity");
            assert_eq!(diag.opacity, 1.0, "still diagram must mount at full opacity");
            assert_still(&rt, "mermaid mount");
        } else {
            assert!(anim_mount && rt.animating, "default streaming(true) keeps diagram entrance motion");
        }

        // Phase 3: second edge grows the open diagram.
        rt.update(|s, _| s.src.push_str("  B --> C[Done]\n"));
        let anim_grow = rt.frame(1.0 / 60.0);
        if !motion {
            assert!(!anim_grow, "streaming_motion(false) must not animate diagram growth");
            assert_still(&rt, "mermaid grow");
        } else {
            assert!(anim_grow && rt.animating, "default streaming(true) keeps diagram growth motion");
        }

        // Phase 4: closing fence settles the diagram.
        rt.update(|s, _| s.src.push_str("```\n"));
        let anim_close = rt.frame(1.0 / 60.0);
        if !motion {
            assert!(!anim_close, "streaming_motion(false) must not animate diagram close");
            assert_still(&rt, "mermaid close");
        }
        assert!(
            rt.elements().iter().any(|e| !e.exiting && e.key.as_deref() == Some("diagram")),
            "motion={motion}: closed fence keeps rendered diagram",
        );
    };

    run(false);
    run(true);
}

#[test]
fn streaming_without_motion_uses_incremental_tail_parsing_memoization_and_highlighting() {
    // 1. Open inline tail parsing + trailing pipe hold + settled block memoization with zero motion.
    let mut rt = Runtime::new(
        "Settled paragraph one.\n\nSettled paragraph two.\n\nHello **bold".to_owned(),
        |s: &String, _| {
            col().size(680.0, 800.0).child(
                Markdown::new(s.as_str())
                    .streaming(true)
                    .streaming_motion(false)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (720.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let tail_text = rt
        .elements()
        .into_iter()
        .find(|e| e.path.ends_with("md/b2"))
        .and_then(|e| e.text)
        .unwrap_or_default();
    assert_eq!(tail_text, "Hello bold", "open emphasis tail parses as styled text without flashing markers");

    reset_block_builds();
    rt.update(|s, _| s.push_str(" words"));
    let animating = rt.frame(1.0 / 60.0);
    assert!(!animating, "streaming_motion(false) tail append must not animate");
    assert_still(&rt, "prose tail append");
    assert_eq!(block_builds(), 0, "settled earlier paragraphs must stay memoized across tail appends");

    // Trailing ambiguous table-candidate line `| a` is held while streaming.
    rt.update(|s, _| s.push_str("**\n\n| a"));
    let animating = rt.frame(1.0 / 60.0);
    assert!(!animating, "holding trailing pipe line must not animate");
    assert_still(&rt, "trailing pipe hold");
    assert!(
        !rt.elements().iter().any(|e| !e.exiting && e.text.as_deref() == Some("| a")),
        "streaming tail holds incomplete table-candidate line",
    );

    // 2. Open code fence uses streaming syntax highlighting without polluting settled syntax::CACHE.
    #[cfg(feature = "syntax")]
    {
        let settled_code = "fn settled_still_stream_fn(x: usize) -> usize { x + 7 }";
        let initial = format!("```rust\n{settled_code}\n```\n\n```rust\n");
        let mut code_rt = Runtime::new(
            initial,
            |s: &String, _| {
                col().size(680.0, 800.0).child(
                    Markdown::new(s.as_str())
                        .streaming(true)
                        .streaming_motion(false)
                        .render(&MarkdownStyle::neutral(true))
                        .key("md"),
                )
            },
            (720.0, 800.0),
            Env::new(true, 1.0),
        );
        code_rt.frame(0.0);
        assert!(crate::syntax::cache_contains(Some("rust"), settled_code));
        let stats_before = crate::syntax::cache_stats();

        for i in 0..8 {
            code_rt.update(|s, _| s.push_str(&format!("let still_{i} = {i};\n")));
            let anim = code_rt.frame(1.0 / 60.0);
            assert!(!anim, "open code fence stream with streaming_motion(false) must not animate");
            assert_still(&code_rt, "open code fence append");
        }
        assert_eq!(
            crate::syntax::cache_stats(),
            stats_before,
            "open code fence with streaming_motion(false) must keep using highlight_streaming",
        );

        let mut expected_second: String = (0..8).map(|i| format!("let still_{i} = {i};\n")).collect();
        expected_second.pop();
        code_rt.update(|s, _| s.push_str("```\n"));
        let anim = code_rt.frame(1.0 / 60.0);
        assert!(!anim, "closing code fence with streaming_motion(false) must not animate");
        assert!(
            crate::syntax::cache_contains(Some("rust"), &expected_second),
            "closed code fence settles into syntax::CACHE",
        );
    }
}

#[test]
fn streaming_without_motion_disables_growth_card_reveal_and_table_column_springs() {
    // 1. Open streaming table: keeps structural incomplete-row exclusion while disabling column springs.
    let run_table = |motion: bool| -> bool {
        let mut rt = Runtime::new(
            StreamState { src: "| A | B |\n|---|---|\n| a | b |\n| xxxxxxxxxxxxxxxxxxxxxxxxxxxx | y".to_owned(), motion },
            |s: &StreamState, _| {
                col().size(680.0, 800.0).child(
                    Markdown::new(s.src.as_str())
                        .streaming(true)
                        .streaming_motion(s.motion)
                        .render(&MarkdownStyle::neutral(true))
                        .key("md"),
                )
            },
            (720.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let c0_open = rt
            .elements()
            .into_iter()
            .find(|e| e.path.ends_with("/th/c0"))
            .expect("header col 0")
            .rect[2];

        // Finish the wide row and start a new open trailing row so `t.open` remains true.
        rt.update(|s, _| s.src.push_str("\n| z | w"));
        let anim = rt.frame(1.0 / 60.0);
        let c0_settled = rt
            .elements()
            .into_iter()
            .find(|e| e.path.ends_with("/th/c0"))
            .expect("header col 0 after row settles")
            .target[2];
        assert!(
            c0_settled > c0_open + 40.0,
            "motion={motion}: incomplete last row must stay excluded until newline ({c0_open} -> {c0_settled})",
        );
        if !motion {
            assert!(!anim, "streaming_motion(false) must not animate table column reflow");
            assert_still(&rt, "open table column widen");
        }
        anim && rt.animating
    };

    assert!(!run_table(false), "streaming_motion(false) emits zero table column spring motion");
    assert!(run_table(true), "default streaming(true) keeps open table column spring motion");

    // 2. growth_card clamping inside a GrowthSpec stack is enabled for default streaming(true)
    //    and omitted for streaming_motion(false), even inside a row that still grows.
    let check_growth_card = |initial: &str, append: &str, motion: bool| -> (f32, f32) {
        let mut rt = Runtime::new(
            StreamState { src: initial.to_owned(), motion },
            |s: &StreamState, _| {
                col().size(480.0, 800.0).growth(GrowthSpec::default()).child(
                    col().key("row").w_full().pt(12.0).streaming(true).child(
                        Markdown::new(s.src.as_str())
                            .streaming(true)
                            .streaming_motion(s.motion)
                            .render(&MarkdownStyle::neutral(true))
                            .key("md"),
                    ),
                )
            },
            (520.0, 800.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.update(|s, _| s.src.push_str(append));
        rt.frame(1.0 / 60.0);
        let code_el = rt
            .elements()
            .into_iter()
            .find(|e| !e.exiting && (e.role == "code" || e.role == "figure"))
            .expect("fenced card");
        let inst = rt
            .instances
            .iter()
            .find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && (i.rect[0] - code_el.rect[0]).abs() < 1.0
                    && (i.rect[1] - code_el.rect[1]).abs() < 1.0
                    && (i.rect[2] - code_el.rect[2]).abs() < 1.0
            })
            .expect("card KIND_RECT instance");
        // The inspector's rect is the painted card, already clamped to the row.
        // Compare the submitted height with the full layout destination.
        assert!((inst.rect[3] - code_el.rect[3]).abs() < 1.0, "inspected and painted card heights disagree");
        (inst.rect[3], code_el.target[3])
    };

    let mut code_lines = String::new();
    let mut diff_lines = String::new();
    for i in 1..20 {
        code_lines.push_str(&format!("let row_{i} = {i};\n"));
        diff_lines.push_str(&format!("+let diff_{i} = {i};\n"));
    }

    let (code_h_on, code_full_on) = check_growth_card("```rust\nlet row_0 = 0;\n", &code_lines, true);
    let (code_h_off, code_full_off) = check_growth_card("```rust\nlet row_0 = 0;\n", &code_lines, false);
    assert!(code_h_on < code_full_on - 20.0, "default streaming(true) clamps code card via growth_card ({code_h_on} vs {code_full_on})");
    assert!((code_h_off - code_full_off).abs() < 1.0, "streaming_motion(false) omits growth_card on code card ({code_h_off} vs {code_full_off})");

    let (diff_h_on, diff_full_on) = check_growth_card("```diff\n+let diff_0 = 0;\n", &diff_lines, true);
    let (diff_h_off, diff_full_off) = check_growth_card("```diff\n+let diff_0 = 0;\n", &diff_lines, false);
    assert!(diff_h_on < diff_full_on - 20.0, "default streaming(true) clamps diff card via growth_card ({diff_h_on} vs {diff_full_on})");
    assert!((diff_h_off - diff_full_off).abs() < 1.0, "streaming_motion(false) omits growth_card on diff card ({diff_h_off} vs {diff_full_off})");

    #[cfg(feature = "mermaid")]
    {
        let (painted, full) = check_growth_card("```mermaid\nflowchart TD\nA-->B\n", "B-->C\nC-->D\nD-->E\n", false);
        assert!((painted - full).abs() < 1.0, "motion off still clamps the diagram ({painted} vs {full})");
    }
}

#[test]
fn streaming_motion_hashes_into_memo_and_cache_keys() {
    let style = MarkdownStyle::neutral(true);
    let hash_for = |md: Markdown| {
        let r = test_renderer(&md, &style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        r.base_hash()
    };

    let h_stream_on = hash_for(Markdown::new("hi").streaming(true));
    let h_stream_off = hash_for(Markdown::new("hi").streaming(true).streaming_motion(false));
    let h_stream_off_reordered = hash_for(Markdown::new("hi").streaming_motion(false).streaming(true));
    let h_static_on = hash_for(Markdown::new("hi"));
    let h_static_off = hash_for(Markdown::new("hi").streaming_motion(false));

    assert_ne!(h_stream_on, h_stream_off, "streaming_motion must differentiate streaming memo base_hash");
    assert_eq!(h_stream_off, h_stream_off_reordered, "streaming and streaming_motion must be order-independent");
    assert_ne!(h_static_on, h_static_off, "streaming_motion must differentiate static memo base_hash");

    // Toggling streaming_motion on a live non-streaming Runtime invalidates whole-doc memo (RENDERS).
    struct Toggle {
        streaming: bool,
        motion: bool,
    }
    let mut rt = Runtime::new(
        Toggle { streaming: false, motion: true },
        |s: &Toggle, _| {
            col().w(480.0).child(
                Markdown::new("```diff\n+one\n```\n\nSettled paragraph.\n\nTail")
                    .streaming(s.streaming)
                    .streaming_motion(s.motion)
                    .render(&MarkdownStyle::neutral(true))
                    .key("md"),
            )
        },
        (520.0, 400.0),
        Env::new(true, 1.0),
    );
    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    let r0 = RENDERS.with(Cell::get);
    rt.update(|s, tx| {
        tx.instant();
        s.motion = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(RENDERS.with(Cell::get) > r0, "toggling streaming_motion must miss whole-doc can_cache memo");

    // Toggling streaming_motion while streaming invalidates settled block memos.
    rt.update(|s, tx| {
        tx.instant();
        s.streaming = true;
        s.motion = true;
    });
    rt.frame(1.0 / 60.0);
    reset_block_builds();
    rt.update(|s, tx| {
        tx.instant();
        s.motion = false;
    });
    rt.frame(1.0 / 60.0);
    assert!(block_builds() > 0, "toggling streaming_motion while streaming must rebuild settled blocks");
}

#[test]
fn non_finite_reveal_durations_are_ignored_and_never_spin_infinite_animation() {
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let default_md = Markdown::new("Hello world").reveal(bad);
        assert_eq!(default_md.reveal, -1.0, "non-finite reveal({bad}) must keep default unset duration");
        assert_eq!(default_md.reveal_unit, rune::RevealUnit::Word);

        let kept_md = Markdown::new("Hello world").reveal(0.25).reveal(bad);
        assert_eq!(kept_md.reveal, 0.25, "non-finite reveal({bad}) must preserve prior duration");

        let graph_default = Markdown::new("Hello world").reveal_graphemes(bad);
        assert_eq!(graph_default.reveal, -1.0, "non-finite reveal_graphemes({bad}) must keep default duration");
        assert_eq!(graph_default.reveal_unit, rune::RevealUnit::Grapheme);

        let graph_kept = Markdown::new("Hello world").reveal(0.25).reveal_graphemes(bad);
        assert_eq!(graph_kept.reveal, 0.25, "non-finite reveal_graphemes({bad}) must preserve prior duration");
        assert_eq!(graph_kept.reveal_unit, rune::RevealUnit::Grapheme);

        for grapheme in [false, true] {
            let mut rt = Runtime::new(
                ("Hello".to_owned(), bad, grapheme),
                |st: &(String, f32, bool), _| {
                    let md = Markdown::new(st.0.as_str());
                    let md = if st.2 { md.reveal_graphemes(st.1) } else { md.reveal(st.1) };
                    col().w(360.0).child(md.render(&MarkdownStyle::neutral(true)).key("md"))
                },
                (400.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.frame(0.0);
            rt.update(|st, _| st.0.push_str(" world"));
            let anim = rt.frame(1.0 / 60.0);
            assert!(!anim, "reveal({bad}, grapheme={grapheme}) must not spin an animation on append");
            assert_still(&rt, "non-finite reveal");
        }
    }

    assert_eq!(Markdown::new("Hello").reveal(-0.5).reveal, 0.0);
    assert_eq!(Markdown::new("Hello").reveal_graphemes(-0.5).reveal, 0.0);
    assert_eq!(Markdown::new("Hello").reveal_graphemes(0.125).reveal, 0.125);
}