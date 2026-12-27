use rune::{Cx, Env, Runtime};

use super::super::*;

fn render_doc(src: &str, style: MarkdownStyle) -> Runtime<(String, MarkdownStyle)> {
    fn view((src, style): &(String, MarkdownStyle), _: &mut Cx<(String, MarkdownStyle)>) -> El {
        col().w(640.0).child(Markdown::new(src.as_str()).render(style).key("md"))
    }
    let mut rt = Runtime::new((src.to_owned(), style), view, (640.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn marker_by_text<'a>(els: &'a [rune::ElementInfo], label: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.role == "list-marker" && e.text.as_deref() == Some(label))
        .unwrap_or_else(|| panic!("missing list-marker {label:?}"))
}

fn text_by_content<'a>(els: &'a [rune::ElementInfo], content: &str) -> &'a rune::ElementInfo {
    els.iter()
        .find(|e| e.text.as_deref() == Some(content))
        .unwrap_or_else(|| panic!("missing text element {content:?}"))
}

/// Horizontal `[left, right]` span of a single-line marker's laid-out text in window points.
fn marker_text_span(marker: &rune::ElementInfo, outside: bool) -> (f32, f32) {
    let tw = marker.text_size.expect("marker should have laid-out text_size")[0];
    if outside {
        let right = marker.rect[0] + marker.rect[2] - marker.inset[2];
        (right - tw, right)
    } else {
        let left = marker.rect[0] + (marker.rect[2] - tw) * 0.5;
        (left, left + tw)
    }
}

fn assert_marker_clears_item(
    label: &str,
    marker: &rune::ElementInfo,
    item: &rune::ElementInfo,
    style: &MarkdownStyle,
) {
    let sp = style.list_marker_space();
    let (text_left, text_right) = marker_text_span(marker, style.list_outside);
    assert!(
        text_left >= marker.rect[0] - 0.05,
        "{label}: marker {:?} overflows column left: text=[{text_left:.2}, {text_right:.2}], col={:?}",
        marker.text,
        marker.rect
    );
    let gap = item.rect[0] - text_right;
    assert!(
        gap >= sp - 0.05,
        "{label}: marker {:?} right ({text_right:.2}) leaves only {gap:.2} pt before item ({:.2}), need >= {sp:.2} pt",
        marker.text,
        item.rect[0]
    );
}

#[test]
fn ordered_list_at_large_text_scale_keeps_space_before_item_text() {
    let doc: String = (1..=12).map(|i| format!("{i}. Item {i}\n")).collect();
    let k = Kit::neutral(true).with_text_scale(1.6);

    let cases = [
        ("default-1.6x", MarkdownStyle::from_kit(&k)),
        ("outside-1.6x", MarkdownStyle::from_kit(&k).list_markers_outside(true)),
        ("explicit-32-centered-1.6x", MarkdownStyle::from_kit(&k).list(32.0, 8.0)),
        ("explicit-32-outside-1.6x", MarkdownStyle::from_kit(&k).list(32.0, 8.0).list_markers_outside(true)),
    ];

    for (name, style) in cases {
        let rt = render_doc(&doc, style.clone());
        let els = rt.elements();
        let m10 = marker_by_text(&els, "10.");
        let item10 = text_by_content(&els, "Item 10");
        assert_marker_clears_item(name, m10, item10, &style);

        let m12 = marker_by_text(&els, "12.");
        let item12 = text_by_content(&els, "Item 12");
        assert_marker_clears_item(name, m12, item12, &style);
        assert!(
            (m10.rect[2] - m12.rect[2]).abs() < 0.01,
            "{name}: all markers in one list share column width: {} vs {}",
            m10.rect[2],
            m12.rect[2]
        );
    }

    // Unordered list at 1.6x scales its base column proportionally (`32 * 1.6 = 51.2`).
    let ul_style = MarkdownStyle::from_kit(&k);
    let rt = render_doc("- Alpha\n- Beta\n", ul_style);
    let els = rt.elements();
    let alpha = text_by_content(&els, "Alpha");
    assert!(
        (alpha.rect[0] - k.text_size(32.0)).abs() < 0.5,
        "unordered list at 1.6x should indent by ~{}, got {:.2}",
        k.text_size(32.0),
        alpha.rect[0]
    );
}

#[test]
fn ordered_list_from_98_to_102_widens_column_at_1x() {
    let doc: String = (98..=102).map(|i| format!("{i}. Item {i}\n")).collect();
    let k = Kit::neutral(true);

    for (name, style) in [
        ("centered-1x", MarkdownStyle::from_kit(&k)),
        ("outside-1x", MarkdownStyle::from_kit(&k).list_markers_outside(true)),
    ] {
        let rt = render_doc(&doc, style.clone());
        let els = rt.elements();
        let m102 = marker_by_text(&els, "102.");
        let item102 = text_by_content(&els, "Item 102");
        assert!(m102.rect[2] > 32.0, "{name}: three-digit marker column must widen past 32 pt, got {:.2}", m102.rect[2]);
        assert_marker_clears_item(name, m102, item102, &style);

        let m98 = marker_by_text(&els, "98.");
        assert!(
            (m98.rect[2] - m102.rect[2]).abs() < 0.01,
            "{name}: 98. and 102. must share the list's widened column: {} vs {}",
            m98.rect[2],
            m102.rect[2]
        );
    }
}

