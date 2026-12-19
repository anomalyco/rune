//! The shell set up as a desktop agent-chat app lays it out: a framed main pane with the
//! toolbar inside it, a padded sidebar whose contents slide with its edge, one spring for both
//! panes with a late fade, the closed sidebar's peek, the toggle at the header's end, and tall
//! rows with a status slot, a hover close button and drag to reorder.

use std::time::Duration;

use rune::render::Kind;
use rune::{Cx, El, ElementInfo, Env, Key, KeyEvent, Mods, Runtime, Spring, col, el};
use rune_kit::shell::{PaneMotion, PaneState, Reorder, RowStatus, Sidebar, SidebarPeek, SidebarRow, SidebarToggle, SplitView, Toolbar};
use rune_kit::{ControlSize, Dialog, Kit};

use crate::support::{find, settle};

const ROWS: usize = 5;

struct S {
    sidebar: PaneState,
    inspector: PaneState,
    order: Vec<usize>,
    reorder: Reorder,
    picked: usize,
    closed: Vec<usize>,
    reduced: bool,
}

fn state() -> S {
    S {
        sidebar: PaneState::new(276.0).range(136.0, 640.0),
        inspector: PaneState::new(300.0),
        order: (0..ROWS).collect(),
        reorder: Reorder::new().gap(4.0),
        picked: 0,
        closed: Vec::new(),
        reduced: false,
    }
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

fn view(s: &S, cx: &mut Cx<S>) -> El {
    let k = Kit::neutral(true);
    let rows = s.order.iter().enumerate().map(|(i, &id)| {
        let mut r = SidebarRow::new(format!("Session {id}"))
            .height(45.0)
            .avatar(el().size(16.0, 16.0).radius(4.0).fill(k.c.bg_accent))
            .subtitle("project")
            .status(if id == 0 { RowStatus::Busy } else { RowStatus::Unread })
            .on_close(move |s: &mut S, _| s.closed.push(id))
            .on_select(move |s: &mut S, _| s.picked = id)
            .reorder(&s.reorder, i, s.order.len(), |s: &mut S| &mut s.reorder, |s: &mut S, from, to| {
                let id = s.order.remove(from);
                s.order.insert(to, id);
            });
        r = r.selected(s.picked == id);
        r.build(&k).key(format!("row{id}"))
    });
    let sidebar = Sidebar::new().inset(0.0).header_gap(4.0).header_padding(8.0, 16.0).row_gap(4.0).header(SidebarRow::new("Home").build(&k).key("home"));
    let sidebar = rows.fold(sidebar, |sb, r| sb.child(r));
    SplitView::new(col().key("body").w_full().h_full())
        .sidebar(&s.sidebar, |s: &mut S| &mut s.sidebar, sidebar.build(&k))
        .inspector(&s.inspector, |s: &mut S| &mut s.inspector, col().key("details"))
        .toolbar(Toolbar::new().leading(el().key("lead").size(20.0, 20.0)).title("Title"))
        .titlebar_inset(cx.titlebar_inset())
        .frame_inset(8.0)
        .toolbar_in_panel()
        .sidebar_padding(18.0, 10.0)
        .sidebar_toggle(SidebarToggle::new().size(ControlSize::Large).past_lights(16.0).edge(18.0).gap(4.0).in_header().unread(true))
        .pane_motion(PaneMotion::new().spring(Spring::new(0.3, 0.0)).scale_with_width(480.0, 0.15, 0.3).fade_tail(0.15))
        .sidebar_peek(SidebarPeek::new().edge(16.0, ms(40)).toggle_delay(ms(80)).below(56.0).hold(15.0, ms(100)).spring(Spring::new(0.18, 0.0)))
        .reduced_motion(s.reduced)
        .build(&k)
}

fn runtime(s: S) -> Runtime<S> {
    let mut rt = Runtime::new(s, view, (1000.0, 600.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

/// The first element keyed `key` inside the element keyed `parent`.
fn inside<S>(rt: &Runtime<S>, parent: &str, key: &str) -> ElementInfo {
    let all = rt.elements();
    let p = all.iter().position(|e| e.key.as_deref() == Some(parent) && !e.exiting).unwrap_or_else(|| panic!("no {parent}"));
    let within = |mut i: usize| {
        while let Some(up) = all[i].parent {
            if up == p {
                return true;
            }
            i = up;
        }
        false
    };
    let i = (0..all.len()).find(|&i| all[i].key.as_deref() == Some(key) && within(i)).unwrap_or_else(|| panic!("no {key} in {parent}"));
    all[i].clone()
}

fn closed() -> S {
    let mut s = state();
    s.sidebar.set_open(false);
    s
}

#[test]
fn the_main_pane_is_framed_and_the_toolbar_sits_inside_it() {
    let mut rt = runtime(state());
    let card = find(&rt, "main-pane").rect;
    let inspector = find(&rt, "inspector-pane").rect;
    assert_eq!((card[0], card[1]), (276.0, 8.0), "beside the sidebar, the frame inset from the top");
    assert_eq!(card[1] + card[3], 592.0, "and from the bottom");
    assert_eq!(card[0] + card[2], inspector[0], "up to the inspector");
    let toolbar = find(&rt, "toolbar").rect;
    assert_eq!((toolbar[1], toolbar[3]), (8.0, 48.0), "the toolbar is the pane's top 48 points");
    let (x, y) = (500.0, 4.0);
    rt.pointer_down(x, y);
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    {
        assert!(rt.take_titlebar_action().is_none());
        rt.pointer_move(x + 10.0, y);
    }
    assert_eq!(rt.take_titlebar_action(), Some(rune::TitlebarAction::Drag), "the strip above the pane drags the window");
    rt.pointer_up(x, y);

    rt.update(|s, tx| {
        tx.instant();
        s.sidebar.set_open(false);
        s.inspector.set_open(false);
    });
    rt.frame(1.0 / 60.0);
    let card = find(&rt, "main-pane").rect;
    assert_eq!((card[0], card[1], card[0] + card[2]), (8.0, 8.0, 992.0), "inset on every side with both panes closed");
}

#[test]
fn the_sidebar_pads_its_contents_and_they_slide_with_its_edge() {
    let mut rt = runtime(state());
    let home = find(&rt, "home").rect;
    assert_eq!(home[0], 18.0, "padded 18 at the start");
    assert_eq!(home[0] + home[2], 266.0, "and 10 at the end");
    rt.update(|s, _| s.sidebar.set_open(false));
    for _ in 0..12 {
        rt.frame(1.0 / 60.0);
        let pane = find(&rt, "sidebar-pane").rect;
        let content = find(&rt, "pane-content").rect;
        assert!((content[0] + content[2] - (pane[0] + pane[2])).abs() < 0.5, "pinned to the moving edge: {content:?} in {pane:?}");
        assert_eq!(content[2], 276.0, "at full width");
    }
}

#[test]
fn both_panes_share_one_spring_scaled_by_width_and_the_contents_fade_late() {
    let mut rt = runtime(state());
    rt.update(|s, _| {
        s.sidebar.set_open(false);
        s.inspector.set_open(false);
    });
    let mut frames = 0;
    let mut faded_early = false;
    loop {
        rt.frame(1.0 / 120.0);
        frames += 1;
        let side = find(&rt, "sidebar-pane").rect[2] / 276.0;
        let insp = find(&rt, "inspector-pane").rect[2] / 300.0;
        assert!((side - insp).abs() < 0.01, "frame {frames}: both panes move as one ({side} vs {insp})");
        let opacity = inside(&rt, "sidebar-pane", "pane-content").opacity;
        let expected = (side / 0.15).min(1.0);
        assert!((opacity - expected).abs() < 0.06, "frame {frames}: opacity {opacity} for {side} open");
        faded_early |= side > 0.3 && opacity < 0.99;
        if side < 0.001 || frames > 120 {
            break;
        }
    }
    assert!(!faded_early);
    // 0.3 s × sqrt(276 / 480) ≈ 0.23 s: settled (within a pixel) well before 0.3 s's frames.
    assert!(frames < 50, "{frames} frames at 120 Hz");
}

#[test]
fn the_toggle_sits_at_the_headers_end_and_floats_past_the_lights_when_closed() {
    let mut rt = runtime(state());
    let inset = 74.0;
    rt.set_titlebar_inset(inset);
    rt.frame(1.0 / 60.0);
    let t = find(&rt, "sidebar-toggle").rect;
    assert_eq!((t[0], t[1], t[2]), (276.0 - 10.0 - 28.0, 8.0 + 10.0, 28.0), "at the header's end, on the toolbar's centre line");
    assert_eq!(find(&rt, "toolbar").rect[1] + 24.0, t[1] + 14.0);
    rt.set_system_reduced_motion(true);
    rt.update(|s, _| s.sidebar.set_open(false));
    rt.frame(1.0 / 60.0);
    let t = find(&rt, "sidebar-toggle").rect;
    assert_eq!(t[0], inset + 16.0, "past the lights");
    assert_eq!(find(&rt, "lead").rect[0], inset + 16.0 + 28.0 + 4.0, "the toolbar starts past the toggle");
}

/// The pointer rests at the window's edge; returns the runtime with the sidebar peeking.
fn peeked() -> Runtime<S> {
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.pointer_move(500.0, 300.0);
    rt.frame(1.0 / 60.0);
    rt.pointer_move(12.0, 300.0);
    rt.frame(0.03);
    assert!(!rt.state.sidebar.is_peeking(), "not before 40 ms");
    rt.frame(0.02);
    assert!(rt.state.sidebar.is_peeking(), "after resting 40 ms");
    rt
}

#[test]
fn resting_at_the_edge_slides_the_sidebar_over_the_content_and_leaving_closes_it() {
    let mut rt = peeked();
    let card = find(&rt, "main-pane").rect;
    rt.frame(1.0 / 60.0);
    let x = find(&rt, "pane-content").rect[0];
    assert!(x > -276.0 && x < 0.0, "sliding in: {x}");
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!(find(&rt, "pane-content").rect[0], 0.0, "at the window's edge");
    assert_eq!(find(&rt, "main-pane").rect, card, "over the content, which stays put");
    assert_eq!(find(&rt, "pane-surface").opacity, 1.0);
    // It floats above the main pane: a press on it reaches its row.
    let (rx, ry) = rt.find("row2").unwrap();
    assert!(rx < 276.0);
    rt.pointer_move(rx, ry);
    rt.pointer_down(rx, ry);
    rt.pointer_up(rx, ry);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picked, 2, "rows in the peek take presses");
    assert!(rt.state.sidebar.is_peeking());

    // Straying within the margin keeps it; past it, it closes after the grace.
    rt.pointer_move(276.0 + 10.0, 300.0);
    rt.frame(0.2);
    assert!(rt.state.sidebar.is_peeking(), "within 15 points");
    rt.pointer_move(600.0, 300.0);
    rt.frame(0.09);
    assert!(rt.state.sidebar.is_peeking(), "within the grace");
    rt.frame(0.02);
    assert!(!rt.state.sidebar.is_peeking() && !rt.state.sidebar.is_open());
    settle(&mut rt, 1.0 / 60.0, 90);
    assert!(find(&rt, "pane-content").rect[0] + 276.0 <= 0.5, "slid out");
    assert_eq!(find(&rt, "pane-surface").opacity, 0.0);
}

#[test]
fn the_title_bar_band_and_a_quick_pass_dont_peek() {
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.pointer_move(12.0, 40.0);
    rt.frame(0.2);
    assert!(!rt.state.sidebar.is_peeking(), "the band holds the lights and the toggle");
    rt.pointer_move(12.0, 300.0);
    rt.frame(0.02);
    rt.pointer_move(400.0, 300.0);
    rt.frame(0.2);
    assert!(!rt.state.sidebar.is_peeking(), "a pass shorter than the delay");
}

#[test]
fn resting_on_the_toggle_peeks_and_pressing_it_docks_in_place() {
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    let (x, y) = rt.find("sidebar-toggle").unwrap();
    rt.pointer_move(x, y);
    rt.frame(0.07);
    assert!(!rt.state.sidebar.is_peeking(), "not before 80 ms");
    rt.frame(0.02);
    assert!(rt.state.sidebar.is_peeking());
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.pointer_down(x, y);
    rt.pointer_up(x, y);
    for i in 0..40 {
        rt.frame(1.0 / 120.0);
        if i == 0 {
            assert!(rt.state.sidebar.is_open() && !rt.state.sidebar.is_peeking(), "docked");
        }
        let x = find(&rt, "pane-content").rect[0];
        assert!(x.abs() < 0.5, "the contents hold still while the sidebar docks: {x}");
    }
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!(find(&rt, "main-pane").rect[0], 276.0, "and the main pane made room");
}

#[test]
fn escape_and_blur_end_a_peek() {
    let mut rt = peeked();
    rt.update(|s, _| s.sidebar.end_peek());
    assert!(!rt.state.sidebar.is_peeking());
    let mut rt = peeked();
    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.sidebar.is_peeking(), "the window losing focus ends it");
}

#[test]
fn under_reduce_motion_a_peek_fades_in_place() {
    let mut rt = runtime(S { reduced: true, ..closed() });
    rt.set_system_reduced_motion(true);
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.pointer_move(12.0, 300.0);
    rt.frame(0.05);
    assert!(rt.state.sidebar.is_peeking());
    rt.frame(1.0 / 60.0);
    let c = find(&rt, "pane-content");
    assert_eq!(c.rect[0], 0.0, "no slide");
    assert!(c.opacity > 0.0 && c.opacity < 1.0, "a fade: {}", c.opacity);
}

#[test]
fn tall_rows_lay_out_two_lines_and_swap_status_for_close_on_hover() {
    let mut rt = runtime(state());
    settle(&mut rt, 1.0 / 60.0, 90);
    let row = find(&rt, "row1").rect;
    assert_eq!(row[3], 45.0);
    let avatar = inside(&rt, "row1", "avatar").rect;
    let label = inside(&rt, "row1", "label").rect;
    let sub = inside(&rt, "row1", "subtitle").rect;
    assert_eq!(label[0], avatar[0] + 16.0 + 6.0, "the label follows the avatar");
    assert_eq!(sub[0], label[0], "the subtitle sits under the label");
    assert!(sub[1] >= label[1] + label[3] - 0.5);
    let slot = inside(&rt, "row1", "status").rect;
    assert_eq!((slot[2], slot[3]), (20.0, 20.0));
    let mark = |rt: &Runtime<S>| (inside(rt, "row1", "status-mark").opacity, inside(rt, "row1", "close").opacity);
    assert_eq!(mark(&rt), (1.0, 0.0), "the status shows at rest");
    rt.pointer_move(row[0] + 40.0, row[1] + 20.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(mark(&rt), (0.0, 1.0), "the close button, at once");
    let (cx, cy) = (slot[0] + 10.0, slot[1] + 10.0);
    rt.pointer_move(cx, cy);
    rt.pointer_down(cx, cy);
    rt.pointer_up(cx, cy);
    rt.frame(1.0 / 60.0);
    assert_eq!((rt.state.closed.as_slice(), rt.state.picked), (&[1][..], 0), "closes without selecting");
}

#[test]
fn dragging_a_row_lifts_it_reflows_the_others_and_escape_puts_it_back() {
    let mut rt = runtime(state());
    settle(&mut rt, 1.0 / 60.0, 90);
    let y0 = |rt: &Runtime<S>, k: &str| find(rt, k).rect[1];
    let (r0, r1, r2, r3) = (y0(&rt, "row0"), y0(&rt, "row1"), y0(&rt, "row2"), y0(&rt, "row3"));
    let pitch = r1 - r0;
    assert_eq!(pitch, 49.0);
    let (x, y) = rt.find("row0").unwrap();
    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 2.0 * pitch + 4.0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.target(), Some(2));
    assert_eq!(y0(&rt, "row0"), r0 + 2.0 * pitch + 4.0, "follows the pointer");
    rt.frame(1.0 / 60.0);
    let mid = y0(&rt, "row1");
    assert!(mid < r1 && mid > r0, "the others spring aside: {mid}");
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!((y0(&rt, "row1"), y0(&rt, "row2"), y0(&rt, "row3")), (r0, r1, r3));
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.reorder.dragging(), None);
    assert_eq!(rt.state.order, [0, 1, 2, 3, 4], "Escape cancels");
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!((y0(&rt, "row0"), y0(&rt, "row1"), y0(&rt, "row2")), (r0, r1, r2), "back in place");
    rt.pointer_up(x, y);

    rt.pointer_move(x, y);
    rt.pointer_down(x, y);
    rt.pointer_move(x, y + 2.0 * pitch);
    rt.frame(1.0 / 60.0);
    let drawn = y0(&rt, "row0");
    rt.pointer_up(x, y + 2.0 * pitch);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.order, [1, 2, 0, 3, 4], "a drop moves it");
    let mut last = drawn;
    for _ in 0..60 {
        rt.frame(1.0 / 60.0);
        let now = y0(&rt, "row0");
        assert!((now - last).abs() < 20.0 && now <= r2 + 0.5, "it settles into its slot without a jump: {last} -> {now}");
        last = now;
    }
    assert_eq!(last, r2);
    assert_eq!(rt.state.picked, 0, "a drag isn't a select");
}

