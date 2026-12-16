//! Regression tests for `DiffView::scroll_to_file` and `on_visible_file` when jumping to short
//! last files, borderline tall last files, and middle files (#5805).

use super::*;

struct App {
    diff: DiffState,
    seen: Vec<usize>,
    rows: Vec<std::ops::Range<usize>>,
}

fn view(s: &App, _: &mut rune::Cx<App>) -> rune::El {
    let dv = crate::diff::DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .on_visible_file(|s: &mut App, f| s.seen.push(f))
        .on_visible_rows(|s: &mut App, r| {
            s.rows.push(r);
            false
        })
        .build(s, &crate::Kit::neutral(true));
    rune::col().w_full().h_full().child(dv)
}

fn settle(rt: &mut rune::Runtime<App>) {
    assert!((0..600).any(|_| !rt.frame(1.0 / 60.0)), "diff runtime comes to rest");
}

fn header_y(rt: &rune::Runtime<App>, f: usize) -> Option<f32> {
    let want = format!("/df{f}");
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&want) && !e.exiting)
        .map(|e| e.rect[1])
}

fn make_lines(n: usize) -> String {
    (1..=n).map(|i| format!("x{i}\n")).collect()
}

fn make_diff(file_lines: &[usize]) -> DiffState {
    let files = file_lines
        .iter()
        .enumerate()
        .map(|(i, &n)| FileDiff::between(None, Some(format!("f{i}.rs")), "", &make_lines(n)))
        .collect();
    DiffState::new(files)
}

#[test]
fn scroll_to_file_short_last_file_reports_only_the_clamped_top_file() {
    // 6 files in a 640x420 viewport: files 0..5 have 30 lines (644 pt each), while the last
    // file has fewer than 19 lines (244 pt or 404 pt < 420 pt viewport) so max_offset clamps
    // the top of the viewport inside file 4.
    for short_lines in [10usize, 18] {
        let diff = make_diff(&[30, 30, 30, 30, 30, short_lines]);
        let last_start = diff.file_rows[5] as usize;
        let app = App { diff, seen: Vec::new(), rows: Vec::new() };
        let mut rt = rune::Runtime::new(app, view, (640.0, 420.0), rune::Env::new(true, 2.0));
        settle(&mut rt);
        let top = header_y(&rt, 0).expect("file 0 header mounted at top");
        assert_eq!(rt.state.seen, [0]);

        rt.update(|s, tx| s.diff.scroll_to_file(5, tx));
        settle(&mut rt);

        let below = header_y(&rt, 5).expect("last header mounted") - top;
        assert!(
            below > 0.5,
            "short_lines={short_lines}: last file's header must stay below viewport top: {below}"
        );
        assert_eq!(
            rt.state.seen,
            [0, 4],
            "short_lines={short_lines}: on_visible_file must report [0, 4], rows={:?}",
            rt.state.rows
        );
        assert!(
            rt.state.rows.iter().all(|r| r.start < last_start),
            "short_lines={short_lines}: on_visible_rows must never report start >= {last_start}: {:?}",
            rt.state.rows
        );
    }
}

#[test]
fn scroll_to_file_tall_last_and_middle_files_land_at_top_without_drift() {
    // 6 files of 20 lines (444 pt > 420 pt) and 30 lines (644 pt > 420 pt): the last file is
    // taller than the viewport, so scroll_to_file(5) must land file 5's header flush at the top
    // and report strictly [0, 5] without drifting downward into file 4 when file 4's taller
    // header mounts in overscan.
    for lines_per_file in [20usize, 30] {
        let counts = [lines_per_file; 6];
        let app = App { diff: make_diff(&counts), seen: Vec::new(), rows: Vec::new() };
        let mut rt = rune::Runtime::new(app, view, (640.0, 420.0), rune::Env::new(true, 2.0));
        settle(&mut rt);
        let top = header_y(&rt, 0).expect("file 0 header at top");
        assert_eq!(rt.state.seen, [0]);

        rt.update(|s, tx| s.diff.scroll_to_file(5, tx));
        settle(&mut rt);

        let last_y = header_y(&rt, 5).expect("file 5 header mounted");
        assert!(
            (last_y - top).abs() < 0.5,
            "lines={lines_per_file}: tall last file header must land at top ({top}), got {last_y}"
        );
        assert_eq!(
            rt.state.seen,
            [0, 5],
            "lines={lines_per_file}: on_visible_file must stay [0, 5], rows={:?}",
            rt.state.rows
        );
    }

    // Jumping to a tall middle file also lands flush at the top and reports [0, 2].
    let app = App { diff: make_diff(&[30; 6]), seen: Vec::new(), rows: Vec::new() };
    let mut rt = rune::Runtime::new(app, view, (640.0, 420.0), rune::Env::new(true, 2.0));
    settle(&mut rt);
    let top = header_y(&rt, 0).expect("file 0 header at top");
    assert_eq!(rt.state.seen, [0]);

    rt.update(|s, tx| s.diff.scroll_to_file(2, tx));
    settle(&mut rt);
    let mid_y = header_y(&rt, 2).expect("file 2 header mounted");
    assert!((mid_y - top).abs() < 0.5, "middle file header lands at top: {mid_y} vs {top}");
    assert_eq!(rt.state.seen, [0, 2], "middle jump reports [0, 2], rows={:?}", rt.state.rows);
}

