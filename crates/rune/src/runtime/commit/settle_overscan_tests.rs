//! Tests for skipping resting memoized spans during settling commits (`Tx::settle`) and for
//! spreading offscreen overscan on freshly mounted, restored, or replaced bottom-pinned
//! `El::virtual_rows` lists across Frame 1 (visible + tight guard) and subsequent frames (`virtual_fill`).

use std::borrow::Cow;
use std::cell::RefCell;
use std::rc::Rc;

use rune_motion::Transition;

use super::*;
use crate::render::Instance;
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, memo, row, text};

fn assert_bit_exact<S: 'static>(memo_rt: &Runtime<S>, fresh_rt: &Runtime<S>, step: &str) {
    assert_eq!(memo_rt.animating, fresh_rt.animating, "{step}: animating mismatch");
    assert_eq!(memo_rt.tree.nodes.len(), fresh_rt.tree.nodes.len(), "{step}: node count");
    for (idx, (a, b)) in memo_rt.tree.nodes.iter().zip(&fresh_rt.tree.nodes).enumerate() {
        assert_eq!(a.id, b.id, "{step}: node[{idx}] id");
        assert_eq!(a.path, b.path, "{step}: node[{idx}] path");
        assert_eq!(a.local, b.local, "{step}: node[{idx}] local ({})", a.path);
        assert_eq!(a.scale_track(), b.scale_track(), "{step}: node[{idx}] scale_track ({})", a.path);
        assert_eq!(a.group_fade(), b.group_fade(), "{step}: node[{idx}] group_fade ({})", a.path);
    }

    let (ea, eb) = (memo_rt.elements(), fresh_rt.elements());
    assert_eq!(ea.len(), eb.len(), "{step}: ElementInfo count");
    for (i, (a, b)) in ea.iter().zip(&eb).enumerate() {
        assert_eq!(
            (&a.path, &a.key, a.exiting, a.rect, a.target, a.opacity.to_bits(), a.scale.to_bits(), a.moving),
            (&b.path, &b.key, b.exiting, b.rect, b.target, b.opacity.to_bits(), b.scale.to_bits(), b.moving),
            "{step}: ElementInfo[{i}] ({})",
            a.path,
        );
    }

    assert_eq!(memo_rt.instances.len(), fresh_rt.instances.len(), "{step}: instance count");
    let bytes_a: &[u8] = bytemuck::cast_slice::<Instance, u8>(&memo_rt.instances);
    let bytes_b: &[u8] = bytemuck::cast_slice::<Instance, u8>(&fresh_rt.instances);
    assert_eq!(bytes_a, bytes_b, "{step}: painted Instance bytes differ");
}

