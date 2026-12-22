//! Regression tests for preserving `ImageAtlas` residency across spatial pure-scroll frames,
//! visible idle `rest()`, tooltip-overlay color-icon redraws, and dirty versioned shape repaints
//! (#11536).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use super::cpu_boot::{self, Scene, Target};
use crate::el::PassiveShapeMode;
use crate::pixels::Backing;
use crate::runtime::RuntimeCore;
use crate::{
    Color, Cx, El, Env, HelpKey, HelpLook, Icon, Pixels, Runtime, ScrollSpec, TextStyle, col, el,
    row,
};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];
const CAP_FILL: Color = Color { r: 0.25, g: 0.35, b: 0.45, a: 1.0 };
const CAP_INK: Color = Color { r: 0.9, g: 0.92, b: 0.95, a: 1.0 };
const BAR_A: Color = Color { r: 0.2, g: 0.6, b: 0.9, a: 1.0 };
const BAR_B: Color = Color { r: 0.9, g: 0.4, b: 0.2, a: 1.0 };

static COLOR_TIP_ICON: Icon = Icon::svg(
    "test-tip-color-icon",
    r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16" viewBox="0 0 16 16"><rect x="1" y="1" width="14" height="14" fill="#e04040"/></svg>"##,
);

fn row_color(i: usize) -> Color {
    let k = (i % 7) as f32;
    Color { r: 0.15 + 0.1 * k, g: 0.8 - 0.08 * k, b: 0.25 + 0.09 * (i % 5) as f32, a: 1.0 }
}

fn make_solid_px(w: u32, h: u32, rgba: [u8; 4]) -> Pixels {
    let px = Pixels::new();
    px.set(w, h, rgba.repeat((w * h) as usize));
    px
}

fn set_scroll_y<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f64) {
    let id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    rt.core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"))
        .offset = y;
}

fn render_cpu<S: 'static>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    let sn = core.spatial_nodes();
    if !sn.is_empty() {
        scene = scene.spatial_nodes(sn);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn sample_rgba(buf: &[u8], w: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * w + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

struct ScrollImgState {
    px: Pixels,
}

fn scroll_img_view(st: &ScrollImgState, _: &mut Cx<ScrollImgState>) -> El {
    row()
        .size(220.0, 100.0)
        .child(el().key("img").size(32.0, 32.0).shrink_by(0.0).pixels(&st.px))
        .child(
            col()
                .key("vp")
                .size(160.0, 100.0)
                .shrink_by(0.0)
                .scroll(ScrollSpec::default())
                .children((0..24).map(|i| el().size(160.0, 24.0).shrink_by(0.0).fill(row_color(i)))),
        )
}

#[test]
fn pure_scroll_frames_preserve_visible_pixels_and_currency_past_grace() {
    for (backing, check_pixels) in [(Backing::Cpu, true), (Backing::Gpu, false)] {
        with_spatial_nodes_enabled(true, || {
            let px = make_solid_px(16, 16, [20, 220, 40, 255]);
            let mut rt = Runtime::new(
                ScrollImgState { px: px.clone() },
                scroll_img_view,
                (220.0, 100.0),
                Env::new(true, 1.0),
            );
            rt.core_mut().images.set_backing(backing);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());
            assert!(rt.core().images.has_slot(&px, 0));
            assert!(!rt.core().images.pages.is_empty());
            assert!(rt.core().images.all_shown_current());
            if check_pixels {
                let sample = sample_rgba(&render_cpu(&rt, 220, 100), 220, 16, 16);
                assert!(sample[1] > 180 && sample[0] < 80, "initial image missing: {sample:?}");
            }

            let hits0 = rt.core().paint.spatial.fast_scroll_hits;
            let gen0 = rt.core().tree.build_gen;
            for step in 0..95u64 {
                set_scroll_y(&mut rt, "vp", 1.0 + (step % 24) as f64);
                rt.frame(1.0 / 60.0);
            }
            assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 95);
            assert_eq!(rt.core().tree.build_gen, gen0);
            assert!(rt.core().images.has_slot(&px, 0), "{backing:?}: slot evicted mid-scroll");
            assert!(!rt.core().images.pages.is_empty(), "{backing:?}: pages dropped mid-scroll");
            assert!(rt.core().images.all_shown_current());
            if check_pixels {
                let sample = sample_rgba(&render_cpu(&rt, 220, 100), 220, 16, 16);
                assert!(sample[1] > 180 && sample[0] < 80, "image blanked mid-scroll: {sample:?}");
            }

            px.set(16, 16, [220, 20, 40, 255].repeat(16 * 16));
            assert!(
                !rt.core().images.all_shown_current(),
                "{backing:?}: shown_slots must remain non-empty after pure scroll",
            );
        });
    }
}

