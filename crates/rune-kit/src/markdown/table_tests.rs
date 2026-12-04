use rune::runtime::ElementInfo;
use rune::{Color, Cx, Env, Runtime, col};

use super::table::{auto_layout, widest_first_widths};
use super::*;

const PROSE_TABLE: &str = concat!(
    "| Item | Metric | Notes |\n",
    "|---|---|---|\n",
    "| Append-only file | more than 9,000 | Stores every mutation in sequence so crash recovery replays the tail without rewriting older pages on disk. |\n",
    "| Snapshot | 42 ms | Compact point-in-time image written asynchronously in the background while readers keep going. |\n",
);

const ALIGNED_TABLE: &str = concat!(
    "| Name | Score | Status |\n",
    "|:---|:---:|---:|\n",
    "| alpha | 98 | ok |\n",
    "| beta | 100 | done |\n",
);

const RTL_TABLE: &str = concat!(
    "| الاسم | القيمة | ملاحظات |\n",
    "|---|---|---|\n",
    "| ملف | 9000 | نص عربي طويل يمتد عبر عدة سطور لاختبار التفاف النص داخل الجدول |\n",
);

fn run_table(src: &str, style: MarkdownStyle, width: f32, scroll_wide: bool) -> Runtime<(String, MarkdownStyle, f32, bool)> {
    let mut rt = Runtime::new(
        (src.to_owned(), style, width, scroll_wide),
        |(doc, st, w, sw): &(String, MarkdownStyle, f32, bool), _: &mut Cx<(String, MarkdownStyle, f32, bool)>| {
            col().w(*w).child(Markdown::new(doc.as_str()).scroll_wide(*sw).render(st).key("md"))
        },
        (width.max(400.0), 800.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(false);
    rt.frame(0.0);
    rt
}

fn find_by_suffix<S>(rt: &Runtime<S>, suffix: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(suffix))
        .unwrap_or_else(|| panic!("missing element ending with {suffix:?}"))
}

fn by_text<S>(rt: &Runtime<S>, needle: &str) -> ElementInfo {
    rt.elements()
        .into_iter()
        .find(|e| {
            e.text.as_deref().is_some_and(|t| {
                t == needle || t.chars().filter(|&c| !matches!(c, '\u{2066}'..='\u{2069}')).eq(needle.chars())
            })
        })
        .unwrap_or_else(|| panic!("missing text {needle:?}"))
}

#[test]
fn defaults_are_unchanged() {
    let style = MarkdownStyle::neutral(true);
    assert_eq!(style.table_col_rule, None);
    assert_eq!(style.table_row_hover, None);
    assert_eq!(style.table_shrink, TableShrink::Proportional);
    assert_eq!(TableShrink::default(), TableShrink::Proportional);

    let rt = run_table(PROSE_TABLE, style, 500.0, false);
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref() == Some("rule")),
        "default table emits no column rules"
    );
    assert!(
        !rt.elements().iter().any(|e| e.key.as_deref().is_some_and(|k| k.starts_with('g'))),
        "default table emits no gap elements"
    );
}

#[test]
fn column_rules_place_height_width_invariance_and_rtl() {
    let rule_color = Color { r: 0.2, g: 0.4, b: 0.8, a: 1.0 };
    let plain = MarkdownStyle::neutral(true);
    let ruled = plain.clone().table_column_rules(Some(rule_color));

    // LTR: column widths do not change, rules appear on j > 0 only at leading edge with full row height.
    let rt_plain = run_table(PROSE_TABLE, plain, 500.0, false);
    let rt_ruled = run_table(PROSE_TABLE, ruled.clone(), 500.0, false);

    for row in ["th", "r0", "r1"] {
        let row_rect = find_by_suffix(&rt_ruled, &format!("/{row}")).rect;
        for j in 0..3 {
            let p_cell = find_by_suffix(&rt_plain, &format!("/{row}/c{j}"));
            let r_cell = find_by_suffix(&rt_ruled, &format!("/{row}/c{j}"));
            assert_eq!(p_cell.rect, r_cell.rect, "column rules must take no layout room ({row}/c{j})");
        }
        assert!(
            !rt_ruled.elements().iter().any(|e| e.path.ends_with(&format!("/{row}/c0/rule"))),
            "first column has no leading rule ({row})"
        );
        for j in 1..3 {
            let cell = find_by_suffix(&rt_ruled, &format!("/{row}/c{j}"));
            let rule = find_by_suffix(&rt_ruled, &format!("/{row}/c{j}/rule"));
            assert_eq!(rule.fill, rule_color);
            assert!((rule.rect[0] - cell.rect[0]).abs() < 0.01, "LTR rule sits at cell left edge: {rule:?} vs {cell:?}");
            assert!((rule.rect[2] - 0.5).abs() < 0.01, "rule width is 0.5pt: {rule:?}");
            assert!((rule.rect[1] - row_rect[1]).abs() < 0.01, "rule starts at row top");
            assert!((rule.rect[3] - row_rect[3]).abs() < 0.01, "rule spans full row height ({row}): {rule:?} vs {row_rect:?}");
        }
    }

    // One-column table emits no column rules.
    let single = run_table("| Only |\n|---|\n| one |\n", ruled.clone(), 400.0, false);
    assert!(!single.elements().iter().any(|e| e.key.as_deref() == Some("rule")));

    // RTL table: column rules stand on the right edge of every column after the first.
    let rt_rtl = run_table(RTL_TABLE, ruled, 420.0, false);
    for row in ["th", "r0"] {
        let row_rect = find_by_suffix(&rt_rtl, &format!("/{row}")).rect;
        assert!(!rt_rtl.elements().iter().any(|e| e.path.ends_with(&format!("/{row}/c0/rule"))));
        for j in 1..3 {
            let cell = find_by_suffix(&rt_rtl, &format!("/{row}/c{j}"));
            let rule = find_by_suffix(&rt_rtl, &format!("/{row}/c{j}/rule"));
            let cell_right = cell.rect[0] + cell.rect[2];
            let rule_right = rule.rect[0] + rule.rect[2];
            assert!(
                (rule_right - cell_right).abs() < 0.01,
                "RTL rule sits at cell right edge ({row}/c{j}): rule={:?} cell={:?}",
                rule.rect,
                cell.rect
            );
            assert!((rule.rect[2] - 0.5).abs() < 0.01);
            assert!((rule.rect[3] - row_rect[3]).abs() < 0.01);
        }
    }
}