#[test]
fn settle_skips_clean_resting_memo_spans_and_snaps_animating_and_entering_spans() {
    struct State {
        use_memo: bool,
        tab: usize,
        banner_lit: bool,
        banner_scale: f32,
        show_toast: bool,
        stream: String,
    }

    fn maybe_memo(on: bool, id: &str, ver: impl std::hash::Hash, build: impl FnOnce() -> El) -> El {
        if on { memo(id, ver, build) } else { build().key(id) }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let sidebar = maybe_memo(s.use_memo, "sidebar", 0u32, || {
            col().w(120.0).h_full().padding(8.0).gap(6.0).fill(Color::p3(0.12, 0.14, 0.18)).children([
                el().key("s0").w_full().h(24.0).radius(4.0).fill(Color::p3(0.2, 0.25, 0.35)),
                el().key("s1").w_full().h(24.0).scale(1.05).opacity(0.85).fill(Color::p3(0.3, 0.2, 0.35)),
                text("Navigation").key("s2"),
            ])
        });

        let banner_fill = if s.banner_lit { Color::p3(0.9, 0.3, 0.2) } else { Color::p3(0.2, 0.4, 0.8) };
        let banner_scale = s.banner_scale;
        let banner = maybe_memo(s.use_memo, "banner", (s.banner_lit, banner_scale.to_bits()), move || {
            el().w_full().h(32.0).scale(banner_scale).fill(banner_fill).radius(6.0)
        });

        let toast = s.show_toast.then(|| {
            maybe_memo(s.use_memo, "toast", 1u32, || {
                el().w(120.0)
                    .h(28.0)
                    .fill(Color::p3(0.2, 0.7, 0.4))
                    .transition(Transition::opacity())
            })
        });

        let stream_text = s.stream.clone();
        let stream = maybe_memo(s.use_memo, "stream", stream_text.len(), move || {
            col().child(text(stream_text).key("reveal-line").reveal(0.25))
        });

        let body = col().key("body").grow(1.0).h_full().padding(8.0).gap(6.0)
            .child(banner)
            .children(toast)
            .child(stream)
            .child(el().key(format!("tab-{}", s.tab)).w_full().h(40.0).fill(Color::p3(0.15, 0.15, 0.15)));

        row().w_full().h_full().child(sidebar).child(body)
    }

    let make = |use_memo: bool| {
        Runtime::new(
            State {
                use_memo,
                tab: 0,
                banner_lit: false,
                banner_scale: 1.0,
                show_toast: false,
                stream: "hello".into(),
            },
            view,
            (400.0, 240.0),
            Env::new(true, 1.0),
        )
    };

    let mut memo_rt = make(true);
    let mut fresh_rt = make(false);
    memo_rt.frame(0.0);
    fresh_rt.frame(0.0);
    assert_bit_exact(&memo_rt, &fresh_rt, "initial");

    // Start animations inside three memoized subtrees while `sidebar` stays resting:
    // 1) `banner` springs its fill color and static scale,
    // 2) `toast` mounts with an opacity entrance (`PresencePhase::Entering`),
    // 3) `stream` appends new words with a word-reveal fade on interior child `reveal-line`.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, _| {
            s.banner_lit = true;
            s.banner_scale = 1.2;
            s.show_toast = true;
            s.stream.push_str(" world again");
        });
        rt.frame(1.0 / 60.0);
    }
    assert_bit_exact(&memo_rt, &fresh_rt, "mid-animation");

    let node_id = |rt: &Runtime<State>, key: &str| {
        rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some(key)).unwrap().id
    };
    let banner_id = node_id(&memo_rt, "banner");
    let toast_id = node_id(&memo_rt, "toast");
    let reveal_id = node_id(&memo_rt, "reveal-line");
    let sidebar_start = memo_rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("sidebar")).unwrap();

    assert!(memo_rt.scene.store().is_node_animating(banner_id), "banner must be mid-spring before settle");
    assert_ne!(memo_rt.scene.phase(toast_id), Some(PresencePhase::Present), "toast must still be Entering before settle");
    assert!(memo_rt.motion.reveal_fading(reveal_id), "reveal text must still be fading before settle");

    // Verify directly that `clean_apply_spans` includes the resting `sidebar` span while excluding
    // the animating `banner`, entering `toast`, and fading `reveal-line` nodes.
    {
        let core = memo_rt.core();
        let nodes = &core.tree.nodes;
        let reused = [memo_reuse::ReusedSpan {
            new_start: sidebar_start,
            old_start: sidebar_start,
            len: 4,
            same_path: true,
            moved: false,
        }];
        let mut spans = Vec::new();
        core.commit.clean_apply_spans(
            &core.tree,
            &core.scene,
            &core.motion,
            &HashMap::default(),
            nodes,
            &reused,
            true,
            |_| 0.0,
            &mut spans,
        );
        assert_eq!(spans.len(), 1, "resting sidebar memo span must be skipped");
        assert_eq!((spans[0].new_start, spans[0].len), (sidebar_start, 4));
    }

    // Switch tab with `tx.settle()` while `banner`, `toast`, and `stream` are all mid-motion.
    // Unchanged resting `sidebar` is skipped, while `banner`, `toast`, and `stream` MUST snap.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.tab = 1;
            tx.settle();
        });
        rt.frame(1.0 / 60.0);
    }

    assert!(!memo_rt.scene.store().is_node_animating(banner_id), "tx.settle must snap animating banner");
    assert_eq!(memo_rt.scene.get(banner_id, P_SCALE), Some(1.2), "banner static scale snapped to target");
    assert_eq!(memo_rt.scene.phase(toast_id), Some(PresencePhase::Present), "tx.settle must snap Entering toast");
    assert_eq!(
        memo_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("toast")).unwrap().opacity,
        1.0,
        "toast opacity snapped to 1.0",
    );
    assert!(!memo_rt.motion.reveal_fading(reveal_id), "tx.settle must snap fading word reveal");
    assert!(!memo_rt.animating, "runtime must be idle after tx.settle");
    assert_bit_exact(&memo_rt, &fresh_rt, "after-settle");
}

#[test]
fn settle_updates_ride_trailing_child_inside_memo_span_when_parent_widens() {
    struct State {
        use_memo: bool,
        width: f32,
        toggle_ride: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let badge = el()
            .size(20.0, 20.0)
            .absolute(10.0, 4.0)
            .ride_trailing()
            .fill(Color::p3(0.9, 0.4, 0.2));
        let card = if s.use_memo {
            memo("card", 0u32, move || badge)
        } else {
            badge.key("card")
        };
        let mut plain = el().key("plain").size(20.0, 20.0).absolute(12.0, 30.0).fill(Color::p3(0.2, 0.7, 0.5));
        if s.toggle_ride {
            plain = plain.ride_trailing();
        }
        el().key("host").size(s.width, 80.0).fill(Color::p3(0.15, 0.15, 0.2)).child(card).child(plain)
    }

    let mut memo_rt = Runtime::new(
        State { use_memo: true, width: 200.0, toggle_ride: true },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    let mut fresh_rt = Runtime::new(
        State { use_memo: false, width: 200.0, toggle_ride: true },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    memo_rt.frame(0.0);
    fresh_rt.frame(0.0);
    assert_bit_exact(&memo_rt, &fresh_rt, "ride-initial");

    // Widen parent by +100 px under `tx.settle()` while toggling `.ride_trailing()` off on `plain`.
    // `Scene::set_frame` on `host` rebases trailing children by +100 px; skipping `card` would
    // leave its scene X 100 px off its layout X (`10.0`).
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, tx| {
            s.width = 300.0;
            s.toggle_ride = false;
            tx.settle();
        });
        rt.frame(1.0 / 60.0);
    }

    let card = memo_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("card")).unwrap();
    assert!((card.rect[0] - 10.0).abs() < 1e-3, "ride_trailing child scene X must match layout X (10.0), got {:?}", card.rect);
    assert!((card.rect[0] - card.target[0]).abs() < 1e-3, "0 px offset between scene X and layout X");
    let plain = memo_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("plain")).unwrap();
    assert!((plain.rect[0] - 12.0).abs() < 1e-3, "plain child X must match layout X (12.0), got {:?}", plain.rect);
    assert_bit_exact(&memo_rt, &fresh_rt, "ride-after-settle");

    // Widen parent again on a normal animated commit: `plain` must not ride the trailing edge
    // now that `.ride_trailing()` was toggled off on the settled commit above.
    for rt in [&mut memo_rt, &mut fresh_rt] {
        rt.update(|s, _| s.width = 360.0);
        rt.frame(1.0 / 60.0);
    }
    let plain2 = memo_rt.elements().into_iter().find(|e| e.key.as_deref() == Some("plain")).unwrap();
    assert!((plain2.rect[0] - 12.0).abs() < 1e-3, "toggled-off ride_trailing must stay at 12.0, got {:?}", plain2.rect);
    assert_bit_exact(&memo_rt, &fresh_rt, "ride-after-widen");
}

