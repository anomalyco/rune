//! Headless tests for [`Markdown::windowed`] top-level block sequence windowing (`> 32` blocks),
//! nested large GFM table windowing, zero-clone streaming block appends, estimate invalidation,
//! and full-document virtual selection & copy across unmounted blocks and table rows.

use std::fmt::Write as _;
use std::sync::Arc;

use rune::{Cx, Env, Key, KeyEvent, Mods, Runtime, ScrollSpec, VirtualSelectionEndpoint};

use super::*;

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    for _ in 0..120 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn copy_cmd<S: 'static>(rt: &mut Runtime<S>) -> String {
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods::CMD });
    rt.frame(1.0 / 60.0);
    clipboard.text().expect("clipboard text").to_string()
}

fn make_mixed_doc(blocks: usize) -> String {
    let mut out = String::new();
    for i in 0..blocks {
        if i > 0 {
            out.push('\n');
        }
        match i % 7 {
            0 => writeln!(out, "## Section heading {i}").unwrap(),
            1 => writeln!(out, "Paragraph {i} with **bold** and `code_{i}` prose content.").unwrap(),
            2 => writeln!(out, "```rust\nlet v_{i} = {i};\n```").unwrap(),
            3 => writeln!(out, "- List item {i}a\n- [x] Task item {i}b").unwrap(),
            4 => writeln!(out, "> Quoted block {i} with wisdom.").unwrap(),
            5 => writeln!(out, "---").unwrap(),
            _ => writeln!(out, "| ColA | ColB |\n| --- | --- |\n| cell-{i}-a | cell-{i}-b |").unwrap(),
        }
    }
    out
}

fn make_paragraphs(count: usize) -> String {
    let mut out = String::new();
    for i in 0..count {
        writeln!(out, "Paragraph block {i:03} body text.\n").unwrap();
    }
    out
}

fn make_wide_table(rows: usize) -> String {
    let mut out = String::from(
        "| IdentifierColumnWideHeader | PrimaryMetricColumnWide | NotesAndDescriptionColumnWide |\n\
         | :--- | :---: | ---: |\n",
    );
    for i in 0..rows {
        writeln!(
            out,
            "| nested-id-{i:03}-unbreakable-wide-token | nested-val-{i:03}-wide-payload | {i} |"
        )
        .unwrap();
    }
    out
}

#[test]
fn windowed_false_and_small_docs_stay_eager_while_large_docs_window_and_remount() {
    let style = MarkdownStyle::neutral(true).text_width(360.0);

    // 1. `<= 32` blocks with `windowed(true)` stays eager.
    let small_src = make_paragraphs(render::WINDOW_BLOCKS_MIN);
    let mut small_rt = Runtime::new(
        (small_src, style.clone()),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(true).render(s).key("md"))
        },
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut small_rt);
    let small_els = small_rt.elements();
    assert!(!small_els.iter().any(|e| e.key.as_deref() == Some("vblocks")));
    assert!(small_els.iter().any(|e| e.key.as_deref() == Some("b0")));
    assert!(small_els.iter().any(|e| e.key.as_deref() == Some("b31")));

    // 2. `120` blocks with `windowed(false)` stays eager.
    let large_src = make_mixed_doc(120);
    let mut eager_rt = Runtime::new(
        (large_src.clone(), style.clone()),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(src.as_str()).windowed(false).render(s).key("md"))
        },
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut eager_rt);
    let eager_els = eager_rt.elements();
    assert!(!eager_els.iter().any(|e| e.key.as_deref() == Some("vblocks")));
    assert!(eager_els.iter().any(|e| e.key.as_deref() == Some("b0")));
    assert!(eager_els.iter().any(|e| e.key.as_deref() == Some("b119")));

    // 3. `120` mixed blocks with `windowed(true)` mounts only visible + overscan and remounts on scroll.
    struct State {
        src: String,
        style: MarkdownStyle,
        views: Rc<Cell<usize>>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(s.src.as_str()).key("doc").windowed(true).render(&s.style)),
        )
    }

    let views = Rc::new(Cell::new(0));
    let mut win_rt = Runtime::new(
        State { src: large_src, style, views: Rc::clone(&views) },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut win_rt);
    let els0 = win_rt.elements();
    let vblocks_path = els0
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("vblocks"))
        .expect("vblocks must mount")
        .path
        .clone();
    fn top_block_key<'a>(e: &'a rune::runtime::ElementInfo, vblock_prefix: &str) -> Option<&'a str> {
        if e.exiting {
            return None;
        }
        let rest = e.path.strip_prefix(vblock_prefix)?;
        (!rest.contains('/')).then_some(rest)
    }
    let vblock_prefix = format!("{vblocks_path}/");
    assert!(els0.iter().any(|e| top_block_key(e, &vblock_prefix) == Some("b0")), "first block must mount");
    assert!(!els0.iter().any(|e| top_block_key(e, &vblock_prefix) == Some("b119")), "tail block must stay unmounted");

    let views_before = views.get();
    let rebuilds_before = win_rt.stats.rebuilds;
    let remounts_before = win_rt.stats.remounts;

    for _ in 0..14 {
        win_rt.wheel(180.0, 90.0, -180.0);
        win_rt.frame(1.0 / 60.0);
    }
    settle(&mut win_rt);

    assert_eq!(views.get(), views_before, "wheel scroll must run 0 view rebuilds");
    assert_eq!(win_rt.stats.rebuilds, rebuilds_before, "wheel scroll must record 0 full rebuilds");
    assert!(win_rt.stats.remounts > remounts_before, "wheel scroll must advance via CommitKind::Remount");

    let els1 = win_rt.elements();
    assert!(!els1.iter().any(|e| top_block_key(e, &vblock_prefix) == Some("b0")), "b0 must evict after scrolling down");
    assert!(
        els1.iter().any(|e| {
            top_block_key(e, &vblock_prefix).is_some_and(|k| {
                k.strip_prefix('b').and_then(|n| n.parse::<usize>().ok()).is_some_and(|n| n >= 20)
            })
        }),
        "deeper blocks must mount after scrolling down"
    );
}

