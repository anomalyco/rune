//! Parity and unit tests for EG1-PR3 gated `SpatialTree` flattening, content-local emission,
//! isolated-layer / overflow spill, and the pure-scroll fast path (`RUNE_SPATIAL_NODES=1`).

#![forbid(unsafe_code)]

use rune_runtime::runtime::paint::inh::Inh;
use rune_runtime::runtime::paint::spatial::{
    SPATIAL_NODES_ENV, spatial_nodes_enabled, with_spatial_nodes_enabled,
};
use rune_runtime::runtime::scroll::nudge::HAND_HOLD;

use rune_paint::MAX_SPATIAL_NODES;

use super::cpu_boot::{self, Scene, Target};
use crate::runtime::paint::PaintSlotExt as _;
use crate::runtime::paint_ext::PaintBuildSpatialScopeCoreExt;
use crate::{Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, Shadow, col, el, row};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.15 + 0.11 * k, 0.85 - 0.10 * k, 0.25 + 0.09 * ((i % 5) as f32))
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

fn max_channel_diff(a: &[u8], b: &[u8]) -> u8 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(x, y)| x.abs_diff(*y)).max().unwrap_or(0)
}

fn new_rt(view: fn(&(), &mut Cx<()>) -> El, size: (f32, f32), scale: f32) -> Runtime<()> {
    let mut rt = Runtime::new((), view, size, Env::new(true, scale));
    rt.frame(0.0);
    rt.frame(1.0 / 60.0);
    rt
}

fn set_scroll(rt: &mut Runtime<()>, key: &str, x: Option<f64>, y: Option<f64>) {
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    let st = rt
        .core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"));
    if let Some(vx) = x {
        st.x.offset = vx;
    }
    if let Some(vy) = y {
        st.offset = vy;
    }
}

fn vertical_rows_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("vp")
        .size(160.0, 100.0)
        .scroll(ScrollSpec::default())
        .children((0..24).map(|i| el().size(160.0, 24.0).shrink_by(0.0).fill(palette(i))))
}

#[test]
fn disabled_is_zero_heap_and_inh_stays_32_bytes() {
    assert_eq!(std::mem::size_of::<Inh>(), 32);
    #[cfg(not(target_arch = "wasm32"))]
    if rune_core::env::var(SPATIAL_NODES_ENV).is_none() {
        assert!(spatial_nodes_enabled());
    }
    with_spatial_nodes_enabled(false, || {
        assert!(!spatial_nodes_enabled());
        let mut rt = new_rt(vertical_rows_view, (160.0, 100.0), 1.0);
        assert!(rt.spatial_nodes().is_empty());
        assert_eq!(rt.core().paint.spatial.heap_bytes(), 0);
        assert!(rt.instances.iter().all(|i| i.spatial_id() == 0));

        set_scroll(&mut rt, "vp", None, Some(40.0));
        let _ = rt.build();
        assert!(rt.spatial_nodes().is_empty());
        assert_eq!(rt.core().paint.spatial.heap_bytes(), 0);
        assert!(rt.instances.iter().all(|i| i.spatial_id() == 0));
    });
}

#[test]
fn vertical_scroll_parity_and_pure_scroll_fast_path() {
    let mut rt_off = with_spatial_nodes_enabled(false, || new_rt(vertical_rows_view, (160.0, 100.0), 1.0));
    let mut rt_on = with_spatial_nodes_enabled(true, || new_rt(vertical_rows_view, (160.0, 100.0), 1.0));

    assert_eq!(rt_on.spatial_nodes().len(), 2);
    assert_eq!(rt_on.spatial_nodes()[1].offset, [0.0, 0.0]);
    assert!(rt_on.core().paint.spatial.heap_bytes() > 0);
    assert_eq!(max_channel_diff(&render_cpu(&rt_off, 160, 100), &render_cpu(&rt_on, 160, 100)), 0);

    let full_before = rt_on.core().paint.spatial.full_builds;
    let hits_before = rt_on.core().paint.spatial.fast_scroll_hits;
    let pc_before = rt_on.paint_count();
    let ptr_before = rt_on.instances.as_ptr();
    let bytes_before = bytemuck::cast_slice::<_, u8>(&rt_on.instances).to_vec();

    // Small scroll stays strictly inside `populated_local_rect` (0.5x = 50 px overscan).
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut rt_off, "vp", None, Some(25.0));
        let _ = rt_off.build();
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut rt_on, "vp", None, Some(25.0));
        let _ = rt_on.build();
    });
    assert_eq!(rt_on.spatial_nodes()[1].offset, [0.0, -25.0]);
    assert_eq!(rt_on.core().paint.spatial.full_builds, full_before, "pure scroll must not rebuild");
    assert_eq!(rt_on.core().paint.spatial.fast_scroll_hits, hits_before + 1);
    assert_eq!(rt_on.paint_count(), pc_before);
    assert_eq!(rt_on.instances.as_ptr(), ptr_before);
    assert_eq!(bytemuck::cast_slice::<_, u8>(&rt_on.instances), bytes_before.as_slice());
    assert_eq!(max_channel_diff(&render_cpu(&rt_off, 160, 100), &render_cpu(&rt_on, 160, 100)), 0);

    // Second pure scroll via `rt.frame` also hits fast path without rebuilding instances.
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut rt_off, "vp", None, Some(40.0));
        rt_off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut rt_on, "vp", None, Some(40.0));
        rt_on.frame(1.0 / 60.0);
    });
    assert_eq!(rt_on.spatial_nodes()[1].offset, [0.0, -40.0]);
    assert_eq!(rt_on.core().paint.spatial.full_builds, full_before);
    assert_eq!(rt_on.core().paint.spatial.fast_scroll_hits, hits_before + 2);
    assert_eq!(max_channel_diff(&render_cpu(&rt_off, 160, 100), &render_cpu(&rt_on, 160, 100)), 0);

    // Large scroll leaves `populated_local_rect` and triggers a clean rebuild with newly visible rows.
    with_spatial_nodes_enabled(false, || {
        set_scroll(&mut rt_off, "vp", None, Some(160.0));
        let _ = rt_off.build();
    });
    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut rt_on, "vp", None, Some(160.0));
        let _ = rt_on.build();
    });
    assert_eq!(rt_on.spatial_nodes()[1].offset, [0.0, -160.0]);
    assert_eq!(rt_on.core().paint.spatial.full_builds, full_before + 1);
    assert_eq!(max_channel_diff(&render_cpu(&rt_off, 160, 100), &render_cpu(&rt_on, 160, 100)), 0);
}

