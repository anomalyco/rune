//! Regression tests verifying sparse Markdown tables omit absent trailing cells and non-windowed
//! tables enforce [`MAX_TABLE_RENDERED_CELLS`] while preserving alignment, normal tables,
//! windowed tables, and [`TablePlan`].

use std::fmt::Write as _;

use rune::{Color, Cx, Env, Runtime, ScrollSpec, col};

use super::*;

fn make_header(cols: usize) -> String {
    let mut s = String::from("|");
    for c in 0..cols {
        write!(s, " h{c} |").unwrap();
    }
    s.push_str("\n|");
    for _ in 0..cols {
        s.push_str("---|");
    }
    s.push('\n');
    s
}

fn run_eager(src: &str, style: MarkdownStyle, width: f32, scroll_wide: bool) -> Runtime<(String, MarkdownStyle, f32, bool)> {
    let mut rt = Runtime::new(
        (src.to_owned(), style, width, scroll_wide),
        |(doc, st, w, sw): &(String, MarkdownStyle, f32, bool), _| {
            col().w(*w).child(Markdown::new(doc.as_str()).scroll_wide(*sw).render(st).key("md"))
        },
        (width.max(400.0), 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt
}

fn find_text<S>(rt: &Runtime<S>, needle: &str) -> bool {
    rt.elements().iter().any(|e| e.text.as_deref() == Some(needle))
}

#[test]
fn sparse_wide_table_omits_trailing_cells_and_caps_eager_rows() {
    const COLS: usize = 128;
    const ROWS: usize = 2_000;
    let mut src = make_header(COLS);
    for _ in 0..ROWS {
        src.push_str("|a|\n");
    }

    let (blocks, ..) = parser::parse_doc_with(&src, Dialect::default());
    let [Block::Table(t)] = blocks.as_slice() else {
        panic!("expected one table block");
    };
    assert_eq!(t.align.len(), COLS);
    assert_eq!(t.rows.len(), ROWS, "row count must remain exact for split/window metadata");
    assert!(t.rows.iter().all(|r| r.len() == 1), "absent trailing cells must not be padded");

    let expected_rows = (MAX_TABLE_RENDERED_CELLS / COLS).max(1);
    let expected_omitted = ROWS - expected_rows;

    for style in [
        MarkdownStyle::neutral(true),
        MarkdownStyle::neutral(true).table_body(Color::BLACK, 4.0, &[]),
    ] {
        let rt = run_eager(&src, style, 640.0, false);
        let els = rt.elements();
        assert_eq!(els.iter().filter(|e| e.role == "columnheader").count(), COLS);
        assert_eq!(els.iter().filter(|e| e.role == "cell").count(), expected_rows + 1);
        assert_eq!(els.iter().filter(|e| e.key.as_deref() == Some("ct")).count(), expected_rows);
        assert!(els.iter().any(|e| e.key.as_deref() == Some("trunc")));
        assert!(find_text(&rt, &format!("… {expected_omitted} more rows")));
    }
}

#[test]
fn dense_wide_table_caps_eager_rendered_cells() {
    const COLS: usize = 128;
    const ROWS: usize = 200;
    let mut src = make_header(COLS);
    let mut row = String::from("|");
    for _ in 0..COLS {
        row.push_str("x|");
    }
    row.push('\n');
    for _ in 0..ROWS {
        src.push_str(&row);
    }

    let expected_rows = (MAX_TABLE_RENDERED_CELLS / COLS).max(1);
    let expected_omitted = ROWS - expected_rows;
    let rt = run_eager(&src, MarkdownStyle::neutral(true), 640.0, false);
    let els = rt.elements();
    let cell_count = els.iter().filter(|e| e.role == "cell").count();
    assert_eq!(cell_count, expected_rows * COLS + 1);
    assert!(cell_count <= MAX_TABLE_RENDERED_CELLS + 1);
    assert!(els.iter().any(|e| e.key.as_deref() == Some("trunc")));
    assert!(find_text(&rt, &format!("… {expected_omitted} more rows")));
}

#[test]
fn interior_empty_cell_stays_aligned_while_trailing_cells_collapse_to_spacer() {
    let src = "| A | B | C |\n|---|---|---|\n| a | | c |\n| a |\n| | |\n";
    let (blocks, ..) = parser::parse_doc_with(src, Dialect::default());
    let [Block::Table(t)] = blocks.as_slice() else {
        panic!("expected one table block");
    };
    assert_eq!(t.rows.len(), 3);
    assert_eq!(t.rows[0].len(), 3, "interior empty cell must be preserved");
    assert_eq!(t.rows[1].len(), 1, "trailing absent cells must be omitted");
    assert!(t.rows[2].is_empty(), "all-empty row trims to zero stored cells while keeping the row");

    for (scroll_wide, style) in [
        (false, MarkdownStyle::neutral(true)),
        (true, MarkdownStyle::neutral(true).text_width(400.0)),
    ] {
        let rt = run_eager(src, style, 400.0, scroll_wide);
        let els = rt.elements();
        let by_suffix = |suf: &str| els.iter().find(|e| e.path.ends_with(suf));

        assert!(by_suffix("/r0/c1").is_some(), "interior empty cell element preserved (scroll_wide={scroll_wide})");
        assert!(by_suffix("/r0/ct").is_none());
        let th2 = by_suffix("/th/c2").expect("th/c2");
        let r0c2 = by_suffix("/r0/c2").expect("r0/c2");
        assert!(
            (th2.rect[0] - r0c2.rect[0]).abs() <= 1.0,
            "r0/c2 must align with th/c2: {:?} vs {:?}",
            r0c2.rect,
            th2.rect
        );

        assert!(by_suffix("/r1/c0").is_some());
        assert!(by_suffix("/r1/ct").is_some(), "trailing spacer reserves remaining columns");
        assert!(by_suffix("/r1/c1").is_none());
        assert!(by_suffix("/r1/c2").is_none());

        let r2c0 = by_suffix("/r2/c0").expect("all-empty row keeps c0 for line height");
        assert!(r2c0.rect[3] > 0.0, "all-empty row must retain positive height: {:?}", r2c0.rect);
        assert!(by_suffix("/r2/c1").is_none());
    }
}

#[test]
fn normal_table_renders_all_rows_without_truncation() {
    let mut src = make_header(4);
    for i in 0..20 {
        writeln!(src, "| a{i} | b{i} | c{i} | d{i} |").unwrap();
    }
    let rt = run_eager(&src, MarkdownStyle::neutral(true), 600.0, false);
    let els = rt.elements();
    assert_eq!(els.iter().filter(|e| e.role == "cell").count(), 80);
    assert!(els.iter().any(|e| e.key.as_deref() == Some("r19")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("trunc")));
}

#[test]
fn windowed_and_table_plan_keep_sparse_wide_tables_bounded() {
    const COLS: usize = 128;
    const ROWS: usize = 200;
    let mut src = make_header(COLS);
    for _ in 0..ROWS {
        src.push_str("|a|\n");
    }
    let style = MarkdownStyle::neutral(true);

    let mut rt = Runtime::new(
        (src.clone(), style.clone()),
        |(doc, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            col()
                .key("vp")
                .size(480.0, 200.0)
                .scroll(ScrollSpec { stick_bottom: false })
                .child(Markdown::new(doc.as_str()).windowed(true).render(st).key("md"))
        },
        (480.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);
    let els = rt.elements();
    assert!(els.iter().any(|e| e.key.as_deref() == Some("vrows")));
    assert!(!els.iter().any(|e| e.key.as_deref() == Some("trunc")));
    assert!(els.iter().filter(|e| e.role == "cell").count() < 200);

    let plan = Markdown::new(src).table_plan(0, &style).expect("table plan");
    assert_eq!(plan.body_row_count(), ROWS);
    let mut prt = Runtime::new(
        plan,
        |p: &TablePlan, _: &mut Cx<TablePlan>| col().w(600.0).child(p.wrap_rows(p.render_body_row(150))),
        (600.0, 200.0),
        Env::new(true, 1.0),
    );
    prt.frame(0.0);
    assert_eq!(prt.elements().iter().filter(|e| e.role == "cell").count(), 1);
}

#[test]
fn sparse_row_keeps_leading_column_divider_and_matches_header_under_constrained_flex() {
    let rule_color = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    for (scroll_wide, style) in [
        (false, MarkdownStyle::neutral(true).table_column_rules(Some(rule_color))),
        (true, MarkdownStyle::neutral(true).text_width(400.0).table_column_rules(Some(rule_color))),
    ] {
        let rt = run_eager("| A | B | C |\n|---|---|---|\n| a |\n", style, 400.0, scroll_wide);
        let els = rt.elements();
        let th1 = els.iter().find(|e| e.path.ends_with("/th/c1")).expect("th/c1");
        let rule = els.iter().find(|e| e.path.ends_with("/r0/ct/rule")).expect("trailing divider rule");
        assert_eq!(rule.fill, rule_color);
        assert!(
            (rule.rect[0] - th1.rect[0]).abs() <= 0.5,
            "trailing divider must align with column 1 (scroll_wide={scroll_wide}): {:?} vs {:?}",
            rule.rect,
            th1.rect
        );
        assert!((rule.rect[2] - 0.5).abs() <= 0.05);
        if scroll_wide {
            assert!(!els.iter().any(|e| e.path.ends_with("/r0/ct1")), "fixed widths use one spacer");
        }
    }

    let constrained = concat!(
        "| Medium Header | S | A Very Long Column Header That Needs Wrapping |\n",
        "|---|---|---|\n",
        "| Medium content value | x | Long body text that stretches the third column well past the container width |\n",
        "| Medium content value |\n",
    );
    for (label, style) in [
        ("widest_first", MarkdownStyle::neutral(true).table_shrink(TableShrink::WidestFirst)),
        ("widest_first_full", MarkdownStyle::neutral(true).table_shrink(TableShrink::WidestFirst).table_full_width(true)),
        ("proportional", MarkdownStyle::neutral(true).table_shrink(TableShrink::Proportional)),
        ("proportional_full", MarkdownStyle::neutral(true).table_shrink(TableShrink::Proportional).table_full_width(true)),
    ] {
        let rt = run_eager(constrained, style, 260.0, false);
        let els = rt.elements();
        let th0 = els.iter().find(|e| e.path.ends_with("/th/c0")).expect("th/c0");
        let r0c0 = els.iter().find(|e| e.path.ends_with("/r0/c0")).expect("r0/c0");
        let r1c0 = els.iter().find(|e| e.path.ends_with("/r1/c0")).expect("r1/c0");
        assert!((th0.rect[2] - r0c0.rect[2]).abs() <= 1.0, "{label}: full row matches header");
        assert!(
            (th0.rect[2] - r1c0.rect[2]).abs() <= 1.0,
            "{label}: sparse row c0 must match header c0 width: th={:?} r1={:?}",
            th0.rect,
            r1c0.rect
        );
        assert!(!els.iter().any(|e| e.path.ends_with("/r1/c1")));
        assert!(els.iter().any(|e| e.path.ends_with("/r1/ct")));
    }

    // Multiple identical trailing columns bucketed (`k = 4`) must match the header's shrink ratio.
    let multi = concat!(
        "| Primary Column Value | Long Identical Col | Long Identical Col | Long Identical Col | Long Identical Col |\n",
        "|---|---|---|---|---|\n",
        "| Primary Column Value | Long Identical Col | Long Identical Col | Long Identical Col | Long Identical Col |\n",
        "| Primary Column Value |\n",
    );
    for style in [
        MarkdownStyle::neutral(true).table_shrink(TableShrink::Proportional),
        MarkdownStyle::neutral(true).table_shrink(TableShrink::Proportional).table_full_width(true),
    ] {
        let rt = run_eager(multi, style, 360.0, false);
        let els = rt.elements();
        let th0 = els.iter().find(|e| e.path.ends_with("/th/c0")).expect("th/c0");
        let r1c0 = els.iter().find(|e| e.path.ends_with("/r1/c0")).expect("r1/c0");
        assert!(
            (th0.rect[2] - r1c0.rect[2]).abs() <= 1.0,
            "bucketed identical trailing cols must match header c0 width: th={:?} r1={:?}",
            th0.rect,
            r1c0.rect
        );
        assert!(els.iter().any(|e| e.path.ends_with("/r1/ct")));
        assert!(!els.iter().any(|e| e.path.ends_with("/r1/ct1")));
    }
}

#[cfg(not(target_arch = "wasm32"))]
const ASYNC_TEST_INTER: &[u8] = include_bytes!("../../../../rune/assets/Inter-Regular.ttf");
#[cfg(not(target_arch = "wasm32"))]
const ASYNC_TEST_PLEX: &[u8] = include_bytes!("../../../../rune/assets/IBMPlexMono-Regular.ttf");

#[cfg(not(target_arch = "wasm32"))]
fn assert_table_widths_async_fallback(
    ts: rune::text::TextSystem,
    family: &'static str,
    fake_path: &'static str,
    expect_same_font_epoch: bool,
) {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::sync::Arc;

    use rune::text::{FontBlob, font_epoch, metrics_stamp};
    use rune::{Family, TextStyle};

    const DOC: &str = "| a | b |\n|---|---|\n| iiiiiiii | x |\n| iiiiiiii | y |\n";

    struct State {
        style: MarkdownStyle,
        tick: u32,
        probe_widths: Cell<bool>,
        views: Cell<usize>,
        last_epoch: Cell<u64>,
        last_stamp: Cell<Option<(u64, u64)>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        s.views.set(s.views.get() + 1);
        let _ = s.tick;
        let out = col().w(600.0).child(Markdown::new(DOC).render(&s.style).key("md"));
        // Bypass `Markdown::render`'s whole-doc memo inside the lent `TextSystem` scope so
        // `TableMetricCaches::widths` hit/miss behavior is observed directly while `"md"` stays
        // mounted and memoized.
        if s.probe_widths.replace(false) {
            assert!(Markdown::new(DOC).table_plan(0, &s.style).is_some());
        }
        s.last_epoch.set(font_epoch());
        s.last_stamp.set(metrics_stamp());
        out
    }

    let col0_w = |rt: &Runtime<State>| {
        rt.elements()
            .iter()
            .find(|e| e.path.ends_with("/r0/c0"))
            .expect("r0/c0")
            .rect[2]
    };

    let table_font = TextStyle { family: Family::Named(family), ..TextStyle::new(14.0, 400.0) };
    let style = MarkdownStyle::neutral(true).table_font(table_font).table_header_weight(400.0);
    let mut rt = Runtime::with_text(
        State {
            style,
            tick: 0,
            probe_widths: Cell::new(false),
            views: Cell::new(0),
            last_epoch: Cell::new(0),
            last_stamp: Cell::new(None),
        },
        view,
        (600.0, 400.0),
        Env::new(true, 1.0),
        ts,
    );
    rt.set_live_waker(Arc::new(|| {}));
    rt.set_system_reduced_motion(true);
    rt.core_mut().enable_async_system_fallbacks();
    rt.text.set_defer_async_fallbacks_for_test(true);
    let renders = || super::super::RENDERS.with(Cell::get);

    // Frame 0: initial build while family is held pending measures rows without caching.
    measure::reset_last_sampled_body_rows();
    rt.frame(0.0);
    let w0 = col0_w(&rt);
    let epoch_before = rt.state.last_epoch.get();
    let renders_before = renders();
    assert_eq!(measure::last_sampled_body_rows(), 2);
    assert_eq!(rt.state.last_stamp.get(), None, "metrics_stamp must be None while family is pending");

    // Frames 1-2: repeat builds while still pending keep `"md"` memoized; probing `table_plan`
    // twice verifies `TableMetricCaches::widths` misses instead of caching unresolved widths.
    for (tick, t) in [(1u32, 1.0 / 60.0), (2u32, 2.0 / 60.0)] {
        measure::reset_last_sampled_body_rows();
        rt.update(|s, _| {
            s.tick = tick;
            s.probe_widths.set(true);
        });
        rt.frame(t);
        assert_eq!(renders(), renders_before, "pending render stays memoized before arrival");
        assert_eq!(measure::last_sampled_body_rows(), 2, "unresolved table widths must not be cached");
        assert!((col0_w(&rt) - w0).abs() <= 0.5);
    }

    // Frame 3: arrival with zero user input clears memo, rebuilds view(), and widens.
    let (views_before, rebuilds_before) = (rt.state.views.get(), rt.stats.rebuilds);
    measure::reset_last_sampled_body_rows();
    rt.text.push_installed_family_for_test(
        family.to_owned(),
        vec![(PathBuf::from(fake_path), FontBlob::from_static(ASYNC_TEST_PLEX))],
    );
    rt.frame(3.0 / 60.0);
    if expect_same_font_epoch {
        assert_eq!(rt.state.last_epoch.get(), epoch_before, "shared TextSystem must keep font_epoch unchanged");
    } else {
        assert_ne!(rt.state.last_epoch.get(), epoch_before, "isolated TextSystem advances lent font_epoch");
    }
    assert!(rt.state.last_stamp.get().is_some(), "metrics_stamp must settle once family arrives");
    assert_eq!(rt.state.views.get(), views_before + 1, "arrival must rebuild view() automatically");
    assert_eq!(rt.stats.rebuilds, rebuilds_before + 1);
    assert_eq!(renders(), renders_before + 1, "arrival must clear whole-doc memo and rebuild");
    assert_eq!(measure::last_sampled_body_rows(), 2, "arrival must re-measure table widths");
    let w1 = col0_w(&rt);
    assert!(w1 > w0 + 4.0, "column 0 must widen once IBM Plex Mono arrives: {w0} -> {w1}");

    // Frame 4: root-memoized static render bypassed `TableMetricCaches`, so the first settled
    // `table_plan` probe measures and populates it while `"md"` stays memoized.
    let renders_settled = renders();
    measure::reset_last_sampled_body_rows();
    rt.update(|s, _| {
        s.tick = 3;
        s.probe_widths.set(true);
    });
    rt.frame(4.0 / 60.0);
    assert_eq!(renders(), renders_settled, "settled render hits whole-doc memo");
    assert_eq!(measure::last_sampled_body_rows(), 2, "root-memoized static render bypasses table width cache");

    // Frame 5: repeat `table_plan` probe hits `TableMetricCaches::widths` populated on Frame 4.
    measure::reset_last_sampled_body_rows();
    rt.update(|s, _| {
        s.tick = 4;
        s.probe_widths.set(true);
    });
    rt.frame(5.0 / 60.0);
    assert_eq!(renders(), renders_settled, "settled render stays on whole-doc memo");
    assert_eq!(measure::last_sampled_body_rows(), 0, "settled table widths must hit cache");
    let w2 = col0_w(&rt);
    assert!((w2 - w1).abs() <= 0.5, "settled column 0 width must stay stable: {w1} -> {w2}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn table_widths_skip_unresolved_cache_and_widen_on_async_fallback() {
    use rune::text::{FontConfig, TextSystem, system_fonts_enabled};

    if !system_fonts_enabled() {
        return;
    }
    let ts = TextSystem::with_config(
        FontConfig::new().fonts(&[ASYNC_TEST_INTER]).families("Inter", "Inter").system_fonts(true),
    );
    assert_table_widths_async_fallback(ts, "RuneAsyncTableWidthProbe", "rune-async-table-width-probe.ttf", false);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn table_widths_shared_text_system_keeps_font_epoch_and_widens_on_fallback() {
    use rune::text::{TextSystem, system_fonts_enabled};

    if !system_fonts_enabled() {
        return;
    }
    std::thread::spawn(|| {
        let ts = TextSystem::new(&[ASYNC_TEST_INTER], ("Inter", "Inter"));
        assert!(!ts.is_isolated(), "TextSystem::new must be non-isolated");
        assert!(ts.shares_fonts(), "TextSystem::new must use a shared font collection");
        assert_table_widths_async_fallback(
            ts,
            "RuneTestAsyncFallback10518Shared",
            "rune-async-table-10518-shared.ttf",
            true,
        );
    })
    .join()
    .unwrap();
}

#[test]
fn direct_columns_match_cached_bit_exact_and_keep_cached_paths_populated() {
    use std::cell::Cell;
    use std::rc::Rc;

    let docs = [
        "| Plain | Bold | Code | RTL |\n|---|---|---|---|\n| alpha | **strong** | `fn main()` | مرحبا |\n| 12.34 | **bold `x`** | `key_1` | שלום |\n",
        "| `head_code` | Only | Sparse |\n|---|---|---|\n| a |\n| | `mid` | c |\n",
        "| Header | Only |\n|---|---|\n",
    ];
    let styles = [
        MarkdownStyle::neutral(true),
        MarkdownStyle::neutral(false).table_tabular_figures(true).table_header_pad(10.0, 6.0).table_cell_padding(8.0, 6.0),
    ];
    let bits = |v: &[f32]| -> Vec<u32> { v.iter().map(|w| w.to_bits()).collect() };
    for style in &styles {
        let md = Markdown::new("");
        let mut r_direct = super::super::render::test_renderer(&md, style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        r_direct.allow_inner_memo = false;
        let r_cached = super::super::render::test_renderer(&md, style, Rc::new(Vec::new()), Rc::new(Vec::new()));
        // Reuse the same `Renderer` across multiple tables to exercise the 2-slot `code_cell_tpl` cache.
        for src in docs.iter().chain(docs.iter()) {
            let (blocks, ..) = parser::parse_doc_with(src, Dialect::default());
            let [Block::Table(t)] = blocks.as_slice() else { panic!("expected table for {src:?}") };
            let n = t.align.len().max(t.head.len()).max(1);
            let got = r_direct.columns(t, None, None, &[], &[], n);
            let want = r_cached.columns(t, None, None, &[], &[], n);
            assert_eq!(bits(&got.natural), bits(&want.natural), "natural mismatch for {src:?}");
            assert_eq!(bits(&got.min), bits(&want.min), "min mismatch for {src:?}");
            assert_eq!(bits(&got.fit), bits(&want.fit), "fit mismatch for {src:?}");
        }
    }

    #[derive(Clone, Copy)]
    enum Mode {
        StaticDirect,
        StaticTextWidth,
        Streaming,
        Windowed,
    }
    struct Probe {
        mode: Mode,
        rows: Cell<usize>,
    }
    const SAMPLE: &str = "| K | V |\n|---|---|\n| `a` | one |\n| `b` | two |\n";
    fn view(s: &Probe, _: &mut Cx<Probe>) -> El {
        measure::reset_table_caches();
        let base = MarkdownStyle::neutral(true);
        let child = match s.mode {
            Mode::StaticDirect => Markdown::new(SAMPLE).render(&base),
            Mode::StaticTextWidth => Markdown::new(SAMPLE).render(&base.text_width(480.0)),
            Mode::Streaming => Markdown::new(SAMPLE).streaming(true).render(&base),
            Mode::Windowed => Markdown::new(SAMPLE).windowed(true).render(&base),
        };
        s.rows.set(measure::row_widths_count());
        col().key("vp").size(480.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(child.key("md"))
    }
    for (mode, expect_cached) in [
        (Mode::StaticDirect, false),
        (Mode::StaticTextWidth, true),
        (Mode::Streaming, true),
        (Mode::Windowed, true),
    ] {
        let mut rt = Runtime::new(Probe { mode, rows: Cell::new(usize::MAX) }, view, (480.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let count = rt.state.rows.get();
        if expect_cached {
            assert!(count > 0, "expected row_widths populated, got 0");
        } else {
            assert_eq!(count, 0, "root-memoized static render without text_width must bypass row_widths");
        }
    }
}