#[test]
fn row_hover_paints_body_rows_only_and_never_header() {
    let hover = Color { r: 0.15, g: 0.45, b: 0.85, a: 0.5 };
    let want = hover.premul(1.0);
    let has_hover_rect = |rt: &Runtime<(String, MarkdownStyle, f32, bool)>, row_rect: [f32; 4]| {
        rt.instances.iter().any(|i| {
            i.params[1] == rune::render::KIND_RECT
                && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
                && (i.rect[1] - row_rect[1]).abs() < 1.0
                && (i.rect[3] - row_rect[3]).abs() < 1.0
        })
    };

    // Outlined table: body rows hover, last row rounds bottom corners inside outline, header never hovers.
    let style = MarkdownStyle::neutral(true).table_row_hover(Some(hover));
    let mut rt = run_table(PROSE_TABLE, style, 500.0, false);
    let th = find_by_suffix(&rt, "/th").rect;
    let r0 = find_by_suffix(&rt, "/r0").rect;
    let r1 = find_by_suffix(&rt, "/r1").rect;

    assert!(!has_hover_rect(&rt, r0) && !has_hover_rect(&rt, r1) && !has_hover_rect(&rt, th));

    // Move pointer over header row: must not paint hover overlay.
    rt.pointer_move(th[0] + 10.0, th[1] + th[3] * 0.5);
    rt.frame(1.0 / 60.0);
    assert!(!has_hover_rect(&rt, th), "header row must never take table_row_hover");

    // Move pointer over first body row r0: r0 paints hover, r1 does not.
    rt.pointer_move(r0[0] + 10.0, r0[1] + r0[3] * 0.5);
    rt.frame(2.0 / 60.0);
    assert!(has_hover_rect(&rt, r0), "body row r0 must paint hover overlay");
    assert!(!has_hover_rect(&rt, r1), "unhovered body row r1 must not paint hover overlay");

    // Move pointer over last body row r1: r1 paints hover with bottom corner clip matching outline inset.
    rt.pointer_move(r1[0] + 10.0, r1[1] + r1[3] * 0.5);
    rt.frame(3.0 / 60.0);
    let r1_inst = rt
        .instances
        .iter()
        .find(|i| {
            i.params[1] == rune::render::KIND_RECT
                && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
                && (i.rect[1] - r1[1]).abs() < 1.0
        })
        .expect("last body row r1 must paint hover overlay");
    assert_eq!(
        rune::render::unpack_clip_radii(r1_inst.fade[3]),
        [0.0, 0.0, 5.5, 5.5],
        "last body row hover stays inside the outlined frame's rounded bottom corners"
    );

    // Moving pointer off the table clears hover after the exit fade.
    rt.pointer_move(10.0, r1[1] + r1[3] + 40.0);
    rt.frame(4.0 / 60.0);
    rt.frame(0.5);
    assert!(!has_hover_rect(&rt, r0) && !has_hover_rect(&rt, r1), "hover clears once pointer leaves");

    // Card table (table_body): body rows hover, header never does.
    let k = crate::Kit::neutral(true);
    let card_style = MarkdownStyle::from_kit(&k).table_card(&k).table_row_hover(Some(hover));
    let mut rt_card = run_table(PROSE_TABLE, card_style, 500.0, false);
    let c_th = find_by_suffix(&rt_card, "/th").rect;
    let c_r0 = find_by_suffix(&rt_card, "/r0").rect;
    rt_card.pointer_move(c_th[0] + 10.0, c_th[1] + c_th[3] * 0.5);
    rt_card.frame(1.0 / 60.0);
    assert!(!has_hover_rect(&rt_card, c_th), "card table header never hovers");
    rt_card.pointer_move(c_r0[0] + 10.0, c_r0[1] + c_r0[3] * 0.5);
    rt_card.frame(2.0 / 60.0);
    assert!(has_hover_rect(&rt_card, c_r0), "card table body row hovers");
}

