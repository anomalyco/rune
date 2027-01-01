//! Regression tests verifying settled Markdown table rows stay eligible for commit-level memo
//! reuse (and keep their 1-based accessible `rowIndex`) across streaming appends and invalidate
//! cleanly when borders, column widths, content, style, width, scale, or link handlers change.

use std::fmt::Write as _;

use rune::memo::MemoVerifyMode;
use rune::render::Instance;
use rune::{Color, ElementInfo, Env, Runtime, ScrollSpec};

use super::super::memo::{block_builds, reset_block_builds};
use super::*;

#[derive(Clone)]
struct Doc {
    src: String,
    style: MarkdownStyle,
    streaming: bool,
    motion: bool,
    scroll_wide: bool,
    windowed: bool,
    link_key: u64,
}

fn doc_view(d: &Doc, _: &mut rune::Cx<Doc>) -> El {
    let md = Markdown::new(d.src.as_str())
        .streaming(d.streaming)
        .streaming_motion(d.motion)
        .scroll_wide(d.scroll_wide)
        .windowed(d.windowed)
        .on_link(|_: &mut Doc, _| {})
        .on_link_key(d.link_key)
        .render(&d.style)
        .key("md");
    col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).child(md)
}

fn make_table(settled_rows: usize, open_tail: &str) -> String {
    let mut s = String::with_capacity(settled_rows * 32 + 128);
    writeln!(s, "| Key | Value | Note |").unwrap();
    writeln!(s, "| --- | --- | --- |").unwrap();
    for i in 0..settled_rows {
        writeln!(s, "| R{i:03} | val-{i:03} | ok |").unwrap();
    }
    s.push_str(open_tail);
    s
}

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    for _ in 0..60 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn find_a11y<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
    if node["key"] == key {
        return Some(node);
    }
    node["children"].as_array()?.iter().find_map(|child| find_a11y(child, key))
}

/// Compares rendered instance geometry, styling, clip, and UV extent while ignoring glyph-atlas
/// packing origin (`uv[0..2]`), which depends on each runtime's prior rasterization order.
fn instance_bits(inst: &Instance) -> [[u32; 4]; 8] {
    [
        inst.rect.map(f32::to_bits),
        inst.radii.map(f32::to_bits),
        inst.fill.map(f32::to_bits),
        inst.border.map(f32::to_bits),
        inst.params.map(f32::to_bits),
        [0, 0, inst.uv[2].to_bits(), inst.uv[3].to_bits()],
        inst.clip.map(f32::to_bits),
        inst.fade,
    ]
}

fn assert_matches_fresh(rt: &Runtime<Doc>, size: (f32, f32), scale: f32, label: &str) {
    let mut fresh = Runtime::new(rt.state.clone(), doc_view, size, Env::new(true, scale));
    fresh.set_paint_keep_strict(true);
    settle(&mut fresh);
    assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: paint-keep mismatch");
    assert_eq!(fresh.paint_keep_mismatches(), 0, "{label}: fresh paint-keep mismatch");

    let a_els: Vec<ElementInfo> = rt.elements();
    let b_els: Vec<ElementInfo> = fresh.elements();
    assert_eq!(a_els.len(), b_els.len(), "{label}: element count diverged");
    for (idx, (a, b)) in a_els.iter().zip(&b_els).enumerate() {
        assert_eq!(a.path, b.path, "{label}: element[{idx}] path");
        assert_eq!(a.text, b.text, "{label}: element[{idx}] text");
        for c in 0..4 {
            assert!(
                (a.rect[c] - b.rect[c]).abs() <= 1e-4,
                "{label}: element[{idx}] ({}) rect {:?} vs {:?}",
                a.path,
                a.rect,
                b.rect,
            );
        }
    }

    assert_eq!(rt.instances.len(), fresh.instances.len(), "{label}: instance count diverged");
    for (idx, (a, b)) in rt.instances.iter().zip(&fresh.instances).enumerate() {
        assert_eq!(instance_bits(a), instance_bits(b), "{label}: instance[{idx}] diverged");
    }
}

