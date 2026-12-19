//! Headless, hit-test, motion, `PaintKeep`, and CPU-boot pixel tests for
//! [`El::live_w_frac`] and [`El::live_h_frac`].

use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use std::time::Duration;

use super::*;
use crate::color::Color;
use crate::el::{col, el, row};
use crate::render::cpu_boot::{self, Scene as CpuScene, Target};
use crate::{Anim, Curve, Easing, Env, Live, Spring, Transition, Tween};

const WHITE: Color = Color { r: 1.0, g: 1.0, b: 1.0, a: 1.0 };

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let scene = CpuScene::new(&rt.instances, &rt.text.atlas, &rt.images, (w, h), [0.0, 0.0, 0.0, 1.0]).srgb_blend(true).spatial_nodes(rt.spatial_nodes());
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn px_luma(px: &[u8], stride_w: u32, x: u32, y: u32) -> u8 {
    let i = ((y * stride_w + x) * 4) as usize;
    // Bgra8: B, G, R, A — for white over black all colour channels match.
    px[i + 2]
}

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

#[test]
fn live_h_frac_and_live_w_frac_origins_clamping_and_zero_commits() {
    struct S {
        h_bottom: Live<f32>,
        h_center: Live<f32>,
        h_top: Live<f32>,
        w_left: Live<f32>,
        w_center: Live<f32>,
        w_right: Live<f32>,
        bound: bool,
        builds: Arc<AtomicUsize>,
    }
    let builds = Arc::new(AtomicUsize::new(0));
    let state = S {
        h_bottom: Live::new(1.0),
        h_center: Live::new(1.0),
        h_top: Live::new(1.0),
        w_left: Live::new(1.0),
        w_center: Live::new(1.0),
        w_right: Live::new(1.0),
        bound: true,
        builds: builds.clone(),
    };
    let view = |s: &S, _: &mut Cx<S>| {
        s.builds.fetch_add(1, Ordering::Relaxed);
        let mut hb = el().key("hb").size(4.0, 20.0).origin(0.5, 1.0).fill(WHITE);
        let mut hc = el().key("hc").size(4.0, 20.0).fill(WHITE);
        let mut ht = el().key("ht").size(4.0, 20.0).origin(0.5, 0.0).fill(WHITE);
        let mut wl = el().key("wl").size(40.0, 6.0).origin(0.0, 0.5).fill(WHITE);
        let mut wc = el().key("wc").size(40.0, 6.0).fill(WHITE);
        let mut wr = el().key("wr").size(40.0, 6.0).origin(1.0, 0.5).fill(WHITE);
        if s.bound {
            hb = hb.live_h_frac(&s.h_bottom);
            hc = hc.live_h_frac(&s.h_center);
            ht = ht.live_h_frac(&s.h_top);
            wl = wl.live_w_frac(&s.w_left);
            wc = wc.live_w_frac(&s.w_center);
            wr = wr.live_w_frac(&s.w_right);
        }
        col()
            .size(200.0, 120.0)
            .child(
                row()
                    .gap(4.0)
                    .child(el().key("sib_l").size(10.0, 20.0).fill(WHITE))
                    .child(hb)
                    .child(hc)
                    .child(ht)
                    .child(el().key("sib_r").size(10.0, 20.0).fill(WHITE)),
            )
            .child(wl)
            .child(wc)
            .child(wr)
    };
    let mut rt = Runtime::new(state, view, (200.0, 120.0), Env::new(true, 2.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let builds0 = builds.load(Ordering::Relaxed);
    let sib_l0 = rect_of(&rt, "sib_l");
    let sib_r0 = rect_of(&rt, "sib_r");

    assert_rect_eq(rect_of(&rt, "hb"), [14.0, 0.0, 4.0, 20.0], "hb @ 1.0");
    assert_rect_eq(rect_of(&rt, "hc"), [22.0, 0.0, 4.0, 20.0], "hc @ 1.0");
    assert_rect_eq(rect_of(&rt, "ht"), [30.0, 0.0, 4.0, 20.0], "ht @ 1.0");
    assert_rect_eq(rect_of(&rt, "wl"), [0.0, 20.0, 40.0, 6.0], "wl @ 1.0");
    assert_rect_eq(rect_of(&rt, "wc"), [0.0, 26.0, 40.0, 6.0], "wc @ 1.0");
    assert_rect_eq(rect_of(&rt, "wr"), [0.0, 32.0, 40.0, 6.0], "wr @ 1.0");

    // 0.5 across all origins: zero commits, zero view rebuilds, zero offscreen layers, siblings untouched.
    rt.state.h_bottom.set(0.5);
    rt.state.h_center.set(0.5);
    rt.state.h_top.set(0.5);
    rt.state.w_left.set(0.5);
    rt.state.w_center.set(0.5);
    rt.state.w_right.set(0.5);
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.stats.commits, commits0, "live frac must not commit");
    assert_eq!(builds.load(Ordering::Relaxed), builds0, "live frac must not rebuild view");
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_eq!(
        rt.instances.iter().filter(|i| i.kind() == Some(crate::render::Kind::LayerEnd)).count(),
        0,
        "live frac must not allocate offscreen layers"
    );
    assert_rect_eq(rect_of(&rt, "sib_l"), sib_l0, "left sibling untouched");
    assert_rect_eq(rect_of(&rt, "sib_r"), sib_r0, "right sibling untouched");
    assert_rect_eq(rect_of(&rt, "hb"), [14.0, 10.0, 4.0, 10.0], "hb @ 0.5 bottom-up");
    assert_rect_eq(rect_of(&rt, "hc"), [22.0, 5.0, 4.0, 10.0], "hc @ 0.5 centered");
    assert_rect_eq(rect_of(&rt, "ht"), [30.0, 0.0, 4.0, 10.0], "ht @ 0.5 top-down");
    assert_rect_eq(rect_of(&rt, "wl"), [0.0, 20.0, 20.0, 6.0], "wl @ 0.5 left-to-right");
    assert_rect_eq(rect_of(&rt, "wc"), [10.0, 26.0, 20.0, 6.0], "wc @ 0.5 centered");
    assert_rect_eq(rect_of(&rt, "wr"), [20.0, 32.0, 20.0, 6.0], "wr @ 0.5 right-to-left");

    // 0.0, negative clamping, NaN rejection, and > 1.0 (spring overshoot / expansion).
    rt.state.h_bottom.set(0.0);
    rt.state.h_center.set(-0.4);
    assert!(!rt.state.h_top.set(f32::NAN), "NaN is ignored");
    rt.state.w_left.set(0.0);
    rt.state.w_center.set(1.25);
    rt.state.w_right.set(-2.0);
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.stats.commits, commits0);
    assert_eq!(builds.load(Ordering::Relaxed), builds0);
    assert_rect_eq(rect_of(&rt, "hb"), [14.0, 20.0, 4.0, 0.0], "hb @ 0.0");
    assert_rect_eq(rect_of(&rt, "hc"), [22.0, 10.0, 4.0, 0.0], "hc clamped negative -> 0.0");
    assert_rect_eq(rect_of(&rt, "ht"), [30.0, 0.0, 4.0, 10.0], "ht keeps previous after NaN");
    assert_rect_eq(rect_of(&rt, "wl"), [0.0, 20.0, 0.0, 6.0], "wl @ 0.0");
    assert_rect_eq(rect_of(&rt, "wc"), [-5.0, 26.0, 50.0, 6.0], "wc @ 1.25");
    assert_rect_eq(rect_of(&rt, "wr"), [40.0, 32.0, 0.0, 6.0], "wr clamped negative -> 0.0");

    // Unbinding restores laid-out size (1.0).
    rt.state.bound = false;
    rt.invalidate();
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.paint_keep_mismatches(), 0);
    assert_rect_eq(rect_of(&rt, "hb"), [14.0, 0.0, 4.0, 20.0], "hb unbound restores full height");
    assert_rect_eq(rect_of(&rt, "wl"), [0.0, 20.0, 40.0, 6.0], "wl unbound restores full width");
}

