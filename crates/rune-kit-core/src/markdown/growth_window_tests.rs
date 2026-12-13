//! Frame-by-frame headless regression tests for [`Markdown::windowed`] under bottom-pinned
//! `.growth(...)` containers (`anomalyco/rune#6903`).

use std::borrow::Cow;
use std::fmt::Write as _;

use rune::runtime::ElementInfo;
use rune::{AppSpec, Cx, Env, GrowthSpec, Runtime, ScrollSpec, WheelEvent};

use super::*;

const VIEW_W: f32 = 480.0;
const VIEW_H: f32 = 240.0;
const DT: f64 = 1.0 / 60.0;
const FRAMES: usize = 660;
const MAX_MOUNTED: usize = 40;

fn make_paragraphs(start: usize, count: usize) -> String {
    let mut out = String::new();
    for i in start..start + count {
        writeln!(
            out,
            "Paragraph block {i:03} with steady prose for bottom-pinned growth windowing verification.\n"
        )
        .unwrap();
    }
    out
}

fn is_direct_child(child_path: &str, parent_path: &str) -> bool {
    child_path
        .strip_prefix(parent_path)
        .and_then(|rest| rest.strip_prefix('/'))
        .is_some_and(|tail| !tail.is_empty() && !tail.contains('/'))
}

fn check_windowed_frame(els: &[ElementInfo], label: &str, frame: usize, allow_eager: bool) {
    let md_exiting = els
        .iter()
        .filter(|e| e.exiting && e.path.contains("/md"))
        .count();
    assert_eq!(
        md_exiting, 0,
        "{label} frame {frame}: expected 0 exiting ghosts under md, found {md_exiting}"
    );

    let Some(vblocks) = els
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("vblocks"))
    else {
        assert!(allow_eager, "{label} frame {frame}: expected vblocks to be mounted");
        return;
    };

    let mounted_rows: Vec<&ElementInfo> = els
        .iter()
        .filter(|e| !e.exiting && is_direct_child(&e.path, &vblocks.path))
        .collect();
    assert!(
        mounted_rows.len() <= MAX_MOUNTED,
        "{label} frame {frame}: mounted vblocks rows {} exceeded bound {MAX_MOUNTED}",
        mounted_rows.len()
    );

    if vblocks.visible[3] > 1.0 {
        let vis_rows: Vec<&ElementInfo> = mounted_rows
            .iter()
            .copied()
            .filter(|e| e.visible[3] > 0.0 && e.opacity > 0.01)
            .collect();
        assert!(
            !vis_rows.is_empty(),
            "{label} frame {frame}: blank frame! vblocks visible={:?} rect={:?} mounted={}",
            vblocks.visible,
            vblocks.rect,
            mounted_rows.len()
        );
        if vblocks.visible[3] >= 40.0 {
            let vis_top = vblocks.visible[1];
            let vis_bot = vblocks.visible[1] + vblocks.visible[3];
            let rows_top = vis_rows.iter().map(|e| e.visible[1]).fold(f32::INFINITY, f32::min);
            let rows_bot = vis_rows
                .iter()
                .map(|e| e.visible[1] + e.visible[3])
                .fold(f32::NEG_INFINITY, f32::max);
            assert!(
                rows_top <= vis_top + 28.0 && rows_bot >= vis_bot - 28.0,
                "{label} frame {frame}: uncovered gap in vblocks visible=[{vis_top:.1}..{vis_bot:.1}] rows=[{rows_top:.1}..{rows_bot:.1}] mounted={}",
                mounted_rows.len()
            );
        }
    }
}

