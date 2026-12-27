//! Dual-oracle soundness tests for EG1-PR7 spatial damage hints and `ScrollBlit` planning.
//!
//! Renders frame `N-1` and frame `N` independently via `cpu_boot::Scene` (with `spatial_nodes`),
//! simulates applying `Plan::ScrollBlit` and/or scissored `Plan::Part` redraws on the retained
//! framebuffer, and asserts `0` differing RGBA pixels across every scenario.

#![forbid(unsafe_code)]

use rune_paint::SpatialNode;
use rune_runtime::runtime::paint::damage_emit::{
    DamageHintsStamp, FrameDamageHints, SpatialScrollBlitHint, emit_pure_scroll_damage,
};
use rune_runtime::runtime::paint::spatial::{spatial_nodes_enabled, with_spatial_nodes_enabled};

use super::{Damage, GlyphAtlas, MOST_PCT, Plan};
use crate::render::cpu_boot::{self, Scene, Target};
use crate::{Color, Cx, El, Env, Live, Runtime, ScrollSpec, col, el};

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

fn render_cpu_with_nodes<S: 'static>(
    rt: &Runtime<S>,
    nodes: &[SpatialNode],
    w: u32,
    h: u32,
) -> Vec<u8> {
    let mut px = vec![0u8; (w * h * 4) as usize];
    let core = rt.core();
    let mut scene = Scene::new(&core.instances, &core.text.atlas, &core.images, (w, h), CLEAR)
        .srgb_blend(core.srgb_blend())
        .fade_stops(core.fade_stops());
    if !nodes.is_empty() {
        scene = scene.spatial_nodes(nodes);
    }
    cpu_boot::paint(&scene, &mut Target::new(&mut px, w, h), 1).expect("cpu_boot paints");
    px
}

fn assert_pixels_eq(actual: &[u8], expected: &[u8], w: u32, label: &str) {
    assert_eq!(actual.len(), expected.len(), "{label}: buffer length mismatch");
    for (idx, (a, b)) in actual.chunks_exact(4).zip(expected.chunks_exact(4)).enumerate() {
        if a != b {
            let x = (idx as u32) % w;
            let y = (idx as u32) / w;
            panic!("{label}: first differing pixel at ({x}, {y}): retained={a:?} fresh={b:?}");
        }
    }
}

fn copy_rect_xyxy(dst: &mut [u8], src: &[u8], w: u32, r: [u32; 4]) {
    let stride = (w * 4) as usize;
    let x0 = (r[0] * 4) as usize;
    let x1 = (r[2] * 4) as usize;
    for y in r[1]..r[3] {
        let row = (y as usize) * stride;
        dst[row + x0..row + x1].copy_from_slice(&src[row + x0..row + x1]);
    }
}

fn apply_plan_and_assert(
    retained: &mut [u8],
    fresh: &[u8],
    w: u32,
    h: u32,
    plan: &Plan,
    label: &str,
) {
    match plan {
        Plan::All(_) => retained.copy_from_slice(fresh),
        Plan::Part { draw, .. } => {
            for &[x, y, rw, rh] in draw {
                assert!(x + rw <= w && y + rh <= h, "{label}: draw rect out of bounds");
                copy_rect_xyxy(retained, fresh, w, [x, y, x + rw, y + rh]);
            }
            assert_pixels_eq(retained, fresh, w, label);
        }
        Plan::ScrollBlit { blit, draw, .. } => {
            assert!(blit.is_valid_for((w, h)), "{label}: invalid ScrollBlit {blit:?}");
            let prev = retained.to_vec();
            let stride = (w * 4) as usize;
            let row_bytes = (blit.width * 4) as usize;
            for dy in 0..blit.height {
                let s_off = ((blit.src_y + dy) as usize) * stride + (blit.src_x * 4) as usize;
                let d_off = ((blit.dst_y + dy) as usize) * stride + (blit.dst_x * 4) as usize;
                retained[d_off..d_off + row_bytes].copy_from_slice(&prev[s_off..s_off + row_bytes]);
            }
            for &[x, y, rw, rh] in draw {
                assert!(x + rw <= w && y + rh <= h, "{label}: blit draw rect out of bounds");
                copy_rect_xyxy(retained, fresh, w, [x, y, x + rw, y + rh]);
            }
            assert_pixels_eq(retained, fresh, w, label);
        }
    }
}

fn assert_hints_oracle(
    prev: &[u8],
    fresh: &[u8],
    w: u32,
    h: u32,
    hints: &FrameDamageHints,
    label: &str,
) {
    if hints.full_reason.is_some() {
        return;
    }
    let mut retained = prev.to_vec();
    if let Some(sb) = hints.scroll_blit {
        let (src, dst) = sb.to_src_dst().expect("valid SpatialScrollBlitHint");
        let stride = (w * 4) as usize;
        let row_bytes = ((dst[2] - dst[0]) * 4) as usize;
        for dy in 0..(dst[3] - dst[1]) {
            let s_off = ((src[1] + dy) as usize) * stride + (src[0] * 4) as usize;
            let d_off = ((dst[1] + dy) as usize) * stride + (dst[0] * 4) as usize;
            retained[d_off..d_off + row_bytes].copy_from_slice(&prev[s_off..s_off + row_bytes]);
        }
    }
    for &r in hints.dirty_rects() {
        assert!(r[2] <= w && r[3] <= h && r[0] < r[2] && r[1] < r[3], "{label}: bad rect {r:?}");
        copy_rect_xyxy(&mut retained, fresh, w, r);
    }
    assert_pixels_eq(&retained, fresh, w, label);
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

fn plan_rt<S: 'static>(damage: &mut Damage, rt: &Runtime<S>, w: u32, h: u32, allow_scroll: bool) -> Plan {
    let atlas = GlyphAtlas::of(&rt.core().text.atlas);
    damage.plan_with_hints(
        None,
        &rt.instances,
        (w, h),
        CLEAR,
        1,
        atlas,
        rt.core().fade_stops(),
        true,
        false,
        allow_scroll,
        MOST_PCT,
        rt.damage_hints(),
    )
}