#[test]
fn pill_meter_keeps_width_and_circular_caps_in_cpu_boot_pixels() {
    // Two 3 x 22 pt pill bars with .radius(1.5) inside a centered flex row at 2x scale:
    // bar_bottom (origin 0.5, 1.0) and bar_center (origin 0.5, 0.5).
    struct S {
        level: Live<f32>,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        row()
            .size(32.0, 32.0)
            .padding(5.0)
            .gap(6.0)
            .child(
                el().key("bar_bottom")
                    .size(3.0, 22.0)
                    .radius(1.5)
                    .origin(0.5, 1.0)
                    .fill(WHITE)
                    .live_h_frac(&s.level),
            )
            .child(
                el().key("bar_center")
                    .size(3.0, 22.0)
                    .radius(1.5)
                    .origin(0.5, 0.5)
                    .fill(WHITE)
                    .live_h_frac(&s.level),
            )
    };
    let mut rt = Runtime::new(S { level: Live::new(1.0) }, view, (32.0, 32.0), Env::new(true, 2.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;

    // 1. At 1.0: bar_bottom is at [5, 5, 3, 22] pt = [10..16, 10..54] px;
    //    bar_center is at [14, 5, 3, 22] pt = [28..34, 10..54] px.
    let px_full = render_cpu(&rt, 64, 64);
    assert_eq!(px_luma(&px_full, 64, 13, 32), 255, "full bar center is white");
    assert_eq!(px_luma(&px_full, 64, 10, 32), 255, "full bar left edge keeps full 3 pt (6 px) width");
    assert_eq!(px_luma(&px_full, 64, 15, 32), 255, "full bar right edge keeps full 3 pt (6 px) width");
    assert_eq!(px_luma(&px_full, 64, 9, 32), 0, "outside bar left is black");
    assert_eq!(px_luma(&px_full, 64, 16, 32), 0, "outside bar right is black");
    // Circular cap check at top of full bar (y = 10 px): corners (10, 10) and (15, 10) are cut by
    // the 3 px radius semicircle, while center (12, 10) is lit.
    let full_cap_corner = px_luma(&px_full, 64, 10, 10);
    let full_cap_mid = px_luma(&px_full, 64, 12, 10);
    assert!(full_cap_mid > 200, "full cap center lit ({full_cap_mid})");
    assert!(full_cap_corner < 40, "full cap corner rounded off ({full_cap_corner})");

    // 2. At 0.5: height halves to 11 pt (22 px), width stays 3 pt (6 px), circular caps unchanged!
    rt.state.level.set(0.5);
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.stats.commits, commits0);
    assert_rect_eq(rect_of(&rt, "bar_bottom"), [5.0, 16.0, 3.0, 11.0], "bar_bottom @ 0.5");
    assert_rect_eq(rect_of(&rt, "bar_center"), [14.0, 10.5, 3.0, 11.0], "bar_center @ 0.5");
    let px_half = render_cpu(&rt, 64, 64);
    // bar_bottom occupies px x=10..16, y=32..54: upper half (y=10..31) is pure black.
    assert_eq!(px_luma(&px_half, 64, 13, 20), 0, "bar_bottom upper half is empty");
    assert_eq!(px_luma(&px_half, 64, 10, 42), 255, "bar_bottom keeps full 3 pt width at 0.5");
    assert_eq!(px_luma(&px_half, 64, 15, 42), 255, "bar_bottom right edge keeps full 3 pt width at 0.5");
    // Top cap at y = 32 px must match the full bar's circular cap (not squashed!).
    assert_eq!(
        px_luma(&px_half, 64, 10, 32),
        full_cap_corner,
        "bar_bottom @ 0.5 keeps identical circular cap corner"
    );
    assert_eq!(
        px_luma(&px_half, 64, 12, 32),
        full_cap_mid,
        "bar_bottom @ 0.5 keeps identical circular cap center"
    );
    // bar_center occupies px x=28..34, y=21..43: symmetric top/bottom margins empty.
    assert_eq!(px_luma(&px_half, 64, 31, 14), 0, "bar_center above is empty");
    assert_eq!(px_luma(&px_half, 64, 31, 50), 0, "bar_center below is empty");
    assert_eq!(px_luma(&px_half, 64, 28, 32), 255, "bar_center keeps full 3 pt width at 0.5");
    assert_eq!(px_luma(&px_half, 64, 33, 32), 255, "bar_center right edge keeps full 3 pt width at 0.5");
    assert_eq!(px_luma(&px_half, 64, 28, 21), full_cap_corner, "bar_center @ 0.5 top cap stays circular");
    assert_eq!(px_luma(&px_half, 64, 28, 42), full_cap_corner, "bar_center @ 0.5 bottom cap stays circular");

    // 3. At 3.0 / 22.0: bar_bottom becomes a 3 x 3 pt (6 x 6 px) circular dot at bottom!
    rt.state.level.set(3.0 / 22.0);
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.stats.commits, commits0);
    let px_dot = render_cpu(&rt, 64, 64);
    // Bottom-anchored 6x6 px dot at x=10..16, y=48..54.
    assert_eq!(px_luma(&px_dot, 64, 13, 51), 255, "3x3 dot center is opaque white");
    assert_eq!(px_luma(&px_dot, 64, 10, 48), full_cap_corner, "3x3 dot top-left corner is circular");
    assert_eq!(px_luma(&px_dot, 64, 15, 53), full_cap_corner, "3x3 dot bottom-right corner is circular");
    assert_eq!(px_luma(&px_dot, 64, 13, 46), 0, "above 3x3 dot is black");

    // 4. At 0.0: zero pixels painted anywhere!
    rt.state.level.set(0.0);
    assert!(!rt.frame(1.0 / 120.0));
    assert_eq!(rt.stats.commits, commits0);
    let px_zero = render_cpu(&rt, 64, 64);
    assert!(
        px_zero.chunks_exact(4).all(|c| c[0] == 0 && c[1] == 0 && c[2] == 0),
        "level 0.0 must draw zero pixels"
    );
}