#[test]
fn horizontal_and_nested_scroll_parity() {
    fn h_view(_: &(), _: &mut Cx<()>) -> El {
        row()
            .key("vp")
            .size(120.0, 60.0)
            .scroll_x()
            .children((0..12).map(|i| el().size(36.0, 60.0).shrink_by(0.0).fill(palette(i))))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(h_view, (120.0, 60.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(h_view, (120.0, 60.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 2);
    for x in [0.0, 22.0, 130.0] {
        with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", Some(x), None); let _ = off.build(); });
        with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", Some(x), None); let _ = on.build(); });
        assert_eq!(on.spatial_nodes()[1].offset, [-(x as f32), 0.0]);
        assert_eq!(max_channel_diff(&render_cpu(&off, 120, 60), &render_cpu(&on, 120, 60)), 0, "x={x}");
    }

    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(160.0, 120.0)
            .scroll(ScrollSpec::default())
            .child(el().size(160.0, 20.0).shrink_by(0.0).fill(rgb(0.2, 0.2, 0.25)))
            .child(
                col()
                    .key("inner")
                    .size(140.0, 70.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..10).map(|i| el().size(140.0, 20.0).shrink_by(0.0).fill(palette(i + 2)))),
            )
            .child(el().size(160.0, 200.0).shrink_by(0.0).fill(rgb(0.15, 0.25, 0.2)))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(nested_view, (160.0, 120.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(nested_view, (160.0, 120.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 3);
    for (oy, iy) in [(0.0, 0.0), (15.0, 0.0), (15.0, 30.0), (40.0, 80.0)] {
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "outer", None, Some(oy));
            set_scroll(&mut off, "inner", None, Some(iy));
            let _ = off.build();
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "outer", None, Some(oy));
            set_scroll(&mut on, "inner", None, Some(iy));
            let _ = on.build();
        });
        assert_eq!(max_channel_diff(&render_cpu(&off, 160, 120), &render_cpu(&on, 160, 120)), 0, "oy={oy} iy={iy}");
    }
}

#[test]
fn sticky_top_unstuck_clamped_and_pushed_parity() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let section = col()
            .size(140.0, 160.0)
            .shrink_by(0.0)
            .child(el().key("hdr").size(140.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.85, 0.15)).sticky_top(0.0))
            .children((0..6).map(|i| el().size(140.0, 22.0).shrink_by(0.0).fill(palette(i))));
        col()
            .key("vp")
            .size(140.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(140.0, 20.0).shrink_by(0.0).fill(rgb(0.1, 0.1, 0.3)))
            .child(section)
            .child(el().size(140.0, 200.0).shrink_by(0.0).fill(rgb(0.1, 0.3, 0.1)))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(view, (140.0, 100.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(view, (140.0, 100.0), 1.0));
    assert_eq!(on.spatial_nodes().len(), 3);
    for y in [0.0, 10.0, 40.0, 120.0, 166.0] {
        with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", None, Some(y)); let _ = off.build(); });
        with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", None, Some(y)); let _ = on.build(); });
        assert_eq!(max_channel_diff(&render_cpu(&off, 140, 100), &render_cpu(&on, 140, 100)), 0, "y={y}");
    }
}

#[test]
fn clip_fade_edge_fade_and_clip_rounded_parity() {
    fn fade_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .children((0..12).map(|i| el().size(120.0, 24.0).shrink_by(0.0).fill(palette(i))))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(fade_view, (120.0, 100.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(fade_view, (120.0, 100.0), 1.0));
    assert_ne!(&on.spatial_nodes()[1].fade[..3], &[0, 0, 0]);
    for y in [0.0, 32.0, 110.0] {
        with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", None, Some(y)); let _ = off.build(); });
        with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", None, Some(y)); let _ = on.build(); });
        assert!(max_channel_diff(&render_cpu(&off, 120, 100), &render_cpu(&on, 120, 100)) <= 1, "fade y={y}");
    }

    fn edge_fade_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(20.0)
            .children((0..10).map(|i| el().size(120.0, 24.0).shrink_by(0.0).fill(palette(i))))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(edge_fade_view, (120.0, 100.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(edge_fade_view, (120.0, 100.0), 1.0));
    for y in [0.0, 8.0, 30.0, 140.0] {
        with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", None, Some(y)); let _ = off.build(); });
        with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", None, Some(y)); let _ = on.build(); });
        assert!(max_channel_diff(&render_cpu(&off, 120, 100), &render_cpu(&on, 120, 100)) <= 1, "edge y={y}");
    }

    fn round_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .clip_rounded(14.0)
            .children((0..10).map(|i| el().size(120.0, 24.0).shrink_by(0.0).fill(palette(i))))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(round_view, (120.0, 100.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(round_view, (120.0, 100.0), 1.0));
    assert_ne!(on.spatial_nodes()[1].fade[3], 0);
    for y in [0.0, 30.0] {
        with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", None, Some(y)); let _ = off.build(); });
        with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", None, Some(y)); let _ = on.build(); });
        assert!(max_channel_diff(&render_cpu(&off, 120, 100), &render_cpu(&on, 120, 100)) <= 1, "round y={y}");
    }
}

#[test]
fn isolated_layer_and_overflow_spill_to_identity() {
    fn layer_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .size(100.0, 40.0)
                    .shrink_by(0.0)
                    .opacity(0.5)
                    .child(el().size(80.0, 20.0).fill(rgb(0.9, 0.2, 0.2)))
                    .child(el().size(80.0, 20.0).fill(rgb(0.2, 0.2, 0.9))),
            )
            .child(el().size(120.0, 120.0).shrink_by(0.0).fill(rgb(0.2, 0.7, 0.3)))
    }
    let off = with_spatial_nodes_enabled(false, || new_rt(layer_view, (120.0, 80.0), 1.0));
    let on = with_spatial_nodes_enabled(true, || new_rt(layer_view, (120.0, 80.0), 1.0));
    assert!(on.instances.iter().all(|i| i.spatial_id() == 0), "isolated layer must spill to sid=0");
    assert_eq!(max_channel_diff(&render_cpu(&off, 120, 80), &render_cpu(&on, 120, 80)), 0);

    fn blur_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(el().size(60.0, 40.0).shrink_by(0.0).blur(4.0).fill(rgb(0.8, 0.4, 0.1)))
            .child(el().size(120.0, 120.0).shrink_by(0.0).fill(rgb(0.2, 0.3, 0.5)))
    }
    let off_b = with_spatial_nodes_enabled(false, || new_rt(blur_view, (120.0, 80.0), 1.0));
    let on_b = with_spatial_nodes_enabled(true, || new_rt(blur_view, (120.0, 80.0), 1.0));
    assert!(on_b.instances.iter().all(|i| i.spatial_id() == 0));
    assert_eq!(bytemuck::cast_slice::<_, u8>(&off_b.instances), bytemuck::cast_slice::<_, u8>(&on_b.instances));

    fn many_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(260.0, 400.0).children((0..20).map(|r| {
            row().size(260.0, 20.0).shrink_by(0.0).children((0..13).map(move |c| {
                let idx = r * 13 + c;
                col()
                    .key(format!("s{idx}"))
                    .size(20.0, 20.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .child(el().size(20.0, 16.0).shrink_by(0.0).fill(palette(idx)))
                    .child(el().size(20.0, 16.0).shrink_by(0.0).fill(palette(idx + 3)))
            }))
        }))
    }
    let mut off_m = with_spatial_nodes_enabled(false, || new_rt(many_view, (260.0, 400.0), 1.0));
    let mut on_m = with_spatial_nodes_enabled(true, || new_rt(many_view, (260.0, 400.0), 1.0));
    assert_eq!(on_m.spatial_nodes().len(), MAX_SPATIAL_NODES);
    assert!(on_m.instances.iter().all(|i| usize::from(i.spatial_id()) < MAX_SPATIAL_NODES));
    assert_eq!(max_channel_diff(&render_cpu(&off_m, 260, 400), &render_cpu(&on_m, 260, 400)), 0);

    // Scrolling both a tracked slot (#0) and a spilled overflow slot (#259) preserves parity.
    for key in ["s0", "s259"] {
        set_scroll(&mut off_m, key, None, Some(10.0));
        set_scroll(&mut on_m, key, None, Some(10.0));
    }
    with_spatial_nodes_enabled(false, || { let _ = off_m.build(); });
    with_spatial_nodes_enabled(true, || { let _ = on_m.build(); });
    assert_eq!(max_channel_diff(&render_cpu(&off_m, 260, 400), &render_cpu(&on_m, 260, 400)), 0);
}

#[test]
fn fractional_and_hidpi_scale_parity() {
    for (scale, w, h) in [(1.25_f32, 200_u32, 125_u32), (2.0_f32, 320_u32, 200_u32)] {
        let mut off = with_spatial_nodes_enabled(false, || new_rt(vertical_rows_view, (160.0, 100.0), scale));
        let mut on = with_spatial_nodes_enabled(true, || new_rt(vertical_rows_view, (160.0, 100.0), scale));
        for y in [0.0, 10.0, 20.0, 44.0] {
            with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", None, Some(y)); let _ = off.build(); });
            with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", None, Some(y)); let _ = on.build(); });
            assert!(max_channel_diff(&render_cpu(&off, w, h), &render_cpu(&on, w, h)) <= 1, "scale={scale} y={y}");
        }
    }
}

#[test]
fn nested_pixel_locked_rounding_and_fractional_sticky_spill() {
    fn nested_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(
                col()
                    .key("inner")
                    .size(120.0, 80.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..10).map(|i| el().size(120.0, 20.0).shrink_by(0.0).fill(palette(i)))),
            )
            .child(el().size(120.0, 120.0).shrink_by(0.0).fill(rgb(0.2, 0.2, 0.3)))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(nested_view, (120.0, 100.0), 1.5));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(nested_view, (120.0, 100.0), 1.5));
    // At 1.5x, 1.0 pt = 1.5 px: pixel-locked nested scroll rounds per viewport (-1 + -1 = -2, not -3).
    for rt in [&mut off, &mut on] {
        set_scroll(rt, "outer", None, Some(1.0));
        set_scroll(rt, "inner", None, Some(1.0));
    }
    with_spatial_nodes_enabled(false, || { let _ = off.build(); });
    with_spatial_nodes_enabled(true, || { let _ = on.build(); });
    assert_eq!(max_channel_diff(&render_cpu(&off, 180, 150), &render_cpu(&on, 180, 150)), 0);

    // Sticky resting edge 21.0 @ 1.5x = 31.5 px (fractional) spills cleanly to sid=0 (no 1 px gap).
    fn frac_sticky_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(120.0, 21.0).shrink_by(0.0).fill(rgb(0.1, 0.1, 0.2)))
            .child(
                col()
                    .size(120.0, 160.0)
                    .shrink_by(0.0)
                    .child(el().key("hdr").size(120.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.85, 0.1)).sticky_top(0.0))
                    .child(el().size(120.0, 136.0).shrink_by(0.0).fill(rgb(0.2, 0.4, 0.6))),
            )
            .child(el().size(120.0, 120.0).shrink_by(0.0).fill(rgb(0.1, 0.2, 0.1)))
    }
    let mut off_s = with_spatial_nodes_enabled(false, || new_rt(frac_sticky_view, (120.0, 100.0), 1.5));
    let mut on_s = with_spatial_nodes_enabled(true, || new_rt(frac_sticky_view, (120.0, 100.0), 1.5));
    assert!(on_s.instances.iter().all(|i| i.spatial_id() == 0));
    set_scroll(&mut off_s, "vp", None, Some(40.0));
    set_scroll(&mut on_s, "vp", None, Some(40.0));
    with_spatial_nodes_enabled(false, || { let _ = off_s.build(); });
    with_spatial_nodes_enabled(true, || { let _ = on_s.build(); });
    assert_eq!(max_channel_diff(&render_cpu(&off_s, 180, 150), &render_cpu(&on_s, 180, 150)), 0);
}

