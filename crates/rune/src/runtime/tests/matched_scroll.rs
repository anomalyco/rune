use super::*;
use crate::{Color, Key, Mods, ScrollSpec};

#[derive(Default)]
struct Viewer {
    open: bool,
    glide: u32,
}

/// A tile in a list scrolled out of its first rows, or open over it, outside the scroll.
fn view(s: &Viewer, _: &mut Cx<Viewer>) -> El {
    let tile = |size: f32| el().key("tile").matched("tile").size(size, size).fill(Color::WHITE);
    let slot = if s.open { el().key("held").size(40.0, 40.0) } else { tile(40.0) };
    let rows = col().key("rows").w_full().child(el().w_full().h(200.0)).child(slot).child(el().w_full().h(400.0));
    let list = col().key("list").size(300.0, 200.0).scroll(ScrollSpec { stick_bottom: false }).child(rows);
    let root = col().size(300.0, 200.0).child(list);
    if s.open { root.child(tile(160.0).absolute(100.0, 0.0)) } else { root }
}

fn close(s: &mut Viewer, _: &KeyEvent, _: &mut Tx) -> bool {
    s.open = false;
    true
}

#[test]
fn a_flight_home_after_an_earlier_commit_in_its_frame_starts_where_it_was_seen() {
    let mut rt = Runtime::new(Viewer::default(), view, (300.0, 200.0), Env::new(true, 1.0));
    rt.on_key = Some(close);
    rt.frame(0.0);
    rt.wheel(150.0, 100.0, -150.0);
    for _ in 0..30 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.presented("tile").expect("tile").0, [0.0, 50.0, 40.0, 40.0]);
    rt.update(|s, _| s.open = true);
    for _ in 0..120 { rt.frame(1.0 / 60.0); }
    assert_eq!(rt.presented("tile").expect("tile").0, [100.0, 0.0, 160.0, 160.0]);
    // A glide changes state each frame, so the frame commits it before routing the key that
    // closes the viewer: the flight home starts from the second commit.
    rt.update(|s, _| s.glide += 1);
    rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
    rt.frame(1.0 / 120.0);
    let first = rt.presented("tile").expect("tile").0;
    assert!(first[0] > 90.0 && first[1] > -10.0 && first[1] < 10.0, "starts where it showed open: {first:?}");
}

struct SidebarHover {
    hovered: usize,
    scroll_y: Option<f32>,
}

fn sidebar_view(s: &SidebarHover, _: &mut Cx<SidebarHover>) -> El {
    let mut rows = col().key("sidebar-rows").w_full();
    for i in 0..100usize {
        let mut row = el()
            .key(format!("row-{i}"))
            .w_full()
            .h(33.0)
            .on_hover(move |st: &mut SidebarHover| {
                st.hovered = i;
            });
        if s.hovered == i {
            row = row.child(
                el().key(format!("fill-{i}"))
                    .matched("hover")
                    .matched_motion(crate::Spring::new(0.095, 0.0))
                    .w_full()
                    .h_full()
                    .fill(Color::WHITE),
            );
        }
        rows = rows.child(row);
    }
    let list = col()
        .key("sidebar")
        .size(240.0, 800.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(rows);
    col().size(240.0, 800.0).child(list)
}

#[test]
fn chained_matched_flight_rematches_between_frames_in_scrolled_view_stay_in_bounds() {
    let scroll_y = 1737.0f32;
    let start_row = 55usize;
    let row_h = 33.0f32;
    let mut rt = Runtime::new(
        SidebarHover { hovered: start_row, scroll_y: Some(scroll_y) },
        sidebar_view,
        (240.0, 800.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.update(|s, tx| {
        if let Some(y) = s.scroll_y.take() {
            tx.instant();
            tx.scroll_to("sidebar", 0.0, y);
        }
    });
    rt.frame(1.0 / 60.0);
    rt.frame(0.5);

    let start_y = start_row as f32 * row_h - scroll_y;
    let initial = rt.presented(&format!("fill-{start_row}")).expect("initial fill").0;
    assert!((initial[1] - start_y).abs() < 0.5, "initial fill at expected scrolled y: {initial:?} vs {start_y}");

    let mut prev_y = initial[1];
    for step in 1..=15usize {
        let row = start_row + step;
        let target_y = row as f32 * row_h - scroll_y;
        rt.pointer_move(120.0, target_y + row_h * 0.5);
        // Simulate real-window frame timing: catch_up advances scene time before input commits
        // the re-match, then dt finishes the 60 Hz frame.
        rt.frame_split(0.012, 1.0 / 60.0 - 0.012);
        let cur = rt.presented(&format!("fill-{row}")).expect("flying fill").0;
        assert!(
            cur[1] >= start_y - 4.0 && cur[1] <= target_y + 4.0,
            "step {step} (row {row}): matched fill jumped out of [{start_y}, {target_y}]: prev_y={prev_y}, cur={cur:?}"
        );
        assert!(
            (cur[1] - prev_y).abs() < row_h * 2.0,
            "step {step} (row {row}): excessive per-frame jump from {prev_y} to {}",
            cur[1]
        );
        prev_y = cur[1];
    }

    for _ in 0..120 {
        rt.frame(1.0 / 60.0);
    }
    let final_row = start_row + 15;
    let final_y = final_row as f32 * row_h - scroll_y;
    let landed = rt.presented(&format!("fill-{final_row}")).expect("landed fill").0;
    assert!((landed[1] - final_y).abs() < 0.5, "landed cleanly at row {final_row}: {landed:?} vs {final_y}");
}
