use std::mem::size_of;

use rune::{Align, Cx, Direction, El, Env, Runtime, Tx, col};
use rune::rune_json::Value;

use crate::{ControlSize, DescriptionList, DescriptionListLayout, Kit, Link};

fn settle<S: 'static>(rt: &mut Runtime<S>) {
    rt.frame(0.0);
    rt.settle_all();
    rt.frame(1.0 / 60.0);
}

fn by_path<'a>(els: &'a [rune::ElementInfo], suffix: &str) -> &'a rune::ElementInfo {
    els.iter().find(|e| e.path.ends_with(suffix)).unwrap_or_else(|| {
        let paths: Vec<&str> = els.iter().map(|e| e.path.as_str()).collect();
        panic!("missing path ending with {suffix:?} in {paths:?}")
    })
}

fn click_rect<S: 'static>(rt: &mut Runtime<S>, rect: [f32; 4]) {
    let (x, y) = (rect[0] + rect[2] * 0.5, rect[1] + rect[3] * 0.5);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    rt.frame(0.0);
}

fn a11y_find<'a>(v: &'a Value, key: &str) -> Option<&'a Value> {
    if v["key"] == key {
        return Some(v);
    }
    v["children"].as_array()?.iter().find_map(|c| a11y_find(c, key))
}

#[test]
fn emits_description_list_term_and_definition_roles_without_wrapper_groups() {
    #[derive(Default)]
    struct App {
        opened: usize,
    }

    fn view(_: &App, _: &mut Cx<App>) -> El {
        let k = Kit::neutral(true);
        col().w(360.0).child(
            DescriptionList::new()
                .key("details")
                .label("Package details")
                .item("Version", "1.4.2")
                .item("Size", "3.1 MB")
                .item_el(
                    "Location",
                    Link::new("Open folder")
                        .on_press(|s: &mut App| s.opened += 1)
                        .build(&k)
                        .key("open"),
                )
                .build(&k),
        )
    }

    let mut rt = Runtime::new(App::default(), view, (400.0, 240.0), Env::new(true, 1.0));
    settle(&mut rt);

    let json = rt.accessibility_json();
    let dl = a11y_find(&json, "details").expect("description-list node");
    assert_eq!(dl["role"], "description-list");
    assert_eq!(dl["name"], "Package details");

    let children = dl["children"].as_array().expect("dl children");
    let roles: Vec<&str> = children.iter().filter_map(|c| c["role"].as_str()).collect();
    assert_eq!(
        roles,
        vec!["term", "definition", "term", "definition", "term", "definition"],
        "role(\"none\") rows flatten so term and definition sit directly under description-list"
    );

    // Terms and definitions read through their child text/controls without echoing a duplicate name.
    assert!(children[0]["name"].is_null(), "term should not echo child label: {:?}", children[0]);
    assert!(children[1]["name"].is_null(), "definition should not echo child label: {:?}", children[1]);
    assert_eq!(children[0]["children"][0]["role"], "label");
    assert_eq!(children[0]["children"][0]["name"], "Version");
    assert_eq!(children[1]["children"][0]["name"], "1.4.2");
    assert_eq!(children[2]["children"][0]["name"], "Size");
    assert_eq!(children[3]["children"][0]["name"], "3.1 MB");
    assert_eq!(children[4]["children"][0]["name"], "Location");
    assert_eq!(children[5]["children"][0]["role"], "link");
    assert_eq!(children[5]["children"][0]["name"], "Open folder");

    // Interactive element inside item_el still receives clicks.
    let link = by_path(&rt.elements(), "/details/item-2/definition/open").clone();
    click_rect(&mut rt, link.rect);
    assert_eq!(rt.state.opened, 1);
}