#[test]
fn raise_faded_child_and_non_spatial_outer_spill_cleanly() {
    fn raised_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 80.0)
            .scroll(ScrollSpec::default())
            .child(el().size(60.0, 24.0).shrink_by(0.0).fill(rgb(0.9, 0.2, 0.2)).raise())
            .child(el().size(120.0, 160.0).shrink_by(0.0).fill(rgb(0.2, 0.5, 0.3)))
    }
    let off = with_spatial_nodes_enabled(false, || new_rt(raised_view, (120.0, 80.0), 1.0));
    let on = with_spatial_nodes_enabled(true, || new_rt(raised_view, (120.0, 80.0), 1.0));
    assert!(on.spatial_nodes().is_empty());
    assert!(on.instances.iter().all(|i| i.spatial_id() == 0));
    assert_eq!(max_channel_diff(&render_cpu(&off, 120, 80), &render_cpu(&on, 120, 80)), 0);

    fn nested_fade_child_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(120.0, 100.0)
            .scroll(ScrollSpec::default())
            .clip_fade(0.0, 20.0, 0.0, 20.0)
            .child(
                col()
                    .size(120.0, 160.0)
                    .shrink_by(0.0)
                    .clip_fade(0.0, 12.0, 0.0, 12.0)
                    .children((0..8).map(|i| el().size(120.0, 20.0).shrink_by(0.0).fill(palette(i)))),
            )
    }
    let off_f = with_spatial_nodes_enabled(false, || new_rt(nested_fade_child_view, (120.0, 100.0), 1.0));
    let on_f = with_spatial_nodes_enabled(true, || new_rt(nested_fade_child_view, (120.0, 100.0), 1.0));
    assert!(on_f.instances.iter().all(|i| i.spatial_id() == 0));
    assert_eq!(max_channel_diff(&render_cpu(&off_f, 120, 100), &render_cpu(&on_f, 120, 100)), 0);

    fn blur_outer_scroll_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("outer")
            .size(140.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(40.0, 20.0).shrink_by(0.0).blur(2.0).fill(rgb(0.8, 0.2, 0.2)))
            .child(
                col()
                    .key("inner")
                    .size(120.0, 60.0)
                    .shrink_by(0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..6).map(|i| el().size(120.0, 20.0).shrink_by(0.0).fill(palette(i)))),
            )
    }
    let on_b = with_spatial_nodes_enabled(true, || new_rt(blur_outer_scroll_view, (140.0, 100.0), 1.0));
    assert!(on_b.instances.iter().all(|i| i.spatial_id() == 0), "inner scroll must stay sid=0 when outer spills");
}

