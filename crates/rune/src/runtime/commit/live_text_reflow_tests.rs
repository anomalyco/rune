//! Deterministic regression tests for `El::live_text_reflow` and `LiveText::set_instant`
//! (dynamic box sizing, wrapped reflow, layout springs, Reduce Motion, zero-layout same-width
//! fast path, and ancestor-chain incremental relayout).

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

use crate::color::Color;
use crate::el::{Align, Side, TextCold, TextSpec, col, el, row, text};
use crate::runtime::types::Node;
use crate::{Cx, El, Env, LiveText, Runtime, Span, Spring, TextCase, TextStyle, Tx};

const PILL_BG: Color = Color { r: 0.2, g: 0.24, b: 0.3, a: 1.0 };
const INK: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };
const BADGE: Color = Color { r: 0.35, g: 0.65, b: 0.95, a: 1.0 };
const DT: f64 = 1.0 / 60.0;

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn find_node<'a, S: 'static>(rt: &'a Runtime<S>, key: &str) -> &'a Node {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing node {key:?}"))
}

fn settle<S: 'static>(rt: &mut Runtime<S>, max_frames: usize) -> usize {
    let mut frames = 0;
    while frames < max_frames {
        frames += 1;
        if !rt.frame(DT) {
            break;
        }
    }
    frames
}

#[test]
fn size_invariants_hold() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<Node>(), 144, "Node must remain 144 bytes");
    assert_eq!(std::mem::size_of::<TextSpec>(), 112, "TextSpec must remain 112 bytes");
    assert!(std::mem::size_of::<TextCold>() <= 96, "TextCold must remain <= 96 bytes");
}

#[test]
fn plain_live_text_keeps_fixed_placeholder_box_without_layout() {
    struct S {
        status: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .w(400.0)
            .h(48.0)
            .child(
                row()
                    .key("pill")
                    .px(10.0)
                    .fill(PILL_BG)
                    .child(text("Idle").key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK).live_text(&s.status)),
            )
            .child(el().key("right").size(16.0, 16.0).fill(BADGE))
    }

    let status = LiveText::new("Idle");
    let mut rt = Runtime::new(S { status: status.clone() }, view, (400.0, 48.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let initial_pill = rect_of(&rt, "pill");
    let initial_right = rect_of(&rt, "right");
    let commits0 = rt.stats.commits;
    let layout_gen0 = rt.core().frame.live_layout_gen;
    rt.stats.layout_nodes = 0;

    assert!(status.set("Agent inspecting everything right now"));
    assert!(!rt.frame(DT), "fixed-box live_text must not start layout springs");
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.stats.layout_nodes, 0, "fixed-box live_text must not run Taffy");
    assert_eq!(rt.core().frame.live_layout_gen, layout_gen0);
    assert_eq!(rect_of(&rt, "pill"), initial_pill);
    assert_eq!(rect_of(&rt, "right"), initial_right);
}

