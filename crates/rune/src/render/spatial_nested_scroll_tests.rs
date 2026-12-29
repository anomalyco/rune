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

fn render_cpu<S>(rt: &Runtime<S>, w: u32, h: u32) -> Vec<u8> {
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

fn focus_reveal_list_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("vp")
        .size(160.0, 160.0)
        .scroll(ScrollSpec::default())
        .focus_reveal(crate::FocusReveal::smooth())
        .directional_focus()
        .children((0..20).map(|i| {
            el().key(format!("r{i}"))
                .size(160.0, 40.0)
                .shrink_by(0.0)
                .fill(swatch(i))
                .focusable(true)
                .no_focus_ring()
        }))
}

fn dual_scroll_view(_: &(), _: &mut Cx<()>) -> El {
    row()
        .size(160.0, 160.0)
        .child(
            col()
                .key("left")
                .size(80.0, 160.0)
                .shrink_by(0.0)
                .scroll(ScrollSpec::default())
                .children((0..20).map(|i| {
                    el().key(format!("l{i}")).size(80.0, 40.0).shrink_by(0.0).fill(swatch(i))
                })),
        )
        .child(
            col()
                .key("right")
                .size(80.0, 160.0)
                .shrink_by(0.0)
                .scroll(ScrollSpec::default())
                .children((0..20).map(|i| {
                    el().key(format!("r{i}")).size(80.0, 40.0).shrink_by(0.0).fill(swatch(i + 3))
                })),
        )
}

fn virtual_glide_view(_: &(), _: &mut Cx<()>) -> El {
    col()
        .key("vp")
        .size(160.0, 160.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("list")
                .w_full()
                .virtual_rows(
                    120,
                    40.0,
                    |_: &(), i| Cow::Owned(format!("r{i}")),
                    |_: &(), i| el().size(160.0, 40.0).shrink_by(0.0).fill(swatch(i)),
                )
                .virtual_row_heights(|_: &(), _| 40.0),
        )
}

fn scroll_y(rt: &Runtime<()>, key: &str) -> f64 {
    let id = rt
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    rt.core().scroll.scrolls[&id].offset
}

#[test]
fn focus_reveal_glide_uses_scroll_only_frames_and_matches_flat() {
    let mut off = with_spatial_nodes_enabled(false, || new_rt(focus_reveal_list_view, (160.0, 160.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = new_rt(focus_reveal_list_view, (160.0, 160.0), 1.0);
        rt.set_paint_keep_strict(true);
        rt
    });
    for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
        with_spatial_nodes_enabled(spatial, || {
            rt.update(|_, tx| tx.focus("r3", true));
            rt.frame(1.0 / 60.0);
            rt.key(crate::KeyEvent { key: crate::Key::Down, mods: crate::Mods::default() });
            rt.frame(1.0 / 60.0);
        });
    }
    assert!(
        on.core().scroll.requests.reveals().next().is_some(),
        "smooth focus reveal should remain pending while gliding",
    );
    assert!(
        on.core().paint.spatial.pure_scroll_stamp.is_some(),
        "pending focus reveal must not block recording pure_scroll_stamp",
    );
    let mut hits_while_pending = 0u64;
    for f in 0..120 {
        let was_pending = on.core().scroll.requests.reveals().next().is_some();
        let hits_before = on.core().paint.spatial.fast_scroll_hits;
        let a_off = with_spatial_nodes_enabled(false, || off.frame(1.0 / 60.0));
        let a_on = with_spatial_nodes_enabled(true, || on.frame(1.0 / 60.0));
        if was_pending {
            hits_while_pending += on.core().paint.spatial.fast_scroll_hits - hits_before;
        }
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 160, 160), &render_cpu(&on, 160, 160)),
            0,
            "frame {f}",
        );
        assert_eq!(on.paint_keep_mismatches(), 0, "frame {f}: PaintKeep mismatch");
        if !a_off && !a_on {
            break;
        }
    }
    assert!(
        hits_while_pending > 0,
        "expected scroll-only frames while focus reveal was pending",
    );
    assert!((scroll_y(&on, "vp") - 40.0).abs() < 0.5);
    assert!((scroll_y(&on, "vp") - scroll_y(&off, "vp")).abs() < 1e-3);
    assert!(on.core().scroll.requests.reveals().next().is_none());
}