#[test]
fn pure_scroll_syncs_sticky_index_and_paint_exact_y() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(140.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(140.0, 20.0).shrink_by(0.0).fill(rgb(0.1, 0.1, 0.2)))
            .child(
                col()
                    .size(140.0, 200.0)
                    .shrink_by(0.0)
                    .child(el().key("hdr").size(140.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.85, 0.15)).sticky_top(0.0))
                    .child(el().size(140.0, 176.0).shrink_by(0.0).fill(rgb(0.2, 0.4, 0.5))),
            )
    }
    let mut rt = with_spatial_nodes_enabled(true, || new_rt(view, (140.0, 100.0), 1.0));
    let vp_id = rt.core().tree.nodes.iter().find(|n| n.key.as_deref() == Some("vp")).unwrap().id;
    let hdr_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    let hits0 = rt.core().paint.spatial.fast_scroll_hits;

    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut rt, "vp", None, Some(35.3));
        let _ = rt.build();
    });
    assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1);
    assert_eq!(rt.core().scroll.scrolls[&vp_id].paint_exact_y, 35.3);
    assert_eq!(rt.core().scroll.sticky_nodes.painted_for(&rt.core().scroll.stuck), Some(&[hdr_idx][..]));

    with_spatial_nodes_enabled(true, || {
        set_scroll(&mut rt, "vp", None, Some(10.0));
        let _ = rt.build();
    });
    assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 2);
    assert_eq!(rt.core().scroll.sticky_nodes.painted_for(&rt.core().scroll.stuck), Some(&[][..]));
}

#[test]
fn raise_and_above_scope_per_scrollport() {
    fn rows_scroll() -> El {
        col()
            .key("vp")
            .size(160.0, 100.0)
            .shrink_by(0.0)
            .scroll(ScrollSpec::default())
            .children((0..24).map(|i| el().size(160.0, 24.0).shrink_by(0.0).fill(palette(i))))
    }

    // 1. Sibling `.raise()` declared before `vp` (lifted to Pass 1 via `layer_paint_order`) keeps
    //    `vp` on `SpatialNode`, increments `fast_scroll_hits`, suppresses overlapping `ScrollBlit`,
    //    and matches `RUNE_SPATIAL_NODES=0` with 0 pixel diff.
    fn sibling_raise_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 100.0)
            .child(el().absolute(20.0, 20.0).size(40.0, 20.0).fill(rgb(0.95, 0.2, 0.2)).raise())
            .child(rows_scroll())
    }
    let mut off_r = with_spatial_nodes_enabled(false, || new_rt(sibling_raise_view, (160.0, 100.0), 1.0));
    let mut on_r = with_spatial_nodes_enabled(true, || new_rt(sibling_raise_view, (160.0, 100.0), 1.0));
    assert!(on_r.core().tree.has_raise && !on_r.core().paint.layer_paint_order().is_empty());
    assert_eq!(on_r.spatial_nodes().len(), 2);
    assert_eq!(max_channel_diff(&render_cpu(&off_r, 160, 100), &render_cpu(&on_r, 160, 100)), 0);
    let (full0, hits0) = (on_r.core().paint.spatial.full_builds, on_r.core().paint.spatial.fast_scroll_hits);
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off_r, "vp", None, Some(25.0)); let _ = off_r.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on_r, "vp", None, Some(25.0)); let _ = on_r.build(); });
    assert_eq!(on_r.core().paint.spatial.full_builds, full0);
    assert_eq!(on_r.core().paint.spatial.fast_scroll_hits, hits0 + 1);
    assert!(on_r.core().paint.spatial.damage_hints.is_some_and(|h| h.scroll_blit.is_none()));
    assert_eq!(max_channel_diff(&render_cpu(&off_r, 160, 100), &render_cpu(&on_r, 160, 100)), 0);

    // 2. `.raise()` child inside `vp` spills `vp` cleanly to `sid = 0` across scrolling.
    fn inner_raise_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .key("vp")
            .size(160.0, 100.0)
            .scroll(ScrollSpec::default())
            .child(el().size(60.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.2, 0.2)).raise())
            .children((0..24).map(|i| el().size(160.0, 24.0).shrink_by(0.0).fill(palette(i))))
    }
    let mut off_i = with_spatial_nodes_enabled(false, || new_rt(inner_raise_view, (160.0, 100.0), 1.0));
    let mut on_i = with_spatial_nodes_enabled(true, || new_rt(inner_raise_view, (160.0, 100.0), 1.0));
    assert!(on_i.spatial_nodes().is_empty());
    assert!(on_i.instances.iter().all(|i| i.spatial_id() == 0));
    assert_eq!(max_channel_diff(&render_cpu(&off_i, 160, 100), &render_cpu(&on_i, 160, 100)), 0);
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off_i, "vp", None, Some(25.0)); let _ = off_i.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on_i, "vp", None, Some(25.0)); let _ = on_i.build(); });
    assert_eq!(max_channel_diff(&render_cpu(&off_i, 160, 100), &render_cpu(&on_i, 160, 100)), 0);

    // 3. Sibling `.above()` targeting an anchor outside `vp` keeps `vp` on `SpatialNode`.
    fn sibling_above_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 140.0)
            .child(el().key("btn").size(80.0, 24.0).shrink_by(0.0).fill(rgb(0.2, 0.6, 0.9)))
            .child(rows_scroll())
            .child(el().key("pop").size(60.0, 18.0).fill(rgb(0.95, 0.75, 0.15)).above("btn", 4.0))
    }
    let mut off_a = with_spatial_nodes_enabled(false, || new_rt(sibling_above_view, (160.0, 140.0), 1.0));
    let mut on_a = with_spatial_nodes_enabled(true, || new_rt(sibling_above_view, (160.0, 140.0), 1.0));
    assert!(on_a.core().tree.has_above && !on_a.core().paint.has_lifted_anchors());
    assert_eq!(on_a.spatial_nodes().len(), 2);
    let (afull0, ahits0) = (on_a.core().paint.spatial.full_builds, on_a.core().paint.spatial.fast_scroll_hits);
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off_a, "vp", None, Some(25.0)); let _ = off_a.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on_a, "vp", None, Some(25.0)); let _ = on_a.build(); });
    assert_eq!(on_a.core().paint.spatial.full_builds, afull0);
    assert_eq!(on_a.core().paint.spatial.fast_scroll_hits, ahits0 + 1);
    assert_eq!(max_channel_diff(&render_cpu(&off_a, 160, 140), &render_cpu(&on_a, 160, 140)), 0);

    // 4. External `.above()` targeting a row inside `vp` keeps `vp` at `sid = 0` so `pop` scrolls with it.
    fn target_inside_above_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(160.0, 100.0)
            .child(
                col()
                    .key("vp")
                    .size(160.0, 100.0)
                    .scroll(ScrollSpec::default())
                    .children((0..24).map(|i| {
                        let r = el().size(160.0, 24.0).shrink_by(0.0).fill(palette(i));
                        if i == 1 { r.key("anchor-row") } else { r }
                    })),
            )
            .child(el().key("pop").size(60.0, 18.0).fill(rgb(0.95, 0.75, 0.15)).above("anchor-row", 4.0))
    }
    let mut off_t = with_spatial_nodes_enabled(false, || new_rt(target_inside_above_view, (160.0, 100.0), 1.0));
    let mut on_t = with_spatial_nodes_enabled(true, || new_rt(target_inside_above_view, (160.0, 100.0), 1.0));
    assert!(on_t.core().tree.has_above && !on_t.core().paint.has_lifted_anchors());
    assert!(on_t.spatial_nodes().is_empty());
    assert!(on_t.instances.iter().all(|i| i.spatial_id() == 0));
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off_t, "vp", None, Some(25.0)); let _ = off_t.build(); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on_t, "vp", None, Some(25.0)); let _ = on_t.build(); });
    assert_eq!(max_channel_diff(&render_cpu(&off_t, 160, 100), &render_cpu(&on_t, 160, 100)), 0);
}

