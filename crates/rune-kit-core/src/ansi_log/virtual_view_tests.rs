use std::collections::HashSet;

use rune::memo::MemoVerifyMode;
use rune::{Color, Cx, El, Env, FrameSnapshot, PaintCommand, Runtime, TextHighlight, col};

use super::{AnsiLog, AnsiPalette, LogView};
use crate::Kit;

const DT: f64 = 1.0 / 60.0;

fn color_red() -> Color {
    Color::p3(0.95, 0.2, 0.2)
}

fn color_green() -> Color {
    Color::p3(0.2, 0.9, 0.3)
}

fn color_blue() -> Color {
    Color::p3(0.2, 0.45, 0.95)
}

fn color_close(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 1e-3
        && (a.g - b.g).abs() < 1e-3
        && (a.b - b.b).abs() < 1e-3
        && (a.a - b.a).abs() < 1e-3
}

fn test_palette() -> AnsiPalette {
    AnsiPalette::neutral(true)
        .with_default_fg(Color::WHITE)
        .with_color(1, color_red())
        .with_color(2, color_green())
}

fn make_runtime<S: 'static>(state: S, view: fn(&S, &mut Cx<S>) -> El) -> Runtime<S> {
    let mut rt = Runtime::new(state, view, (360.0, 240.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(true);
    rt.verify_memos(MemoVerifyMode::STRICT);
    rt
}

struct SingleApp {
    log: AnsiLog,
}

fn single_view(s: &SingleApp, _: &mut Cx<SingleApp>) -> El {
    let k = Kit::neutral(true);
    col().size(360.0, 240.0).child(
        LogView::new(|st: &SingleApp| &st.log)
            .palette(test_palette())
            .height(200.0)
            .build(s, &k)
            .key("vlog"),
    )
}

struct PairApp {
    logs: [AnsiLog; 2],
    active: usize,
}

fn pair_view(s: &PairApp, _: &mut Cx<PairApp>) -> El {
    let k = Kit::neutral(true);
    col().size(360.0, 240.0).child(
        LogView::new(|st: &PairApp| &st.logs[st.active])
            .palette(test_palette())
            .height(200.0)
            .build(s, &k)
            .key("vlog"),
    )
}

fn painted_lines(snap: &FrameSnapshot) -> Vec<String> {
    let mut runs: Vec<(f32, Option<usize>, String)> = snap
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Text(r) if r.key.as_deref() == Some("text") => {
                Some((r.baseline_origin[1], r.element_index, r.display.as_ref().to_owned()))
            }
            _ => None,
        })
        .collect();
    runs.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    let mut out = Vec::new();
    let mut prev_elem: Option<Option<usize>> = None;
    for (_, elem, text) in runs {
        if elem.is_some() && prev_elem == Some(elem) {
            continue;
        }
        prev_elem = Some(elem);
        out.push(text);
    }
    out
}

fn gutter_labels(snap: &FrameSnapshot) -> Vec<String> {
    let mut runs: Vec<(f32, String)> = snap
        .commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Text(r) if r.key.is_none() => {
                Some((r.baseline_origin[1], r.display.as_ref().to_owned()))
            }
            _ => None,
        })
        .collect();
    runs.sort_by(|a, b| a.0.total_cmp(&b.0));
    runs.into_iter().map(|(_, s)| s).collect()
}

