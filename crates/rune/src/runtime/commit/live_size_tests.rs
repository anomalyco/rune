//! Deterministic unit tests for `El::live_width` / `El::live_height`, zero-commit in-place
//! relayout, sanitization guards, scroll/growth/overlay/virtual behavior, debug `live_only`
//! checking, and `PaintKeep` outer-clip reuse across live pane resizes.

#[allow(unused_imports)]
use rune_runtime_paint::paint_ext::*;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use crate::color::Color;
use crate::el::{col, el, row, text};
use crate::render::Instance;
use crate::render::cpu_boot::{self, Scene as CpuScene, Target};
use crate::{Align, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, Side, Spring, TextStyle, Tween, Tx};

const BG: Color = Color { r: 0.1, g: 0.12, b: 0.15, a: 1.0 };
const PANEL: Color = Color { r: 0.18, g: 0.2, b: 0.24, a: 1.0 };
const ACCENT: Color = Color { r: 0.3, g: 0.6, b: 0.95, a: 1.0 };
const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn rect_of<S: 'static>(rt: &Runtime<S>, key: &str) -> [f32; 4] {
    rt.elements()
        .into_iter()
        .find(|e| e.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing element {key:?}"))
        .rect
}

fn assert_rect_eq(got: [f32; 4], want: [f32; 4], label: &str) {
    for k in 0..4 {
        assert!(
            (got[k] - want[k]).abs() < 1e-3,
            "{label}: lane {k} got {got:?}, want {want:?}"
        );
    }
}