#[test]
fn hover_held_pure_scroll_hits_and_restores_on_expiry() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().key("vp").size(160.0, 120.0).scroll(ScrollSpec::default()).children((0..40).map(|i| {
            el().key(format!("r{i}")).size(160.0, 24.0).shrink_by(0.0)
                .fill(palette(i)).hover(Color::WHITE.alpha(0.25)).on_press(|_: &mut ()| {})
        }))
    }
    let mut off = with_spatial_nodes_enabled(false, || new_rt(view, (160.0, 120.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(view, (160.0, 120.0), 1.0));
    for (en, rt) in [(false, &mut off), (true, &mut on)] {
        with_spatial_nodes_enabled(en, || {
            rt.pointer_move(80.0, 50.0);
            for _ in 0..4 { rt.frame(1.0 / 60.0); }
        });
    }
    assert!(on.core().pointer.hovered.as_deref().is_some_and(|p| p.ends_with("r2")));

    let wheel_step = |off: &mut Runtime<()>, on: &mut Runtime<()>, dy: f32| {
        with_spatial_nodes_enabled(false, || { off.wheel(80.0, 50.0, dy); off.frame(1.0 / 120.0); });
        with_spatial_nodes_enabled(true, || { on.wheel(80.0, 50.0, dy); on.frame(1.0 / 120.0); });
        assert_eq!(max_channel_diff(&render_cpu(off, 160, 120), &render_cpu(on, 160, 120)), 0);
    };
    // Wheel r2 off the pointer to engage `hover_held()`, then step past the 0.1 s hover exit tween.
    wheel_step(&mut off, &mut on, -28.0);
    for _ in 0..30 { wheel_step(&mut off, &mut on, -1.0); }
    assert!(on.core().pointer.hover_held() && on.core().pointer.hovered.is_none());
    assert!(!on.core().scene.store().running());

    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    for _ in 0..6 {
        wheel_step(&mut off, &mut on, -4.0);
        assert!(on.core().pointer.hover_held() && on.core().pointer.hovered.is_none());
    }
    assert!(on.core().paint.spatial.fast_scroll_hits >= hits0 + 4);

    // Advance past `HAND_HOLD` with no wheel input: hold releases and hover restores on r5.
    let settle_frames = ((HAND_HOLD + 0.05) * 60.0).ceil() as usize;
    for (en, rt) in [(false, &mut off), (true, &mut on)] {
        with_spatial_nodes_enabled(en, || { for _ in 0..settle_frames { rt.frame(1.0 / 60.0); } });
    }
    assert!(!on.core().pointer.hover_held());
    assert_eq!(on.core().pointer.hovered, off.core().pointer.hovered);
    assert!(on.core().pointer.hovered.as_deref().is_some_and(|p| p.ends_with("r5")));
    assert_eq!(max_channel_diff(&render_cpu(&off, 160, 120), &render_cpu(&on, 160, 120)), 0);
}

#[test]
fn sticky_in_virtual_row_with_stuck_shadow_uses_spatial_node() {
    const SHADOW: Shadow = Shadow { x: 0.0, y: 4.0, blur: 6.0, spread: 0.0, color: Color { r: 0.0, g: 0.0, b: 0.0, a: 0.6 }, inset: false };
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("list").w_full().growth(GrowthSpec::default()).virtual_overscan(2.0, 0.25).virtual_rows(
            12, 40.0, |_: &(), i| format!("row-{i}").into(),
            |_: &(), i| {
                if i == 1 {
                    col().size(160.0, 200.0).shrink_by(0.0)
                        .child(el().key("hdr").size(160.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.85, 0.15)).sticky_top(0.0).stuck_shadow(SHADOW))
                        .child(el().size(160.0, 176.0).shrink_by(0.0).fill(rgb(0.2, 0.4, 0.6)))
                } else {
                    el().size(160.0, 40.0).shrink_by(0.0).fill(palette(i))
                }
            },
        );
        col().key("vp").size(160.0, 120.0).scroll(ScrollSpec::default()).child(list)
    }
    fn init(v: fn(&(), &mut Cx<()>) -> El, enabled: bool) -> Runtime<()> {
        with_spatial_nodes_enabled(enabled, || {
            let mut rt = Runtime::new((), v, (160.0, 120.0), Env::new(true, 1.0));
            rt.frame(0.0);
            for _ in 0..24 { rt.frame(1.0 / 60.0); if rt.wake_deadline().is_none() { break; } }
            rt
        })
    }
    let step = |off: &mut Runtime<()>, on: &mut Runtime<()>, y: f64| {
        with_spatial_nodes_enabled(false, || { set_scroll(off, "vp", None, Some(y)); off.frame(1.0 / 60.0); });
        with_spatial_nodes_enabled(true, || { set_scroll(on, "vp", None, Some(y)); on.frame(1.0 / 60.0); });
        assert_eq!(max_channel_diff(&render_cpu(off, 160, 120), &render_cpu(on, 160, 120)), 0, "y={y}");
    };
    let (mut off, mut on) = (init(view, false), init(view, true));
    assert_eq!(on.spatial_nodes().len(), 3);
    let hdr_idx = on.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("hdr")).unwrap();
    let (mut full, mut hits) = (on.core().paint.spatial.full_builds, on.core().paint.spatial.fast_scroll_hits);

    for (y, rebuild, alpha) in [
        (10.0, false, 0.0), (28.0, false, 0.0), (44.0, true, 0.5), (52.0, true, 1.0),
        (56.0, false, 1.0), (59.0, false, 1.0), (46.0, true, 0.75), (40.0, true, 0.0), (20.0, false, 0.0),
    ] {
        step(&mut off, &mut on, y);
        if rebuild { full += 1; } else { hits += 1; }
        assert_eq!((on.core().paint.spatial.full_builds, on.core().paint.spatial.fast_scroll_hits), (full, hits), "y={y}");
        assert_eq!(on.core().stuck_shadow_alpha(hdr_idx), alpha, "y={y}");
        assert_eq!(on.spatial_nodes().len(), 3, "y={y}");
        let expected_stuck: &[usize] = if alpha > 0.0 { &[hdr_idx] } else { &[] };
        assert_eq!(on.core().scroll.sticky_nodes.painted_for(&on.core().scroll.stuck), Some(expected_stuck), "y={y}");
    }

    // Direct virtual-section sticky headers (`virtual_sticky_headers`) still fail closed.
    fn section_view(_: &(), _: &mut Cx<()>) -> El {
        let list = col().key("list").w_full().growth(GrowthSpec::default()).virtual_sticky_headers([0, 6]).virtual_rows(
            12, 24.0, |_: &(), i| format!("r{i}").into(),
            |_: &(), i| {
                let r = el().size(160.0, 24.0).shrink_by(0.0).fill(palette(i));
                if i == 0 || i == 6 { r.sticky_top(0.0) } else { r }
            },
        );
        col().key("vp").size(160.0, 120.0).scroll(ScrollSpec::default()).child(list)
    }
    let (mut off_s, mut on_s) = (init(section_view, false), init(section_view, true));
    assert!(on_s.spatial_nodes().is_empty(), "virtual_sticky_headers section must fail closed");
    step(&mut off_s, &mut on_s, 36.0);
}