/// Test 1: Single large append (110 paragraphs) under `stick_bottom` + `Growth`.
#[test]
fn windowed_markdown_large_append_under_bottom_pinned_growth_never_blanks() {
    struct State {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("feed").w_full().growth(GrowthSpec::default()).child(
                col().key("msg").w_full().child(
                    Markdown::new(s.src.as_str()).key("md").windowed(true).render(&s.style),
                ),
            ),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { src: make_paragraphs(0, 1), style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..30 {
        if !rt.frame(DT) {
            break;
        }
    }

    rt.update(|s, tx| {
        s.src.push_str(&make_paragraphs(1, 109));
        tx.animated();
    });

    for f in 0..FRAMES {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "large_append", f, false);
        if !anim && f > 60 {
            break;
        }
    }

    let els = rt.elements();
    assert!(
        els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
        "settled bottom-pinned viewport must show final paragraph b109"
    );
}

/// Test 2: Windowed Markdown nested inside outer `virtual_rows` + `Growth` with a tall settled
/// history row (`R_0 = 500 pt`).
#[test]
fn windowed_markdown_nested_in_outer_virtual_rows_growth_with_tall_history_row() {
    struct State {
        turns: Vec<String>,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col()
                .key("turns")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    s.turns.len(),
                    120.0,
                    |_: &State, i| Cow::Owned(format!("turn-{i}")),
                    |s: &State, i| {
                        if i == 0 {
                            col().key("turn-0").w_full().h(500.0).child(text("Settled history row R0"))
                        } else {
                            col().key(format!("turn-{i}")).w_full().child(
                                Markdown::new(s.turns[i].as_str())
                                    .key("md")
                                    .windowed(true)
                                    .render(&s.style),
                            )
                        }
                    },
                ),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { turns: vec!["history".to_owned()], style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..30 {
        if !rt.frame(DT) {
            break;
        }
    }

    rt.update(|s, tx| {
        s.turns.push(make_paragraphs(0, 110));
        tx.animated();
    });

    for f in 0..FRAMES {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "nested_outer_virtual_rows", f, false);
        if !anim && f > 60 {
            break;
        }
    }

    let els = rt.elements();
    assert!(
        els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
        "nested bottom-pinned viewport must settle on final paragraph b109"
    );
}

/// Test 3: 10 streaming bursts during active `Growth` + progressive word `reveal(0.12)`.
#[test]
fn windowed_markdown_streaming_bursts_during_active_growth_with_reveal() {
    struct State {
        src: String,
        streaming: bool,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("feed").w_full().growth(GrowthSpec::default()).child(
                col().key("msg").w_full().child(
                    Markdown::new(s.src.as_str())
                        .key("md")
                        .streaming(s.streaming)
                        .reveal(0.12)
                        .windowed(true)
                        .render(&s.style),
                ),
            ),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { src: make_paragraphs(0, 11), streaming: true, style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut bursts_sent = 1usize;
    for f in 0..FRAMES {
        if bursts_sent < 10 && f > 0 && f % 6 == 0 {
            let start = bursts_sent * 11;
            rt.update(|s, tx| {
                s.src.push_str(&make_paragraphs(start, 11));
                tx.animated();
            });
            bursts_sent += 1;
        } else if bursts_sent == 10 && f == 66 {
            rt.update(|s, tx| {
                s.streaming = false;
                tx.animated();
            });
        }
        let anim = rt.frame(DT);
        let els = rt.elements();
        let allow_eager = bursts_sent * 11 <= render::WINDOW_BLOCKS_MIN;
        check_windowed_frame(&els, "streaming_bursts_reveal", f, allow_eager);
        if !anim && f > 120 {
            break;
        }
    }

    let els = rt.elements();
    assert!(
        els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
        "streaming bursts with reveal must settle on final paragraph b109"
    );
}

/// Test 5: Stream finalization mid-growth (`windowed(false) -> windowed(true)` at frame 18),
/// covering both default headless runtime and desktop `motion_needs_cause` mode.
#[test]
fn windowed_markdown_stream_finalization_mid_growth_default_and_desktop_mode() {
    struct State {
        src: String,
        windowed: bool,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col()
                .key("feed")
                .w_full()
                .growth(GrowthSpec::default())
                .child(el().key("hist").w_full().h(500.0))
                .child(
                    col().key("msg").w_full().child(
                        Markdown::new(s.src.as_str())
                            .key("md")
                            .windowed(s.windowed)
                            .render(&s.style),
                    ),
                ),
        )
    }

    for desktop in [false, true] {
        let label = if desktop { "finalize_desktop" } else { "finalize_default" };
        let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
        let init_state = State { src: make_paragraphs(0, 1), windowed: false, style };
        let mut rt = if desktop {
            AppSpec::without_init("finalize-test", (VIEW_W, VIEW_H), view)
                .with_state(init_state)
                .headless_runtime((VIEW_W, VIEW_H), Env::new(true, 1.0))
        } else {
            Runtime::new(init_state, view, (VIEW_W, VIEW_H), Env::new(true, 1.0))
        };

        rt.frame(0.0);
        for _ in 0..30 {
            if !rt.frame(DT) {
                break;
            }
        }

        rt.update(|s, tx| {
            s.src.push_str(&make_paragraphs(1, 109));
            tx.animated();
        });

        let mut anim_frames_after_cut = 0usize;
        for f in 0..FRAMES {
            if f == 18 {
                rt.update(|s, tx| {
                    s.windowed = true;
                    tx.animated();
                });
            }
            let anim = rt.frame(DT);
            let els = rt.elements();
            check_windowed_frame(&els, label, f, f < 18);
            if f > 18 && anim {
                anim_frames_after_cut += 1;
            }
            if !anim && f > 60 {
                break;
            }
        }

        assert!(
            anim_frames_after_cut >= 20,
            "{label}: outer Growth must continue smoothly after mid-growth windowing cut instead of snapping (only {anim_frames_after_cut} animated frames)"
        );
        let els = rt.elements();
        assert!(
            els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
            "{label}: must settle showing final paragraph b109"
        );
    }
}

/// Test 6: Unpinned reading position holds steady across appends, then returning to bottom resumes
/// bottom-pinned growth tracking without blank frames.
#[test]
fn windowed_markdown_growth_unpinned_reading_and_return_to_bottom() {
    struct State {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("feed").w_full().growth(GrowthSpec::default()).child(
                col().key("msg").w_full().child(
                    Markdown::new(s.src.as_str()).key("md").windowed(true).render(&s.style),
                ),
            ),
        )
    }

    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { src: make_paragraphs(0, 80), style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..60 {
        if !rt.frame(DT) {
            break;
        }
    }

    // Scroll up into history so the viewport detaches from bottom.
    for _ in 0..8 {
        rt.wheel_event(WheelEvent::new(0.0, 120.0).at(VIEW_W * 0.5, VIEW_H * 0.5));
        rt.frame(DT);
    }
    for _ in 0..90 {
        if !rt.frame(DT) {
            break;
        }
    }

    let els_mid = rt.elements();
    let vblocks_mid = els_mid
        .iter()
        .find(|e| !e.exiting && e.key.as_deref() == Some("vblocks"))
        .expect("vblocks mounted while reading mid-document");
    let anchor_before = els_mid
        .iter()
        .find(|e| {
            !e.exiting
                && is_direct_child(&e.path, &vblocks_mid.path)
                && e.visible[3] > 8.0
        })
        .expect("visible block while reading mid-document");
    let anchor_key = anchor_before.key.clone().unwrap();
    let anchor_y = anchor_before.rect[1];
    assert_ne!(anchor_key, "b79", "wheel scroll-up must detach from the bottom block");

    // Append 30 more paragraphs while unpinned: reading position must remain stable and never blank.
    rt.update(|s, tx| {
        s.src.push_str(&make_paragraphs(80, 30));
        tx.animated();
    });
    for f in 0..120 {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "unpinned_append", f, false);
        let cur = els
            .iter()
            .find(|e| !e.exiting && e.key.as_deref() == Some(anchor_key.as_str()))
            .unwrap_or_else(|| panic!("frame {f}: anchor {anchor_key} stayed mounted while reading"));
        assert!(
            (cur.rect[1] - anchor_y).abs() < 2.0,
            "frame {f}: anchor {anchor_key} drifted from {anchor_y:.1} to {:.1}",
            cur.rect[1]
        );
        if !anim && f > 15 {
            break;
        }
    }

    // Return to bottom, then append 30 more paragraphs under active bottom-pinned Growth.
    rt.update(|_, tx| tx.scroll_to_bottom("vp"));
    for f in 0..180 {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "return_to_bottom", f, false);
        if !anim && f > 15 {
            break;
        }
    }

    rt.update(|s, tx| {
        s.src.push_str(&make_paragraphs(110, 30));
        tx.animated();
    });
    for f in 0..FRAMES {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "re_pinned_growth", f, false);
        if !anim && f > 60 {
            break;
        }
    }

    let els = rt.elements();
    assert!(
        els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b139") && e.visible[3] > 0.0),
        "returning to bottom and appending must settle on final paragraph b139"
    );
}