#[test]
fn set_visible_rows_empty_range_does_not_report_speculative_scroll_target() {
    let mut s = make_diff(&[3, 3, 3]);
    assert_eq!(s.set_visible_rows(0..4), (Some(0), false));

    let mut tx = rune::Tx::default();
    s.scroll_to_file(2, &mut tx);
    assert_eq!(s.set_visible_rows(0..0), (None, false));
    assert_eq!(s.set_visible_rows(5..10), (Some(1), true));
}

#[test]
fn row_from_handles_non_finite_offsets_and_zero_height_headers_without_runaway() {
    // Empty diff always returns None, including for infinite offsets.
    let empty = DiffState::new(Vec::new());
    for y in [0.0, f32::NAN, f32::NEG_INFINITY, f32::INFINITY] {
        assert_eq!(empty.row_from(0, y), None);
    }

    let mut s = make_diff(&[2, 2]);
    // Rows: 0=df0, 1=f0.n1, 2=f0.n2, 3=df1, 4=f1.n1, 5=f1.n2
    let last = (s.rows.len() - 1) as u32;
    assert_eq!(last, 5);

    // Viewport width, line height, and text scale sanitize non-finite and non-positive values.
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 0.0, -0.0, -12.0] {
        s.set_viewport([0.0, 0.0, bad, 100.0]);
        assert_eq!(s.view_width(), 0.0);
        assert!(!s.view_width().is_sign_negative());
        s.set_line_height(bad);
        assert_eq!(s.line_h.get(), LINE_H);
        s.set_text_scale(bad);
        assert_eq!(s.text_scale.get(), 1.0);
    }
    s.set_viewport([0.0, 0.0, 320.0, 100.0]);
    assert_eq!(s.view_width(), 320.0);
    s.set_line_height(24.0);
    assert_eq!(s.line_h.get(), 24.0);
    s.set_text_scale(1.5);
    assert_eq!(s.text_scale.get(), 1.5);

    // Non-finite offsets return None / 0 / last without scanning.
    assert_eq!(s.row_from(2, f32::NAN), None);
    assert_eq!(s.row_from(2, f32::NEG_INFINITY), Some(0));
    assert_eq!(s.row_from(2, f32::INFINITY), Some(last));
    assert_eq!(s.row_from(u32::MAX, 0.0), Some(last));

    // Zero-height file headers consume zero vertical distance and cross cleanly in both directions.
    s.set_line_height(LINE_H);
    s.set_text_scale(1.0);
    s.set_header_height(Some(0.0));
    assert_eq!(s.row_from(0, 0.0), Some(1));
    assert_eq!(s.row_from(2, LINE_H), Some(4));
    assert_eq!(s.row_from(4, -LINE_H), Some(2));
    assert_eq!(s.row_from(0, f32::NAN), None);
    assert_eq!(s.row_from(0, f32::INFINITY), Some(last));

    // Overflowing header estimate (HEADER_H * 1e38 -> inf) and non-positive line height stop cleanly.
    s.set_header_height(None);
    s.set_text_scale(1e38);
    assert_eq!(s.row_from(0, 10.0), Some(0));
    assert_eq!(s.row_from(1, -10.0), Some(1));
    s.set_text_scale(1.0);
    s.line_h.set(0.0);
    assert_eq!(s.row_from(1, 0.0), Some(1));
    assert_eq!(s.row_from(1, 100.0), Some(1));
    assert_eq!(s.row_from(2, -100.0), Some(2));

    // Out-of-bounds row_selected returns false without panicking even with an active selection.
    s.set_selection(Some(LineRange::line(0, LineRef::new(Side::New, 1))));
    assert!(s.row_selected(1, Some(Side::New)));
    assert!(!s.row_selected(s.rows.len(), None));
    assert!(!s.row_selected(usize::MAX, Some(Side::New)));

    // `ChunkCache::retain` shrinks a sparse table once and stays stable across repeated calls on 3 entries.
    let hl = Highlighter::new(|_, _| Vec::new());
    let mut cache = ChunkCache::default();
    for i in 0..32u32 {
        cache.insert((0, Side::New, i), Rc::new(chunks::Chunk::build(Box::from([0u32, 0]), None, "", &hl)));
    }
    let (map_cap_before, _) = cache.capacities();
    assert!(map_cap_before >= 32);
    cache.retain(|k| k.2 < 3);
    assert_eq!(cache.len(), 3);
    let (map_cap_after, order_cap_after) = cache.capacities();
    assert!(map_cap_after < map_cap_before, "expected map capacity to shrink: {map_cap_after} < {map_cap_before}");
    assert!(map_cap_after <= crate::budget::hash_usable_cap(8));
    for _ in 0..3 {
        cache.retain(|k| k.2 < 3);
        assert_eq!(cache.capacities(), (map_cap_after, order_cap_after));
        assert_eq!(cache.len(), 3);
    }
    assert!(cache.contains(&(0, Side::New, 0)));
    assert!(cache.contains(&(0, Side::New, 2)));
    assert!(!cache.contains(&(0, Side::New, 3)));
}