#[test]
fn short_ordered_and_unordered_lists_at_1x_keep_32pt_column() {
    let ol: String = (1..=9).map(|i| format!("{i}. Item {i}\n")).collect();
    let k = Kit::neutral(true);

    for (name, style) in [
        ("centered-1x", MarkdownStyle::from_kit(&k)),
        ("outside-1x", MarkdownStyle::from_kit(&k).list_markers_outside(true)),
    ] {
        let rt = render_doc(&ol, style.clone());
        let els = rt.elements();
        for i in 1..=9 {
            let m = marker_by_text(&els, &format!("{i}."));
            let item = text_by_content(&els, &format!("Item {i}"));
            assert!((m.rect[2] - 32.0).abs() < 0.01, "{name}: item {i} column should stay 32 pt, got {:.2}", m.rect[2]);
            assert!((item.rect[0] - 32.0).abs() < 0.01, "{name}: item {i} text should start at 32 pt, got {:.2}", item.rect[0]);
        }

        let ul_rt = render_doc("- First\n- Second\n", style);
        let ul_els = ul_rt.elements();
        let first = text_by_content(&ul_els, "First");
        assert!((first.rect[0] - 32.0).abs() < 0.01, "{name}: unordered item should start at 32 pt, got {:.2}", first.rect[0]);
    }
}

#[test]
fn nested_ordered_lists_size_their_marker_columns_independently() {
    let k = Kit::neutral(true);

    // Wide outer (98..=102) with short inner (1..=3).
    let wide_outer_doc = concat!(
        "98. Outer 98\n",
        "    1. Inner 1\n",
        "    2. Inner 2\n",
        "    3. Inner 3\n",
        "99. Outer 99\n",
        "100. Outer 100\n",
        "101. Outer 101\n",
        "102. Outer 102\n",
    );
    // Short outer (1..=2) with wide inner (98..=102).
    let wide_inner_doc = concat!(
        "1. Outer 1\n",
        "   98. Nested 98\n",
        "   99. Nested 99\n",
        "   100. Nested 100\n",
        "   101. Nested 101\n",
        "   102. Nested 102\n",
        "2. Outer 2\n",
    );

    for (name, style) in [
        ("centered-1x", MarkdownStyle::from_kit(&k)),
        ("outside-1x", MarkdownStyle::from_kit(&k).list_markers_outside(true)),
    ] {
        let rt1 = render_doc(wide_outer_doc, style.clone());
        let els1 = rt1.elements();
        let outer102 = marker_by_text(&els1, "102.");
        let outer102_item = text_by_content(&els1, "Outer 102");
        let inner3 = marker_by_text(&els1, "3.");
        assert!(outer102.rect[2] > 32.0, "{name}: outer 98..=102 widens past 32 pt");
        assert_marker_clears_item(name, outer102, outer102_item, &style);
        assert!(
            (inner3.rect[0] - outer102.rect[2]).abs() < 0.5,
            "{name}: inner list sits inside outer column: inner.x={:.2}, outer.w={:.2}",
            inner3.rect[0],
            outer102.rect[2]
        );
        assert!(
            (inner3.rect[2] - 32.0).abs() < 0.01,
            "{name}: short inner list keeps 32 pt independently of wide outer, got {:.2}",
            inner3.rect[2]
        );

        let rt2 = render_doc(wide_inner_doc, style.clone());
        let els2 = rt2.elements();
        let outer2 = marker_by_text(&els2, "2.");
        let inner102 = marker_by_text(&els2, "102.");
        let inner102_item = text_by_content(&els2, "Nested 102");
        assert!(
            (outer2.rect[2] - 32.0).abs() < 0.01,
            "{name}: short outer list keeps 32 pt independently of wide inner, got {:.2}",
            outer2.rect[2]
        );
        assert!(
            (inner102.rect[0] - 32.0).abs() < 0.5,
            "{name}: nested wide list starts at outer 32 pt indent, got {:.2}",
            inner102.rect[0]
        );
        assert!(inner102.rect[2] > 32.0, "{name}: nested 98..=102 widens independently past 32 pt");
        assert_marker_clears_item(name, inner102, inner102_item, &style);
    }

    // Explicit `list_nested_indent` floor is kept for short nested lists and widened for 3-digit nested lists.
    let nested_style = MarkdownStyle::from_kit(&k).list_markers_outside(true).list_nested_indent(16.0, 28.0);
    let rt_short = render_doc(wide_outer_doc, nested_style.clone());
    let els_short = rt_short.elements();
    assert!((marker_by_text(&els_short, "3.").rect[2] - 28.0).abs() < 0.01);

    let rt_wide = render_doc(wide_inner_doc, nested_style.clone());
    let els_wide = rt_wide.elements();
    let nested102 = marker_by_text(&els_wide, "102.");
    assert!(nested102.rect[2] > 28.0);
    assert_marker_clears_item("nested-indent", nested102, text_by_content(&els_wide, "Nested 102"), &nested_style);
}

