use std::borrow::Cow;

use rune::{Cx, El, Env, Runtime, TextEdit, TextStyle, col, row};

use super::{
    CodeEditor, CodeLayoutHandle, CodeLayoutOptions, CodeLayoutSnapshot, CodeView, FOLD_LANE_WIDTH,
    FoldMap, FoldRange, LineNumberGutter, PAD_Y, SourceAnchor, byte_to_line_col,
    gutter_width_for_lines, line_col_to_byte, source_line_starts, toggle_fold,
};
use crate::{Kit, State};

fn find<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<rune::runtime::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

fn find_text<S: 'static>(rt: &Runtime<S>, key: &str) -> String {
    find(rt, key)
        .and_then(|e| e.text)
        .unwrap_or_else(|| panic!("no text on element {key:?}"))
}

fn click_key<S: 'static>(rt: &mut Runtime<S>, key: &str) {
    let r = find(rt, key).unwrap_or_else(|| panic!("missing element {key:?}")).rect;
    let cx = r[0] + r[2] * 0.5;
    let cy = r[1] + r[3] * 0.5;
    rt.pointer_move(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(cx, cy);
    rt.frame(1.0 / 60.0);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
}

#[test]
fn fold_map_sanitizes_invalid_duplicate_nested_and_overlapping_ranges() {
    // Empty and 1-line documents never panic and reject all folds.
    let empty = FoldMap::new(0, &[FoldRange::collapsed(0, 5)]);
    assert_eq!(empty.line_count(), 0);
    assert_eq!(empty.visible_line_count(), 0);
    assert!(!empty.has_folds());
    assert_eq!(empty.source_to_visible_line(3), 0);
    assert_eq!(empty.visible_to_source_line(3), 0);

    let single = FoldMap::new(1, &[FoldRange::collapsed(0, 1)]);
    assert!(!single.has_folds());
    assert_eq!(single.visible_line_count(), 1);
    assert_eq!(single.visible_source_lines(), vec![0]);

    let raw = [
        // Out-of-bounds start, single-line, and inverted ranges are dropped.
        FoldRange::collapsed(20, 25),
        FoldRange::collapsed(11, 15),
        FoldRange::collapsed(4, 4),
        FoldRange::collapsed(7, 5),
        // Duplicate start_line 1: widest (1..=8) wins over narrower (1..=3).
        FoldRange::collapsed(1, 3),
        FoldRange::expanded(1, 8),
        // Exact duplicate at start_line 9: collapsed wins; end_line clamped to 11.
        FoldRange::expanded(9, 99),
        FoldRange::collapsed(9, 50),
        // Nested range inside 1..=8.
        FoldRange::collapsed(3, 6),
    ];
    let mut map = FoldMap::new(12, &raw);
    assert_eq!(
        map.ranges(),
        &[
            FoldRange::expanded(1, 8),
            FoldRange::collapsed(3, 6),
            FoldRange::collapsed(9, 11),
        ]
    );
    assert_eq!(map.hidden_intervals(), &[4..7, 10..12]);
    assert_eq!(map.hidden_line_count(), 5);
    assert_eq!(map.visible_line_count(), 7);
    assert_eq!(map.visible_source_lines(), vec![0, 1, 2, 3, 7, 8, 9]);
    assert!(map.is_line_hidden(4));
    assert!(map.is_line_hidden(6));
    assert!(!map.is_line_hidden(3));
    assert!(!map.is_line_hidden(7));
    assert!(map.is_collapsed(3));
    assert!(!map.is_collapsed(1));
    assert!(!map.is_collapsed(0));

    // Collapsing outer (1..=8) hides inner header (line 3) while preserving inner state.
    assert!(map.toggle(1));
    assert!(!map.toggle(2));
    assert_eq!(map.hidden_intervals(), &[2..9, 10..12]);
    assert!(map.is_line_hidden(3));
    assert_eq!(map.visible_source_lines(), vec![0, 1, 9]);

    // Expanding outer restores inner (3..=6) collapsed state untouched.
    assert!(map.set_collapsed(1, false));
    assert!(!map.set_collapsed(1, false));
    assert_eq!(map.hidden_intervals(), &[4..7, 10..12]);
    assert!(!map.is_line_hidden(3));
    assert!(map.is_line_hidden(4));

    // Overlapping collapsed ranges merge cleanly into one hidden interval.
    let mut overlap = FoldMap::new(
        10,
        &[FoldRange::collapsed(1, 5), FoldRange::collapsed(3, 8)],
    );
    assert_eq!(overlap.hidden_intervals(), &[2..9]);
    assert_eq!(overlap.visible_source_lines(), vec![0, 1, 9]);
    // Expanding first fold leaves second fold collapsed and reveals its header (line 3).
    assert!(overlap.toggle(1));
    assert_eq!(overlap.hidden_intervals(), &[4..9]);
    assert_eq!(overlap.visible_source_lines(), vec![0, 1, 2, 3, 9]);

    overlap.collapse_all();
    assert_eq!(overlap.hidden_intervals(), &[2..9]);
    overlap.expand_all();
    assert!(!overlap.has_collapsed());
    assert_eq!(overlap.visible_line_count(), 10);

    // Slice helper toggles matching ranges.
    let mut list = vec![FoldRange::expanded(1, 4), FoldRange::collapsed(6, 9)];
    assert!(toggle_fold(&mut list, 1));
    assert!(list[0].collapsed);
    assert!(list[1].collapsed);
    assert!(!toggle_fold(&mut list, 99));
}