#[test]
fn widest_first_flex_keeps_short_columns_on_one_line_and_matches_proportional_when_wide() {
    let base = MarkdownStyle::neutral(true);
    let one_line_h = by_text(&run_table(PROSE_TABLE, base.clone(), 1600.0, false), "more than 9,000").rect[3];

    // At 500 pt, Proportional shrinks short columns too so they wrap; WidestFirst keeps them on one line.
    let rt_prop = run_table(PROSE_TABLE, base.clone(), 500.0, false);
    let rt_wf = run_table(PROSE_TABLE, base.clone().table_shrink(TableShrink::WidestFirst), 500.0, false);

    assert!(
        by_text(&rt_prop, "more than 9,000").rect[3] > one_line_h + 1.0,
        "proportional wraps the short column in a 500 pt layout"
    );
    assert!(
        (by_text(&rt_wf, "more than 9,000").rect[3] - one_line_h).abs() < 0.5,
        "widest-first keeps 'more than 9,000' on one line"
    );
    assert!(
        (by_text(&rt_wf, "Append-only file").rect[3] - one_line_h).abs() < 0.5,
        "widest-first keeps 'Append-only file' on one line"
    );
    // Prose column takes the narrowing.
    assert!(
        find_by_suffix(&rt_wf, "/r0/c2").rect[2] < find_by_suffix(&rt_prop, "/r0/c2").rect[2],
        "widest column gives way first"
    );

    // Same with table_full_width(true) at 500 pt (narrowing) AND at 600 pt on a short aligned table (extra room).
    let rt_wf_full_narrow = run_table(
        PROSE_TABLE,
        base.clone().table_full_width(true).table_shrink(TableShrink::WidestFirst),
        500.0,
        false,
    );
    assert!(
        (by_text(&rt_wf_full_narrow, "more than 9,000").rect[3] - one_line_h).abs() < 0.5,
        "full-width widest-first still keeps short column on one line when narrowing"
    );

    // When a full-width table has extra room, WidestFirst puts every column's text (Start, Center, End)
    // and column rules at the exact same x positions as Proportional.
    let rule_color = Color { r: 0.3, g: 0.5, b: 0.7, a: 1.0 };
    let rt_p_wide = run_table(
        ALIGNED_TABLE,
        base.clone().table_full_width(true).table_column_rules(Some(rule_color)),
        600.0,
        false,
    );
    let rt_w_wide = run_table(
        ALIGNED_TABLE,
        base.clone()
            .table_full_width(true)
            .table_column_rules(Some(rule_color))
            .table_shrink(TableShrink::WidestFirst),
        600.0,
        false,
    );
    for (label, align) in [
        ("Name", Align::Start),
        ("alpha", Align::Start),
        ("Score", Align::Center),
        ("98", Align::Center),
        ("Status", Align::End),
        ("ok", Align::End),
    ] {
        let p_rect = by_text(&rt_p_wide, label).rect;
        let w_rect = by_text(&rt_w_wide, label).rect;
        let edge = |r: [f32; 4]| match align {
            Align::Start => r[0],
            Align::Center => r[0] + r[2] * 0.5,
            Align::End => r[0] + r[2],
        };
        assert!(
            (edge(p_rect) - edge(w_rect)).abs() < 0.75,
            "full-width WidestFirst aligns {label:?} ({align:?}) where Proportional does: prop={p_rect:?} wf={w_rect:?}"
        );
    }
    // Column rules sit at the exact same column boundaries as Proportional for Start, Center, and End columns.
    for row in ["th", "r0"] {
        let p_rules: Vec<f32> = rt_p_wide
            .elements()
            .into_iter()
            .filter(|e| e.path.contains(&format!("/{row}/")) && e.key.as_deref() == Some("rule"))
            .map(|e| e.rect[0])
            .collect();
        let w_rules: Vec<f32> = rt_w_wide
            .elements()
            .into_iter()
            .filter(|e| e.path.contains(&format!("/{row}/")) && e.key.as_deref() == Some("rule"))
            .map(|e| e.rect[0])
            .collect();
        assert_eq!(p_rules.len(), 2);
        assert_eq!(w_rules.len(), 2);
        for (px, wx) in p_rules.iter().zip(&w_rules) {
            assert!(
                (px - wx).abs() < 0.75,
                "full-width WidestFirst column rule matches Proportional ({row}): prop={p_rules:?} wf={w_rules:?}"
            );
        }
    }

    // RTL full-width WidestFirst + column rules across Start, Center, End alignments (wide and narrow).
    const RTL_ALIGNED: &str = concat!(
        "| الاسم | النتيجة | الحالة |\n",
        "|:---|:---:|---:|\n",
        "| ألف | 98 | تمام |\n",
    );
    let rt_rtl_p = run_table(
        RTL_ALIGNED,
        base.clone().table_full_width(true).table_column_rules(Some(rule_color)),
        600.0,
        false,
    );
    let rt_rtl_w = run_table(
        RTL_ALIGNED,
        base.clone()
            .table_full_width(true)
            .table_column_rules(Some(rule_color))
            .table_shrink(TableShrink::WidestFirst),
        600.0,
        false,
    );
    for row in ["th", "r0"] {
        let p_rules: Vec<f32> = rt_rtl_p
            .elements()
            .into_iter()
            .filter(|e| e.path.contains(&format!("/{row}/")) && e.key.as_deref() == Some("rule"))
            .map(|e| e.rect[0] + e.rect[2])
            .collect();
        let w_rules: Vec<f32> = rt_rtl_w
            .elements()
            .into_iter()
            .filter(|e| e.path.contains(&format!("/{row}/")) && e.key.as_deref() == Some("rule"))
            .map(|e| e.rect[0] + e.rect[2])
            .collect();
        assert_eq!(p_rules.len(), 2);
        assert_eq!(w_rules.len(), 2);
        for (px, wx) in p_rules.iter().zip(&w_rules) {
            assert!(
                (px - wx).abs() < 0.75,
                "RTL full-width WidestFirst column rule right-edge matches Proportional ({row}): prop={p_rules:?} wf={w_rules:?}"
            );
        }
    }

    // Accessibility tree stays unchanged (column rules and full-width gaps are a11y_hidden).
    let rt_a11y_plain = run_table(ALIGNED_TABLE, base.clone().table_full_width(true), 600.0, false);
    assert_eq!(
        rt_a11y_plain.accessibility_json().to_string().matches("\"role\"").count(),
        rt_w_wide.accessibility_json().to_string().matches("\"role\"").count(),
        "column rules and hidden gaps must not add accessibility nodes"
    );
}

#[test]
fn widest_first_fixed_text_width_and_water_filling_math() {
    // Unit tests for widest_first_widths / auto_layout including tricky simultaneous min + max constraints.
    let w = widest_first_widths(&[80.0, 120.0, 600.0], &[40.0, 50.0, 60.0], 500.0);
    assert_eq!(w, vec![80.0, 120.0, 300.0]);

    // Min violation outweighs max violation: col 1 (hi=96) must NOT freeze at 96 when col 0 forces share down to 95.
    let w2 = widest_first_widths(&[110.0, 96.0, 400.0], &[110.0, 20.0, 20.0], 300.0);
    assert_eq!(w2, vec![110.0, 95.0, 95.0]);

    // Equal min and max violations (net == 0): both freeze cleanly.
    let w3 = widest_first_widths(&[120.0, 80.0, 400.0], &[120.0, 20.0, 20.0], 300.0);
    assert_eq!(w3, vec![120.0, 80.0, 100.0]);

    // auto_layout with room + full=true matches Proportional.
    let a_prop = auto_layout(&[100.0, 300.0], &[40.0, 60.0], 600.0, true, TableShrink::Proportional);
    let a_wf = auto_layout(&[100.0, 300.0], &[40.0, 60.0], 600.0, true, TableShrink::WidestFirst);
    assert_eq!(a_prop, vec![150.0, 450.0]);
    assert_eq!(a_wf, a_prop);

    // auto_layout when narrowest >= avail returns fit (overflow scrolls sideways).
    let a_over = auto_layout(&[200.0, 400.0], &[150.0, 200.0], 300.0, false, TableShrink::WidestFirst);
    assert_eq!(a_over, vec![150.0, 200.0]);

    // End-to-end fixed text_width + scroll_wide layout path.
    let base = MarkdownStyle::neutral(true).text_width(500.0);
    let one_line_h = by_text(&run_table(PROSE_TABLE, MarkdownStyle::neutral(true), 1600.0, false), "more than 9,000").rect[3];
    let rt_fixed_wf = run_table(PROSE_TABLE, base.clone().table_shrink(TableShrink::WidestFirst), 500.0, true);
    assert!(
        (by_text(&rt_fixed_wf, "more than 9,000").rect[3] - one_line_h).abs() < 0.5,
        "fixed text_width + scroll_wide WidestFirst keeps short column on one line"
    );
    assert!(
        (by_text(&rt_fixed_wf, "Append-only file").rect[3] - one_line_h).abs() < 0.5,
        "fixed text_width + scroll_wide WidestFirst keeps first short column on one line"
    );
}