#[test]
fn the_unread_dot_fades_on_a_tween_that_ends_with_it() {
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!(find(&rt, "sidebar-toggle-unread").opacity, 1.0, "shown while the sidebar is closed");
    rt.update(|s, _| s.sidebar.set_open(true));
    for _ in 0..19 {
        rt.frame(1.0 / 120.0);
    }
    let dot = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sidebar-toggle-unread"));
    assert!(dot.as_ref().is_none_or(|d| d.opacity == 0.0), "gone at 0.16 s, while the pane still moves: {dot:?}");
    rt.update(|s, _| s.sidebar.set_open(false));
    settle(&mut rt, 1.0 / 60.0, 90);
    assert_eq!(find(&rt, "sidebar-toggle-unread").opacity, 1.0, "and back");
}

#[test]
fn the_hidden_peek_surface_takes_a_new_width_at_once() {
    let mut rt = runtime(state());
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.update(|s, _| s.sidebar.set_width(400.0));
    rt.frame(1.0 / 120.0);
    rt.frame(1.0 / 120.0);
    let content = inside(&rt, "sidebar-pane", "pane-content").rect[2];
    assert!(content < 399.0, "the contents spring to the new width: {content}");
    let surface = find(&rt, "pane-surface");
    assert_eq!(surface.opacity, 0.0);
    assert!((surface.rect[2] - 400.0).abs() < 0.5, "unseen, it doesn't animate: {}", surface.rect[2]);
}