#[test]
fn pure_scroll_followed_by_visible_rest_preserves_visible_pixels() {
    for (backing, check_pixels) in [(Backing::Cpu, true), (Backing::Gpu, false)] {
        with_spatial_nodes_enabled(true, || {
            let px = make_solid_px(16, 16, [20, 220, 40, 255]);
            let mut rt = Runtime::new(
                ScrollImgState { px: px.clone() },
                scroll_img_view,
                (220.0, 100.0),
                Env::new(true, 1.0),
            );
            rt.core_mut().images.set_backing(backing);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());

            let hits0 = rt.core().paint.spatial.fast_scroll_hits;
            let gen0 = rt.core().tree.build_gen;
            set_scroll_y(&mut rt, "vp", 12.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1);
            assert_eq!(rt.core().tree.build_gen, gen0);

            rt.core_mut().rest();
            assert!(rt.core().images.has_slot(&px, 0), "{backing:?}: slot evicted at rest()");
            assert!(!rt.core().images.pages.is_empty(), "{backing:?}: pages dropped at rest()");
            assert!(rt.core().images.all_shown_current());
            if check_pixels {
                let sample = sample_rgba(&render_cpu(&rt, 220, 100), 220, 16, 16);
                assert!(sample[1] > 180 && sample[0] < 80, "image blanked after rest(): {sample:?}");
            }
        });
    }
}

#[test]
fn tooltip_overlay_color_icon_preserves_main_pixels_and_settles_across_rest() {
    struct TipState {
        px: Pixels,
    }

    fn tip_view(st: &TipState, cx: &mut Cx<TipState>) -> El {
        cx.help_look(
            HelpLook::system(true)
                .delay(0.5)
                .fade(0.15, 0.15, 0.96)
                .keycaps(CAP_FILL, CAP_INK, TextStyle::new(11.0, 500.0).lh(11.0), false)
                .keycap_shape(16.0, 4.0, 3.0, 2.0, 6.0),
        );
        col()
            .size(320.0, 160.0)
            .child(el().key("img").size(24.0, 24.0).shrink_by(0.0).pixels(&st.px))
            .child(
                el().key("btn")
                    .size(120.0, 32.0)
                    .shrink_by(0.0)
                    .help("Palette")
                    .help_keys([HelpKey::icon(&COLOR_TIP_ICON, "Color").size(12.0)]),
            )
    }

    let main_px = make_solid_px(16, 16, [20, 220, 40, 255]);
    let mut rt = Runtime::new(
        TipState { px: main_px.clone() },
        tip_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    rt.pointer_move(40.0, 40.0);
    rt.frame(0.01);
    rt.frame(0.50);
    assert_eq!(rt.help_tooltip().map(|(t, _)| t), Some("Palette Color"));

    let tip_px = rt
        .core_mut()
        .text
        .color_icon(&COLOR_TIP_ICON, 12, CAP_INK, false)
        .expect("color tooltip icon pixels")
        .clone();
    assert!(rt.core().images.has_slot(&main_px, 0));
    assert!(rt.core().images.has_slot(&tip_px, 0));

    // Cached re-touch during fade overlay: copies stay flat, yet both slots settle across rest().
    let gen0 = rt.tree.build_gen;
    let skips0 = rt.core().idle_skip_counts().0;
    let copies0 = rt.core().images.copies;
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.tree.build_gen, gen0, "tooltip fade must stay on overlay-only path");
    assert_eq!(rt.core().idle_skip_counts().0, skips0 + 1);
    assert_eq!(rt.core().images.copies, copies0);
    rt.core_mut().images.rest();
    assert!(rt.core().images.has_slot(&main_px, 0), "main slot evicted after cached tooltip overlay");
    assert!(rt.core().images.has_slot(&tip_px, 0), "re-touched tooltip icon not settled across rest()");

    // Fresh copy during fade overlay: evict only `tip_px` first so `update_help()` copies it anew.
    assert!(rt.core_mut().images.place(&main_px, [24.0, 24.0]).is_some());
    rt.core_mut().images.end_frame();
    rt.core_mut().images.rest();
    assert!(rt.core().images.has_slot(&main_px, 0));
    assert!(!rt.core().images.has_slot(&tip_px, 0));

    let gen1 = rt.tree.build_gen;
    let skips1 = rt.core().idle_skip_counts().0;
    let copies1 = rt.core().images.copies;
    rt.frame(1.0 / 120.0);
    assert_eq!(rt.tree.build_gen, gen1, "tooltip fade must stay on overlay-only path");
    assert_eq!(rt.core().idle_skip_counts().0, skips1 + 1);
    assert!(rt.core().images.copies > copies1, "expected fresh tooltip color icon copy");
    rt.core_mut().rest();
    assert!(rt.core().images.has_slot(&main_px, 0), "main slot evicted after fresh tooltip overlay");
    assert!(rt.core().images.has_slot(&tip_px, 0), "fresh tooltip icon evicted after rest()");
}