fn text_run_color(snap: &FrameSnapshot, token: &str) -> Color {
    snap.commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Text(r)
                if r.key.as_deref() == Some("text") && &r.display[r.bytes.clone()] == token =>
            {
                Some(r.color)
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing painted text token {token:?}"))
}

fn line_element_index(snap: &FrameSnapshot, line_text: &str) -> usize {
    snap.commands
        .iter()
        .find_map(|cmd| match cmd {
            PaintCommand::Text(r)
                if r.key.as_deref() == Some("text") && r.display.as_ref() == line_text =>
            {
                r.element_index
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("missing painted line {line_text:?}"))
}

fn line_highlight_rects(snap: &FrameSnapshot, line_text: &str) -> Vec<(Color, [f32; 4])> {
    let elem = line_element_index(snap, line_text);
    snap.commands
        .iter()
        .filter_map(|cmd| match cmd {
            PaintCommand::Fill { element_index, key, role: "highlight", color, shape, .. }
                if *element_index == Some(elem) && key.as_deref() == Some("text") =>
            {
                Some((*color, shape.rect))
            }
            _ => None,
        })
        .collect()
}

fn assert_single_highlight(snap: &FrameSnapshot, line_text: &str, expected: Color) {
    let rects = line_highlight_rects(snap, line_text);
    assert_eq!(rects.len(), 1, "expected 1 highlight rect on {line_text:?}, got {rects:?}");
    let (color, rect) = rects[0];
    assert!(color_close(color, expected), "highlight color mismatch on {line_text:?}: {color:?} vs {expected:?}");
    assert!(rect[2] > 0.0 && rect[3] > 0.0, "highlight rect must be non-empty on {line_text:?}: {rect:?}");
}

#[test]
fn stream_id_lifecycle_and_clone_uniqueness() {
    let mut ids = HashSet::new();
    for id in [
        AnsiLog::new().stream_id(),
        AnsiLog::default().stream_id(),
        AnsiLog::with_max_lines(4).stream_id(),
        AnsiLog::parse("a").stream_id(),
        AnsiLog::parse_bytes(b"a").stream_id(),
    ] {
        assert_ne!(id, 0);
        assert!(ids.insert(id), "expected distinct stream IDs");
    }

    // Clearing a fresh empty log is a no-op.
    let mut empty = AnsiLog::new();
    let empty_id = empty.stream_id();
    let empty_sv = empty.structure_version();
    empty.clear();
    assert_eq!(empty.stream_id(), empty_id);
    assert_eq!(empty.structure_version(), empty_sv);

    // Appends and ring-buffer eviction preserve stream_id while bumping structure_version.
    let mut log = AnsiLog::with_max_lines(2);
    let orig_id = log.stream_id();
    log.push("a\nb\n");
    assert_eq!(log.stream_id(), orig_id);
    log.push("c\n");
    assert_eq!(log.stream_id(), orig_id);
    assert_eq!(log.evicted_lines(), 1);
    assert_eq!(log.structure_version(), 1);

    // Clearing a non-empty log mints a new stream_id and keeps the l-0 row key contract.
    log.clear();
    let cleared_id = log.stream_id();
    assert_ne!(cleared_id, 0);
    assert_ne!(cleared_id, orig_id);
    log.push("fresh\n");
    assert_eq!(log.stream_id(), cleared_id);
    assert_eq!(log.row_key(0).as_deref(), Some("l-0"));

    // Clearing a zero-cap log whose lines are already empty still resets stream_id when next_seq > 0.
    let mut zero = AnsiLog::with_max_lines(0);
    let zero_id = zero.stream_id();
    zero.push("dropped\n");
    assert!(zero.is_empty());
    assert_eq!(zero.stream_id(), zero_id);
    zero.clear();
    assert_ne!(zero.stream_id(), 0);
    assert_ne!(zero.stream_id(), zero_id);

    // Both clone and clone_from mint fresh stream IDs.
    let cloned = log.clone();
    assert_ne!(cloned.stream_id(), 0);
    assert_ne!(cloned.stream_id(), log.stream_id());
    let mut dst = AnsiLog::parse("dst");
    let dst_before = dst.stream_id();
    dst.clone_from(&log);
    assert_ne!(dst.stream_id(), 0);
    assert_ne!(dst.stream_id(), dst_before);
    assert_ne!(dst.stream_id(), log.stream_id());
}

#[test]
fn append_and_eviction_reuse_surviving_row_memos() {
    let mut log = AnsiLog::new();
    log.push("head\nalpha");
    let mut rt = make_runtime(SingleApp { log }, single_view);
    let snap0 = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(painted_lines(&snap0), vec!["head", "alpha"]);
    assert!(rt.elements().iter().any(|e| e.path.ends_with("/scroll/rows")));

    // Open-line append updates the active tail row while reusing the preceding row memo.
    rt.update(|s, _| s.log.push("beta"));
    let snap1 = rt.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&snap1), vec!["head", "alphabeta"]);
    let open_counts = rt.frame_cache_counts();
    assert!(open_counts.memo_hits >= 1, "expected memo hit for untouched prefix row: {open_counts:?}");

    // Multi-line pure append reuses both existing prefix row memos.
    rt.update(|s, _| s.log.push("\ngamma\n"));
    let snap2 = rt.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&snap2), vec!["head", "alphabeta", "gamma"]);
    let append_counts = rt.frame_cache_counts();
    assert!(append_counts.memo_hits >= 2, "expected memo hits for prefix rows: {append_counts:?}");

    // Ring-buffer eviction preserves stream_id and reuses surviving visible row memos.
    let mut capped = AnsiLog::with_max_lines(3);
    capped.push("one\ntwo\nthree\n");
    let stream_id = capped.stream_id();
    let mut rt_cap = make_runtime(SingleApp { log: capped }, single_view);
    let cap0 = rt_cap.frame_snapshot(0.0).snapshot;
    assert_eq!(painted_lines(&cap0), vec!["one", "two", "three"]);

    rt_cap.update(|s, tx| {
        s.log.push("four\n");
        tx.instant();
    });
    let cap1 = rt_cap.frame_snapshot(DT).snapshot;
    assert_eq!(rt_cap.state.log.stream_id(), stream_id);
    assert_eq!(rt_cap.state.log.evicted_lines(), 1);
    assert_eq!(painted_lines(&cap1), vec!["two", "three", "four"]);
    let evict_counts = rt_cap.frame_cache_counts();
    assert!(evict_counts.memo_hits >= 2, "expected memo hits for surviving evicted-log rows: {evict_counts:?}");
}