fn rect_covered(rects: &[[u32; 4]], target: [u32; 4]) -> bool {
    for y in target[1]..target[3] {
        for x in target[0]..target[2] {
            if !rects.iter().any(|r| x >= r[0] && x < r[2] && y >= r[1] && y < r[3]) {
                return false;
            }
        }
    }
    true
}

fn rows_el(w: f32, h: f32, count: usize) -> El {
    col()
        .key("vp")
        .size(w, h)
        .shrink_by(0.0)
        .scroll(ScrollSpec::default())
        .children((0..count).map(|i| el().size(w, 24.0).shrink_by(0.0).fill(palette(i))))
}

#[test]
fn unchanged_frame_is_empty_and_disabled_is_zero_heap() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(rows_el(200.0, 160.0, 24))
    }
    with_spatial_nodes_enabled(false, || {
        assert!(!spatial_nodes_enabled());
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.damage_hints().is_none());
        assert_eq!(rt.core().paint.spatial.heap_bytes(), 0);
    });
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        assert!(matches!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::All(_)));
        let mut retained = render_cpu(&rt, 200, 200);

        // Repeat same frame without rebuilding -> empty synthetic present.
        let same = plan_rt(&mut damage, &rt, 200, 200, true);
        assert_eq!(same, Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] });
        assert!(damage.synthetic_present);

        // Re-running build via pure-scroll fast path with identical scroll emits empty hints.
        let _ = rt.build();
        let hints = rt.damage_hints().expect("hints on unchanged pure scroll");
        assert!(hints.is_empty(), "expected empty hints, got {hints:?}");
        let fresh = render_cpu(&rt, 200, 200);
        let plan = plan_rt(&mut damage, &rt, 200, 200, true);
        assert_eq!(plan, Plan::Part { draw: vec![[0, 0, 1, 1]], present: vec![[0, 0, 1, 1]] });
        assert!(damage.synthetic_present);
        apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, "unchanged");
    });
}

#[test]
fn pure_integer_vertical_scroll_emits_exact_blit_and_exposed_strip() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 160.0, 24))
            .child(el().size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.12, 0.14, 0.18)))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        assert!(matches!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::All(_)));
        let mut retained = render_cpu(&rt, 200, 200);

        let hits0 = rt.core().paint.spatial.fast_scroll_hits;
        set_scroll_y(&mut rt, "vp", 20.0);
        let _ = rt.build();
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1);
        let hints = *rt.damage_hints().expect("scroll hints");
        assert_eq!(
            hints.scroll_blit,
            Some(SpatialScrollBlitHint { rect: [0, 0, 200, 160], delta: [0, -20] })
        );
        assert!(rect_covered(hints.dirty_rects(), [0, 140, 200, 160]));
        let fresh = render_cpu(&rt, 200, 200);
        let plan = plan_rt(&mut damage, &rt, 200, 200, true);
        match &plan {
            Plan::ScrollBlit { blit, .. } => assert_eq!(blit.delta(), (0, -20)),
            other => panic!("expected ScrollBlit, got {other:?}"),
        }
        apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, "scroll down");

        set_scroll_y(&mut rt, "vp", 5.0);
        let _ = rt.build();
        let fresh_up = render_cpu(&rt, 200, 200);
        let plan_up = plan_rt(&mut damage, &rt, 200, 200, true);
        match &plan_up {
            Plan::ScrollBlit { blit, .. } => assert_eq!(blit.delta(), (0, 15)),
            other => panic!("expected ScrollBlit up, got {other:?}"),
        }
        apply_plan_and_assert(&mut retained, &fresh_up, 200, 200, &plan_up, "scroll up");

        // Disabling scroll blit falls back cleanly without ghosting.
        set_scroll_y(&mut rt, "vp", 15.0);
        let _ = rt.build();
        let fresh_nb = render_cpu(&rt, 200, 200);
        let plan_nb = plan_rt(&mut damage, &rt, 200, 200, false);
        assert!(!matches!(plan_nb, Plan::ScrollBlit { .. }));
        apply_plan_and_assert(&mut retained, &fresh_nb, 200, 200, &plan_nb, "scroll no-blit");
    });
}