#[test]
fn streaming_block_append_preserves_measured_heights_anchor_and_avoids_doc_clone() {
    struct StreamState {
        src: AppendableSource,
        style: MarkdownStyle,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::for_stream(s.src.stream_key())
                        .key("stream-blocks")
                        .windowed(true)
                        .render_str(&s.style, s.src.as_str()),
                ),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        StreamState {
            src: AppendableSource::with_text(101, make_paragraphs(100)),
            style,
            views: Rc::clone(&views),
        },
        view,
        (360.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // Scroll into the middle of the 100-block document so mid blocks are measured and visible.
    rt.update(|_, tx| tx.scroll_to_y("vp", 1100.0));
    settle(&mut rt);

    let (_, y_before) = rt.scroll_offset_f64("vp").expect("vertical scroll state");
    assert!(y_before > 200.0, "expected scrolled position, got {y_before}");
    let anchor = rt
        .elements()
        .into_iter()
        .find(|e| {
            e.key.as_deref().is_some_and(|k| k.starts_with('b') && k[1..].chars().all(|c| c.is_ascii_digit()))
                && e.rect[1] >= 0.0
                && e.rect[1] < 180.0
        })
        .expect("visible anchor block before append");
    let anchor_key = anchor.key.clone().unwrap();

    // Append block 100 (`100 -> 101`): zero Parsed cloning, anchor and measured heights preserved.
    cache::reset_block_extend_clones();
    rt.update(|s, _| s.src.append("Paragraph block 100 body text.\n\n"));
    settle(&mut rt);
    assert_eq!(
        cache::block_extend_clones(),
        0,
        "100 -> 101 streaming block append must mutate Parsed in place without cloning"
    );

    let (_, y_after) = rt.scroll_offset_f64("vp").expect("vertical scroll state after append");
    assert!(
        (y_after - y_before).abs() < 0.5,
        "streaming block append must not jump scroll offset: before={y_before}, after={y_after}"
    );
    let anchor_after = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(anchor_key.as_str()))
        .expect("anchor block still mounted after append");
    assert!(
        (anchor_after.rect[1] - anchor.rect[1]).abs() < 0.5
            && (anchor_after.rect[3] - anchor.rect[3]).abs() < 0.5,
        "measured block rect changed across append: before={:?}, after={:?}",
        anchor.rect,
        anchor_after.rect
    );

    // Append another block (`101 -> 102`): still zero Parsed cloning.
    cache::reset_block_extend_clones();
    rt.update(|s, _| s.src.append("Paragraph block 101 body text.\n\n"));
    settle(&mut rt);
    assert_eq!(cache::block_extend_clones(), 0, "101 -> 102 append must stay zero-clone");

    // Scrolling after streaming appends still stays on `CommitKind::Remount`.
    let views_before = views.get();
    let remounts_before = rt.stats.remounts;
    for _ in 0..8 {
        rt.wheel(180.0, 90.0, -160.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert_eq!(views.get(), views_before, "post-append wheel scroll must not rebuild view");
    assert!(rt.stats.remounts > remounts_before, "post-append wheel scroll must remount");
}

#[test]
fn same_width_content_edit_and_width_change_update_unmounted_block_estimates() {
    struct EditState {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &EditState, _: &mut Cx<EditState>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(360.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(s.src.as_str()).key("edit-blocks").windowed(true).render(&s.style)),
        )
    }

    let initial = make_paragraphs(80);
    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let mut rt = Runtime::new(
        EditState { src: initial.clone(), style },
        view,
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let els0 = rt.elements();
    assert!(!els0.iter().any(|e| e.key.as_deref() == Some("b60")), "b60 must start unmounted");
    let h_before = els0.iter().find(|e| e.key.as_deref() == Some("vblocks")).expect("vblocks").rect[3];

    // Same-width edit of unmounted block `b60` into a much taller wrapping paragraph.
    let long_para = "Paragraph block 060 expanded with many additional words across several wrapped lines so that its estimated height grows significantly while the document width and total block count remain completely unchanged in place for verification of estimate invalidation.";
    let edited = initial.replacen("Paragraph block 060 body text.", long_para, 1);
    assert_ne!(edited, initial);
    rt.update(|s, _| s.src = edited);
    settle(&mut rt);

    let els1 = rt.elements();
    assert!(!els1.iter().any(|e| e.key.as_deref() == Some("b60")), "b60 remains unmounted");
    let h_after = els1.iter().find(|e| e.key.as_deref() == Some("vblocks")).expect("vblocks").rect[3];
    assert!(
        h_after > h_before + 40.0,
        "same-width content edit must invalidate unmounted block estimate: before={h_before}, after={h_after}"
    );

    // Narrowing `text_width` also invalidates unmounted estimates cleanly.
    rt.update(|s, _| s.style = s.style.clone().text_width(180.0));
    settle(&mut rt);
    let h_narrow = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("vblocks")).expect("vblocks").rect[3];
    assert!(
        h_narrow > h_after + 100.0,
        "narrowing text_width must grow unmounted block height estimates: wide={h_after}, narrow={h_narrow}"
    );
}

#[test]
fn nested_large_table_inside_windowed_document_scrolls_vertically_and_horizontally() {
    struct NestedState {
        src: String,
        style: MarkdownStyle,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &NestedState, _: &mut Cx<NestedState>) -> El {
        s.views.set(s.views.get() + 1);
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(340.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(s.src.as_str())
                        .key("nested-doc")
                        .scroll_wide(true)
                        .windowed(true)
                        .render(&s.style),
                ),
        )
    }

    let mut doc = String::new();
    for i in 0..15 {
        writeln!(doc, "Intro paragraph {i:02} before the nested wide table.\n").unwrap();
    }
    doc.push_str(&make_wide_table(80));
    doc.push('\n');
    for i in 0..44 {
        writeln!(doc, "Outro paragraph {i:02} after the nested wide table.\n").unwrap();
    }

    let style = MarkdownStyle::neutral(true)
        .text_width(340.0)
        .table_scroll_bar(Color::WHITE, Color::WHITE);
    let views = Rc::new(Cell::new(0));
    let mut rt = Runtime::new(
        NestedState { src: doc, style, views: Rc::clone(&views) },
        view,
        (340.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    let els0 = rt.elements();
    assert!(els0.iter().any(|e| e.key.as_deref() == Some("vblocks")));
    assert!(!els0.iter().any(|e| e.key.as_deref() == Some("b59")));

    // Scroll to the nested large table (`b15`): both `vblocks` and inner `vrows` window cleanly.
    rt.update(|_, tx| tx.scroll_key_to("b15", 0.0));
    settle(&mut rt);

    let els_tbl = rt.elements();
    assert!(els_tbl.iter().any(|e| e.key.as_deref() == Some("b15")), "nested table block must mount");
    assert!(els_tbl.iter().any(|e| e.key.as_deref() == Some("th")), "nested table header must mount");
    assert!(els_tbl.iter().any(|e| e.key.as_deref() == Some("vrows")), "nested table must window its rows");
    assert!(els_tbl.iter().any(|e| e.key.as_deref() == Some("r0")), "initial table rows must mount");
    assert!(!els_tbl.iter().any(|e| e.key.as_deref() == Some("r79")), "deep table rows must stay unmounted");

    // Vertical wheel scrolling through the nested table remounts in place with zero view rebuilds.
    let views_before = views.get();
    let remounts_before = rt.stats.remounts;
    for _ in 0..10 {
        rt.wheel(170.0, 90.0, -180.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert_eq!(views.get(), views_before, "vertical scroll inside nested table must not rebuild view");
    assert!(rt.stats.remounts > remounts_before, "vertical scroll inside nested table must remount");
    let els_mid = rt.elements();
    assert!(!els_mid.iter().any(|e| e.key.as_deref() == Some("r0")), "top table rows must evict on vertical scroll");

    // Independent horizontal scroll on the nested table's `.scroll_x()` wrapper works cleanly.
    rt.wheel_xy(170.0, 90.0, -120.0, 0.0);
    settle(&mut rt);
    let (hx, _) = rt.scroll_offset_f64("scroll").expect("nested table scroll_x state");
    assert!(hx > 0.0, "nested table scroll_x must scroll independently: hx={hx}");

    // Scroll all the way to the bottom: trailing blocks past the table mount cleanly.
    rt.update(|_, tx| tx.scroll_to_bottom_instant("vp"));
    settle(&mut rt);
    let els_bot = rt.elements();
    assert!(els_bot.iter().any(|e| e.key.as_deref() == Some("b59")), "final trailing block must mount at bottom");
}

#[test]
fn full_document_select_all_and_copy_across_unmounted_blocks_and_nested_table() {
    let mut doc = String::from("# Document Title Alpha\n\n");
    for i in 1..20 {
        match i % 4 {
            1 => writeln!(doc, "Early paragraph {i:02} with `inline_{i}`.\n").unwrap(),
            2 => writeln!(doc, "- Bullet {i:02}a\n- [x] Done task {i:02}b\n").unwrap(),
            3 => writeln!(doc, "> Quoted line {i:02}.\n").unwrap(),
            _ => writeln!(doc, "```rust\nlet code_{i} = {i};\n```\n").unwrap(),
        }
    }
    // Block 20: nested 60-row GFM table (`> 32` rows!).
    doc.push_str("| Name | Metric | Note |\n| :--- | :---: | ---: |\n");
    for r in 0..60 {
        writeln!(doc, "| item-{r:02} | val-{r:02} | n-{r:02} |").unwrap();
    }
    doc.push('\n');
    for i in 21..70 {
        writeln!(doc, "Trailing paragraph {i:02} omega.\n").unwrap();
    }

    let style = MarkdownStyle::neutral(false).table_full_width(true).text_width(420.0);

    for copy_src in [false, true] {
        let mut rt = Runtime::new(
            (doc.clone(), style.clone(), copy_src),
            |(src, s, raw): &(String, MarkdownStyle, bool), _| {
                col()
                    .key("vp")
                    .size(420.0, 180.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        Markdown::new(src.as_str())
                            .key("md")
                            .selectable(true)
                            .copy_source(*raw)
                            .windowed(true)
                            .render(s),
                    )
            },
            (420.0, 180.0),
            Env::new(false, 1.0),
        );
        settle(&mut rt);

        // Scroll to the middle so both the document head, nested table tail, and document tail are unmounted.
        rt.update(|_, tx| tx.scroll_to_y("vp", 1800.0));
        settle(&mut rt);
        let mid_els = rt.elements();
        assert!(!mid_els.iter().any(|e| e.key.as_deref() == Some("b0")), "b0 must be unmounted");
        assert!(!mid_els.iter().any(|e| e.key.as_deref() == Some("b69")), "b69 must be unmounted");

        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        let copied = copy_cmd(&mut rt);

        if copy_src {
            assert_eq!(copied, doc, "copy_source Cmd+A/Cmd+C must copy full verbatim Markdown source");
        } else {
            let markers = [
                "Document Title Alpha",
                "Early paragraph 01 with inline_1.",
                "- Bullet 02a",
                "- [x] Done task 02b",
                "Quoted line 03.",
                "let code_4 = 4;",
                "Name\tMetric\tNote",
                "item-00\tval-00\tn-00",
                "item-30\tval-30\tn-30",
                "item-59\tval-59\tn-59",
                "Trailing paragraph 21 omega.",
                "Trailing paragraph 69 omega.",
            ];
            let mut prev_pos = 0usize;
            for marker in markers {
                let found = copied
                    .find(marker)
                    .unwrap_or_else(|| panic!("missing `{marker}` in copied text:\n{copied}"));
                assert!(
                    found >= prev_pos,
                    "marker `{marker}` appeared out of reading order ({found} < {prev_pos})"
                );
                prev_pos = found + marker.len();
            }

            // Cross-block virtual selection spanning across the unmounted nested table copies cleanly.
            let vblocks_path = rt
                .elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some("vblocks"))
                .expect("vblocks path")
                .path;
            let start = VirtualSelectionEndpoint::new(&vblocks_path, "b1", "#0", 0);
            let end = VirtualSelectionEndpoint::new(&vblocks_path, "b25", "#0", "Trailing paragraph 25 omega.".len());
            assert!(rt.set_virtual_selection(start, end));
            let partial = copy_cmd(&mut rt);
            assert!(partial.starts_with("Early paragraph 01 with inline_1."), "{partial}");
            assert!(partial.contains("item-00\tval-00\tn-00"), "{partial}");
            assert!(partial.contains("item-59\tval-59\tn-59"), "{partial}");
            assert!(partial.ends_with("Trailing paragraph 25 omega."), "{partial}");
            assert!(!partial.contains("Document Title Alpha"), "{partial}");
            assert!(!partial.contains("Trailing paragraph 26 omega."), "{partial}");
        }
    }
}

#[test]
fn windowed_blocks_supports_all_constructors_and_custom_block_keys() {
    let style = MarkdownStyle::neutral(true).text_width(360.0);
    let src = make_paragraphs(50);
    let shared: Arc<str> = Arc::from(src.as_str());
    let stream = AppendableSource::with_text(202, src.clone());

    for mode in 0..4u8 {
        let mut rt = Runtime::new(
            (src.clone(), Arc::clone(&shared), stream.clone(), style.clone(), mode),
            |(owned, shared, stream, s, mode): &(String, Arc<str>, AppendableSource, MarkdownStyle, u8), _| {
                let md = match mode {
                    0 => Markdown::new(owned.as_str()).windowed(true).render(s),
                    1 => Markdown::from_shared(Arc::clone(shared)).windowed(true).render(s),
                    2 => Markdown::borrowed().windowed(true).render_str(s, owned.as_str()),
                    _ => Markdown::for_stream(stream.stream_key()).windowed(true).render_str(s, stream.as_str()),
                };
                col()
                    .key("vp")
                    .size(360.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(md.key("md"))
            },
            (360.0, 160.0),
            Env::new(true, 1.0),
        );
        settle(&mut rt);
        let els = rt.elements();
        assert!(els.iter().any(|e| e.key.as_deref() == Some("vblocks")), "mode {mode} must window blocks");
        assert!(!els.iter().any(|e| e.key.as_deref() == Some("b49")), "mode {mode} must keep tail unmounted");
    }

    // Custom `block_keys` are preserved on windowed blocks.
    let mut rt = Runtime::new(
        (src, style),
        |(doc, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(360.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(doc.as_str())
                        .key("custom-keys")
                        .block_keys([(0, "intro-block")])
                        .windowed(true)
                        .render(s),
                )
        },
        (360.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);
    let els = rt.elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("vblocks")));
    assert!(els.iter().any(|e| e.key.as_deref() == Some("intro-block")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("b49")));
}
#[test]
fn mid_document_edit_inside_frozen_chunk_preserves_all_80_blocks_parity() {
    struct State {
        src: String,
        style: MarkdownStyle,
        windowed: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(380.0, 180.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(s.src.as_str())
                        .key("chunk-edit-doc")
                        .selectable(true)
                        .windowed(s.windowed)
                        .render(&s.style),
                ),
        )
    }

    let initial = make_paragraphs(80);
    let edited = initial.replacen(
        "Paragraph block 060 body text.",
        "Paragraph block 060 EDITED inside frozen chunk 1.",
        1,
    );
    assert_ne!(initial, edited);
    let style = MarkdownStyle::neutral(true).text_width(380.0);

    // 1. Render initial 80-block windowed doc (freezes chunks 0..32 and 32..64; tail 64..80),
    // then edit block 60 (inside frozen chunk 1) in place.
    let mut win_rt = Runtime::new(
        State { src: initial, style: style.clone(), windowed: true },
        view,
        (380.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut win_rt);

    win_rt.update(|s, _| s.src = edited.clone());
    settle(&mut win_rt);

    // Verify rendered blocks in chunk 1 (`b32..b63`, especially `b32`, `b47`, `b60`) and tail (`b64`, `b79`).
    for &(key, expected_text) in &[
        ("b32", "Paragraph block 032 body text."),
        ("b47", "Paragraph block 047 body text."),
        ("b60", "Paragraph block 060 EDITED inside frozen chunk 1."),
        ("b64", "Paragraph block 064 body text."),
        ("b79", "Paragraph block 079 body text."),
    ] {
        win_rt.update(|_, tx| tx.scroll_key_to(key, 0.0));
        settle(&mut win_rt);
        let els = win_rt.elements();
        assert!(
            els.iter().any(|e| e.text.as_deref() == Some(expected_text)),
            "expected mounted `{key}` to render `{expected_text}` cleanly after frozen-chunk edit"
        );
    }

    // Full-document copy of edited windowed doc must match unwindowed doc byte-for-byte.
    win_rt.update(|_, tx| tx.select_all_text("chunk-edit-doc"));
    win_rt.frame(1.0 / 60.0);
    let win_copied = copy_cmd(&mut win_rt);

    let mut eager_rt = Runtime::new(
        State { src: edited, style, windowed: false },
        view,
        (380.0, 180.0),
        Env::new(true, 1.0),
    );
    settle(&mut eager_rt);
    eager_rt.update(|_, tx| tx.select_all_text("chunk-edit-doc"));
    eager_rt.frame(1.0 / 60.0);
    let eager_copied = copy_cmd(&mut eager_rt);

    assert_eq!(win_copied, eager_copied, "edited 80-block windowed copy must match unwindowed doc byte-for-byte");
}

#[test]
fn offscreen_previously_measured_block_invalidates_height_on_same_width_edit() {
    struct State {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .size(340.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(s.src.as_str()).key("measured-edit").windowed(true).render(&s.style)),
        )
    }

    let initial = make_paragraphs(80);
    let style = MarkdownStyle::neutral(true).text_width(340.0);
    let mut rt = Runtime::new(
        State { src: initial.clone(), style },
        view,
        (340.0, 160.0),
        Env::new(true, 1.0),
    );
    settle(&mut rt);

    // 1. Scroll down to `b60` so Rune mounts and records its exact `measured[60]` height.
    rt.update(|_, tx| tx.scroll_key_to("b60", 0.0));
    settle(&mut rt);
    let b60_before = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("b60"))
        .expect("b60 mounted and measured");

    // 2. Scroll back to the top so `b60` is now off-screen while retaining `measured[60]`.
    rt.update(|_, tx| tx.scroll_to_y("vp", 0.0));
    settle(&mut rt);
    let els_top = rt.elements();
    assert!(!els_top.iter().any(|e| e.key.as_deref() == Some("b60")), "b60 must be off-screen");
    let h_before = els_top.iter().find(|e| e.key.as_deref() == Some("vblocks")).expect("vblocks").rect[3];

    // 3. Edit off-screen `b60` at the same width into a tall multi-line paragraph.
    let tall = "Paragraph block 060 expanded into a much taller multi-line paragraph with many words so that even though block 060 was previously measured while mounted, editing it off-screen at the exact same document width immediately clears its stale measured height and grows the virtual block stack.";
    let edited = initial.replacen("Paragraph block 060 body text.", tall, 1);
    rt.update(|s, _| s.src = edited);
    settle(&mut rt);

    let els_after = rt.elements();
    assert!(!els_after.iter().any(|e| e.key.as_deref() == Some("b60")), "b60 stays off-screen");
    let h_after = els_after.iter().find(|e| e.key.as_deref() == Some("vblocks")).expect("vblocks").rect[3];
    assert!(
        h_after > h_before + 40.0,
        "off-screen same-width edit must invalidate stale measured[60] height: before={h_before}, after={h_after}"
    );

    // 4. Scrolling back to `b60` measures its new taller height cleanly.
    rt.update(|_, tx| tx.scroll_key_to("b60", 0.0));
    settle(&mut rt);
    let b60_after = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("b60"))
        .expect("edited b60 mounted");
    assert!(
        b60_after.rect[3] > b60_before.rect[3] + 40.0,
        "edited b60 must measure taller: before={:?}, after={:?}",
        b60_before.rect,
        b60_after.rect
    );
}

