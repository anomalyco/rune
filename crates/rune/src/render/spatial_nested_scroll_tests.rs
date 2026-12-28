//! Regression tests for scroll-only spatial frames on tall pages of nested orthogonal scrollers
//! (scale-aware `f32` growth-row settle tolerances and parent-populated cross-axis sizing).

#![forbid(unsafe_code)]

use std::borrow::Cow;

use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;

use super::cpu_boot::{self, Scene, Target};
use crate::{Color, Cx, El, Env, GrowthSpec, Runtime, ScrollSpec, col, el, row};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn swatch(i: usize) -> Color {
    let k = (i % 7) as f32;
    Color {
        r: 0.14 + 0.11 * k,
        g: 0.84 - 0.10 * k,
        b: 0.24 + 0.09 * ((i % 5) as f32),
        a: 1.0,
    }
}

fn render_cpu(rt: &Runtime<()>, w: u32, h: u32) -> Vec<u8> {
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
        .iter_nodes()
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

/// Vertical page with a fractional-height header over a tall `GrowthSpec` virtual list of
/// horizontal shelves, extending past 32,768 pt so `f32` edge spacing exceeds fixed `1e-4`/`1e-3`
/// tolerances and crosses multiple `SCENE_ORIGIN_SPAN` boundaries.
fn tall_shelves_view(_: &(), _: &mut Cx<()>) -> El {
    const COUNT: usize = 400;
    const ROW_H: f32 = 83.3;
    col()
        .key("page")
        .size(160.0, 240.0)
        .scroll(ScrollSpec::default())
        .child(el().size(160.0, 121.7).shrink_by(0.0).fill(swatch(0)))
        .child(
            col()
                .key("shelves")
                .w_full()
                .growth(GrowthSpec::default())
                .gap(12.0)
                .virtual_rows(
                    COUNT,
                    ROW_H,
                    |_: &(), i| Cow::Owned(format!("shelf-{i}")),
                    |_: &(), i| {
                        col()
                            .w_full()
                            .h(ROW_H)
                            .child(el().size(64.0, 11.3).shrink_by(0.0).fill(swatch(i + 2)))
                            .child(
                                row()
                                    .key(format!("strip-{i}"))
                                    .w_full()
                                    .h(72.0)
                                    .shrink_by(0.0)
                                    .scroll_x()
                                    .children((0..9).map(move |k| {
                                        el().size(47.0, 70.0).shrink_by(0.0).fill(swatch(i + k))
                                    })),
                            )
                    },
                )
                .virtual_row_heights(|_: &(), _| ROW_H),
        )
}

fn horizontal_pager_view(_: &(), _: &mut Cx<()>) -> El {
    row()
        .key("pager")
        .size(200.0, 140.0)
        .scroll_x()
        .gap(8.0)
        .children((0..10).map(|i| {
            col()
                .key(format!("col-{i}"))
                .size(110.0, 140.0)
                .shrink_by(0.0)
                .scroll(ScrollSpec::default())
                .children((0..10).map(move |k| {
                    el().size(106.0, 31.0).shrink_by(0.0).fill(swatch(i * 3 + k))
                }))
        }))
}

#[test]
fn tall_shelf_page_uses_scroll_only_frames_and_matches_flat() {
    let step = |rt: &mut Runtime<()>, spatial: bool, y: f64| {
        with_spatial_nodes_enabled(spatial, || {
            set_scroll(rt, "page", None, Some(y));
            rt.frame(1.0 / 60.0);
        });
    };
    for scale in [1.0_f32, 3.5] {
        let (w, h) = ((160.0 * scale) as u32, (240.0 * scale) as u32);
        let mut off = with_spatial_nodes_enabled(false, || new_rt(tall_shelves_view, (160.0, 240.0), scale));
        let mut on = with_spatial_nodes_enabled(true, || new_rt(tall_shelves_view, (160.0, 240.0), scale));
        for start in [0.0, 1500.0, 9000.0, 14_000.0, 33_000.0] {
            for _ in 0..4 {
                step(&mut off, false, start);
                step(&mut on, true, start);
            }
            assert!(
                on.core().paint.row_dy.is_empty(),
                "scale={scale} start={start}: settled growth stack should leave row_dy empty",
            );
            let hits_before = on.core().paint.spatial.fast_scroll_hits;
            let commits_before = on.stats.commits;
            for k in 1..=60 {
                let y = start + f64::from(k) * 6.0;
                step(&mut off, false, y);
                step(&mut on, true, y);
                if scale == 1.0 || k % 15 == 0 {
                    assert_eq!(
                        max_channel_diff(&render_cpu(&off, w, h), &render_cpu(&on, w, h)),
                        0,
                        "scale={scale} y={y}",
                    );
                }
            }
            let hits = on.core().paint.spatial.fast_scroll_hits - hits_before;
            let commits = on.stats.commits - commits_before;
            assert!(
                hits + commits >= 54,
                "scale={scale} start={start}: only {hits} scroll-only frames and {commits} commits of 60",
            );
        }
    }
}

#[test]
fn entering_shelf_scrolled_horizontally_matches_flat() {
    let mut off = with_spatial_nodes_enabled(false, || new_rt(tall_shelves_view, (160.0, 240.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(tall_shelves_view, (160.0, 240.0), 1.0));
    for k in 0..80 {
        let y = f64::from(k) * 5.0;
        let x = f64::from(k) * 2.0;
        for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
            with_spatial_nodes_enabled(spatial, || {
                set_scroll(rt, "page", None, Some(y));
                if k < 30 {
                    set_scroll(rt, "strip-1", Some(x), None);
                }
                rt.frame(1.0 / 60.0);
            });
        }
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 160, 240), &render_cpu(&on, 160, 240)),
            0,
            "k={k} y={y} x={x}",
        );
    }
}

#[test]
fn vertical_columns_in_horizontal_pager_stay_populated_and_match_flat() {
    let mut off = with_spatial_nodes_enabled(false, || new_rt(horizontal_pager_view, (200.0, 140.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || new_rt(horizontal_pager_view, (200.0, 140.0), 1.0));
    let hits_before = on.core().paint.spatial.fast_scroll_hits;
    for k in 1..=60 {
        let x = f64::from(k) * 5.0;
        for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
            with_spatial_nodes_enabled(spatial, || {
                set_scroll(rt, "pager", Some(x), None);
                if k == 20 {
                    set_scroll(rt, "col-2", None, Some(24.0));
                }
                rt.frame(1.0 / 60.0);
            });
        }
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 200, 140), &render_cpu(&on, 200, 140)),
            0,
            "x={x}",
        );
    }
    let hits = on.core().paint.spatial.fast_scroll_hits - hits_before;
    assert!(hits >= 54, "only {hits} scroll-only frames of 60");
}