#[test]
fn aligns_label_column_across_rows_and_wraps_long_values() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let k = Kit::neutral(true);
        col().w(320.0).child(
            DescriptionList::new()
                .key("info")
                .item("OS", "macOS 27.0")
                .item(
                    "Description",
                    "A deliberately long read-only description value that must wrap across multiple lines without shifting or compressing the aligned label column.",
                )
                .item_mono("Commit", "a691157d7f001234567890abcdef")
                .build(&k),
        )
    }

    let mut rt = Runtime::new((), view, (320.0, 260.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();
    let t0 = by_path(&els, "/info/item-0/term");
    let t1 = by_path(&els, "/info/item-1/term");
    let t2 = by_path(&els, "/info/item-2/term");
    let d0 = by_path(&els, "/info/item-0/definition");
    let d1 = by_path(&els, "/info/item-1/definition");
    let d2 = by_path(&els, "/info/item-2/definition");

    assert!((t0.rect[2] - 112.0).abs() < 0.5, "default regular label width is 112pt: {:?}", t0.rect);
    assert!((t1.rect[2] - t0.rect[2]).abs() < 0.5);
    assert!((t2.rect[2] - t0.rect[2]).abs() < 0.5);

    // All definitions start at label_width (112) + column_gap (12) = 124pt.
    assert!((d0.rect[0] - (t0.rect[0] + 124.0)).abs() < 0.5);
    assert!((d1.rect[0] - d0.rect[0]).abs() < 0.5);
    assert!((d2.rect[0] - d0.rect[0]).abs() < 0.5);

    // Long value wraps taller than single-line row and stays inside container width.
    assert!(d1.rect[3] > d0.rect[3] * 1.5, "expected wrapped value taller than single line: {} vs {}", d1.rect[3], d0.rect[3]);
    assert!((d1.rect[0] + d1.rect[2] - 320.0).abs() < 1.0, "d1={:?}", d1.rect);

    // Multi-line row keeps label top-aligned with the row top (plus optical offset, not centered).
    assert!((t1.rect[1] - d1.rect[1]).abs() < 0.5);

    // Default row gap is 8pt between item-0 and item-1.
    let r0 = by_path(&els, "/info/item-0");
    let r1 = by_path(&els, "/info/item-1");
    assert!((r1.rect[1] - (r0.rect[1] + r0.rect[3]) - 8.0).abs() < 0.5);
}

#[test]
fn selects_values_as_one_group_and_respects_selectable_options() {
    fn view(mode: &(bool, bool), _: &mut Cx<(bool, bool)>) -> El {
        let k = Kit::neutral(true);
        col().w(360.0).child(
            DescriptionList::new()
                .key("facts")
                .selectable(mode.0)
                .selectable_labels(mode.1)
                .items([("Version", "1.4.2"), ("Size", "3.1 MB")])
                .item_mono("SHA", "deadbeef")
                .build(&k),
        )
    }

    // Default: values selectable as one group, labels excluded.
    let mut rt = Runtime::new((true, false), view, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.select_all_text("facts"));
    rt.frame(0.0);
    assert_eq!(rt.selected_text().as_deref(), Some("1.4.2\n3.1 MB\ndeadbeef"));

    // With selectable_labels(true), labels and values copy together across rows.
    let mut rt_labels = Runtime::new((true, true), view, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_labels);
    rt_labels.update(|_, tx| tx.select_all_text("facts"));
    rt_labels.frame(0.0);
    let with_labels = rt_labels.selected_text().unwrap_or_default();
    assert!(with_labels.contains("Version") && with_labels.contains("1.4.2"), "{with_labels:?}");
    assert!(with_labels.contains("Size") && with_labels.contains("3.1 MB"), "{with_labels:?}");
    assert!(with_labels.contains("SHA") && with_labels.contains("deadbeef"), "{with_labels:?}");

    // With selectable(false), nothing in the list selects.
    let mut rt_off = Runtime::new((false, true), view, (400.0, 200.0), Env::new(true, 1.0));
    settle(&mut rt_off);
    rt_off.update(|_, tx| tx.select_all_text("facts"));
    rt_off.frame(0.0);
    assert_eq!(rt_off.selected_text(), None);
}

#[test]
fn stacked_layout_dividers_control_sizes_and_rtl_behave_deterministically() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let mut k = Kit::neutral(true);
        k.metrics.divider_thickness = Some(2.0);
        col()
            .w(300.0)
            .gap(16.0)
            .child(
                DescriptionList::new()
                    .key("stacked")
                    .layout(DescriptionListLayout::Stacked)
                    .dividers(true)
                    .row_gap(12.0)
                    .item("Author", "Anomaly")
                    .item("License", "MIT")
                    .item("Channel", "dev")
                    .build(&k),
            )
            .child(
                DescriptionList::new()
                    .key("rtl")
                    .label_width(90.0)
                    .column_gap(10.0)
                    .label_align(Align::End)
                    .item("Version", "1.4.2")
                    .build(&k)
                    .dir(Direction::Rtl),
            )
            .child(
                DescriptionList::new()
                    .key("sanitized")
                    .label_width(-20.0)
                    .column_gap(f32::NAN)
                    .row_gap(f32::INFINITY)
                    .label("   ")
                    .item("A", "B")
                    .build(&k),
            )
            .child(DescriptionList::new().key("mini").control_size(ControlSize::Mini).item("K", "V").build(&k))
            .child(DescriptionList::new().key("xl").control_size(ControlSize::ExtraLarge).item("K", "V").build(&k))
            .child(DescriptionList::default().key("empty").dividers(true).build(&k))
    }

    let mut rt = Runtime::new((), view, (300.0, 500.0), Env::new(true, 1.0));
    settle(&mut rt);

    let els = rt.elements();

    // Stacked layout puts term directly above definition, both full width.
    let st = by_path(&els, "/stacked/item-0/term");
    let sd = by_path(&els, "/stacked/item-0/definition");
    assert!(sd.rect[1] >= st.rect[1] + st.rect[3]);
    assert!((st.rect[2] - 300.0).abs() < 0.5, "st={:?}", st.rect);
    assert!((sd.rect[2] - 300.0).abs() < 0.5, "sd={:?}", sd.rect);

    // Exactly n - 1 dividers (2 for 3 items), matching Kit::metrics.divider_thickness = 2.0.
    let div_count = els.iter().filter(|e| e.path.contains("/stacked/divider-")).count();
    assert_eq!(div_count, 2);
    let div1 = by_path(&els, "/stacked/divider-1");
    assert!((div1.rect[3] - 2.0).abs() < 0.1);

    // Dividers are hidden from accessibility tree.
    let json = rt.accessibility_json();
    let stacked_a11y = a11y_find(&json, "stacked").expect("stacked a11y");
    assert!(
        stacked_a11y["children"]
            .as_array()
            .expect("children")
            .iter()
            .all(|c| c["role"] != "separator"),
        "decorative row dividers must stay hidden from assistive technology"
    );

    // RTL places term to the right of definition.
    let rtl_t = by_path(&els, "/rtl/item-0/term");
    let rtl_d = by_path(&els, "/rtl/item-0/definition");
    assert!(rtl_t.rect[0] > rtl_d.rect[0], "RTL term should sit right of definition: term={:?} def={:?}", rtl_t.rect, rtl_d.rect);
    assert!((rtl_t.rect[2] - 90.0).abs() < 0.5);
    assert!((rtl_t.rect[0] - (rtl_d.rect[0] + rtl_d.rect[2]) - 10.0).abs() < 0.5);

    // Non-finite / negative metrics clamp to 0.0 and blank label is omitted.
    let san_t = by_path(&els, "/sanitized/item-0/term");
    assert_eq!(san_t.rect[2], 0.0);
    let san_a11y = a11y_find(&json, "sanitized").expect("sanitized a11y");
    assert!(san_a11y["name"].is_null());

    // ControlSize scales label width monotonically from Mini to ExtraLarge.
    let mini_t = by_path(&els, "/mini/item-0/term");
    let xl_t = by_path(&els, "/xl/item-0/term");
    assert!(xl_t.rect[2] > mini_t.rect[2]);

    // Empty list emits zero dividers and keeps description-list role.
    assert!(els.iter().all(|e| !e.path.contains("/empty/divider-")));
    assert_eq!(by_path(&els, "/empty").role, "description-list");

    // Preserve core element and transaction size invariants.
    assert_eq!(size_of::<El>(), 160);
    assert!(size_of::<Tx>() <= 400);
}