#[test]
fn pinned_virtual_rows_fresh_settle_defers_offscreen_overscan_to_frame_2_without_scroll_jump() {
    struct Tabs {
        tab: usize,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    const COUNT: usize = 100;
    const VIEW_H: f32 = 500.0;
    const EST: f32 = 50.0;

    // Offscreen overscan rows (80..90) measure taller (80 pt) than the 50 pt estimate so Frame 2
    // shifts `st.max` significantly when they mount; bottom-pinning must still keep visible rows
    // pixel-locked with 0 px scroll jump.
    fn row_height(i: usize) -> f32 {
        if (80..90).contains(&i) { 80.0 } else { 50.0 }
    }

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.25)
            .virtual_rows(
                COUNT,
                EST,
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, i| {
                    built.borrow_mut().push((tab, i));
                    el().w_full().h(row_height(i)).fill(Color::WHITE)
                },
            );
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    let visible_rows = |rt: &Runtime<Tabs>, tab: usize| -> Vec<(String, [f32; 4])> {
        let prefix = format!("t{tab}-r");
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&prefix)) && e.visible[3] > 0.0)
            .map(|e| (e.key.unwrap(), e.rect))
            .collect()
    };

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(Tabs { tab: 0, built: built.clone() }, view, (300.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    // Let Tab 0 settle so its measured heights get parked when switching away.
    while rt.frame(1.0 / 120.0) {}

    // 1. Fresh mount of Tab 1 via `tx.settle()`.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    let anim_f1 = rt.frame(1.0 / 120.0);

    let list_path = "scroll-1/rows-1";
    let (_, pinned1, range1, uncovered1, needs1) = {
        let v = &rt.core().commit.virtuals[list_path];
        let (off, pin) = rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v);
        (off, pin, v.range.clone(), v.viewport_uncovered(off, pin), v.needs_window(off, pin))
    };
    let vis_f1 = visible_rows(&rt, 1);

    assert!(pinned1, "Tab 1 must stay bottom-pinned");
    assert!(!uncovered1, "Frame 1 must cover 100% of the visible viewport");
    assert!(vis_f1.first().unwrap().1[1] <= 0.5, "top of viewport covered: {:?}", vis_f1.first());
    let last_rect = vis_f1.last().unwrap().1;
    assert!((last_rect[1] + last_rect[3] - VIEW_H).abs() < 0.5, "bottom row aligned to viewport foot: {last_rect:?}");
    // 10 visible rows (90..100) + 1 guard row (89) = 11 rows; full 0.5 vp overscan mounts more.
    assert!(range1.len() <= 12, "Frame 1 must defer offscreen overscan rows: mounted {range1:?}");
    assert!(needs1, "deferred offscreen overscan must report needs_window at end of Frame 1");
    assert!(anim_f1, "virtual_fill must schedule Frame 2 to mount remaining overscan");

    // Frame 2 fills the remaining offscreen overscan via Remount with 0 px scroll jump.
    built.borrow_mut().clear();
    let rebuilds_before = rt.stats.rebuilds;
    let remounts_before = rt.stats.remounts;
    let anim_f2 = rt.frame(1.0 / 120.0);
    let built_f2: Vec<usize> = built.borrow().iter().filter(|&&(t, _)| t == 1).map(|&(_, i)| i).collect();

    assert_eq!(rt.stats.rebuilds, rebuilds_before, "Frame 2 overscan fill must stay on Remount, not Rebuild");
    assert!(rt.stats.remounts > remounts_before, "Frame 2 must run a virtual Remount");
    assert!(!built_f2.is_empty(), "Frame 2 must build the deferred offscreen overscan rows");
    assert!(
        built_f2.iter().all(|&i| i < range1.start),
        "Frame 2 must only build rows above Frame 1's mounted range ({range1:?}), built {built_f2:?}",
    );

    let (range2, needs2, unfilled2) = {
        let v = &rt.core().commit.virtuals[list_path];
        let (off, pin) = rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v);
        (v.range.clone(), v.needs_window(off, pin), v.unfilled(off, pin))
    };
    assert!(range2.len() > range1.len(), "Frame 2 expanded overscan: {range1:?} -> {range2:?}");
    assert!(!needs2 && unfilled2 == 0, "overscan filled after Frame 2: needs={needs2} unfilled={unfilled2}");
    assert!(!anim_f2, "runtime must settle idle after Frame 2 overscan fill");

    let vis_f2 = visible_rows(&rt, 1);
    assert_eq!(vis_f1.len(), vis_f2.len(), "visible row count unchanged on Frame 2");
    for ((k1, r1), (k2, r2)) in vis_f1.iter().zip(&vis_f2) {
        assert_eq!(k1, k2, "visible row identity unchanged");
        assert!((r1[1] - r2[1]).abs() < 1e-3, "0 px scroll jump on {k1}: Frame 1 y={} vs Frame 2 y={}", r1[1], r2[1]);
        assert!((r1[3] - r2[3]).abs() < 1e-3, "visible row height unchanged on {k1}");
    }

    // 2. Switching back to parked Tab 0 via `tx.settle()` restores its cached heights and STILL
    // spreads offscreen overscan across Frame 1 (visible + guard) and Frame 2 (Remount).
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle();
    });
    let anim_r1 = rt.frame(1.0 / 120.0);
    let path0 = "scroll-0/rows-0";
    let (range_r1, uncovered_r1, needs_r1) = {
        let v = &rt.core().commit.virtuals[path0];
        let (off, pin) = rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v);
        (v.range.clone(), v.viewport_uncovered(off, pin), v.needs_window(off, pin))
    };
    let vis_r1 = visible_rows(&rt, 0);
    assert!(!uncovered_r1, "restored Tab 0 Frame 1 must cover 100% of visible viewport");
    assert!(range_r1.len() <= 12, "restored Tab 0 Frame 1 defers offscreen overscan: {range_r1:?}");
    assert!(needs_r1 && anim_r1, "restored Tab 0 schedules Frame 2 overscan fill");

    let anim_r2 = rt.frame(1.0 / 120.0);
    let range_r2 = rt.core().commit.virtuals[path0].range.clone();
    let vis_r2 = visible_rows(&rt, 0);
    assert!(range_r2.len() > range_r1.len(), "restored Tab 0 Frame 2 filled overscan: {range_r1:?} -> {range_r2:?}");
    assert!(!anim_r2, "restored Tab 0 settles idle after Frame 2");
    for ((k1, r1), (k2, r2)) in vis_r1.iter().zip(&vis_r2) {
        assert_eq!(k1, k2);
        assert!((r1[1] - r2[1]).abs() < 1e-3, "restored Tab 0 0 px scroll jump on {k1}: {} vs {}", r1[1], r2[1]);
    }
}