#[test]
fn horizontal_progress_bar_left_origin_cpu_boot_pixels() {
    struct S {
        progress: Live<f32>,
    }
    let view = |s: &S, _: &mut Cx<S>| {
        el().size(60.0, 20.0).padding(4.0).child(
            el().key("fill")
                .size(40.0, 6.0)
                .radius(3.0)
                .origin(0.0, 0.5)
                .fill(WHITE)
                .live_w_frac(&s.progress),
        )
    };
    let mut rt = Runtime::new(S { progress: Live::new(0.5) }, view, (60.0, 20.0), Env::new(true, 2.0));
    rt.frame(0.0);
    assert_rect_eq(rect_of(&rt, "fill"), [4.0, 4.0, 20.0, 6.0], "progress @ 0.5");
    // Fill occupies px x=8..48, y=8..20.
    let px = render_cpu(&rt, 120, 40);
    assert_eq!(px_luma(&px, 120, 28, 8), 255, "height stays full 6 pt (12 px) top");
    assert_eq!(px_luma(&px, 120, 28, 19), 255, "height stays full 6 pt (12 px) bottom");
    assert_eq!(px_luma(&px, 120, 49, 14), 0, "past 50% width is black");
    // Rounded right cap at x = 47 px: top-right corner (47, 8) rounded off while center (47, 14) lit.
    assert!(px_luma(&px, 120, 47, 14) > 200, "right cap middle lit");
    assert!(px_luma(&px, 120, 47, 8) < 40, "right cap corner stays circular");
}

