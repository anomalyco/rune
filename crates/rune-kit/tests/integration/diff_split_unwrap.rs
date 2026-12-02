//! Unwrapped lines in split mode (`DiffMode::Split` + `set_wrap(false)`): single-line row
//! heights, locked row-for-row vertical alignment, synchronized horizontal scrolling with sticky
//! gutters and divider, clipping, selection/copy after scrolling, virtual rows, annotations,
//! single-column added/deleted files, and clean wrap/mode toggling.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use rune::runtime::ElementInfo;
use rune::{Cx, El, Env, Key, KeyEvent, Mods, Runtime, ScrollBars, TextStyle, col, el};
use rune_kit::Kit;
use rune_kit::diff::{Annotation, DiffMode, DiffState, DiffView, FileDiff, LineRange, LineRef, Side};

use crate::support::{find_key, tick};

struct App {
    diff: DiffState,
    scroll_bar: bool,
    code_font: Option<TextStyle>,
    runs: Arc<AtomicUsize>,
}

impl App {
    fn new(diff: DiffState, scroll_bar: bool) -> Self {
        Self { diff, scroll_bar, code_font: None, runs: Arc::new(AtomicUsize::new(0)) }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    s.runs.fetch_add(1, Ordering::Relaxed);
    let k = Kit::neutral(true);
    let mut diff = DiffView::new(|s: &App| &s.diff, |s: &mut App| &mut s.diff)
        .key("diff")
        .annotation(|_: &App, a: &Annotation| el().key(format!("note-{}", a.id)).w_full().h(48.0));
    if s.scroll_bar {
        diff = diff.scroll_bar(true);
    }
    if let Some(font) = s.code_font {
        diff = diff.code_font(font);
    }
    col().w_full().h_full().child(diff.build(s, &k))
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..90 {
        tick(rt);
    }
}

fn mount(diff: DiffState, size: (f32, f32), scroll_bar: bool) -> Runtime<App> {
    let mut rt = Runtime::new(App::new(diff, scroll_bar), view, size, Env::new(true, 2.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn find(rt: &Runtime<App>, end: &str) -> ElementInfo {
    let suffix = format!("/{end}");
    rt.elements()
        .into_iter()
        .find(|e| e.path.ends_with(&suffix) && !e.exiting)
        .unwrap_or_else(|| panic!("missing element ending with {suffix}"))
}

fn diff_rows(rt: &Runtime<App>) -> Vec<ElementInfo> {
    rt.elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("df")) && !e.exiting)
        .collect()
}

#[test]
fn split_unwrapped_keeps_single_line_height_aligns_panes_and_reaches_horizontal_end() {
    let long = "a line too wide for a split column ".repeat(5);
    let mut s = DiffState::new(vec![FileDiff::from_texts("wide.txt", &long, &format!("{long}!"))]);
    s.set_mode(DiffMode::Split);
    s.set_wrap(false);

    let mut rt = mount(s, (400.0, 300.0), true);
    rt.set_system_scroll_bars(ScrollBars::Always);
    settle(&mut rt);

    let row = find(&rt, "df0.o1");
    let old_half = find(&rt, "df0.o1/old");
    let divider = find(&rt, "df0.o1/divider");
    let new_half = find(&rt, "df0.o1/new");
    let old_text = find(&rt, "df0.o1/old/code/text");
    let new_text = find(&rt, "df0.o1/new/code/text");
    let old_num = find(&rt, "df0.o1/old/n");
    let new_num = find(&rt, "df0.o1/new/n");
    let header = find(&rt, "df0");

    // Unwrapped text stays one line tall (20 pt) instead of wrapping into multiple lines
    // (row height is 20 pt + 18 pt "No newline at end of file" footer because `long` has no `\n`).
    assert_eq!(row.rect[3], 38.0, "unwrapped split row has single-line text + eof note: {:?}", row.rect);
    assert_eq!(old_half.rect[3], 38.0);
    assert_eq!(new_half.rect[3], 38.0);
    assert_eq!(old_half.rect[1], new_half.rect[1], "left and right halves vertically aligned");
    assert_eq!(old_text.rect[3], 20.0, "old text does not wrap: {:?}", old_text.rect);
    assert_eq!(new_text.rect[3], 20.0, "new text does not wrap: {:?}", new_text.rect);
    assert!(new_text.rect[2] > 400.0, "long line keeps its full unwrapped width: {:?}", new_text.rect);

    // Both panes sit side by side inside the 400 pt viewport, separated by the 1 pt divider.
    assert!(old_half.rect[0].abs() < 0.5 && (old_half.rect[0] + old_half.rect[2] - divider.rect[0]).abs() < 0.5);
    assert!((divider.rect[2] - 1.0).abs() < 0.5);
    assert!((divider.rect[0] + divider.rect[2] - new_half.rect[0]).abs() < 0.5);
    assert!((new_half.rect[0] + new_half.rect[2] - 400.0).abs() < 0.5, "new half ends at viewport right: {:?}", new_half.rect);

    let old_x0 = old_text.rect[0];
    let new_x0 = new_text.rect[0];
    let old_num_x0 = old_num.rect[0];
    let new_num_x0 = new_num.rect[0];
    let div_x0 = divider.rect[0];

    // Scroll horizontally right: both sides shift by the exact same delta, while gutters, divider,
    // and header stay pinned in place with zero view commits.
    rt.check_live_only(false);
    let runs_before = rt.state.runs.load(Ordering::Relaxed);
    rt.wheel_xy(200.0, 100.0, -240.0, 0.0);
    settle(&mut rt);

    let old_text_mid = find(&rt, "df0.o1/old/code/text");
    let new_text_mid = find(&rt, "df0.o1/new/code/text");
    let old_dx = old_x0 - old_text_mid.rect[0];
    let new_dx = new_x0 - new_text_mid.rect[0];
    assert!(old_dx > 100.0, "old text scrolled horizontally: {old_dx}");
    assert!((old_dx - new_dx).abs() < 0.5, "both sides scroll identically: old={old_dx} new={new_dx}");
    assert!((find(&rt, "df0.o1/old/n").rect[0] - old_num_x0).abs() < 0.5, "old gutter stays pinned");
    assert!((find(&rt, "df0.o1/new/n").rect[0] - new_num_x0).abs() < 0.5, "new gutter stays pinned");
    assert!((find(&rt, "df0.o1/divider").rect[0] - div_x0).abs() < 0.5, "divider stays pinned");
    assert!(find(&rt, "df0").rect[0].abs() < 0.5 && (find(&rt, "df0").rect[2] - header.rect[2]).abs() < 0.5, "header stays pinned");
    assert_eq!(rt.state.runs.load(Ordering::Relaxed), runs_before, "horizontal scroll runs zero view commits");

    // Scroll all the way to the right end: the end of the long line (trailing "!") enters the pane.
    for _ in 0..20 {
        rt.wheel_xy(200.0, 100.0, -400.0, 0.0);
        settle(&mut rt);
    }
    let new_text_end = find(&rt, "df0.o1/new/code/text");
    let new_code_end = find(&rt, "df0.o1/new/code");
    let text_right = new_text_end.rect[0] + new_text_end.rect[2];
    let pane_right = new_code_end.rect[0] + new_code_end.rect[2];
    assert!(
        text_right <= pane_right + 1.0 && text_right >= new_code_end.rect[0],
        "trailing end of long line is reachable inside right pane: text={:?} pane={:?}",
        new_text_end.rect,
        new_code_end.rect,
    );
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn split_unwrapped_toggles_wrap_and_resizes_cleanly() {
    let long = "token_alpha.token_beta(token_gamma, token_delta) ".repeat(6);
    let mut s = DiffState::new(vec![FileDiff::from_texts("toggle.rs", &format!("{long}\n"), &format!("{long}// end\n"))]);
    s.set_mode(DiffMode::Split);
    s.set_wrap(false);

    let mut rt = mount(s, (420.0, 320.0), true);
    rt.set_system_scroll_bars(ScrollBars::Always);
    settle(&mut rt);

    assert_eq!(find(&rt, "df0.o1").rect[3], 20.0, "unwrapped split starts at 20 pt");
    assert!(find_key(&rt, "scroll-bar-x").is_some(), "unwrapped split mounts horizontal bar");

    // Scroll horizontally, then resize the viewport: panes and divider track the new width on the resize frame.
    rt.wheel_xy(200.0, 100.0, -180.0, 0.0);
    settle(&mut rt);
    for w in [640.0, 360.0, 420.0] {
        rt.set_viewport((w, 320.0), 2.0);
        rt.frame(0.0);
        let row = find(&rt, "df0.o1");
        let div = find(&rt, "df0.o1/divider");
        let new_half = find(&rt, "df0.o1/new");
        assert!(row.rect[0].abs() < 0.5 && (row.rect[2] - w).abs() < 0.5, "row tracks resize to {w}: {:?}", row.rect);
        assert!((div.rect[0] - (w - 1.0) / 2.0).abs() < 1.0, "divider stays centred at {w}: {:?}", div.rect);
        assert!((new_half.rect[0] + new_half.rect[2] - w).abs() < 0.5, "new half fills to {w}: {:?}", new_half.rect);
    }

    // Unwrapped split lines omit wrap-only U+200B break opportunities; wrapped lines insert them.
    assert!(
        !find(&rt, "df0.o1/old/code/text").text.unwrap_or_default().contains('\u{200B}'),
        "unwrapped split must not insert wrap-only zero-width spaces",
    );

    // Dragging the horizontal scroll bar thumb shifts both panes with zero view commits.
    rt.check_live_only(false);
    let runs_before = rt.state.runs.load(Ordering::Relaxed);
    let old_before = find(&rt, "df0.o1/old/code/text").rect[0];
    let new_before = find(&rt, "df0.o1/new/code/text").rect[0];
    let thumb = find(&rt, "scroll-bar-x/thumb-slot/thumb").rect;
    let (tx, ty) = (thumb[0] + thumb[2] / 2.0, thumb[1] + thumb[3] / 2.0);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_move(tx + 80.0, ty);
    tick(&mut rt);
    rt.pointer_up(tx + 80.0, ty);
    settle(&mut rt);
    let old_delta = old_before - find(&rt, "df0.o1/old/code/text").rect[0];
    let new_delta = new_before - find(&rt, "df0.o1/new/code/text").rect[0];
    assert!(old_delta > 50.0, "dragging scroll-bar-x thumb scrolls split panes: {old_delta}");
    assert!((old_delta - new_delta).abs() < 0.5, "thumb drag keeps both panes synchronized");
    assert_eq!(rt.state.runs.load(Ordering::Relaxed), runs_before, "horizontal thumb drag runs zero view commits");

    // Enabling wrap switches split to wrapped multi-line rows and drops the horizontal bar.
    rt.update(|s, _| s.diff.set_wrap(true));
    settle(&mut rt);
    let wrapped_row = find(&rt, "df0.o1");
    let wrapped_old = find(&rt, "df0.o1/old");
    let wrapped_new = find(&rt, "df0.o1/new");
    assert!(wrapped_row.rect[3] >= 60.0, "wrapped split grows vertically: {:?}", wrapped_row.rect);
    assert_eq!(wrapped_old.rect[1], wrapped_new.rect[1]);
    assert_eq!(wrapped_old.rect[3], wrapped_new.rect[3], "wrapped halves stay matched in height");
    assert!(find_key(&rt, "scroll-bar-x").is_none(), "wrapped split has no horizontal bar");

    // Disabling wrap returns to 20 pt single-line rows and restores horizontal scrolling.
    rt.update(|s, _| s.diff.set_wrap(false));
    settle(&mut rt);
    assert_eq!(find(&rt, "df0.o1").rect[3], 20.0, "unwrapping split restores 20 pt height");
    assert!(find_key(&rt, "scroll-bar-x").is_some(), "unwrapping split restores horizontal bar");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn split_unwrapped_preserves_virtual_rows_alignment_and_scroll_x_across_vertical_scroll() {
    let pad = "a".repeat(120);
    let old: String = (1..=300)
        .map(|i| format!("let line_{i:03} = \"{pad}_OLD_{i:03}\";\n"))
        .collect();
    let new: String = (1..=300)
        .map(|i| {
            if i % 5 == 0 {
                format!("let line_{i:03} = \"{pad}_NEW_{i:03}\";\nlet extra_{i:03} = \"{pad}_ADD_{i:03}\";\n")
            } else {
                format!("let line_{i:03} = \"{pad}_OLD_{i:03}\";\n")
            }
        })
        .collect();
    let mut s = DiffState::new(vec![FileDiff::from_texts("big.rs", &old, &new)]);
    s.set_mode(DiffMode::Split);
    s.set_wrap(false);

    let mut rt = mount(s, (500.0, 300.0), false);
    assert!(diff_rows(&rt).len() < 120, "virtual_rows builds only visible window, got {}", diff_rows(&rt).len());

    // Scroll horizontally first.
    let before_x = find(&rt, "df0.c2/old/code/text").rect[0];
    rt.wheel_xy(250.0, 150.0, -300.0, 0.0);
    settle(&mut rt);
    let scrolled_x = find(&rt, "df0.c2/old/code/text").rect[0];
    let shift = before_x - scrolled_x;
    assert!(shift > 150.0, "horizontal scroll shifted code: {shift}");

    // Now scroll vertically down so completely new virtual rows realize: they must immediately
    // inherit the active horizontal shift and keep exact row-for-row alignment.
    for _ in 0..8 {
        rt.wheel(250.0, 150.0, -400.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert!(diff_rows(&rt).len() < 160, "virtual_rows stays bounded after vertical scroll");

    let mut checked = 0usize;
    for r in diff_rows(&rt) {
        let Some(k) = r.key.as_deref() else { continue };
        if !k.contains(".o") && !k.contains(".c") {
            continue;
        }
        let old_half = find(&rt, &format!("{k}/old"));
        let new_half = find(&rt, &format!("{k}/new"));
        assert_eq!(old_half.rect[1], new_half.rect[1], "row {k} top misaligned");
        assert_eq!(old_half.rect[3], new_half.rect[3], "row {k} height misaligned");
        assert_eq!(old_half.rect[3], 20.0, "row {k} wrapped unexpectedly");
        let old_t = find(&rt, &format!("{k}/old/code/text"));
        assert!(
            (old_t.rect[0] - scrolled_x).abs() < 1.0,
            "newly realized row {k} must inherit horizontal scroll: got {} expected {scrolled_x}",
            old_t.rect[0],
        );
        checked += 1;
    }
    assert!(checked >= 5, "verified multiple newly realized rows: {checked}");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn split_unwrapped_selects_copies_and_pins_annotations_and_single_column_files() {
    let prefix = "let padding_prefix_for_side_by_side_scroll = ";
    let old = format!("fn f() {{\n\t{prefix}\"OLD_MARK\";\n}}\n");
    let new = format!("fn f() {{\n\t{prefix}\"NEW_MARK\";\n}}\n");
    let added = format!("const ADDED_LINE: &str = \"{}\";\n", "z".repeat(120));

    let mut s = DiffState::new(vec![
        FileDiff::from_texts("pair.rs", &old, &new),
        FileDiff::from_texts("added.rs", "", &added),
    ]);
    s.set_mode(DiffMode::Split);
    s.set_wrap(false);
    s.set_annotations(vec![
        Annotation::new(0, LineRef::new(Side::Old, 2), "a_old"),
        Annotation::new(0, LineRef::new(Side::New, 2), "a_new"),
    ]);

    let mut rt = mount(s, (460.0, 420.0), false);
    let clipboard = rune::clipboard::memory();
    rt.use_clipboard(&clipboard);

    // Single-column added file spans the full viewport width and keeps single-line height.
    let added_row = find(&rt, "df1.n1");
    let added_new = find(&rt, "df1.n1/new");
    let added_text_x0 = find(&rt, "df1.n1/new/code/text").rect[0];
    assert_eq!(added_row.rect[3], 20.0);
    assert!((added_new.rect[2] - 460.0).abs() < 0.5, "single-column added file spans viewport: {:?}", added_new.rect);

    // Scroll horizontally so the tail ("OLD_MARK" / "NEW_MARK") sits inside each split half.
    for _ in 0..2 {
        rt.wheel_xy(200.0, 80.0, -160.0, 0.0);
        settle(&mut rt);
    }

    // Both annotations stay pinned in their respective halves (never scrolled off-screen).
    let a_old = find(&rt, "note-a_old").rect;
    let a_new = find(&rt, "note-a_new").rect;
    assert!(a_old[0] >= -0.5 && a_old[0] + a_old[2] <= 231.0, "old annotation stays in left half: {a_old:?}");
    assert!(a_new[0] >= 229.0 && a_new[0] + a_new[2] <= 460.5, "new annotation stays in right half: {a_new:?}");

    // Single-column file also scrolled horizontally while its gutter stayed at x = 0.
    let added_text_x1 = find(&rt, "df1.n1/new/code/text").rect[0];
    assert!(added_text_x1 < added_text_x0 - 100.0, "single-column added file scrolls horizontally");
    assert!(find(&rt, "df1.n1/new/bar").rect[0].abs() < 0.5, "single-column gutter stays pinned");

    // Drag-select visible scrolled text in the old half, then the new half: each copies only its own side.
    let copy_key = KeyEvent { key: Key::Command('c'), mods: Mods { cmd: true, ..Mods::default() } };
    for (pane_key, expected_sub, forbidden_sub) in [
        ("df0.o2/line/old/code", "OLD_MARK", "NEW_MARK"),
        ("df0.o2/line/new/code", "NEW_MARK", "OLD_MARK"),
    ] {
        let pane = find(&rt, pane_key).rect;
        let y = pane[1] + 10.0;
        let x0 = pane[0] + 6.0;
        let x1 = pane[0] + pane[2] - 4.0;
        rt.pointer_move(x0, y);
        tick(&mut rt);
        rt.pointer_down(x0, y);
        tick(&mut rt);
        for step in 1..=8 {
            rt.pointer_move(x0 + (x1 - x0) * (step as f32 / 8.0), y);
            tick(&mut rt);
        }
        rt.pointer_up(x1, y);
        tick(&mut rt);
        rt.key(copy_key.clone());
        tick(&mut rt);
        let got = clipboard.text().map(|z| z.to_string()).unwrap_or_default();
        assert!(got.contains(expected_sub), "{pane_key}: expected {expected_sub:?} in {got:?}");
        assert!(!got.contains(forbidden_sub), "{pane_key}: leaked other side {forbidden_sub:?} in {got:?}");
    }

    // Clicking a pinned gutter line number after horizontal scroll selects that side's line cleanly.
    let old_num = find(&rt, "df0.o2/line/old/n").rect;
    let (gx, gy) = (old_num[0] + old_num[2] / 2.0, old_num[1] + 10.0);
    rt.pointer_move(gx, gy);
    tick(&mut rt);
    rt.pointer_down(gx, gy);
    rt.pointer_up(gx, gy);
    tick(&mut rt);
    assert_eq!(rt.state.diff.selection(), Some(LineRange::line(0, LineRef::new(Side::Old, 2))));
    assert!(rt.selected_text().is_none(), "clicking stuck gutter does not select scrolled code underneath");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn split_unwrapped_reaches_trailing_end_with_wide_font_metrics_proportional_and_cjk() {
    let k = Kit::neutral(true);
    let tracked_mono = TextStyle { size: 13.0, line_height: 20.0, tracking: 3.0, ..k.ty.mono };
    let proportional = TextStyle { size: 13.0, line_height: 20.0, ..k.ty.ui };

    let cases: [(&str, String, Option<TextStyle>); 3] = [
        ("tracked mono (wider than 0.6em)", "a line too wide for a split column ".repeat(5) + "!", Some(tracked_mono)),
        ("proportional wide glyphs", "W".repeat(120) + "!", Some(proportional)),
        ("wide CJK characters", "日本語の長いコード行を確認します".repeat(8) + "!", None),
    ];

    for (label, long, code_font) in cases {
        let mut s = DiffState::new(vec![FileDiff::from_texts("wide.txt", "short\n", &format!("{long}\n"))]);
        s.set_mode(DiffMode::Split);
        s.set_wrap(false);

        let mut app = App::new(s, true);
        app.code_font = code_font;
        let mut rt = Runtime::new(app, view, (400.0, 300.0), Env::new(true, 2.0));
        rt.set_paint_keep_strict(true);
        rt.set_system_scroll_bars(ScrollBars::Always);
        rt.frame(0.0);
        settle(&mut rt);

        for _ in 0..30 {
            rt.wheel_xy(200.0, 100.0, -400.0, 0.0);
            settle(&mut rt);
        }
        let new_text = find(&rt, "df0.o1/new/code/text");
        let new_pane = find(&rt, "df0.o1/new/code");
        let text_right = new_text.rect[0] + new_text.rect[2];
        let pane_right = new_pane.rect[0] + new_pane.rect[2];
        assert!(
            text_right <= pane_right + 1.0 && text_right >= new_pane.rect[0],
            "{label}: trailing end reachable inside right pane: text={:?} pane={:?}",
            new_text.rect,
            new_pane.rect,
        );
        assert_eq!(rt.paint_keep_mismatches(), 0, "{label}: zero paint_keep mismatches");
    }
}