#[test]
fn dirty_versioned_shape_bails_pure_scroll_and_clears_stamp_on_repaint() {
    struct ShapeState {
        px: Pixels,
        rev: Rc<Cell<u64>>,
    }

    fn shape_view(st: &ShapeState, _: &mut Cx<ShapeState>) -> El {
        let rev = Rc::clone(&st.rev);
        let chart = el()
            .key("chart-parent")
            .size(60.0, 20.0)
            .shrink_by(0.0)
            .shape_with_rev(Rc::clone(&rev), move |[_w, h], _, sh| {
                sh.rect([0.0, 0.0, 10.0 + rev.get() as f32 * 4.0, h], BAR_A)
            })
            .child(el().key("kid").size(6.0, 6.0).fill(BAR_B));
        row()
            .size(260.0, 100.0)
            .child(
                col()
                    .size(80.0, 100.0)
                    .shrink_by(0.0)
                    .child(el().key("img").size(20.0, 20.0).shrink_by(0.0).pixels(&st.px))
                    .child(chart),
            )
            .child(
                col()
                    .key("vp")
                    .size(160.0, 100.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..24).map(|i| el().size(160.0, 24.0).shrink_by(0.0).fill(row_color(i)))),
            )
    }

    with_spatial_nodes_enabled(true, || {
        let px = make_solid_px(12, 12, [20, 180, 90, 255]);
        let rev = Rc::new(Cell::new(0u64));
        let mut rt = Runtime::new(
            ShapeState { px: px.clone(), rev: Rc::clone(&rev) },
            shape_view,
            (260.0, 100.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());

        // In Live mode, a dirty versioned shape must prevent `try_spatial_pure_scroll`.
        rev.set(1);
        set_scroll_y(&mut rt, "vp", 10.0);
        let hits0 = rt.core().paint.spatial.fast_scroll_hits;
        let gen0 = rt.core().tree.build_gen;
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0);
        assert!(rt.core().tree.build_gen > gen0);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());

        // With `pure_scroll_stamp` active, `repaint_dirty_versioned_shapes` must clear it and rebuild.
        rev.set(2);
        RuntimeCore::with_passive_shape_mode_in(
            &mut rt,
            Runtime::core_mut,
            PassiveShapeMode::Hold,
            |r| r.frame(1.0 / 60.0),
        );
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_some());
        rt.core_mut().images.end_frame();
        rt.core_mut().images.rest();
        assert!(!rt.core().images.has_slot(&px, 0));

        let hits1 = rt.core().paint.spatial.fast_scroll_hits;
        let gen1 = rt.core().tree.build_gen;
        assert!(rt.core_mut().repaint_dirty_versioned_shapes());
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits1);
        assert!(rt.core().tree.build_gen > gen1);
        assert!(rt.core().images.has_slot(&px, 0));
        rt.core_mut().images.rest();
        assert!(rt.core().images.has_slot(&px, 0));
    });
}