#[test]
fn same_width_and_fixed_size_reflow_updates_stay_on_zero_layout_fast_path() {
    struct S {
        clock: LiveText,
        boxed: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mono = TextStyle::new(13.0, 400.0).mono().features("'tnum' 1");
        row()
            .w(400.0)
            .h(64.0)
            .gap(8.0)
            .child(text("00:00").key("clock").font(mono).color(INK).live_text_reflow(&s.clock))
            .child(
                text("hi")
                    .key("boxed")
                    .size(120.0, 40.0)
                    .wrap()
                    .font(TextStyle::new(13.0, 400.0))
                    .color(INK)
                    .live_text_reflow(&s.boxed),
            )
    }

    let clock = LiveText::new("00:00");
    let boxed = LiveText::new("hi");
    let mut rt = Runtime::new(
        S { clock: clock.clone(), boxed: boxed.clone() },
        view,
        (400.0, 64.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let layout_gen0 = rt.core().frame.live_layout_gen;

    for tick in ["00:01", "00:02", "12:34", "98:76"] {
        rt.stats.layout_nodes = 0;
        assert!(clock.set(tick));
        assert!(!rt.frame(DT), "equal-width tick {tick} must not animate layout");
        assert_eq!(rt.stats.commits, commits0);
        assert_eq!(rt.stats.layout_nodes, 0, "equal-width tick {tick} must skip Taffy");
        assert_eq!(rt.core().frame.live_layout_gen, layout_gen0);
        assert_eq!(find_node(&rt, "clock").text().unwrap().content, tick);
    }

    // Explicit definite `size(w, h)` outside a baseline row also skips Taffy.
    rt.stats.layout_nodes = 0;
    assert!(boxed.set("A much longer sentence that wraps strictly inside its definite 120x40 box"));
    assert!(!rt.frame(DT));
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rt.stats.layout_nodes, 0, "definite width+height live_text_reflow must skip Taffy");
    assert_eq!(rt.core().frame.live_layout_gen, layout_gen0);
}

#[test]
fn hugging_pill_grows_shrinks_and_moves_sibling_with_spring_and_zero_view_calls() {
    struct S {
        status: LiveText,
        tick: u32,
        builds: Arc<AtomicUsize>,
    }
    fn build_row(label: &str, live: Option<&LiveText>) -> El {
        let mut t = text(label)
            .key("lbl")
            .font(TextStyle::new(13.0, 400.0))
            .color(INK);
        if let Some(lt) = live {
            t = t.live_text_reflow(lt);
        }
        row()
            .key("outer")
            .w(500.0)
            .h(48.0)
            .gap(6.0)
            .child(row().key("pill").px(10.0).fill(PILL_BG).motion(Spring::snappy(0.25, 0.0)).child(t))
            .child(el().key("right").size(16.0, 16.0).fill(BADGE).motion(Spring::snappy(0.25, 0.0)))
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        let _tick = s.tick;
        build_row("Idle", Some(&s.status))
    }
    fn ref_view(s: &String, _: &mut Cx<String>) -> El {
        build_row(s, None)
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let status = LiveText::new("Idle");
    let mut rt = Runtime::new(
        S { status: status.clone(), tick: 0, builds: builds.clone() },
        view,
        (500.0, 48.0),
        Env::new(true, 1.0),
    );
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    let commits0 = rt.stats.commits;
    let w_idle = rect_of(&rt, "pill")[2];
    let rx_idle = rect_of(&rt, "right")[0];

    let mut ref_long = Runtime::new("Agent inspecting".to_owned(), ref_view, (500.0, 48.0), Env::new(true, 1.0));
    ref_long.frame(0.0);
    let want_long_w = rect_of(&ref_long, "pill")[2];
    let want_long_rx = rect_of(&ref_long, "right")[0];
    assert!(want_long_w > w_idle + 20.0, "expected growing width: idle={w_idle}, long={want_long_w}");

    // Grow with default spring motion: changes over >1 frame and sibling moves on the same frames.
    assert!(status.set("Agent inspecting"));
    let mut widths = Vec::new();
    let mut right_xs = Vec::new();
    let mut moving_frames = 0usize;
    for _ in 0..180 {
        let anim = rt.frame(DT);
        widths.push(rect_of(&rt, "pill")[2]);
        right_xs.push(rect_of(&rt, "right")[0]);
        if anim {
            moving_frames += 1;
        } else {
            break;
        }
    }
    assert_eq!(builds.load(Ordering::Relaxed), 1, "view must run zero extra times");
    assert_eq!(rt.stats.commits, commits0, "commits must stay unchanged");
    assert!(moving_frames > 2, "pill width should animate over multiple frames, got {moving_frames}");
    assert!(
        widths.iter().any(|&w| w > w_idle + 1.0 && w < want_long_w - 1.0),
        "expected intermediate pill widths during spring: {widths:?}"
    );
    for (&w, &rx) in widths.iter().zip(&right_xs) {
        assert!(
            ((rx - rx_idle) - (w - w_idle)).abs() < 0.75,
            "right sibling must glide with pill width: w={w} (from {w_idle}), rx={rx} (from {rx_idle})"
        );
    }
    let settled_long_w = rect_of(&rt, "pill")[2];
    let settled_long_rx = rect_of(&rt, "right")[0];
    assert!(
        (settled_long_w - want_long_w).abs() < 0.5,
        "settled pill width {settled_long_w} != ref {want_long_w}"
    );
    assert!(
        (settled_long_rx - want_long_rx).abs() < 0.5,
        "settled sibling x {settled_long_rx} != ref {want_long_rx}"
    );

    // Shrink smoothly to a shorter string.
    let mut ref_short = Runtime::new("OK".to_owned(), ref_view, (500.0, 48.0), Env::new(true, 1.0));
    ref_short.frame(0.0);
    let want_short_w = rect_of(&ref_short, "pill")[2];
    assert!(status.set("OK"));
    let shrink_frames = settle(&mut rt, 180);
    assert!(shrink_frames > 2, "shrinking should also animate: {shrink_frames}");
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(rt.stats.commits, commits0);
    assert!(
        (rect_of(&rt, "pill")[2] - want_short_w).abs() < 0.5,
        "shrunk pill width {} != ref {want_short_w}",
        rect_of(&rt, "pill")[2]
    );

    // An unrelated view rebuild still passing placeholder "Idle" preserves the live string's width.
    rt.update(|s, _| s.tick += 1);
    rt.frame(DT);
    assert_eq!(builds.load(Ordering::Relaxed), 2);
    assert!(
        (rect_of(&rt, "pill")[2] - want_short_w).abs() < 0.5,
        "unrelated rebuild must seed live text width: got {}, want {want_short_w}",
        rect_of(&rt, "pill")[2]
    );

    // Initial mount where LiveText differs from placeholder lands directly at live text's width.
    let preset = LiveText::new("Agent inspecting");
    let mut rt_preset = Runtime::new(
        S { status: preset, tick: 0, builds: Arc::new(AtomicUsize::new(0)) },
        view,
        (500.0, 48.0),
        Env::new(true, 1.0),
    );
    rt_preset.frame(0.0);
    assert!(
        (rect_of(&rt_preset, "pill")[2] - want_long_w).abs() < 0.5,
        "initial mount width {} != ref {want_long_w}",
        rect_of(&rt_preset, "pill")[2]
    );
}

#[test]
fn set_instant_and_reduce_motion_land_in_one_frame_and_snap_in_flight_spring() {
    struct S {
        status: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        row()
            .w(500.0)
            .h(48.0)
            .gap(6.0)
            .child(
                row()
                    .key("pill")
                    .px(10.0)
                    .fill(PILL_BG)
                    .motion(Spring::snappy(0.25, 0.0))
                    .child(text("Idle").key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK).live_text_reflow(&s.status)),
            )
            .child(el().key("right").size(16.0, 16.0).fill(BADGE).motion(Spring::snappy(0.25, 0.0)))
    }

    let status = LiveText::new("Idle");
    assert!(!status.set("Idle"), "equal initial set must return false");
    assert!(!status.set_instant("Idle"), "equal initial set_instant must return false");

    let mut rt = Runtime::new(S { status: status.clone() }, view, (500.0, 48.0), Env::new(true, 1.0));
    rt.set_system_reduced_motion(false);
    rt.frame(0.0);
    let w_idle = rect_of(&rt, "pill")[2];
    let commits0 = rt.stats.commits;

    // `set_instant` lands in a single frame with zero animation.
    assert!(status.set_instant("Agent inspecting"));
    assert!(!status.set_instant("Agent inspecting"), "duplicate instant must return false");
    assert!(!status.set("Agent inspecting"), "equal set after instant must return false");
    assert!(!rt.frame(DT), "set_instant must land in one frame");
    assert_eq!(rt.stats.commits, commits0);
    let w_long = rect_of(&rt, "pill")[2];
    assert!(w_long > w_idle + 20.0);

    // Mid-flight snap: `set` starts a spring, `set_instant` with the same string snaps it.
    assert!(status.set("Idle"));
    assert!(rt.frame(DT), "set must start spring");
    let mid_w = rect_of(&rt, "pill")[2];
    assert!(mid_w > w_idle + 1.0 && mid_w < w_long - 1.0, "expected mid-flight width, got {mid_w}");
    assert!(status.set_instant("Idle"), "set_instant after set must wake to snap");
    assert!(!rt.frame(DT), "mid-flight set_instant must snap immediately");
    assert!((rect_of(&rt, "pill")[2] - w_idle).abs() < 0.01);

    // Reduce Motion lands regular `set` in one frame.
    rt.set_system_reduced_motion(true);
    rt.frame(DT);
    let commits1 = rt.stats.commits;
    assert!(status.set("Agent inspecting"));
    assert!(!rt.frame(DT), "Reduce Motion must land live_text_reflow in one frame");
    assert_eq!(rt.stats.commits, commits1);
    assert!((rect_of(&rt, "pill")[2] - w_long).abs() < 0.01);
}

#[test]
fn wrapped_max_lines_text_reflows_height_moves_sibling_below_and_keeps_cache_bounded() {
    struct S {
        caption: LiveText,
        builds: Arc<AtomicUsize>,
    }
    const LONG: &str = "First line of a status message followed by a second line and a third line and overflow words beyond the clamp";
    fn build_col(label: &str, live: Option<&LiveText>) -> El {
        let mut cap = text(label)
            .key("cap")
            .w_full()
            .max_lines(3)
            .font(TextStyle::new(13.0, 400.0).lh(18.0))
            .color(INK);
        if let Some(lt) = live {
            cap = cap.live_text_reflow(lt);
        }
        col()
            .w(140.0)
            .h(200.0)
            .gap(4.0)
            .child(cap)
            .child(el().key("below").size(40.0, 20.0).fill(BADGE))
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        build_col("One", Some(&s.caption))
    }
    fn ref_view(s: &String, _: &mut Cx<String>) -> El {
        build_col(s, None)
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let caption = LiveText::new("One");
    let mut rt = Runtime::new(
        S { caption: caption.clone(), builds: builds.clone() },
        view,
        (140.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let h1 = rect_of(&rt, "cap")[3];
    let y1 = rect_of(&rt, "below")[1];
    let cached_before = rt.core().text.cached_layout_count();

    let mut ref_three = Runtime::new(LONG.to_owned(), ref_view, (140.0, 200.0), Env::new(true, 1.0));
    ref_three.frame(0.0);
    let want_h3 = rect_of(&ref_three, "cap")[3];
    let want_y3 = rect_of(&ref_three, "below")[1];
    assert!(want_h3 > h1 * 2.5, "expected 3-line height ({want_h3}) > 2.5x 1-line ({h1})");

    assert!(caption.set_instant(LONG));
    assert!(!rt.frame(DT));
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(rt.stats.commits, commits0);
    let h3 = rect_of(&rt, "cap")[3];
    let y3 = rect_of(&rt, "below")[1];
    assert!((h3 - want_h3).abs() < 0.5, "got h3={h3}, want {want_h3}");
    assert!((y3 - want_y3).abs() < 0.5, "got y3={y3}, want {want_y3}");
    assert!(((y3 - y1) - (h3 - h1)).abs() < 0.5, "sibling below must shift by exact height delta");
    assert!(find_node(&rt, "cap").elided.is_some(), "overflowing 3-line text must elide");

    // Shrink back to a single line: elision clears and sibling returns.
    assert!(caption.set_instant("One"));
    assert!(!rt.frame(DT));
    assert_eq!(builds.load(Ordering::Relaxed), 1);
    assert_eq!(rt.stats.commits, commits0);
    assert!((rect_of(&rt, "cap")[3] - h1).abs() < 0.5);
    assert!((rect_of(&rt, "below")[1] - y1).abs() < 0.5);
    assert!(find_node(&rt, "cap").elided.is_none(), "elision must clear when back on 1 line");
    assert_eq!(
        rt.core().text.cached_layout_count(),
        cached_before,
        "live_text_reflow updates must not grow shared commit layout cache"
    );
}

#[test]
fn thousand_node_view_relays_out_only_ancestor_chain() {
    struct S {
        status: LiveText,
        fixed_slot: bool,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let pill = row()
            .key("pill")
            .px(8.0)
            .fill(PILL_BG)
            .child(text("Idle").key("lbl").font(TextStyle::new(12.0, 400.0)).color(INK).live_text_reflow(&s.status));
        let slot = if s.fixed_slot {
            row().key("slot").size(300.0, 32.0).child(pill)
        } else {
            row().key("slot").child(pill)
        };
        let mut list = col().w(400.0).h(800.0).child(slot);
        for i in 0..500 {
            list = list.child(
                row()
                    .key(format!("r{i}"))
                    .size(200.0, 12.0)
                    .child(el().size(10.0, 10.0).fill(BADGE)),
            );
        }
        list
    }

    for fixed_slot in [true, false] {
        let status = LiveText::new("Idle");
        let mut rt = Runtime::new(S { status: status.clone(), fixed_slot }, view, (400.0, 800.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(rt.core().tree.nodes.len() > 1000, "test view must exceed 1,000 nodes");
        let w0 = rect_of(&rt, "pill")[2];
        let commits0 = rt.stats.commits;
        rt.stats.layout_nodes = 0;

        assert!(status.set_instant("Agent inspecting"));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);
        assert!(rect_of(&rt, "pill")[2] > w0 + 15.0);
        assert!(
            rt.stats.layout_nodes > 0 && rt.stats.layout_nodes <= 16,
            "fixed_slot={fixed_slot}: expected only ancestor chain laid out (got {} of {} nodes)",
            rt.stats.layout_nodes,
            rt.core().tree.nodes.len()
        );
    }
}

#[test]
fn live_text_reflow_supports_text_case_and_live_only_and_degrades_on_conflicts() {
    struct S {
        cased: LiveText,
        conflict: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .w(400.0)
            .h(120.0)
            .child(
                row()
                    .key("pill")
                    .px(6.0)
                    .child(
                        text("ok")
                            .key("cased")
                            .text_case(TextCase::Uppercase)
                            .font(TextStyle::new(13.0, 400.0))
                            .color(INK)
                            .live_text_reflow(&s.cased),
                    ),
            )
            .child(
                text("rich")
                    .key("rich")
                    .spans([Span { color: Some(BADGE), ..Span::new(0, 4) }])
                    .live_text_reflow(&s.conflict),
            )
            .child(text("secret").key("secret").secure().live_text_reflow(&s.conflict))
            .child(el().key("box").size(20.0, 20.0).live_text_reflow(&s.conflict))
    }

    let cased = LiveText::new("ok");
    let conflict = LiveText::new("ignored");
    let mut rt = Runtime::new(
        S { cased: cased.clone(), conflict: conflict.clone() },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(true);
    rt.frame(0.0);
    let w0 = rect_of(&rt, "pill")[2];
    assert_eq!(find_node(&rt, "cased").text().unwrap().content, "OK");
    assert_eq!(find_node(&rt, "rich").text().unwrap().content, "rich");
    assert!(find_node(&rt, "rich").text().unwrap().cold.live.is_none());
    assert!(!find_node(&rt, "rich").text().unwrap().cold.live_reflow);
    assert!(find_node(&rt, "secret").text().unwrap().cold.live.is_none());

    // Update inside a `Tx::live_only` callback without triggering a debug stale-view warning.
    rt.update(|s, tx: &mut Tx| {
        s.cased.set_instant("wide status");
        tx.live_only();
    });
    rt.frame(DT);
    assert_eq!(find_node(&rt, "cased").text().unwrap().content, "WIDE STATUS");
    assert!(rect_of(&rt, "pill")[2] > w0 + 20.0);
    #[cfg(debug_assertions)]
    assert!(
        rt.live_only_warnings().is_empty(),
        "live_text_reflow in Tx::live_only must not warn: {:?}",
        rt.live_only_warnings()
    );
}

#[test]
fn exiting_live_text_and_reflow_nodes_survive_layout_store_compaction() {
    struct S {
        show: bool,
        plain: LiveText,
        reflow: LiveText,
        wrapped: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle")
                        .key("plain")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text(&s.plain)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("reflow")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.reflow)
                        .transition(fade),
                )
                .child(
                    text("Idle")
                        .key("wrapped")
                        .w(100.0)
                        .wrap()
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .live_text_reflow(&s.wrapped)
                        .transition(fade),
                );
        }
        root
    }

    let plain = LiveText::new("Idle");
    let reflow = LiveText::new("Idle");
    let wrapped = LiveText::new("Idle");
    let mut rt = Runtime::new(
        S { show: true, plain: plain.clone(), reflow: reflow.clone(), wrapped: wrapped.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(true);
    rt.frame(0.0);
    rt.frame(DT);

    // Drop 400+ nodes in one animated commit so LayoutStore compacts while the 3 labels exit.
    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    let present_len = rt.core().commit.memo.present_len;
    assert_eq!(present_len, 1, "only root remains mounted after removing all children");
    if rt.core().commit.layout.supports_subtree_layout() {
        assert!(
            rt.core().commit.layout.storage_stats().slot_capacity < 400,
            "LayoutStore must compact below the retired nodes' old SlotIds"
        );
    }
    for key in ["plain", "reflow", "wrapped"] {
        let idx = rt
            .core()
            .tree
            .nodes
            .iter()
            .position(|n| n.key.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("expected exiting node {key:?}"));
        assert!(idx >= present_len, "{key} must sit in the retired exiting tail");
        let n = &rt.core().tree.nodes[idx];
        assert!(rt.core().is_exiting(n.id));
        assert!(rt.core().commit.layout.mounted_style(n.id.0, n.taffy).is_none());
    }

    // Mutate all three exiting LiveText sources (including live_only check) without panicking.
    assert!(plain.set("Busy"));
    assert!(reflow.set("Busy longer"));
    assert!(wrapped.set_instant("Wrapped update during exit"));
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        assert!(s.reflow.set_instant("Still fading"));
        tx.live_only();
    });
    rt.frame(DT);

    for (key, expected) in [
        ("plain", "Busy"),
        ("reflow", "Still fading"),
        ("wrapped", "Wrapped update during exit"),
    ] {
        let n = find_node(&rt, key);
        assert_eq!(n.text().unwrap().content, expected);
        assert!(n.text_layout().is_some(), "exiting {key} must retain a laid-out text buffer");
    }

    settle(&mut rt, 240);
    for key in ["plain", "reflow", "wrapped"] {
        assert!(
            !rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some(key)),
            "exiting {key} must prune once its fade finishes"
        );
    }
}

#[test]
fn exiting_inline_box_live_text_survives_layout_store_compaction() {
    struct S {
        show: bool,
        status: LiveText,
    }
    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut root = col().w_full().h_full();
        if s.show {
            let fade = crate::Transition::opacity().springs(rune_motion::SpringPair {
                enter: Spring::new(0.6, 0.0),
                exit: Spring::new(0.6, 0.0),
            });
            root = root
                .children((0..400).map(|i| el().key(format!("f{i}")).size(4.0, 1.0)))
                .child(
                    text("Idle ")
                        .key("inline_lbl")
                        .font(TextStyle::new(13.0, 400.0))
                        .color(INK)
                        .inline(4, crate::InlineBox::new(14.0, 14.0), el().key("chip").fill(BADGE))
                        .live_text(&s.status)
                        .transition(fade),
                );
        }
        root
    }

    let status = LiveText::new("Idle ");
    let mut rt = Runtime::new(
        S { show: true, status: status.clone() },
        view,
        (400.0, 600.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.frame(DT);

    rt.update(|s, tx: &mut Tx| {
        s.show = false;
        tx.animated();
    });
    rt.frame(DT);

    assert!(status.set("Done now"));
    rt.frame(DT);
    assert_eq!(find_node(&rt, "inline_lbl").text().unwrap().content, "Done now");

    settle(&mut rt, 240);
    assert!(!rt.core().tree.nodes.iter().any(|n| n.key.as_deref() == Some("inline_lbl")));
}

fn probe_reflow_subroot<S: 'static>(rt: &Runtime<S>, reflow_key: &str) -> Option<(usize, usize)> {
    let core = rt.core();
    let present_len = core.commit.memo.present_len.min(core.tree.nodes.len());
    let id = find_node(rt, reflow_key).id;
    let reflows = [super::LiveTextReflow { id, instant: true, snap_only: false }];
    super::reflow::find_reflow_subroot(
        &core.commit.layout,
        &core.tree.nodes[..present_len],
        &core.tree.node_index,
        core.tree.fresh_input_indices(),
        core.tree.key_index_for(&core.tree.nodes[..present_len], core.commit.commit_gen()),
        &core.scene,
        &reflows,
    )
}

fn assert_rect_eq(actual: [f32; 4], expected: [f32; 4], label: &str) {
    for i in 0..4 {
        assert!(
            (actual[i] - expected[i]).abs() < 1e-3,
            "{label} rect[{i}] mismatch: actual={actual:?}, expected={expected:?}"
        );
    }
}

#[test]
fn unrelated_above_span_y_and_aspect_fit_outside_subroot_keep_subtree_reflow() {
    struct S {
        status: LiveText,
    }
    fn build(label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(12.0, 400.0)).color(INK);
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let slot = row()
            .key("slot")
            .size(300.0, 32.0)
            .gap(6.0)
            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
            .child(el().key("badge").size(16.0, 16.0).fill(BADGE));
        let mut root = col()
            .size(500.0, 800.0)
            .pt(40.0)
            .pl(20.0)
            .child(el().key("root_bg").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("ext_trig"))
            .child(el().key("ext_trig").size(40.0, 20.0).fill(BADGE))
            .child(el().key("ext_tip").size(60.0, 18.0).fill(PILL_BG).above("ext_trig", 4.0))
            .child(el().key("ext_scrim").size(40.0, 40.0).anchored_backdrop("ext_trig"))
            .child(col().key("ext_pic_box").size(120.0, 80.0).child(el().key("ext_pic").aspect_fit(2.0).fill(BADGE)))
            .child(
                col()
                    .key("ext_span_pane")
                    .size(120.0, 40.0)
                    .child(el().key("pane_bg").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("pane_body"))
                    .child(el().key("pane_body").size(80.0, 20.0).fill(PILL_BG)),
            )
            .child(slot);
        for i in 0..500 {
            root = root.child(
                row().key(format!("r{i}")).size(200.0, 10.0).child(el().size(8.0, 8.0).fill(BADGE)),
            );
        }
        root
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build("Idle", Some(&s.status)) }
    fn ref_view(s: &String, _: &mut Cx<String>) -> El { build(s, None) }

    let status = LiveText::new("Idle");
    let mut rt = Runtime::new(S { status: status.clone() }, view, (500.0, 800.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert!(rt.core().tree.nodes.len() > 1000);
    let supports_subtree = rt.core().commit.layout.supports_subtree_layout();
    let slot_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("slot")).unwrap();
    if supports_subtree {
        let subroot = probe_reflow_subroot(&rt, "lbl");
        assert_eq!(subroot.map(|(s, _)| s), Some(slot_idx), "unrelated external nodes must not abort subtree reflow");
    }

    let commits0 = rt.stats.commits;
    for next in ["Agent inspecting", "Done"] {
        rt.stats.layout_nodes = 0;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);
        if supports_subtree {
            assert!(
                rt.stats.layout_nodes > 0 && rt.stats.layout_nodes <= 8,
                "expected subtree-only layout for {next:?}, got {} of {} nodes",
                rt.stats.layout_nodes,
                rt.core().tree.nodes.len()
            );
        }
        let mut ref_rt = Runtime::new(next.to_owned(), ref_view, (500.0, 800.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        for k in ["pill", "badge", "ext_tip", "ext_scrim", "ext_pic", "pane_bg", "root_bg"] {
            assert_rect_eq(rect_of(&rt, k), rect_of(&ref_rt, k), k);
        }
    }
}

#[test]
fn external_above_boundary_and_span_y_targeting_subroot_fall_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        match mode {
            // 0: external El::above anchored to badge inside fixed-size slot.
            0 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(500.0, 200.0)
                    .pt(40.0)
                    .pl(20.0)
                    .child(
                        row()
                            .key("slot")
                            .size(360.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("badge").size(24.0, 20.0).fill(BADGE)),
                    )
                    .child(el().key("dep").size(50.0, 16.0).fill(PILL_BG).above("badge", 4.0))
            }
            // 1: external El::anchored with El::anchored_in boundary inside fixed-size slot.
            // 2: external El::anchored_backdrop with El::anchored_in boundary inside fixed-size slot.
            1 | 2 => {
                let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0)).color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                let dep = if mode == 1 {
                    el().key("dep")
                        .size(60.0, 16.0)
                        .fill(PILL_BG)
                        .anchored("ext_trig", Side::Bottom, Align::Start, 4.0)
                        .anchored_in("bound_box")
                        .anchored_margin(0.0)
                } else {
                    el().key("dep").size(40.0, 20.0).fill(PILL_BG).anchored_backdrop("ext_trig").anchored_in("bound_box")
                };
                col()
                    .size(500.0, 200.0)
                    .pt(20.0)
                    .pl(20.0)
                    .child(row().pl(10.0).child(el().key("ext_trig").size(20.0, 20.0).fill(BADGE)))
                    .child(
                        row()
                            .key("slot")
                            .size(420.0, 40.0)
                            .gap(6.0)
                            .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                            .child(el().key("bound_box").size(140.0, 30.0).fill(BADGE)),
                    )
                    .child(dep)
            }
            // 3: external El::span_y_of sibling of fixed-size slot targeting descendant inside slot.
            _ => {
                let mut lbl = text(label)
                    .key("lbl")
                    .w_full()
                    .wrap()
                    .font(TextStyle::new(13.0, 400.0).lh(18.0))
                    .color(INK);
                if let Some(lt) = live { lbl = lbl.live_text_reflow(lt); }
                col()
                    .size(300.0, 240.0)
                    .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                    .child(
                        col()
                            .key("slot")
                            .size(140.0, 200.0)
                            .gap(4.0)
                            .child(lbl)
                            .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
                    )
            }
        }
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Much longer live status shifting badge"),
        (1u8, "Much longer live status shifting boundary"),
        (2u8, "Much longer live status shifting backdrop"),
        (3u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (500.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        if mode == 2 {
            assert!(rt.core().tree.input_indices.has_backdrop_boundary);
        }
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with fresh indices");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let moved = (dep1[0] - dep0[0]).abs() + (dep1[1] - dep0[1]).abs();
        assert!(moved > 10.0, "mode {mode} external dependent must move: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (500.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("mode {mode} dep"));
        assert_rect_eq(rect_of(&rt, "lbl"), rect_of(&ref_rt, "lbl"), &format!("mode {mode} lbl"));

        // Stale InputIndices fallback must also detect the external dependency.
        rt.core_mut().nodes_replaced();
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "mode {mode} must abort subtree reflow with stale indices");
    }
}