#[test]
fn clear_and_refill_in_single_update_paints_new_log() {
    let mut rt = make_runtime(SingleApp { log: AnsiLog::parse("alpha") }, single_view);
    let snap0 = rt.frame_snapshot(0.0).snapshot;
    assert_eq!(painted_lines(&snap0), vec!["alpha"]);

    // Same line count, row key ("l-0"), and line revision (1) after clear + refill.
    rt.update(|s, _| {
        s.log.clear();
        s.log.push("bravo");
    });
    assert_eq!(rt.state.log.row_key(0).as_deref(), Some("l-0"));
    assert_eq!(rt.state.log.line(0).unwrap().revision(), 1);
    let snap1 = rt.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&snap1), vec!["bravo"]);

    // Clear + refill with a larger line count also replaces the previous content.
    rt.update(|s, _| {
        s.log.clear();
        s.log.push("first\nsecond\n");
    });
    let snap2 = rt.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&snap2), vec!["first", "second"]);
}

#[test]
fn source_replacement_and_equal_structure_version_swap_paint_new_log() {
    let mut rt = make_runtime(SingleApp { log: AnsiLog::parse("alpha") }, single_view);
    assert_eq!(painted_lines(&rt.frame_snapshot(0.0).snapshot), vec!["alpha"]);

    rt.update(|s, _| s.log = AnsiLog::parse("bravo"));
    assert_eq!(painted_lines(&rt.frame_snapshot(DT).snapshot), vec!["bravo"]);

    // Swap two logs with identical non-zero structure_version and distinct evicted_lines counts.
    let mut log_a = AnsiLog::with_max_lines(2);
    log_a.push("a0\na1\na2\n");
    let mut log_b = AnsiLog::parse("b0\nb1\nb2\nb3\nb4\n");
    log_b.set_max_lines(Some(3));
    assert_eq!(log_a.structure_version(), 1);
    assert_eq!(log_b.structure_version(), 1);
    assert_eq!(log_a.evicted_lines(), 1);
    assert_eq!(log_b.evicted_lines(), 2);

    let mut rt_swap = make_runtime(PairApp { logs: [log_a, log_b], active: 0 }, pair_view);
    assert_eq!(painted_lines(&rt_swap.frame_snapshot(0.0).snapshot), vec!["a1", "a2"]);

    rt_swap.update(|s, tx| {
        s.active = 1;
        tx.instant();
    });
    assert_eq!(painted_lines(&rt_swap.frame_snapshot(DT).snapshot), vec!["b2", "b3", "b4"]);

    rt_swap.update(|s, tx| {
        s.active = 0;
        tx.instant();
    });
    assert_eq!(painted_lines(&rt_swap.frame_snapshot(DT).snapshot), vec!["a1", "a2"]);
}