fn measure_tail_append(
    settled_rows: usize,
    style: MarkdownStyle,
    scroll_wide: bool,
    motion: bool,
) -> (usize, usize, u32, u32) {
    let doc = Doc {
        src: make_table(settled_rows, "| tail | a"),
        style,
        streaming: true,
        motion,
        scroll_wide,
        windowed: false,
        link_key: 1,
    };
    let mut rt = Runtime::new(doc, doc_view, (640.0, 2_400.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    settle(&mut rt);

    // Warm one open-tail append so every settled row has a committed memo entry.
    rt.update(|d, _| d.src.push('b'));
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.paint_keep_mismatches(), 0, "rows={settled_rows}: warmup mismatch");

    reset_block_builds();
    rt.update(|d, _| d.src.push('c'));
    rt.frame(1.0 / 60.0);
    let builds = block_builds();
    assert_eq!(rt.paint_keep_mismatches(), 0, "rows={settled_rows}: append mismatch");

    let tree = rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "th").expect("th")["rowIndex"], 1);
    assert_eq!(find_a11y(&tree, "r0").expect("r0")["rowIndex"], 2);
    let last_key = format!("r{}", settled_rows - 1);
    assert_eq!(find_a11y(&tree, &last_key).expect("last settled")["rowIndex"], settled_rows + 1);

    let counts = rt.frame_cache_counts();
    (
        builds,
        rt.stats.layout_text_visited_nodes,
        counts.paint_hits,
        counts.paint_misses,
    )
}

#[test]
fn streaming_table_reuses_settled_rows_while_appending() {
    let kit = Kit::neutral(true);
    let variants = [
        ("plain", MarkdownStyle::neutral(true).text_width(600.0), false),
        ("card", MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(600.0), false),
        (
            "optimal",
            MarkdownStyle::from_kit(&kit)
                .table_card(&kit)
                .table_shrink(TableShrink::Optimal)
                .text_width(600.0),
            true,
        ),
    ];

    for (label, style, scroll_wide) in variants {
        for motion in [false, true] {
            let (b12, tv12, ph12, pm12) =
                measure_tail_append(12, style.clone(), scroll_wide, motion);
            let (b60, tv60, ph60, pm60) =
                measure_tail_append(60, style.clone(), scroll_wide, motion);

            assert_eq!(b12, 0, "{label} motion={motion}: 12-row settled rebuilds");
            assert_eq!(b60, 0, "{label} motion={motion}: 60-row settled rebuilds");
            // Scrolling card tables mount `span_y_of("tbc")` overlays, whose second-pass anchor fit
            // clears `clean_text_spans` for the commit; non-scrolling tables skip every settled row.
            if !scroll_wide {
                assert!(
                    tv60 <= tv12 + 4,
                    "{label} motion={motion}: text-layout visits must stay O(1) (12={tv12}, 60={tv60})",
                );
            }
            assert!(
                ph60 > ph12 + 100,
                "{label} motion={motion}: expected extra settled rows to hit paint-keep (12={ph12}, 60={ph60})",
            );
            assert!(
                pm60 <= pm12 + 8,
                "{label} motion={motion}: paint misses must stay O(1) (12={pm12}, 60={pm60})",
            );
        }
    }
}