#[test]
fn pinned_virtual_rows_default_overscan_fills_32_row_floor_incrementally_and_builds_zero_after_settle() {
    struct State {
        tab: usize,
        tick: u32,
        built: Rc<RefCell<Vec<usize>>>,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        // Default overscan (no `.virtual_overscan(...)` override) keeps the 32-row floor for
        // compact 30 pt rows (32 * 30 = 960 pt <= 1200 pt ceiling).
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                100,
                30.0,
                move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &State, i| {
                    let built = built.clone();
                    memo(format!("t{tab}-r{i}"), 0u32, move || {
                        built.borrow_mut().push(i);
                        el().w_full().h(30.0).fill(Color::WHITE)
                    })
                },
            );
        col()
            .w_full()
            .h_full()
            .child(text(format!("tick {}", s.tick)).h(0.0))
            .child(col().key(format!("scroll-{tab}")).size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(list))
    }

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(State { tab: 0, tick: 0, built: built.clone() }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Switch to Tab 1 with `tx.settle()`: Frame 1 mounts visible (10) + guard (1) = 11 rows (< 32).
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let path1 = "#0/scroll-1/rows-1";
    let range1 = rt.core().commit.virtuals[path1].range.clone();
    assert_eq!(range1, 89..100, "Frame 1 mounts 10 visible + 1 guard row: {range1:?}");
    assert!(anim_f1, "Frame 1 must schedule incremental fill for deferred 32-row floor");

    // Frames 2..N (`Remount` with `SelectBudget::PinnedFill`) fill at most 0.5 vp (5 rows = 150 pt)
    // per frame until reaching `68..100`, never dumping all 21 remaining rows in Frame 2.
    let rebuilds1 = rt.stats.rebuilds;
    let mut prev_start = range1.start;
    let mut fill_frames = 0usize;
    loop {
        built.borrow_mut().clear();
        let remounts_before = rt.stats.remounts;
        let anim = rt.frame(1.0 / 120.0);
        fill_frames += 1;
        let range = rt.core().commit.virtuals[path1].range.clone();
        assert_eq!(rt.stats.rebuilds, rebuilds1, "fill frame {fill_frames} must stay on Remount");
        assert!(rt.stats.remounts > remounts_before, "fill frame {fill_frames} must run Remount");
        assert!(range.start < prev_start, "strict upward progress on fill frame {fill_frames}: {prev_start} -> {}", range.start);
        assert!(built.borrow().len() <= 5, "fill frame {fill_frames} budgeted to <= 0.5 vp (5 rows), built {:?}", *built.borrow());
        prev_start = range.start;
        if !anim {
            assert_eq!(range, 68..100, "settled fill reaches full 32-row pinned floor");
            break;
        }
        assert!(fill_frames < 12, "fill must settle well within FILL_FRAMES");
    }
    assert_eq!(fill_frames, 5, "21 deferred 30 pt rows fill across 5 frames (5+5+5+5+1)");

    // Next unrelated commit builds 0 new rows.
    built.borrow_mut().clear();
    rt.update(|s, _| s.tick += 1);
    let anim_after = rt.frame(1.0 / 120.0);
    assert!(built.borrow().is_empty(), "unrelated commit after settle must build 0 rows, built {:?}", *built.borrow());
    assert_eq!(rt.core().commit.virtuals[path1].range, 68..100);
    assert!(!anim_after);

    // Switch to Tab 2 with `tx.settle()` and run a non-committing `content_height()` probe between
    // Frame 1 and Frame 2: the probe must not swallow `PinnedFill::Deferred`.
    rt.update(|s, tx| {
        s.tab = 2;
        tx.settle();
    });
    assert!(rt.frame(1.0 / 120.0));
    let path2 = "#0/scroll-2/rows-2";
    assert_eq!(rt.core().commit.virtuals[path2].range, 89..100);
    assert!(rt.content_height() > 0.0);
    let rebuilds2 = rt.stats.rebuilds;
    let remounts2 = rt.stats.remounts;
    let anim_p2 = rt.frame(1.0 / 120.0);
    assert_eq!(rt.stats.rebuilds, rebuilds2, "Frame 2 after probe must stay on Remount");
    assert!(rt.stats.remounts > remounts2, "non-committing content_height probe must not swallow Frame 2 Remount");
    assert_eq!(rt.core().commit.virtuals[path2].range, 84..100, "Frame 2 fills 0.5 vp (5 rows)");
    assert!(anim_p2, "more fill frames remain after Frame 2");
    for _ in 0..8 {
        if !rt.frame(1.0 / 120.0) { break; }
    }
    assert_eq!(rt.stats.rebuilds, rebuilds2, "remaining fill frames stay on Remount");
    assert_eq!(rt.core().commit.virtuals[path2].range, 68..100);
}