#[test]
fn vertical_scrollport_preserves_x_cull_and_keep_hits_across_horizontal_resize() {
    fn view(w: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let card = |k, c| col().w_full().h(32.0).shrink_by(0.0).center().child(el().key(k).size(100.0, 24.0).fill(c));
        col().size(320.0, 120.0).child(
            col().key("vp").live_width(w).h(120.0).scroll(ScrollSpec::default())
                .child(card("b0", rgb(0.2, 0.6, 0.8))).child(card("b1", rgb(0.8, 0.4, 0.2)))
                .child(el().key("pad").size(100.0, 120.0).shrink_by(0.0).fill(rgb(0.3, 0.3, 0.4))),
        )
    }
    let cull_x = |rt: &Runtime<Live<f32>>| { let c = rt.core().paint.spatial.entries[1].cull_local_rect; [c[0], c[2]] };
    let init = |w0: f32| {
        let mk = |en| with_spatial_nodes_enabled(en, || { let mut r = Runtime::new(Live::new(w0), view, (320.0, 120.0), Env::new(true, 1.0)); r.frame(0.0); r.frame(1.0 / 60.0); r });
        let (off, mut on) = (mk(false), mk(true));
        on.set_paint_keep_copies(true);
        (off, on)
    };
    let step = |off: &mut Runtime<Live<f32>>, on: &mut Runtime<Live<f32>>, w: f32| {
        with_spatial_nodes_enabled(false, || { off.state.set(w); off.frame(1.0 / 60.0); });
        with_spatial_nodes_enabled(true, || { on.state.set(w); on.frame(1.0 / 60.0); });
        assert_eq!(max_channel_diff(&render_cpu(off, 320, 120), &render_cpu(on, 320, 120)), 0, "w={w}");
    };
    let (mut off, mut on) = init(300.0);
    assert_eq!(cull_x(&on), [0.0, 300.0]);
    for w in [260.0, 220.0] {
        step(&mut off, &mut on, w);
        assert_eq!(cull_x(&on), [0.0, 300.0], "shrink w={w}");
        assert!(on.core().paint.keep.or_init().last_kept >= 2, "shrink w={w}");
    }
    step(&mut off, &mut on, 60.0); assert_eq!((cull_x(&on), on.spatial_nodes()[1].clip[2]), ([0.0, 300.0], 60.0));
    let (mut off2, mut on2) = init(140.0); assert_eq!(cull_x(&on2), [0.0, 140.0]);
    step(&mut off2, &mut on2, 180.0); assert_eq!(cull_x(&on2), [0.0, 320.0]);
    for w in [220.0, 260.0] {
        step(&mut off2, &mut on2, w);
        assert_eq!(cull_x(&on2), [0.0, 320.0], "widen w={w}");
        assert!(on2.core().paint.keep.or_init().last_kept >= 2, "widen w={w}");
    }
}

#[test]
fn spatial_retry_preserves_paint_keep_on_unrelated_subtree() {
    fn view(spill: &bool, _: &mut Cx<bool>) -> El {
        let rows = |p: &'static str, off: usize| (0..4).map(move |i| el().key(format!("{p}{i}")).size(120.0, 16.0).shrink_by(0.0).fill(palette(i + off)));
        let mut s1 = col().key("s1").size(160.0, 50.0).shrink_by(0.0).scroll(ScrollSpec::default());
        if *spill { s1 = s1.child(el().key("bad").size(40.0, 12.0).shrink_by(0.0).fill(rgb(0.95, 0.2, 0.2)).raise()); }
        col().size(160.0, 120.0)
            .child(el().key("hdr").size(160.0, 20.0).shrink_by(0.0).fill(rgb(0.1, 0.5, 0.7)))
            .child(col().key("s2").size(160.0, 50.0).shrink_by(0.0).scroll(ScrollSpec::default()).children(rows("b", 2)))
            .child(s1.children(rows("a", 0)))
    }
    let mk = |en| with_spatial_nodes_enabled(en, || { let mut r = Runtime::new(false, view, (160.0, 120.0), Env::new(true, 1.0)); r.frame(0.0); r.frame(1.0 / 60.0); r });
    let idx = |rt: &Runtime<bool>, k| rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some(k)).unwrap();
    let (mut off, mut on) = (mk(false), mk(true));
    assert_eq!(on.spatial_nodes().len(), 3);
    on.set_paint_keep_copies(true);
    with_spatial_nodes_enabled(false, || { off.update(|s, tx| { *s = true; tx.instant(); }); off.frame(1.0 / 60.0); });
    with_spatial_nodes_enabled(true, || { on.update(|s, tx| { *s = true; tx.instant(); }); on.frame(1.0 / 60.0); });
    assert_eq!((on.spatial_nodes().len(), on.core().paint.spatial.retry_count), (2, 1));
    assert_eq!((on.core().paint.spatial.cur_sid_of(idx(&on, "a0")), on.core().paint.spatial.cur_sid_of(idx(&on, "b0"))), (0, 1));
    assert!(!on.core().paint.keep.or_init().off_once && on.core().paint.keep.or_init().last_kept >= 5);
    assert_eq!(max_channel_diff(&render_cpu(&off, 160, 120), &render_cpu(&on, 160, 120)), 0);
    let (s2_idx, s2_id) = (on.core().paint.spatial.entries[1].node_idx, on.core().paint.spatial.entries[1].node_id);
    assert!(on.core_mut().paint.spatial.record_spilled(s2_id));
    on.core_mut().close_spatial_scopes_for_node(Some(s2_idx), true);
    assert!(!on.core().paint.spatial.needs_retry && !on.core().paint.keep.or_init().off_once && on.core().paint.keep.or_init().recording);
}