#[test]
fn color_only_replacement_updates_painted_color() {
    let log_red = AnsiLog::parse("\x1b[31malpha\x1b[0m");
    let log_green = AnsiLog::parse("\x1b[32malpha\x1b[0m");
    assert_eq!(log_red.line(0).unwrap().text(), "alpha");
    assert_eq!(log_green.line(0).unwrap().text(), "alpha");
    assert_eq!(log_red.line(0).unwrap().revision(), 1);
    assert_eq!(log_green.line(0).unwrap().revision(), 1);
    assert_eq!(log_red.structure_version(), log_green.structure_version());

    let mut rt = make_runtime(SingleApp { log: log_red }, single_view);
    let snap0 = rt.frame_snapshot(0.0).snapshot;
    let c0 = text_run_color(&snap0, "alpha");
    assert!(color_close(c0, color_red()), "expected red text, got {c0:?}");

    rt.update(|s, _| s.log = log_green);
    let snap1 = rt.frame_snapshot(DT).snapshot;
    let c1 = text_run_color(&snap1, "alpha");
    assert!(color_close(c1, color_green()), "expected green text, got {c1:?}");
    assert!(!color_close(c0, c1));
}

#[test]
fn diverging_clones_and_clone_from_do_not_cross_talk() {
    let mut a = AnsiLog::parse("shared\n");
    let mut b = a.clone();
    a.push("red");
    b.push("sky");
    assert_ne!(a.stream_id(), b.stream_id());
    assert_eq!(a.line(1).unwrap().revision(), b.line(1).unwrap().revision());

    let mut rt = make_runtime(PairApp { logs: [a, b], active: 0 }, pair_view);
    assert_eq!(painted_lines(&rt.frame_snapshot(0.0).snapshot), vec!["shared", "red"]);

    rt.update(|s, _| s.active = 1);
    assert_eq!(painted_lines(&rt.frame_snapshot(DT).snapshot), vec!["shared", "sky"]);

    rt.update(|s, _| s.active = 0);
    assert_eq!(painted_lines(&rt.frame_snapshot(DT).snapshot), vec!["shared", "red"]);

    // clone_from mints a fresh stream_id distinct from both the previous destination and source.
    let template = AnsiLog::parse("shared\nmint");
    let template_id = template.stream_id();
    let prev_id = rt.state.logs[0].stream_id();
    rt.update(|s, _| s.logs[0].clone_from(&template));
    assert_ne!(rt.state.logs[0].stream_id(), prev_id);
    assert_ne!(rt.state.logs[0].stream_id(), template_id);
    assert_eq!(painted_lines(&rt.frame_snapshot(DT).snapshot), vec!["shared", "mint"]);
}