#[test]
fn fold_map_conceals_bytes_and_maps_lines_without_phantom_newlines() {
    let src = "line0\nline1\nline2\nline3";
    let map = FoldMap::new(4, &[FoldRange::collapsed(0, 2)]);
    assert_eq!(map.concealed_byte_ranges(src, None), vec![5..17]);
    assert_eq!(map.display_text(src, None), "line0\nline3");

    // Round-trip visible lines and snap hidden body lines to the enclosing header.
    assert_eq!(map.source_to_visible_line(0), 0);
    assert_eq!(map.source_to_visible_line(1), 0);
    assert_eq!(map.source_to_visible_line(2), 0);
    assert_eq!(map.source_to_visible_line(3), 1);
    assert_eq!(map.source_to_visible_line(99), 1);
    assert_eq!(map.visible_to_source_line(0), 0);
    assert_eq!(map.visible_to_source_line(1), 3);
    assert_eq!(map.visible_to_source_line(99), 3);

    // Byte mapping round-trip across concealed body.
    assert_eq!(map.source_to_display_byte(src, None, 0), 0);
    assert_eq!(map.source_to_display_byte(src, None, 5), 5);
    assert_eq!(map.source_to_display_byte(src, None, 8), 5); // inside hidden line1 -> header end
    assert_eq!(map.source_to_display_byte(src, None, 18), 6); // start of line3
    assert_eq!(map.display_to_source_byte(src, None, 5), 5); // stays at end of line0
    assert_eq!(map.display_to_source_byte(src, None, 6), 18); // start of line3
    assert_eq!(map.display_to_source_byte(src, None, 11), 23); // EOF

    // Uncollapsed borrows zero-copy.
    let open = FoldMap::new(4, &[FoldRange::expanded(0, 2)]);
    assert!(matches!(open.display_text(src, None), Cow::Borrowed(_)));

    // Trailing fold to EOF leaves no phantom blank line.
    let eof = FoldMap::new(4, &[FoldRange::collapsed(1, 3)]);
    assert_eq!(eof.display_text(src, None), "line0\nline1");

    // Adjacent collapsed folds remain disjoint and keep the second header visible.
    let adj = FoldMap::new(4, &[FoldRange::collapsed(0, 1), FoldRange::collapsed(2, 3)]);
    assert_eq!(adj.concealed_byte_ranges(src, None), vec![5..11, 17..23]);
    assert_eq!(adj.display_text(src, None), "line0\nline2");

    // Mixed CRLF / LF endings.
    let crlf = "a\r\nb\nc";
    let crlf_map = FoldMap::new(3, &[FoldRange::collapsed(0, 1)]);
    assert_eq!(crlf_map.display_text(crlf, None), "a\nc");

    // Empty header line.
    let empty_hdr = "\nline1\nline2\nline3";
    let empty_hdr_map = FoldMap::new(4, &[FoldRange::collapsed(0, 2)]);
    assert_eq!(empty_hdr_map.display_text(empty_hdr, None), "\nline3");
    assert_eq!(empty_hdr_map.display_to_source_byte(empty_hdr, None, 0), 0);
    assert_eq!(empty_hdr_map.display_to_source_byte(empty_hdr, None, 1), 13);

    // Multibyte UTF-8 / CJK boundaries and mid-char byte clamping.
    let cjk = "你好\n世界\n完成";
    let cjk_map = FoldMap::new(3, &[FoldRange::collapsed(0, 1)]);
    assert_eq!(cjk_map.display_text(cjk, None), "你好\n完成");
    assert_eq!(cjk_map.source_to_display_byte(cjk, None, 1), 0); // floors mid-char to 0
    assert_eq!(cjk_map.source_to_display_byte(cjk, None, 14), 7); // start of "完成"

    // Rebased file-absolute line_starts sub-slice with trailing newline.
    let chunk = "a\nb\nc\n";
    let starts = [1000usize, 1002, 1004];
    let chunk_map = FoldMap::new(3, &[FoldRange::collapsed(0, 1)]);
    assert_eq!(chunk_map.display_text(chunk, Some(&starts)), "a\nc\n");
}