#[test]
fn pretagged_range_skips_matching_glyphs_and_falls_back_on_mismatch_or_spill() {
    use rune_paint::{Instance, KIND_GLYPH, KIND_LAYER, KIND_RECT, Kind, NO_CLIP, pack_kind_spatial};
    let mk_inst = |p1: f32| Instance {
        rect: [0.0, 0.0, 10.0, 10.0], radii: [0.0; 4], fill: [1.0; 4], border: [0.0; 4],
        params: [0.0, p1, 0.0, 1.0], uv: [0.0; 4], clip: NO_CLIP, fade: [0; 4],
    };
    let mut rt = with_spatial_nodes_enabled(true, || {
        let mut r = Runtime::new((), |_: &(), _: &mut Cx<()>| -> El {
            col().size(160.0, 120.0).child(
                col().key("sc").size(160.0, 50.0).shrink_by(0.0).scroll(ScrollSpec::default())
                    .child(el().key("leaf").size(120.0, 120.0).shrink_by(0.0).fill(palette(0))),
            )
        }, (160.0, 120.0), Env::new(true, 1.0));
        r.frame(0.0); r.frame(1.0 / 60.0); r
    });
    let leaf_idx = rt.core().tree.nodes.iter().position(|n| n.key.as_deref() == Some("leaf")).unwrap();
    let sc_idx = rt.core().paint.spatial.entries[1].node_idx;
    let core = rt.core_mut();
    let tagged_g = pack_kind_spatial(Kind::Glyph, 1);

    // Matching pretagged sub-range tags surrounding rects and clears pretagged.
    core.instances = vec![mk_inst(KIND_RECT), mk_inst(tagged_g), mk_inst(tagged_g), mk_inst(KIND_RECT)];
    core.paint.spatial.active_stack.push((sc_idx, 1));
    core.paint.spatial.pretagged = (1, 1..3);
    core.tag_spatial_node_instances(leaf_idx, 0, false);
    assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
    assert_eq!(core.instances[0].spatial_id(), 1);
    assert_eq!(core.instances[1].params[1].to_bits(), tagged_g.to_bits());
    assert_eq!(core.instances[2].params[1].to_bits(), tagged_g.to_bits());
    assert_eq!(core.instances[3].spatial_id(), 1);

    // Mismatched sid, out-of-bounds, reversed, and pre-first_instance ranges fall back to tagging all.
    #[allow(clippy::reversed_empty_ranges)]
    for (first, bad) in [(0, (2, 1..3)), (0, (1, 1..9)), (0, (1, 3..1)), (1, (1, 0..2))] {
        core.instances = vec![mk_inst(KIND_GLYPH); 4];
        core.paint.spatial.pretagged = bad.clone();
        core.tag_spatial_node_instances(leaf_idx, first, false);
        assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
        assert!(core.instances[first..].iter().all(|q| q.params[1].to_bits() == tagged_g.to_bits()), "first={first} bad={bad:?}");
    }

    // Blocked node spills and clears pretagged without tagging.
    core.instances = vec![mk_inst(KIND_RECT), mk_inst(tagged_g)];
    core.paint.spatial.pretagged = (1, 1..2);
    core.tag_spatial_node_instances(leaf_idx, 0, true);
    assert!(core.paint.spatial.needs_retry && core.paint.spatial.active_stack.is_empty());
    assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
    assert_eq!(core.instances[0].spatial_id(), 0);

    // Trailing Kind::Layer outside the skipped glyph range still triggers spill.
    core.paint.spatial.needs_retry = false;
    core.paint.spatial.spilled_nodes.clear();
    core.paint.spatial.active_stack.push((sc_idx, 1));
    core.instances = vec![mk_inst(tagged_g), mk_inst(KIND_LAYER)];
    core.paint.spatial.pretagged = (1, 0..1);
    core.tag_spatial_node_instances(leaf_idx, 0, false);
    assert!(core.paint.spatial.needs_retry && core.paint.spatial.pretagged == (0, 0..0));

    // Lifecycle resets clear pretagged.
    core.paint.spatial.pretagged = (1, 0..1);
    core.paint.spatial.rest(false);
    assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
    core.paint.spatial.pretagged = (1, 0..1);
    core.paint.spatial.begin_pass(true, [0.0; 4], 0, true);
    assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
    core.paint.spatial.pretagged = (1, 0..1);
    core.paint.spatial.clear();
    assert_eq!(core.paint.spatial.pretagged, (0, 0..0));
}

