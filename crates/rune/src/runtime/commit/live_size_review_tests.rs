//! Regression tests for the 7 blockers identified in Wave 10c dual review (Opus 5.5 High +
//! Gemini 4 Neon High).

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use crate::color::Color;
use crate::el::{col, el, row, text};
use crate::render::Instance;
use crate::render::cpu_boot::{self, Scene as CpuScene, Target};
use crate::{
    Cx, El, Env, GrowthSpec, InlineBox, Live, Runtime, ScrollFade, ScrollSpec, Spring, TextStyle,
    Tween, Tx,
};

const BG: Color = Color { r: 0.08, g: 0.1, b: 0.14, a: 1.0 };
const PANEL: Color = Color { r: 0.18, g: 0.22, b: 0.28, a: 1.0 };
const ACCENT: Color = Color { r: 0.3, g: 0.65, b: 0.95, a: 1.0 };
const RED: Color = Color { r: 0.9, g: 0.25, b: 0.2, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn instance_bytes(inst: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(inst)
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0])
        .srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

/// Blocker 1: `El::cache()` subtrees must invalidate and re-emit their interior instances when an
/// in-place `live_width` resize changes geometry, while still eliding on pure `live_offset` pans.
#[test]
fn cached_subtree_invalidates_on_live_width_and_still_elides_on_live_offset() {
    struct S {
        cached: bool,
        w: Live<f32>,
        off: Live<[f32; 2]>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut card = row()
            .key("card")
            .w_full()
            .h(32.0)
            .padding(4.0)
            .fill(PANEL)
            .child(el().key("bar").grow(1.0).h_full().fill(ACCENT));
        if s.cached {
            card = card.cache();
        }
        row().w(220.0).h(64.0).padding(6.0).live_offset(&s.off)
            .child(col().key("pane").w(80.0).h(48.0).live_width(&s.w).child(card))
    }

    let mut rt_c = Runtime::new(
        S { cached: true, w: Live::new(80.0), off: Live::new([0.0, 0.0]) },
        view,
        (220.0, 64.0),
        Env::new(true, 1.0),
    );
    let mut rt_u = Runtime::new(
        S { cached: false, w: Live::new(80.0), off: Live::new([0.0, 0.0]) },
        view,
        (220.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_c.check_live_only(false);
    rt_u.check_live_only(false);
    rt_c.frame(0.0);
    rt_u.frame(0.0);
    // Simulate GPU renderer marking the freshly rasterized `card` cache resident.
    let card_id = rt_c.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("card")).unwrap().id;
    let mark_resident = |rt: &mut Runtime<S>| {
        if let Some(entry) = rt.core().paint.node_caches.or_init().get(&card_id) {
            let sig = entry.signature;
            rt.text.atlas.resident_caches.insert(card_id.0, sig);
        }
    };
    // Initial frame paints `card` interior (more than just layer open/close markers).
    assert!(rt_c.instances.len() > 2, "initial cache paint emits interior instances");
    mark_resident(&mut rt_c);
    let commits0 = rt_c.stats.commits;

    // Pure `live_offset` pan does NOT bump `live_layout_gen`, so cache elides cleanly.
    rt_c.state.off.set([4.0, 2.0]);
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.instances.len(), 2, "live_offset pan elides cached subtree");

    // In-place `live_width` change on enclosing pane MUST invalidate the resident cached layer
    // and repaint the widened bar instead of eliding the stale 80 px raster!
    rt_c.state.w.set(160.0);
    rt_u.state.w.set(160.0);
    rt_u.state.off.set([4.0, 2.0]);
    rt_c.frame(1.0 / 60.0);
    rt_u.frame(1.0 / 60.0);
    assert_eq!(rt_c.stats.commits, commits0, "0 commits during live_width resize of cached subtree");
    assert!(
        rt_c.instances.len() > 2,
        "live_width change must re-emit cached subtree instances instead of keeping stale raster"
    );
    let inner_bar = rt_c.instances.iter().find(|q| q.rect[2] == 152.0);
    assert!(inner_bar.is_some(), "re-emitted cache contains widened 152 px bar: {:?}", rt_c.instances.iter().map(|q| q.rect).collect::<Vec<_>>());
    assert_eq!(render_cpu(&rt_c, 220, 64), render_cpu(&rt_u, 220, 64), "cached pixels match uncached after live_width resize");

    // Subsequent `live_offset` pan at the new width elides again once the new raster is resident.
    mark_resident(&mut rt_c);
    rt_c.state.off.set([8.0, 2.0]);
    rt_c.frame(1.0 / 60.0);
    assert_eq!(rt_c.instances.len(), 2, "cache re-elides once live_width stops changing");
}

