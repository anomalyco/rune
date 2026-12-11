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
                style,
                move |s: &MarkdownStyle, _| {
                    let make = || Markdown::new(TABLE).scroll_wide(wide);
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
            String::new(),
            move |_: &String, _| {
                let plan = Markdown::new(TABLE)
                    .selectable(true)
                    .copy_source(raw)
                    .on_link(|s: &mut String, url| url.clone_into(s))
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
        assert_eq!(rt.state, "https://example.com");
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