#[test]
fn drag_preview_and_carry_paint_ignore_stale_spatial_scope() {
    use rune_paint::Kind;
    use crate::app_drag::reset_global_for_test;
    use crate::runtime::paint_ext::PaintBuildDragPreviewPaintCarryCoreExt as _;
    use crate::text;
    struct DragReset;
    impl Drop for DragReset { fn drop(&mut self) { reset_global_for_test(); } }
    reset_global_for_test();
    let _reset = DragReset;

    // Scrollport is the last child so the final visited node sits inside sid != 0 when build() exits.
    let mut rt = with_spatial_nodes_enabled(true, || {
        let mut r = Runtime::new((), |_: &(), _: &mut Cx<()>| -> El {
            let drag = el()
                .key("drag-src").size(120.0, 28.0).shrink_by(0.0).fill(palette(0))
                .drag_payload(7u32).drag_threshold(4.0)
                .child(text("Drag").color(Color::WHITE));
            col().size(200.0, 140.0).child(drag).child(
                col().key("sc").size(160.0, 50.0).shrink_by(0.0).scroll(ScrollSpec::default())
                    .child(el().key("leaf").size(120.0, 120.0).shrink_by(0.0).fill(palette(1))),
            )
        }, (200.0, 140.0), Env::new(true, 1.0));
        r.frame(0.0); r.frame(1.0 / 60.0); r
    });
    assert!(rt.core().paint.spatial.entries.len() >= 2);
    assert!(rt.core().paint.spatial.active_stack.is_empty());
    assert_eq!(rt.core().paint.spatial.pretagged, (0, 0..0));
    let base_glyphs = rt.core().instances.iter().filter(|q| q.kind() == Some(Kind::Glyph)).count();

    // PaintCarry isolates active_stack and pretagged across nested passes and restores them on drop.
    let sc_idx = rt.core().paint.spatial.entries[1].node_idx;
    rt.core_mut().paint.spatial.active_stack.push((sc_idx, 1));
    rt.core_mut().paint.spatial.pretagged = (1, 0..2);
    {
        let mut carry = rt.core_mut().carry_paint(true);
        assert!(carry.paint.spatial.active_stack.is_empty() && carry.paint.spatial.pretagged == (0, 0..0));
        carry.paint.spatial.active_stack.push((sc_idx, 2));
        carry.paint.spatial.pretagged = (2, 1..3);
    }
    assert_eq!(rt.core().paint.spatial.active_stack, vec![(sc_idx, 1)]);
    assert_eq!(rt.core().paint.spatial.pretagged, (1, 0..2));

    // finish_spatial_frame clears both active_stack and pretagged.
    rt.core_mut().finish_spatial_frame(1.0, [0.0, 0.0, 200.0, 140.0], false);
    assert!(rt.core().paint.spatial.active_stack.is_empty() && rt.core().paint.spatial.pretagged == (0, 0..0));

    // Active drag preview rendered in finish_paint_frame must keep all preview glyphs at spatial_id == 0.
    with_spatial_nodes_enabled(true, || {
        rt.pointer_down(20.0, 14.0);
        rt.pointer_move(80.0, 60.0);
        rt.frame(2.0 / 60.0);
    });
    assert!(rt.is_app_dragging() && rt.app_drag_preview_rect().is_some());
    assert!(rt.core().paint.spatial.active_stack.is_empty() && rt.core().paint.spatial.pretagged == (0, 0..0));
    let glyphs: Vec<_> = rt.core().instances.iter().filter(|q| q.kind() == Some(Kind::Glyph)).collect();
    assert!(glyphs.len() > base_glyphs || !cfg!(feature = "embedded-fonts"), "expected drag-preview glyphs");
    assert!(glyphs.iter().all(|q| q.spatial_id() == 0), "drag-preview glyphs leaked spatial_id: {:?}", glyphs.iter().map(|q| q.spatial_id()).collect::<Vec<_>>());
    rt.pointer_up(80.0, 60.0);
}

#[test]
fn spatial_scroll_vp_resize_coalesces_siblings_and_parity() {
    use rune_paint::Instance;
    use rune_runtime::runtime::paint::spatial::{SpatialEntry, SpatialKind, SpatialTree};
    use rune_runtime_paint::runtime::paint::keep::copy::{reset_sibling_bulk_copy_stats, sibling_bulk_copy_stats};
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = col().key("list").w_full().children((0..40).map(|i| {
            col().key(format!("r-{i}")).size(200.0, 40.0).shrink_by(0.0).fill(palette(i))
                .child(el().key(format!("b-{i}")).size(120.0, 20.0).shrink_by(0.0).fill(palette(i + 2)))
        }));
        col().w_full().h_full().child(col().key("vp").w_full().h_full().scroll(ScrollSpec::default()).child(rows))
    }
    let mk = |en: bool| with_spatial_nodes_enabled(en, || new_rt(view, (480.0, 200.0), 1.0));
    let (mut strict, mut copy, mut fresh, mut ref_off) = (mk(true), mk(true), mk(true), mk(false));
    strict.set_paint_keep_strict(true);
    copy.set_paint_keep_strict(true);
    copy.set_paint_keep_copies(true);
    for (step, w) in [640.0_f32, 480.0, 640.0].into_iter().enumerate() {
        let (t, pw) = (f64::from(step as u32 + 2) / 60.0, w as u32);
        let (calls, absorbed) = with_spatial_nodes_enabled(true, || {
            strict.set_viewport((w, 200.0), 1.0); strict.frame(t);
            reset_sibling_bulk_copy_stats();
            copy.set_viewport((w, 200.0), 1.0); copy.frame(t);
            let stats = sibling_bulk_copy_stats();
            fresh.core_mut().paint.keep.or_insert().off_once = true;
            fresh.set_viewport((w, 200.0), 1.0); fresh.frame(t);
            stats
        });
        with_spatial_nodes_enabled(false, || { ref_off.set_viewport((w, 200.0), 1.0); ref_off.frame(t); });
        assert_eq!(copy.spatial_nodes().len(), 2, "w={w}: scrollport stays on sid=1");
        assert_eq!(copy.core().paint.spatial.entries[1].kind, SpatialKind::Scroll);
        assert!(copy.core().paint.keep.or_init().vp_changed(), "w={w}: expected vp_changed");
        assert!(calls > 0 && absorbed >= 20, "w={w}: expected coalescing, got ({calls}, {absorbed})");
        assert_eq!((strict.paint_keep_mismatches(), copy.paint_keep_mismatches()), (0, 0), "w={w}");
        assert_eq!(bytemuck::cast_slice::<Instance, u8>(&copy.core().instances), bytemuck::cast_slice::<Instance, u8>(&fresh.core().instances), "w={w}: instances");
        assert_eq!(copy.core().paint.seen, fresh.core().paint.seen, "w={w}: seen");
        let px = render_cpu(&copy, pw, 200);
        assert_eq!(max_channel_diff(&px, &render_cpu(&fresh, pw, 200)), 0, "w={w}: fresh px");
        assert_eq!(max_channel_diff(&px, &render_cpu(&ref_off, pw, 200)), 0, "w={w}: non-spatial px");
    }
    let mut sp = SpatialTree::default();
    sp.entries.extend([SpatialEntry::IDENTITY, SpatialEntry::IDENTITY]);
    sp.active_stack.push((1, 1));
    for (kind, leaf) in [(SpatialKind::Scroll, false), (SpatialKind::RigidTranslate, false), (SpatialKind::Sticky, true), (SpatialKind::LiveRect, true)] {
        sp.entries[1].kind = kind;
        assert_eq!(sp.current_is_leaf(), leaf, "{kind:?}");
    }
}

#[test]
fn copy_kept_node_sids_handles_full_partial_and_oob() {
    use rune_runtime::runtime::paint::spatial::SpatialTree;
    let mut sp = SpatialTree::default();
    sp.copy_kept_node_sids(2, 0, 3); assert!(sp.cur_node_sid.is_empty());
    sp.prev_had_spatial = true;
    sp.prev_node_sid = vec![10, 20, 30, 40];
    sp.copy_kept_node_sids(1, 0, 0); assert!(sp.cur_node_sid.is_empty());
    sp.copy_kept_node_sids(1, 1, 3); assert_eq!(sp.cur_node_sid, vec![0, 20, 30, 40]);
    sp.cur_node_sid = vec![9; 5];
    sp.copy_kept_node_sids(1, 2, 4); assert_eq!(sp.cur_node_sid, vec![9, 30, 40, 0, 0]);
    sp.cur_node_sid = vec![7; 4];
    sp.copy_kept_node_sids(1, 4, 2); assert_eq!(sp.cur_node_sid, vec![7, 0, 0, 7]);
    sp.copy_kept_node_sids(2, 99, 3); assert_eq!(sp.cur_node_sid, vec![7, 0, 0, 0, 0]);
}