#[test]
fn pinned_virtual_rows_zero_edge_overscan_still_fills_on_frame_2() {
    struct Tabs {
        tab: usize,
    }

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.0)
            .virtual_rows(
                100,
                50.0,
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, _| el().w_full().h(50.0).fill(Color::WHITE),
            );
        col().key(format!("scroll-{tab}")).size(300.0, 500.0).scroll(ScrollSpec { stick_bottom: true }).child(list)
    }

    let mut rt = Runtime::new(Tabs { tab: 0 }, view, (300.0, 500.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let path1 = "scroll-1/rows-1";
    let range1 = rt.core().commit.virtuals[path1].range.clone();
    assert_eq!(range1, 89..100, "Frame 1 mounts 10 visible + 1 guard row under virtual_overscan(0.5, 0.0)");
    assert!(anim_f1, "edge == 0.0 must still schedule Frame 2 when overscan was deferred");

    let anim_f2 = rt.frame(1.0 / 120.0);
    let range2 = rt.core().commit.virtuals[path1].range.clone();
    assert_eq!(range2, 85..100, "Frame 2 fills full 0.5 vp overscan even with edge == 0.0");
    assert!(!anim_f2, "settles idle after Frame 2");
}

#[test]
fn pinned_virtual_rows_fresh_settle_retries_when_visible_rows_measure_short() {
    struct Tabs {
        tab: usize,
    }

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.25)
            .virtual_rows(
                80,
                100.0, // deliberately 3.3x taller than real 30 pt rows
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, _| el().w_full().h(30.0).fill(Color::WHITE),
            );
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    let mut rt = Runtime::new(Tabs { tab: 0 }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    rt.frame(1.0 / 120.0);

    let v = &rt.core().commit.virtuals["scroll-1/rows-1"];
    let (off, pin) = rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v);
    assert!(pin);
    assert!(!v.viewport_uncovered(off, pin), "short-measuring rows must retry on Frame 1 with zero blank gap");
    let vis: Vec<_> = rt
        .elements()
        .into_iter()
        .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with("t1-r")) && e.visible[3] > 0.0)
        .collect();
    assert_eq!(vis.len(), 10, "all 10 visible 30 pt rows mounted in 300 pt viewport");
    assert!(vis.first().unwrap().rect[1] <= 0.5);
    assert!((vis.last().unwrap().rect[1] + vis.last().unwrap().rect[3] - 300.0).abs() < 0.5);
}