#[test]
fn partial_list_and_quote_endpoints_and_missing_image_alt_text_copy_cleanly() {
    let mut doc = String::from("# Start\n\n");
    // Block 1: multi-item list (partial start inside item 1!).
    doc.push_str("- First list alpha\n- Second list beta tail\n- Third list gamma\n\n");
    // Block 2..36: mixed blocks including a missing image with alt text at block 10 and a 40-row table at block 20.
    for i in 2..40 {
        if i == 10 {
            doc.push_str("![Diagram alt caption ten](missing-diagram.png)\n\n");
        } else if i == 20 {
            doc.push_str("| H1 | H2 |\n| --- | --- |\n");
            for r in 0..40 {
                writeln!(doc, "| t-{r:02} | v-{r:02} |").unwrap();
            }
            doc.push('\n');
        } else if i == 39 {
            // Final block: multi-paragraph blockquote (partial end inside second paragraph!).
            doc.push_str("> Quote first line.\n>\n> Quote second target end.\n");
        } else {
            writeln!(doc, "Middle paragraph {i:02}.\n").unwrap();
        }
    }

    let style = MarkdownStyle::neutral(false).text_width(400.0);

    // 1. Full-document copy with `MissingImage::AltText` matches unwindowed doc identically.
    let run_full_copy = |windowed: bool| -> String {
        let mut rt = Runtime::new(
            (doc.clone(), style.clone(), windowed),
            |(src, s, win): &(String, MarkdownStyle, bool), _| {
                col()
                    .key("vp")
                    .size(400.0, 160.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        Markdown::new(src.as_str())
                            .key("md")
                            .selectable(true)
                            .missing_image(MissingImage::AltText)
                            .windowed(*win)
                            .render(s),
                    )
            },
            (400.0, 160.0),
            Env::new(false, 1.0),
        );
        settle(&mut rt);
        rt.update(|_, tx| tx.select_all_text("md"));
        rt.frame(1.0 / 60.0);
        copy_cmd(&mut rt)
    };

    let win_full = run_full_copy(true);
    let eager_full = run_full_copy(false);
    assert!(win_full.contains("Diagram alt caption ten"), "MissingImage::AltText must appear in copy:\n{win_full}");
    assert_eq!(win_full, eager_full, "windowed MissingImage::AltText full copy must match eager copy");

    // 2. Partial cross-block selection starting mid-list (`b1`, item `i1`) and ending mid-quote (`b39`, `b1`)
    // spans unmounted blocks, the missing image alt text, and the unmounted 40-row table via virtual_document_copy.
    let mut rt = Runtime::new(
        (doc, style),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(400.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(src.as_str())
                        .key("md")
                        .selectable(true)
                        .missing_image(MissingImage::AltText)
                        .windowed(true)
                        .render(s),
                )
        },
        (400.0, 160.0),
        Env::new(false, 1.0),
    );
    settle(&mut rt);
    let vblocks_path = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vblocks"))
        .expect("vblocks path")
        .path;
    let start = VirtualSelectionEndpoint::new(&vblocks_path, "b1", "#0/i1/#1/b0", "Second ".len());
    let end = VirtualSelectionEndpoint::new(&vblocks_path, "b39", "#0/#1/b1", "Quote second".len());
    assert!(rt.set_virtual_selection(start, end));
    let partial = copy_cmd(&mut rt);
    assert!(partial.starts_with("list beta tail\n- Third list gamma"), "{partial}");
    assert!(partial.contains("Diagram alt caption ten"), "{partial}");
    assert!(partial.contains("t-00\tv-00"), "{partial}");
    assert!(partial.contains("t-39\tv-39"), "{partial}");
    assert!(partial.contains("Quote first line."), "{partial}");
    assert!(partial.ends_with("Quote second"), "{partial}");
    assert!(!partial.contains("First list alpha"), "{partial}");
    assert!(!partial.contains("target end."), "{partial}");
}

