//! A resize with nothing else changed lays the last tree out again without running the view;
//! anything the view reads that the resize moves still runs it.
use super::*;
use crate::{TextEdit, TextStyle, memo, row, text, text_input};
use std::cell::Cell;

mod live;
mod text_epoch;

thread_local! {
    static VIEWS: Cell<u32> = const { Cell::new(0) };
    static MEMOS: Cell<u32> = const { Cell::new(0) };
}

fn ran() { VIEWS.set(VIEWS.get() + 1); }

/// How many times `f` ran a view.
fn views(f: impl FnOnce()) -> u32 {
    let before = VIEWS.get();
    f();
    VIEWS.get() - before
}

fn resize<S>(rt: &mut Runtime<S>, width: f32, scale: f32) -> u32 {
    views(|| {
        rt.set_viewport((width, 600.0), scale);
        rt.frame(1.0 / 120.0);
    })
}

fn paragraphs(n: &u32, _: &mut Cx<u32>) -> El {
    ran();
    let para = "Paragraph text long enough to wrap over several lines as the window narrows.";
    col().w_full().children((0..3 + *n).map(|i| text(format!("{i}. {para}")).w_full().wrap().key(format!("t{i}"))))
        .child(memo("tail", 0, || {
            MEMOS.set(MEMOS.get() + 1);
            text("tail").key("tail")
        }))
}

fn node<'a, S>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap()
}

fn content<S>(rt: &Runtime<S>, key: &str) -> String {
    node(rt, key).text().unwrap().content.to_string()
}

/// Every node's path, layout rect and text line count.
fn layout<S>(rt: &Runtime<S>) -> Vec<(String, [f32; 4], usize)> {
    rt.tree.nodes.iter().enumerate().map(|(i, n)| (n.path.to_string(), rt.core().node_target(i), n.text_layout().and_then(crate::text::TextLayout::single).map_or(0, |l| l.len()))).collect()
}

#[test]
fn a_resize_alone_lays_the_tree_out_again_without_the_view_as_a_full_commit_would() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    let mut full = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    full.frame(0.0);
    for w in [600.0, 420.0, 300.0, 520.0] {
        assert_eq!(resize(&mut rt, w, 2.0), 0, "at {w}");
        full.invalidate();
        assert_eq!(resize(&mut full, w, 2.0), 1);
        assert_eq!(layout(&rt), layout(&full), "at {w}");
        if w == 300.0 { assert!(node(&rt, "t0").text_layout().and_then(crate::text::TextLayout::single).unwrap().len() > 1, "the narrow window wrapped the text"); }
    }
}

/// A resize lays out into the node buffer the last commit let go of, as a flatten does.
#[test]
fn a_resize_reuses_the_last_commits_node_buffer() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    // The first commit let go of an empty buffer.
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    for w in [600.0, 420.0, 300.0] {
        let (spare, last) = (rt.tree.spare_nodes.as_ptr(), rt.tree.nodes.as_ptr());
        assert!(rt.tree.spare_nodes.capacity() >= rt.tree.nodes.len());
        assert_eq!(resize(&mut rt, w, 2.0), 0, "at {w}");
        assert_eq!(rt.tree.nodes.as_ptr(), spare, "at {w}");
        assert_eq!(rt.tree.spare_nodes.as_ptr(), last, "at {w}");
    }
}

#[test]
fn a_resize_keeps_the_memos_the_view_built() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(resize(&mut rt, 600.0, 2.0), 0);
    let memos = MEMOS.get();
    rt.invalidate();
    assert_eq!(resize(&mut rt, 500.0, 2.0), 1);
    assert_eq!(MEMOS.get(), memos, "the memo built before the resize is still cached");
}

#[test]
fn a_resize_with_a_state_change_runs_the_view() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|n, _| *n = 1);
    assert_eq!(resize(&mut rt, 600.0, 2.0), 1);
    assert_eq!(content(&rt, "t3").get(..2), Some("3."));
}

/// A view can read the scale (`Cx::env`), and text lays out at it.
#[test]
fn a_new_scale_runs_the_view() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_eq!(resize(&mut rt, 700.0, 1.0), 1);
    assert_eq!(resize(&mut rt, 600.0, 1.0), 0, "and the next resize at that scale doesn't");
}