#[test]
fn cancelling_a_resize_restores_the_width_and_open_state_without_peeking() {
    for blur in [false, true] {
        let mut rt = runtime(state());
        settle(&mut rt, 1.0 / 60.0, 90);
        let (x, y) = rt.find("sidebar-grip").unwrap();
        rt.pointer_down(x, y);
        rt.pointer_move(12.0, y);
        rt.frame(0.1);
        assert!(!rt.state.sidebar.is_peeking(), "a held resize never peeks");
        if blur { rt.window_focus(false); } else { rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() }); }
        rt.frame(0.0);
        assert_eq!(rt.state.sidebar.width(), 276.0);
        assert!(rt.state.sidebar.is_open(), "blur={blur}");
        assert!(!rt.state.sidebar.is_resizing());
    }
}

#[test]
fn a_pending_peek_does_not_open_after_blur() {
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    rt.pointer_move(12.0, 300.0);
    rt.frame(0.02);
    rt.window_focus(false);
    rt.frame(0.2);
    assert!(!rt.state.sidebar.is_peeking());
}

#[test]
fn resting_on_a_row_or_toggle_in_a_peek_keeps_it_open_until_leaving() {
    let mut rt = peeked();
    settle(&mut rt, 1.0 / 60.0, 90);
    let (rx, ry) = rt.find("row2").unwrap();
    rt.pointer_move(rx, ry);
    rt.frame(0.3);
    assert!(rt.state.sidebar.is_peeking(), "resting on a row inside the peek past the grace keeps it open");
    rt.pointer_move(600.0, 300.0);
    rt.frame(0.09);
    assert!(rt.state.sidebar.is_peeking(), "within the grace after leaving the row");
    rt.frame(0.02);
    assert!(!rt.state.sidebar.is_peeking(), "closes after the grace");

    // Peeking from the toggle and moving straight out past the margin also closes after the grace.
    let mut rt = runtime(closed());
    settle(&mut rt, 1.0 / 60.0, 90);
    let (tx, ty) = rt.find("sidebar-toggle").unwrap();
    rt.pointer_move(tx, ty);
    rt.frame(0.09);
    assert!(rt.state.sidebar.is_peeking());
    settle(&mut rt, 1.0 / 60.0, 90);
    assert!(rt.state.sidebar.is_peeking(), "resting on the toggle keeps it open");
    rt.pointer_move(600.0, 300.0);
    rt.frame(0.09);
    assert!(rt.state.sidebar.is_peeking(), "within the grace after leaving the toggle");
    rt.frame(0.02);
    assert!(!rt.state.sidebar.is_peeking(), "closes after leaving the toggle");
}