#[test]
fn windowed_copy_parses_chunked_streaming_list_endpoints() {
    let mut doc = String::from("# Start\n\n");
    for i in 0..40 {
        writeln!(doc, "- Item {i:02}").unwrap();
    }
    doc.push('\n');
    for i in 2..38 {
        writeln!(doc, "Middle paragraph {i:02}.\n").unwrap();
    }
    for i in 0..40 {
        if i > 0 {
            doc.push('\n');
        }
        write!(doc, "- Tail {i:02}").unwrap();
    }

    let style = MarkdownStyle::neutral(false).text_width(400.0);
    let mut rt = Runtime::new(
        (doc, style),
        |(src, s): &(String, MarkdownStyle), _| {
            col()
                .key("vp")
                .size(400.0, 160.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    Markdown::new(src.as_str())
                        .key("md")
                        .streaming(true)
                        .reveal(0.0)
                        .selectable(true)
                        .windowed(true)
                        .render(s),
                )
        },
        (400.0, 160.0),
        Env::new(false, 1.0),
    );
    settle(&mut rt);
    let vblocks_path = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vblocks"))
        .expect("vblocks path")
        .path;
    // `b1` is a settled list (not an open streaming tail), so its items render directly under `#0`
    // without `g/c` chunk wrappers; `b38` below remains the chunked streaming tail endpoint.
    let start = VirtualSelectionEndpoint::new(&vblocks_path, "b1", "#0/i33/#1/b0", "Item ".len());
    let end = VirtualSelectionEndpoint::new(&vblocks_path, "b38", "#0/g0/c1/i34/#1/b0", "Tail 3".len());
    assert!(rt.set_virtual_selection(start, end));
    let partial = copy_cmd(&mut rt);
    assert!(partial.starts_with("33\n- Item 34"), "{partial}");
    assert!(partial.contains("Middle paragraph 10."), "{partial}");
    assert!(partial.contains("- Tail 33\n- Tail 3"), "{partial}");
    assert!(partial.ends_with("Tail 3"), "{partial}");
    assert!(!partial.contains("Item 32"), "{partial}");
    assert!(!partial.contains("Tail 35"), "{partial}");
}

