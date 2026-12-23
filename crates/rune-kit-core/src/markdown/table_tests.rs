use rune::runtime::ElementInfo;
use rune::{Color, Cx, Env, Key, KeyEvent, Mods, Runtime, col};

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
            // Position and width quantize independently on the 1/64 pt grid (up to 2 quanta at 1x).
            assert!(
                (rule_right - cell_right).abs() <= 1.0 / 32.0,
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

    // Move pointer over last body row r1: r1 inherits the outlined frame's snapped 1 px inner clip
    // (`6.0 - 1.0 = 5.0` at 1x) without opening a nested rounded-clip layer; its top stays clear.
    rt.pointer_move(r1[0] + 10.0, r1[1] + r1[3] * 0.5);
    rt.frame(3.0 / 60.0);
    assert_eq!(
        rt.instances.iter().filter(|i| i.kind() == Some(rune::render::Kind::Layer)).count(),
        0,
        "outlined table hover must not open a Kind::Layer"
    );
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
        [5.0; 4],
        "last body row hover inherits the outlined frame's snapped inner clip radii"
    );
    assert!(
        r1_inst.rect[1] >= r1_inst.clip[1] + 5.0 && r1_inst.rect[1] + r1_inst.rect[3] >= r1_inst.clip[3],
        "last body row stays clear of top corners and reaches bottom frame clip: rect={:?} clip={:?}",
        r1_inst.rect,
        r1_inst.clip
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
fn prose_center_with_content_width_tables_sizes_to_content_and_starts_at_the_measure() {
    let natural = table_cards(&run_table(NARROW_TABLE, MarkdownStyle::neutral(true), 4000.0, false))[0][2];
    assert!(natural < 400.0, "the narrow table's natural width {natural} fits the measure");
    let style = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0).prose_center(true).table_full_width(false);
    let card = table_cards(&run_table(NARROW_TABLE, style, 1200.0, true))[0];
    assert!((card[2] - natural).abs() < 0.5, "sized to content, got {card:?} vs {natural}");
    assert!((card[0] - 252.0).abs() < 0.5, "starts at the centred measure's edge, got {card:?}");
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
fn uncentred_content_width_outline_and_framed_tables_hug_content_and_clamp_when_wide() {
    let k = crate::Kit::neutral(true);
    let natural_outline = table_cards(&run_table(NARROW_TABLE, MarkdownStyle::neutral(true), 4000.0, false))[0][2];
    let framed_base = MarkdownStyle::neutral(true).table_frame(k.c.layer_01, k.c.border_muted, 2.0);
    let natural_framed = table_cards(&run_table(NARROW_TABLE, framed_base.clone(), 4000.0, false))[0][2];
    assert!(natural_outline < 400.0 && natural_framed < 400.0);

    // 1. Fixed `text_width` + `scroll_wide(true)` without `prose_center`: both outline and framed
    // `table_body: None` styles hug their natural card width instead of stretching to 1,200 pt.
    for (name, st, want) in [
        ("outline", MarkdownStyle::neutral(true).text_width(1200.0).table_full_width(false), natural_outline),
        ("framed", framed_base.clone().text_width(1200.0).table_full_width(false), natural_framed),
    ] {
        let rt = run_table(NARROW_TABLE, st.clone(), 1200.0, true);
        let card = table_cards(&rt)[0];
        let vp = find_by_suffix(&rt, "/scroll").rect;
        assert!(card[0].abs() < 0.5 && (card[2] - want).abs() < 0.5, "{name}: hugs {want}, got {card:?}");
        assert!((vp[2] - want).abs() < 0.5, "{name}: viewport hugs {want}, got {vp:?}");

        // Nested in a quote under `prose_center(true)` (`center == false` because `!top_level`):
        // starts at the quote's indent and still hugs content rather than filling the quote.
        let quoted = st.clone().prose_width(696.0).prose_center(true);
        let rt_q = run_table(&nest("> ", NARROW_TABLE), quoted.clone(), 1200.0, true);
        let q_inset = quoted.quote.width + quoted.quote.pad;
        let q_card = table_cards(&rt_q)[0];
        assert!((q_card[0] - (252.0 + q_inset)).abs() < 0.5 && (q_card[2] - want).abs() < 0.5, "{name} quoted: {q_card:?}");

    }

    // Wide overflowing tables still clamp `decor` and `viewport` to the 600 pt column and scroll.
    for st in [
        MarkdownStyle::neutral(true).text_width(600.0).table_full_width(false),
        framed_base.text_width(600.0).table_full_width(false),
    ] {
        let rt_wide = run_table(MEGA_TABLE, st, 600.0, true);
        let wide_card = table_cards(&rt_wide)[0];
        let wide_vp = find_by_suffix(&rt_wide, "/scroll").rect;
        assert!(wide_card[0].abs() < 0.5 && (wide_card[2] - 600.0).abs() < 0.5, "wide clamps to 600: {wide_card:?}");
        assert!(wide_vp[2] <= 600.5, "wide viewport clamps to 600: {wide_vp:?}");
    }

    // 2. `text_width: None` + `scroll_wide(true)` (`fixed.is_none()`): outer block viewport (`b0`) hugs `card` too.
    let rt_no_tw = run_table(NARROW_TABLE, MarkdownStyle::neutral(true).table_full_width(false), 1200.0, true);
    let card = table_cards(&rt_no_tw)[0];
    let vp = rect_of(&rt_no_tw, "b0");
    assert!((card[2] - natural_outline).abs() < 0.5 && (vp[2] - natural_outline).abs() < 0.5, "no text_width: card={card:?} vp={vp:?}");
}

#[test]
fn start_at_measure_hugs_the_measure_edge_while_narrower_and_centres_once_wider() {
    use super::table::start_at_measure;
    // A 1,200 pt column with a 696 pt measure centred in it, starting at x=252.
    let left = |card: f32| 600.0 - card.min(1200.0) / 2.0 + start_at_measure(1200.0, 696.0, card, 0.0);
    // Narrower than the measure: flush with its start edge.
    assert!((left(300.0) - 252.0).abs() < 1e-3);
    assert!((left(695.0) - 252.0).abs() < 1e-3);
    // As wide or wider: centred, breaking out evenly on both sides.
    assert!((left(696.0) - 252.0).abs() < 1e-3);
    assert!((left(900.0) - 150.0).abs() < 1e-3);
    // As wide as the column or wider (it scrolls): it fills the column.
    assert!(left(1200.0).abs() < 1e-3);
    assert!(left(5000.0).abs() < 1e-3);
    // Hanging moves only a narrower table, and never past the column's start.
    let hung = |card: f32, hang: f32| 600.0 - card / 2.0 + start_at_measure(1200.0, 696.0, card, hang);
    assert!((hung(300.0, 14.0) - 238.0).abs() < 1e-3);
    assert!(hung(300.0, 400.0).abs() < 1e-3);
    assert!((hung(900.0, 14.0) - 150.0).abs() < 1e-3);
    // A measure wider than the column caps at the column.
    assert!((start_at_measure(500.0, 800.0, 400.0, 0.0) + 50.0).abs() < 1e-3);
}

#[test]
fn table_hang_text_lines_up_a_narrow_table_s_first_column_text_with_the_prose() {
    let base = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0).prose_center(true).table_full_width(false);
    let border = table_cards(&run_table(NARROW_TABLE, base.clone(), 1200.0, true))[0];
    assert!((border[0] - 252.0).abs() < 0.5, "off by default, the border lines up: {border:?}");
    let hung = table_cards(&run_table(NARROW_TABLE, base.clone().table_hang_text(true), 1200.0, true))[0];
    let want = 252.0 - base.table_pad[0] - 0.5;
    assert!((hung[0] - want).abs() < 0.5, "the cell text lines up at x=252, so the card starts at {want}: {hung:?}");
    assert!((hung[2] - border[2]).abs() < 0.5, "hanging keeps the width: {hung:?} vs {border:?}");
}