#[test]
fn pure_scroll_with_clip_fade_and_edge_fade_covers_fade_bands() {
    fn clip_fade_view(_: &(), _: &mut Cx<()>) -> El {
        rows_el(200.0, 200.0, 24).clip_fade(0.0, 20.0, 0.0, 20.0)
    }
    fn edge_fade_view(_: &(), _: &mut Cx<()>) -> El {
        rows_el(200.0, 200.0, 24).scroll_edge_fade(20.0)
    }
    with_spatial_nodes_enabled(true, || {
        for (name, view) in [("clip_fade", clip_fade_view as fn(&(), &mut Cx<()>) -> El), ("edge_fade", edge_fade_view)] {
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let mut damage = Damage::default();
            let _ = plan_rt(&mut damage, &rt, 200, 200, true);
            let mut retained = render_cpu(&rt, 200, 200);
            for y in [20.0, 8.0, 32.0, 0.0] {
                set_scroll_y(&mut rt, "vp", y);
                let _ = rt.build();
                let hints = *rt.damage_hints().expect("fade hints");
                assert!(hints.full_reason.is_none(), "{name} y={y}: {hints:?}");
                let fresh = render_cpu(&rt, 200, 200);
                assert_hints_oracle(&retained, &fresh, 200, 200, &hints, &format!("{name} hints y={y}"));
                let plan = plan_rt(&mut damage, &rt, 200, 200, true);
                apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, &format!("{name} y={y}"));
            }
        }
    });
}

#[test]
fn pure_scroll_with_sticky_header_covers_old_new_and_shifted_bounds() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let section = col()
            .size(200.0, 260.0)
            .shrink_by(0.0)
            .child(el().key("hdr").size(200.0, 24.0).shrink_by(0.0).fill(rgb(0.95, 0.85, 0.15)).sticky_top(0.0))
            .children((0..10).map(|i| el().size(200.0, 22.0).shrink_by(0.0).fill(palette(i))));
        col()
            .key("vp")
            .size(200.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(el().size(200.0, 20.0).shrink_by(0.0).fill(rgb(0.1, 0.1, 0.3)))
            .child(section)
            .child(el().size(200.0, 240.0).shrink_by(0.0).fill(rgb(0.1, 0.3, 0.1)))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.spatial_nodes().len(), 3);
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut retained = render_cpu(&rt, 200, 200);
        for y in [10.0, 40.0, 25.0, 15.0] {
            set_scroll_y(&mut rt, "vp", y);
            let _ = rt.build();
            let hints = *rt.damage_hints().expect("sticky hints");
            if y >= 25.0 {
                assert!(rect_covered(hints.dirty_rects(), [0, 0, 200, 24]), "y={y}: sticky pinned band uncovered");
            }
            let fresh = render_cpu(&rt, 200, 200);
            assert_hints_oracle(&retained, &fresh, 200, 200, &hints, &format!("sticky hints y={y}"));
            let plan = plan_rt(&mut damage, &rt, 200, 200, true);
            apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, &format!("sticky y={y}"));
        }
    });
}

#[test]
fn overlapping_overlay_and_non_uniform_background_disable_scroll_blit() {
    fn overlay_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 160.0, 24))
            .child(el().size(60.0, 40.0).absolute(40.0, 60.0).fill(rgb(0.95, 0.2, 0.2)))
    }
    fn split_bg_view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(el().size(200.0, 80.0).shrink_by(0.0).fill(rgb(0.3, 0.1, 0.1)))
            .child(el().size(200.0, 80.0).shrink_by(0.0).fill(rgb(0.1, 0.3, 0.1)))
            .child(
                col()
                    .key("vp")
                    .size(200.0, 160.0)
                    .absolute(0.0, 0.0)
                    .scroll(ScrollSpec::default())
                    .children((0..20).map(|i| {
                        el().size(200.0, 24.0)
                            .shrink_by(0.0)
                            .fill(Color { r: 0.1, g: 0.2 + 0.02 * i as f32, b: 0.8, a: 0.5 })
                    })),
            )
    }
    with_spatial_nodes_enabled(true, || {
        for (name, view) in [("overlay", overlay_view as fn(&(), &mut Cx<()>) -> El), ("split_bg", split_bg_view)] {
            let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(rt.spatial_nodes().len(), 2, "{name}: expected active spatial scrollport");
            let mut damage = Damage::default();
            let _ = plan_rt(&mut damage, &rt, 200, 200, true);
            let mut retained = render_cpu(&rt, 200, 200);
            set_scroll_y(&mut rt, "vp", 20.0);
            let _ = rt.build();
            let hints = *rt.damage_hints().expect("hints");
            assert!(hints.scroll_blit.is_none(), "{name}: expected scroll_blit = None, got {hints:?}");
            let fresh = render_cpu(&rt, 200, 200);
            assert_hints_oracle(&retained, &fresh, 200, 200, &hints, name);
            let plan = plan_rt(&mut damage, &rt, 200, 200, true);
            assert!(!matches!(plan, Plan::ScrollBlit { .. }), "{name}: unexpected ScrollBlit");
            apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, name);
        }
    });
}