#[test]
fn smooth_asymmetric_rest_tween_and_live_only() {
    struct S {
        level: Live<f32>,
        tween: Tween<f32>,
        builds: Arc<AtomicUsize>,
    }
    let builds = Arc::new(AtomicUsize::new(0));
    let state = S {
        level: Live::new(0.2),
        tween: Tween::linear(0.0, 1.0, Duration::from_millis(200)),
        builds: builds.clone(),
    };
    let view = |s: &S, _: &mut Cx<S>| {
        s.builds.fetch_add(1, Ordering::Relaxed);
        row()
            .size(120.0, 60.0)
            .child(
                el().key("bar")
                    .size(10.0, 40.0)
                    .origin(0.5, 1.0)
                    .fill(WHITE)
                    .live_h_frac(s.level.smooth(Spring::new(0.15, 0.0)).rest(Spring::new(0.6, 0.0))),
            )
            .child(
                el().key("prog")
                    .size(80.0, 10.0)
                    .origin(0.0, 0.5)
                    .fill(WHITE)
                    .live_w_frac(&s.tween),
            )
            .child(
                el().key("btn")
                    .size(20.0, 20.0)
                    .on_press(|s: &mut S, tx: &mut Tx| {
                        s.level.set(0.8);
                        tx.live_only();
                    }),
            )
    };
    let mut rt = Runtime::new(state, view, (120.0, 60.0), Env::new(true, 1.0));
    rt.check_live_only(false);
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let builds0 = builds.load(Ordering::Relaxed);
    assert_rect_eq(rect_of(&rt, "bar"), [0.0, 32.0, 10.0, 8.0], "bar starts at 0.2");
    assert_rect_eq(rect_of(&rt, "prog"), [10.0, 0.0, 0.0, 10.0], "tween starts at 0.0");

    // Advance tween halfway (0.1 s = 50%).
    assert!(rt.frame(0.1));
    assert!((rect_of(&rt, "prog")[2] - 40.0).abs() < 0.5, "tween at 50%: {:?}", rect_of(&rt, "prog"));
    // Finish tween.
    rt.frame(0.15);
    assert_rect_eq(rect_of(&rt, "prog"), [10.0, 0.0, 80.0, 10.0], "tween landed at 1.0");
    assert_eq!(rt.stats.commits, commits0);

    // Rising edge via Tx::live_only() press uses fast attack spring (0.15 s).
    let (bx, by) = rt.find("btn").unwrap();
    rt.pointer_down(bx, by);
    rt.pointer_up(bx, by);
    assert!(rt.frame(0.05), "smooth live_h_frac animates");
    let bar_info = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("bar")).unwrap();
    assert!(bar_info.moving, "ElementInfo::moving reports active live_h_frac spring");
    let rise_delta = bar_info.rect[3] - 8.0;
    assert!(rise_delta > 6.0 && bar_info.rect[3] < 32.0, "rising mid-flight: {}", bar_info.rect[3]);

    // Settle at 0.8 (h = 32.0).
    for _ in 0..180 {
        if !rt.frame(1.0 / 120.0) {
            break;
        }
    }
    assert!(!rt.animating, "smoothed live_h_frac settles cleanly");
    assert_rect_eq(rect_of(&rt, "bar"), [0.0, 8.0, 10.0, 32.0], "bar settled at 0.8");

    // Falling edge back to 0.2 uses slower .rest() decay spring (0.6 s).
    rt.state.level.set(0.2);
    assert!(rt.frame(0.05));
    let fall_delta = 32.0 - rect_of(&rt, "bar")[3];
    assert!(
        fall_delta > 0.0 && fall_delta < rise_delta,
        "rest decay spring ({fall_delta}) must move slower than attack spring ({rise_delta})"
    );
    assert_eq!(rt.stats.commits, commits0, "zero commits through smooth, tween, and live_only");
    assert_eq!(builds.load(Ordering::Relaxed), builds0, "zero view rebuilds");
}