#[test]
fn new_table_style_fields_affect_hash_and_invalidate_cache() {
    const C: Color = Color { r: 0.4, g: 0.5, b: 0.6, a: 0.5 };
    let base = MarkdownStyle::neutral(true);
    assert_ne!(hash_of(&base), hash_of(base.clone().table_column_rules(Some(C))));
    assert_ne!(hash_of(&base), hash_of(base.clone().table_row_hover(Some(C))));
    assert_ne!(hash_of(&base), hash_of(base.clone().table_shrink(TableShrink::WidestFirst)));

    let mut rt = Runtime::new(
        (false, false, TableShrink::Proportional),
        |(rules, hover, shrink): &(bool, bool, TableShrink), _: &mut Cx<(bool, bool, TableShrink)>| {
            let st = MarkdownStyle::neutral(true)
                .table_column_rules(rules.then_some(C))
                .table_row_hover(hover.then_some(C))
                .table_shrink(*shrink);
            col().w(500.0).child(Markdown::new(PROSE_TABLE).render(&st).key("md"))
        },
        (500.0, 600.0),
        Env::new(true, 1.0),
    );
    RENDERS.with(|n| n.set(0));
    rt.frame(0.0);
    let r0 = RENDERS.with(Cell::get);
    rt.update(|s, tx| { tx.instant(); s.0 = true; });
    rt.frame(1.0 / 60.0);
    let r1 = RENDERS.with(Cell::get);
    assert!(r1 > r0, "toggling table_column_rules must invalidate outer Markdown cache");

    rt.update(|s, tx| { tx.instant(); s.1 = true; });
    rt.frame(2.0 / 60.0);
    let r2 = RENDERS.with(Cell::get);
    assert!(r2 > r1, "toggling table_row_hover must invalidate outer Markdown cache");

    rt.update(|s, tx| { tx.instant(); s.2 = TableShrink::WidestFirst; });
    rt.frame(3.0 / 60.0);
    let r3 = RENDERS.with(Cell::get);
    assert!(r3 > r2, "toggling table_shrink must invalidate outer Markdown cache");
}

/// A two-column table that fits inside a 696 pt prose measure.
const NARROW_TABLE: &str = concat!(
    "| Who | Role |\n",
    "|---|---|\n",
    "| Ada | Writer |\n",
);

/// A ten-column table whose every column's longest word is ~170 pt, so even at the 120 pt
/// minimum each column needs its padding and the narrowest total (1,400 pt) overflows 1,200.
const MEGA_TABLE: &str = concat!(
    "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    "|---|---|---|---|---|---|---|---|---|---|\n",
    "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
);

fn rect_of<S>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element with key {key:?}"))
        .rect
}

fn table_cards<S>(rt: &Runtime<S>) -> Vec<[f32; 4]> {
    rt.elements()
        .into_iter()
        .filter(|e| e.role == "table")
        .map(|e| e.rect)
        .collect()
}

/// The right-edge fade widths of every painted instance, in window points.
fn right_fades<S>(rt: &Runtime<S>) -> Vec<f32> {
    rt.instances
        .iter()
        .map(|i| rune::render::unpack_fade(i.fade).0[2])
        .filter(|w| *w > 0.0)
        .collect()
}

#[test]
fn table_fade_softens_only_overflowing_tables_and_zero_disables_it() {
    let base = MarkdownStyle::neutral(true).text_width(1200.0);

    // An overflowing table fades its right edge (at rest, all of it is hidden) but not its left,
    // where nothing has scrolled away yet.
    let rt = run_table(MEGA_TABLE, base.clone().table_fade(24.0), 1200.0, true);
    let fades = right_fades(&rt);
    assert!(!fades.is_empty(), "an overflowing table must fade its right edge");
    assert!(
        fades.iter().all(|w| (w - 24.0).abs() < 0.5),
        "the fade is 24 pt, got {fades:?}"
    );
    assert!(
        rt.instances.iter().all(|i| rune::render::unpack_fade(i.fade).0[0] == 0.0),
        "at rest the left edge is hard"
    );
    assert!(
        rt.instances.iter().all(|i| rune::render::unpack_fade(i.fade).0[1] == 0.0),
        "a horizontal viewport leaves its top edge hard"
    );

    // The default is 24 points.
    assert_eq!(MarkdownStyle::neutral(true).table_fade, 24.0);

    // table_fade(0.0) is the old hard edge: not a single faded instance.
    let rt_hard = run_table(MEGA_TABLE, base.clone().table_fade(0.0), 1200.0, true);
    assert!(right_fades(&rt_hard).is_empty(), "table_fade(0.0) must clip at a hard edge");

    // The plain scroll-wide path, with no known text width, fades the same way.
    let rt_plain = run_table(MEGA_TABLE, MarkdownStyle::neutral(true).table_fade(24.0), 1200.0, true);
    let plain_fades = right_fades(&rt_plain);
    assert!(
        !plain_fades.is_empty() && plain_fades.iter().all(|w| (w - 24.0).abs() < 0.5),
        "the no-text-width scroll path fades too, got {plain_fades:?}"
    );

    // A table that fits (or one scrolled to its end) never fades: the edge is content-aware.
    let rt_fit = run_table(NARROW_TABLE, base.clone().table_fade(24.0), 1200.0, true);
    assert!(right_fades(&rt_fit).is_empty(), "a table that fits keeps both edges hard");

    // Negative and non-finite values clamp to 0.
    for bad in [-4.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(base.clone().table_fade(bad).table_fade, 0.0, "table_fade({bad:?})");
    }
}