fn instance_bytes(inst: &[Instance]) -> &[u8] {
    bytemuck::cast_slice(inst)
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

#[test]
fn el_and_tx_size_invariants_hold() {
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx grew past 400 bytes: {}", std::mem::size_of::<Tx>());
}

#[test]
fn live_width_drag_zero_commits_and_matches_fresh_view_bit_for_bit() {
    struct LiveApp {
        committed_w: f32,
        live_w: Live<f32>,
        builds: Arc<AtomicUsize>,
    }

    const PROSE: &str = "The quick brown fox jumps over the lazy dog while resizing a pane one pixel per frame.";

    fn pane_tree(width: f32, live: Option<&Live<f32>>) -> El {
        let mut side = col()
            .key("sidebar")
            .w(width)
            .h_full()
            .fill(PANEL)
            .padding(8.0)
            .gap(6.0)
            .child(el().key("avatar").size(24.0, 24.0).radius(4.0).fill(ACCENT))
            .child(text("Nav").key("nav_label").font(TextStyle::new(13.0, 400.0)).color(WHITE));
        if let Some(lw) = live {
            side = side.live_width(lw);
        }
        let main = col()
            .key("main")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .fill(BG)
            .padding(12.0)
            .gap(8.0)
            .child(text("Short status").key("unwrapped").wrap().w_full().font(TextStyle::new(13.0, 400.0)).color(WHITE))
            .child(text(PROSE).key("prose").wrap().w_full().font(TextStyle::new(14.0, 400.0)).color(WHITE))
            .child(el().key("badge").size(48.0, 20.0).fill(ACCENT));
        row().key("root").w_full().h_full().child(side).child(main)
    }

    fn live_view(s: &LiveApp, _: &mut Cx<LiveApp>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        pane_tree(s.committed_w, Some(&s.live_w))
    }

    fn ref_view(w: &f32, _: &mut Cx<f32>) -> El {
        pane_tree(*w, None)
    }

    for scale in [1.0_f32, 1.25_f32] {
        let builds = Arc::new(AtomicUsize::new(0));
        let mut rt = Runtime::new(
            LiveApp { committed_w: 200.0, live_w: Live::new(200.0), builds: builds.clone() },
            live_view,
            (600.0, 320.0),
            Env::new(true, scale),
        );
        rt.check_live_only(false);
        rt.frame(0.0);
        assert_eq!(builds.load(Ordering::Relaxed), 1);
        let commits0 = rt.stats.commits;

        let mut prev_prose_h = rect_of(&rt, "prose")[3];
        let mut saw_rewrap = false;
        // Drag 1 px/frame from 201 to 380 so `prose` crosses multiple wrap thresholds.
        for step in 201..=380 {
            let w = step as f32;
            rt.state.live_w.set(w);
            rt.frame(1.0 / 165.0);
            assert_eq!(builds.load(Ordering::Relaxed), 1, "scale {scale} w={w}: zero view() calls during live_width drag");
            assert_eq!(rt.stats.commits, commits0, "scale {scale} w={w}: zero commits during live_width drag");
            assert_eq!(rt.stats.relayouts, 0, "scale {scale} w={w}: zero commit relayouts");
            let prose_h = rect_of(&rt, "prose")[3];
            if (prose_h - prev_prose_h).abs() > 1.0 {
                saw_rewrap = true;
            }
            prev_prose_h = prose_h;

            if matches!(step, 201 | 247 | 310 | 355 | 380) {
                let mut r_ref = Runtime::new(w, ref_view, (600.0, 320.0), Env::new(true, scale));
                r_ref.frame(0.0);
                for key in ["sidebar", "avatar", "nav_label", "main", "unwrapped", "prose", "badge"] {
                    assert_rect_eq(rect_of(&rt, key), rect_of(&r_ref, key), &format!("scale {scale} w={w} key={key}"));
                }
                // Check every instance's geometry, color, clip, border, radii and kind match
                // (atlas UV slots can differ between distinct Runtime atlases after prior drag steps).
                assert_eq!(rt.instances.len(), r_ref.instances.len(), "scale {scale} w={w}: instance count");
                for (k, (a, b)) in rt.instances.iter().zip(&r_ref.instances).enumerate() {
                    assert_eq!(
                        (a.rect, a.fill, a.clip, a.border, a.radii, a.params[1]),
                        (b.rect, b.fill, b.clip, b.border, b.radii, b.params[1]),
                        "scale {scale} w={w}: instance {k} differs from fresh view"
                    );
                }
                let pw = (600.0 * scale).round() as u32;
                let ph = (320.0 * scale).round() as u32;
                assert_eq!(
                    render_cpu(&rt, pw, ph),
                    render_cpu(&r_ref, pw, ph),
                    "scale {scale} w={w}: CPU pixels must match fresh view bit-for-bit"
                );
            }
        }
        assert!(saw_rewrap, "scale {scale}: expected prose to wrap taller as main pane narrowed");
        // Final byte-exact instance check against a normal view() commit on the same atlas.
        let before_commit = instance_bytes(&rt.instances).to_vec();
        rt.update(|s, _| s.committed_w = 380.0);
        rt.frame(0.0);
        assert_eq!(
            before_commit,
            instance_bytes(&rt.instances),
            "scale {scale}: live_width instances must match subsequent normal view() commit byte-for-byte"
        );
    }
}

#[test]
fn live_width_hit_testing_and_on_layout_tx_stay_zero_commit() {
    struct S {
        w: Live<f32>,
        clicks: usize,
        observed_w: f32,
        builds: Arc<AtomicUsize>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        s.builds.fetch_add(1, Ordering::Relaxed);
        row().w_full().h_full()
            .child(
                el().key("left").w(100.0).h_full().live_width(&s.w).fill(PANEL)
                    .on_layout_tx(|st: &mut S, r, tx: &mut Tx| {
                        st.observed_w = r[2];
                        tx.live_only();
                    }),
            )
            .child(
                row().key("right").grow(1.0).h_full().padding(10.0)
                    .child(
                        el().key("btn").size(60.0, 30.0).fill(ACCENT)
                            .on_press(|st: &mut S, tx: &mut Tx| {
                                st.clicks += 1;
                                tx.live_only();
                            }),
                    ),
            )
    }

    let builds = Arc::new(AtomicUsize::new(0));
    let mut rt = Runtime::new(
        S { w: Live::new(100.0), clicks: 0, observed_w: 0.0, builds: builds.clone() },
        view,
        (500.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    // Deliver initial `on_layout_tx`.
    rt.frame(0.0);
    assert_eq!(rt.state.observed_w, 100.0);
    let commits0 = rt.stats.commits;

    // Move left pane to 220 pt: button moves from x=110..170 to x=230..290.
    rt.state.w.set(220.0);
    rt.frame(1.0 / 165.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.state.observed_w, 220.0, "on_layout_tx receives live-resized width");
    assert_eq!(rt.stats.commits, commits0, "live resize + live_only on_layout_tx runs 0 commits");

    // Click at old button position (130, 20): misses.
    rt.pointer_move(130.0, 20.0);
    rt.pointer_down(130.0, 20.0);
    rt.pointer_up(130.0, 20.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.state.clicks, 0, "old button location must not hit after live_width shift");

    // Click at new button position (250, 20): hits!
    rt.pointer_move(250.0, 20.0);
    rt.pointer_down(250.0, 20.0);
    rt.pointer_up(250.0, 20.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.state.clicks, 1, "new button location must hit after live_width shift");
    assert_eq!(builds.load(Ordering::Relaxed), 1, "zero extra view() builds");
    assert_eq!(rt.stats.commits, commits0, "zero extra commits");
}

#[test]
fn live_width_clamps_scroll_pins_stick_bottom_and_updates_growth_stack() {
    struct S {
        w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut stack = col().key("stack").w_full().gap(4.0).growth(GrowthSpec::default());
        for i in 0..8 {
            stack = stack.child(
                col().key(format!("row_{i}")).w_full().padding(4.0)
                    .child(
                        text(format!("Message {i}: a fairly long timeline paragraph that wraps into extra lines as the pane narrows."))
                            .wrap()
                            .w_full()
                            .font(TextStyle::new(13.0, 400.0)),
                    ),
            );
        }
        row().w_full().h_full()
            .child(el().key("side").w(100.0).h_full().live_width(&s.w))
            .child(
                col().key("scroller").grow(1.0).min_w(0.0).h_full()
                    .scroll(ScrollSpec { stick_bottom: true })
                    .child(stack),
            )
    }

    let mut rt = Runtime::new(S { w: Live::new(100.0) }, view, (520.0, 200.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    let scroll_info = |rt: &Runtime<S>| {
        rt.core().scroll_samples()
            .into_iter()
            .find(|p| p.path.ends_with("scroller"))
            .expect("scroller")
    };
    let s0 = scroll_info(&rt);
    assert!(s0.pinned && (s0.offset_y - s0.max_y).abs() < 1e-2, "initially pinned at bottom: {s0:?}");

    // Narrow right pane from 420 -> 180 pt: text wraps much taller, max_y increases, still pinned!
    rt.state.w.set(340.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.stats.commits, commits0, "0 commits on stick_bottom live resize");
    let s1 = scroll_info(&rt);
    assert!(s1.max_y > s0.max_y + 20.0, "narrowing should grow scroll max_y: {} -> {}", s0.max_y, s1.max_y);
    assert!(s1.pinned && (s1.offset_y - s1.max_y).abs() < 1e-2, "stick_bottom stays pinned at new bottom: {s1:?}");

    // Unpin by scrolling up slightly from the new bottom, then widen back to 420 pt: offset clamps to smaller max_y.
    let target_y = (s1.max_y - 10.0).max(0.0);
    rt.update(|_, tx| {
        tx.release_stick_bottom("scroller");
        tx.scroll_to_y("scroller", target_y);
    });
    rt.frame(0.0);
    let commits1 = rt.stats.commits;
    let s_up = scroll_info(&rt);
    assert!(!s_up.pinned && s_up.offset_y > s0.max_y, "expected scrolled offset past wide max_y: {s_up:?} vs {}", s0.max_y);

    rt.state.w.set(100.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.stats.commits, commits1, "0 commits when widening clamps scroll offset");
    let s2 = scroll_info(&rt);
    assert!((s2.max_y - s0.max_y).abs() < 1e-2, "max_y returned to original: {s2:?} vs {s0:?}");
    assert!(s2.offset_y <= s2.max_y + 1e-3, "scroll offset clamped to new max_y: {s2:?}");
}

#[test]
fn live_width_updates_anchored_overlay_and_reconciles_with_view() {
    struct S {
        committed_w: f32,
        live_w: Live<f32>,
        bind: bool,
        tag: usize,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut side = el().key("side").w(s.committed_w).h_full().fill(PANEL);
        if s.bind {
            side = side.live_width(&s.live_w);
        }
        el().w_full().h_full()
            .child(
                row().w_full().h_full()
                    .child(side)
                    .child(
                        row().grow(1.0).h_full().padding(12.0)
                            .child(el().key("trigger").size(40.0, 24.0).fill(ACCENT))
                            .child(text(format!("t{}", s.tag))),
                    ),
            )
            .child(
                el().key("popover").size(80.0, 30.0).fill(WHITE)
                    .anchored("trigger", Side::Bottom, Align::Start, 4.0),
            )
    }

    let mut rt = Runtime::new(
        S { committed_w: 120.0, live_w: Live::new(120.0), bind: true, tag: 0 },
        view,
        (600.0, 240.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let trig0 = rect_of(&rt, "trigger");
    let pop0 = rect_of(&rt, "popover");

    // Shift sidebar +75 pt live.
    rt.state.live_w.set(195.0);
    rt.frame(1.0 / 165.0);
    assert_eq!(rt.stats.commits, commits0, "0 commits");
    let trig1 = rect_of(&rt, "trigger");
    let pop1 = rect_of(&rt, "popover");
    assert!((trig1[0] - (trig0[0] + 75.0)).abs() < 1e-3);
    assert!((pop1[0] - (pop0[0] + 75.0)).abs() < 1e-3, "anchored popover must track live-shifted trigger: {pop0:?} -> {pop1:?}");

    // Mid-drag unrelated view rebuild while committed_w is STILL 120: no jump!
    rt.update(|s, _| s.tag += 1);
    rt.frame(0.0);
    assert_rect_eq(rect_of(&rt, "side"), [0.0, 0.0, 195.0, 240.0], "mid-drag view commit keeps live width");
    assert_rect_eq(rect_of(&rt, "popover"), pop1, "mid-drag view commit keeps popover aligned");

    // Drag release: commit final width and drop binding -> zero jump!
    rt.update(|s, _| {
        s.committed_w = 195.0;
        s.bind = false;
    });
    rt.frame(0.0);
    assert_rect_eq(rect_of(&rt, "side"), [0.0, 0.0, 195.0, 240.0], "unbind reconciliation keeps exact width");
    assert_rect_eq(rect_of(&rt, "popover"), pop1, "unbind reconciliation keeps popover exact");
}

#[test]
fn live_width_and_height_sanitize_nan_inf_negative_and_huge_values() {
    struct S {
        w: Live<f32>,
        h: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().w_full().h_full()
            .child(el().key("box").size(150.0, 80.0).live_width(&s.w).live_height(&s.h).fill(ACCENT))
            .child(el().key("below").w_full().grow(1.0).fill(BG))
    }

    // Unit check of `sanitize_live_size` directly on non-finite, negative, -0.0 and huge inputs.
    assert_eq!(super::sanitize_live_size(f32::NAN), None);
    assert_eq!(super::sanitize_live_size(f32::INFINITY), None);
    assert_eq!(super::sanitize_live_size(f32::NEG_INFINITY), None);
    assert_eq!(super::sanitize_live_size(-10.0).map(f32::to_bits), Some(0.0_f32.to_bits()));
    assert_eq!(super::sanitize_live_size(-0.0).map(f32::to_bits), Some(0.0_f32.to_bits()));
    assert_eq!(super::sanitize_live_size(1e30), Some(super::MAX_LIVE_SIZE));

    // `Live::new(NaN)` defaults to 0.0; `Live::new(+inf)` saturates to `MAX_LIVE_SIZE`.
    let mut rt = Runtime::new(
        S { w: Live::new(f32::NAN), h: Live::new(f32::INFINITY) },
        view,
        (400.0, 300.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    let init_r = rect_of(&rt, "box");
    assert!(init_r.iter().all(|v| v.is_finite()), "initial non-finite stays finite: {init_r:?}");
    assert_eq!(init_r[2], 0.0);
    assert_eq!(init_r[3], super::MAX_LIVE_SIZE);
    let commits0 = rt.stats.commits;

    // Valid live resize.
    rt.state.w.set(210.0);
    rt.state.h.set(110.0);
    rt.frame(1.0 / 120.0);
    assert_rect_eq(rect_of(&rt, "box"), [0.0, 0.0, 210.0, 110.0], "valid live_width + live_height");
    assert_rect_eq(rect_of(&rt, "below"), [0.0, 110.0, 400.0, 190.0], "sibling shifts with live_height");

    // NaN writes during drag are ignored, keeping the last valid dimensions.
    rt.state.w.set(f32::NAN);
    rt.state.h.set(f32::NAN);
    rt.frame(1.0 / 120.0);
    assert_rect_eq(rect_of(&rt, "box"), [0.0, 0.0, 210.0, 110.0], "NaN update ignored");

    // -inf clamps to 0.0 and +inf clamps to MAX_LIVE_SIZE without NaN/inf.
    rt.state.w.set(f32::NEG_INFINITY);
    rt.state.h.set(f32::INFINITY);
    rt.frame(1.0 / 120.0);
    let inf_r = rect_of(&rt, "box");
    assert_eq!(inf_r[2], 0.0);
    assert_eq!(inf_r[3], super::MAX_LIVE_SIZE);

    // Negative and -0.0 clamp to +0.0.
    rt.state.w.set(-42.0);
    rt.state.h.set(-0.0);
    rt.frame(1.0 / 120.0);
    let r = rect_of(&rt, "box");
    assert_eq!(r[2].to_bits(), 0.0_f32.to_bits());
    assert_eq!(r[3].to_bits(), 0.0_f32.to_bits());

    // Huge finite values clamp to MAX_LIVE_SIZE without NaN/inf.
    rt.state.w.set(1e25);
    rt.state.h.set(f32::MAX);
    rt.frame(1.0 / 120.0);
    let r = rect_of(&rt, "box");
    assert!(r.iter().all(|v| v.is_finite()), "huge clamped size stays finite: {r:?}");
    assert_eq!(rt.stats.commits, commits0, "all sanitization updates ran 0 commits");
}

#[test]
fn live_width_smoothed_spring_and_tween_animate_without_commits() {
    struct S {
        spring_w: Live<f32>,
        tween_w: Tween<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().w_full().h_full()
            .child(el().key("spring_box").w(100.0).h(30.0).live_width(s.spring_w.smooth(Spring::new(0.2, 0.0))).fill(ACCENT))
            .child(el().key("tween_box").w(100.0).h(30.0).live_width(&s.tween_w).fill(PANEL))
    }

    let mut rt = Runtime::new(
        S {
            spring_w: Live::new(100.0),
            tween_w: Tween::linear(100.0, 260.0, Duration::from_millis(200)),
        },
        view,
        (400.0, 100.0),
        Env::new(true, 1.0),
    );
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    rt.state.spring_w.set(240.0);
    let active = rt.frame(0.05);
    assert!(active, "spring + tween live_width should animate");
    let sw = rect_of(&rt, "spring_box")[2];
    let tw = rect_of(&rt, "tween_box")[2];
    assert!(sw > 100.5 && sw < 239.5, "spring_box mid-flight width expected in (100, 240), got {sw}");
    assert!(tw > 100.5 && tw < 259.5, "tween_box mid-flight width expected in (100, 260), got {tw}");
    let spring_info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("spring_box")).unwrap();
    assert!(spring_info.moving, "ElementInfo::moving reflects active live_width spring");

    for _ in 0..80 {
        rt.frame(1.0 / 60.0);
    }
    assert!((rect_of(&rt, "spring_box")[2] - 240.0).abs() < 0.2, "spring_box settles at 240");
    assert!((rect_of(&rt, "tween_box")[2] - 260.0).abs() < 0.2, "tween_box settles at 260");
    assert!(!rt.animating, "smoothed live_width settles to idle");
    assert_eq!(rt.stats.commits, commits0, "0 commits across full spring/tween animation");
}

#[cfg(debug_assertions)]
#[test]
fn debug_live_only_check_stays_quiet_for_live_width_and_catches_real_state_drift() {
    struct S {
        w: Live<f32>,
        label: String,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        row().w_full().h_full()
            .child(
                el().key("handle").w(120.0).h_full().live_width(&s.w).fill(PANEL)
                    .on_press(|st: &mut S, tx: &mut Tx| {
                        st.w.set(st.w.get() + 10.0);
                        tx.live_only();
                    }),
            )
            .child(
                el().key("cheat").grow(1.0).h_full().fill(BG)
                    .child(text(s.label.clone()).key("lbl"))
                    .on_press(|st: &mut S, tx: &mut Tx| {
                        st.w.set(st.w.get() + 5.0);
                        st.label = "mutated".into();
                        tx.live_only();
                    }),
            )
    }

    let mut rt = Runtime::new(
        S { w: Live::new(120.0), label: "clean".into() },
        view,
        (400.0, 120.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    // Advance past debug LIVE_ONLY_CHECK (0.25s) and trigger a legitimate live_width update.
    rt.frame(0.3);
    rt.pointer_move(40.0, 40.0);
    rt.pointer_down(40.0, 40.0);
    rt.pointer_up(40.0, 40.0);
    rt.frame(0.016);
    assert!(
        rt.live_only_warnings().is_empty(),
        "legitimate live_width update must not trigger false-positive warning: {:?}",
        rt.live_only_warnings()
    );

    // Advance past 0.25s again and mutate a real view-read field alongside live_width.
    rt.frame(0.3);
    rt.pointer_move(260.0, 40.0);
    rt.pointer_down(260.0, 40.0);
    rt.pointer_up(260.0, 40.0);
    rt.frame(0.016);
    assert!(
        !rt.live_only_warnings().is_empty(),
        "real view-read state mutation alongside live_width must still warn"
    );
}

#[test]
fn paint_keep_reuses_interior_and_offscreen_subtrees_across_clipped_pane_resize() {
    let _spatial = rune_runtime::runtime::paint::spatial::guard_spatial_nodes_for_test(false);
    struct S {
        pane_w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        let mut list = col().key("list").w_full().padding(8.0).gap(6.0);
        for i in 0..24 {
            list = list.child(
                row().key(format!("card_{i}")).w(180.0).h(28.0).fill(PANEL).padding(4.0).gap(6.0)
                    .child(el().key(format!("dot_{i}")).size(16.0, 16.0).radius(3.0).fill(ACCENT))
                    .child(text(format!("Item {i}")).font(TextStyle::new(12.0, 400.0)).color(WHITE)),
            );
        }
        // Wide child that crosses the moving right clip edge at ~360..400 pt: must repaint freshly.
        list = list.child(el().key("edge_bar").w(390.0).h(12.0).fill(ACCENT));

        row().w_full().h_full()
            .child(
                col().key("pane").w(400.0).h(200.0).live_width(&s.pane_w)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(list),
            )
            .child(el().key("right").grow(1.0).h_full().fill(BG))
    }

    for force_copy in [false, true] {
        let mut rt = Runtime::new(
            S { pane_w: Live::new(400.0) },
            view,
            (600.0, 200.0),
            Env::new(true, 1.25),
        );
        rt.check_live_only(false);
        rt.core_mut().paint.keep_mut().force_copy = force_copy;
        rt.frame(0.0);

        let mut total_kept = 0usize;
        for w in [399.0_f32, 398.0, 397.0, 380.0, 360.0] {
            rt.state.pane_w.set(w);
            rt.frame(1.0 / 165.0);
            total_kept += rt.core().paint.keep_last_kept();
            assert_eq!(rt.core().paint.keep_check_mismatches(), 0, "force_copy={force_copy} w={w}");
        }
        assert!(
            total_kept > 100,
            "force_copy={force_copy}: expected PaintKeep to reuse interior & offscreen card subtrees across pane clip resize, got {total_kept}"
        );

        if force_copy {
            let copied = instance_bytes(&rt.instances).to_vec();
            rt.core_mut().paint.keep_mut().off_once = true;
            rt.frame(0.0);
            assert_eq!(
                copied,
                instance_bytes(&rt.instances),
                "consecutive force_copy clip-reused instances must match fresh paint byte-for-byte"
            );
        }
    }
}

#[test]
fn live_height_virtual_rows_stays_zero_commit_inside_overscan_and_remounts_when_crossing() {
    struct S {
        h: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        col().w_full().h_full()
            .child(
                col().key("vp").w_full().h(120.0).live_height(&s.h)
                    .scroll(ScrollSpec { stick_bottom: false })
                    .child(
                        col().key("vlist").w_full()
                            .growth(GrowthSpec::default())
                            .virtual_rows(
                                200,
                                24.0,
                                |_: &S, i| format!("vr_{i}").into(),
                                |_: &S, i| {
                                    row().w_full().h(24.0).fill(PANEL)
                                        .child(text(format!("Row {i}")).color(WHITE))
                                },
                            ),
                    ),
            )
            .child(el().grow(1.0).w_full().fill(BG))
    }

    let mut rt = Runtime::new(S { h: Live::new(240.0) }, view, (400.0, 900.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    // Let initial spread-mounted overscan rows finish mounting before starting the drag.
    for _ in 0..80 {
        if !rt.animating && rt.wake_deadline().is_none() {
            break;
        }
        rt.frame(1.0 / 60.0);
    }
    let commits0 = rt.stats.commits;

    // 1 px drag back and forth strictly inside mounted overscan -> 0 commits!
    for h in (230..240).rev().chain(231..=240) {
        rt.state.h.set(h as f32);
        rt.frame(1.0 / 165.0);
    }
    assert_eq!(rt.stats.commits, commits0, "1 px live_height drag inside overscan runs 0 commits");

    // Large growth past overscan -> remounts virtual rows seamlessly so lower rows exist.
    rt.state.h.set(820.0);
    rt.frame(1.0 / 165.0);
    let mounted_row_30 = rt.elements().iter().any(|e| e.key.as_deref() == Some("vr_30"));
    assert!(mounted_row_30, "growing virtual viewport past overscan must mount newly visible rows");
}

#[test]
fn live_width_guards_growth_active_and_reuses_measure_scratch() {
    struct S {
        side_w: Live<f32>,
        wrap_w: Live<f32>,
    }

    fn view(s: &S, _: &mut Cx<S>) -> El {
        row().w_full().h_full()
            .child(el().key("side").w(100.0).h_full().live_width(&s.side_w).fill(PANEL))
            .child(
                col().key("fixed_growth").w(180.0).h_full().gap(4.0).growth(GrowthSpec::default())
                    .child(el().key("f0").w_full().h(24.0).fill(PANEL))
                    .child(el().key("f1").w_full().h(24.0).fill(PANEL)),
            )
            .child(
                col().key("centered_growth").grow(1.0).min_w(0.0).h_full().center().growth(GrowthSpec::default())
                    .child(col().key("capped_row").w_full().max_w(160.0).h(28.0).fill(ACCENT)),
            )
            .child(
                col().key("wrap_growth").w(320.0).h_full().live_width(&s.wrap_w).gap(4.0).growth(GrowthSpec::default())
                    .child(
                        col().key("wrap_row").w_full().child(
                            text("Long wrapped paragraph with enough words to force multiple line breaks when the container narrows sharply.")
                                .key("wrap_txt")
                                .wrap()
                                .w_full()
                                .font(TextStyle::new(14.0, 400.0))
                                .color(WHITE),
                        ),
                    ),
            )
    }

    let make = |force_full: bool| {
        let mut rt = Runtime::new(
            S { side_w: Live::new(100.0), wrap_w: Live::new(320.0) },
            view,
            (900.0, 400.0),
            Env::new(true, 1.0),
        );
        rt.check_live_only(false);
        rt.set_system_reduced_motion(false);
        rt.core_mut().frame.live_size_scratch.force_full_scan = force_full;
        rt.frame(0.0);
        for _ in 0..360 {
            if !rt.frame(1.0 / 60.0) && !rt.motion.growth_active() {
                break;
            }
        }
        assert!(!rt.motion.growth_active(), "settled stacks must clear growth_active");
        rt
    };

    let (mut rt, mut rt_full) = (make(false), make(true));
    assert_eq!(rt.motion.stacks.len(), 3);
    let commits0 = rt.stats.commits;
    let h_wide = rect_of(&rt, "wrap_row")[3];

    // Resizing an unrelated sibling (and shrinking a centered growth stack whose `max_w` row stays
    // unchanged) must keep `growth_active == false` and leave `MeasureScratch` cleared and warm.
    rt.state.side_w.set(140.0);
    rt_full.state.side_w.set(140.0);
    rt.frame(0.0);
    rt_full.frame(0.0);
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(rect_of(&rt, "side")[2], 140.0);
    assert_eq!(rect_of(&rt, "centered_growth")[2], 260.0);
    assert_eq!(rect_of(&rt, "capped_row")[2], 160.0);
    assert!(!rt.motion.growth_active(), "unchanged growth stacks must not flip growth_active");
    let cap0 = {
        let m = &rt.core().frame.live_size_scratch.measure;
        assert!(m.prev_widths.is_empty() && m.min_content.is_empty() && m.min_content_width.is_empty() && m.dropped_in_measure.is_empty());
        assert!(m.prev_widths.capacity() > 0, "prev_widths scratch should stay warm");
        m.prev_widths.capacity()
    };
    let ptr0 = rt.core().frame.live_size_scratch.measure.prev_widths.as_ptr();

    rt.state.side_w.set(180.0);
    rt_full.state.side_w.set(180.0);
    rt.frame(0.0);
    rt_full.frame(0.0);
    assert!(!rt.motion.growth_active(), "repeated unchanged live_width must keep growth_active false");
    assert!(rt.core().frame.live_size_scratch.index_hits >= 1);
    assert_eq!(rt.core().frame.live_size_scratch.measure.prev_widths.capacity(), cap0);
    assert_eq!(rt.core().frame.live_size_scratch.measure.prev_widths.as_ptr(), ptr0);

    // Narrowing `wrap_growth` so its row wraps taller must re-arm `growth_active` and match full scan.
    rt.state.wrap_w.set(100.0);
    rt_full.state.wrap_w.set(100.0);
    rt.frame(0.0);
    rt_full.frame(0.0);
    assert!(rect_of(&rt, "wrap_row")[3] > h_wide + 10.0, "narrowing must wrap row taller");
    assert!(rt.motion.growth_active(), "row height wrap during live_width must re-arm growth_active");
    assert_rect_eq(rect_of(&rt, "wrap_row"), rect_of(&rt_full, "wrap_row"), "narrow parity");

    // Repeated wide/narrow ticks must match full scan with zero stale scratch entries.
    for w in [320.0, 120.0, 260.0] {
        rt.state.wrap_w.set(w);
        rt_full.state.wrap_w.set(w);
        rt.frame(1.0 / 60.0);
        rt_full.frame(1.0 / 60.0);
        assert_eq!(rt.stats.commits, commits0);
        assert_rect_eq(rect_of(&rt, "wrap_row"), rect_of(&rt_full, "wrap_row"), "repeated tick parity");
    }
    rt.core_mut().frame.live_size_scratch.rest();
    assert!(rt.core().frame.live_size_scratch.measure.prev_widths.is_empty());
    assert!(rt.core().frame.live_size_scratch.measure.prev_widths.capacity() <= 64);
}
