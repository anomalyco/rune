use super::*;
use rune::{Env, GrowthSpec, Key, KeyEvent, Mods, Runtime};

const TABLE: &str = concat!(
    "| Name | Role | Score |\n",
    "| :--- | :---: | ---: |\n",
    "| [Ada](https://example.com) | **Writer** | 42 |\n",
    "| Jo | A longer description with enough words to wrap across several lines in a narrow column | 7 |\n",
);

fn stack(plan: &TablePlan) -> El {
    let mut rows = col().child(plan.render_header());
    for i in 0..plan.body_row_count() {
        rows = rows.child(plan.render_body_row(i));
    }
    plan.wrap_rows(rows)
}

#[test]
fn source_keys_and_estimates_are_independent_of_mount_order() {
    let style = MarkdownStyle::neutral(false).table_full_width(true);
    let src = format!("Intro\n\n{TABLE}\nOutro");
    assert!(Markdown::new(&src).table_plan(0, &style).is_none());
    assert!(Markdown::new(&src).table_plan(9, &style).is_none());
    let plan = Markdown::new(src).block_keys([(7, "people")]).table_plan(1, &style).unwrap();
    assert_eq!(plan.body_row_count(), 2);
    assert_eq!(plan.row_key(0), "people/th");
    assert_eq!(plan.row_key(2), "people/r1");
    assert_eq!(plan.source(), TABLE.trim_end());
    let shared = plan.clone();
    assert!(std::ptr::eq(plan.column_widths(), shared.column_widths()));
    assert!(plan.estimate_row_height(1, 180.0) > plan.estimate_row_height(1, 1500.0));
    assert!(plan.estimate_row_height(0, f32::NAN).is_finite());
    assert_eq!(plan.estimate_row_height(2, 250.0), 0.0);
    let mut rt = Runtime::new(
        shared,
        |p: &TablePlan, _| col().w(280.0).child(p.render_body_row(1)),
        (280.0, 400.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let elements = rt.elements();
    assert!(elements.iter().any(|e| e.key.as_deref() == Some("r1")));
    assert!(!elements.iter().any(|e| matches!(e.key.as_deref(), Some("r0" | "th"))));
    assert_eq!(elements.iter().filter(|e| e.role == "cell").count(), 3);
}

#[test]
fn pieces_keep_whole_table_columns_rules_and_header_roles() {
    for shrink in [TableShrink::Proportional, TableShrink::WidestFirst] {
        for wide in [true, false] {
            let style = MarkdownStyle::neutral(false)
                .table_outline(None)
                .table_full_width(true)
                .table_shrink(shrink)
                .text_width(360.0);
            let mut rt = Runtime::new(
                (style, wide),
                |(s, wide): &(MarkdownStyle, bool), _| {
                    let make = || Markdown::new(TABLE).scroll_wide(*wide);
                    let plan = make().table_plan(0, s).unwrap();
                    col().w(360.0).child(make().render(s).key("whole")).child(stack(&plan).key("pieces"))
                },
                (360.0, 1200.0),
                Env::new(false, 1.0),
            );
            rt.frame(0.0);
            let elements = rt.elements();
            for key in ["th", "r0", "r1"] {
                for j in 0..3 {
                    let suffix = format!("/{key}/c{j}");
                    let cell = |group: &str| {
                        elements.iter().find(|e| e.path.contains(group) && e.path.ends_with(&suffix)).unwrap()
                    };
                    let (whole, part) = (cell("whole"), cell("pieces"));
                    assert_eq!(whole.role, part.role);
                    for axis in [0, 2, 3] {
                        assert!(
                            (whole.rect[axis] - part.rect[axis]).abs() < 0.01,
                            "{suffix} {axis}: {:?} {:?}",
                            whole.rect,
                            part.rect
                        );
                    }
                }
            }
            for key in ["s0", "s1", "s-end"] {
                assert_eq!(elements.iter().filter(|e| e.key.as_deref() == Some(key)).count(), 2);
            }
        }
    }
}

#[test]
fn empty_table_and_last_piece_close_only_their_own_frame() {
    let style = MarkdownStyle::neutral(false).table_outline(None);
    let mut rt = Runtime::new(
        style,
        |s: &MarkdownStyle, _| {
            let plan = Markdown::new("| Empty |\n| --- |\n").table_plan(0, s).unwrap();
            assert_eq!(plan.body_row_count(), 0);
            stack(&plan)
        },
        (400.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(rt.elements().iter().filter(|e| e.key.as_deref() == Some("s-end")).count(), 1);
}

#[test]
fn shared_viewport_can_window_a_wide_table_without_building_distant_rows() {
    let mut src = String::from("| Label | Value |\n| --- | ---: |\n");
    for i in 0..300 {
        use std::fmt::Write;
        writeln!(src, "| UnbreakableHeaderThatOverflowsTheViewport | {i} |").unwrap();
    }
    let plan =
        Markdown::new(src).scroll_wide(true).table_plan(0, &MarkdownStyle::neutral(false).text_width(105.0)).unwrap();
    assert!(plan.content_width() > 105.0);
    let mut rt = Runtime::new(
        plan,
        |p: &TablePlan, _| {
            let stack = col().growth(GrowthSpec::default()).virtual_rows(
                p.body_row_count() + 1,
                36.0,
                |p: &TablePlan, i| p.row_key(i).into(),
                |p: &TablePlan, i| if i == 0 { p.render_header() } else { p.render_body_row(i - 1) },
            );
            col().size(105.0, 150.0).scroll_xy().child(p.wrap_rows(stack))
        },
        (105.0, 150.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let elements = rt.elements();
    let rows = elements.iter().filter(|e| e.role == "row").count();
    assert!((2..300).contains(&rows), "{rows}");
    assert!(!elements.iter().any(|e| e.key.as_deref() == Some("r299")));
    assert!(elements.iter().any(|e| e.role == "row" && e.rect[2] > 105.0));
}

#[test]
fn table_selection_copies_drawn_cells_or_original_source_and_link_stays_live() {
    for raw in [false, true] {
        let mut rt = Runtime::new(
            (String::new(), raw),
            |(_, raw): &(String, bool), _| {
                let plan = Markdown::new(TABLE)
                    .selectable(true)
                    .copy_source(*raw)
                    .on_link(|s: &mut (String, bool), url| url.clone_into(&mut s.0))
                    .table_plan(0, &MarkdownStyle::neutral(false))
                    .unwrap();
                col().w(700.0).child(stack(&plan).key("table"))
            },
            (700.0, 450.0),
            Env::new(false, 1.0),
        );
        let clipboard = rune::clipboard::memory();
        rt.use_clipboard(&clipboard);
        rt.frame(0.0);
        rt.key(KeyEvent { key: Key::Tab, mods: Mods::default() });
        rt.frame(0.016);
        rt.key(KeyEvent { key: Key::Enter, mods: Mods::default() });
        rt.frame(0.032);
        assert_eq!(rt.state.0, "https://example.com");
        rt.update(|_, tx| tx.select_all_text("table"));
        rt.frame(0.048);
        rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
        rt.frame(0.064);
        let copied = clipboard.text().unwrap().to_string();
        if raw {
            assert_eq!(copied, TABLE);
        } else {
            assert!(copied.contains("Ada\tWriter\t42"), "{copied}");
            assert!(!copied.contains("https://"));
        }
    }
}

#[test]
fn card_uses_one_rule_per_interior_boundary_and_closes_the_last_frame() {
    let kit = Kit::neutral(false);
    let style = MarkdownStyle::from_kit(&kit).table_card(&kit).text_width(420.0);
    let mut rt = Runtime::new(
        style,
        |s: &MarkdownStyle, _| {
            let plan = Markdown::new(TABLE).scroll_wide(true).table_plan(0, s).unwrap();
            col().w(420.0).child(stack(&plan))
        },
        (420.0, 800.0),
        Env::new(false, 1.25),
    );
    rt.frame(0.0);
    let elements = rt.elements();
    let by_key = |key: &str| elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
    assert!(by_key("r0").border_color.is_some());
    assert!(by_key("r1").border_color.is_none());
    assert!(by_key("b0/th").inset[1] > 0.0);
    assert!(by_key("b0/r1").inset[3] > 0.0);
    assert!(!elements.iter().any(|e| matches!(e.key.as_deref(), Some("s0" | "s1" | "s-end"))));
}

const BODY_ROWS: usize = 100;

fn virtual_table() -> Runtime<TablePlan> {
    let src = format!("| Name | Value |\n| --- | --- |\n{}", "| left | right |\n".repeat(BODY_ROWS));
    let plan = Markdown::new(src)
        .selectable(true)
        .copy_source(true)
        .table_plan(0, &MarkdownStyle::neutral(false).table_full_width(true))
        .unwrap();
    let mut rt = Runtime::new(
        plan,
        |p: &TablePlan, _| {
            let list = col().key("rows").growth(GrowthSpec::default()).virtual_rows(
                p.body_row_count() + 1,
                32.0,
                |p: &TablePlan, i| p.row_key(i).into(),
                |p: &TablePlan, i| if i == 0 { p.render_header() } else { p.render_body_row(i - 1) },
            );
            col()
                .key("scroll")
                .size(400.0, 160.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(p.wrap_rows(list).key("table"))
        },
        (400.0, 160.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("r60")));
    rt
}

fn copy(rt: &mut Runtime<TablePlan>) -> String {
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);
    rt.key(KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } });
    rt.frame(0.032);
    clipboard.text().expect("clipboard text").to_string()
}

#[test]
fn selecting_only_whole_interior_cells_across_unmounted_rows_copies_drawn_text() {
    let mut rt = virtual_table();
    let endpoint = |i: usize, column, byte| {
        rune::VirtualSelectionEndpoint::new(
            "scroll/table/rows",
            rt.state.row_key(i + 1),
            format!("r{i}/c{column}/#0"),
            byte,
        )
    };
    let start = endpoint(1, 0, 0);
    let end = endpoint(60, 1, "right".len());
    assert!(rt.set_virtual_selection(start, end));
    let expected = vec!["left\tright"; 60].join("\n");
    assert_eq!(copy(&mut rt), expected);
}

#[test]
fn selecting_both_boundaries_across_unmounted_rows_copies_full_source() {
    let mut rt = virtual_table();
    rt.update(|_, tx| tx.select_all_text("table"));
    rt.frame(0.016);
    let copied = copy(&mut rt);
    assert_eq!(copied, rt.state.source());
    assert!(!rt.elements().iter().any(|e| e.key.as_deref() == Some("r60")));
}

#[test]
fn accessibility_uses_logical_indices_even_when_the_header_is_unmounted() {
    fn find<'a>(node: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if node["key"] == key {
            return Some(node);
        }
        node["children"].as_array()?.iter().find_map(|child| find(child, key))
    }
    let mut rt = virtual_table();
    let tree = rt.accessibility_json();
    assert_eq!(find(&tree, "table").unwrap()["rowCount"], BODY_ROWS + 1);
    assert_eq!(find(&tree, "th").unwrap()["rowIndex"], 1);
    assert_eq!(find(&tree, "r0").unwrap()["rowIndex"], 2);
    rt.update(|_, tx| tx.scroll_to_bottom_instant("scroll"));
    for _ in 0..20 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let tree = rt.accessibility_json();
    assert!(find(&tree, "th").is_none());
    assert_eq!(find(&tree, "table").unwrap()["rowCount"], BODY_ROWS + 1);
    assert_eq!(find(&tree, "r99").unwrap()["rowIndex"], BODY_ROWS + 1);
}

#[test]
fn narrow_pieces_clip_overflow_and_only_frames_use_fractional_inset_rings() {
    let style = MarkdownStyle::neutral(false).table_full_width(true);
    let framed = style.clone().table_frame(Color::WHITE, Color::BLACK, 2.0);
    for (style, inset) in
        [(style.clone().table_outline(None), false), (style.table_outline(Some(Color::BLACK)), false), (framed, true)]
    {
        let mut rt = Runtime::new(
            style,
            |s: &MarkdownStyle, _| {
                let plan = Markdown::new(TABLE).scroll_wide(false).table_plan(0, s).unwrap();
                col().w(80.0).child(stack(&plan))
            },
            (320.0, 1600.0),
            Env::new(false, 1.0),
        );
        rt.frame(0.0);
        let elements = rt.elements();
        for key in ["b0/th", "b0/r0", "b0/r1"] {
            let piece = elements.iter().find(|e| e.key.as_deref() == Some(key)).unwrap();
            assert!(piece.clips, "unclipped {key}");
            if inset {
                assert!(piece.border_color.is_none());
            }
        }
        if inset {
            let rings: Vec<_> = rt.instances.iter().filter(|i| i.params[1] == rune::render::KIND_INSET).collect();
            assert_eq!(rings.len(), 3);
            assert!(rings.iter().all(|i| i.params[0] == 0.5));
        }
    }
}

#[test]
fn numeric_table_inherits_the_last_strong_paragraph_direction() {
    const SRC: &str = "English\n\nمرحبا\n\n| 1 | 2 |\n| --- | --- |\n| 3 | 4 |\n";
    let mut rt = Runtime::new(
        MarkdownStyle::neutral(false).table_full_width(true),
        |s: &MarkdownStyle, _| {
            let plan = Markdown::new(SRC).table_plan(2, s).unwrap();
            col().w(400.0).child(Markdown::new(SRC).render(s).key("whole")).child(stack(&plan).key("pieces"))
        },
        (400.0, 600.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    let elements = rt.elements();
    for group in ["whole", "pieces"] {
        for key in ["th", "r0"] {
            let x = |j| {
                let suffix = format!("/{key}/c{j}");
                elements.iter().find(|e| e.path.contains(group) && e.path.ends_with(&suffix)).unwrap().rect[0]
            };
            assert!(x(0) > x(1), "{group}/{key} should read right-to-left");
        }
    }
}

#[test]
fn large_table_samples_boundedly_and_catches_deep_wide_cell_while_small_tables_stay_exact() {
    use std::fmt::Write;

    let style = MarkdownStyle::neutral(false).table_full_width(false);
    let make_table = |rows: usize, wide_at: Option<(usize, &str)>| -> String {
        let mut src = String::from("| Key | Description | Tag |\n| --- | --- | --- |\n");
        for i in 0..rows {
            if let Some((idx, wide)) = wide_at
                && i == idx
            {
                writeln!(src, "| k{i:03} | {wide} | t{i:02} |").unwrap();
            } else {
                writeln!(src, "| k{i:03} | item {i:03} | t{i:02} |").unwrap();
            }
        }
        src
    };

    // 1. <= 32 rows: every body row is measured exactly (no sampling).
    let small_src = make_table(32, Some((31, "exact-row-thirty-one-widest-cell-value")));
    let small_plan = Markdown::new(&small_src).table_plan(0, &style).unwrap();
    assert_eq!(measure::last_sampled_body_rows(), 32, "<= 32-row table measures all rows exactly");
    assert!(small_plan.column_widths()[1] > small_plan.column_widths()[0]);

    // 2. 100-row table with a wide cell at row 85: samples <= 24 + 8 * 3 = 48 rows (< 100),
    //    still catches row 85 via the per-column top-8 widest-byte-length sample, and produces
    //    strictly wider column 1 than a 100-row table without the wide cell.
    let wide_cell = "unusually-wide-description-cell-sitting-deep-at-row-eighty-five-for-sampling";
    let narrow_src = make_table(100, None);
    let wide_src = make_table(100, Some((85, wide_cell)));

    let narrow_plan = Markdown::new(&narrow_src).table_plan(0, &style).unwrap();
    let narrow_measured = measure::last_sampled_body_rows();
    assert!(
        (24..=48).contains(&narrow_measured),
        "100-row 3-col table must sample boundedly (24..=48), measured {narrow_measured}",
    );

    let wide_plan = Markdown::new(&wide_src).table_plan(0, &style).unwrap();
    let wide_measured = measure::last_sampled_body_rows();
    assert!(
        (24..=48).contains(&wide_measured),
        "100-row 3-col wide table must sample boundedly (24..=48), measured {wide_measured}",
    );
    assert!(
        wide_plan.column_widths()[1] > narrow_plan.column_widths()[1] + 150.0,
        "top-8 widest-byte sample must catch wide cell in row 85: wide={} vs narrow={}",
        wide_plan.column_widths()[1],
        narrow_plan.column_widths()[1],
    );

    assert!(measure::last_tail_scanned(), "cache miss on >32-row table scans tail rows once");

    // Repeating with the same content hits TableMetricCaches::widths in O(1) BEFORE scanning tail rows.
    let cached_plan = Markdown::new(&wide_src).table_plan(0, &style).unwrap();
    assert_eq!(measure::last_sampled_body_rows(), 0, "cached table widths skip re-measuring rows");
    assert!(!measure::last_tail_scanned(), "O(1) width cache hit must return before tail-row scan");
    assert_eq!(cached_plan.column_widths(), wide_plan.column_widths());

    // 3. Mounted row heights inside virtual_rows still override estimates cleanly when row 85 wraps.
    let wrapped_style = MarkdownStyle::neutral(false).table_full_width(true).text_width(240.0);
    let wrapped_src = make_table(
        100,
        Some((
            85,
            "deep row eighty five carries enough prose words to wrap onto multiple lines when mounted inside a narrow table column",
        )),
    );
    let wrapped_plan = Markdown::new(&wrapped_src).table_plan(0, &wrapped_style).unwrap();
    let mut rt = Runtime::new(
        wrapped_plan,
        |p: &TablePlan, _| {
            let list = col().key("rows").growth(GrowthSpec::default()).virtual_rows(
                p.body_row_count() + 1,
                28.0,
                |p: &TablePlan, i| p.row_key(i).into(),
                |p: &TablePlan, i| if i == 0 { p.render_header() } else { p.render_body_row(i - 1) },
            );
            col()
                .key("scroll")
                .size(240.0, 200.0)
                .scroll(rune::ScrollSpec { stick_bottom: false })
                .child(p.wrap_rows(list).key("table"))
        },
        (240.0, 200.0),
        Env::new(false, 1.0),
    );
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_key_to("b0/r85", 0.0));
    for _ in 0..16 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
    let row85 = rt
        .elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some("r85"))
        .expect("row 85 mounted after scroll_key_to");
    assert!(
        row85.rect[3] > 40.0,
        "mounted wrapped row 85 height ({}) overrides compact 28 pt estimate",
        row85.rect[3],
    );
}