/// Theme colours resolve per blend mode, so a resize in the frame the mode switched runs the view.
#[test]
fn a_new_blend_mode_runs_the_view() {
    let mut rt = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.set_srgb_blend(!rt.srgb_blend());
    assert_eq!(resize(&mut rt, 600.0, 2.0), 1);
    assert_eq!(resize(&mut rt, 500.0, 2.0), 0, "and the next resize in that mode doesn't");
}

/// A node still showing its exit has left the layout tree, so the tree can't be laid out again.
#[test]
fn a_resize_during_an_exit_runs_the_view_and_the_exit_carries_on() {
    let mut rt = Runtime::new(1, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.update(|n, _| *n = 0);
    rt.frame(1.0 / 120.0);
    let leaving = node(&rt, "t3").id;
    assert!(rt.is_exiting(leaving));
    assert_eq!(resize(&mut rt, 600.0, 2.0), 1);
    assert!(rt.is_exiting(leaving));
}

/// A transcript of rows that wrap, built by index in a scroll view.
fn transcript(sticky: &bool, _: &mut Cx<bool>) -> El {
    ran();
    let rows = col().key("rows").w_full().px(8.0).growth(crate::el::GrowthSpec::default()).virtual_rows(
        300, 40.0,
        |_: &bool, i| std::borrow::Cow::Owned(format!("m{i}")),
        |_: &bool, i| text(format!("{i}. {}", "Words that wrap over more lines as the window narrows. ".repeat(1 + i % 4))).w_full().wrap(),
    );
    col().w_full().h_full().child(col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(crate::ScrollSpec { stick_bottom: *sticky }).child(rows))
}

/// Resizes by the full path: the view runs, as it did before resizes reused the tree.
fn full_resize<S>(rt: &mut Runtime<S>, size: (f32, f32)) -> u32 {
    rt.commit.set_reuse_scale(f32::NAN);
    views(|| {
        rt.set_viewport(size, 2.0);
        rt.frame(1.0 / 120.0);
    })
}

/// What shows of each element in the window, by path. A virtual list's extent counts rows it
/// hasn't mounted at their estimates, so it isn't something that shows.
fn shown<S>(rt: &Runtime<S>) -> Vec<(String, [i32; 4])> {
    let mut shown: Vec<_> = rt.elements().into_iter().filter(|e| e.visible[2] > 0.0 && e.visible[3] > 0.0 && !e.virtual_extent)
        .map(|e| (e.path, e.rect.map(|x| (x * 100.0).round() as i32))).collect();
    shown.sort();
    shown
}

fn scrolled_transcript(sticky: bool) -> Runtime<bool> {
    let mut rt = Runtime::new(sticky, transcript, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    for _ in 0..8 { rt.frame(1.0 / 120.0); }
    if !sticky {
        rt.wheel(300.0, 300.0, -3000.0);
        for _ in 0..30 { rt.frame(1.0 / 120.0); }
    }
    rt
}

/// A virtual list keeps the rows it mounted: they lay out again at the new width, and the
/// reader stays on the row they were reading, as when the view runs.
#[test]
fn a_resize_lays_a_virtual_lists_mounted_rows_out_again_without_the_view() {
    for sticky in [false, true] {
        let mut rt = scrolled_transcript(sticky);
        let mut full = scrolled_transcript(sticky);
        assert_eq!(shown(&rt), shown(&full));
        let range = rt.commit.virtuals["#0/scroll/rows"].range.clone();
        let mut fast = 0;
        for w in (1..=40).map(|k| 700.0 - 5.0 * k as f32) {
            fast += u32::from(resize(&mut rt, w, 2.0) == 0);
            assert_eq!(full_resize(&mut full, (w, 600.0)), 1);
            assert_eq!(shown(&rt), shown(&full), "at {w}, sticky {sticky}");
        }
        assert!(fast >= 30, "{fast} of 40 steps skipped the view (sticky {sticky})");
        assert!(rt.commit.virtuals["#0/scroll/rows"].range.start >= range.start.saturating_sub(4));
    }
}

/// Rows that grow as the window narrows lay out only until the ones outside the overscan add
/// up to a viewport; then the view runs and the window lets them go.
#[test]
fn a_narrowing_window_lets_go_of_rows_the_overscan_no_longer_holds() {
    let mut rt = scrolled_transcript(false);
    let mut ran = 0;
    for w in (1..=80).map(|k| 700.0 - 5.0 * k as f32) {
        ran += resize(&mut rt, w, 2.0);
        let v = &rt.commit.virtuals["#0/scroll/rows"];
        let offset = rt.scroll.scrolls[&rt.tree.path_ids["#0/scroll"]].offset - v.top;
        assert!(v.spare(offset, false) <= v.viewport, "at {w}");
    }
    assert!((1..20).contains(&ran), "the view ran {ran} times in 80 steps");
}

/// A resize that brings the viewport near the edge of the mounted rows runs the view to mount
/// more.
#[test]
fn a_resize_that_moves_a_virtual_window_runs_the_view() {
    let mut rt = scrolled_transcript(false);
    let mut full = scrolled_transcript(false);
    let before = rt.commit.virtuals["#0/scroll/rows"].range.clone();
    rt.set_viewport((700.0, 1800.0), 2.0);
    assert_eq!(views(|| { rt.frame(1.0 / 120.0); }), 1);
    assert_eq!(full_resize(&mut full, (700.0, 1800.0)), 1);
    assert_ne!(rt.commit.virtuals["#0/scroll/rows"].range, before, "the window moved");
    assert_eq!(shown(&rt), shown(&full));
}

/// A text leaving at a breakpoint fades out with its text, though the resize took the text
/// layouts before the view ran.
#[test]
fn text_leaving_at_a_breakpoint_keeps_its_layout() {
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        let narrow = cx.layout_with("root", |r| r[2] < 500.0).unwrap_or(false);
        let label = (!narrow).then(|| text("Only while wide, long enough to wrap when it has to").key("wide").w_full().wrap());
        col().key("root").w_full().h_full().children(label).child(text("always").key("always"))
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    let wide = node(&rt, "wide").id;
    resize(&mut rt, 400.0, 2.0);
    assert!(rt.is_exiting(wide));
    assert!(node(&rt, "wide").text_layout().is_some(), "the exiting text still has lines to draw");
}

/// A view sized from `Cx::layout_size` runs when the resize changes the size it read, and
/// shows the new one.
#[test]
fn a_layout_read_the_resize_moves_runs_the_view() {
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        ran();
        let w = cx.layout_size("bar").map_or(-1.0, |s| s[0]);
        col().w_full().child(el().key("bar").w_full().h(10.0)).child(text(format!("{w}")).key("label"))
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(content(&rt, "label"), "700");
    assert!(resize(&mut rt, 600.0, 2.0) >= 1);
    assert_eq!(content(&rt, "label"), "600");
}

#[test]
fn a_layout_read_the_resize_leaves_alone_keeps_the_view() {
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        ran();
        let w = cx.layout_size("side").map_or(-1.0, |s| s[0]);
        row().w_full().child(el().key("side").w(120.0).h(10.0)).child(text(format!("{w}")).key("label").w_full().wrap())
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(content(&rt, "label"), "120");
    assert_eq!(resize(&mut rt, 600.0, 2.0), 0);
    assert_eq!(content(&rt, "label"), "120");
}

/// A scroll moving what a view read in the frame the window resizes runs the view, though the
/// resize alone leaves the read alone.
#[test]
fn a_resize_in_the_frame_a_scroll_moves_a_layout_read_runs_the_view() {
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        ran();
        let y = cx.window_layout("r5").map_or(-1.0, |r| r[1]);
        let rows = col().w_full().children((0..50).map(|k| el().key(format!("r{k}")).w(100.0).h(20.0)));
        col().w_full().children([
            col().key("scroll").w_full().h(200.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(rows),
            text(format!("{y}")).key("label"),
        ])
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(content(&rt, "label"), "100");
    rt.wheel(100.0, 100.0, -50.0);
    assert!(resize(&mut rt, 600.0, 2.0) >= 1);
    assert_eq!(content(&rt, "label"), "50");
}

/// A breakpoint: the view lays two panes out side by side above 500 pt and stacked below,
/// reading only which side of it the window is on (`Cx::layout_with`).
#[test]
fn crossing_a_breakpoint_runs_the_view_and_resizing_within_one_does_not() {
    fn view(_: &u32, cx: &mut Cx<u32>) -> El {
        ran();
        let narrow = cx.layout_with("root", |r| r[2] < 500.0).unwrap_or(false);
        let panes = [el().key("a").h(50.0).grow(1.0), el().key("b").h(50.0).grow(1.0)];
        let body = if narrow { col().w_full().children(panes) } else { row().w_full().children(panes) };
        col().key("root").w_full().h_full().child(body)
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    let stacked = |rt: &Runtime<u32>| rt.node_target(rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("b")).unwrap())[1] > rt.node_target(rt.tree.nodes.iter().position(|n| n.key.as_deref() == Some("a")).unwrap())[1];
    assert!(!stacked(&rt));
    assert_eq!(resize(&mut rt, 600.0, 2.0), 0, "still wide");
    assert!(resize(&mut rt, 400.0, 2.0) >= 1, "crossed the breakpoint");
    assert!(stacked(&rt));
    assert_eq!(resize(&mut rt, 450.0, 2.0), 0, "still narrow");
    assert!(stacked(&rt));
    assert!(resize(&mut rt, 650.0, 2.0) >= 1);
    assert!(!stacked(&rt));
}

/// A view showing the caret's place runs when the resize moves the field it is in.
#[test]
fn a_caret_read_the_resize_moves_runs_the_view() {
    fn view(s: &TextEdit, cx: &mut Cx<TextEdit>) -> El {
        ran();
        let x = cx.caret("field").map_or(-1.0, |r| r[0]);
        col().w_full().items_center().children([
            text_input(s, TextStyle::new(14.0, 400.0)).key("field").size(200.0, 40.0).on_edit(|s: &mut TextEdit| s),
            text(format!("{x}")).key("label"),
        ])
    }
    let mut edit = TextEdit::new("hello");
    edit.focused = true;
    let mut rt = Runtime::new(edit, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    rt.frame(1.0 / 120.0);
    let before = content(&rt, "label");
    assert_ne!(before, "-1");
    assert!(resize(&mut rt, 500.0, 2.0) >= 1);
    let after = content(&rt, "label");
    assert_ne!(after, before);
    let caret = rt.edit.caret.as_ref().unwrap().1[0];
    assert_eq!(after, format!("{caret}"), "the view shows where the caret is now");
}

/// Layout fits an `aspect_fit` element by rewriting its style, which a resize restores before
/// re-fitting so the view does not need to rebuild.
#[test]
fn a_resize_refits_aspect_fit_elements_as_a_full_commit_would() {
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        ran();
        col().w_full().h_full().items_center().child(el().key("pic").aspect_fit(2.0)).child(text("caption").key("cap"))
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    let mut full = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    full.frame(0.0);
    for w in [600.0, 900.0, 300.0, 800.0] {
        assert_eq!(resize(&mut rt, w, 2.0), 0, "aspect_fit relayouts without running view at {w}");
        full.invalidate();
        assert_eq!(resize(&mut full, w, 2.0), 1);
        assert_eq!(layout(&rt), layout(&full), "at {w}");
    }
}

/// Fitted anchored overlays (`El::anchored_fit`), including nested submenus, restore their
/// authored unclamped styles on relayout so shrinking, growing back, and re-clamping match a
/// full rebuild with zero view runs.
#[test]
fn a_resize_relayouts_clamped_anchored_fit_overlays_and_submenus_without_running_view() {
    fn view(_: &u32, _: &mut Cx<u32>) -> El {
        ran();
        let trigger = el().key("trigger").size(120.0, 32.0);
        let menu = col()
            .key("menu")
            .w(240.0)
            .min_w(180.0)
            .min_h(160.0)
            .children((0..10).map(|i| el().key(format!("item{i}")).w_full().h(28.0)))
            .anchored_fit("trigger", crate::Side::Bottom, crate::Align::Start, 4.0);
        let submenu = col()
            .key("submenu")
            .w(220.0)
            .min_w(160.0)
            .children((0..8).map(|i| el().key(format!("sub{i}")).w_full().h(26.0)))
            .anchored_fit("item1", crate::Side::Right, crate::Align::Start, 4.0);
        col()
            .w_full()
            .h_full()
            .padding(20.0)
            .child(trigger)
            .child(menu)
            .child(submenu)
    }
    let mut rt = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 1.0));
    let mut full = Runtime::new(0, view, (700.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    // Shrink to clamp both main and cross axes, grow back to unclamp, then clamp again.
    for &(w, h) in &[(300.0, 220.0), (220.0, 180.0), (700.0, 600.0), (340.0, 240.0), (800.0, 640.0)] {
        let ran_views = views(|| {
            rt.set_viewport((w, h), 1.0);
            rt.frame(1.0 / 120.0);
        });
        assert_eq!(ran_views, 0, "anchored_fit relayouts without running view at {w}x{h}");
        full.invalidate();
        assert_eq!(
            views(|| {
                full.set_viewport((w, h), 1.0);
                full.frame(1.0 / 120.0);
            }),
            1,
        );
        assert_eq!(layout(&rt), layout(&full), "at {w}x{h}");
    }
}

/// Pictures sizing a side from their pixels (`pixel_aspect`) keep the relayout fast path while
/// their aspect ratio is unchanged, and still rebuild when new pixels change the aspect ratio.
#[test]
fn a_resize_relayouts_unchanged_pixel_aspect_and_rebuilds_on_aspect_change() {
    fn view(px: &crate::Pixels, _: &mut Cx<crate::Pixels>) -> El {
        ran();
        col()
            .w_full()
            .h_full()
            .child(el().key("pic").w_full().max_w(400.0).pixels(px))
            .child(text("caption under picture").key("cap").w_full().wrap())
    }
    let px = crate::Pixels::new();
    px.set(32, 16, vec![255u8; 32 * 16 * 4]);
    let full_px = crate::Pixels::new();
    full_px.set(32, 16, vec![255u8; 32 * 16 * 4]);
    let mut rt = Runtime::new(px, view, (600.0, 400.0), Env::new(true, 1.0));
    let mut full = Runtime::new(full_px, view, (600.0, 400.0), Env::new(true, 1.0));
    rt.frame(0.0);
    full.frame(0.0);
    for w in [320.0, 200.0, 500.0] {
        assert_eq!(resize(&mut rt, w, 1.0), 0, "unchanged pixel_aspect relayouts at {w}");
        full.invalidate();
        assert_eq!(resize(&mut full, w, 1.0), 1);
        assert_eq!(layout(&rt), layout(&full), "at {w}");
    }
    // Changing the picture's aspect ratio must rebuild to re-apply the new ratio.
    rt.state.set(16, 32, vec![255u8; 16 * 32 * 4]);
    full.state.set(16, 32, vec![255u8; 16 * 32 * 4]);
    assert!(resize(&mut rt, 400.0, 1.0) >= 1, "changed pixel_aspect triggers rebuild");
    full.invalidate();
    resize(&mut full, 400.0, 1.0);
    assert_eq!(layout(&rt), layout(&full), "after aspect change");
}

/// Moving `Node`s on resize skips cloning paths/specs, keeps a fixed-width sidebar's scene rects
/// and focused `TextEdit` intact, and restores moved nodes cleanly if a virtual window shifts.
#[test]
fn a_resize_moves_nodes_keeps_inputs_and_restores_on_virtual_window_fallback() {
    struct App {
        edit: TextEdit,
    }
    fn view(s: &App, _: &mut Cx<App>) -> El {
        ran();
        let side = col().key("side").w(180.0).h_full().children(
            (0..20).map(|i| row().key(format!("s{i}")).w_full().h(24.0).child(text(format!("Item {i}")))),
        );
        let list = col().key("rows").w_full().growth(crate::el::GrowthSpec::default()).virtual_rows(
            200,
            32.0,
            |_: &App, i| std::borrow::Cow::Owned(format!("r{i}")),
            |_: &App, i| text(format!("{i}: {}", "wrapping row prose ".repeat(1 + i % 3))).w_full().wrap(),
        );
        row().w_full().h_full().children([
            side,
            col().key("main").grow(1.0).h_full().children([
                text_input(&s.edit, TextStyle::new(14.0, 400.0)).key("composer").w_full().h(36.0).on_edit(|a: &mut App| &mut a.edit),
                col().key("scroll").w_full().grow(1.0).min_h(0.0).scroll(crate::ScrollSpec { stick_bottom: false }).child(list),
            ]),
        ])
    }
    let mut edit = TextEdit::new("draft");
    edit.focused = true;
    let mut rt = Runtime::new(App { edit: edit.clone() }, view, (800.0, 600.0), Env::new(true, 2.0));
    let mut full = Runtime::new(App { edit }, view, (800.0, 600.0), Env::new(true, 2.0));
    rt.frame(0.0);
    full.frame(0.0);
    rt.wheel(400.0, 300.0, -600.0);
    full.wheel(400.0, 300.0, -600.0);
    rt.frame(1.0 / 120.0);
    full.frame(1.0 / 120.0);

    // Narrow steps keep the window (0 view runs); a huge jump shifts the window and falls back cleanly.
    for &(w, h) in &[(760.0, 600.0), (700.0, 600.0), (420.0, 1200.0), (780.0, 600.0)] {
        rt.set_viewport((w, h), 2.0);
        rt.frame(1.0 / 120.0);
        full.commit.set_reuse_scale(f32::NAN);
        full.set_viewport((w, h), 2.0);
        full.frame(1.0 / 120.0);
        assert_eq!(shown(&rt), shown(&full), "at {w}x{h}");
        assert_eq!(rt.kbd.focus.path(), Some("#0/main/composer"));
    }
}

/// One decision for both shortcuts: a resize relays out, a quiet commit with virtual rows
/// remounts, and anything the view reads that changed runs it either way.
#[test]
fn a_commit_picks_its_kind_once_from_what_changed() {
    use crate::runtime::relayout::CommitKind;
    let mut rt = scrolled_transcript(false);
    let (tx, settle) = (Tx::default(), Tx { commit: Commit::SettleAnimated, ..Tx::default() });
    rt.commit.set_state_unchanged(true);
    assert_eq!(rt.commit_kind(&tx), CommitKind::Remount);
    rt.commit.relayout = true;
    assert_eq!(rt.commit_kind(&tx), CommitKind::Relayout, "a resize never remounts");
    for relayout in [true, false] {
        rt.commit.relayout = relayout;
        assert_eq!(rt.commit_kind(&settle), CommitKind::Rebuild);
        rt.commit.set_read_moved(true);
        assert_eq!(rt.commit_kind(&tx), CommitKind::Rebuild, "a read moved");
        rt.commit.set_read_moved(false);
        rt.commit.set_reuse_scale(f32::NAN);
        assert_eq!(rt.commit_kind(&tx), CommitKind::Rebuild, "a new scale");
        rt.commit.set_reuse_scale(rt.env.scale);
        rt.commit.set_state_unchanged(false);
        assert_eq!(rt.commit_kind(&tx), CommitKind::Rebuild, "the state changed");
        rt.commit.set_state_unchanged(true);
    }
    let mut plain = Runtime::new(0, paragraphs, (700.0, 600.0), Env::new(true, 2.0));
    plain.frame(0.0);
    plain.commit.set_state_unchanged(true);
    assert_eq!(plain.commit_kind(&tx), CommitKind::Rebuild, "no virtual rows to remount");
}

/// Vertical `virtual_rows` under `scroll_xy` — both wrapped in a content column and placed
/// directly in the `scroll_xy` viewport — remounts with zero `view` runs.
#[test]
fn scroll_xy_remounts_nested_virtual_rows_without_running_view() {
    use std::cell::Cell;
    use std::rc::Rc;
    use crate::runtime::relayout::CommitKind;

    struct Wide {
        nested: bool,
        views: Rc<Cell<usize>>,
    }

    fn view(s: &Wide, _: &mut Cx<Wide>) -> El {
        s.views.set(s.views.get() + 1);
        let rows = col()
            .key("rows")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                500,
                28.0,
                |_: &Wide, i| std::borrow::Cow::Owned(format!("r{i}")),
                |_: &Wide, i| row().w_full().h(28.0).child(text(format!("Row {i}"))),
            );
        let inner = if s.nested {
            col().key("content").w(1600.0).child(rows)
        } else {
            rows
        };
        col().size(400.0, 240.0).child(
            col().key("viewport").w_full().h(240.0).scroll_xy().child(inner),
        )
    }

    let nested_views = Rc::new(Cell::new(0));
    let mut nested = Runtime::new(
        Wide { nested: true, views: Rc::clone(&nested_views) },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    nested.frame(0.0);
    nested.frame(1.0 / 60.0);
    nested.commit.set_state_unchanged(true);
    assert_eq!(nested.commit_kind(&Tx::default()), CommitKind::Remount);

    let views_before = nested_views.get();
    nested.wheel_xy(200.0, 120.0, 0.0, -900.0);
    for _ in 0..90 {
        nested.frame(1.0 / 60.0);
    }
    assert_eq!(nested_views.get(), views_before, "vertical scroll inside scroll_xy wrapper must remount with zero view runs");

    // Direct child of scroll_xy also takes Remount: its ScrollXChild-mutated style stays on its
    // taffy node while remount_virtuals updates vertical padding and entering rows.
    let direct_views = Rc::new(Cell::new(0));
    let mut direct = Runtime::new(
        Wide { nested: false, views: Rc::clone(&direct_views) },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    direct.frame(0.0);
    direct.frame(1.0 / 60.0);
    direct.commit.set_state_unchanged(true);
    assert_eq!(direct.commit_kind(&Tx::default()), CommitKind::Remount);

    let direct_views_before = direct_views.get();
    direct.wheel_xy(200.0, 120.0, 0.0, -900.0);
    for _ in 0..90 {
        direct.frame(1.0 / 60.0);
    }
    assert_eq!(direct_views.get(), direct_views_before, "vertical scroll of direct scroll_xy virtual_rows must remount with zero view runs");
    assert!(direct.stats.remounts > 0, "direct scroll_xy virtual_rows must record remount commits");
}

#[test]
fn nested_virtual_rows_scroll_remounts_without_rebuilding_view_or_outer_row() {
    struct Nested {
        views: Rc<Cell<usize>>,
        outer_group_builds: Rc<Cell<usize>>,
        inner_builds: Rc<Cell<usize>>,
    }

    fn view(s: &Nested, _: &mut Cx<Nested>) -> El {
        s.views.set(s.views.get() + 1);
        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                40,
                40.0,
                |_: &Nested, i| std::borrow::Cow::Owned(if i == 1 { "group".into() } else { format!("o{i}") }),
                |s: &Nested, i| {
                    if i == 1 {
                        s.outer_group_builds.set(s.outer_group_builds.get() + 1);
                        let inner = col()
                            .key("inner")
                            .w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                150,
                                30.0,
                                |_: &Nested, j| std::borrow::Cow::Owned(format!("step-{j}")),
                                |s: &Nested, j| {
                                    s.inner_builds.set(s.inner_builds.get() + 1);
                                    row().w_full().h(30.0).child(text(format!("Step {j}")))
                                },
                            );
                        col().w_full().child(row().key("hdr").w_full().h(28.0).child(text("Group"))).child(inner)
                    } else {
                        row().w_full().h(40.0).child(text(format!("Outer {i}")))
                    }
                },
            );
        col().size(400.0, 240.0).child(
            col().key("viewport").w_full().h(240.0).scroll(ScrollSpec { stick_bottom: false }).child(outer),
        )
    }

    let (views, outer_builds, inner_builds) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let mut rt = Runtime::new(
        Nested { views: Rc::clone(&views), outer_group_builds: Rc::clone(&outer_builds), inner_builds: Rc::clone(&inner_builds) },
        view,
        (400.0, 240.0),
        Env::new(true, 1.0),
    );
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    rt.commit.set_state_unchanged(true);
    assert_eq!(rt.commit_kind(&Tx::default()), crate::runtime::relayout::CommitKind::Remount, "nested virtual_rows must take CommitKind::Remount");

    let views_before = views.get();
    let outer_before = outer_builds.get();
    let inner_before = inner_builds.get();

    // Scroll deep into the nested list while the outer group row stays mounted.
    for _ in 0..8 {
        rt.wheel(200.0, 120.0, -300.0);
        for _ in 0..6 {
            rt.frame(1.0 / 60.0);
        }
    }
    for _ in 0..30 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }

    assert_eq!(views.get(), views_before, "scrolling inside nested virtual_rows must not rebuild view");
    assert_eq!(outer_builds.get(), outer_before, "scrolling inside nested virtual_rows must not rebuild the staying outer group row");
    assert!(inner_builds.get() > inner_before, "inner list must mount entering steps as it scrolls");
    let inner_path = rt.commit.virtuals.keys().find(|p| p.ends_with("/inner")).expect("inner list mounted").clone();
    assert!(rt.commit.virtuals[&inner_path].range.start > 10, "inner window moved past initial steps: {:?}", rt.commit.virtuals[&inner_path].range);

    // Verify every mounted nested node's geometry matches a fresh rebuild at the same scroll offset.
    let scroll_path = rt.commit.virtuals[&inner_path].scroll_path.clone();
    let scroll_id = rt.tree.path_ids[scroll_path.as_str()];
    let inner_nodes_remount: Vec<(String, [f32; 4])> = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.path.starts_with(&inner_path))
        .map(|(i, n)| (n.path.to_string(), rt.node_target(i)))
        .collect();
    rt.invalidate();
    rt.frame(1.0 / 60.0);
    let inner_nodes_fresh: std::collections::HashMap<String, [f32; 4]> = rt
        .tree
        .nodes
        .iter()
        .enumerate()
        .filter(|(_, n)| n.path.starts_with(&inner_path))
        .map(|(i, n)| (n.path.to_string(), rt.node_target(i)))
        .collect();
    for (path, rect) in &inner_nodes_remount {
        assert_eq!(inner_nodes_fresh.get(path), Some(rect), "remounted geometry for {path} must match full rebuild");
    }

    // Scrolling far past the end of the nested group unmounts the outer group row via Fallback and prunes cleanly.
    rt.scroll.scrolls.get_mut(&scroll_id).unwrap().offset = 5600.0;
    for _ in 0..20 {
        rt.frame(1.0 / 60.0);
    }
    assert!(
        !rt.commit.virtuals.contains_key(&inner_path),
        "unmounting the outer row holding a nested virtual list must prune the nested list"
    );

    // A nested virtual_rows returned directly as an outer growth-stack row (no wrapper) falls back
    // to Rebuild so flatten preserves its animate_layout-derived child_in_row.
    struct Direct;
    fn direct_view(_: &Direct, _: &mut Cx<Direct>) -> El {
        let outer = col()
            .key("outer")
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                2,
                40.0,
                |_: &Direct, i| std::borrow::Cow::Owned(format!("o{i}")),
                |_: &Direct, i| {
                    if i == 0 {
                        col().w_full().growth(GrowthSpec::default()).virtual_rows(
                            20,
                            24.0,
                            |_: &Direct, j| std::borrow::Cow::Owned(format!("s{j}")),
                            |_: &Direct, j| row().w_full().h(24.0).child(text(format!("S {j}"))),
                        )
                    } else {
                        row().w_full().h(40.0).child(text("Tail"))
                    }
                },
            );
        col().size(400.0, 200.0).child(col().key("vp").w_full().h(200.0).scroll(ScrollSpec { stick_bottom: false }).child(outer))
    }
    let mut direct = Runtime::new(Direct, direct_view, (400.0, 200.0), Env::new(true, 1.0));
    for _ in 0..10 {
        direct.frame(1.0 / 60.0);
    }
    direct.commit.set_state_unchanged(true);
    assert_eq!(
        direct.commit_kind(&Tx::default()),
        crate::runtime::relayout::CommitKind::Rebuild,
        "direct-child nested virtual_rows in a growth stack must fall back to Rebuild"
    );
}