#[test]
fn fractional_scroll_delta_falls_back_to_clip_rect() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col().size(200.0, 200.0).child(rows_el(200.0, 160.0, 24))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let prev_px = render_cpu(&rt, 200, 200);
        let prev_nodes = rt.core().paint.spatial.nodes.clone();
        let inst_stamp = rt.core().instances_digest_key();
        let drawn_gen = rt.core().paint.drawn_gen();
        rt.core_mut().paint.spatial.nodes[1].offset = [0.0, -10.5];
        let (hints, _) = emit_pure_scroll_damage(
            &prev_nodes,
            &rt.core().paint.spatial,
            inst_stamp,
            drawn_gen,
            [0.0, 0.0, 200.0, 200.0],
        );
        assert!(hints.full_reason.is_none(), "unexpected full_reason: {hints:?}");
        assert!(hints.scroll_blit.is_none(), "fractional delta must not emit ScrollBlit");
        assert!(rect_covered(hints.dirty_rects(), [0, 0, 200, 160]));
        let cur_nodes = rt.core().paint.spatial.nodes.clone();
        let fresh_px = render_cpu_with_nodes(&rt, &cur_nodes, 200, 200);
        assert_hints_oracle(&prev_px, &fresh_px, 200, 200, &hints, "fractional");
    });
}

#[test]
fn dirty_sibling_edit_keeps_scrollport_clean() {
    fn view(tick: &u32, _: &mut Cx<u32>) -> El {
        let color = if *tick % 2 == 0 { rgb(0.2, 0.4, 0.8) } else { rgb(0.85, 0.3, 0.2) };
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 160.0, 24))
            .child(el().key("footer").size(200.0, 40.0).shrink_by(0.0).fill(color))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(0u32, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut retained = render_cpu(&rt, 200, 200);

        rt.state = 1;
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        let hints = *rt.damage_hints().expect("sibling hints");
        assert!(hints.full_reason.is_none());
        assert!(hints.scroll_blit.is_none());
        assert!(!hints.dirty_rects().is_empty());
        assert!(
            hints.dirty_rects().iter().all(|r| r[1] >= 160),
            "scrollport should stay clean, got {:?}",
            hints.dirty_rects()
        );
        let fresh = render_cpu(&rt, 200, 200);
        let plan = plan_rt(&mut damage, &rt, 200, 200, true);
        assert!(matches!(plan, Plan::Part { .. }), "expected Plan::Part, got {plan:?}");
        apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, "sibling edit");
    });
}

#[test]
fn shrunk_and_removed_sibling_includes_prev_world_bounds() {
    fn view(mode: &u8, _: &mut Cx<u8>) -> El {
        let root = col().size(200.0, 200.0).child(rows_el(200.0, 140.0, 24));
        match *mode {
            0 => root.child(el().key("footer").size(200.0, 60.0).shrink_by(0.0).fill(rgb(0.3, 0.7, 0.4))),
            1 => root.child(el().key("footer").size(200.0, 20.0).shrink_by(0.0).fill(rgb(0.3, 0.7, 0.4))),
            _ => root,
        }
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(0u8, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut retained = render_cpu(&rt, 200, 200);

        for (mode, expected_cov, label) in [
            (1u8, [0, 140, 200, 200], "shrunk"),
            (2u8, [0, 140, 200, 160], "removed"),
            (0u8, [0, 140, 200, 200], "re-added"),
        ] {
            rt.update(|s, tx| {
                *s = mode;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            let hints = *rt.damage_hints().expect("hints");
            assert!(hints.full_reason.is_none(), "{label}: {hints:?}");
            assert!(
                rect_covered(hints.dirty_rects(), expected_cov),
                "{label}: missing expected bounds {expected_cov:?}, got {:?}",
                hints.dirty_rects()
            );
            let fresh = render_cpu(&rt, 200, 200);
            let plan = plan_rt(&mut damage, &rt, 200, 200, true);
            apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, label);
        }
    });
}

#[test]
fn layer_fallback_and_skipped_frame_and_shape_changes_fail_closed() {
    fn view(has_blur: &bool, _: &mut Cx<bool>) -> El {
        let mut vp = col().key("vp").size(200.0, 140.0).shrink_by(0.0).scroll(ScrollSpec::default());
        if *has_blur {
            vp = vp.child(el().size(80.0, 40.0).shrink_by(0.0).blur(4.0).fill(rgb(0.9, 0.4, 0.1)));
        }
        vp = vp.children((0..20).map(|i| el().size(200.0, 24.0).shrink_by(0.0).fill(palette(i))));
        col().size(200.0, 200.0).child(vp)
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);

        set_scroll_y(&mut rt, "vp", 12.0);
        let _ = rt.build();
        assert!(matches!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::ScrollBlit { .. }));
        let stale_prev = rt.instances.clone();

        // Kind::Layer appears -> spatial drops; even with stale `prev = Some(..)`, Damage returns All.
        rt.state = true;
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        assert!(rt.spatial_nodes().is_empty());
        assert!(rt.damage_hints().is_none());
        let atlas = GlyphAtlas::of(&rt.core().text.atlas);
        let fallback = damage.plan_with_hints(
            Some(&stale_prev),
            &rt.instances,
            (200, 200),
            CLEAR,
            1,
            atlas,
            rt.core().fade_stops(),
            true,
            false,
            true,
            MOST_PCT,
            None,
        );
        assert_eq!(fallback, Plan::All("spatial"));

        // Skipping an intermediate spatial frame triggers `All("spatial gap")`.
        let mut rt2 = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
        rt2.frame(0.0);
        rt2.frame(1.0 / 60.0);
        let mut damage2 = Damage::default();
        let _ = plan_rt(&mut damage2, &rt2, 200, 200, true);
        set_scroll_y(&mut rt2, "vp", 20.0);
        let _ = rt2.build(); // intentionally NOT passed to `damage2`
        set_scroll_y(&mut rt2, "vp", 30.0);
        let _ = rt2.build();
        assert_eq!(plan_rt(&mut damage2, &rt2, 200, 200, true), Plan::All("spatial gap"));

        // Atlas overwrite and size mismatches also fail closed.
        let mut dirty_atlas = GlyphAtlas::of(&rt2.core().text.atlas);
        dirty_atlas.dirty_rows = true;
        let p_atlas = damage2.plan_with_hints(
            None, &rt2.instances, (200, 200), CLEAR, 1, dirty_atlas,
            rt2.core().fade_stops(), true, false, true, MOST_PCT, rt2.damage_hints(),
        );
        assert_eq!(p_atlas, Plan::All("glyph atlas"));

        let wrong_size = FrameDamageHints::empty(0, 999, (199, 200), DamageHintsStamp::default());
        let p_size = damage2.plan_with_hints(
            None, &rt2.instances, (200, 200), CLEAR, 1, GlyphAtlas::of(&rt2.core().text.atlas),
            rt2.core().fade_stops(), true, false, true, MOST_PCT, Some(&wrong_size),
        );
        assert_eq!(p_size, Plan::All("spatial size"));
    });
}