#[test]
fn prose_center_centres_every_top_level_block_and_breaks_wide_tables_out_symmetrically() {
    let doc = concat!(
        "Intro prose that sits in a centred 696 pt measure.\n\n",
        "| Who | Role |\n",
        "|---|---|\n",
        "| Ada | Writer |\n\n",
        "| Item | Metric | Notes |\n",
        "|---|---|---|\n",
        "| Append-only file | more than 9,000 | Stores every mutation in sequence so crash recovery replays the tail without rewriting older pages on disk. |\n",
        "| Snapshot | 42 ms | Compact point-in-time image written asynchronously in the background while readers keep going. |\n\n",
        "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|---|---|---|---|---|---|---|\n",
        "| Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n\n",
        "```rust\nlet centred = true;\n```\n\n",
        "---\n",
    );
    let style = MarkdownStyle::neutral(true)
        .text_width(1200.0)
        .prose_width(696.0)
        .prose_center(true)
        .table_full_width(true);

    // Natural widths, measured in a 4,000 pt column with no text width: the narrow table is a
    // little over 100 pt and the middle one is between the prose width and the column.
    let natural_cards = |src: &str| -> Vec<f32> {
        let rt = run_table(src, MarkdownStyle::neutral(true), 4000.0, false);
        table_cards(&rt).into_iter().map(|r| r[2]).collect()
    };
    let narrow_natural = natural_cards(NARROW_TABLE)[0];
    let medium_natural = natural_cards(doc)[1];
    assert!(narrow_natural < 696.0, "narrow table natural {narrow_natural} must fit the prose width");
    assert!(
        medium_natural > 700.0 && medium_natural < 1200.0,
        "medium table natural {medium_natural} must sit between the prose width and the column"
    );

    let rt = run_table(doc, style, 1200.0, true);

    // Prose stays at the prose width, centred in the column (x 252..948).
    for key in ["b0", "b4", "b5"] {
        let r = rect_of(&rt, key);
        assert!((r[2] - 696.0).abs() < 0.5, "{key} caps at 696 pt, got {r:?}");
        assert!((r[0] - 252.0).abs() < 0.5, "{key} centres at x=252, got {r:?}");
    }

    let cards = table_cards(&rt);
    assert_eq!(cards.len(), 3, "three tables render");

    // Case 1: narrower than the prose measure. A full-width table keeps the prose measure, so it
    // lines up with the paragraphs above and below.
    let narrow = cards[0];
    assert!((narrow[2] - 696.0).abs() < 0.5, "case 1 card is 696 pt, got {narrow:?}");
    assert!((narrow[0] - 252.0).abs() < 0.5, "case 1 centred at x=252, got {narrow:?}");

    // Case 2: wider than the prose measure but narrower than the column: it breaks out evenly on
    // both sides at its natural width, no clipping and nothing to scroll.
    let medium = cards[1];
    assert!(
        medium[2] > 696.0 && medium[2] <= 1200.5,
        "case 2 breaks out past 696 pt without passing the column, got {medium:?}"
    );
    assert!((medium[0] + medium[2] / 2.0 - 600.0).abs() < 0.5, "case 2 is centred, got {medium:?}");
    assert!((medium[0] - (1200.0 - medium[2]) / 2.0).abs() < 0.5, "case 2 is symmetric, got {medium:?}");

    // Case 3: wider than the column: the card takes the column's width and its rows scroll.
    let mega = cards[2];
    assert!((mega[0]).abs() < 0.5 && (mega[2] - 1200.0).abs() < 0.5, "case 3 fills the column, got {mega:?}");

    // Each table's viewport is exactly as wide as its card, so the card is what centres.
    let v1 = find_by_suffix(&rt, "/b1/scroll").rect;
    let v2 = find_by_suffix(&rt, "/b2/scroll").rect;
    let v3 = find_by_suffix(&rt, "/b3/scroll").rect;
    assert!((v1[0] - narrow[0]).abs() < 0.5 && (v1[2] - narrow[2]).abs() < 0.5, "case 1 viewport: {v1:?}");
    assert!((v2[0] - medium[0]).abs() < 0.5 && (v2[2] - medium[2]).abs() < 0.5, "case 2 viewport: {v2:?}");

    // Only the table that overflows has anything hidden under an edge, so only it fades; the
    // other two clip nothing and scroll nothing.
    let faded: Vec<[f32; 4]> = rt
        .instances
        .iter()
        .filter(|i| rune::render::unpack_fade(i.fade).0[2] > 0.0)
        .map(|i| i.rect)
        .collect();
    assert!(!faded.is_empty(), "case 3's overflowing rows fade instead of clipping at a hard edge");
    assert!(
        faded.iter().all(|r| r[1] >= v3[1] - 1.0 && r[1] < v3[1] + v3[3]),
        "only case 3 fades, got {faded:?} against viewports {v1:?} {v2:?} {v3:?}"
    );
}

#[test]
fn prose_center_is_off_by_default_and_centres_rtl_prose_and_tables() {
    // Off by default: prose stays at the column's start edge, as before.
    let base = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0);
    let rt = run_table("Intro prose.\n\n| Who | Role |\n|---|---|\n| Ada | Writer |\n", base, 1200.0, true);
    let prose = rect_of(&rt, "b0");
    assert!((prose[0]).abs() < 0.5 && (prose[2] - 696.0).abs() < 0.5, "default prose is start-aligned, got {prose:?}");

    // Right to left: the same blocks centre on the column's middle.
    let rtl = concat!(
        "فقرة عربية تختبر المحاذاة الوسطية داخل عمود أوسع.\n\n",
        "| الاسم | القيمة |\n",
        "|---|---|\n",
        "| ملف | 9000 |\n",
    );
    let style = MarkdownStyle::neutral(true)
        .text_width(800.0)
        .prose_width(480.0)
        .prose_center(true)
        .table_full_width(true);
    let rt_rtl = run_table(rtl, style, 800.0, true);
    let prose = rect_of(&rt_rtl, "b0");
    assert!(
        (prose[0] - 160.0).abs() < 0.5 && (prose[2] - 480.0).abs() < 0.5,
        "RTL prose centres at x=160..640, got {prose:?}"
    );
    let cards = table_cards(&rt_rtl);
    let card = cards[0];
    assert!(
        (card[0] - 160.0).abs() < 0.5 && (card[2] - 480.0).abs() < 0.5,
        "the RTL table keeps the prose measure, got {card:?}"
    );

    // Without a known text width or scroll-wide, a full-width table still keeps the prose measure
    // and centres, rather than reaching for the wider column.
    let plain = MarkdownStyle::neutral(true).prose_width(480.0).prose_center(true).table_full_width(true);
    let rt_plain = run_table("Intro.\n\n| Who | Role |\n|---|---|\n| Ada | Writer |\n", plain, 800.0, false);
    let prose = rect_of(&rt_plain, "b0");
    assert!((prose[0] - 160.0).abs() < 0.5 && (prose[2] - 480.0).abs() < 0.5, "centred prose: {prose:?}");
    let card = table_cards(&rt_plain)[0];
    assert!(
        (card[0] - 160.0).abs() < 0.5 && (card[2] - 480.0).abs() < 0.5,
        "a plain full-width table keeps the prose measure, got {card:?}"
    );
}