#[test]
fn scroll_only_allows_sibling_hold_and_refuses_active_keep() {
    use crate::runtime::paint_ext::PaintBuildSpatialScopeCoreExt;
    use rune_runtime::runtime::scroll::requests::{Event, Request};
    use rune_runtime::runtime::scroll::sticky::Keep;

    let mut off = with_spatial_nodes_enabled(false, || new_rt(dual_scroll_view, (160.0, 160.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = new_rt(dual_scroll_view, (160.0, 160.0), 1.0);
        rt.set_paint_keep_strict(true);
        rt
    });
    for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
        with_spatial_nodes_enabled(spatial, || {
            rt.update(|_, tx| tx.hold_key_at("left", "l4", 20.0));
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
        });
    }
    assert!(!on.core().scroll.requests.holds.is_empty());
    assert!(!on.core().scroll.requests.has_keeps());
    let hits_before = on.core().paint.spatial.fast_scroll_hits;
    for k in 1..=10 {
        let y = f64::from(k) * 6.0;
        for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
            with_spatial_nodes_enabled(spatial, || {
                set_scroll(rt, "right", None, Some(y));
                rt.frame(1.0 / 60.0);
            });
        }
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 160, 160), &render_cpu(&on, 160, 160)),
            0,
            "k={k} y={y}",
        );
        assert_eq!(on.paint_keep_mismatches(), 0, "k={k}: PaintKeep mismatch");
    }
    assert!(
        on.core().paint.spatial.fast_scroll_hits > hits_before,
        "active Tx::hold_key_at on a sibling viewport must not block scroll-only frames",
    );
    assert!((scroll_y(&on, "left") - 140.0).abs() < 0.5);
    assert!(!on.core().scroll.requests.holds.is_empty());

    // An active `Keep` must still fail closed for both pure-scroll ticks and stamp recording.
    let left_path = on
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("left"))
        .expect("left viewport")
        .path
        .to_string();
    on.core_mut().scroll.requests.step(Event::Arrive(Request::Capture(Keep {
        path: "l4".into(),
        viewport: left_path.as_str().into(),
        was: 20.0,
        virtual_row: None,
        hold: None,
        fallbacks: Vec::new(),
        explicit: true,
        viewport_was: None,
    })));
    assert!(on.core().scroll.requests.has_keeps());
    with_spatial_nodes_enabled(true, || {
        assert!(
            !on.core_mut().try_spatial_pure_scroll(1.0),
            "active Keep must refuse try_spatial_pure_scroll",
        );
        on.core_mut().finish_spatial_frame(1.0, [0.0, 0.0, 160.0, 160.0], false);
        assert!(
            on.core().paint.spatial.pure_scroll_stamp.is_none(),
            "active Keep must refuse recording pure_scroll_stamp",
        );
    });
}

#[test]
fn glide_reveal_allows_scroll_only_frames_and_matches_flat() {
    let mut off = with_spatial_nodes_enabled(false, || new_rt(virtual_glide_view, (160.0, 160.0), 1.0));
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = new_rt(virtual_glide_view, (160.0, 160.0), 1.0);
        rt.set_paint_keep_strict(true);
        rt
    });
    for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
        with_spatial_nodes_enabled(spatial, || {
            rt.update_if(|_, tx| {
                tx.scroll_center_in("vp", "r90");
                false
            });
            assert!(rt.frame(1.0 / 60.0), "long-jump reveal should glide");
        });
    }
    assert!(
        !on.core().scroll.requests.glide_reveal_is_idle(),
        "expected active glide_reveal after launching long-jump reveal",
    );
    let mut hits_while_gliding = 0u64;
    for f in 0..360 {
        let was_active = !on.core().scroll.requests.glide_reveal_is_idle();
        let hits_before = on.core().paint.spatial.fast_scroll_hits;
        let a_off = with_spatial_nodes_enabled(false, || off.frame(1.0 / 60.0));
        let a_on = with_spatial_nodes_enabled(true, || on.frame(1.0 / 60.0));
        if was_active {
            hits_while_gliding += on.core().paint.spatial.fast_scroll_hits - hits_before;
        }
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 160, 160), &render_cpu(&on, 160, 160)),
            0,
            "frame {f}",
        );
        assert_eq!(on.paint_keep_mismatches(), 0, "frame {f}: PaintKeep mismatch");
        if !a_off && !a_on {
            break;
        }
    }
    assert!(
        hits_while_gliding > 0,
        "expected scroll-only frames while glide_reveal was active",
    );
    assert!(on.core().scroll.requests.glide_reveal_is_idle());
    assert!((scroll_y(&on, "vp") - scroll_y(&off, "vp")).abs() < 1e-3);
}

#[derive(Clone, Default)]
struct RevealScrollState {
    cell: String,
}