#[test]
fn byte_and_line_col_helpers_clamp_safely() {
    let src = "ab\r\n你好\nend";
    assert_eq!(source_line_starts(src), vec![0, 4, 11]);
    assert_eq!(byte_to_line_col(src, 0), (0, 0));
    assert_eq!(byte_to_line_col(src, 4), (1, 0));
    // Mid-UTF-8 byte 5 inside '你' (bytes 4..7) floors to (1, 0).
    assert_eq!(byte_to_line_col(src, 5), (1, 0));
    assert_eq!(byte_to_line_col(src, 7), (1, 3));
    assert_eq!(byte_to_line_col(src, 999), (2, 3));

    // CRLF line 0 content end is byte 2 (never spills onto line 1).
    assert_eq!(line_col_to_byte(src, 0, 99), 2);
    assert_eq!(line_col_to_byte(src, 1, 1), 4); // floors mid-char
    assert_eq!(line_col_to_byte(src, 1, 3), 7);
    assert_eq!(line_col_to_byte(src, 99, 99), src.len());
}

#[test]
fn layout_snapshot_anchors_survive_wraps_line_height_folds_and_clamping() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let lh = style.line_px();

    // Empty source snapshot produces 1 row and never panics.
    let empty = CodeLayoutSnapshot::build("", &[], CodeLayoutOptions::new(style));
    assert_eq!(empty.line_count(), 1);
    assert_eq!(empty.visible_line_count(), 1);
    assert_eq!(empty.visual_row_count(), 1);
    assert_eq!(empty.anchor_at_scroll_y(0.0), SourceAnchor::new(0, 0, 0, 0.0));
    assert_eq!(empty.scroll_y_for_anchor(SourceAnchor::at_line(99)), 0.0);

    let mut lines: Vec<String> = (0..16).map(|i| format!("line_{i:02}_body")).collect();
    lines[2] = format!("header {}", "token ".repeat(24));
    lines[6] = "你好世界测试换行你好世界测试换行你好世界测试换行".to_owned();
    let src = lines.join("\n");

    let base_opts = CodeLayoutOptions {
        style,
        first_line: 101,
        pad_y: PAD_Y,
        wrap_width: None,
        wrap_anywhere: false,
        line_starts: None,
    };
    let unwrapped = CodeLayoutSnapshot::build(&src, &[], base_opts);
    assert_eq!(unwrapped.visible_line_count(), 16);
    assert_eq!(unwrapped.visual_row_count(), 16);
    assert_eq!(unwrapped.visible_line(0).unwrap().line_number, 101);

    // Exact scroll_y round-trips including inside top padding and sub-line offsets.
    for sy in [0.0f32, 3.5, PAD_Y, PAD_Y + 5.0 * lh + 6.25, PAD_Y + 12.0 * lh + 1.5] {
        let a = unwrapped.anchor_at_scroll_y(sy);
        let back = unwrapped.scroll_y_for_anchor(a);
        assert!((back - sy).abs() < 0.01, "sy={sy} anchor={a:?} back={back}");
    }

    // Toggle word wrap on: line 2 and CJK line 6 wrap to multiple rows; line 10 shifts down.
    let wrapped = CodeLayoutSnapshot::build(
        &src,
        &[],
        CodeLayoutOptions { wrap_width: Some(120.0), wrap_anywhere: true, ..base_opts },
    );
    assert!(wrapped.visual_row_count() > unwrapped.visual_row_count());
    let l2 = wrapped.visible_line_for_source(2).unwrap();
    assert!(l2.visual_row_count >= 2, "expected wrapped line 2, got {l2:?}");
    let l6 = wrapped.visible_line_for_source(6).unwrap();
    assert!(l6.visual_row_count >= 2, "expected wrapped CJK line 6, got {l6:?}");

    // Round-trip a line-10 anchor across unwrapped -> wrapped -> unwrapped.
    let l10_y = unwrapped.visible_line_for_source(10).unwrap().y;
    let sy10 = PAD_Y + l10_y + 4.0;
    let a10 = unwrapped.anchor_at_scroll_y(sy10);
    assert_eq!(a10.line, 10);
    assert!((a10.pixel_offset - (-4.0)).abs() < 0.01);
    let sy_wrapped = wrapped.scroll_y_for_anchor(a10);
    assert!(sy_wrapped > sy10);
    let read_wrapped = wrapped.anchor_at_scroll_y(sy_wrapped);
    assert_eq!(read_wrapped.line, 10);
    assert_eq!(read_wrapped.col, 0);
    assert!((read_wrapped.pixel_offset - (-4.0)).abs() < 0.01);
    let sy_unwrapped_back = unwrapped.scroll_y_for_anchor(read_wrapped);
    assert!((sy_unwrapped_back - sy10).abs() < 0.01);

    // Sub-row anchor inside wrapped line 2 points to a non-zero col on line 2.
    let sub_row1 = wrapped.visual_rows()[l2.first_visual_row + 1];
    let sub_y = PAD_Y + sub_row1.y + 2.0;
    let sub_anchor = wrapped.anchor_at_scroll_y(sub_y);
    assert_eq!(sub_anchor.line, 2);
    assert!(sub_anchor.col > 0);
    assert_eq!(wrapped.visual_row_for_byte(sub_anchor.byte).unwrap().sub_row, 1);
    assert!((wrapped.scroll_y_for_anchor(sub_anchor) - sub_y).abs() < 0.01);

    // Line-height increase and drastic shrink keep the anchored source line at the top.
    let tall_style = TextStyle::new(18.0, 400.0).lh(30.0);
    let tall = CodeLayoutSnapshot::build(
        &src,
        &[],
        CodeLayoutOptions { style: tall_style, ..base_opts },
    );
    let tall_l8_y = tall.visible_line_for_source(8).unwrap().y;
    let deep = tall.anchor_at_scroll_y(PAD_Y + tall_l8_y + 25.0);
    assert_eq!(deep.line, 8);
    assert!((deep.pixel_offset - (-25.0)).abs() < 0.01);
    let tiny_style = TextStyle::new(10.0, 400.0).lh(12.0);
    let tiny = CodeLayoutSnapshot::build(
        &src,
        &[],
        CodeLayoutOptions { style: tiny_style, ..base_opts },
    );
    let sy_tiny = tiny.scroll_y_for_anchor(deep);
    assert_eq!(
        tiny.anchor_at_scroll_y(sy_tiny).line,
        8,
        "clamping deep negative pixel_offset keeps anchored line 8 visible"
    );

    // Folds below anchor do not move it; folds above shift scroll_y by exact hidden height.
    let fold_below = CodeLayoutSnapshot::build(&src, &[FoldRange::collapsed(12, 15)], base_opts);
    assert!(
        (fold_below.scroll_y_for_anchor(a10) - unwrapped.scroll_y_for_anchor(a10)).abs() < 0.01
    );
    let hidden_h = unwrapped.visible_line_for_source(6).unwrap().y
        - unwrapped.visible_line_for_source(2).unwrap().y;
    let fold_above = CodeLayoutSnapshot::build(&src, &[FoldRange::collapsed(1, 5)], base_opts);
    assert!(
        (fold_above.scroll_y_for_anchor(a10) - (unwrapped.scroll_y_for_anchor(a10) - hidden_h))
            .abs()
            < 0.01
    );

    // Anchor inside a collapsed fold snaps to the fold header, and restores on expand.
    let l4_y = unwrapped.visible_line_for_source(4).unwrap().y;
    let inside = unwrapped.anchor_at_scroll_y(PAD_Y + l4_y + 3.0);
    assert_eq!(inside.line, 4);
    let sy_collapsed = fold_above.scroll_y_for_anchor(inside);
    assert_eq!(fold_above.anchor_at_scroll_y(sy_collapsed).line, 1);
    let sy_reexpanded = unwrapped.scroll_y_for_anchor(inside);
    assert!((sy_reexpanded - (PAD_Y + l4_y + 3.0)).abs() < 0.01);

    // Out-of-range and non-finite inputs clamp cleanly.
    assert_eq!(unwrapped.anchor_at_scroll_y(-50.0).line, 0);
    assert_eq!(unwrapped.anchor_at_scroll_y(f32::NAN).line, 0);
    assert_eq!(unwrapped.anchor_at_scroll_y(f32::INFINITY).line, 0);
    assert_eq!(unwrapped.anchor_at_scroll_y(99_999.0).line, 15);
    assert_eq!(unwrapped.visual_row_for_byte(usize::MAX).unwrap().source_line, 15);
    assert_eq!(unwrapped.visual_row_for_line_col(0, 99_999).unwrap().source_line, 0);
    let l3_y = unwrapped.visible_line_for_source(3).unwrap().y;
    let nan_anchor = SourceAnchor::new(3, 0, 0, f32::NAN);
    assert!((unwrapped.scroll_y_for_anchor(nan_anchor) - (PAD_Y + l3_y)).abs() < 0.01);
}