#[test]
fn in_place_live_fill_and_stamp_mutations_fail_closed() {
    struct State {
        fill: Live<Color>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 140.0, 24))
            .child(el().key("lamp").size(32.0, 32.0).shrink_by(0.0).live_fill(&s.fill))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(State { fill: Live::new(rgb(0.1, 0.8, 0.2)) }, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.damage_hints().is_some());
        let prev_px = render_cpu(&rt, 200, 200);
        let builds_before = rt.core().paint.spatial.full_builds;
        let paints_before = rt.paint_count();

        rt.state.fill.set(rgb(0.9, 0.1, 0.2));
        rt.frame(1.0 / 60.0);
        if rt.core().paint.spatial.full_builds == builds_before && rt.paint_count() != paints_before {
            assert!(rt.damage_hints().is_none(), "in-place live_fill must invalidate damage_hints");
        } else if let Some(hints) = rt.damage_hints() {
            let fresh_px = render_cpu(&rt, 200, 200);
            assert_hints_oracle(&prev_px, &fresh_px, 200, 200, hints, "live_fill rebuild");
        }

        // Direct drawn_gen and instance-length mutations invalidate hints via stamp mismatch.
        rt.core_mut().paint.spatial.pure_scroll_stamp = None;
        let _ = rt.build();
        assert!(rt.damage_hints().is_some());
        rt.core_mut().paint.bump_drawn_gen();
        assert!(rt.damage_hints().is_none());

        let _ = rt.build();
        assert!(rt.damage_hints().is_some());
        let _ = rt.core_mut().instances.pop();
        assert!(rt.damage_hints().is_none());
    });
}

#[test]
fn ineligible_frame_resets_prev_chunks_and_failed_pure_scroll_restores_node() {
    fn view(masked: &bool, _: &mut Cx<bool>) -> El {
        let footer = el().key("footer").size(200.0, 40.0).shrink_by(0.0).fill(rgb(0.3, 0.5, 0.7));
        let footer = if *masked { footer.mask_fade_y(0.25, 0.25) } else { footer };
        col().size(200.0, 200.0).child(rows_el(200.0, 140.0, 24)).child(footer)
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(false, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.damage_hints().is_some());
        let (mut dmg_seen, mut dmg_skipped) = (Damage::default(), Damage::default());
        let _ = plan_rt(&mut dmg_seen, &rt, 200, 200, true);
        let _ = plan_rt(&mut dmg_skipped, &rt, 200, 200, true);

        // Frame N-1: ineligible sibling layer_mask clears prev_draw_chunks and last_damage_gen.
        rt.update(|s, tx| { *s = true; tx.instant(); });
        rt.frame(1.0 / 60.0);
        assert!(rt.damage_hints().is_none());
        assert!(rt.core().paint.spatial.prev_draw_chunks.is_empty());
        assert_eq!(rt.core().paint.spatial.last_damage_gen, 0);
        assert!(matches!(plan_rt(&mut dmg_seen, &rt, 200, 200, true), Plan::All(_)));

        // Frame N: reverting to exact N-2 content must emit All, never empty Part.
        rt.update(|s, tx| { *s = false; tx.instant(); });
        rt.frame(1.0 / 60.0);
        assert_eq!(plan_rt(&mut dmg_seen, &rt, 200, 200, true), Plan::All("first spatial"));
        assert_eq!(plan_rt(&mut dmg_skipped, &rt, 200, 200, true), Plan::All("first spatial"));

        // Failed flatten_within_populated restores full SpatialNode (fade/meta/opacity included).
        let before = rt.core().paint.spatial.nodes[1];
        let e = &mut rt.core_mut().paint.spatial.entries[1];
        e.fade = ([12.0; 4], [0.0, 0.0, 200.0, 140.0]);
        e.opacity = 0.5;
        e.offset_pt = [0.0, -500.0];
        assert!(!rt.core_mut().paint.spatial.flatten_within_populated(1.0, [0.0, 0.0, 200.0, 200.0]));
        assert_eq!(rt.core().paint.spatial.nodes[1], before);
    });
}