#[test]
fn streaming_table_invalidates_rows_and_matches_full_parse() {
    let dark = Kit::neutral(true);
    let light = Kit::neutral(false);
    let size = (640.0, 600.0);
    let doc = Doc {
        src: "| Name | Link | Note |\n| --- | --- | --- |\n| a | [x](https://example.com/1) | s1 |\n| b | plain | s2 |\n| c | plain | s3 |\n".to_owned(),
        style: MarkdownStyle::from_kit(&dark).table_card(&dark).text_width(600.0),
        streaming: true,
        motion: false,
        scroll_wide: false,
        windowed: false,
        link_key: 1,
    };
    let mut rt = Runtime::new(doc, doc_view, size, Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    settle(&mut rt);
    assert_matches_fresh(&rt, size, 1.0, "initial");

    // 1. Append a new row of similar width: the previous last row gains its bottom card rule.
    reset_block_builds();
    rt.update(|d, _| d.src.push_str("| d | plain | s4 |\n"));
    settle(&mut rt);
    assert!(block_builds() >= 2, "expected previous last row and new row to rebuild");
    assert_matches_fresh(&rt, size, 1.0, "append-last-row-border");

    // 2. Append a wider row so column widths recalculate across every settled row.
    reset_block_builds();
    rt.update(|d, _| {
        d.src.push_str("| e | much_wider_column_value_forcing_relayout | s5 |\n");
    });
    settle(&mut rt);
    assert!(block_builds() >= 6, "expected header and all body rows to rebuild on widen");
    assert_matches_fresh(&rt, size, 1.0, "append-wider-row");

    // 3. Edit an earlier settled row's content.
    rt.update(|d, _| {
        d.src = d.src.replace("| b | plain | s2 |", "| b | edits | s2 |");
    });
    settle(&mut rt);
    assert_matches_fresh(&rt, size, 1.0, "edit-earlier-row");

    // 4. Change keyed link handler: the row containing a link must rebuild.
    reset_block_builds();
    rt.update(|d, _| d.link_key = 2);
    settle(&mut rt);
    assert!(block_builds() >= 1, "expected link row to rebuild on link_key change");
    assert_matches_fresh(&rt, size, 1.0, "link-key-change");

    // 5. Change theme, rule color, and cell padding with memo verification enabled.
    rt.verify_memos(MemoVerifyMode::Warn { every: 1 });
    rt.update(|d, _| {
        d.style = MarkdownStyle::from_kit(&light)
            .table_card(&light)
            .table_rules(Color { r: 0.2, g: 0.5, b: 0.8, a: 1.0 })
            .table_cell_padding(14.0, 12.0)
            .text_width(600.0);
    });
    settle(&mut rt);
    assert!(rt.stale_memo_reuses().is_empty(), "style: {:?}", rt.stale_memo_reuses());
    assert_matches_fresh(&rt, size, 1.0, "style-change");

    // 6. Narrow and widen text_width on the card table.
    for w in [260.0_f32, 560.0] {
        rt.update(|d, _| {
            d.style = d.style.clone().text_width(w);
        });
        settle(&mut rt);
        assert!(rt.stale_memo_reuses().is_empty(), "width={w}: {:?}", rt.stale_memo_reuses());
        assert_matches_fresh(&rt, size, 1.0, &format!("width-{w}"));
    }

    // 7. Change viewport scale.
    for scale in [1.5_f32, 2.0] {
        rt.set_viewport(size, scale);
        settle(&mut rt);
        assert!(rt.stale_memo_reuses().is_empty(), "scale={scale}: {:?}", rt.stale_memo_reuses());
        assert_matches_fresh(&rt, size, scale, &format!("scale-{scale}"));
    }

    // 8. Finish streaming and confirm parity with a fresh non-streaming full parse.
    rt.update(|d, _| d.streaming = false);
    settle(&mut rt);
    assert!(rt.stale_memo_reuses().is_empty(), "finish: {:?}", rt.stale_memo_reuses());
    assert_matches_fresh(&rt, size, 2.0, "finished-full-parse");

    // 9. Switch to TableShrink::Optimal at a narrow overflowing width (sticky first column),
    // then widen and verify no stale memo reuse or paint-keep mismatch (Optimal keeps a stateful
    // resize hysteresis latch across width transitions, so compare fresh on entry).
    rt.update(|d, _| {
        d.streaming = true;
        d.scroll_wide = true;
        d.style = d.style.clone().table_shrink(TableShrink::Optimal).text_width(260.0);
    });
    settle(&mut rt);
    assert!(rt.stale_memo_reuses().is_empty(), "optimal-260: {:?}", rt.stale_memo_reuses());
    assert_matches_fresh(&rt, size, 2.0, "optimal-width-260");

    rt.update(|d, _| {
        d.style = d.style.clone().text_width(560.0);
    });
    settle(&mut rt);
    assert!(rt.stale_memo_reuses().is_empty(), "optimal-560: {:?}", rt.stale_memo_reuses());
    assert_eq!(rt.paint_keep_mismatches(), 0, "optimal-560: paint-keep mismatch");
}

#[test]
fn table_plan_and_windowed_rows_keep_row_index_and_reuse_memo() {
    let kit = Kit::neutral(true);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(500.0);

    // TablePlan: header and body pieces carry 1-based rowIndex inside the cached build.
    let plan_src = make_table(40, "");
    let plan = Markdown::new(plan_src.as_str()).table_plan(0, &style).expect("table plan");
    let mut plan_rt = Runtime::new(
        (plan, 0u32),
        |(p, tick): &(TablePlan, u32), _| {
            let mut stack = col().w_full().child(p.render_header());
            for i in 0..p.body_row_count() {
                stack = stack.child(p.render_body_row(i));
            }
            col()
                .w_full()
                .h_full()
                .child(p.wrap_rows(stack))
                .child(text(format!("t{tick}")).key("tick"))
        },
        (540.0, 2_000.0),
        Env::new(true, 1.0),
    );
    plan_rt.set_paint_keep_strict(true);
    settle(&mut plan_rt);
    plan_rt.update(|(_, tick), _| *tick += 1);
    plan_rt.frame(1.0 / 60.0);
    assert_eq!(plan_rt.paint_keep_mismatches(), 0, "TablePlan: paint-keep mismatch");
    assert!(
        plan_rt.stats.layout_text_visited_nodes <= 4,
        "TablePlan: expected settled rows to stay memo-reused, visited={}",
        plan_rt.stats.layout_text_visited_nodes,
    );
    let tree = plan_rt.accessibility_json();
    assert_eq!(find_a11y(&tree, "th").expect("plan th")["rowIndex"], 1);
    assert_eq!(find_a11y(&tree, "r0").expect("plan r0")["rowIndex"], 2);
    assert_eq!(find_a11y(&tree, "r39").expect("plan r39")["rowIndex"], 41);

    // Windowed table (> WINDOW_TABLE_MIN_ROWS): rowIndex stays intact and no stale memo reuse.
    let win_doc = Doc {
        src: make_table(60, "| tail | a"),
        style,
        streaming: true,
        motion: false,
        scroll_wide: false,
        windowed: true,
        link_key: 1,
    };
    let mut win_rt = Runtime::new(win_doc, doc_view, (540.0, 320.0), Env::new(true, 1.0));
    win_rt.set_paint_keep_strict(true);
    win_rt.verify_memos(MemoVerifyMode::Warn { every: 1 });
    settle(&mut win_rt);
    win_rt.update(|d, _| d.src.push('b'));
    win_rt.frame(1.0 / 60.0);
    assert_eq!(win_rt.paint_keep_mismatches(), 0, "windowed: paint-keep mismatch");
    assert!(win_rt.stale_memo_reuses().is_empty(), "windowed: {:?}", win_rt.stale_memo_reuses());
    let win_tree = win_rt.accessibility_json();
    assert_eq!(find_a11y(&win_tree, "th").expect("win th")["rowIndex"], 1);
    assert_eq!(find_a11y(&win_tree, "r0").expect("win r0")["rowIndex"], 2);
    assert_eq!(find_a11y(&win_tree, "r1").expect("win r1")["rowIndex"], 3);
}