/// Prefixes every line of `src` with `prefix` (a quote's `> ` or a list item's indent).
fn nest(prefix: &str, src: &str) -> String {
    src.lines().map(|l| format!("{prefix}{l}\n")).collect()
}

#[test]
fn nested_tables_stay_inside_their_quote_or_list_under_a_prose_measure() {
    let bar = [Color::WHITE, Color::BLACK];
    for center in [true, false] {
        let style = MarkdownStyle::neutral(true)
            .text_width(1200.0)
            .prose_width(696.0)
            .prose_center(center)
            .table_full_width(true)
            .table_scroll_bar(bar[0], bar[1]);
        let left = if center { 252.0 } else { 0.0 };

        // In a quote: flush at the quote's indent, never past the quote's right edge.
        let rt = run_table(&nest("> ", NARROW_TABLE), style.clone(), 1200.0, true);
        let quote = rect_of(&rt, "b0");
        assert!((quote[0] - left).abs() < 0.5 && (quote[2] - 696.0).abs() < 0.5, "center={center}: quote {quote:?}");
        let inset = style.quote.width + style.quote.pad;
        let card = table_cards(&rt)[0];
        assert!((card[0] - (left + inset)).abs() < 0.5, "center={center}: quoted table starts at the indent, got {card:?}");
        assert!((card[0] + card[2] - (left + 696.0)).abs() < 0.5, "center={center}: quoted table fills the quote, got {card:?}");

        // In a list item: after the marker, inside the list's measure.
        let rt = run_table(&format!("- Item\n\n{}", nest("  ", NARROW_TABLE)), style.clone(), 1200.0, true);
        let list = rect_of(&rt, "b0");
        let card = table_cards(&rt)[0];
        assert!(card[0] > list[0] + 1.0, "center={center}: listed table starts after the marker, got {card:?} in {list:?}");
        assert!(card[0] + card[2] <= list[0] + list[2] + 0.5, "center={center}: listed table stays in the list, got {card:?} in {list:?}");

        // Overflowing in a quote: scrolls inside the quote with an overlay scroll bar that adds no bottom height.
        let quoted_mega = nest("> ", MEGA_TABLE);
        let rt = run_table(&quoted_mega, style.clone(), 1200.0, true);
        let card = table_cards(&rt)[0];
        let viewport = find_by_suffix(&rt, "/scroll").rect;
        assert!(card[0] + card[2] <= left + 696.5, "center={center}: wide quoted table stays in the quote, got {card:?}");
        assert!(viewport[0] + viewport[2] <= left + 696.5, "center={center}: its viewport too, got {viewport:?}");
        assert!(rt.elements().iter().any(|e| e.key.as_deref() == Some("scroll-bar")), "center={center}: overflowing, it mounts the scroll bar");
        let no_bar = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0).prose_center(center).table_full_width(true);
        let bare = table_cards(&run_table(&quoted_mega, no_bar, 1200.0, true))[0];
        assert!((card[3] - bare[3]).abs() < 0.01, "center={center}: overlay bar adds zero bottom strip height: {card:?} vs {bare:?}");
    }
}

#[test]
fn prose_center_without_prose_width_leaves_tables_start_aligned() {
    for full in [false, true] {
        let style = MarkdownStyle::neutral(true).text_width(1200.0).prose_center(true).table_full_width(full);
        let rt = run_table(NARROW_TABLE, style, 1200.0, true);
        let card = table_cards(&rt)[0];
        assert!(card[0].abs() < 0.5, "full={full}: no prose width, no centring: {card:?}");
        let plain = MarkdownStyle::neutral(true).prose_center(true).table_full_width(full);
        let card = table_cards(&run_table(NARROW_TABLE, plain, 800.0, false))[0];
        assert!(card[0].abs() < 0.5, "full={full}: plain path start-aligned too: {card:?}");
    }
}

#[test]
fn prose_center_with_content_width_tables_sizes_to_content_and_centres() {
    let natural = table_cards(&run_table(NARROW_TABLE, MarkdownStyle::neutral(true), 4000.0, false))[0][2];
    assert!(natural < 400.0, "the narrow table's natural width {natural} fits the measure");
    let style = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0).prose_center(true).table_full_width(false);
    let card = table_cards(&run_table(NARROW_TABLE, style, 1200.0, true))[0];
    assert!((card[2] - natural).abs() < 0.5, "sized to content, got {card:?} vs {natural}");
    assert!((card[0] - (1200.0 - natural) / 2.0).abs() < 0.5, "centred in the column, got {card:?}");
    let plain = MarkdownStyle::neutral(true).prose_width(480.0).prose_center(true).table_full_width(false);
    let card = table_cards(&run_table(NARROW_TABLE, plain, 800.0, false))[0];
    assert!((card[2] - natural).abs() < 0.5 && (card[0] - (800.0 - natural) / 2.0).abs() < 0.5, "plain path too, got {card:?}");
}

thread_local! {
    static OVERFLOWS: std::cell::RefCell<Vec<bool>> = const { std::cell::RefCell::new(Vec::new()) };
}