#[test]
fn ordered_list_column_updates_when_kit_text_scale_changes() {
    struct State {
        scale: f32,
        doc: String,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let k = Kit::neutral(true).with_text_scale(s.scale);
        let style = MarkdownStyle::from_kit(&k).list_markers_outside(true);
        col().w(640.0).child(Markdown::new(s.doc.as_str()).render(&style).key("md"))
    }

    let doc: String = (1..=12).map(|i| format!("{i}. Item {i}\n")).collect();
    let mut rt = Runtime::new(State { scale: 1.0, doc }, view, (640.0, 900.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!((marker_by_text(&rt.elements(), "10.").rect[2] - 32.0).abs() < 0.01);

    rt.update(|s, tx| {
        s.scale = 1.6;
        tx.instant();
    });
    rt.frame(1.0 / 60.0);
    let scaled_style = MarkdownStyle::from_kit(&Kit::neutral(true).with_text_scale(1.6)).list_markers_outside(true);
    let els_scaled = rt.elements();
    let m10 = marker_by_text(&els_scaled, "10.");
    assert!(m10.rect[2] > 48.0, "column should grow when text_scale changes to 1.6, got {:.2}", m10.rect[2]);
    assert_marker_clears_item("memo-1.6x", m10, text_by_content(&els_scaled, "Item 10"), &scaled_style);

    rt.update(|s, tx| {
        s.scale = 1.0;
        tx.instant();
    });
    rt.frame(2.0 / 60.0);
    assert!((marker_by_text(&rt.elements(), "10.").rect[2] - 32.0).abs() < 0.01);
}

#[test]
fn list_nested_margin_and_marker_shapes_apply_by_depth() {
    use crate::markdown::ListMarker::{Circle, Disc, Square};

    let base = MarkdownStyle::neutral(true);
    assert_eq!(base.list_marker_shapes, [Disc; 3]);
    assert_eq!(base.list_nested_margin, [4.0, 4.0]);
    let sanitized = base.clone().list_nested_margin(-5.0, f32::NAN);
    assert_eq!(sanitized.list_nested_margin, [0.0, 0.0]);

    let doc = "- One\n  - Nested\n    - Deeper\n- Two\n";
    let measure_nested_gap = |top: f32, bottom: f32| {
        let mut rt = Runtime::new(
            (top, bottom, doc),
            |&(t, b, doc), _| {
                let s = MarkdownStyle::neutral(true)
                    .list_markers_outside(true)
                    .list_marker_shapes([Disc, Circle, Square])
                    .list_nested_margin(t, b);
                col().w(400.0).child(Markdown::new(doc).render(&s))
            },
            (400.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        let els = rt.elements();
        let one = text_by_content(&els, "One").rect;
        let nested = text_by_content(&els, "Nested").rect;
        nested[1] - (one[1] + one[3])
    };
    let tight = measure_nested_gap(0.0, 0.0);
    let loose = measure_nested_gap(18.0, 12.0);
    assert!((loose - tight - 18.0).abs() < 0.5, "expected +18pt nested top margin, got tight={tight} loose={loose}");
}

#[test]
fn preserve_list_numbers_keeps_written_ordinals_and_defaults_to_commonmark() {
    let doc = "1. Yes\n3. Yes, dark mode too\n5. No\n";
    let render = |preserve: bool, src: &'static str| {
        let mut rt = Runtime::new(
            (preserve, src),
            |&(on, src), _| {
                let s = MarkdownStyle::neutral(true);
                col().w(400.0).child(Markdown::new(src).preserve_list_numbers(on).render(&s))
            },
            (400.0, 300.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.elements()
    };
    let default_els = render(false, doc);
    let _ = marker_by_text(&default_els, "1.");
    let _ = marker_by_text(&default_els, "2.");
    let _ = marker_by_text(&default_els, "3.");

    let kept_els = render(true, doc);
    let _ = marker_by_text(&kept_els, "1.");
    let _ = marker_by_text(&kept_els, "3.");
    let _ = marker_by_text(&kept_els, "5.");

    // Repeated/non-monotonic numbers and wider written markers both render cleanly.
    let wide_els = render(true, "1. First\n100. Hundredth\n2. Second\n");
    let m100 = marker_by_text(&wide_els, "100.");
    let _ = marker_by_text(&wide_els, "2.");
    assert_marker_clears_item("preserved-100", m100, text_by_content(&wide_els, "Hundredth"), &MarkdownStyle::neutral(true));
}