#[test]
fn pinned_virtual_rows_zero_overscan_and_in_place_settle_stay_idle() {
    struct State {
        tab: usize,
        tick: u32,
        overscan: (f32, f32),
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(s.overscan.0, s.overscan.1)
            .virtual_rows(
                80,
                50.0,
                move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &State, _| el().w_full().h(50.0).fill(Color::WHITE),
            );
        col().w_full().h_full()
            .child(text(format!("tick {}", s.tick)).h(0.0))
            .child(col().key(format!("scroll-{tab}")).size(300.0, 300.0).scroll(ScrollSpec { stick_bottom: true }).child(list))
    }

    // 1) Zero overscan on fresh `tx.settle()` mounts exact visible rows and asks for 0 extra frames.
    let mut rt = Runtime::new(State { tab: 0, tick: 0, overscan: (0.0, 0.0) }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    assert!(!rt.frame(1.0 / 120.0), "zero overscan needs no Frame 2 fill");
    assert_eq!(rt.core().commit.virtuals["#0/scroll-1/rows-1"].range, 74..80);

    // 2) In-place `tx.settle()` on an already-mounted pinned list keeps its existing overscan
    // without culling and re-mounting rows.
    let mut rt2 = Runtime::new(State { tab: 0, tick: 0, overscan: (0.5, 0.25) }, view, (300.0, 300.0), Env::new(true, 1.0));
    rt2.frame(0.0);
    while rt2.frame(1.0 / 120.0) {}
    let full_range = rt2.core().commit.virtuals["#0/scroll-0/rows-0"].range.clone();
    assert_eq!(full_range, 71..80);

    rt2.update(|s, tx| {
        s.tick += 1;
        tx.settle();
    });
    assert!(!rt2.frame(1.0 / 120.0), "in-place tx.settle on already-mounted pinned list stays idle");
    assert_eq!(rt2.core().commit.virtuals["#0/scroll-0/rows-0"].range, full_range);
}

#[test]
fn pinned_virtual_rows_tall_rows_cap_floor_and_fill_incrementally_with_zero_scroll_jump() {
    struct State {
        tab: usize,
        tick: u32,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    const COUNT: usize = 60;
    const VIEW_H: f32 = 600.0;
    const EST: f32 = 350.0;

    // Offscreen overscan rows (50..57) measure taller (400 pt) than the 350 pt estimate and
    // taller than the 0.5 vp (300 pt) per-frame budget, exercising both >=1 row/frame forward
    // progress and 0 px scroll jump as max_offset shifts upward on each fill frame.
    fn row_height(i: usize) -> f32 {
        if (50..57).contains(&i) { 400.0 } else { 350.0 }
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        // Default overscan (no override): pixel floor ceiling caps tall rows far below 32.
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                COUNT,
                EST,
                move |_: &State, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &State, i| {
                    let built = built.clone();
                    memo(format!("t{tab}-r{i}"), 0u32, move || {
                        built.borrow_mut().push((tab, i));
                        el().w_full().h(row_height(i)).fill(Color::WHITE)
                    })
                },
            );
        col()
            .w_full()
            .h_full()
            .child(text(format!("tick {}", s.tick)).h(0.0))
            .child(col().key(format!("scroll-{tab}")).size(300.0, VIEW_H).scroll(ScrollSpec { stick_bottom: true }).child(list))
    }

    let visible_rows = |rt: &Runtime<State>, tab: usize| -> Vec<(String, [f32; 4])> {
        let prefix = format!("t{tab}-r");
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&prefix)) && e.visible[3] > 0.0)
            .map(|e| (e.key.unwrap(), e.rect))
            .collect()
    };

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(State { tab: 0, tick: 0, built: built.clone() }, view, (300.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // 1) Tab 1 switch via tx.settle(): Frame 1 mounts visible (58..60) + guard (57) = 3 rows.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let path1 = "#0/scroll-1/rows-1";
    let range1 = rt.core().commit.virtuals[path1].range.clone();
    let vis_f1 = visible_rows(&rt, 1);
    assert_eq!(range1, 57..60, "Frame 1 mounts visible + 1 guard tall row: {range1:?}");
    assert!(anim_f1, "Frame 1 schedules incremental Remount fill");
    assert_eq!(vis_f1.len(), 2, "two 350 pt rows cover the 600 pt viewport");

    // Frames 2..3 fill 1 tall row per frame via Remount with 0 px scroll jump on every frame.
    let rebuilds1 = rt.stats.rebuilds;
    let mut prev_start = range1.start;
    let mut fill_frames = 0usize;
    loop {
        built.borrow_mut().clear();
        let remounts_before = rt.stats.remounts;
        let anim = rt.frame(1.0 / 120.0);
        fill_frames += 1;
        let range = rt.core().commit.virtuals[path1].range.clone();
        let built_now: Vec<usize> = built.borrow().iter().filter(|&&(t, _)| t == 1).map(|&(_, i)| i).collect();
        assert_eq!(rt.stats.rebuilds, rebuilds1, "tall fill frame {fill_frames} must stay on Remount");
        assert!(rt.stats.remounts > remounts_before, "tall fill frame {fill_frames} must run Remount");
        assert_eq!(built_now.len(), 1, "each tall row > 0.5 vp mounts 1 row per frame: {built_now:?}");
        assert_eq!(range.start, prev_start - 1, "strict 1-row upward progress on frame {fill_frames}");
        let vis_now = visible_rows(&rt, 1);
        assert_eq!(vis_now.len(), vis_f1.len());
        for ((k1, r1), (k2, r2)) in vis_f1.iter().zip(&vis_now) {
            assert_eq!(k1, k2);
            assert!((r1[1] - r2[1]).abs() < 1e-3, "0 px scroll jump on {k1} frame {fill_frames}: {} vs {}", r1[1], r2[1]);
        }
        prev_start = range.start;
        if !anim {
            assert_eq!(range, 55..60, "settled tall window caps at 5 rows instead of 32");
            break;
        }
        assert!(fill_frames < 6, "tall fill must settle promptly");
    }
    assert_eq!(fill_frames, 2, "2 deferred tall overscan rows fill across 2 frames");

    // 2) An unrelated non-settling Rebuild mid-fill preserves incremental PinnedFill budgeting
    //    instead of dumping all remaining deferred rows in one commit.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 2;
        tx.settle();
    });
    assert!(rt.frame(1.0 / 120.0));
    let path2 = "#0/scroll-2/rows-2";
    assert_eq!(rt.core().commit.virtuals[path2].range, 57..60);

    built.borrow_mut().clear();
    rt.update(|s, _| s.tick += 1);
    let anim_mid = rt.frame(1.0 / 120.0);
    let built_mid: Vec<usize> = built.borrow().iter().filter(|&&(t, _)| t == 2).map(|&(_, i)| i).collect();
    assert_eq!(rt.core().commit.virtuals[path2].range, 56..60, "mid-fill Rebuild still budgets to 1 tall row");
    assert_eq!(built_mid, [56], "mid-fill Rebuild builds only the single budgeted row");
    assert!(anim_mid, "remaining deferred row still scheduled");

    let anim_done = rt.frame(1.0 / 120.0);
    assert_eq!(rt.core().commit.virtuals[path2].range, 55..60);
    assert!(!anim_done, "settles idle once remaining row mounts");
}

