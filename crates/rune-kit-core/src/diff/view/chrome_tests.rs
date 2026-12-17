use std::cell::Cell;
use std::rc::Rc;

use rune::runtime::ElementInfo;
use rune::{Color, Cx, El, Env, Runtime, ScrollBars, col, row, text};

use crate::diff::{DiffState, DiffView, FileDiff, LineRef, Side};
use crate::{Kit, ScrollBarStyle};

struct App {
    diff: DiffState,
    custom_header: bool,
    header_height: Option<f32>,
    text_scale: f32,
    scroll_bar: bool,
    custom_bar_offset: Option<f32>,
    header_builds: Rc<Cell<usize>>,
    custom_bg: Color,
}

impl App {
    fn new(files: Vec<FileDiff>) -> Self {
        Self {
            diff: DiffState::new(files),
            custom_header: false,
            header_height: None,
            text_scale: 1.0,
            scroll_bar: false,
            custom_bar_offset: None,
            header_builds: Rc::new(Cell::new(0)),
            custom_bg: Color { r: 0.14, g: 0.18, b: 0.24, a: 1.0 },
        }
    }
}

fn view(s: &App, _: &mut Cx<App>) -> El {
    let mut k = Kit::neutral(true);
    if (s.text_scale - 1.0).abs() > f32::EPSILON {
        k = k.with_text_scale(s.text_scale);
    }
    let mut diff = DiffView::new(|a: &App| &a.diff, |a: &mut App| &mut a.diff);
    if let Some(h) = s.header_height {
        diff = diff.header_height(h);
    }
    if s.custom_header {
        let builds = s.header_builds.clone();
        let bg = s.custom_bg;
        diff = diff.file_header(move |a: &App, f, collapsed| {
            builds.set(builds.get() + 1);
            let path = a.diff.files()[f].path().to_owned();
            row()
                .key(format!("hdr-{f}"))
                .w_full()
                .h_full()
                .fill(bg)
                .px(8.0)
                .items_center()
                .role("button")
                .label(format!("Toggle {path}"))
                .expanded(!collapsed)
                .child(text(path).key("title"))
        });
    }
    if let Some(top) = s.custom_bar_offset {
        let style = ScrollBarStyle::neutral(true).always_visible().track_offset(top, 0.0);
        diff = diff.scroll_bar_styled(style);
    } else if s.scroll_bar {
        diff = diff.scroll_bar_styled(ScrollBarStyle::neutral(true).always_visible());
    }
    col().w_full().h_full().child(diff.build(s, &k))
}

fn settle(rt: &mut Runtime<App>) {
    for _ in 0..40 {
        rt.frame(1.0 / 60.0);
    }
}

fn mount(app: App, size: (f32, f32)) -> Runtime<App> {
    let mut rt = Runtime::new(app, view, size, Env::new(true, 1.0));
    rt.set_srgb_blend(false);
    rt.set_system_scroll_bars(ScrollBars::Always);
    rt.frame(0.0);
    settle(&mut rt);
    rt
}

fn find(rt: &Runtime<App>, end: &str) -> ElementInfo {
    find_opt(rt, end).unwrap_or_else(|| panic!("missing element ending in /{end}"))
}

fn find_opt(rt: &Runtime<App>, end: &str) -> Option<ElementInfo> {
    let suffix = format!("/{end}");
    rt.elements().into_iter().find(|e| e.path.ends_with(&suffix) && !e.exiting)
}

fn color_eq(a: Color, b: Color) -> bool {
    (a.r - b.r).abs() < 1e-3 && (a.g - b.g).abs() < 1e-3 && (a.b - b.b).abs() < 1e-3 && (a.a - b.a).abs() < 1e-3
}

fn tall_files() -> Vec<FileDiff> {
    let wide = "x".repeat(180);
    let old: String = (1..=35).map(|i| format!("let line_{i} = \"{wide}\";\n")).collect();
    let new = old.replace("let line_2 =", "let changed_2 =").replace("let line_30 =", "let changed_30 =");
    vec![
        FileDiff::from_texts("src/first.rs", &old, &new),
        FileDiff::from_texts("src/second.rs", "let a = 1;\n", "let a = 2;\n"),
    ]
}

fn multi_hunk_file() -> FileDiff {
    let old: String = (1..=60).map(|i| format!("let v{i} = {i};\n")).collect();
    let new = old
        .replace("let v2 = 2;", "let v2 = 200;")
        .replace("let v25 = 25;", "let v25 = 2500;")
        .replace("let v50 = 50;", "let v50 = 5000;");
    FileDiff::from_texts("src/hunks.rs", &old, &new)
}

