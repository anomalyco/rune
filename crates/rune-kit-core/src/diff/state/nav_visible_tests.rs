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