#[test]
fn prose_text_width_wraps_prose_from_the_start_of_the_centred_measure() {
    const INTRO: &str = "Intro prose long enough to wrap at either width, so its rect shows which one capped it and not how wide the words happen to be.";
    const RTL_INTRO: &str = "فقرة عربية طويلة تختبر محاذاة النص من اليمين إلى اليسار مع تحديد عرض الفقرات داخل عمود أوسع حتى يلتف النص على أكثر من سطر واحد في كل الأحوال.";
    let style = MarkdownStyle::neutral(true)
        .text_width(1200.0)
        .prose_width(696.0)
        .prose_center(true)
        .prose_text_width(560.0);
    // A 696 pt measure centred in 1,200 pt spans x 252..948.
    let [heading, item, quote] = ["Heading", "Item", "Quote"].map(|s| format!("{s}: {INTRO}"));
    let mut doc = format!("{INTRO}\n\n# {heading}\n\n- {item}\n\n> {quote}\n\n```rust\nlet x = 1;\n```\n\n{NARROW_TABLE}\n{PROSE_TABLE}");
    let rt = run_table(&doc, style.clone(), 1200.0, true);
    let prose = by_text(&rt, INTRO).rect;
    assert!((prose[0] - 252.0).abs() < 0.5 && (prose[2] - 560.0).abs() < 0.5, "prose wraps at 560 pt from x=252, got {prose:?}");
    for text in [&heading, &item, &quote] {
        let r = by_text(&rt, text).rect;
        assert!((r[0] + r[2] - 812.0).abs() < 0.5, "{text:?} wraps at x=812 like the prose, got {r:?}");
    }
    let code = rect_of(&rt, "b4");
    assert!((code[0] - 252.0).abs() < 0.5 && (code[2] - 696.0).abs() < 0.5, "code fills the measure, got {code:?}");
    let cards = table_cards(&rt);
    assert!((cards[0][0] - 252.0).abs() < 0.5, "a narrow table starts with the prose, got {:?}", cards[0]);
    assert!(cards[1][2] > 696.0, "a wide table breaks out, got {:?}", cards[1]);
    assert!((cards[1][0] + cards[1][2] / 2.0 - 600.0).abs() < 0.5, "a wide table stays centred, got {:?}", cards[1]);

    // A table inside a quote stays inside the width that caps the quote.
    let quoted: String = PROSE_TABLE.lines().map(|l| format!("> {l}\n")).collect();
    let note = PROSE_TABLE.lines().nth(2).and_then(|l| l.split(" | ").nth(2)).unwrap().trim_end_matches(" |");
    let last = by_text(&run_table(&quoted, style.clone(), 1200.0, true), note).rect;
    assert!(last[0] + last[2] < 812.5, "a quoted table's last column ends by x=812, got {last:?}");

    // Right to left, prose starts from the measure's right edge.
    let rtl = by_text(&run_table(RTL_INTRO, style.clone(), 1200.0, true), RTL_INTRO).rect;
    assert!((rtl[0] - 388.0).abs() < 0.5 && (rtl[2] - 560.0).abs() < 0.5, "RTL prose spans x 388..948, got {rtl:?}");

    // A document long enough to window its blocks lays them out the same.
    doc.push_str(&"\nMore prose.\n".repeat(40));
    let mut windowed = Runtime::new(
        (doc, style),
        |(d, st): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>| {
            col().size(1200.0, 800.0).child(Markdown::new(d.as_str()).scroll_wide(true).windowed(true).render(st).key("md"))
        },
        (1200.0, 800.0),
        Env::new(true, 1.0),
    );
    windowed.frame(0.0);
    assert!(windowed.elements().iter().any(|e| e.key.as_deref() == Some("vblocks")), "the document windows its blocks");
    for needle in [INTRO, heading.as_str(), item.as_str(), quote.as_str(), "let x = 1;", "Ada"] {
        let (flat, win) = (by_text(&rt, needle).rect, by_text(&windowed, needle).rect);
        assert!((flat[0] - win[0]).abs() < 0.5 && (flat[2] - win[2]).abs() < 0.5, "{needle:?}: {flat:?} vs windowed {win:?}");
    }
}