#[test]
fn default_header_stays_44pt_with_builtin_fill_rules_sticky_and_track_offset() {
    let kit = Kit::neutral(true);
    let mut app = App::new(tall_files());
    app.scroll_bar = true;
    let mut rt = mount(app, (500.0, 260.0));

    let hdr = find(&rt, "df0");
    assert_eq!(hdr.role, "heading");
    assert!((hdr.rect[3] - 44.0).abs() < 0.5, "default header is 44 pt: {:?}", hdr.rect);
    assert!(color_eq(hdr.fill, kit.c.layer_01), "default header keeps header_bg fill: {:?}", hdr.fill);
    assert!((find(&rt, "df0/top").rect[3] - 1.0).abs() < 0.1);
    assert!((find(&rt, "df0/bottom").rect[3] - 1.0).abs() < 0.1);
    assert!(find_opt(&rt, "df0/inner/toggle").is_some());
    assert!((find(&rt, "df0.c1").rect[1] - 44.0).abs() < 0.5, "first line sits at y=44");

    let vt = find(&rt, "scroll-bar");
    assert!((vt.rect[1] - 46.0).abs() < 0.5, "vertical track offset is 44 + 2 inset: {:?}", vt.rect);

    for _ in 0..8 {
        rt.wheel(250.0, 140.0, -40.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    let sticky = find(&rt, "sticky");
    assert!((sticky.rect[3] - 44.0).abs() < 0.5, "sticky default header is 44 pt: {:?}", sticky.rect);
    assert!(color_eq(sticky.fill, kit.c.layer_01));
    assert!(find_opt(&rt, "sticky/top").is_some());
    assert!(find_opt(&rt, "sticky/bottom").is_some());

    // Default header still scales with Kit::with_text_scale when header_height is unset.
    rt.state.text_scale = 1.5;
    rt.invalidate();
    settle(&mut rt);
    assert!((find(&rt, "sticky").rect[3] - 66.0).abs() < 0.5);
    assert!((rt.state.diff.header_h() - 66.0).abs() < 0.01);
}

#[test]
fn custom_file_header_drops_band_fill_and_rules_and_honors_header_height() {
    let mut app = App::new(tall_files());
    app.custom_header = true;
    app.scroll_bar = true;
    let mut rt = mount(app, (500.0, 260.0));

    // Without explicit header_height, row stays 44 pt for backward compatibility,
    // but drops built-in fill and top/bottom 1 pt rules so the custom element gets all 44 pt.
    let hdr = find(&rt, "df0");
    assert_eq!(hdr.role, "heading");
    assert!((hdr.rect[3] - 44.0).abs() < 0.5, "unset header_height stays 44 pt: {:?}", hdr.rect);
    assert_eq!(hdr.fill.a, 0.0, "custom header wrapper has no forced header_bg fill");
    assert!(find_opt(&rt, "df0/top").is_none(), "no built-in top rule for custom header");
    assert!(find_opt(&rt, "df0/bottom").is_none(), "no built-in bottom rule for custom header");
    assert!((find(&rt, "df0/inner/hdr-0").rect[3] - 44.0).abs() < 0.5, "custom child owns full 44 pt");

    // With explicit header_height(33.0), row, inner, first line, track offset, sticky, and nav all agree.
    rt.state.header_height = Some(33.0);
    rt.invalidate();
    settle(&mut rt);

    let hdr = find(&rt, "df0");
    assert!((hdr.rect[3] - 33.0).abs() < 0.5, "custom header band follows 33 pt: {:?}", hdr.rect);
    assert_eq!(hdr.fill.a, 0.0);
    assert!(find_opt(&rt, "df0/top").is_none());
    assert!(find_opt(&rt, "df0/bottom").is_none());
    let inner = find(&rt, "df0/inner/hdr-0");
    assert!((inner.rect[1]).abs() < 0.5 && (inner.rect[3] - 33.0).abs() < 0.5, "custom child is exact 33 pt: {:?}", inner.rect);
    assert!(color_eq(inner.fill, rt.state.custom_bg));
    assert!((find(&rt, "df0.c1").rect[1] - 33.0).abs() < 0.5, "first line starts right under 33 pt header");
    assert!((find(&rt, "scroll-bar").rect[1] - 35.0).abs() < 0.5, "vertical track offset is 33 + 2 inset");
    assert!((rt.state.diff.header_h() - 33.0).abs() < 0.01);

    // Explicit header_height is preserved (not double-scaled) under Kit::with_text_scale.
    rt.state.text_scale = 1.5;
    rt.invalidate();
    settle(&mut rt);
    assert!((find(&rt, "df0").rect[3] - 33.0).abs() < 0.5);
    assert!((rt.state.diff.header_h() - 33.0).abs() < 0.01);
    rt.state.text_scale = 1.0;
    rt.invalidate();
    settle(&mut rt);

    // Horizontal scroll keeps the 33 pt custom header pinned to x = 0 spanning the viewport.
    rt.wheel_xy(250.0, 140.0, -200.0, 0.0);
    settle(&mut rt);
    let pinned = find(&rt, "df0");
    assert!(pinned.rect[0].abs() < 0.5 && (pinned.rect[2] - 500.0).abs() < 0.5, "pinned header: {:?}", pinned.rect);

    // Vertical scroll mounts a 33 pt sticky overlay without built-in fill or top/bottom rules.
    for _ in 0..8 {
        rt.wheel(250.0, 140.0, -40.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    let sticky = find(&rt, "sticky");
    assert!(sticky.rect[1].abs() < 0.5 && (sticky.rect[3] - 33.0).abs() < 0.5, "sticky 33 pt: {:?}", sticky.rect);
    assert_eq!(sticky.fill.a, 0.0);
    assert!(find_opt(&rt, "sticky/top").is_none());
    assert!(find_opt(&rt, "sticky/bottom").is_none());
    assert!((find(&rt, "sticky/inner/hdr-0").rect[3] - 33.0).abs() < 0.5);

    // Explicit ScrollBarStyle::track_offset still overrides header_height.
    rt.state.custom_bar_offset = Some(12.0);
    rt.invalidate();
    settle(&mut rt);
    assert!((find(&rt, "scroll-bar").rect[1] - 14.0).abs() < 0.5);
}

#[test]
fn zero_header_height_removes_band_sticky_overlay_track_offset_and_heading() {
    let files = vec![
        FileDiff::from_texts("src/a.rs", "let a = 1;\nlet b = 2;\n", "let a = 9;\nlet b = 2;\n"),
        FileDiff::from_texts("src/b.rs", "let c = 3;\n", "let c = 4;\n"),
    ];
    let mut app = App::new(files);
    app.custom_header = true;
    app.header_height = Some(0.0);
    app.scroll_bar = true;
    let builds = app.header_builds.clone();
    let rt = mount(app, (480.0, 220.0));

    assert_eq!(builds.get(), 0, "custom file_header callback is skipped when header_height is 0");
    assert!((find(&rt, "df0").rect[3]).abs() < 0.01, "df0 row has 0 height");
    assert!((find(&rt, "df0.o1").rect[1]).abs() < 0.5, "first code row starts at y=0");
    let a_last = find(&rt, "df0.c2");
    let b_first = find(&rt, "df1.o1");
    assert!(
        (b_first.rect[1] - (a_last.rect[1] + a_last.rect[3])).abs() < 0.5,
        "no gap between file 0 and file 1: a_last={:?} b_first={:?}",
        a_last.rect,
        b_first.rect
    );
    assert_eq!(rt.state.diff.sticky(), None);
    assert!(find_opt(&rt, "sticky").is_none());
    assert!(find_opt(&rt, "df0/top").is_none());
    assert!(find_opt(&rt, "df0/bottom").is_none());

    let tree = rt.accessibility_json();
    fn count_headings(v: &rune::rune_json::Value) -> usize {
        let own = usize::from(v.get("role").and_then(|r| r.as_str()) == Some("heading"));
        let kids = v.get("children").and_then(|c| c.as_array()).map_or(0, |a| a.iter().map(count_headings).sum());
        own + kids
    }
    assert_eq!(count_headings(&tree), 0, "zero-height hidden headers emit no empty heading nodes");

    // Scrolling a tall diff with header_height(0.0) never mounts a sticky overlay and starts track at inset.
    let mut tall = App::new(tall_files());
    tall.header_height = Some(0.0);
    tall.scroll_bar = true;
    let mut rt = mount(tall, (480.0, 220.0));
    assert!((find(&rt, "scroll-bar").rect[1] - 2.0).abs() < 0.5, "track offset is 0 + 2 inset");
    for _ in 0..8 {
        rt.wheel(240.0, 120.0, -40.0);
        rt.frame(1.0 / 60.0);
    }
    settle(&mut rt);
    assert_eq!(rt.state.diff.sticky(), None);
    assert!(find_opt(&rt, "sticky").is_none(), "no sticky overlay when header_height is 0");

    // Live toggle from 0.0 -> 33.0 -> None restores sticky overlay and track offset immediately.
    rt.state.header_height = Some(33.0);
    rt.invalidate();
    settle(&mut rt);
    assert!((find(&rt, "sticky").rect[3] - 33.0).abs() < 0.5);
    assert!((find(&rt, "scroll-bar").rect[1] - 35.0).abs() < 0.5);

    rt.state.header_height = None;
    rt.invalidate();
    settle(&mut rt);
    assert!((find(&rt, "sticky").rect[3] - 44.0).abs() < 0.5);
    assert!((find(&rt, "scroll-bar").rect[1] - 46.0).abs() < 0.5);
}

#[test]
fn header_height_sanitizes_non_finite_and_negative_values() {
    struct MinApp {
        diff: DiffState,
    }
    let st = MinApp { diff: DiffState::new(vec![FileDiff::from_texts("a.rs", "a\n", "b\n")]) };
    let k = Kit::neutral(true);

    let make = || DiffView::new(|a: &MinApp| &a.diff, |a: &mut MinApp| &mut a.diff);

    // Non-finite ignores update (keeps default None -> 44 pt, or prior valid override).
    let built = make().header_height(f32::NAN).build(&st, &k);
    drop(built);
    assert_eq!(st.diff.header_h(), 44.0);
    let built = make().header_height(f32::INFINITY).build(&st, &k);
    drop(built);
    assert_eq!(st.diff.header_h(), 44.0);
    let built = make().header_height(33.0).header_height(f32::NAN).header_height(f32::NEG_INFINITY).build(&st, &k);
    drop(built);
    assert_eq!(st.diff.header_h(), 33.0);

    // Negative and -0.0 clamp to +0.0.
    let built = make().header_height(-12.0).build(&st, &k);
    drop(built);
    assert_eq!(st.diff.header_h(), 0.0);
    assert!(!st.diff.header_h().is_sign_negative());
    let built = make().header_height(-0.0).build(&st, &k);
    drop(built);
    assert_eq!(st.diff.header_h(), 0.0);
    assert!(!st.diff.header_h().is_sign_negative());

    // Built-in header with positive custom height keeps built-in chrome at that height.
    let mut app = App::new(vec![FileDiff::from_texts("a.rs", "a\n", "b\n")]);
    app.header_height = Some(36.0);
    let rt = mount(app, (400.0, 200.0));
    let hdr = find(&rt, "df0");
    assert!((hdr.rect[3] - 36.0).abs() < 0.5);
    assert!(color_eq(hdr.fill, k.c.layer_01));
    assert!(find_opt(&rt, "df0/top").is_some());
    assert!(find_opt(&rt, "df0/bottom").is_some());
    assert!(find_opt(&rt, "df0/inner/toggle").is_some());
}

#[test]
fn nav_estimates_and_scroll_to_line_clearance_follow_header_height() {
    // Verify row_from estimate across Row::File(0) for default (44), custom (33), and 0.
    let files = vec![
        FileDiff::from_texts("a.rs", "a\n", "b\n"),
        FileDiff::from_texts("b.rs", "c\n", "d\n"),
    ];
    let st = DiffState::new(files);
    // Rows: 0=df0, 1=o1, 2=n1, 3=df1, 4=o1, 5=n1
    assert_eq!(st.row_from(0, 40.0), Some(0), "default 44 pt header spans y=40");
    assert_eq!(st.row_from(0, 44.0), Some(1));

    st.set_header_height(Some(33.0));
    assert_eq!(st.row_from(0, 32.0), Some(0), "33 pt header spans y=32");
    assert_eq!(st.row_from(0, 33.0), Some(1));

    st.set_header_height(Some(0.0));
    assert_eq!(st.row_from(0, 0.0), Some(1), "0 pt header consumes zero distance");
    assert_eq!(st.row_from(2, 20.0), Some(4), "crossing df1 (row 3) at 0 pt lands directly on file 1 row 4");
    assert_eq!(st.row_from(4, -20.0), Some(2), "dragging upward across 0 pt df1 lands on file 0 last row");

    // Verify scroll_to_line places target line right below the configured header height.
    let line_y_for_header = |h: Option<f32>| -> f32 {
        let mut app = App::new(vec![multi_hunk_file()]);
        app.custom_header = true;
        app.header_height = h;
        let mut rt = mount(app, (500.0, 260.0));
        rt.update(|s, tx| {
            s.diff.scroll_to_line(0, LineRef::new(Side::New, 25), tx);
        });
        settle(&mut rt);
        find(&rt, "df0.n25").rect[1]
    };

    // With 20 pt line height, 44 pt header needs 3 lines above (60 pt), 33 pt needs 2 lines (40 pt),
    // 16 pt needs 1 line (20 pt), and 0 pt puts the target line at the very top (0 pt).
    let y_default = line_y_for_header(None);
    let y_33 = line_y_for_header(Some(33.0));
    let y_16 = line_y_for_header(Some(16.0));
    let y_0 = line_y_for_header(Some(0.0));

    assert!((y_default - 60.0).abs() < 1.0, "44 pt header clears 3×20=60 pt, got {y_default}");
    assert!((y_33 - 40.0).abs() < 1.0, "33 pt header clears 2×20=40 pt, got {y_33}");
    assert!((y_16 - 20.0).abs() < 1.0, "16 pt header clears 1×20=20 pt, got {y_16}");
    assert!(y_0.abs() < 1.0, "0 pt header scrolls target to top (y=0), got {y_0}");
}