#[test]
fn code_view_unchanged_defaults_when_no_or_invalid_folds() {
    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let src = "one\ntwo\nthree";
    let invalid = vec![FoldRange::collapsed(1, 1), FoldRange::collapsed(5, 9)];

    let mut rt_plain = Runtime::new(
        src,
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(s).build(&k)
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_plain.frame(0.0);

    let mut rt_invalid = Runtime::new(
        (src, invalid),
        |s, _| {
            let k = Kit::neutral(true);
            CodeView::new(s.0).folds(&s.1).build(&k)
        },
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt_invalid.frame(0.0);

    let g_plain = find(&rt_plain, "gutter").unwrap();
    let g_invalid = find(&rt_invalid, "gutter").unwrap();
    assert_eq!(g_plain.rect[2], gutter_width_for_lines(3, style));
    assert_eq!(g_invalid.rect[2], g_plain.rect[2]);
    assert_eq!(find_text(&rt_plain, "gutter-numbers"), "1\n2\n3");
    assert_eq!(find_text(&rt_invalid, "gutter-numbers"), "1\n2\n3");
    assert!(find(&rt_invalid, "fold-1").is_none());
}

#[test]
fn code_view_folds_hide_body_keep_source_numbers_align_wrapped_buttons_and_toggle() {
    struct S {
        src: String,
        folds: Vec<FoldRange>,
        active: Option<usize>,
        toggles: Vec<usize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        CodeView::new(&s.src)
            .width(Some(240.0))
            .first_line(10)
            .active_line(s.active)
            .wrap_anywhere(true)
            .folds(&s.folds)
            .on_fold_toggle(|st: &mut S, line, _| {
                st.toggles.push(line);
                toggle_fold(&mut st.folds, line);
            })
            .build(&k)
            .key("cv")
    }

    let long_hdr = format!("fn outer() {{ /* {} */", "x".repeat(64));
    let src = [
        long_hdr.as_str(), // 0 -> line 10 (wraps to >= 2 rows)
        "    if a {",      // 1 -> line 11 (nested fold header)
        "        body1;",  // 2 -> line 12
        "    }",           // 3 -> line 13
        "}",               // 4 -> line 14
        "fn tail() {",     // 5 -> line 15
        "    done;",       // 6 -> line 16
        "}",               // 7 -> line 17
    ]
    .join("\n");

    let mut rt = Runtime::new(
        S {
            src: src.clone(),
            folds: vec![
                FoldRange::expanded(0, 4),
                FoldRange::collapsed(1, 3),
                FoldRange::collapsed(5, 7),
            ],
            active: Some(2), // inside collapsed inner fold 1..=3 -> snaps to line 1 (display 11)
            toggles: Vec::new(),
        },
        view,
        (280.0, 400.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(0.0);

    let k = Kit::neutral(true);
    let style = k.ty.mono;
    let line_px = style.line_px();

    // Gutter expands by FOLD_LANE_WIDTH for the fold chevron lane.
    let g_rect = find(&rt, "gutter").unwrap().rect;
    assert_eq!(g_rect[2], gutter_width_for_lines(17, style) + FOLD_LANE_WIDTH);

    // Authored text is preserved on the code element while rendered height hides 4 body lines.
    assert_eq!(find_text(&rt, "code"), src);
    let nums = find_text(&rt, "gutter-numbers");
    assert!(nums.starts_with("10\n\n"), "header 10 wraps: {nums:?}");
    let non_empty: Vec<&str> = nums.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(non_empty, vec!["10", "11", "14", "15"]);

    // Wrapped header row count drives button y positions.
    let hdr0_rows = nums.split("11").next().unwrap().matches('\n').count();
    assert!(hdr0_rows >= 2);
    let code_w = find(&rt, "code").unwrap().rect[2];
    let snap = CodeLayoutSnapshot::build(
        &src,
        &rt.state.folds,
        CodeLayoutOptions {
            style,
            first_line: 10,
            pad_y: PAD_Y,
            wrap_width: Some(code_w),
            wrap_anywhere: true,
            line_starts: None,
        },
    );
    let f0 = find(&rt, "fold-0").unwrap();
    let f1 = find(&rt, "fold-1").unwrap();
    let f5 = find(&rt, "fold-5").unwrap();
    assert!((f0.rect[1] - (g_rect[1] + PAD_Y)).abs() < 0.5);
    assert!((f1.rect[1] - (g_rect[1] + PAD_Y + snap.visible_lines()[1].y)).abs() < 0.5);
    assert!((f5.rect[1] - (g_rect[1] + PAD_Y + snap.visible_lines()[3].y)).abs() < 0.5);
    assert_eq!(f0.role, "button");
    assert_eq!(f0.label.as_deref(), Some("Collapse fold at line 10"));
    assert_eq!(f1.label.as_deref(), Some("Expand fold at line 11"));

    // Active-line band snaps hidden line 2 to its collapsed header line 1 (display 11).
    let g_active = find(&rt, "gutter-active-line").unwrap().rect;
    let c_active = find(&rt, "active-line").unwrap().rect;
    assert!((g_active[1] - f1.rect[1]).abs() < 0.5);
    assert!((c_active[1] - f1.rect[1]).abs() < 0.5);

    let h_before = find(&rt, "code").unwrap().rect[3];

    // Clicking fold-0 collapses outer 0..=4: inner fold-1 disappears and height shrinks by 2 rows.
    click_key(&mut rt, "fold-0");
    rt.frame(0.0);
    assert_eq!(rt.state.toggles, vec![0]);
    assert!(rt.state.folds[0].collapsed);
    assert!(find(&rt, "fold-1").is_none(), "nested fold header hidden when outer collapsed");
    let nums_after_raw = find_text(&rt, "gutter-numbers");
    let nums_after: Vec<&str> = nums_after_raw.lines().filter(|l| !l.is_empty()).collect();
    assert_eq!(nums_after, vec!["10", "15"]);
    let h_after = find(&rt, "code").unwrap().rect[3];
    assert!(
        ((h_before - h_after) - 2.0 * line_px).abs() < 1.0,
        "collapsing outer 0..=4 should shrink code height by 2 rows: before={h_before} after={h_after}"
    );

    // Clicking fold-0 again re-expands outer 0..=4 and brings back inner fold-1 still collapsed.
    click_key(&mut rt, "fold-0");
    rt.frame(0.0);
    assert!(!rt.state.folds[0].collapsed);
    assert!(rt.state.folds[1].collapsed);
    assert!(find(&rt, "fold-1").is_some());
}

#[test]
fn code_view_layout_handle_round_trips_anchor_across_wrap_and_fold_toggles() {
    struct S {
        src: String,
        wrap: bool,
        width: f32,
        folds: Vec<FoldRange>,
        layout: CodeLayoutHandle,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        col().w(s.width).child(
            CodeView::new(&s.src)
                .width(Some(s.width))
                .height(120.0)
                .wrap_anywhere(s.wrap)
                .folds(&s.folds)
                .layout_handle(&s.layout)
                .build(&k)
                .key("cv"),
        )
    }

    let mut lines = Vec::new();
    for i in 0..40 {
        if i % 4 == 0 {
            lines.push(format!("line_{i:02}_{}", "w".repeat(52)));
        } else {
            lines.push(format!("line_{i:02}_short"));
        }
    }
    let src = lines.join("\n");

    let layout = CodeLayoutHandle::new();
    let mut rt = Runtime::new(
        S {
            src,
            wrap: false,
            width: 260.0,
            folds: vec![FoldRange::expanded(2, 10)],
            layout: layout.clone(),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert!(layout.is_wrap_settled());

    let lh = Kit::neutral(true).ty.mono.line_px();
    let start_y = PAD_Y + 20.0 * lh + 5.0;
    rt.update(|_, tx| tx.scroll_to_instant("cv/scroll", 0.0, start_y));
    rt.frame(0.0);

    let saved = layout.read_anchor().expect("anchor before wrap");
    assert_eq!(saved.line, 20);
    assert!((saved.pixel_offset - (-5.0)).abs() < 0.25);

    // Enable wrap_anywhere and settle layout, then restore anchor.
    rt.update(|s, tx| {
        s.wrap = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.frame(0.0);
    assert!(layout.is_wrap_settled());
    rt.update(move |s, tx| {
        let _y = s.layout.scroll_to_anchor(tx, "cv/scroll", saved);
    });
    rt.frame(0.0);
    let after_wrap = layout.read_anchor().expect("anchor after wrap");
    assert_eq!(after_wrap.line, 20);
    assert!((after_wrap.pixel_offset - (-5.0)).abs() < 0.5);

    // Collapse fold 2..=10 ABOVE line 20 and restore anchor -> line 20 stays pinned.
    rt.update(|s, tx| {
        s.folds[0].collapsed = true;
        tx.instant();
    });
    rt.frame(0.0);
    rt.update(move |s, tx| {
        let _y = s.layout.scroll_to_anchor(tx, "cv/scroll", saved);
    });
    rt.frame(0.0);
    let after_collapse = layout.read_anchor().expect("anchor after collapse");
    assert_eq!(after_collapse.line, 20);
    assert!((after_collapse.pixel_offset - (-5.0)).abs() < 0.5);

    // Expand fold 2..=10 and disable wrap -> returns to exact original scroll_y.
    rt.update(|s, tx| {
        s.folds[0].collapsed = false;
        s.wrap = false;
        tx.instant();
    });
    rt.frame(0.0);
    rt.update(move |s, tx| {
        let _y = s.layout.scroll_to_anchor(tx, "cv/scroll", saved);
    });
    rt.frame(0.0);
    assert!((layout.scroll_offset()[1] - start_y).abs() < 0.5);
}

#[test]
fn code_editor_folds_preserve_text_edit_and_support_toggle_and_layout_handle() {
    struct S {
        code: TextEdit,
        folds: Vec<FoldRange>,
        disabled: bool,
        layout: CodeLayoutHandle,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let k = Kit::neutral(true);
        let mut ed = CodeEditor::new(&s.code)
            .width(Some(280.0))
            .height(100.0)
            .folds(&s.folds)
            .layout_handle(&s.layout)
            .on_edit(|st: &mut S| &mut st.code)
            .on_fold_toggle(|st: &mut S, line, _| {
                toggle_fold(&mut st.folds, line);
            });
        if s.disabled {
            ed = ed.state(State::Disabled);
        }
        ed.build(&k).key("ed")
    }

    let original = (0..24).map(|i| format!("let v{i} = {i};")).collect::<Vec<_>>().join("\n");
    let layout = CodeLayoutHandle::new();
    let mut rt = Runtime::new(
        S {
            code: TextEdit::new(&original),
            folds: vec![FoldRange::collapsed(1, 5)],
            disabled: false,
            layout: layout.clone(),
        },
        view,
        (320.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Caller's TextEdit text and concealed ranges remain completely untouched.
    assert_eq!(rt.state.code.text, original);
    assert!(rt.state.code.concealed().is_empty());

    // Gutter skips folded lines 3..=6 (1-based).
    let nums = find_text(&rt, "gutter-numbers");
    assert!(nums.starts_with("1\n2\n7\n8\n"), "got {nums:?}");
    assert_eq!(layout.snapshot().unwrap().visible_line_count(), 20);

    // Clicking visible fold-1 expands and re-collapses via on_fold_toggle without mutating TextEdit.
    click_key(&mut rt, "fold-1");
    rt.frame(0.0);
    assert!(!rt.state.folds[0].collapsed);
    assert_eq!(rt.state.code.text, original);
    assert!(rt.state.code.concealed().is_empty());
    assert_eq!(layout.snapshot().unwrap().visible_line_count(), 24);

    click_key(&mut rt, "fold-1");
    rt.frame(0.0);
    assert!(rt.state.folds[0].collapsed);
    assert_eq!(layout.snapshot().unwrap().visible_line_count(), 20);

    // Disabled editor ignores fold button presses while visible.
    rt.update(|s, _| s.disabled = true);
    rt.frame(0.0);
    click_key(&mut rt, "fold-1");
    assert!(rt.state.folds[0].collapsed);
    rt.update(|s, _| s.disabled = false);
    rt.frame(0.0);

    // Scroll to visible row 4 (source index 8, display line 9), expand fold above, restore anchor.
    let lh = Kit::neutral(true).ty.mono.line_px();
    rt.update(|_, tx| tx.scroll_to_instant("ed/scroll", 0.0, PAD_Y + 4.0 * lh + 2.0));
    rt.frame(0.0);
    let anchor = layout.read_anchor().unwrap();
    assert_eq!(anchor.line, 8);

    rt.update(|s, tx| {
        s.folds[0].collapsed = false;
        tx.instant();
    });
    rt.frame(0.0);
    rt.update(move |s, tx| {
        let _y = s.layout.scroll_to_anchor(tx, "ed/scroll", anchor);
    });
    rt.frame(0.0);
    assert_eq!(layout.read_anchor().unwrap().line, 8);
}

#[test]
fn standalone_line_number_gutter_supports_folds_and_toggle() {
    struct S {
        folds: Vec<FoldRange>,
    }
    let mut rt = Runtime::new(
        S { folds: vec![FoldRange::collapsed(1, 3)] },
        |s, _| {
            let k = Kit::neutral(true);
            row().items_start().child(
                LineNumberGutter::new("a\nb\nc\nd\ne")
                    .first_line(50)
                    .folds(&s.folds)
                    .on_fold_toggle(|st: &mut S, line, _| {
                        toggle_fold(&mut st.folds, line);
                    })
                    .build(&k),
            )
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    assert_eq!(find_text(&rt, "gutter-numbers"), "50\n51\n54");
    click_key(&mut rt, "fold-1");
    rt.frame(0.0);
    assert!(!rt.state.folds[0].collapsed);
    assert_eq!(find_text(&rt, "gutter-numbers"), "50\n51\n52\n53\n54");
}

#[test]
fn layout_snapshot_floors_mid_utf8_offsets_unfolded_and_folded() {
    let style = Kit::neutral(true).ty.mono;
    let src = "hé\r\n你好\n😀z\nend";
    let unfolded = CodeLayoutSnapshot::build(src, &[], CodeLayoutOptions::new(style));
    let folded = CodeLayoutSnapshot::build(src, &[FoldRange::collapsed(0, 1)], CodeLayoutOptions::new(style));

    for snap in [&unfolded, &folded] {
        for byte in (0..=src.len() + 4).chain([usize::MAX]) {
            let floored = src.floor_char_boundary(byte.min(src.len()));
            assert_eq!(snap.byte_to_line_col(byte), byte_to_line_col(src, byte), "byte={byte}");
            assert_eq!(snap.visual_row_for_byte(byte), snap.visual_row_for_byte(floored), "byte={byte}");
            assert_eq!(snap.position_for_byte(byte), snap.position_for_byte(floored), "byte={byte}");
            let anchor = snap.anchor_for_byte(byte, 2.5);
            assert_eq!(anchor.byte, floored, "byte={byte}");
            assert!(src.is_char_boundary(anchor.byte));
            assert_eq!((anchor.line, anchor.col), byte_to_line_col(src, byte));
            assert_eq!(anchor.pixel_offset, 2.5);
        }
        for line in 0..=5 {
            for col in (0..=10).chain([usize::MAX]) {
                let got = snap.line_col_to_byte(line, col);
                assert_eq!(got, line_col_to_byte(src, line, col), "line={line} col={col}");
                assert!(src.is_char_boundary(got));
            }
        }
    }

    // Folded hidden line 1 ("你好" at 5..11) and visible line 2 ("😀z" at 12..17) floor mid-char.
    assert_eq!(folded.byte_to_line_col(6), (1, 0));
    assert_eq!(folded.line_col_to_byte(1, 2), 5);
    assert_eq!(folded.anchor_for_byte(6, 0.0).byte, 5);
    assert_eq!(folded.position_for_byte(6), [0.0, folded.y_for_byte(0)]);
    assert_eq!(folded.byte_to_line_col(14), (2, 0));
    assert_eq!(folded.line_col_to_byte(2, 3), 12);
    assert_eq!(folded.anchor_for_byte(14, -1.5), SourceAnchor::new(2, 0, 12, -1.5));

    // Wrapped multi-byte lines also resolve mid-char bytes identically to their floored start.
    let wsrc = "你好世界测试\n😀a";
    let wrapped = CodeLayoutSnapshot::build(
        wsrc,
        &[],
        CodeLayoutOptions { wrap_width: Some(40.0), wrap_anywhere: true, ..CodeLayoutOptions::new(style) },
    );
    for byte in 0..=wsrc.len() {
        let floored = wsrc.floor_char_boundary(byte);
        assert_eq!(wrapped.visual_row_for_byte(byte), wrapped.visual_row_for_byte(floored));
        assert_eq!(wrapped.position_for_byte(byte), wrapped.position_for_byte(floored));
    }
}