#[test]
fn above_span_y_or_aspect_fit_inside_subroot_falls_back_with_exact_geometry() {
    struct S {
        status: LiveText,
        mode: u8,
    }
    fn build(mode: u8, label: &str, live: Option<&LiveText>) -> El {
        let mut lbl = text(label).key("lbl").font(TextStyle::new(13.0, 400.0).lh(18.0)).color(INK);
        if mode == 1 {
            lbl = lbl.w_full().wrap();
        }
        if let Some(lt) = live {
            lbl = lbl.live_text_reflow(lt);
        }
        let slot = match mode {
            // 0: El::above inside fixed-size slot.
            0 => row()
                .key("slot")
                .size(360.0, 60.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(el().key("badge").size(24.0, 20.0).fill(BADGE))
                .child(el().key("dep").size(40.0, 14.0).fill(PILL_BG).above("badge", 4.0)),
            // 1: El::span_y_of inside fixed-size slot.
            1 => col()
                .key("slot")
                .size(140.0, 200.0)
                .gap(4.0)
                .child(el().key("dep").pin(Some(0.0), Some(0.0), Some(0.0), None).span_y_of("inner_body"))
                .child(lbl)
                .child(el().key("inner_body").size(80.0, 24.0).fill(BADGE)),
            // 2: El::aspect_fit inside fixed-size slot shrinks when growing pill takes room.
            _ => row()
                .key("slot")
                .size(300.0, 120.0)
                .gap(6.0)
                .child(row().key("pill").px(8.0).fill(PILL_BG).child(lbl))
                .child(col().grow(1.0).min_w(0.0).h_full().child(el().key("dep").aspect_fit(2.0).fill(BADGE))),
        };
        col().size(420.0, 240.0).pt(30.0).pl(20.0).child(slot)
    }
    fn view(s: &S, _: &mut Cx<S>) -> El { build(s.mode, "Hi", Some(&s.status)) }
    fn ref_view(s: &(u8, String), _: &mut Cx<(u8, String)>) -> El { build(s.0, &s.1, None) }

    let next_by_mode = [
        (0u8, "Long live status moving interior badge"),
        (1u8, "First line wrapping onto a second line and a third line inside the fixed slot"),
        (2u8, "Wide live status squeezing box"),
    ];
    for (mode, next) in next_by_mode {
        let status = LiveText::new("Hi");
        let mut rt = Runtime::new(S { status: status.clone(), mode }, view, (420.0, 240.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert_eq!(probe_reflow_subroot(&rt, "lbl"), None, "interior mode {mode} must fall back");

        let dep0 = rect_of(&rt, "dep");
        let commits0 = rt.stats.commits;
        assert!(status.set_instant(next));
        rt.frame(DT);
        assert_eq!(rt.stats.commits, commits0);

        let dep1 = rect_of(&rt, "dep");
        let delta = (0..4).map(|i| (dep1[i] - dep0[i]).abs()).sum::<f32>();
        assert!(delta > 5.0, "interior mode {mode} dep must update: {dep0:?} -> {dep1:?}");

        let mut ref_rt = Runtime::new((mode, next.to_owned()), ref_view, (420.0, 240.0), Env::new(true, 1.0));
        ref_rt.frame(0.0);
        assert_rect_eq(dep1, rect_of(&ref_rt, "dep"), &format!("interior mode {mode} dep"));
    }
}