#[test]
fn loop_step_preserves_spatial_chunks_and_damage_continuity() {
    const DT: f64 = 1.0 / 60.0;
    fn view(op: &f32, _: &mut Cx<f32>) -> El {
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 140.0, 24))
            .child(
                el().key("badge")
                    .size(20.0, 20.0)
                    .shrink_by(0.0)
                    .opacity(*op)
                    .fill(rgb(0.9, 0.2, 0.2)),
            )
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(0.25f32, view, (200.0, 200.0), Env::new(true, 1.0));
        rt.set_system_reduced_motion(false);
        rt.core_mut().wall_start = Some(crate::time::now());
        rt.frame(0.0);
        let tween = rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR);
        rt.update(|op, tx| {
            *op = 0.9;
            tx.motion_curve(tween);
        });
        rt.frame(DT);
        rt.frame(DT);
        assert!(rt.core().paint.spatial.is_active());
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut prev_px = render_cpu(&rt, 200, 200);
        let mut prev_gen = rt.damage_hints().expect("initial hints").generation;
        let initial_scroll_rev = rt
            .draw_chunks()
            .iter()
            .find(|c| c.spatial_id == 1)
            .expect("scroll chunk")
            .revision;
        let mut prev_revs: Vec<(u64, u64)> =
            rt.draw_chunks().iter().map(|c| (c.chunk_id, c.revision)).collect();
        let (mut hits, mut last_err) = (0usize, None);
        for step in 0..10 {
            let patched = match rt.core_mut().loop_step(DT) {
                Ok(p) => p,
                Err(why) => {
                    last_err = Some(why);
                    rt.frame(DT);
                    prev_px = render_cpu(&rt, 200, 200);
                    let _ = plan_rt(&mut damage, &rt, 200, 200, true);
                    prev_gen = rt.damage_hints().expect("frame hints").generation;
                    prev_revs = rt.draw_chunks().iter().map(|c| (c.chunk_id, c.revision)).collect();
                    continue;
                }
            };
            assert!(!patched.is_empty(), "step {step}: expected patched opacity slot");
            let chunks = rt.draw_chunks();
            assert!(!chunks.is_empty(), "step {step}: draw_chunks must stay valid");
            let scroll_rev = chunks
                .iter()
                .find(|c| c.spatial_id == 1)
                .expect("scroll chunk after loop_step")
                .revision;
            assert_eq!(scroll_rev, initial_scroll_rev, "step {step}: scroll chunk rev changed");
            let touched = chunks
                .iter()
                .find(|c| c.range.contains(&(patched[0] as usize)))
                .expect("touched chunk");
            let old_rev = prev_revs
                .iter()
                .find_map(|&(id, rev)| (id == touched.chunk_id).then_some(rev))
                .expect("prior touched chunk");
            assert_ne!(touched.revision, old_rev, "step {step}: touched chunk rev must bump");
            let hints = *rt.damage_hints().expect("loop_step hints");
            assert_eq!(hints.prev_generation, prev_gen, "step {step}: generation chain broke");
            assert_eq!(hints.full_reason, None, "step {step}: unexpected full_reason");
            let fresh_px = render_cpu(&rt, 200, 200);
            assert_hints_oracle(&prev_px, &fresh_px, 200, 200, &hints, "loop_step badge");
            let plan = plan_rt(&mut damage, &rt, 200, 200, true);
            match &plan {
                Plan::Part { draw, .. } => {
                    let area: u32 = draw.iter().map(|r| r[2] * r[3]).sum();
                    assert!(area <= 32 * 32, "step {step}: dirty area too large: {area}");
                }
                other => panic!("step {step}: expected Plan::Part, got {other:?}"),
            }
            assert_eq!(damage.last_spatial_frame_id, Some(hints.generation));
            prev_px = fresh_px;
            prev_gen = hints.generation;
            prev_revs = chunks.iter().map(|c| (c.chunk_id, c.revision)).collect();
            hits += 1;
        }
        assert!(hits >= 5, "expected loop_step hits, got {hits} (last_err={last_err:?})");

        // Next full build preserves generation continuity and untouched scrollport revision.
        rt.update(|op, tx| {
            *op = 0.25;
            tx.instant();
        });
        rt.frame(DT);
        let hints = *rt.damage_hints().expect("post-loop full hints");
        assert_eq!(hints.prev_generation, prev_gen);
        let fresh_px = render_cpu(&rt, 200, 200);
        assert_hints_oracle(&prev_px, &fresh_px, 200, 200, &hints, "post-loop full");
        assert_ne!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::All("spatial gap"));
        let scroll_rev = rt
            .draw_chunks()
            .iter()
            .find(|c| c.spatial_id == 1)
            .expect("scroll chunk after full build")
            .revision;
        assert_eq!(scroll_rev, initial_scroll_rev);
    });
}