#[test]
fn versioned_line_highlights_update_across_stream_and_index_changes() {
    let hl_red = color_red().alpha(0.5);
    let hl_blue = color_blue().alpha(0.5);

    #[derive(Clone, Copy)]
    enum Mode {
        Prefix,
        Uniform(Color),
        FirstRow,
    }

    struct HlApp {
        logs: [AnsiLog; 2],
        active: usize,
        line_numbers: bool,
        first_line: Option<u64>,
        hl_ver: u64,
        mode: Mode,
    }

    fn hl_view(s: &HlApp, _: &mut Cx<HlApp>) -> El {
        let k = Kit::neutral(true);
        let red = color_red().alpha(0.5);
        let blue = color_blue().alpha(0.5);
        let mut view = LogView::new(|st: &HlApp| &st.logs[st.active])
            .palette(test_palette())
            .line_numbers(s.line_numbers)
            .line_highlights(move |st, i| match st.mode {
                Mode::Prefix => match st.logs[st.active].line(i).map(|l| l.text()) {
                    Some(t) if t.starts_with("red") => vec![TextHighlight::new(0..3, red)],
                    Some(t) if t.starts_with("sky") => vec![TextHighlight::new(0..3, blue)],
                    _ => Vec::new(),
                },
                Mode::Uniform(c) => vec![TextHighlight::new(0..3, c)],
                Mode::FirstRow if i == 0 => vec![TextHighlight::new(0..2, red)],
                Mode::FirstRow => Vec::new(),
            })
            .highlights_version(s.hl_ver)
            .height(200.0);
        if let Some(first) = s.first_line {
            view = view.first_line(first);
        }
        col().size(360.0, 240.0).child(view.build(s, &k).key("vlog"))
    }

    // 1. Clear + refill updates versioned highlights even when highlights_version is constant.
    let mut rt = make_runtime(
        HlApp {
            logs: [AnsiLog::parse("red0"), AnsiLog::new()],
            active: 0,
            line_numbers: false,
            first_line: None,
            hl_ver: 1,
            mode: Mode::Prefix,
        },
        hl_view,
    );
    assert_single_highlight(&rt.frame_snapshot(0.0).snapshot, "red0", hl_red);

    rt.update(|s, _| {
        s.logs[0].clear();
        s.logs[0].push("sky0");
    });
    assert_single_highlight(&rt.frame_snapshot(DT).snapshot, "sky0", hl_blue);

    // 2. Source replacement with identical text, revision, and highlights_version updates highlight.
    rt.update(|s, _| {
        s.logs[0] = AnsiLog::parse("same");
        s.mode = Mode::Uniform(hl_red);
    });
    assert_single_highlight(&rt.frame_snapshot(DT).snapshot, "same", hl_red);

    rt.update(|s, _| {
        s.logs[0] = AnsiLog::parse("same");
        s.mode = Mode::Uniform(hl_blue);
    });
    assert_single_highlight(&rt.frame_snapshot(DT).snapshot, "same", hl_blue);

    // 3. Diverging clones update highlights across a -> b -> a with constant highlights_version.
    let mut clone_a = AnsiLog::parse("shared\n");
    let mut clone_b = clone_a.clone();
    clone_a.push("red0");
    clone_b.push("sky0");
    rt.update(|s, _| {
        s.logs = [clone_a, clone_b];
        s.active = 0;
        s.mode = Mode::Prefix;
    });
    let sa = rt.frame_snapshot(DT).snapshot;
    assert!(line_highlight_rects(&sa, "shared").is_empty());
    assert_single_highlight(&sa, "red0", hl_red);

    rt.update(|s, _| s.active = 1);
    let sb = rt.frame_snapshot(DT).snapshot;
    assert!(line_highlight_rects(&sb, "shared").is_empty());
    assert_single_highlight(&sb, "sky0", hl_blue);

    rt.update(|s, _| s.active = 0);
    assert_single_highlight(&rt.frame_snapshot(DT).snapshot, "red0", hl_red);

    // 4. Changing first_line updates the gutter while highlights_version stays constant.
    rt.update(|s, _| {
        s.line_numbers = true;
        s.first_line = Some(10);
    });
    assert_eq!(gutter_labels(&rt.frame_snapshot(DT).snapshot), vec!["10", "11"]);

    rt.update(|s, _| s.first_line = Some(50));
    assert_eq!(gutter_labels(&rt.frame_snapshot(DT).snapshot), vec!["50", "51"]);

    // 5. Normal tail append reuses versioned-highlight row memos for existing prefix rows.
    let mut rt_append = make_runtime(
        HlApp {
            logs: [AnsiLog::parse("aa\nbb\n"), AnsiLog::new()],
            active: 0,
            line_numbers: false,
            first_line: None,
            hl_ver: 1,
            mode: Mode::FirstRow,
        },
        hl_view,
    );
    let app0 = rt_append.frame_snapshot(0.0).snapshot;
    assert_single_highlight(&app0, "aa", hl_red);
    assert!(line_highlight_rects(&app0, "bb").is_empty());

    rt_append.update(|s, _| s.logs[0].push("cc\n"));
    let app1 = rt_append.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&app1), vec!["aa", "bb", "cc"]);
    assert_single_highlight(&app1, "aa", hl_red);
    assert!(line_highlight_rects(&app1, "bb").is_empty());
    assert!(line_highlight_rects(&app1, "cc").is_empty());
    let app_counts = rt_append.frame_cache_counts();
    assert!(app_counts.memo_hits >= 2, "expected memo reuse on append: {app_counts:?}");

    // 6. Ring-buffer eviction shifts retained index i and re-evaluates line_highlights and gutter.
    let mut capped = AnsiLog::with_max_lines(2);
    capped.push("aa\nbb\n");
    let mut rt_evict = make_runtime(
        HlApp {
            logs: [capped, AnsiLog::new()],
            active: 0,
            line_numbers: true,
            first_line: Some(10),
            hl_ver: 1,
            mode: Mode::FirstRow,
        },
        hl_view,
    );
    let ev0 = rt_evict.frame_snapshot(0.0).snapshot;
    assert_eq!(gutter_labels(&ev0), vec!["10", "11"]);
    assert_single_highlight(&ev0, "aa", hl_red);
    assert!(line_highlight_rects(&ev0, "bb").is_empty());

    rt_evict.update(|s, tx| {
        s.logs[0].push("cc\n");
        tx.instant();
    });
    let ev1 = rt_evict.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&ev1), vec!["bb", "cc"]);
    assert_eq!(gutter_labels(&ev1), vec!["10", "11"]);
    assert_single_highlight(&ev1, "bb", hl_red);
    assert!(line_highlight_rects(&ev1, "cc").is_empty());

    // 7. Ring-buffer eviction also re-evaluates line_highlights with line numbers and first_line off,
    //    where display_idx is None and only the retained index i in the memo key changes.
    let mut capped_plain = AnsiLog::with_max_lines(2);
    capped_plain.push("aa\nbb\n");
    let mut rt_evict_plain = make_runtime(
        HlApp {
            logs: [capped_plain, AnsiLog::new()],
            active: 0,
            line_numbers: false,
            first_line: None,
            hl_ver: 1,
            mode: Mode::FirstRow,
        },
        hl_view,
    );
    let ep0 = rt_evict_plain.frame_snapshot(0.0).snapshot;
    assert!(gutter_labels(&ep0).is_empty());
    assert_single_highlight(&ep0, "aa", hl_red);
    assert!(line_highlight_rects(&ep0, "bb").is_empty());

    rt_evict_plain.update(|s, tx| {
        s.logs[0].push("cc\n");
        tx.instant();
    });
    let ep1 = rt_evict_plain.frame_snapshot(DT).snapshot;
    assert_eq!(painted_lines(&ep1), vec!["bb", "cc"]);
    assert!(gutter_labels(&ep1).is_empty());
    assert_single_highlight(&ep1, "bb", hl_red);
    assert!(line_highlight_rects(&ep1, "cc").is_empty());
}