#[test]
fn sidebar_peek_with_spring_none_adds_no_fade_under_reduced_motion() {
    struct PeekDoc {
        sidebar: PaneState,
        peek: SidebarPeek,
        reduced: bool,
    }
    fn peek_view(s: &PeekDoc, cx: &mut Cx<PeekDoc>) -> El {
        cx.reduced_motion(s.reduced);
        let k = Kit::neutral(true);
        SplitView::new(col().key("body").w_full().h_full())
            .sidebar(&s.sidebar, |s: &mut PeekDoc| &mut s.sidebar, col().key("side-body").w_full().h_full())
            .sidebar_peek(s.peek)
            .reduced_motion(s.reduced)
            .build(&k)
    }
    let run_cycle = |peek: SidebarPeek, reduced: bool| -> (usize, usize, f32, f32) {
        let mut rt = Runtime::new(
            PeekDoc { sidebar: PaneState::new(240.0).collapsed(), peek, reduced },
            peek_view,
            (900.0, 600.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(reduced);
        rt.frame(0.0);
        for _ in 0..30 {
            if !rt.frame(1.0 / 60.0) { break; }
        }
        rt.update(|s, _| s.sidebar.peek());
        let mut open_frames = 0;
        let mut open_content_alpha = 0.0;
        let mut open_surface_alpha = 0.0;
        for i in 0..60 {
            let animating = rt.frame(1.0 / 60.0);
            if i == 0 {
                open_content_alpha = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pane-content")).unwrap().opacity;
                open_surface_alpha = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("pane-surface")).unwrap().opacity;
            }
            if !animating { break; }
            open_frames += 1;
        }
        rt.update(|s, _| s.sidebar.end_peek());
        let mut close_frames = 0;
        for _ in 0..60 {
            if !rt.frame(1.0 / 60.0) { break; }
            close_frames += 1;
        }
        (open_frames, close_frames, open_content_alpha, open_surface_alpha)
    };

    // Spring::NONE without reduced_motion_fade must stay instant under reduced motion.
    let instant_peek = SidebarPeek::new().spring(Spring::NONE);
    let (norm_open, norm_close, _, _) = run_cycle(instant_peek, false);
    let (red_open, red_close, red_c, red_s) = run_cycle(instant_peek, true);
    assert_eq!(norm_open, 0, "normal Spring::NONE peek opens in zero extra frames");
    assert_eq!(norm_close, 0, "normal Spring::NONE peek closes in zero extra frames");
    assert_eq!((red_open, red_close), (0, 0), "reduced motion must not add a fade to Spring::NONE peek (open={red_open}, close={red_close})");
    assert_eq!((red_c, red_s), (1.0, 1.0), "Spring::NONE peek lands at full opacity immediately under reduced motion");

    // Explicit reduced_motion_fade(0.0) with a real spring snaps both content and surface.
    let (zero_open, zero_close, zero_c, zero_s) = run_cycle(SidebarPeek::new().reduced_motion_fade(0.0), true);
    assert_eq!((zero_open, zero_close), (0, 0), "reduced_motion_fade(0.0) must snap both pane-content and pane-surface (open={zero_open}, close={zero_close})");
    assert_eq!((zero_c, zero_s), (1.0, 1.0));

    // Explicit reduced_motion_fade(0.15) stays an override even with Spring::NONE.
    let (ovr_open, ovr_close, ovr_c, ovr_s) = run_cycle(SidebarPeek::new().spring(Spring::NONE).reduced_motion_fade(0.15), true);
    assert!(ovr_open > 0 && ovr_close > 0, "explicit reduced_motion_fade override still fades (open={ovr_open}, close={ovr_close})");
    assert!(ovr_c < 1.0 && ovr_s < 1.0, "override starts fading on first frame (content={ovr_c}, surface={ovr_s})");
}

#[test]
fn pointer_moves_while_sidebar_is_peeking_commit_zero_times() {
    let mut rt = runtime(closed());
    rt.check_live_only(false);
    settle(&mut rt, 1.0 / 60.0, 90);

    // Reveal the peeking sidebar and settle it on screen.
    rt.update(|s, _| s.sidebar.peek());
    settle(&mut rt, 1.0 / 60.0, 90);
    assert!(rt.state.sidebar.is_peeking(), "sidebar should be peeking");
    assert!(!rt.state.sidebar.is_resizing(), "no resize grip held");

    // Sweep the pointer inside the peeking sidebar with no button held.
    let before = rt.stats.commits;
    for i in 0..10 {
        rt.pointer_move(80.0 + i as f32 * 8.0, 120.0 + i as f32 * 16.0);
        rt.frame(1.0 / 60.0);
    }
    assert!(rt.state.sidebar.is_peeking(), "sidebar stays peeking while pointer is over it");
    assert_eq!(
        rt.stats.commits - before,
        0,
        "pointer moves over a peeking sidebar with no grip held must not commit the view"
    );

    // Gaining window focus while peeking changes no state and must not commit; losing focus ends the peek.
    let before_focus = rt.stats.commits;
    rt.window_focus(true);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_peeking());
    assert_eq!(rt.stats.commits - before_focus, 0, "gaining focus while peeking changes no state");

    rt.window_focus(false);
    rt.frame(1.0 / 60.0);
    assert!(!rt.state.sidebar.is_peeking(), "losing window focus still ends a peek");
}