/// Blocker 2: Detached inline children inside an unresized paragraph must stay at their inline
/// position (never reset to `(0, 0)`) when a sibling `live_width` changes.
#[test]
fn inline_child_in_fixed_paragraph_does_not_jump_to_origin_on_sibling_live_resize() {
    struct S {
        side_w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let chip = el().key("chip").fill(RED).radius(3.0);
        let para = text("Prefix text  suffix text")
            .key("para")
            .w(260.0)
            .wrap()
            .font(TextStyle::new(14.0, 400.0))
            .color(WHITE)
            .inline(12, InlineBox::new(28.0, 14.0), chip);
        row()
            .w_full()
            .h_full()
            .child(el().key("side").w(100.0).h_full().live_width(&s.side_w).fill(PANEL))
            .child(col().grow(1.0).h_full().padding(10.0).child(para))
    }

    let mut rt = Runtime::new(S { side_w: Live::new(100.0) }, view, (600.0, 120.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let para0 = rect_of(&rt, "para");
    let chip0 = rect_of(&rt, "chip");
    let rel_x0 = chip0[0] - para0[0];
    let rel_y0 = chip0[1] - para0[1];
    assert!(rel_x0 > 20.0, "chip must sit after prefix text initially, got rel_x={rel_x0}");
    let commits0 = rt.stats.commits;

    rt.state.side_w.set(160.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.stats.commits, commits0, "0 commits");
    let para1 = rect_of(&rt, "para");
    let chip1 = rect_of(&rt, "chip");
    assert!((para1[0] - (para0[0] + 60.0)).abs() < 1e-3, "paragraph shifted +60");
    assert!(
        ((chip1[0] - para1[0]) - rel_x0).abs() < 1e-3 && ((chip1[1] - para1[1]) - rel_y0).abs() < 1e-3,
        "inline chip jumped instead of staying at ({rel_x0}, {rel_y0}): got ({}, {})",
        chip1[0] - para1[0],
        chip1[1] - para1[1],
    );
}

/// Blocker 3: A `Live<f32>` width written inside `on_scroll_offset` applies in the **same frame**
/// that scrolled, and `LiveSizePatch` is keyed by `NodeId` so intervening commits/reorders never
/// patch the wrong node.
#[test]
fn live_width_from_on_scroll_offset_applies_same_frame_and_node_id_keying_is_safe() {
    struct S {
        bar_w: Live<f32>,
        prepend_extra: bool,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let bar_w = s.bar_w.clone();
        let mut content = col().w_full().gap(4.0);
        for i in 0..20 {
            content = content.child(el().key(format!("r{i}")).w_full().h(30.0).fill(PANEL));
        }
        let mut root = col().w_full().h_full();
        if s.prepend_extra {
            root = root.child(el().key("extra").w(40.0).h(12.0).fill(RED));
        }
        root.child(el().key("indicator").w(20.0).h(10.0).live_width(&s.bar_w).fill(ACCENT))
            .child(
                col()
                    .key("scroller")
                    .w_full()
                    .h(120.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .on_scroll_offset(move |pos| {
                        bar_w.set(20.0 + pos.offset[1]);
                    })
                    .child(content),
            )
    }

    let mut rt = Runtime::new(
        S { bar_w: Live::new(20.0), prepend_extra: false },
        view,
        (400.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    assert!((rect_of(&rt, "indicator")[2] - 20.0).abs() < 1e-3);

    // Scroll by 100 pt: `on_scroll_offset` sets `bar_w = 120.0` inside `step_motion` and the SAME
    // frame must present `indicator` at width 120.0 (not 1 frame late).
    rt.update(|_, tx| tx.scroll_to_y("scroller", 100.0));
    rt.frame(0.0);
    assert!(
        (rect_of(&rt, "indicator")[2] - 120.0).abs() < 1e-2,
        "indicator width set in on_scroll_offset must apply in the same frame, got {:?}",
        rect_of(&rt, "indicator")
    );

    // Queue a patch addressed to `indicator`'s NodeId, reorder indices by inserting `extra` before
    // `indicator`, and verify `extra` keeps its own width (40.0) while `indicator` receives the patch.
    let ind_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("indicator")).unwrap().id;
    rt.core_mut().frame.live_size_patches.push(super::LiveSizePatch { id: ind_id, is_height: false, value: 185.0 });
    // `rest()` must not discard unapplied patches.
    rt.core_mut().frame.rest();
    assert_eq!(rt.core().frame.live_size_patches.len(), 1, "rest() preserves unapplied live size patches");
    rt.update(|s, _| s.prepend_extra = true);
    rt.frame(0.0);
    assert!((rect_of(&rt, "extra")[2] - 40.0).abs() < 1e-3, "reordered sibling `extra` must not receive indicator's patch");
    assert!((rect_of(&rt, "indicator")[2] - 185.0).abs() < 1e-3, "`indicator` receives its NodeId-keyed patch after reorder");
}

/// Blocker 4: A settled `&Tween<f32>` must survive unrelated `view()` commits without reverting to
/// authored `.w(...)`, and a mid-flight `Live::smooth` binding must keep its current spring width
/// across unrelated commits with zero false `live_only` debug warnings.
#[test]
fn tween_survives_unrelated_commit_and_smooth_spring_does_not_jump_or_warn() {
    struct S {
        tween_w: Tween<f32>,
        spring_w: Live<f32>,
        tag: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col()
            .w_full()
            .h_full()
            .child(el().key("tw").w(50.0).h(20.0).live_width(&s.tween_w).fill(ACCENT))
            .child(
                el()
                    .key("sp")
                    .w(100.0)
                    .h(20.0)
                    .live_width(s.spring_w.smooth(Spring::new(0.4, 0.0)))
                    .fill(PANEL)
                    .on_press(|st: &mut S, tx: &mut Tx| {
                        st.spring_w.set(300.0);
                        tx.live_only();
                    }),
            )
            .child(text(format!("tag-{}", s.tag)).color(WHITE))
    }

    let mut rt = Runtime::new(
        S {
            tween_w: Tween::linear(80.0, 240.0, Duration::from_millis(100)),
            spring_w: Live::new(100.0),
            tag: 0,
        },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Advance past tween completion (100 ms -> settled at 240.0).
    for _ in 0..10 {
        rt.frame(0.02);
    }
    assert!((rect_of(&rt, "tw")[2] - 240.0).abs() < 1e-2, "tween settled at 240");

    // Unrelated view() commit MUST keep the finished tween at 240.0 (not revert to 50.0!).
    rt.update(|s, _| s.tag += 1);
    rt.frame(0.0);
    assert!(
        (rect_of(&rt, "tw")[2] - 240.0).abs() < 1e-2,
        "finished tween snapped back on unrelated commit: got {:?}",
        rect_of(&rt, "tw")
    );

    // Advance past debug LIVE_ONLY_CHECK (0.25s) and trigger smoothed live_width via `tx.live_only()`.
    rt.frame(0.3);
    rt.pointer_move(20.0, 30.0);
    rt.pointer_down(20.0, 30.0);
    rt.pointer_up(20.0, 30.0);
    rt.frame(0.03);
    let mid_before = rect_of(&rt, "sp")[2];
    assert!(
        mid_before > 101.0 && mid_before < 290.0,
        "expected mid-flight spring width, got {mid_before}"
    );
    #[cfg(debug_assertions)]
    assert!(
        rt.live_only_warnings().is_empty(),
        "smoothed live_width must not produce false live_only warning: {:?}",
        rt.live_only_warnings()
    );

    // Trigger an unrelated `view()` commit mid-spring with dt=0: width MUST NOT jump to 300.0!
    rt.update(|s, _| s.tag += 1);
    rt.frame(0.0);
    let mid_after = rect_of(&rt, "sp")[2];
    assert!(
        (mid_after - mid_before).abs() < 1.0,
        "unrelated commit mid-spring jumped from {mid_before} to {mid_after}"
    );

    // Settle spring to 300.0 cleanly.
    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "sp")[2] - 300.0).abs() < 0.2, "spring settled at 300");
}

/// Blocker 5: `Cx::layout_size` readers must update automatically after a single `live_only`
/// `live_width` change, and smoothed `virtual_rows` growth must remount in the same frame with no
/// blank viewport frame.
#[test]
fn layout_size_reader_updates_after_live_width_and_smoothed_virtual_rows_remount_same_frame() {
    struct S {
        pane_w: Live<f32>,
        builds: Arc<AtomicUsize>,
    }

    fn view(s: &S, cx: &mut Cx<S>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        let measured = cx.layout_size("pane").map_or(0, |[w, _]| w.round() as i32);
        row()
            .w_full()
            .h_full()
            .child(el().key("pane").w(120.0).h_full().live_width(&s.pane_w).fill(PANEL))
            .child(text(format!("w={measured}")).key("readout").color(WHITE))
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        S { pane_w: Live::new(120.0), builds: builds.clone() },
        view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);

    // Single background-style live_width publication: frame reports animating=true & dirty so the
    // follow-up frame updates the `Cx::layout_size` readout without waiting for external input.
    rt.state.pane_w.set(245.0);
    let wants_next = rt.frame(1.0 / 60.0);
    assert!(wants_next || rt.core().stale(), "runtime must schedule follow-up frame when Cx::layout_size moved");
    rt.frame(0.0);
    let readout = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some("readout"))
        .and_then(|n| n.text_spec())
        .map(|t| t.content.clone());
    assert_eq!(readout.as_deref(), Some("w=245"), "Cx::layout_size reader updated to new live_width");

    // Smoothed `live_height` on a `virtual_rows` viewport must remount same-frame (never blank).
    struct VS {
        h: Live<f32>,
    }
    fn v_view(s: &VS, _: &mut Cx<VS>) -> El {
        col().w_full().h_full().child(
            col()
                .key("vp")
                .w_full()
                .h(80.0)
                .live_height(s.h.smooth(Spring::new(0.08, 0.0)))
                .scroll(ScrollSpec { stick_bottom: false })
                .child(
                    col().key("vlist").w_full().growth(GrowthSpec::default()).virtual_rows(
                        120,
                        24.0,
                        |_: &VS, i| format!("vr_{i}").into(),
                        |_: &VS, i| row().w_full().h(24.0).fill(PANEL).child(text(format!("R{i}")).color(WHITE)),
                    ),
                ),
        )
    }
    let mut vrt = Runtime::new(VS { h: Live::new(80.0) }, v_view, (300.0, 800.0), Env::new(true, 1.0));
    vrt.check_live_only(false);
    vrt.frame(0.0);
    while vrt.animating {
        vrt.frame(1.0 / 60.0);
    }
    vrt.state.h.set(760.0);
    for step in 0..30 {
        vrt.frame(1.0 / 60.0);
        assert!(
            !vrt.core().virtual_viewport_uncovered(),
            "step {step}: smoothed virtual_rows viewport must not show a blank uncovered frame"
        );
    }
    assert!(vrt.elements().iter().any(|e| e.key.as_deref() == Some("vr_25")));
}

/// Blockers 6 & 7: `PaintKeep` outer-clip reuse must refuse cleanly (exact pixel/instance parity,
/// zero debug `check_shifted` mismatches) under ancestor `scroll_fade`, tight rounded clip, nested
/// `.scroll()` without `.clip_soft(0.0)`, and active `sticky_top` headers.
#[test]
fn paint_keep_reclip_refuses_fade_rounded_nested_scroll_and_sticky_with_exact_parity() {
    struct S {
        mode: u8,
        w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut inner = col().w_full().padding(8.0).gap(6.0);
        if s.mode == 3 {
            inner = inner.child(
                el().key("hdr").w(160.0).h(22.0).fill(RED).sticky_top(0.0)
                    .child(text("Sticky").color(WHITE)),
            );
        }
        for i in 0..8 {
            let mut item = row()
                .key(format!("it_{i}"))
                .w(100.0)
                .h(24.0)
                .fill(PANEL)
                .padding(4.0)
                .child(el().size(12.0, 12.0).fill(ACCENT));
            if s.mode == 2 && i == 1 {
                // Nested `.scroll()` without explicit `.clip_soft(0.0)`.
                item = col()
                    .key(format!("it_{i}"))
                    .w(100.0)
                    .h(24.0)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(el().w(100.0).h(80.0).fill(ACCENT));
            }
            inner = inner.child(item);
        }
        let mut pane = col()
            .key("pane")
            .w(240.0)
            .h(120.0)
            .live_width(&s.w)
            .fill(BG)
            .scroll(ScrollSpec { stick_bottom: false })
            .child(inner);
        match s.mode {
            0 => pane = pane.scroll_fade(ScrollFade::feather(18.0)),
            1 => pane = pane.clip_rounded(90.0), // 2 * radius (180) > shrunk widths (150..130)!
            _ => {}
        }
        row().w_full().h_full().child(pane).child(el().grow(1.0).h_full().fill(BG))
    }

    for mode in 0..4u8 {
        for force_copy in [false, true] {
            let mut rt = Runtime::new(
                S { mode, w: Live::new(240.0) },
                view,
                (320.0, 120.0),
                Env::new(true, 1.0),
            );
            rt.check_live_only(false);
            rt.core_mut().paint.keep_mut().force_copy = force_copy;
            rt.frame(0.0);
            if mode == 0 || mode == 3 {
                rt.update(|_, tx| tx.scroll_to_y("pane", 30.0));
                rt.frame(0.0);
            }
            for w in [239.0_f32, 220.0, 170.0, 150.0, 130.0] {
                rt.state.w.set(w);
                rt.frame(1.0 / 165.0);
                assert_eq!(
                    rt.core().paint.keep_check_mismatches(),
                    0,
                    "mode={mode} force_copy={force_copy} w={w}: PaintKeep mismatch"
                );
            }
            if force_copy {
                let got_inst = instance_bytes(&rt.instances).to_vec();
                let got_px = render_cpu(&rt, 320, 120);
                rt.core_mut().paint.keep_mut().off_once = true;
                rt.frame(0.0);
                assert_eq!(got_inst, instance_bytes(&rt.instances), "mode={mode}: instance parity vs fresh paint");
                assert_eq!(got_px, render_cpu(&rt, 320, 120), "mode={mode}: pixel parity vs fresh paint");
            }
        }
    }
}

/// Blocker follow-up: jumping to the bottom of a scroller whose `on_scroll_offset` collapses a
/// `live_height` header inside the same content must schedule a follow-up frame so `step_scroll`
/// clamps the offset to the new smaller `max_offset`, then return cleanly to idle (zero spin).
#[test]
fn scroll_jump_collapsing_live_height_header_clamps_offset_and_idles() {
    struct S {
        header_h: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let hh = s.header_h.clone();
        let mut content = col()
            .w_full()
            .child(el().key("hdr").w_full().h(60.0).live_height(&s.header_h).fill(RED));
        for i in 0..10 {
            content = content.child(el().key(format!("row_{i}")).w_full().h(30.0).fill(PANEL));
        }
        col()
            .key("scroller")
            .w(240.0)
            .h(120.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .on_scroll_offset(move |pos| {
                // Collapse header by 60 pt once scrolled past 40 pt.
                hh.set(if pos.offset[1] > 40.0 { 0.0 } else { 60.0 });
            })
            .child(content)
    }

    let mut rt = Runtime::new(S { header_h: Live::new(60.0) }, view, (240.0, 120.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);

    let scroll_sample = |rt: &Runtime<S>| {
        rt.core()
            .scroll_samples()
            .into_iter()
            .find(|p| p.path.ends_with("scroller"))
            .expect("scroller")
    };
    let s0 = scroll_sample(&rt);
    // 60 + 10*30 = 360 total height -> max_y = 240.
    assert!((s0.max_y - 240.0).abs() < 1e-2, "initial max_y=240: {s0:?}");

    // Jump straight to old bottom (240.0): `on_scroll_offset` collapses header from 60 -> 0 in the
    // same frame, shrinking content to 300 (new max_y = 180). Must request a follow-up frame!
    rt.update(|_, tx| tx.scroll_to_y("scroller", 240.0));
    let wants_next = rt.frame(0.0);
    assert!(wants_next, "collapsing live_height from on_scroll_offset must schedule a follow-up clamp frame");
    assert!((rect_of(&rt, "hdr")[3]).abs() < 1e-3, "header collapsed to 0 in the scrolled frame");

    // Follow-up frame clamps offset from 240 -> 180; subsequent frame must return to idle (no spin).
    rt.frame(1.0 / 60.0);
    let s1 = scroll_sample(&rt);
    assert!((s1.max_y - 180.0).abs() < 1e-2, "collapsed max_y=180: {s1:?}");
    assert!(
        (s1.offset_y - 180.0).abs() < 1e-2,
        "scroll offset must clamp to new max_y=180 without blank strip below: {s1:?}"
    );
    let settled = !rt.frame(1.0 / 60.0);
    assert!(settled && !rt.animating, "runtime must return to idle after clamping (no spin)");
}

/// Per-edge fade check & nested rounded-ancestor clip check:
/// 1. Horizontal width drag under a **vertical-only** `scroll_fade` (`timeline-fade`) MUST hit
///    `PaintKeep` outer-clip reuse (`last_kept > 0`) with exact pixel/instance parity.
/// 2. Vertical height shrink over a bottom `scroll_fade` ramp MUST refuse visible reuse (exact parity).
/// 3. Rounded clip on an **ancestor** above a resizing rectangular `.clip_soft(0.0)` child (`< 2 * radius`)
///    MUST refuse visible reuse (exact parity).
#[test]
fn paint_keep_reclip_allows_orthogonal_fade_and_refuses_moving_fade_or_ancestor_rounded() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    // 1 & 2: Vertical-only `scroll_fade` viewport with both `live_width` and `live_height`.
    struct FadeS {
        w: Live<f32>,
        h: Live<f32>,
    }
    fn fade_view(s: &FadeS, _: &mut Cx<FadeS>) -> El {
        let mut inner = col().w_full().padding(8.0).gap(6.0);
        for i in 0..16 {
            inner = inner.child(
                row()
                    .key(format!("card_{i}"))
                    .w(120.0)
                    .h(22.0)
                    .fill(PANEL)
                    .padding(3.0)
                    .child(el().size(12.0, 12.0).fill(ACCENT))
                    .child(text(format!("Msg {i}")).font(TextStyle::new(11.0, 400.0)).color(WHITE)),
            );
        }
        row().w_full().h_full().child(
            col()
                .key("vp")
                .w(320.0)
                .h(200.0)
                .live_width(&s.w)
                .live_height(&s.h)
                .fill(BG)
                .scroll(ScrollSpec { stick_bottom: false })
                .scroll_fade(ScrollFade::feather(20.0))
                .child(inner),
        )
    }

    for force_copy in [false, true] {
        let mut rt = Runtime::new(
            FadeS { w: Live::new(320.0), h: Live::new(200.0) },
            fade_view,
            (360.0, 240.0),
            Env::new(true, 1.0),
        );
        rt.check_live_only(false);
        rt.core_mut().paint.keep_mut().force_copy = force_copy;
        rt.frame(0.0);
        // Scroll so BOTH top and bottom vertical fades are actively populated in `paint_fade`.
        rt.update(|_, tx| tx.scroll_to_y("vp", 40.0));
        rt.frame(0.0);

        // (1) Horizontal width drag: orthogonal to vertical fade -> MUST hit PaintKeep reuse!
        let mut horiz_kept = 0usize;
        for w in [319.0_f32, 318.0, 310.0, 290.0] {
            rt.state.w.set(w);
            rt.frame(1.0 / 165.0);
            horiz_kept += rt.core().paint.keep_last_kept();
            assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "horiz force_copy={force_copy} w={w}");
        }
        assert!(
            horiz_kept > 40,
            "force_copy={force_copy}: vertical-only scroll_fade must allow horizontal PaintKeep outer-clip reuse, got {horiz_kept}"
        );
        if force_copy {
            let got_inst = instance_bytes(&rt.instances).to_vec();
            let got_px = render_cpu(&rt, 360, 240);
            rt.core_mut().paint.keep_mut().off_once = true;
            rt.frame(0.0);
            assert_eq!(got_inst, instance_bytes(&rt.instances), "horiz fade reuse instance parity");
            assert_eq!(got_px, render_cpu(&rt, 360, 240), "horiz fade reuse pixel parity");
        }

        // (2) Vertical height shrink moves the faded bottom edge (edge 3) -> MUST refuse visible reuse
        //     for interior cards whose `fade[2]` byte depends on `clip[3]`, with exact parity!
        for h in [199.0_f32, 195.0, 185.0] {
            rt.state.h.set(h);
            rt.frame(1.0 / 165.0);
            assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "vert force_copy={force_copy} h={h}");
        }
        if force_copy {
            let got_inst = instance_bytes(&rt.instances).to_vec();
            let got_px = render_cpu(&rt, 360, 240);
            rt.core_mut().paint.keep_mut().off_once = true;
            rt.frame(0.0);
            assert_eq!(got_inst, instance_bytes(&rt.instances), "vert fade shrink instance parity");
            assert_eq!(got_px, render_cpu(&rt, 360, 240), "vert fade shrink pixel parity");
        }
    }

    // 2b. Outer fade viewport with a resizing rectangular `.clip_soft(0.0)` child shrinking height over a
    //     single strictly visible inner card (no offscreen rows): `keep_last_kept()` MUST be 0!
    struct InnerFadeS {
        h: Live<f32>,
    }
    fn inner_fade_view(s: &InnerFadeS, _: &mut Cx<InnerFadeS>) -> El {
        col()
            .key("outer_fade")
            .w(200.0)
            .h(160.0)
            .scroll(ScrollSpec { stick_bottom: false })
            .scroll_fade(ScrollFade::feather(24.0))
            .child(
                col().w_full().h(320.0).child(
                    col()
                        .key("inner_rect_clip")
                        .w(180.0)
                        .h(155.0)
                        .live_height(&s.h)
                        .clip_soft(0.0)
                        .padding(30.0)
                        .child(el().key("vis_card").size(60.0, 24.0).fill(ACCENT)),
                ),
            )
    }
    for force_copy in [false, true] {
        let mut rt = Runtime::new(InnerFadeS { h: Live::new(155.0) }, inner_fade_view, (220.0, 180.0), Env::new(true, 1.0));
        rt.check_live_only(false);
        rt.core_mut().paint.keep_mut().force_copy = force_copy;
        rt.frame(0.0);
        for h in [150.0_f32, 142.0, 130.0] {
            rt.state.h.set(h);
            rt.frame(1.0 / 165.0);
            assert_eq!(rt.core().paint.keep_last_kept(), 0, "moving bottom clip edge under active bottom fade must refuse visible reuse (h={h})");
            assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "moving bottom fade mismatch (h={h})");
        }
        if force_copy {
            let got_inst = instance_bytes(&rt.instances).to_vec();
            let got_px = render_cpu(&rt, 220, 180);
            rt.core_mut().paint.keep_mut().off_once = true;
            rt.frame(0.0);
            assert_eq!(got_inst, instance_bytes(&rt.instances), "inner fade shrink instance parity");
            assert_eq!(got_px, render_cpu(&rt, 220, 180), "inner fade shrink pixel parity");
        }
    }

    // 3. Rounded clip on an **ancestor** above a resizing rectangular `.clip_soft(0.0)` child (`< 2 * max_radius`).
    struct RoundS {
        inner_w: Live<f32>,
    }
    fn round_view(s: &RoundS, _: &mut Cx<RoundS>) -> El {
        el().key("outer_round")
            .size(220.0, 140.0)
            .clip_rounded(80.0) // 2 * radius = 160 > inner_w (140 -> 110)!
            .fill(BG)
            .child(
                col()
                    .key("inner_clip")
                    .w(150.0)
                    .h(140.0)
                    .live_width(&s.inner_w)
                    .clip_soft(0.0)
                    .padding(10.0)
                    .child(el().key("badge").size(40.0, 40.0).fill(ACCENT)),
            )
    }

    for force_copy in [false, true] {
        let mut rt = Runtime::new(
            RoundS { inner_w: Live::new(150.0) },
            round_view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.check_live_only(false);
        rt.core_mut().paint.keep_mut().force_copy = force_copy;
        rt.frame(0.0);
        for w in [140.0_f32, 125.0, 110.0] {
            rt.state.inner_w.set(w);
            rt.frame(1.0 / 165.0);
            assert_eq!(rt.core().paint.keep_last_kept(), 0, "ancestor rounded clip must refuse reuse on w={w}");
            assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "ancestor rounded clip mismatch w={w}");
        }
        if force_copy {
            let got_inst = instance_bytes(&rt.instances).to_vec();
            let got_px = render_cpu(&rt, 240, 160);
            rt.core_mut().paint.keep_mut().off_once = true;
            rt.frame(0.0);
            assert_eq!(got_inst, instance_bytes(&rt.instances), "ancestor rounded instance parity");
            assert_eq!(got_px, render_cpu(&rt, 240, 160), "ancestor rounded pixel parity");
        }
    }
}