#[test]
fn pinned_virtual_rows_final_batch_shrink_rearms_fill_and_live_append_stays_flush() {
    // Part 1: Final fill batch row measures shorter than estimate (80 pt vs 110 pt), opening room
    // for row 89 under the 1200 pt floor ceiling. Verifying -> Deferred must mount row 89 on the
    // next Remount instead of stopping 1 row early at 90..100.
    struct ShrinkState {
        tab: usize,
    }

    fn shrink_view(s: &ShrinkState, _: &mut Cx<ShrinkState>) -> El {
        let tab = s.tab;
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                100,
                110.0,
                move |_: &ShrinkState, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &ShrinkState, i| {
                    let h = if i == 90 { 80.0 } else { 110.0 };
                    el().w_full().h(h).fill(Color::WHITE)
                },
            );
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    let mut rt_shrink = Runtime::new(ShrinkState { tab: 0 }, shrink_view, (300.0, 300.0), Env::new(true, 1.0));
    rt_shrink.frame(0.0);
    while rt_shrink.frame(1.0 / 120.0) {}

    rt_shrink.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    assert!(rt_shrink.frame(1.0 / 120.0));
    let shrink_path = "scroll-1/rows-1";
    assert_eq!(rt_shrink.core().commit.virtuals[shrink_path].range, 96..100);
    let rebuilds0 = rt_shrink.stats.rebuilds;
    let mut saw_90 = false;
    let mut frames = 0usize;
    loop {
        let anim = rt_shrink.frame(1.0 / 120.0);
        frames += 1;
        let range = rt_shrink.core().commit.virtuals[shrink_path].range.clone();
        assert_eq!(rt_shrink.stats.rebuilds, rebuilds0, "shrink fill frame {frames} stays on Remount");
        if range == (90..100) {
            saw_90 = true;
            assert!(anim, "shrinking row 90 (80 pt vs 110 pt est) must re-arm fill for row 89");
        }
        if !anim {
            assert_eq!(range, 89..100, "re-armed fill must reach 89..100, not stop early at 90..100");
            break;
        }
        assert!(frames < 12, "shrink fill must settle within FILL_FRAMES");
    }
    assert!(saw_90, "fill visited pre-shrink boundary 90..100 before re-arming for 89..100");
    assert_eq!(rt_shrink.core().commit.virtuals[shrink_path].unfilled(0.0, true), 0);

    // Part 2: Live streaming append both mid-fill (keeps incremental upward budgeting while
    // mounting the newly appended tail row flush at the viewport foot) and after settle (mounts
    // only the appended row and stays idle).
    struct StreamState {
        tab: usize,
        count: usize,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    fn stream_view(s: &StreamState, _: &mut Cx<StreamState>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_rows(
                s.count,
                30.0,
                move |_: &StreamState, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &StreamState, i| {
                    let built = built.clone();
                    memo(format!("t{tab}-r{i}"), 0u32, move || {
                        built.borrow_mut().push((tab, i));
                        el().w_full().h(30.0).fill(Color::WHITE)
                    })
                },
            );
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, 300.0)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(
        StreamState { tab: 0, count: 100, built: built.clone() },
        stream_view,
        (300.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Switch to Tab 1 via tx.settle(): Frame 1 mounts 89..100 and defers remaining floor rows.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    assert!(rt.frame(1.0 / 120.0));
    let stream_path = "scroll-1/rows-1";
    assert_eq!(rt.core().commit.virtuals[stream_path].range, 89..100);

    // Mid-fill append: mounts row 100 flush at bottom + budgets upward fill to 5 rows (84..101).
    built.borrow_mut().clear();
    rt.update(|s, tx| { s.count = 101; tx.instant(); });
    let anim_mid = rt.frame(1.0 / 120.0);
    let built_mid: Vec<usize> = built.borrow().iter().filter(|&&(t, _)| t == 1).map(|&(_, i)| i).collect();
    assert_eq!(rt.core().commit.virtuals[stream_path].range, 84..101, "mid-fill append budgets upward fill");
    assert_eq!(built_mid, [84, 85, 86, 87, 88, 100], "mid-fill append builds 5 upward rows + appended tail row");
    assert!(anim_mid, "remaining deferred rows still scheduled");
    let tail_mid = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t1-r100")).expect("appended row");
    assert!((tail_mid.rect[1] + tail_mid.rect[3] - 300.0).abs() < 0.5, "mid-fill appended tail sits flush at viewport foot: {:?}", tail_mid.rect);

    // Settle remaining deferred fill frames -> 69..101 (32 rows).
    for _ in 0..8 {
        if !rt.frame(1.0 / 120.0) { break; }
    }
    assert_eq!(rt.core().commit.virtuals[stream_path].range, 69..101);

    // Settled append: mounts only row 101 flush at bottom and stays idle.
    built.borrow_mut().clear();
    rt.update(|s, tx| { s.count = 102; tx.instant(); });
    let anim_settled = rt.frame(1.0 / 120.0);
    let built_settled: Vec<usize> = built.borrow().iter().filter(|&&(t, _)| t == 1).map(|&(_, i)| i).collect();
    assert_eq!(rt.core().commit.virtuals[stream_path].range, 70..102);
    assert_eq!(built_settled, [101], "settled append builds only the new tail row");
    assert!(!anim_settled, "settled append stays idle");
    let tail_settled = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("t1-r101")).expect("settled appended row");
    assert!((tail_settled.rect[1] + tail_settled.rect[3] - 300.0).abs() < 0.5, "settled appended tail sits flush at viewport foot: {:?}", tail_settled.rect);
}

#[test]
fn unpinned_virtual_rows_settle_keep_scroll_defers_overscan_to_remount_with_zero_jump() {
    struct Tabs {
        tab: usize,
        built: Rc<RefCell<Vec<(usize, usize)>>>,
    }

    const VIEW_H: f32 = 300.0;
    const ROW_H: f32 = 30.0;

    fn view(s: &Tabs, _: &mut Cx<Tabs>) -> El {
        let tab = s.tab;
        let built = s.built.clone();
        let list = col()
            .key(format!("rows-{tab}"))
            .w_full()
            .growth(GrowthSpec::default())
            .virtual_overscan(0.5, 0.25)
            .virtual_rows(
                100,
                ROW_H,
                move |_: &Tabs, i| Cow::Owned(format!("t{tab}-r{i}")),
                move |_: &Tabs, i| {
                    let built = built.clone();
                    memo(format!("t{tab}-r{i}"), 0u32, move || {
                        built.borrow_mut().push((tab, i));
                        el().w_full().h(ROW_H).fill(Color::WHITE)
                    })
                },
            );
        col()
            .key(format!("scroll-{tab}"))
            .size(300.0, VIEW_H)
            .scroll(ScrollSpec { stick_bottom: true })
            .child(list)
    }

    let visible_rows = |rt: &Runtime<Tabs>, tab: usize| -> Vec<(String, [f32; 4])> {
        let prefix = format!("t{tab}-r");
        rt.elements()
            .into_iter()
            .filter(|e| e.key.as_deref().is_some_and(|k| k.starts_with(&prefix)) && e.visible[3] > 0.0)
            .map(|e| (e.key.unwrap(), e.rect))
            .collect()
    };

    let built = Rc::new(RefCell::new(Vec::new()));
    let mut rt = Runtime::new(Tabs { tab: 0, built: built.clone() }, view, (300.0, VIEW_H), Env::new(true, 1.0));
    rt.frame(0.0);
    while rt.frame(1.0 / 120.0) {}

    // Scroll Tab 0 mid-history so row 40 sits at y = 30 pt (unpinned).
    rt.update(|_, tx| tx.scroll_key_to("t0-r40", 30.0));
    while rt.frame(1.0 / 120.0) {}
    let path0 = "scroll-0/rows-0";
    let (_, pinned0) = {
        let v = &rt.core().commit.virtuals[path0];
        rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v)
    };
    assert!(!pinned0, "Tab 0 must be scrolled up (unpinned) before switching away");

    // Switch to Tab 1 (bottom-pinned), parking Tab 0's heights.
    rt.update(|s, tx| {
        s.tab = 1;
        tx.settle();
    });
    while rt.frame(1.0 / 120.0) {}

    // Return to scrolled-up Tab 0 with `tx.settle_keep_scroll()` + `tx.scroll_key_to`:
    // Frame 0 uses SelectBudget::UnpinnedFirst -> mounts strictly visible + 1 guard row per side.
    built.borrow_mut().clear();
    rt.update(|s, tx| {
        s.tab = 0;
        tx.settle_keep_scroll();
        tx.scroll_key_to("t0-r40", 30.0);
    });
    let anim_f1 = rt.frame(1.0 / 120.0);
    let (pinned_r1, range_r1, uncovered_r1, needs_r1) = {
        let v = &rt.core().commit.virtuals[path0];
        let (off, pin) = rt.core().tree.virtual_window_offset(&rt.core().scroll.scrolls, v);
        (pin, v.range.clone(), v.viewport_uncovered(off, pin), v.needs_window(off, pin))
    };
    let vis_f1 = visible_rows(&rt, 0);
    assert!(!pinned_r1, "Tab 0 stays unpinned on return");
    assert!(!uncovered_r1, "Frame 0 must cover 100% of the visible viewport");
    assert!(
        range_r1.len() <= 13,
        "Frame 0 must defer offscreen ±0.5 vp overscan on scrolled-up tab switch: mounted {range_r1:?}",
    );
    assert!(needs_r1 && anim_f1, "deferred unpinned overscan must schedule virtual_fill Frame 1");

    // Frame 1 hydrates ±0.5 vp overscan via Remount (zero view rebuilds, 0 px scroll jump) and settles.
    let rebuilds_before = rt.stats.rebuilds;
    let remounts_before = rt.stats.remounts;
    let anim_f2 = rt.frame(1.0 / 120.0);
    let range_r2 = rt.core().commit.virtuals[path0].range.clone();
    let vis_f2 = visible_rows(&rt, 0);
    assert_eq!(rt.stats.rebuilds, rebuilds_before, "overscan hydration stays on Remount, not Rebuild");
    assert!(rt.stats.remounts > remounts_before, "Frame 1 runs a virtual Remount");
    assert!(range_r2.len() > range_r1.len(), "Frame 1 expanded overscan: {range_r1:?} -> {range_r2:?}");
    assert!(!anim_f2, "unpinned tab switch settles idle once ±0.5 vp overscan is filled");
    assert_eq!(vis_f1.len(), vis_f2.len());
    for ((k1, r1), (k2, r2)) in vis_f1.iter().zip(&vis_f2) {
        assert_eq!(k1, k2);
        assert!((r1[1] - r2[1]).abs() < 1e-3, "0 px scroll jump on {k1}: {} vs {}", r1[1], r2[1]);
    }
}