#[test]
fn composes_with_scale_rotate_offset_hit_testing_and_drawn_rect_into() {
    struct S {
        hf: Live<f32>,
        sc: Live<f32>,
        off: Live<[f32; 2]>,
        reported: Live<[f32; 4]>,
        presses: usize,
    }
    let state = S {
        hf: Live::new(0.5),
        sc: Live::new(2.0),
        off: Live::new([10.0, 5.0]),
        reported: Live::new([0.0; 4]),
        presses: 0,
    };
    let view = |s: &S, _: &mut Cx<S>| {
        el().size(200.0, 200.0)
            .child(
                el().key("composed")
                    .absolute(10.0, 10.0)
                    .size(20.0, 40.0)
                    .origin(0.5, 1.0)
                    .fill(WHITE)
                    .live_h_frac(&s.hf)
                    .live_scale(&s.sc)
                    .live_offset(&s.off)
                    .drawn_rect_into(&s.reported),
            )
            .child(
                el().key("hit_bar")
                    .absolute(100.0, 20.0)
                    .size(20.0, 40.0)
                    .origin(0.5, 1.0)
                    .fill(WHITE)
                    .live_h_frac(&s.hf)
                    .on_press(|s: &mut S| s.presses += 1),
            )
            .child(
                el().key("rot_bar")
                    .absolute(140.0, 20.0)
                    .size(10.0, 40.0)
                    .origin(0.5, 0.5)
                    .rotate(std::f32::consts::FRAC_PI_2)
                    .fill(WHITE)
                    .live_h_frac(&s.hf),
            )
    };
    let mut rt = Runtime::new(state, view, (200.0, 200.0), Env::new(true, 2.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    // composed: base [20, 15, 20, 40], bottom-center pivot (30, 55).
    // h_frac=0.5 -> [20, 35, 20, 20]; scale=2.0 about (30, 55) -> [10, 15, 40, 40].
    assert_rect_eq(rect_of(&rt, "composed"), [10.0, 15.0, 40.0, 40.0], "composed h_frac + scale + offset");
    assert_rect_eq(rt.state.reported.get(), [10.0, 15.0, 40.0, 40.0], "drawn_rect_into matches presented box");

    // rot_bar: base 10x40 at (140, 20), center (145, 40); h_frac=0.5 -> 10x20 centered at (145, 40);
    // rotated 90 deg -> 20x10 centered at (145, 40) = [135, 35, 20, 10].
    assert_rect_eq(rect_of(&rt, "rot_bar"), [135.0, 35.0, 20.0, 10.0], "rotated live_h_frac");

    // hit_bar: base [100, 20, 20, 40], origin (0.5, 1.0), h_frac=0.5 -> [100, 40, 20, 20].
    // Upper half (110, 30) misses; lower half (110, 50) hits!
    rt.pointer_down(110.0, 30.0);
    rt.pointer_up(110.0, 30.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.presses, 0, "upper collapsed half must not take hits");

    rt.pointer_down(110.0, 50.0);
    rt.pointer_up(110.0, 50.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.presses, 1, "presented lower half takes hits");

    // At h_frac = 0.0, nothing on hit_bar takes hits.
    rt.state.hf.set(0.0);
    rt.frame(1.0 / 120.0);
    rt.pointer_down(110.0, 59.0);
    rt.pointer_up(110.0, 59.0);
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.state.presses, 1, "zero-height live_h_frac takes no hits");
    assert_eq!(rt.paint_keep_mismatches(), 0);
}

#[test]
fn live_scale_w_frac_and_h_frac_reverse_proportionally_with_tween_proportional() {
    struct S {
        scale: Live<f32>,
        wf: Live<f32>,
        hf: Live<f32>,
        builds: Arc<AtomicUsize>,
    }
    let builds = Arc::new(AtomicUsize::new(0));
    let state = S {
        scale: Live::new(1.0),
        wf: Live::new(1.0),
        hf: Live::new(1.0),
        builds: builds.clone(),
    };
    const TWEEN: crate::Anim = crate::Curve::tween_proportional(0.1, crate::Easing::LINEAR);
    let view = |s: &S, _: &mut Cx<S>| {
        s.builds.fetch_add(1, Ordering::Relaxed);
        row()
            .size(300.0, 100.0)
            .child(
                el().key("sc")
                    .size(100.0, 100.0)
                    .origin(0.0, 0.0)
                    .fill(WHITE)
                    .live_scale(s.scale.smooth_with(TWEEN)),
            )
            .child(
                el().key("wf")
                    .size(100.0, 100.0)
                    .origin(0.0, 0.0)
                    .fill(WHITE)
                    .live_w_frac(s.wf.smooth_with(TWEEN)),
            )
            .child(
                el().key("hf")
                    .size(100.0, 100.0)
                    .origin(0.0, 0.0)
                    .fill(WHITE)
                    .live_h_frac(s.hf.smooth_with(TWEEN)),
            )
    };
    let mut rt = Runtime::new(state, view, (300.0, 100.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let commits0 = rt.stats.commits;
    let builds0 = builds.load(Ordering::Relaxed);

    // Start 100 ms linear tweens and advance 30 ms (30% traveled).
    rt.state.scale.set(0.5);
    rt.state.wf.set(0.0);
    rt.state.hf.set(0.0);
    assert!(rt.frame(0.03), "forward proportional tweens animate");
    assert!((rect_of(&rt, "sc")[2] - 85.0).abs() < 1.0, "scale at 30%: {:?}", rect_of(&rt, "sc"));
    assert!((rect_of(&rt, "wf")[2] - 70.0).abs() < 1.0, "w_frac at 30%: {:?}", rect_of(&rt, "wf"));
    assert!((rect_of(&rt, "hf")[3] - 70.0).abs() < 1.0, "h_frac at 30%: {:?}", rect_of(&rt, "hf"));

    // Reverse back to 1.0: return duration scales to 30 ms (halfway back at +15 ms, settled at +30 ms).
    rt.state.scale.set(1.0);
    rt.state.wf.set(1.0);
    rt.state.hf.set(1.0);
    assert!(rt.frame(0.015), "return proportional tweens active at midpoint");
    assert!((rect_of(&rt, "sc")[2] - 92.5).abs() < 1.0, "scale halfway back: {:?}", rect_of(&rt, "sc"));
    assert!((rect_of(&rt, "wf")[2] - 85.0).abs() < 1.0, "w_frac halfway back: {:?}", rect_of(&rt, "wf"));
    assert!((rect_of(&rt, "hf")[3] - 85.0).abs() < 1.0, "h_frac halfway back: {:?}", rect_of(&rt, "hf"));

    // Settled by t = 0.065 (well before full 0.130 s duration).
    rt.frame(0.02);
    assert!(!rt.animating, "proportional reversals settle after 30 ms return");
    assert_rect_eq(rect_of(&rt, "sc"), [0.0, 0.0, 100.0, 100.0], "scale settled at 1.0");
    assert_rect_eq(rect_of(&rt, "wf"), [100.0, 0.0, 100.0, 100.0], "w_frac settled at 1.0");
    assert_rect_eq(rect_of(&rt, "hf"), [200.0, 0.0, 100.0, 100.0], "h_frac settled at 1.0");
    assert_eq!(rt.stats.commits, commits0, "zero commits during live proportional reversal");
    assert_eq!(builds.load(Ordering::Relaxed), builds0, "zero view rebuilds");
}

fn element_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<crate::ElementInfo> {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key))
}

#[test]
fn exiting_live_w_frac_and_h_frac_preserve_fraction_and_ignore_post_exit_writes() {
    #[cfg(target_pointer_width = "64")]
    assert!(std::mem::size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
    #[cfg(target_pointer_width = "64")]
    assert_eq!(std::mem::size_of::<El>(), 160, "El must remain 160 bytes");
    assert!(std::mem::size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes, got {}", std::mem::size_of::<Tx>());

    struct S { show_bars: bool, show_group: bool, bump: usize, wf: Live<f32>, hf: Live<f32> }
    let state = S { show_bars: true, show_group: true, bump: 0, wf: Live::new(0.25), hf: Live::new(0.4) };
    let view = |s: &S, _: &mut Cx<S>| {
        let exit_curve = Curve::tween(0.2, Easing::LINEAR);
        let mut root = el().size(200.0, 160.0).child(
            el().key("counter").absolute(150.0, 10.0).size(10.0 + s.bump as f32, 10.0).fill(WHITE),
        );
        if s.show_bars {
            root = root
                .child(
                    el().key("w_bar").absolute(10.0, 10.0).size(80.0, 10.0).origin(0.0, 0.5).fill(WHITE)
                        .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve)
                        .live_w_frac(&s.wf),
                )
                .child(
                    el().key("h_bar").absolute(10.0, 30.0).size(10.0, 50.0).origin(0.5, 1.0).fill(WHITE)
                        .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve)
                        .live_h_frac(&s.hf),
                );
        }
        if s.show_group {
            root = root.child(
                el().key("group").absolute(10.0, 90.0).size(40.0, 40.0)
                    .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve)
                    .child(
                        el().key("child_bar").size(40.0, 40.0).origin(0.0, 1.0).fill(WHITE)
                            .live_w_frac(&s.wf).live_h_frac(&s.hf),
                    ),
            );
        }
        root
    };

    let mut rt = Runtime::new(state, view, (200.0, 160.0), Env::new(true, 1.0));
    rt.set_paint_keep_strict(true);
    rt.frame(0.0);

    let cases = [
        ("w_bar", [10.0, 10.0, 20.0, 10.0]),
        ("h_bar", [10.0, 60.0, 10.0, 20.0]),
        ("child_bar", [10.0, 114.0, 10.0, 16.0]),
    ];
    for (key, want) in cases {
        assert_rect_eq(rect_of(&rt, key), want, key);
    }

    // Animated removal clears rare.live, yet exiting elements keep their live fractions.
    rt.update(|s, tx| { s.show_bars = false; s.show_group = false; tx.animated(); });
    rt.frame(0.0);
    for (key, want) in cases {
        let info = element_of(&rt, key).unwrap_or_else(|| panic!("{key} must start exiting"));
        assert!(info.exiting, "{key} must be exiting on retirement frame");
        assert_rect_eq(info.rect, want, &format!("{key} keeps live frac at exit start"));
    }

    // Post-retirement Live::set writes must not affect exiting elements.
    rt.state.wf.set(0.95);
    rt.state.hf.set(0.9);
    rt.frame(0.05);
    for (key, want) in cases {
        let info = element_of(&rt, key).unwrap_or_else(|| panic!("{key} must stay exiting at 50 ms"));
        assert!(info.exiting, "{key} must stay exiting at 50 ms");
        assert_rect_eq(info.rect, want, &format!("{key} ignores post-exit Live::set"));
    }

    // An unrelated commit while exiting must preserve retired size-fraction flags.
    rt.update(|s, tx| { s.bump += 1; tx.animated(); });
    rt.frame(0.05);
    for (key, want) in cases {
        let info = element_of(&rt, key).unwrap_or_else(|| panic!("{key} must stay exiting after commit"));
        assert!(info.exiting, "{key} must stay exiting after unrelated commit");
        assert_rect_eq(info.rect, want, &format!("{key} survives unrelated commit during exit"));
    }
    assert_eq!(rt.paint_keep_mismatches(), 0);

    // Finish the 200 ms linear exit and verify unmount.
    rt.frame(0.15);
    for (key, _) in cases {
        assert!(element_of(&rt, key).is_none(), "{key} unmounts after exit");
    }
}