#[test]
fn no_change_resize_drag_moves_commit_zero_times() {
    let mut s = state();
    let min_w = s.sidebar.min_width();
    let max_w = s.sidebar.max_width();
    s.sidebar.set_width(min_w);
    let mut rt = runtime(s);
    rt.check_live_only(false);
    settle(&mut rt, 1.0 / 60.0, 90);

    let (x0, y0) = rt.find("sidebar-grip").expect("sidebar-grip");
    rt.pointer_move(x0, y0);
    rt.frame(1.0 / 60.0);
    rt.pointer_down(x0, y0);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_resizing());

    // 1. Clamped at minimum width (still above collapse threshold min * 0.5).
    let before_min = rt.stats.commits;
    for dx in [-5.0_f32, -12.0, -20.0, -35.0, -50.0] {
        rt.pointer_move(x0 + dx, y0);
        rt.frame(1.0 / 60.0);
    }
    let min_commits = rt.stats.commits - before_min;

    // 2. Vertical travel only (dx == 0).
    let before_vert = rt.stats.commits;
    for i in 1..=5 {
        rt.pointer_move(x0, y0 + i as f32 * 12.0);
        rt.frame(1.0 / 60.0);
    }
    let vert_commits = rt.stats.commits - before_vert;

    // 3. Sub-pixel horizontal travel (< 0.5 pt so rounding leaves width unchanged).
    let before_sub = rt.stats.commits;
    for dx in [0.1_f32, 0.2, 0.3, 0.4, -0.2, -0.4] {
        rt.pointer_move(x0 + dx, y0);
        rt.frame(1.0 / 60.0);
    }
    let sub_commits = rt.stats.commits - before_sub;

    assert_eq!(min_commits, 0, "dragging past min while clamped must not commit");
    assert_eq!(vert_commits, 0, "vertical-only drag moves must not commit");
    assert_eq!(sub_commits, 0, "sub-0.5pt drag moves must not commit");

    // Guard: crossing the 0.5 pt rounding boundary commits once and updates width.
    let before_step = rt.stats.commits;
    rt.pointer_move(x0 + 0.6, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits - before_step, 1, "a real width step must commit once");
    assert_eq!(rt.state.sidebar.width(), min_w + 1.0);

    // Guard: crossing the collapse threshold commits once; further moves past it do not.
    let before_collapse = rt.stats.commits;
    rt.pointer_move(x0 - min_w * 0.6, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits - before_collapse, 1, "crossing collapse threshold must commit");
    assert!(!rt.state.sidebar.is_open());

    let before_past_collapse = rt.stats.commits;
    for dx in [-10.0_f32, -20.0, -30.0] {
        rt.pointer_move(x0 - min_w * 0.6 + dx, y0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.stats.commits - before_past_collapse, 0, "further drag while collapsed must not commit");

    // Guard: dragging back above threshold reopens and reaches max width; moving past max does not commit.
    let before_max = rt.stats.commits;
    rt.pointer_move(x0 + (max_w - min_w), y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits - before_max, 1, "reopening to max width must commit");
    assert!(rt.state.sidebar.is_open());
    assert_eq!(rt.state.sidebar.width(), max_w);

    let before_past_max = rt.stats.commits;
    for dx in [10.0_f32, 25.0, 40.0, 60.0] {
        rt.pointer_move(x0 + (max_w - min_w) + dx, y0);
        rt.frame(1.0 / 60.0);
    }
    assert_eq!(rt.stats.commits - before_past_max, 0, "dragging past max while clamped must not commit");

    // Release commits once to clear is_resizing and keeps final width and open state.
    let before_up = rt.stats.commits;
    rt.pointer_up(x0 + (max_w - min_w) + 60.0, y0);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.stats.commits - before_up, 1, "release must commit to end resizing");
    assert!(!rt.state.sidebar.is_resizing());
    assert!(rt.state.sidebar.is_open());
    assert_eq!(rt.state.sidebar.width(), max_w);
}