fn make_table_rows(rows: usize, prefix: &str) -> String {
    let mut out = String::from("| Key | Value | Score |\n| :--- | :---: | ---: |\n");
    for i in 0..rows {
        writeln!(out, "| {prefix}row-{i:03} | {prefix}val-{i:03} | {i} |").unwrap();
    }
    out
}

/// Regression test (P1): a tall `400 pt` header inside the same `.growth(...)` row above an
/// already-windowed block list or GFM table (where `g.h > new v.extent()`) must still project
/// pre-layout on Frame 0 without blank frames or hitting `Pass::Forced` full mounting.
#[test]
fn windowed_markdown_tall_header_above_list_appends_without_blank_or_forced_remount() {
    struct State {
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(
            col().key("feed").w_full().growth(GrowthSpec::default()).child(
                col()
                    .key("msg")
                    .w_full()
                    .child(el().key("hdr").w_full().h(400.0))
                    .child(
                        Markdown::new(s.src.as_str()).key("md").windowed(true).render(&s.style),
                    ),
            ),
        )
    }

    // 1. Tall 400 pt header above windowed Markdown block list: 33 -> 43 (where g.h > v.extent()),
    //    then 43 -> 110 paragraphs.
    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { src: make_paragraphs(0, 33), style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..60 {
        if !rt.frame(DT) {
            break;
        }
    }

    rt.update(|s, tx| {
        s.src.push_str(&make_paragraphs(33, 10));
        tx.animated();
    });
    for f in 0..240 {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "tall_header_blocks_33_to_43", f, false);
        if !anim && f > 30 {
            break;
        }
    }
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some("b42") && e.visible[3] > 0.0),
        "tall header block list (33->43) must settle showing b42"
    );

    rt.update(|s, tx| {
        s.src.push_str(&make_paragraphs(43, 67));
        tx.animated();
    });
    for f in 0..FRAMES {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "tall_header_blocks_43_to_110", f, false);
        if !anim && f > 60 {
            break;
        }
    }
    assert!(
        rt.elements()
            .iter()
            .any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
        "tall header block list (43->110) must settle showing b109"
    );

    // 2. Tall 400 pt header above windowed GFM table: 33 -> 43 rows (where g.h > v.extent()),
    //    then 43 -> 100 rows.
    let table_style = MarkdownStyle::neutral(true).table_full_width(true).text_width(VIEW_W);
    let mut table_rt = Runtime::new(
        State { src: make_table_rows(33, "t-"), style: table_style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    table_rt.frame(0.0);
    for _ in 0..60 {
        if !table_rt.frame(DT) {
            break;
        }
    }

    for (next_rows, label) in [(43usize, "tall_header_table_33_to_43"), (100usize, "tall_header_table_43_to_100")] {
        table_rt.update(|s, tx| {
            s.src = make_table_rows(next_rows, "t-");
            tx.animated();
        });
        for f in 0..FRAMES {
            let anim = table_rt.frame(DT);
            let els = table_rt.elements();
            let md_exiting = els.iter().filter(|e| e.exiting && e.path.contains("/md")).count();
            assert_eq!(md_exiting, 0, "{label} frame {f}: expected 0 exiting ghosts");
            let vrows = els
                .iter()
                .find(|e| !e.exiting && e.key.as_deref() == Some("vrows"))
                .unwrap_or_else(|| panic!("{label} frame {f}: expected vrows mounted"));
            let mounted_rows: Vec<&ElementInfo> = els
                .iter()
                .filter(|e| !e.exiting && is_direct_child(&e.path, &vrows.path))
                .collect();
            assert!(
                mounted_rows.len() <= MAX_MOUNTED,
                "{label} frame {f}: mounted vrows {} exceeded bound {MAX_MOUNTED}",
                mounted_rows.len()
            );
            if vrows.visible[3] > 1.0 {
                let vis_rows: Vec<&ElementInfo> = mounted_rows
                    .iter()
                    .copied()
                    .filter(|e| e.visible[3] > 0.0 && e.opacity > 0.01)
                    .collect();
                assert!(!vis_rows.is_empty(), "{label} frame {f}: blank table frame");
            }
            if !anim && f > 60 {
                break;
            }
        }
        let last_key = format!("vr{}", next_rows - 1);
        assert!(
            table_rt
                .elements()
                .iter()
                .any(|e| !e.exiting && e.key.as_deref() == Some(last_key.as_str()) && e.visible[3] > 0.0),
            "{label}: must settle showing {last_key}"
        );
    }
}

/// Regression test (P1): simultaneously removing a tall preceding row and appending windowed
/// Markdown in the same commit keeps `PreApply` vertical shift aligned with the newly closing row.
#[test]
fn windowed_markdown_simultaneous_preceding_row_removal_and_append() {
    struct State {
        show_prev: bool,
        src: String,
        style: MarkdownStyle,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut feed = col().key("feed").w_full().growth(GrowthSpec::default());
        if s.show_prev {
            feed = feed.child(el().key("prev").w_full().h(400.0));
        }
        feed = feed.child(
            col().key("msg").w_full().child(
                Markdown::new(s.src.as_str()).key("md").windowed(true).render(&s.style),
            ),
        );
        col().key("vp").size(VIEW_W, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(feed)
    }

    let style = MarkdownStyle::neutral(true).text_width(VIEW_W);
    let mut rt = Runtime::new(
        State { show_prev: true, src: make_paragraphs(0, 1), style },
        view,
        (VIEW_W, VIEW_H),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    for _ in 0..30 {
        if !rt.frame(DT) {
            break;
        }
    }

    rt.update(|s, tx| {
        s.show_prev = false;
        s.src.push_str(&make_paragraphs(1, 109));
        tx.animated();
    });

    for f in 0..FRAMES {
        let anim = rt.frame(DT);
        let els = rt.elements();
        check_windowed_frame(&els, "simultaneous_remove_and_append", f, false);
        if !anim && f > 60 {
            break;
        }
    }

    let els = rt.elements();
    assert!(
        els.iter().any(|e| !e.exiting && e.key.as_deref() == Some("b109") && e.visible[3] > 0.0),
        "simultaneous preceding-row removal + windowed append must settle showing b109"
    );
}