#[test]
fn windowed_markdown_intra_list_selection_keeps_all_bullets_and_not_truncated() {
    let mut doc = String::from("# Start\n\n- Alpha\n- Beta\n- Gamma\n- Delta\n\n");
    for i in 2..40 {
        writeln!(doc, "Paragraph {i:02}.\n").unwrap();
    }
    let style = MarkdownStyle::neutral(false).text_width(400.0);
    let mut rt = Runtime::new(
        (doc, style, None::<(String, usize, bool)>),
        |(src, s, _): &(String, MarkdownStyle, Option<(String, usize, bool)>), _| {
            col()
                .key("vp")
                .size(400.0, 260.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .on_selection_change(
                    |st: &mut (String, MarkdownStyle, Option<(String, usize, bool)>), change, _| {
                        if let Some(sel) = change.selection() {
                            st.2 = Some((sel.text().to_owned(), sel.texts().len(), sel.truncated()));
                        }
                    },
                )
                .child(Markdown::new(src.as_str()).key("md").selectable(true).windowed(true).render(s))
        },
        (400.0, 260.0),
        Env::new(false, 1.0),
    );
    settle(&mut rt);
    let vblocks_path = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("vblocks"))
        .expect("vblocks path")
        .path;
    let start = VirtualSelectionEndpoint::new(&vblocks_path, "b1", "#0/i0/#1/b0", 0);
    let end = VirtualSelectionEndpoint::new(&vblocks_path, "b1", "#0/i3/#1/b0", "Delta".len());
    assert!(rt.set_virtual_selection(start, end));
    settle(&mut rt);
    let expected = "- Alpha\n- Beta\n- Gamma\n- Delta";
    assert_eq!(rt.state.2, Some((expected.to_owned(), 4, false)));
    rt.update(|st, tx| {
        let sel = tx.text_selection().expect("tx selection");
        st.2 = Some((sel.text().to_owned(), sel.texts().len(), sel.truncated()));
    });
    assert_eq!(rt.state.2, Some((expected.to_owned(), 4, false)));
}