#[test]
fn exiting_smoothed_live_size_frac_continues_inflight_spring_and_isolates_writes() {
    struct S { show: bool, wf: Live<f32>, hf: Live<f32> }
    let state = S { show: true, wf: Live::new(0.2), hf: Live::new(0.2) };
    let view = |s: &S, _: &mut Cx<S>| {
        let exit_curve = Curve::tween(0.5, Easing::LINEAR);
        let mut root = el().size(200.0, 140.0);
        if s.show {
            root = root
                .child(
                    el().key("w_spring").absolute(10.0, 10.0).size(100.0, 10.0).origin(0.0, 0.5).fill(WHITE)
                        .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve)
                        .live_w_frac(s.wf.smooth(Spring::new(0.2, 0.0))),
                )
                .child(
                    el().key("h_spring").absolute(10.0, 30.0).size(10.0, 100.0).origin(0.5, 1.0).fill(WHITE)
                        .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve)
                        .live_h_frac(s.hf.smooth(Spring::new(0.2, 0.0))),
                );
        }
        root
    };

    let mut rt = Runtime::new(state, view, (200.0, 140.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_eq(rect_of(&rt, "w_spring"), [10.0, 10.0, 20.0, 10.0], "w_spring starts at 0.2");
    assert_rect_eq(rect_of(&rt, "h_spring"), [10.0, 110.0, 10.0, 20.0], "h_spring starts at 0.2");

    // Launch smooth springs toward 0.7 (70 pt) and advance 30 ms into flight.
    rt.state.wf.set(0.7);
    rt.state.hf.set(0.7);
    assert!(rt.frame(0.03), "smooth size_frac springs animate");
    let w_mid = rect_of(&rt, "w_spring")[2];
    let h_mid = rect_of(&rt, "h_spring")[3];
    assert!(w_mid > 22.0 && w_mid < 65.0, "w_spring mid-flight before exit: {w_mid}");
    assert!(h_mid > 22.0 && h_mid < 65.0, "h_spring mid-flight before exit: {h_mid}");

    // Retire while in flight: neither jumps to 100 pt.
    rt.update(|s, tx| { s.show = false; tx.animated(); });
    rt.frame(0.0);
    let w_start = element_of(&rt, "w_spring").expect("w_spring starts exiting");
    let h_start = element_of(&rt, "h_spring").expect("h_spring starts exiting");
    assert!(w_start.exiting && h_start.exiting);
    assert!((w_start.rect[2] - w_mid).abs() < 0.5, "w_spring keeps mid-flight width on exit: {}", w_start.rect[2]);
    assert!((h_start.rect[3] - h_mid).abs() < 0.5, "h_spring keeps mid-flight height on exit: {}", h_start.rect[3]);

    // Write a low value after retirement; springs continue toward 70 pt, not 5 pt or 100 pt.
    rt.state.wf.set(0.05);
    rt.state.hf.set(0.05);
    rt.frame(0.05);
    let w_step = element_of(&rt, "w_spring").expect("w_spring exiting at 50 ms");
    let h_step = element_of(&rt, "h_spring").expect("h_spring exiting at 50 ms");
    assert!(w_step.exiting && h_step.exiting);
    assert!(w_step.rect[2] > w_mid + 3.0 && w_step.rect[2] < 75.0, "w_spring advances toward 70: {}", w_step.rect[2]);
    assert!(h_step.rect[3] > h_mid + 3.0 && h_step.rect[3] < 75.0, "h_spring advances toward 70: {}", h_step.rect[3]);

    // Advance 300 ms more (total 350 ms < 500 ms exit): springs land at pre-retirement target 70 pt.
    for _ in 0..6 { rt.frame(0.05); }
    let w_landed = element_of(&rt, "w_spring").expect("w_spring still exiting at 350 ms");
    let h_landed = element_of(&rt, "h_spring").expect("h_spring still exiting at 350 ms");
    assert!(w_landed.exiting && h_landed.exiting);
    assert!((w_landed.rect[2] - 70.0).abs() < 1.5, "w_spring settles at 70: {}", w_landed.rect[2]);
    assert!((h_landed.rect[3] - 70.0).abs() < 1.5, "h_spring settles at 70: {}", h_landed.rect[3]);
}

#[test]
fn kept_unbind_and_exit_resurrection_unbind_reset_size_frac() {
    struct S { kept_bound: bool, exit_show: bool, exit_bound: bool, wf: Live<f32>, hf: Live<f32> }
    let state = S { kept_bound: true, exit_show: true, exit_bound: true, wf: Live::new(0.3), hf: Live::new(0.3) };
    let view = |s: &S, _: &mut Cx<S>| {
        let exit_curve = Curve::tween(0.4, Easing::LINEAR);
        let mut kept = el().key("kept").absolute(10.0, 10.0).size(80.0, 40.0).origin(0.0, 1.0).fill(WHITE);
        if s.kept_bound {
            kept = kept
                .live_w_frac(s.wf.smooth(Spring::new(0.25, 0.0)))
                .live_h_frac(s.hf.smooth(Spring::new(0.25, 0.0)));
        }
        let mut root = el().size(200.0, 120.0).child(kept);
        if s.exit_show {
            let mut ex = el().key("exit_resurrect").absolute(10.0, 60.0).size(80.0, 40.0).origin(0.0, 1.0).fill(WHITE)
                .transition(Transition::opacity()).transition_motion(Anim::INSTANT, exit_curve);
            if s.exit_bound {
                ex = ex
                    .live_w_frac(s.wf.smooth(Spring::new(0.25, 0.0)))
                    .live_h_frac(s.hf.smooth(Spring::new(0.25, 0.0)));
            }
            root = root.child(ex);
        }
        root
    };

    let mut rt = Runtime::new(state, view, (200.0, 120.0), Env::new(true, 1.0));
    rt.frame(0.0);
    assert_rect_eq(rect_of(&rt, "kept"), [10.0, 38.0, 24.0, 12.0], "kept starts at 0.3");
    assert_rect_eq(rect_of(&rt, "exit_resurrect"), [10.0, 88.0, 24.0, 12.0], "exit_resurrect starts at 0.3");

    // Start in-flight smooth springs toward 0.7 on both elements.
    rt.state.wf.set(0.7);
    rt.state.hf.set(0.7);
    assert!(rt.frame(0.03));

    // Unbind kept while retiring exit_resurrect: kept resets immediately; exiting stays scaled.
    rt.update(|s, tx| { s.kept_bound = false; s.exit_show = false; tx.animated(); });
    rt.frame(0.0);
    let kept = element_of(&rt, "kept").expect("kept stays mounted");
    assert!(!kept.moving, "unbinding kept cancels in-flight size_frac springs");
    assert_rect_eq(kept.rect, [10.0, 10.0, 80.0, 40.0], "unbound kept resets to laid-out size");

    let ex_mid = element_of(&rt, "exit_resurrect").expect("exit_resurrect is exiting");
    assert!(ex_mid.exiting);
    assert!(ex_mid.rect[2] < 76.0 && ex_mid.rect[3] < 38.0, "exiting stays scaled: {:?}", ex_mid.rect);

    // Resurrect exit_resurrect mid-exit without bindings: handoff clears retained P_W_FRAC / P_H_FRAC.
    rt.frame(0.05);
    rt.update(|s, tx| { s.exit_show = true; s.exit_bound = false; tx.animated(); });
    rt.frame(0.0);
    let ex_back = element_of(&rt, "exit_resurrect").expect("exit_resurrect remounted");
    assert!(!ex_back.exiting);
    assert_rect_eq(ex_back.rect, [10.0, 60.0, 80.0, 40.0], "resurrected unbound node resets to laid-out size");
}
