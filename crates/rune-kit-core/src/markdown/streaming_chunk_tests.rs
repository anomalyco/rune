//! Regression and scaling tests for hierarchical settled-prefix memo chunking and in-place stream
//! parse extension in [`Markdown::streaming`] (`anomalyco/rune#3899`).

use rune::{Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, col, row};

use super::cache::stream_cached_with_chunks;
use super::memo::{block_builds, reset_block_builds};
use super::render::{memo_lookups, reset_memo_lookups};
use super::*;

fn numbered_paragraphs(n: usize) -> String {
    let mut src: String = (0..n)
        .map(|i| format!("P{i:04}: Check **Markdown** text and keep the original content.\n\n"))
        .collect();
    src.push_str("CURRENT: hello");
    src
}

fn find_by_key<S: 'static>(rt: &Runtime<S>, key: &str) -> rune::ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
}

#[test]
fn streaming_append_memo_lookups_coalesce_into_two_level_chunks_with_zero_rebuilds() {
    let measure_append = |settled_count: usize| -> (usize, usize, String) {
        let src = numbered_paragraphs(settled_count);
        let mut rt = Runtime::new(
            src,
            |s: &String, _| {
                let md = Markdown::new(s.as_str())
                    .streaming(true)
                    .autolink(false)
                    .selectable(true)
                    .reveal(0.0)
                    .build(&Kit::neutral(true))
                    .key("md");
                col().key("viewport").w_full().h_full().scroll(ScrollSpec::stick_bottom()).child(md)
            },
            (1100.0, 760.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        reset_block_builds();
        reset_memo_lookups();
        rt.update(|s, tx| {
            s.push_str(" Z01");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        let tail_key = format!("b{settled_count}");
        let tail_text = find_by_key(&rt, &tail_key).text.unwrap_or_default();
        (block_builds(), memo_lookups(), tail_text)
    };

    // 512 settled paragraphs = 16 full 32-block leaves (0 full 1,024-block groups).
    let (builds_512, lookups_512, tail_512) = measure_append(512);
    assert_eq!(builds_512, 0, "512 settled blocks must not rebuild on tail append");
    assert_eq!(lookups_512, 16, "512 settled blocks coalesce into 16 leaf memos");
    assert_eq!(tail_512, "CURRENT: hello Z01");

    // 2,048 settled paragraphs = 2 full 1,024-block groups -> ONLY 2 memo lookups (fewer than 512!).
    let (builds_2048, lookups_2048, tail_2048) = measure_append(2048);
    assert_eq!(builds_2048, 0, "2,048 settled blocks must not rebuild on tail append");
    assert_eq!(lookups_2048, 2, "2,048 settled blocks coalesce into 2 group memos");
    assert_eq!(tail_2048, "CURRENT: hello Z01");

    // 1,057 settled paragraphs = 1 group (1024) + 1 leaf (32) + 1 block (1) = 3 lookups.
    let (builds_mix, lookups_mix, tail_mix) = measure_append(1057);
    assert_eq!(builds_mix, 0, "1,057 settled blocks must not rebuild on tail append");
    assert_eq!(lookups_mix, 3, "1,057 settled blocks = 1 group + 1 leaf + 1 block memo");
    assert_eq!(tail_mix, "CURRENT: hello Z01");
}

#[test]
fn crossing_leaf_and_group_boundaries_keeps_stable_block_paths() {
    let mut rt = Runtime::new(
        numbered_paragraphs(63),
        |s: &String, _| {
            col().w(680.0).child(Markdown::new(s.as_str()).streaming(true).build(&Kit::neutral(true)).key("md"))
        },
        (720.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let b0_before = find_by_key(&rt, "b0").path;
    let b32_before = find_by_key(&rt, "b32").path;
    assert!(b0_before.ends_with("/md/g0/c0/b0"), "got {b0_before}");
    assert!(b32_before.ends_with("/md/g0/c1/b32"), "got {b32_before}");

    // Sealing leaf c1 (63 -> 64 settled) must keep identical paths for every earlier block.
    rt.update(|s, _| s.push_str("\n\nNext paragraph"));
    rt.frame(1.0 / 60.0);
    assert_eq!(find_by_key(&rt, "b0").path, b0_before);
    assert_eq!(find_by_key(&rt, "b32").path, b32_before);
    assert!(find_by_key(&rt, "b64").path.ends_with("/md/g0/c2/b64"));

    // Subsequent append to b64 rebuilds zero settled blocks and reuses c0 + c1 (2 lookups).
    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, _| s.push_str(" tail"));
    rt.frame(2.0 / 60.0);
    assert_eq!(block_builds(), 0);
    assert_eq!(memo_lookups(), 2);

    // Crossing the 1,024-block group boundary keeps b0 and b32 paths unchanged.
    rt.update(|s, _| *s = numbered_paragraphs(1023));
    rt.frame(3.0 / 60.0);
    let b0_pre_group = find_by_key(&rt, "b0").path;
    let b1022_pre_group = find_by_key(&rt, "b1022").path;
    rt.update(|s, _| s.push_str("\n\nGroup one starts"));
    rt.frame(4.0 / 60.0);
    assert_eq!(find_by_key(&rt, "b0").path, b0_pre_group);
    assert_eq!(find_by_key(&rt, "b1022").path, b1022_pre_group);
    assert!(find_by_key(&rt, "b1024").path.ends_with("/md/g1/c0/b1024"));

    // Appending inside g1 reuses g0 as a single memo (1 lookup, 0 settled builds).
    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, _| s.push_str(" more"));
    rt.frame(5.0 / 60.0);
    assert_eq!(block_builds(), 0);
    assert_eq!(memo_lookups(), 1);
}

#[test]
fn in_place_stream_cache_extension_reuses_settled_vec_allocations() {
    let dialect = Dialect { autolink: false, ..Dialect::default() };
    let mut src = numbered_paragraphs(200);
    let ptrs_1 = {
        let ((blocks, _, _, _, maps), meta, _) = stream_cached_with_chunks(&src, dialect);
        (blocks.as_ptr(), maps.as_ptr(), meta.as_ptr())
    };
    src.push_str(" A1");
    let ptrs_2 = {
        let ((blocks, _, _, _, maps), meta, _) = stream_cached_with_chunks(&src, dialect);
        (blocks.as_ptr(), maps.as_ptr(), meta.as_ptr())
    };
    src.push_str(" B2");
    let ptrs_3 = {
        let ((blocks, _, _, _, maps), meta, _) = stream_cached_with_chunks(&src, dialect);
        (blocks.as_ptr(), maps.as_ptr(), meta.as_ptr())
    };
    assert_eq!(ptrs_1, ptrs_2, "same-block streaming append must extend cached Vecs in place");
    assert_eq!(ptrs_2, ptrs_3, "subsequent append must keep reusing the same Vec buffers");
}

#[test]
fn chunked_streaming_layout_matches_flat_rendering_pixel_for_pixel() {
    let mut src = String::new();
    for i in 0..70 {
        match i % 9 {
            0 => src.push_str(&format!("# Heading {i}\n\n")),
            1 => src.push_str(&format!("Paragraph {i} with **bold**, *em*, and `inline_code`.\n\n")),
            2 => src.push_str(&format!("## Subheading {i}\n\n")),
            3 => src.push_str(&format!("- item {i}a\n- item {i}b\n\n")),
            4 => src.push_str(&format!("> quoted block {i} text\n\n")),
            5 => src.push_str(&format!("```rust\nlet x_{i} = {i};\n```\n\n")),
            6 => src.push_str("---\n\n"),
            7 => src.push_str("مرحبا بالعالم\n\n"),
            _ => src.push_str("12345\n\n"),
        }
    }
    src.push_str("Final settled text line");

    let build_rt = |streaming: bool| {
        let mut rt = Runtime::new(
            (src.clone(), streaming),
            |(s, st), _| {
                let style = MarkdownStyle::from_kit(&Kit::neutral(true)).prose_width(520.0).prose_center(true);
                col().w(720.0).child(Markdown::new(s.as_str()).streaming(*st).selectable(true).render(&style).key("md"))
            },
            (720.0, 6000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };

    let flat = build_rt(false);
    let chunked = build_rt(true);
    for i in 0..71 {
        let key = format!("b{i}");
        let fr = find_by_key(&flat, &key).rect;
        let cr = find_by_key(&chunked, &key).rect;
        for axis in 0..4 {
            assert!(
                (fr[axis] - cr[axis]).abs() < 0.01,
                "block {key} rect[{axis}] drifted: flat={fr:?} vs chunked={cr:?}"
            );
        }
    }
}

#[test]
fn chunk_memos_invalidate_on_options_prefix_edit_truncation_and_late_ref_def() {
    struct State {
        src: String,
        dark: bool,
        selectable: bool,
        drag_selection: bool,
        autolink: bool,
        inline_code_pad: f32,
        reveal: f32,
    }
    let mut src = String::from("See [late-ref] here.\n\nVisit https://example.com today.\n\nUse `code` chip.\n\n");
    for i in 3..70 {
        src.push_str(&format!("Settled paragraph {i}.\n\n"));
    }
    src.push_str("Tail word");

    let mut rt = Runtime::new(
        State { src, dark: true, selectable: true, drag_selection: true, autolink: false, inline_code_pad: 3.5, reveal: 0.0 },
        |s: &State, _| {
            let style = MarkdownStyle::from_kit(&Kit::neutral(s.dark)).inline_code_pad(s.inline_code_pad);
            col().w(680.0).child(
                Markdown::new(s.src.as_str())
                    .streaming(true)
                    .selectable(s.selectable)
                    .drag_selection(s.drag_selection)
                    .autolink(s.autolink)
                    .reveal(s.reveal)
                    .on_link(|_: &mut State, _| {})
                    .render(&style)
                    .key("md"),
            )
        },
        (720.0, 3200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    fn step(rt: &mut Runtime<State>, t: &mut f64, f: impl FnOnce(&mut State)) -> usize {
        reset_block_builds();
        rt.update(|s, _| f(s));
        rt.frame(*t);
        *t += 1.0 / 60.0;
        block_builds()
    }
    let mut t = 1.0 / 60.0;

    assert_eq!(step(&mut rt, &mut t, |s| s.src.push_str(" one")), 0, "steady-state append hits chunk memos");
    assert!(step(&mut rt, &mut t, |s| s.dark = false) >= 64, "dark/light theme change must invalidate chunks");
    assert!(step(&mut rt, &mut t, |s| s.drag_selection = false) >= 64, "drag_selection change must invalidate chunks");
    assert!(step(&mut rt, &mut t, |s| s.selectable = false) >= 64, "selectable change must invalidate chunks");
    assert!(step(&mut rt, &mut t, |s| s.autolink = true) >= 64, "autolink toggle must invalidate chunks");
    assert!(
        rt.find("https://example.com").is_some(),
        "autolink(true) must turn bare URL inside settled chunk c0 into a link"
    );
    assert!(step(&mut rt, &mut t, |s| s.inline_code_pad = 8.0) >= 64, "inline_code_pad change must invalidate chunks");
    assert!(step(&mut rt, &mut t, |s| s.reveal = 0.15) >= 64, "reveal change must invalidate chunks");
    assert_eq!(step(&mut rt, &mut t, |s| s.src.push_str(" two")), 0, "append under active reveal keeps settled chunks memoised");

    let strip_isolates = |s: &str| s.replace(['\u{2066}', '\u{2069}'], "");

    // Prefix edit inside c0 (blocks 0..32) rebuilds ONLY c0 (32 blocks), leaving c1 (32..64) cached!
    let edit_builds = step(&mut rt, &mut t, |s| {
        s.src = s.src.replacen("See [late-ref] here.", "Updated [late-ref] here.", 1);
    });
    assert_eq!(edit_builds, 32, "editing block 0 must invalidate only leaf c0, not c1");
    assert_eq!(find_by_key(&rt, "b0").text.as_deref().map(strip_isolates).as_deref(), Some("Updated [late-ref] here."));

    // Late reference-link definition split across two appends (`]` then `:`) invalidates b0's chunk!
    assert_eq!(step(&mut rt, &mut t, |s| s.src.push_str("\n\n[late-ref]")), 1, "only newly settled tail paragraph builds before ':' arrives");
    let ref_builds = step(&mut rt, &mut t, |s| s.src.push_str(": https://example.org/resolved"));
    assert!(ref_builds > 0, "late reference definition must invalidate chunk holding [late-ref]");
    assert_eq!(find_by_key(&rt, "b0").text.as_deref().map(strip_isolates).as_deref(), Some("Updated late-ref here."));
    assert!(
        rt.find("https://example.org/resolved").is_some(),
        "resolved late reference link must render as a link"
    );

    // Truncating below LEAF_SIZE cleanly collapses back to flat layout with zero stale blocks.
    step(&mut rt, &mut t, |s| s.src = "One\n\nTwo\n\nThree".into());
    assert!(find_by_key(&rt, "b0").path.ends_with("/md/b0"));
    assert!(rt.elements().iter().all(|e| e.exiting || e.key.as_deref() != Some("b3")));
}

#[test]
fn two_identical_streaming_markdown_widgets_do_not_collide_or_warn() {
    let _verify = rune::memo::verify::guard_region_verify(rune::memo::MemoVerifyMode::WARN);
    let base = numbered_paragraphs(70);
    let mut rt = Runtime::new(
        (base.clone(), base),
        |(a, b): &(String, String), _| {
            let k = Kit::neutral(true);
            row()
                .w_full()
                .child(col().w(500.0).child(Markdown::new(a.as_str()).streaming(true).build(&k).key("left")))
                .child(col().w(500.0).child(Markdown::new(b.as_str()).streaming(true).build(&k).key("right")))
        },
        (1040.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(rune::memo::region_warnings().is_empty(), "expected zero memo warnings on initial build");

    reset_block_builds();
    rt.update(|(_, b), _| b.push_str(" RIGHT"));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled chunks in both identical widgets must stay cached");
    assert!(rune::memo::region_warnings().is_empty(), "expected zero memo warnings after append");

    let left_tail = rt.elements().into_iter().find(|e| e.path.ends_with("/left/g0/c2/b70")).unwrap();
    let right_tail = rt.elements().into_iter().find(|e| e.path.ends_with("/right/g0/c2/b70")).unwrap();
    assert_eq!(left_tail.text.as_deref(), Some("CURRENT: hello"));
    assert_eq!(right_tail.text.as_deref(), Some("CURRENT: hello RIGHT"));
}

#[test]
fn cross_chunk_selection_and_copy_source_work() {
    let mut src = String::new();
    for i in 0..70 {
        src.push_str(&format!("Line {i:02} with **bold**.\n\n"));
    }
    src.push_str("End line");

    let run = |copy_source: bool| {
        let mut rt = Runtime::new(
            (src.clone(), copy_source),
            |(s, cs): &(String, bool), _| {
                col().w(600.0).child(
                    Markdown::new(s.as_str())
                        .streaming(true)
                        .selectable(true)
                        .copy_source(*cs)
                        .build(&Kit::neutral(true))
                        .key("md"),
                )
            },
            (600.0, 4000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);

        // Drag across the c0 -> c1 chunk boundary (b30 in c0 to b34 in c1).
        let r30 = find_by_key(&rt, "b30").rect;
        let r34 = find_by_key(&rt, "b34").rect;
        rt.pointer_down(r30[0] + 1.0, r30[1] + r30[3] * 0.5);
        rt.pointer_move(r34[0] + r34[2] - 1.0, r34[1] + r34[3] * 0.5);
        rt.pointer_up(r34[0] + r34[2] - 1.0, r34[1] + r34[3] * 0.5);
        rt.frame(1.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(2.0 / 60.0);
        let partial = clipboard.text().map(|t| t.to_string()).unwrap_or_default();

        // Cmd+A copies the entire chunked document verbatim / drawn.
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(3.0 / 60.0);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(4.0 / 60.0);
        let whole = clipboard.text().map(|t| t.to_string()).unwrap_or_default();
        (partial, whole)
    };

    let (drawn_partial, drawn_whole) = run(false);
    assert!(drawn_partial.contains("Line 30 with bold."), "got {drawn_partial:?}");
    assert!(drawn_partial.contains("Line 31 with bold."), "got {drawn_partial:?}");
    assert!(drawn_partial.contains("Line 32 with bold."), "got {drawn_partial:?}");
    assert!(drawn_partial.contains("Line 34 with bold."), "got {drawn_partial:?}");
    assert!(drawn_whole.starts_with("Line 00 with bold."));
    assert!(drawn_whole.ends_with("End line"));

    let (src_partial, src_whole) = run(true);
    let expected_partial = (30..=34)
        .map(|i| format!("Line {i:02} with **bold**."))
        .collect::<Vec<_>>()
        .join("\n\n");
    assert_eq!(src_partial, expected_partial);
    assert_eq!(src_whole, src);
}
#[test]
fn markdown_grapheme_reveal_and_trailing_caret_track_across_styled_runs_and_paragraphs() {
    struct MdRevealState {
        src: String,
        grapheme: bool,
        cursor: rune::Live<[f32; 4]>,
    }

    let view = |s: &MdRevealState, _: &mut rune::Cx<MdRevealState>| -> rune::El {
        let mut md = Markdown::new(&s.src).streaming(true).reveal_caret_into(&s.cursor);
        md = if s.grapheme {
            md.reveal_graphemes(0.16)
        } else {
            md.reveal(0.16)
        };
        col().w(200.0).h(500.0).child(md.build(&Kit::neutral(true)).key("md"))
    };

    // 1. Word-mode Markdown prose with styled runs and multiple paragraphs: caret advances
    //    frame-by-frame without new chunks across soft wraps and paragraph boundaries.
    let mut rt = Runtime::new(
        MdRevealState {
            src: String::new(),
            grapheme: false,
            cursor: rune::Live::new([0.0; 4]),
        },
        view,
        (200.0, 500.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);

    rt.update(|s, _| {
        s.src = "we can still reach the **station** before the `last` train leaves\n\nuntil we see the lights on the platform".to_owned();
    });
    rt.frame(1.0 / 60.0);
    let early = rt.reveal_caret("md").expect("early markdown reveal caret");
    assert_eq!(early, rt.state.cursor.get());

    let mut ys = vec![(early[1] * 10.0).round() as i32];
    for _ in 0..50 {
        rt.frame(1.0 / 60.0);
        let c = rt.reveal_caret("md").expect("markdown reveal caret");
        assert_eq!(c, rt.state.cursor.get());
        ys.push((c[1] * 10.0).round() as i32);
    }
    ys.dedup();
    assert!(
        ys.len() >= 3,
        "Markdown reveal caret advances across wrapped lines and paragraph boundary without new chunks: {ys:?}"
    );
    let settled = rt.reveal_caret("md").unwrap();
    assert!(settled[1] > early[1], "Markdown caret settled in second paragraph: {early:?} -> {settled:?}");

    // 2. Grapheme-mode Markdown prose advances through unspaced CJK and punctuation bursts.
    let mut gr = Runtime::new(
        MdRevealState {
            src: String::new(),
            grapheme: true,
            cursor: rune::Live::new([0.0; 4]),
        },
        view,
        (160.0, 500.0),
        Env::new(true, 1.0),
    );
    gr.frame(0.0);
    gr.frame(1.0 / 60.0);

    gr.update(|s, _| s.src = "山河日月".repeat(24));
    gr.frame(1.0 / 60.0);
    let cjk_early = gr.reveal_caret("md").expect("early CJK markdown caret");
    for _ in 0..50 {
        gr.frame(1.0 / 60.0);
    }
    let cjk_done = gr.reveal_caret("md").expect("settled CJK markdown caret");
    assert_eq!(cjk_done, gr.state.cursor.get());
    assert!(
        cjk_done[1] > cjk_early[1],
        "grapheme-mode Markdown caret advances across wrapped CJK lines: {cjk_early:?} -> {cjk_done:?}"
    );
}

fn numbered_list_items(n: usize) -> String {
    let mut src = String::new();
    for i in 0..n {
        if i > 0 {
            src.push('\n');
        }
        src.push_str(&format!("- Item {i:04}"));
    }
    src
}

fn find_a11y_list(node: &rune::rune_json::Value) -> Option<&rune::rune_json::Value> {
    if node["role"] == "list" {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(find_a11y_list)
}

#[test]
fn streaming_list_chunks_into_two_level_groups_and_reuses_settled_items() {
    let measure = |count: usize| -> (usize, usize, String, String, bool) {
        let mut rt = Runtime::new(
            numbered_list_items(count),
            |s: &String, _| {
                let md = Markdown::new(s.as_str())
                    .streaming(true)
                    .autolink(false)
                    .reveal(0.0)
                    .build(&Kit::neutral(true))
                    .key("md");
                col().w(680.0).child(md)
            },
            (720.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let first_path = find_by_key(&rt, "i0").path;
        let last_key = format!("i{}", count - 1);
        let last_path = find_by_key(&rt, &last_key).path;
        let open_set_size_null = find_a11y_list(&rt.accessibility_json())
            .expect("list node in a11y tree")["setSize"]
            .is_null();

        reset_block_builds();
        reset_memo_lookups();
        rt.update(|s, tx| {
            s.push_str(" tail");
            tx.instant();
        });
        rt.frame(1.0 / 60.0);
        (block_builds(), memo_lookups(), first_path, last_path, open_set_size_null)
    };

    // 100 items: 3 full settled 32-item leaves (c0..c2) + 4 tail items in c3 (i99 open).
    let (b100, l100, p0_100, p99_100, null_100) = measure(100);
    assert!(p0_100.ends_with("/md/b0/g0/c0/i0"), "got {p0_100}");
    assert!(p99_100.ends_with("/md/b0/g0/c3/i99"), "got {p99_100}");
    assert!(null_100, "open streaming list omits provisional setSize on settled items");
    assert_eq!(b100, 0, "100-item list must rebuild 0 settled items on tail token");
    assert_eq!(l100, 3, "100-item list hits 3 leaf chunk memos");

    // 1,100 items: 1 full 1,024-item group (g0) + 2 full leaves (g1/c0, g1/c1) + partial g1/c2.
    let (b1100, l1100, p0_1100, p1099_1100, null_1100) = measure(1100);
    assert!(p0_1100.ends_with("/md/b0/g0/c0/i0"), "got {p0_1100}");
    assert!(p1099_1100.ends_with("/md/b0/g1/c2/i1099"), "got {p1099_1100}");
    assert!(null_1100, "open 1,100-item streaming list omits provisional setSize");
    assert_eq!(b1100, 0, "1,100-item list must rebuild 0 settled items on tail token");
    assert_eq!(l1100, 3, "1,100-item list hits 1 group + 2 leaf chunk memos");
}

#[test]
fn streaming_list_chunked_layout_matches_flat_and_restores_set_size_on_close() {
    let mut ord = String::new();
    for i in 0..70 {
        if i > 0 {
            ord.push('\n');
        }
        ord.push_str(&format!("{}. Entry {i}", i + 1));
    }
    let build_rt = |src: &str, streaming: bool| {
        let mut rt = Runtime::new(
            (src.to_owned(), streaming),
            |(s, st), _| {
                let md = Markdown::new(s.as_str())
                    .streaming(*st)
                    .reveal(0.0)
                    .build(&Kit::neutral(true))
                    .key("md");
                col().w(680.0).child(md)
            },
            (720.0, 4000.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt
    };
    let flat = build_rt(&ord, false);
    let chunked = build_rt(&ord, true);
    for i in [0, 31, 32, 63, 64, 69] {
        let key = format!("i{i}");
        let fr = find_by_key(&flat, &key).rect;
        let cr = find_by_key(&chunked, &key).rect;
        for axis in 0..4 {
            assert!((fr[axis] - cr[axis]).abs() < 0.01, "{key} rect[{axis}]: flat={fr:?} chunked={cr:?}");
        }
    }

    // Open streaming list -> closed mid-stream by trailing paragraph -> streaming false -> truncated.
    let mut rt = build_rt(&numbered_list_items(40), true);
    assert!(find_by_key(&rt, "i0").path.ends_with("/md/b0/g0/c0/i0"));
    assert!(find_a11y_list(&rt.accessibility_json()).unwrap()["setSize"].is_null());

    rt.update(|(s, _), _| s.push_str("\n\nAfter list"));
    rt.frame(1.0 / 60.0);
    assert_eq!(find_a11y_list(&rt.accessibility_json()).unwrap()["setSize"], 40);

    rt.update(|(s, st), _| {
        *s = numbered_list_items(40);
        *st = false;
    });
    rt.frame(2.0 / 60.0);
    assert!(find_by_key(&rt, "i0").path.ends_with("/md/b0/i0"));
    assert_eq!(find_a11y_list(&rt.accessibility_json()).unwrap()["setSize"], 40);

    rt.update(|(s, st), _| {
        *s = numbered_list_items(10);
        *st = true;
    });
    rt.frame(3.0 / 60.0);
    assert!(find_by_key(&rt, "i0").path.ends_with("/md/b0/i0"));
    assert!(find_a11y_list(&rt.accessibility_json()).unwrap()["setSize"].is_null());
}

#[test]
fn streaming_list_chunks_preserve_task_and_source_counters_across_hits() {
    let mut src = String::new();
    for i in 0..40 {
        if i % 5 == 0 {
            src.push_str(&format!("- Code {i}\n\n  ```rust\n  let v = {i};\n  ```\n\n"));
        } else {
            let mark = match i % 3 { 0 => "x", 1 => "~", _ => " " };
            src.push_str(&format!("- [{mark}] Task {i}\n"));
        }
    }
    src.push_str("- [ ] Open tail");

    let mut rt = Runtime::new(
        src,
        |s: &String, _| {
            let md = Markdown::new(s.as_str())
                .streaming(true)
                .reveal(0.0)
                .on_task(|_: &mut String, _, _, _| {})
                .tasks_read_only()
                .build(&Kit::neutral(true))
                .key("md");
            col().w(680.0).child(md)
        },
        (720.0, 4000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(find_by_key(&rt, "i0").path.ends_with("/md/b0/g0/c0/i0"));
    assert!(find_by_key(&rt, "i32").path.ends_with("/md/b0/g0/c1/i32"));

    reset_block_builds();
    reset_memo_lookups();
    rt.update(|s, _| s.push_str(" updated"));
    rt.frame(1.0 / 60.0);
    assert_eq!(block_builds(), 0, "settled mixed task/code leaf must hit memo");
    assert_eq!(memo_lookups(), 1, "first 32 settled mixed items coalesce into 1 leaf memo");
    assert!(rt.elements().iter().any(|e| e.text.as_deref() == Some("Open tail updated")));
}

fn collect_a11y_lists<'a>(node: &'a rune::rune_json::Value, out: &mut Vec<&'a rune::rune_json::Value>) {
    if node["role"] == "list" {
        out.push(node);
    }
    if let Some(children) = node["children"].as_array() {
        for child in children {
            collect_a11y_lists(child, out);
        }
    }
}

#[test]
fn nested_and_quoted_streaming_lists_stay_flat_while_outer_list_chunks() {
    let mut src = String::new();
    for i in 0..40 {
        if i > 0 {
            src.push('\n');
        }
        src.push_str(&format!("- Outer {i:02}"));
    }
    for j in 0..40 {
        src.push_str(&format!("\n  - Sub {j:02}"));
    }
    let mut rt = Runtime::new(
        src,
        |s: &String, _| {
            let md = Markdown::new(s.as_str())
                .streaming(true)
                .reveal(0.0)
                .build(&Kit::neutral(true))
                .key("md");
            col().w(680.0).child(md)
        },
        (720.0, 4000.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let paths: Vec<String> = rt.elements().into_iter().filter(|e| !e.exiting).map(|e| e.path).collect();
    assert!(paths.iter().any(|p| p.ends_with("/md/b0/g0/c0/i0")), "outer list is chunked");
    assert!(paths.iter().any(|p| p.ends_with("/md/b0/g0/c1/i39")), "outer tail is chunked");
    assert!(paths.iter().any(|p| p.ends_with("/md/b0/g0/c1/i39/#1/b1/i0")), "nested list stays flat");
    assert!(paths.iter().any(|p| p.ends_with("/md/b0/g0/c1/i39/#1/b1/i39")), "nested tail stays flat");

    let tree = rt.accessibility_json();
    let mut lists = Vec::new();
    collect_a11y_lists(&tree, &mut lists);
    assert_eq!(lists.len(), 2);
    assert!(lists[0]["setSize"].is_null(), "open outer list omits setSize");
    assert!(lists[1]["setSize"].is_null(), "open nested list omits setSize");

    // Appending a new outer item closes the nested list while keeping the outer list open.
    rt.update(|s, _| s.push_str("\n- Outer 40"));
    rt.frame(1.0 / 60.0);
    let tree = rt.accessibility_json();
    let mut lists = Vec::new();
    collect_a11y_lists(&tree, &mut lists);
    assert_eq!(lists.len(), 2);
    assert!(lists[0]["setSize"].is_null(), "outer list still open");
    assert_eq!(lists[1]["setSize"], 40, "closed nested list restores setSize");

    // Appending a trailing paragraph closes the outer list too.
    rt.update(|s, _| s.push_str("\n\nDone"));
    rt.frame(2.0 / 60.0);
    let tree = rt.accessibility_json();
    let mut lists = Vec::new();
    collect_a11y_lists(&tree, &mut lists);
    assert_eq!(lists.len(), 2);
    assert_eq!(lists[0]["setSize"], 41, "closed outer list restores setSize");
    assert_eq!(lists[1]["setSize"], 40);

    // A quoted 40-item list stays flat so quoted nesting depth is unaffected.
    let quoted: String = (0..40).map(|i| format!("> - Q {i:02}\n")).collect();
    rt.update(|s, _| *s = quoted);
    rt.frame(3.0 / 60.0);
    assert!(
        rt.elements().into_iter().any(|e| !e.exiting && e.path.ends_with("/md/b0/#1/b0/i0")),
        "quoted list must remain flat"
    );
}

fn assert_scrolled_fence_survives(paragraphs: usize, append: bool) {
    struct Doc {
        text: String,
        live: bool,
    }
    let line = "x".repeat(500);
    let mut rt = Runtime::new(
        Doc { text: format!("~~~txt\n{line}\n~~~{}", "\n\np".repeat(paragraphs)), live: true },
        |s: &Doc, _| {
            let style = MarkdownStyle::neutral(true).code_scroll_bar(crate::ScrollBarStyle::neutral(true).always_visible());
            let md = Markdown::new(s.text.as_str())
                .streaming(s.live)
                .stable_block_paths(true)
                .streaming_motion(false)
                .selectable(true)
                .scroll_wide(true)
                .wrap_code(false)
                .render(&style)
                .key("reply");
            col().w(260.0).child(md)
        },
        (260.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let body = |rt: &Runtime<Doc>| {
        rt.elements().into_iter().find(|e| !e.exiting && e.text.as_deref() == Some(line.as_str())).unwrap()
    };
    let initial = body(&rt);
    let view = find_by_key(&rt, "scroll");
    assert_eq!(view.scroll_axes, [true, false]);
    rt.update(|_, tx| tx.scroll_to_x(&view.path, 151.0));
    rt.frame(1.0 / 120.0);
    let x = rt.scroll_offset_f64("scroll").expect("panned code").0;
    assert!(x > 140.0, "fixture never scrolled: {x}");
    let before = body(&rt);
    assert!((initial.rect[0] - before.rect[0] - x as f32).abs() < 0.01);
    rt.update(|doc, _| {
        if append { doc.text.push_str("\n\nq"); } else { doc.live = false; }
    });
    for _ in 0..4 {
        rt.frame(1.0 / 120.0);
        let at = rt.scroll_offset_f64("scroll").expect("code viewport").0;
        assert!((at - x).abs() < 0.01, "lost horizontal position: {x} -> {at}");
        assert_eq!(find_by_key(&rt, "scroll").path, view.path);
        let after = body(&rt);
        assert_eq!(after.path, before.path);
        assert!((after.rect[0] - before.rect[0]).abs() < 0.01);
    }
}

#[test]
fn appending_block_33_keeps_the_scrolled_code_fence() {
    assert_scrolled_fence_survives(31, true);
}

#[test]
fn settling_a_chunked_reply_keeps_the_scrolled_code_fence() {
    assert_scrolled_fence_survives(32, false);
}

#[test]
fn streaming_selection_keeps_its_source_through_block_33_and_completion() {
    let mut rt = Runtime::new(
        (numbered_paragraphs(31), true),
        |(src, live): &(String, bool), _| {
            col().w(600.0).child(
                Markdown::new(src.as_str())
                    .streaming(*live)
                    .stable_block_paths(true)
                    .streaming_motion(false)
                    .selectable(true)
                    .copy_source(true)
                    .build(&Kit::neutral(true))
                    .key("md"),
            )
        },
        (600.0, 2200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let a = find_by_key(&rt, "b1").rect;
    let b = find_by_key(&rt, "b2").rect;
    rt.pointer_down(a[0] + 1.0, a[1] + a[3] * 0.5);
    rt.pointer_move(b[0] + b[2] - 1.0, b[1] + b[3] * 0.5);
    rt.pointer_up(b[0] + b[2] - 1.0, b[1] + b[3] * 0.5);
    rt.frame(1.0 / 120.0);
    for step in 0..=2 {
        if step == 1 {
            rt.update(|(s, _), _| s.push_str("\n\nMore"));
        } else if step == 2 {
            rt.update(|(_, live), _| *live = false);
        }
        rt.frame(1.0 / 120.0);
        // A fresh clipboard must be populated by the still-active selection.
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(1.0 / 120.0);
        let expected = "P0001: Check **Markdown** text and keep the original content.\n\nP0002: Check **Markdown** text and keep the original content.";
        assert_eq!(clipboard.text().as_ref().map(|s| s.as_str()), Some(expected), "copy step {step}");
    }
}