/// `CodeFrame::overflows` for each code block in `doc`, rendered `style` in a 1,200 pt column.
fn code_overflows(doc: &str, style: MarkdownStyle) -> Vec<bool> {
    OVERFLOWS.with_borrow_mut(Vec::clear);
    let mut rt = Runtime::new(
        (doc.to_owned(), style),
        |(doc, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            let md = Markdown::new(doc.as_str()).scroll_wide(true).code_frame(|card, f| {
                let over = f.overflows();
                OVERFLOWS.with_borrow_mut(|v| v.push(over));
                card
            });
            col().w(1200.0).child(md.render(st).key("md"))
        },
        (1200.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    OVERFLOWS.with_borrow(Vec::clone)
}

#[test]
fn code_frame_overflows_against_the_prose_measure_that_caps_it() {
    let base = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0);
    // One line about 900 pt wide: past the 696 pt measure, inside the 1,200 pt column.
    let char_w = rune::text::measure("xxxxxxxxxx", &[], base.code_block, None).0 / 10.0;
    let line = "x".repeat((900.0 / char_w) as usize);
    let fence = format!("```\n{line}\n```\n");
    assert_eq!(code_overflows(&fence, base.clone().prose_center(true)), [true], "centred, it is capped at the measure");
    assert_eq!(code_overflows(&fence, base.clone()), [false], "uncentred, a top-level block keeps the column");
    assert_eq!(code_overflows(&nest("> ", &fence), base.clone()), [true], "in a quote, the measure caps it");
    assert_eq!(code_overflows(&fence, MarkdownStyle::neutral(true).text_width(1200.0).prose_center(true)), [false], "no measure, no cap");
}

#[test]
fn wide_table_card_keeps_body_card_stationary_and_unmasked_across_themes_and_scroll() {
    for dark in [true, false] {
        let k = crate::Kit::neutral(dark);
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .text_width(600.0)
            .table_scroll_bar(k.c.border_muted, k.c.border_strong);
        let mut rt = run_table(MEGA_TABLE, style.clone(), 600.0, true);
        let raised: Vec<_> = k.shadow_layers(&k.elevation.raised).collect();

        // Zero added bottom height compared to the same table without `table_scroll_bar`.
        let no_bar = MarkdownStyle::from_kit(&k).table_card(&k).text_width(600.0);
        let rt_no_bar = run_table(MEGA_TABLE, no_bar, 600.0, true);
        let decor0 = table_cards(&rt)[0];
        let decor_bare = table_cards(&rt_no_bar)[0];
        assert!((decor0[3] - decor_bare[3]).abs() < 0.01, "dark={dark}: overlay bar adds 0 pt bottom height: {decor0:?} vs {decor_bare:?}");

        let th0 = rect_of(&rt, "th");
        let tb0 = find_by_suffix(&rt, "/tb");
        assert_eq!((tb0.radius, tb0.fill), (4.0, k.c.bg_base), "dark={dark}: raised inner card uses bg_base and 4pt corners");
        assert_eq!(rt.presented_pose("tb").unwrap().shadows(), &raised[..], "dark={dark}: inner card keeps raised shadow");
        assert!((tb0.rect[0] - (decor0[0] + 2.0)).abs() < 0.02, "dark={dark}: left inset 2pt");
        assert!((tb0.rect[1] - (th0[1] + th0[3])).abs() < 0.02, "dark={dark}: starts right below header");
        assert!((decor0[0] + decor0[2] - (tb0.rect[0] + tb0.rect[2]) - 2.0).abs() < 0.02, "dark={dark}: right inset 2pt");
        assert!((decor0[1] + decor0[3] - (tb0.rect[1] + tb0.rect[3]) - 2.0).abs() < 0.02, "dark={dark}: bottom inset 2pt (0pt strip)");

        // The stationary `tb` rect instance never carries a horizontal edge fade, so `bg_base` never
        // fades out to reveal `decor`'s `layer_01` fill underneath.
        let want_bg = k.c.bg_base.premul(1.0);
        let tb_unmasked = |rt: &Runtime<(String, MarkdownStyle, f32, bool)>| {
            let inst = rt.instances.iter().find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && i.fill.iter().zip(want_bg).all(|(a, b)| (a - b).abs() < 1e-3)
                    && (i.rect[0] - tb0.rect[0]).abs() < 0.5
                    && (i.rect[1] - tb0.rect[1]).abs() < 0.5
                    && (i.rect[2] - tb0.rect[2]).abs() < 0.5
            }).expect("stationary tb KIND_RECT instance present");
            assert_eq!(rune::render::unpack_fade(inst.fade).0, [0.0; 4], "stationary tb fill must never be edge-faded");
            assert_eq!(inst.radii, [4.0; 4], "stationary tb keeps all four 4pt corners");
        };
        tb_unmasked(&rt);
        assert!(!right_fades(&rt).is_empty(), "dark={dark}: overflowing cell ink/rows fade at right edge");

        // Scroll partway sideways: `tb` stays put while `th` and `r0` move left and both edges fade.
        rt.wheel_xy(300.0, tb0.rect[1] + 10.0, -240.0, 0.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        let tb_mid = rect_of(&rt, "tb");
        let th_mid = rect_of(&rt, "th");
        assert_eq!(tb_mid, tb0.rect, "dark={dark}: stationary inner card rect never scrolls");
        assert!(th_mid[0] < th0[0] - 100.0, "dark={dark}: rows scrolled left inside viewport");
        tb_unmasked(&rt);
        let left_fades: Vec<f32> = rt.instances.iter().map(|i| rune::render::unpack_fade(i.fade).0[0]).filter(|w| *w > 0.0).collect();
        assert!(!left_fades.is_empty() && !right_fades(&rt).is_empty(), "dark={dark}: both edges fade mid-scroll");

        // Scroll all the way to the right end: `tb` still stays put, right edge becomes hard.
        rt.wheel_xy(300.0, tb0.rect[1] + 10.0, -4000.0, 0.0);
        for _ in 0..30 { rt.frame(1.0 / 60.0); }
        assert_eq!(rect_of(&rt, "tb"), tb0.rect, "dark={dark}: inner card still stationary at right end");
        tb_unmasked(&rt);
        assert!(right_fades(&rt).is_empty(), "dark={dark}: right edge is hard at the end");
    }
}