#[test]
fn prose_text_width_keeps_list_item_source_when_copied() {
    let style = MarkdownStyle::neutral(true).text_width(1200.0).prose_width(696.0).prose_center(true).prose_text_width(560.0);
    let mut doc = String::from("- **one**\n- **two**\n\n> - **three**\n> - **four**\n");
    doc.push_str(&"\nMore prose.\n".repeat(40));
    for (streaming, windowed) in [(false, false), (true, false), (false, true)] {
        for (item, source) in [("two", "- **two**"), ("four", "> - **four**")] {
            let mut rt = Runtime::new(
                (doc.clone(), style.clone(), streaming, windowed),
                |(d, st, live, win): &(String, MarkdownStyle, bool, bool), _: &mut Cx<(String, MarkdownStyle, bool, bool)>| {
                    let md = Markdown::new(d.as_str()).selectable(true).copy_source(true).streaming(*live).windowed(*win);
                    col().size(1200.0, 800.0).child(md.render(st).key("md"))
                },
                (1200.0, 800.0),
                Env::new(true, 1.0),
            );
            let clipboard = rune::clipboard::memory();
            rt.use_clipboard(&clipboard);
            rt.frame(0.0);
            let [x, y, w, h] = by_text(&rt, item).rect;
            rt.pointer_down(x + 0.2, y + h / 2.0);
            rt.pointer_move(x + w - 0.2, y + h / 2.0);
            rt.pointer_up(x + w - 0.2, y + h / 2.0);
            rt.frame(0.016);
            rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
            rt.frame(0.032);
            assert_eq!(clipboard.text().expect("copied text").as_str(), source, "streaming={streaming} windowed={windowed}");
        }
    }
}