#[test]
fn loop_spatial_patch_handles_scrolled_empty_revert_and_fail_closed() {
    use rune_runtime_paint::runtime::paint::keep::chunks::LoopSpatialPatch;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 140.0, 24))
            .child(el().size(200.0, 60.0).shrink_by(0.0).fill(rgb(0.12, 0.14, 0.18)))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        set_scroll_y(&mut rt, "vp", 40.0);
        let _ = rt.build();
        let vp = [0.0, 0.0, 200.0, 200.0];
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut prev_px = render_cpu(&rt, 200, 200);
        let mut prev_gen = rt.damage_hints().expect("scrolled hints").generation;
        let scroll_chunk = rt
            .draw_chunks()
            .iter()
            .find(|c| c.spatial_id == 1)
            .expect("scrolled chunk")
            .clone();
        let off_y = rt.spatial_nodes()[1].offset[1];
        let offscreen_slot = scroll_chunk
            .range
            .clone()
            .find(|&i| {
                let r = rt.instances[i].rect;
                r[2] > 0.0 && r[3] > 0.0 && r[1] + r[3] + off_y <= 0.0
            })
            .expect("clipped slot above scrollport");
        let vis_slot = scroll_chunk
            .range
            .clone()
            .find(|&i| {
                let r = rt.instances[i].rect;
                r[2] > 0.0 && r[3] > 0.0 && r[1] + off_y >= 0.0 && r[1] + off_y + r[3] <= 140.0
            })
            .expect("visible slot in scrollport");

        // Skipped empty patch (simulating `quiet.rs` skipping presentation without calling
        // `plan_rt`) must keep stamp, revisions, and `last_damage_gen` unchanged so the next
        // visible mutation stays `Plan::Part` with no "spatial gap".
        let p_skip = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        p_skip.finish(rt.core_mut(), &[]);
        let h_skip = *rt.damage_hints().expect("skipped empty hints");
        assert!(h_skip.is_empty());
        assert_eq!(h_skip.prev_generation, prev_gen);
        assert_eq!(h_skip.generation, prev_gen);
        assert_eq!(rt.core().paint.spatial.last_damage_gen, prev_gen);
        assert_eq!(
            rt.draw_chunks().iter().find(|c| c.spatial_id == 1).unwrap().revision,
            scroll_chunk.revision,
        );

        // Visible scrolled slot after a skipped empty tick stays `Plan::Part` (no "spatial gap").
        let old_vis_r = rt.instances[vis_slot].fill[0];
        let p_vis = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        rt.core_mut().instances[vis_slot].fill[0] = if old_vis_r > 0.5 { 0.1 } else { 0.9 };
        p_vis.finish(rt.core_mut(), &[vis_slot as u32]);
        let h_vis = *rt.damage_hints().expect("visible hints");
        assert_eq!(h_vis.prev_generation, prev_gen);
        assert_ne!(h_vis.generation, prev_gen);
        assert_eq!(h_vis.full_reason, None);
        let fresh_px = render_cpu(&rt, 200, 200);
        assert_hints_oracle(&prev_px, &fresh_px, 200, 200, &h_vis, "scrolled vis slot");
        match plan_rt(&mut damage, &rt, 200, 200, true) {
            Plan::Part { draw, .. } => {
                let area: u32 = draw.iter().map(|r| r[2] * r[3]).sum();
                assert!(area <= 204 * 28, "expected single-row rect, got area {area}");
            }
            other => panic!("expected Plan::Part for scrolled slot, got {other:?}"),
        }
        prev_px = fresh_px;
        prev_gen = h_vis.generation;

        // Consumed empty patch still preserves `last_damage_gen` and plans synthetic `Plan::Part`.
        let rev_before_empty = rt.draw_chunks().iter().find(|c| c.spatial_id == 1).unwrap().revision;
        let p_empty = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        p_empty.finish(rt.core_mut(), &[]);
        let h_empty = *rt.damage_hints().expect("empty hints");
        assert!(h_empty.is_empty());
        assert_eq!(h_empty.prev_generation, prev_gen);
        assert_eq!(h_empty.generation, prev_gen);
        assert_eq!(
            rt.draw_chunks().iter().find(|c| c.spatial_id == 1).unwrap().revision,
            rev_before_empty,
        );
        match plan_rt(&mut damage, &rt, 200, 200, true) {
            Plan::Part { draw, .. } => assert_eq!(draw, vec![[0, 0, 1, 1]]),
            other => panic!("expected synthetic Plan::Part for consumed empty tick, got {other:?}"),
        }
        assert_eq!(damage.last_spatial_frame_id, Some(prev_gen));

        // Off-screen scrolled slot is not skipped by `quiet.rs` (`state.looped = Some(_)`):
        // it bumps chunk revision and advances generation while clipping to empty hints.
        let old_off_r = rt.instances[offscreen_slot].fill[0];
        let p_off = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        rt.core_mut().instances[offscreen_slot].fill[0] = if old_off_r > 0.5 { 0.1 } else { 0.9 };
        p_off.finish(rt.core_mut(), &[offscreen_slot as u32]);
        let h_off = *rt.damage_hints().expect("offscreen hints");
        assert!(h_off.is_empty());
        assert_eq!(h_off.prev_generation, prev_gen);
        assert_ne!(h_off.generation, prev_gen);
        let rev_after_off = rt.draw_chunks().iter().find(|c| c.spatial_id == 1).unwrap().revision;
        assert_ne!(rev_after_off, rev_before_empty);
        assert!(matches!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::Part { .. }));
        prev_gen = h_off.generation;

        // Reverting to exact pre-loop bytes on the next full build must not skip damage via a
        // stale prev_draw_chunks digest match.
        rt.core_mut().instances[offscreen_slot].fill[0] = old_off_r;
        rt.core_mut().instances[vis_slot].fill[0] = old_vis_r;
        rt.core_mut().paint.spatial.pure_scroll_stamp = None;
        let _ = rt.build();
        let h_rev = *rt.damage_hints().expect("revert hints");
        assert_eq!(h_rev.prev_generation, prev_gen);
        let fresh_px = render_cpu(&rt, 200, 200);
        assert_hints_oracle(&prev_px, &fresh_px, 200, 200, &h_rev, "exact-byte revert");
        assert_ne!(plan_rt(&mut damage, &rt, 200, 200, true), Plan::All("spatial gap"));

        // Kind::Layer patched slot fails closed and marks has_layer_effects_in_chunks.
        let old_p1 = rt.instances[vis_slot].params[1];
        let p_layer = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        rt.core_mut().instances[vis_slot].params[1] = rune_paint::Kind::Layer.as_f32();
        p_layer.finish(rt.core_mut(), &[vis_slot as u32]);
        assert!(rt.draw_chunks().is_empty());
        assert!(rt.damage_hints().is_none());
        assert!(rt.has_layer_effects_in_chunks());
        assert_eq!(rt.core().paint.spatial.last_damage_gen, 0);

        // Out-of-range patched slot fails closed cleanly.
        rt.core_mut().instances[vis_slot].params[1] = old_p1;
        rt.core_mut().paint.spatial.pure_scroll_stamp = None;
        let _ = rt.build();
        let p_oob = LoopSpatialPatch::begin(rt.core(), rt.core().instances_digest_key(), vp);
        let oob = rt.instances.len() as u32;
        p_oob.finish(rt.core_mut(), &[oob]);
        assert!(rt.draw_chunks().is_empty());
        assert!(rt.damage_hints().is_none());
        assert!(!rt.has_layer_effects_in_chunks());
        assert_eq!(rt.core().paint.spatial.last_damage_gen, 0);
    });
}