#[test]
fn split_view_sidebar_and_toggle_stay_below_modal_dialog_across_peek_states() {
    const W: f32 = 1038.0;
    const H: f32 = 680.0;
    const SIDE_W: f32 = 236.0;
    const HOLD_MARGIN: f32 = 15.0;

    struct D {
        sidebar: PaneState,
        picked: usize,
        closed: Vec<usize>,
        dialog: bool,
        long_hold: bool,
    }

    fn d_view(s: &D, _: &mut Cx<D>) -> El {
        let k = Kit::neutral(true);
        let mut sidebar = Sidebar::new().inset(0.0).row_gap(4.0);
        for id in 0..3 {
            let row = SidebarRow::new(format!("Session {id}"))
                .height(45.0)
                .status(RowStatus::Unread)
                .selected(s.picked == id)
                .on_select(move |s: &mut D, _| s.picked = id)
                .on_close(move |s: &mut D, _| s.closed.push(id))
                .build(&k)
                .key(format!("row{id}"));
            sidebar = sidebar.child(row);
        }
        let split = SplitView::new(col().key("body").w_full().h_full())
            .sidebar(&s.sidebar, |s: &mut D| &mut s.sidebar, sidebar.build(&k))
            .toolbar(Toolbar::new().title("Title"))
            .frame_inset(8.0)
            .toolbar_in_panel()
            .sidebar_padding(18.0, 10.0)
            .sidebar_toggle(SidebarToggle::new().size(ControlSize::Large).in_header())
            .pane_motion(PaneMotion::new().spring(Spring::new(0.25, 0.0)))
            .sidebar_peek(
                SidebarPeek::new()
                    .edge(16.0, ms(40))
                    .toggle_delay(ms(80))
                    .below(56.0)
                    .hold(HOLD_MARGIN, if s.long_hold { ms(60_000) } else { ms(100) })
                    .spring(Spring::new(0.18, 0.0)),
            );
        let mut layer = Vec::new();
        Dialog::new("dlg", "Settings")
            .open(s.dialog)
            .width(644.0)
            .height(660.0)
            .on_close(|s: &mut D| s.dialog = false)
            .build(&k, &mut layer);
        rune_kit::root(split.build(&k), layer)
    }

    fn premul(srgb: bool, c: rune::Color, opacity: f32) -> [f32; 4] {
        if srgb { c.premul_srgb(opacity) } else { c.premul(opacity) }
    }

    fn close4(a: [f32; 4], b: [f32; 4], eps: f32) -> bool {
        (0..4).all(|i| (a[i] - b[i]).abs() <= eps)
    }

    fn center(r: [f32; 4]) -> (f32, f32) {
        (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
    }

    fn assert_above_at(rt: &Runtime<D>, x: f32, y: f32, top: &str, bottom: &str, ctx: &str) {
        let stack = rt.elements_at(x, y);
        let keys: Vec<_> = stack.iter().filter_map(|p| p.key()).collect();
        let ti = keys
            .iter()
            .position(|&k| k == top)
            .unwrap_or_else(|| panic!("{ctx}: missing `{top}` at ({x:.1}, {y:.1}); stack={keys:?}"));
        let bi = keys
            .iter()
            .position(|&k| k == bottom)
            .unwrap_or_else(|| panic!("{ctx}: missing `{bottom}` at ({x:.1}, {y:.1}); stack={keys:?}"));
        assert!(ti < bi, "{ctx}: expected `{top}` above `{bottom}` at ({x:.1}, {y:.1}); stack={keys:?}");
    }

    fn assert_dialog_above(rt: &Runtime<D>, ctx: &str) {
        let k = Kit::neutral(true);
        let srgb = rt.srgb_blend();
        let scrim = find(rt, "dlg-scrim");
        let dlg = find(rt, "dlg-dialog");
        assert!(scrim.opacity > 0.01 && dlg.opacity > 0.01, "{ctx}: expected visible dialog/scrim, got scrim={} dlg={}", scrim.opacity, dlg.opacity);
        let scrim_r = scrim.rect;
        let dlg_r = dlg.rect;
        let toggle_r = find(rt, "sidebar-toggle").rect;
        let (tx, ty) = center(toggle_r);
        assert_above_at(rt, tx, ty, "dlg-scrim", "sidebar-toggle", ctx);
        if tx > dlg_r[0] + 1.0 && tx < dlg_r[0] + dlg_r[2] - 1.0 && ty > dlg_r[1] + 1.0 && ty < dlg_r[1] + dlg_r[3] - 1.0 {
            assert_above_at(rt, tx, ty, "dlg-dialog", "dlg-scrim", ctx);
        }

        let row0 = find(rt, "row0");
        let row0_visible = row0.opacity > 0.05 && row0.rect[0] + row0.rect[2] > 4.0;
        if row0_visible {
            let rx = (row0.rect[0] + row0.rect[2] - 4.0).clamp(1.0, W - 1.0);
            let ry = row0.rect[1] + row0.rect[3] * 0.5;
            assert_above_at(rt, rx, ry, "dlg-scrim", "row0", ctx);
            assert_above_at(rt, rx, ry, "dlg-scrim", "pane-content", ctx);
            if rx > dlg_r[0] + 1.0 && rx < dlg_r[0] + dlg_r[2] - 1.0 {
                assert_above_at(rt, rx, ry, "dlg-dialog", "dlg-scrim", ctx);
            }
        }

        // Back-to-front painter order: sidebar and toggle emit before the scrim, dialog after.
        let scrim_fill = premul(srgb, k.c.scrim, scrim.opacity);
        // Multi-child dialog isolates its fade-in opacity into a layer, so its rect keeps alpha 1.0.
        let dlg_fill_layer = premul(srgb, k.c.layer_01, 1.0);
        let dlg_fill_direct = premul(srgb, k.c.layer_01, dlg.opacity);
        let scrim_idx = rt
            .instances
            .iter()
            .position(|i| i.kind() == Some(Kind::Rect) && close4(i.rect, scrim_r, 0.5) && close4(i.fill, scrim_fill, 2e-3))
            .unwrap_or_else(|| panic!("{ctx}: missing dlg-scrim instance at {scrim_r:?} (op={})", scrim.opacity));
        let dlg_idx = rt
            .instances
            .iter()
            .position(|i| {
                i.kind() == Some(Kind::Rect)
                    && close4(i.rect, dlg_r, 0.5)
                    && (close4(i.fill, dlg_fill_layer, 2e-3) || close4(i.fill, dlg_fill_direct, 2e-3))
            })
            .unwrap_or_else(|| panic!("{ctx}: missing dlg-dialog instance at {dlg_r:?} (op={})", dlg.opacity));
        assert!(scrim_idx < dlg_idx, "{ctx}: dialog ({dlg_idx}) must paint after scrim ({scrim_idx})");

        let icon_r = inside(rt, "sidebar-toggle", "icon").rect;
        let toggle_idx = rt
            .instances
            .iter()
            .position(|i| {
                let (cx, cy) = center(i.rect);
                i.kind() == Some(Kind::Glyph)
                    && i.fill[3] > 0.0
                    && (i.rect[2] - icon_r[2]).abs() <= 2.5
                    && (i.rect[3] - icon_r[3]).abs() <= 2.5
                    && cx >= toggle_r[0]
                    && cx <= toggle_r[0] + toggle_r[2]
                    && cy >= toggle_r[1]
                    && cy <= toggle_r[1] + toggle_r[3]
            })
            .unwrap_or_else(|| panic!("{ctx}: missing sidebar-toggle icon instance inside {toggle_r:?} (icon={icon_r:?})"));
        assert!(toggle_idx < scrim_idx, "{ctx}: scrim ({scrim_idx}) must paint after toggle ({toggle_idx})");

        if row0_visible {
            let row_fill = premul(srgb, k.c.pressed, row0.opacity);
            let row_idx = rt
                .instances
                .iter()
                .position(|i| {
                    i.kind() == Some(Kind::Rect)
                        && (i.rect[2] - row0.rect[2]).abs() <= 1.0
                        && (i.rect[3] - row0.rect[3]).abs() <= 1.0
                        && close4(i.fill, row_fill, 1e-3)
                })
                .unwrap_or_else(|| panic!("{ctx}: missing selected row0 instance at {:?}", row0.rect));
            assert!(row_idx < scrim_idx, "{ctx}: scrim ({scrim_idx}) must paint after row0 ({row_idx})");
        }

        let surface = inside(rt, "sidebar-pane", "pane-surface");
        if surface.opacity > 0.05 && surface.rect[0] + surface.rect[2] > 4.0 {
            let surface_idx = rt
                .instances
                .iter()
                .position(|i| i.kind() == Some(Kind::Rect) && close4(i.rect, surface.rect, 1.0) && i.fill[3] > 0.0)
                .unwrap_or_else(|| panic!("{ctx}: missing pane-surface instance at {:?}", surface.rect));
            assert!(surface_idx < scrim_idx, "{ctx}: scrim ({scrim_idx}) must paint after pane-surface ({surface_idx})");
        }
    }

    fn open_peek(rt: &mut Runtime<D>) {
        rt.pointer_move(600.0, 300.0);
        rt.frame(1.0 / 60.0);
        rt.pointer_move(12.0, 300.0);
        rt.frame(0.05);
        assert!(rt.state.sidebar.is_peeking(), "edge hover should open peek");
        settle(rt, 1.0 / 60.0, 120);
        assert!(find(rt, "pane-content").rect[0].abs() < 0.5, "peek should settle flush at edge");
    }

    let mut rt = Runtime::new(
        D { sidebar: PaneState::new(SIDE_W), picked: 0, closed: Vec::new(), dialog: false, long_hold: false },
        d_view,
        (W, H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // 1. Pinned (`Peek::None`) -> open Dialog.
    rt.update(|s, _| s.dialog = true);
    rt.frame(1.0 / 60.0);
    assert_dialog_above(&rt, "pinned");
    rt.update(|s, _| {
        s.dialog = false;
        s.sidebar.set_open(false);
    });
    settle(&mut rt, 1.0 / 60.0, 120);

    // Intra-shell stacking & hover preservation while `Peek::Shown` (dialog closed).
    open_peek(&mut rt);
    let (tx, ty) = center(find(&rt, "sidebar-toggle").rect);
    assert_above_at(&rt, tx, ty, "sidebar-toggle", "pane-content", "peek-shown toggle");
    let r1 = find(&rt, "row1").rect;
    let (r1x, r1y) = (r1[0] + 40.0, r1[1] + r1[3] * 0.5);
    assert_above_at(&rt, r1x, r1y, "row1", "sidebar-peek-hold", "peek-shown row over hold");
    assert_above_at(&rt, r1x, r1y, "row1", "main-pane", "peek-shown row over main");
    assert_above_at(&rt, SIDE_W + HOLD_MARGIN * 0.5, 300.0, "sidebar-peek-hold", "main-pane", "peek-shown hold strip");
    assert_eq!(inside(&rt, "row1", "close").opacity, 0.0, "row1 close hidden before hover");
    rt.pointer_move(r1x, r1y);
    rt.frame(1.0 / 60.0);
    assert_eq!(inside(&rt, "row1", "close").opacity, 1.0, "hover reveals row1 close button while peeking");

    // 2. Hover-leave (`Peek::Left`) -> open Dialog (mid-exit & settled).
    rt.pointer_move(600.0, 300.0);
    rt.frame(0.09);
    assert!(rt.state.sidebar.is_peeking(), "within peek grace");
    rt.frame(0.02);
    assert!(!rt.state.sidebar.is_peeking() && !rt.state.sidebar.is_open(), "peek left after grace");
    rt.update(|s, _| s.dialog = true);
    rt.frame(1.0 / 60.0);
    let pc_x = find(&rt, "pane-content").rect[0];
    assert!(pc_x > -SIDE_W + 4.0 && pc_x < 0.0, "expected mid-exit peek position, got {pc_x}");
    assert_dialog_above(&rt, "peek-left mid-exit");
    settle(&mut rt, 1.0 / 60.0, 120);
    assert_dialog_above(&rt, "peek-left settled");

    // 3. Peek (`Peek::Shown`) -> open Dialog while still peeking (first frame & settled).
    rt.update(|s, _| {
        s.dialog = false;
        s.long_hold = true;
    });
    rt.frame(1.0 / 60.0);
    open_peek(&mut rt);
    rt.update(|s, _| s.dialog = true);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_peeking(), "still peeking on first frame when dialog opens");
    assert_dialog_above(&rt, "peek-shown first frame");
    settle(&mut rt, 1.0 / 60.0, 120);
    assert!(rt.state.sidebar.is_peeking(), "peek must stay active across settle under long hold");
    let peek_row = find(&rt, "row0");
    assert!(peek_row.opacity > 0.5 && peek_row.rect[0] + peek_row.rect[2] > 4.0, "peek row0 must stay visible");
    assert_dialog_above(&rt, "peek-shown settled");

    // 4. Peek -> click sidebar-toggle to dock (`Peek::Docked`) -> open Dialog (mid-spring & settled).
    rt.pointer_move(600.0, 300.0);
    rt.update(|s, _| {
        s.dialog = false;
        s.long_hold = false;
        s.sidebar.end_peek();
        s.sidebar.set_open(false);
    });
    settle(&mut rt, 1.0 / 60.0, 120);
    open_peek(&mut rt);
    let (tx, ty) = center(find(&rt, "sidebar-toggle").rect);
    rt.pointer_move(tx, ty);
    rt.pointer_down(tx, ty);
    rt.pointer_up(tx, ty);
    rt.frame(0.0);
    assert!(rt.state.sidebar.is_open() && !rt.state.sidebar.is_peeking(), "toggle click should dock from peek");
    rt.pointer_move(600.0, 300.0);
    rt.update(|s, _| s.dialog = true);
    rt.frame(1.0 / 60.0);
    assert_dialog_above(&rt, "peek-docked mid-spring");
    settle(&mut rt, 1.0 / 60.0, 120);
    assert_dialog_above(&rt, "peek-docked settled");

    // Clicking overlap coordinates inside the dialog must not reach the toggle or a background row.
    let dlg_r = find(&rt, "dlg-dialog").rect;
    let toggle_r = find(&rt, "sidebar-toggle").rect;
    let (dtx, dty) = center(toggle_r);
    assert!(
        dtx > dlg_r[0] && dtx < dlg_r[0] + dlg_r[2] && dty > dlg_r[1] && dty < dlg_r[1] + dlg_r[3],
        "docked toggle {toggle_r:?} must overlap dialog {dlg_r:?}"
    );
    rt.pointer_move(dtx, dty);
    rt.pointer_down(dtx, dty);
    rt.pointer_up(dtx, dty);
    rt.frame(1.0 / 60.0);
    assert!(rt.state.sidebar.is_open(), "clicking dialog over docked toggle must not collapse sidebar");
    assert!(rt.state.dialog, "clicking inside dialog must keep dialog open");

    let r1 = find(&rt, "row1").rect;
    let ox = (r1[0] + r1[2]).min(dlg_r[0] + dlg_r[2]) - 8.0;
    let oy = r1[1] + r1[3] * 0.5;
    assert!(
        ox > dlg_r[0] && ox > r1[0] && ox < r1[0] + r1[2] && oy > dlg_r[1] && oy < dlg_r[1] + dlg_r[3],
        "row1 {r1:?} must overlap dialog {dlg_r:?} at ({ox:.1}, {oy:.1})"
    );
    rt.pointer_move(ox, oy);
    rt.pointer_down(ox, oy);
    rt.pointer_up(ox, oy);
    rt.frame(1.0 / 60.0);
    assert_eq!(rt.state.picked, 0, "clicking dialog over row1 must not select row1");
    assert!(rt.state.closed.is_empty(), "clicking dialog over row1 must not close row1");
    assert!(rt.state.dialog, "clicking inside dialog over row1 must keep dialog open");
}