fn reveal_scroll_view(s: &RevealScrollState, _: &mut Cx<RevealScrollState>) -> El {
    col()
        .key("vp")
        .size(240.0, 160.0)
        .scroll(ScrollSpec::default())
        .child(
            row()
                .key("r0")
                .w_full()
                .h(28.0)
                .shrink_by(0.0)
                .child(crate::text("header").key("c0").w(100.0).color(Color::WHITE))
                .child(
                    crate::text(s.cell.clone())
                        .key("c1")
                        .w(120.0)
                        .color(Color::WHITE)
                        .reveal(0.18),
                ),
        )
        .child(el().key("spacer").size(240.0, 400.0).shrink_by(0.0).fill(swatch(1)))
}

fn glyph_count<S>(rt: &Runtime<S>) -> usize {
    rt.core()
        .instances
        .iter()
        .filter(|inst| inst.kind() == Some(crate::render::Kind::Glyph))
        .count()
}

/// A `.reveal(...)` text node starting at `alpha = 0` inside a spatial scroll viewport must not
/// record `pure_scroll_stamp` while fading: once `reveals_active` finishes the fade on a later
/// frame with zero scroll delta, `try_spatial_pure_scroll` must not reuse the blank instances.
#[test]
fn fading_reveal_does_not_freeze_in_spatial_pure_scroll_cache() {
    let make = |spatial: bool| {
        with_spatial_nodes_enabled(spatial, || {
            let mut rt = Runtime::new(
                RevealScrollState::default(),
                reveal_scroll_view,
                (240.0, 160.0),
                Env::new(true, 1.0),
            );
            if spatial {
                rt.set_paint_keep_strict(true);
            }
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let mut off = make(false);
    let mut on = make(true);
    let base_glyphs = glyph_count(&off);
    assert!(base_glyphs > 0, "sibling header should emit glyphs");
    assert_eq!(glyph_count(&on), base_glyphs);

    for (rt, spatial) in [(&mut off, false), (&mut on, true)] {
        with_spatial_nodes_enabled(spatial, || {
            rt.update(|s, _| s.cell = "alpha beta".to_owned());
            rt.frame(0.0);
        });
    }
    assert!(!on.core().scene.store().running(), "scene tracks must be idle to hit the stamp bug");
    assert!(
        on.core().motion.has_fading_reveals(&on.core().scene),
        "cell reveal must be actively fading at t=0",
    );
    assert_eq!(glyph_count(&on), base_glyphs, "cell starts at alpha=0 with no glyphs");
    let stamped_while_fading = on.core().paint.spatial.pure_scroll_stamp.is_some();

    // Step past the entire 0.18 s fade with zero scroll change.
    for step in 0..2 {
        with_spatial_nodes_enabled(false, || {
            off.frame(0.25);
        });
        with_spatial_nodes_enabled(true, || {
            on.frame(0.25);
        });
        let off_glyphs = glyph_count(&off);
        let on_glyphs = glyph_count(&on);
        assert!(off_glyphs > base_glyphs, "step {step}: flat runtime must show revealed glyphs");
        assert_eq!(
            on_glyphs, off_glyphs,
            "step {step}: spatial runtime froze revealed cell ({on_glyphs} vs {off_glyphs} glyphs)",
        );
        assert_eq!(
            max_channel_diff(&render_cpu(&off, 240, 160), &render_cpu(&on, 240, 160)),
            0,
            "step {step}: spatial pixels diverged from flat",
        );
        assert_eq!(on.paint_keep_mismatches(), 0, "step {step}: PaintKeep mismatch");
    }
    assert!(
        !stamped_while_fading,
        "pure_scroll_stamp must not be recorded while a reveal is fading",
    );
}

/// Advancing `tree.text_fill_gen` must invalidate `pure_scroll_stamp` so a subsequent scroll-only
/// frame rebuilds instead of reusing pre-fill instances.
#[test]
fn text_fill_gen_bump_invalidates_spatial_pure_scroll_stamp() {
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(
            RevealScrollState { cell: "ready".to_owned() },
            reveal_scroll_view,
            (240.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.set_paint_keep_strict(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    assert!(on.core().paint.spatial.pure_scroll_stamp.is_some(), "settled viewport stamps");
    let hits_before = on.core().paint.spatial.fast_scroll_hits;
    let builds_before = on.core().paint.spatial.full_builds;
    let vp_id = on
        .core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some("vp"))
        .unwrap()
        .id;
    on.core_mut().tree.text_fill_gen = on.core().tree.text_fill_gen.wrapping_add(1);
    on.core_mut().scroll.scrolls.get_mut(&vp_id).unwrap().offset = 4.0;
    with_spatial_nodes_enabled(true, || {
        on.frame(1.0 / 60.0);
    });
    assert_eq!(
        on.core().paint.spatial.fast_scroll_hits, hits_before,
        "text_fill_gen change must bypass pure_scroll_stamp",
    );
    assert!(
        on.core().paint.spatial.full_builds > builds_before,
        "text_fill_gen change must trigger a full spatial build",
    );
}