#[test]
fn full_build_scroll_with_dirty_sibling_emits_scroll_blit_and_guards_bg() {
    fn sibling_view(tick: &u32, _: &mut Cx<u32>) -> El {
        let color = if *tick % 2 == 0 { rgb(0.2, 0.4, 0.8) } else { rgb(0.85, 0.3, 0.2) };
        col()
            .size(200.0, 200.0)
            .child(rows_el(200.0, 160.0, 24))
            .child(el().key("dot").size(2.0, 2.0).shrink_by(0.0).fill(color))
    }
    fn bg_change_view(tick: &u32, _: &mut Cx<u32>) -> El {
        let bg = if *tick % 2 == 0 { rgb(0.1, 0.1, 0.15) } else { rgb(0.3, 0.15, 0.1) };
        col().size(200.0, 200.0).fill(bg).child(rows_el(200.0, 160.0, 24))
    }
    with_spatial_nodes_enabled(true, || {
        for (scale, px, dy) in [(1.0_f32, 200_u32, 16.0_f64), (1.75_f32, 350_u32, 12.0_f64)] {
            let mut rt = Runtime::new(0u32, sibling_view, (200.0, 200.0), Env::new(true, scale));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let mut damage = Damage::default();
            let _ = plan_rt(&mut damage, &rt, px, px, true);
            let mut retained = render_cpu(&rt, px, px);
            for (step, y) in [dy, dy * 2.0, dy].into_iter().enumerate() {
                rt.state = (step as u32) + 1;
                rt.invalidate();
                set_scroll_y(&mut rt, "vp", y);
                rt.frame(1.0 / 60.0);
                let hints = *rt.damage_hints().expect("full-build scroll hints");
                assert!(hints.scroll_blit.is_some(), "scale={scale} step={step}: {hints:?}");
                let fresh = render_cpu(&rt, px, px);
                assert_hints_oracle(&retained, &fresh, px, px, &hints, "full-build scroll");
                let plan = plan_rt(&mut damage, &rt, px, px, true);
                assert!(matches!(plan, Plan::ScrollBlit { .. }), "scale={scale} got {plan:?}");
                apply_plan_and_assert(&mut retained, &fresh, px, px, &plan, "full-build scroll");
            }
        }
        let mut rt = Runtime::new(0u32, bg_change_view, (200.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let mut damage = Damage::default();
        let _ = plan_rt(&mut damage, &rt, 200, 200, true);
        let mut retained = render_cpu(&rt, 200, 200);
        rt.state = 1;
        rt.invalidate();
        set_scroll_y(&mut rt, "vp", 16.0);
        rt.frame(1.0 / 60.0);
        let hints = *rt.damage_hints().expect("bg-change hints");
        assert!(hints.scroll_blit.is_none(), "changed bg must not ScrollBlit: {hints:?}");
        let fresh = render_cpu(&rt, 200, 200);
        let plan = plan_rt(&mut damage, &rt, 200, 200, true);
        apply_plan_and_assert(&mut retained, &fresh, 200, 200, &plan, "bg-change scroll");
    });
}