#[test]
fn wide_table_card_aligns_wrapped_header_clips_hover_streams_and_overlays_bar_without_blocking_clicks() {
    let k = crate::Kit::neutral(true);
    let hover = Color { r: 0.2, g: 0.5, b: 0.9, a: 0.5 };
    // Column 0 has short min-width words that wrap to multiple lines once `MEGA_TABLE`-wide siblings
    // force every column down to its fit width; header also carries an inline icon link, and last
    // row carries a clickable link along the bottom edge where the overlay bar track sits.
    let wrapped_src = concat!(
        "| Multi line wrapped heading [docs](https://example.com/a) | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "|---|---|---|---|---|\n",
        "| first row | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
        "| last row | Pneumonoultramicroscopic | [bottom-link](https://example.com/bottom) | Pneumonoultramicroscopic | Pneumonoultramicroscopic |\n",
    );

    type WrapApp = (String, MarkdownStyle, bool, Vec<String>);
    fn wrap_view((doc, st, stream, _): &WrapApp, _: &mut Cx<WrapApp>) -> El {
        col().w(480.0).child(
            Markdown::new(doc.as_str())
                .streaming(*stream)
                .scroll_wide(true)
                .on_link(|app: &mut WrapApp, url| app.3.push(url.to_owned()))
                .render(st)
                .key("md"),
        )
    }

    for (scale, streaming) in [(1.0f32, false), (2.0, false), (2.0, true)] {
        let style = MarkdownStyle::from_kit(&k)
            .table_card(&k)
            .table_cell_padding(12.0, 2.0)
            .text_width(480.0)
            .link_icons(14.0, 4.0)
            .table_row_hover(Some(hover))
            .table_scroll_bar(k.c.border_muted, k.c.border_strong);
        let mut rt = Runtime::new(
            (wrapped_src.to_owned(), style, streaming, Vec::new()),
            wrap_view,
            (520.0, 600.0),
            Env::new(true, scale),
        );
        rt.set_srgb_blend(false);
        rt.frame(0.0);

        let th = rect_of(&rt, "th");
        let tb = rect_of(&rt, "tb");
        assert!(th[3] > 40.0, "scale={scale}: header wrapped onto multiple lines: {th:?}");
        assert!(
            (tb[1] - (th[1] + th[3])).abs() < 0.05,
            "scale={scale} streaming={streaming}: stationary tb starts cleanly below wrapped header: tb={tb:?} th={th:?}"
        );

        if !streaming {
            // Overlay bar starts hidden at rest, eases up on hover, and does not block bottom-row link clicks.
            let bar_opacity = |rt: &Runtime<WrapApp>| find_by_suffix(rt, "/scroll-bar").opacity;
            assert_eq!(bar_opacity(&rt), 0.0, "scale={scale}: overlay bar hidden at rest");

            let r1 = rect_of(&rt, "r1");
            rt.pointer_move(r1[0] + 24.0, r1[1] + r1[3] * 0.5);
            for _ in 0..20 { rt.frame(1.0 / 60.0); }
            assert!(bar_opacity(&rt) > 0.9, "scale={scale}: overlay bar reveals on table hover");

            // Row hover on last body row clips to the 4 pt bottom corners of the card.
            let want = hover.premul(1.0);
            let r1_hover = rt.instances.iter().find(|i| {
                i.params[1] == rune::render::KIND_RECT
                    && i.fill.iter().zip(want).all(|(a, b)| (a - b).abs() < 1e-3)
                    && (i.rect[1] - r1[1] * scale).abs() < 2.0
            }).expect("hovered last row paints overlay");
            let clip_r = rune::render::unpack_clip_radii(r1_hover.fade[3]);
            assert!((clip_r[2] - 4.0 * scale).abs() < 0.01 && (clip_r[3] - 4.0 * scale).abs() < 0.01, "bottom hover corners clip to 4pt: {clip_r:?}");

            // Clicking the link in the bottom row (away from the thumb, overlapping the bar strip) works while the overlay bar is shown.
            let (lx, ly) = rt.find("https://example.com/bottom").expect("bottom-row link present");
            rt.pointer_move(lx, ly);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(lx, ly);
            rt.pointer_up(lx, ly);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.state.3.as_slice(), ["https://example.com/bottom"], "scale={scale}: bottom-row link click not swallowed by overlay bar");

            // Dragging the overlay thumb itself scrolls the table while keeping `tb` stationary.
            let slot = find_by_suffix(&rt, "/thumb-slot").rect;
            let (tx, ty) = (slot[0] + slot[2] * 0.5, slot[1] + slot[3] * 0.5);
            rt.pointer_move(tx, ty);
            rt.pointer_down(tx, ty);
            rt.pointer_move(tx + 80.0, ty);
            rt.pointer_up(tx + 80.0, ty);
            rt.frame(1.0 / 60.0);
            assert!(rect_of(&rt, "th")[0] < th[0] - 40.0, "scale={scale}: dragging overlay thumb scrolls rows");
            assert_eq!(rect_of(&rt, "tb"), tb, "scale={scale}: stationary tb never moves during thumb drag");
        }
    }

    // Non-overflowing card table mounts no scroll bar and keeps edges hard; borderless table stays square.
    let fit_style = MarkdownStyle::from_kit(&k).table_card(&k).text_width(600.0).table_scroll_bar(k.c.border_muted, k.c.border_strong);
    let rt_fit = run_table(NARROW_TABLE, fit_style, 600.0, true);
    assert!(!rt_fit.elements().iter().any(|e| e.key.as_deref() == Some("scroll-bar")), "fitting card table mounts no scroll bar");
    assert!(right_fades(&rt_fit).is_empty(), "fitting card table has hard edges");
    assert_eq!(rect_of(&rt_fit, "tb"), rect_of(&rt_fit, "tbc"));

    let flat_style = MarkdownStyle::neutral(true).table_outline(None).text_width(600.0);
    let rt_flat = run_table(MEGA_TABLE, flat_style, 600.0, true);
    assert!(!rt_flat.elements().iter().any(|e| e.key.as_deref() == Some("tb")), "borderless table emits no tb card");
    assert!(rt_flat.elements().iter().any(|e| e.key.as_deref() == Some("s-end")), "borderless table keeps bottom rule");
}
