//! Unit and CPU pixel-parity tests for lazy `SpatialKind::RigidTranslate` container scopes (PM-3B):
//! right-edge crop with `paint_contained_self`, nested `Scroll`, animating opacity sibling,
//! centered `max_w` rows inside `Scroll` at non-pow2 scale, standalone (no-`Scroll`) lifetime +
//! resize/TTL/`rest(true)` cleanup, and tight damage / `ScrollBlit` exclusion.

#![forbid(unsafe_code)]

use rune_runtime::runtime::paint::damage_emit::{FrameDamageHints, emit_pure_scroll_damage};
use rune_runtime::runtime::paint::spatial::{
    RIGID_PROMOTE_TTL, SpatialKind, with_spatial_nodes_enabled,
};

use super::cpu_boot::{self, Scene, Target};
use crate::runtime::paint::PaintSlotExt as _;
use crate::runtime::paint_ext::PaintBuildSpatialScopeCoreExt;
use crate::{Color, Cx, El, Env, GrowthSpec, Live, Runtime, ScrollSpec, Spring, col, el, row};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.18 + 0.10 * k, 0.80 - 0.09 * k, 0.28 + 0.08 * ((i % 5) as f32))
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

fn assert_pixels_eq(a: &[u8], b: &[u8], w: u32, label: &str) {
    assert_eq!(a.len(), b.len(), "{label}: buffer size mismatch");
    for (idx, (pa, pb)) in a.chunks_exact(4).zip(b.chunks_exact(4)).enumerate() {
        if pa != pb {
            panic!(
                "{label}: pixel diff at ({}, {}): got={pa:?} expected={pb:?}",
                (idx as u32) % w,
                (idx as u32) / w
            );
        }
    }
}

fn apply_hints(retained: &mut [u8], fresh: &[u8], w: u32, hints: &FrameDamageHints) {
    let stride = (w * 4) as usize;
    if let Some(blit) = hints.scroll_blit {
        let (src, dst) = blit.to_src_dst().expect("valid blit src/dst");
        let prev = retained.to_vec();
        let row_bytes = ((src[2] - src[0]) * 4) as usize;
        for dy in 0..(src[3] - src[1]) {
            let so = ((src[1] + dy) as usize) * stride + (src[0] * 4) as usize;
            let doff = ((dst[1] + dy) as usize) * stride + (dst[0] * 4) as usize;
            retained[doff..doff + row_bytes].copy_from_slice(&prev[so..so + row_bytes]);
        }
    }
    for &[x0, y0, x1, y1] in hints.dirty_rects() {
        let (bx0, bx1) = ((x0 * 4) as usize, (x1 * 4) as usize);
        for y in y0..y1 {
            let row = (y as usize) * stride;
            retained[row + bx0..row + bx1].copy_from_slice(&fresh[row + bx0..row + bx1]);
        }
    }
}

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.core()
        .tree
        .iter_nodes()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node")
        .id
}

fn rigid_entries<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.core().paint.spatial.entries.iter().skip(1).filter(|e| e.is_rigid_translate()).count()
}

fn entry_sid_of<S: 'static>(rt: &Runtime<S>, key: &str) -> Option<(u16, SpatialKind, u16)> {
    let id = node_id_of(rt, key);
    rt.core()
        .paint
        .spatial
        .entries
        .iter()
        .enumerate()
        .skip(1)
        .find_map(|(sid, e)| (e.node_id == id).then_some((sid as u16, e.kind, e.parent)))
}

fn set_scroll<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f64) {
    let id = node_id_of(rt, key);
    rt.core_mut().scroll.scrolls.get_mut(&id).expect("scroll state").offset = y;
}

#[test]
fn rigid_translate_side_column_crop_self_origin_and_animating_sibling() {
    struct State {
        w: Live<f32>,
        dim: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..20).map(|i| {
            el().key(format!("r{i}")).size(176.0, 16.0).shrink_by(0.0).fill(palette(i))
        });
        let side_col = col()
            .key("side-column")
            .size(200.0, 200.0)
            .shrink_by(0.0)
            .fill(rgb(0.12, 0.14, 0.18))
            .paint_contained_self()
            .child(el().key("hdr").size(200.0, 24.0).shrink_by(0.0).fill(rgb(0.20, 0.25, 0.34)))
            .child(
                col()
                    .key("ctx")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .padding(12.0)
                    .scroll(ScrollSpec::default())
                    .children(rows),
            )
            .child(
                el().key("side-dim")
                    .absolute(0.0, 0.0)
                    .size(200.0, 200.0)
                    .fill(rgb(0.0, 0.0, 0.0))
                    .live_opacity(s.dim.smooth(Spring::new(0.2, 0.0))),
            );
        let side_region = el()
            .key("side-region")
            .w(40.0)
            .min_w(0.0)
            .h_full()
            .shrink_by(0.0)
            .live_width(&s.w)
            .clip_soft(0.0)
            .motion_snaps()
            .child(side_col);
        row()
            .size(400.0, 200.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().grow(1.0).min_w(0.0).h_full().fill(rgb(0.08, 0.09, 0.12)))
            .child(side_region)
    }

    let mk = |en: bool, copies: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(
                State { w: Live::new(40.0), dim: Live::new(0.0) },
                view,
                (400.0, 200.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_copies(copies);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let (mut off, mut on, mut dbg) = (mk(false, true), mk(true, true), mk(true, false));

    let mut base_ctx_rev = None;
    for (step, &w) in [87.3f32, 131.7, 164.6, 189.2, 200.0].iter().enumerate() {
        for (en, rt) in [(false, &mut off), (true, &mut on), (true, &mut dbg)] {
            with_spatial_nodes_enabled(en, || {
                rt.state.w.set(w);
                if step == 0 {
                    rt.state.dim.set(0.35);
                }
                rt.frame(1.0 / 60.0);
            });
        }
        let (side_sid, side_kind, _) = entry_sid_of(&on, "side-column").expect("side-column scope");
        assert_eq!(side_kind, SpatialKind::RigidTranslate);
        let (ctx_sid, ctx_kind, ctx_parent) = entry_sid_of(&on, "ctx").expect("ctx scroll scope");
        assert_eq!((ctx_kind, ctx_parent), (SpatialKind::Scroll, side_sid));
        let ctx_rev = on
            .draw_chunks()
            .iter()
            .find(|c| c.spatial_id == ctx_sid)
            .expect("ctx chunk")
            .revision;
        if let Some(prev_rev) = base_ctx_rev {
            assert_eq!(ctx_rev, prev_rev, "ctx chunk revision must stay constant at w={w}");
            assert!(
                on.core().paint.keep.or_init().last_kept >= 10,
                "expected high PaintKeep hits at w={w}, got {}",
                on.core().paint.keep.or_init().last_kept
            );
        } else {
            base_ctx_rev = Some(ctx_rev);
        }
        assert_eq!(dbg.core().paint.keep_check_mismatches(), 0, "keep_check at w={w}");
        assert_pixels_eq(
            &render_cpu(&on, 400, 200),
            &render_cpu(&off, 400, 200),
            400,
            &format!("side-column w={w}"),
        );
    }
}

#[test]
fn rigid_translate_centered_max_w_rows_inside_scroll_at_nonpow2() {
    struct State {
        w: Live<f32>,
        self_origin: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..10).map(|i| {
            let r = row()
                .key(format!("r{i}"))
                .w_full()
                .max_w(720.0)
                .h(32.0)
                .shrink_by(0.0)
                .padding(6.0)
                .fill(palette(i))
                .child(el().size(48.0, 20.0).fill(rgb(0.92, 0.94, 0.98)));
            if s.self_origin { r.paint_contained_self() } else { r }
        });
        let main = col()
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .paint_contained([44.0, 36.0])
            .child(
                col()
                    .key("vp")
                    .w_full()
                    .grow(1.0)
                    .min_h(0.0)
                    .scroll(ScrollSpec::default())
                    .child(col().w_full().center().gap(6.0).children(rows)),
            );
        let side = el().key("side").w(0.0).min_w(0.0).h_full().shrink_by(0.0).live_width(&s.w);
        row().size(1200.0, 320.0).fill(rgb(0.05, 0.06, 0.08)).child(main).child(side)
    }

    let scale = 1.0520834f32;
    let (pw, ph) = ((1200.0 * scale) as u32, (320.0 * scale) as u32);
    for self_origin in [false, true] {
        let mk = |en: bool, copies: bool| {
            with_spatial_nodes_enabled(en, || {
                let mut rt = Runtime::new(
                    State { w: Live::new(0.0), self_origin },
                    view,
                    (1200.0, 320.0),
                    Env::new(true, scale),
                );
                rt.set_paint_keep_copies(copies);
                rt.frame(0.0);
                rt.frame(1.0 / 60.0);
                rt
            })
        };
        let (mut off, mut on, mut dbg) = (mk(false, true), mk(true, true), mk(true, false));
        let mut retained = render_cpu(&on, pw, ph);
        let mut row0_rev = None;
        for &w in &[41.3f32, 93.7, 147.5, 203.2, 259.9] {
            for (en, rt) in [(false, &mut off), (true, &mut on), (true, &mut dbg)] {
                with_spatial_nodes_enabled(en, || {
                    rt.state.w.set(w);
                    rt.frame(1.0 / 60.0);
                });
            }
            let expected_parent = if self_origin {
                assert!(entry_sid_of(&on, "vp").is_none(), "Scroll with SelfOrigin children must fail closed");
                0
            } else {
                let (scroll_sid, scroll_kind, _) = entry_sid_of(&on, "vp").expect("vp scroll");
                assert_eq!(scroll_kind, SpatialKind::Scroll);
                scroll_sid
            };
            for i in 0..6 {
                let (rsid, rkind, rparent) =
                    entry_sid_of(&on, &format!("r{i}")).expect("row rigid scope");
                assert_eq!((rkind, rparent), (SpatialKind::RigidTranslate, expected_parent));
                let sn = on.spatial_nodes()[usize::from(rsid)];
                assert_eq!(sn.offset[0].fract(), 0.0, "integer X snap required");
                assert_eq!(sn.offset[1].fract(), 0.0, "integer Y snap required");
                if i == 0 {
                    let rev = on
                        .draw_chunks()
                        .iter()
                        .find(|c| c.spatial_id == rsid)
                        .expect("row0 chunk")
                        .revision;
                    if let Some(prev) = row0_rev {
                        assert_eq!(rev, prev, "row0 chunk revision must stay constant at w={w}");
                    } else {
                        row0_rev = Some(rev);
                    }
                }
            }
            if row0_rev.is_some() && w > 42.0 {
                assert!(on.core().paint.keep.or_init().last_kept >= 6);
            }
            assert_eq!(dbg.core().paint.keep_check_mismatches(), 0);
            let fresh = render_cpu(&on, pw, ph);
            if let Some(hints) = on.damage_hints()
                && hints.full_reason.is_none()
            {
                apply_hints(&mut retained, &fresh, pw, hints);
                assert_pixels_eq(&retained, &fresh, pw, &format!("damage so={self_origin} w={w}"));
            } else {
                retained = fresh.clone();
            }
            // With `paint_contained_self`, the test-disabled flat path also translates rigidly
            // without per-edge 1-px width rounding flicker on fractional `dw / 2` shifts.
            if self_origin {
                assert_pixels_eq(
                    &fresh,
                    &render_cpu(&off, pw, ph),
                    pw,
                    &format!("parity self_origin w={w}"),
                );
            }
        }
    }
}

#[test]
fn rigid_translate_standalone_without_scroll_and_cleanup_on_resize() {
    struct State {
        spacer_w: Live<f32>,
        card_w: Live<f32>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = col()
            .key("pane")
            .w(100.0)
            .h(100.0)
            .shrink_by(0.0)
            .live_width(&s.card_w)
            .fill(rgb(0.2, 0.5, 0.8))
            .paint_contained_self()
            .child(el().size(60.0, 20.0).fill(rgb(0.9, 0.9, 0.9)))
            .child(el().size(60.0, 20.0).fill(rgb(0.7, 0.8, 0.9)));
        row()
            .size(320.0, 120.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().w(0.0).h_full().shrink_by(0.0).live_width(&s.spacer_w))
            .child(card)
    }
    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(
                State { spacer_w: Live::new(0.0), card_w: Live::new(100.0) },
                view,
                (320.0, 120.0),
                Env::new(true, 1.0),
            );
            rt.set_paint_keep_copies(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let (mut off, mut on) = (mk(false), mk(true));
    assert_eq!(rigid_entries(&on), 0);

    // No Scroll exists anywhere: RigidTranslate must survive alone while sliding.
    for w in [24.0f32, 58.3, 96.7] {
        with_spatial_nodes_enabled(false, || {
            off.state.spacer_w.set(w);
            off.frame(1.0 / 60.0);
        });
        with_spatial_nodes_enabled(true, || {
            on.state.spacer_w.set(w);
            on.frame(1.0 / 60.0);
        });
        assert_eq!(rigid_entries(&on), 1, "standalone RigidTranslate must survive at w={w}");
        assert_pixels_eq(&render_cpu(&on, 320, 120), &render_cpu(&off, 320, 120), 320, "standalone");
    }

    // Actual width resize immediately evicts RigidTranslate.
    with_spatial_nodes_enabled(false, || {
        off.state.card_w.set(140.0);
        off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        on.state.card_w.set(140.0);
        on.frame(1.0 / 60.0);
    });
    assert_eq!(rigid_entries(&on), 0, "width resize must evict RigidTranslate");
    assert!(on.core().paint.spatial.rigid.promoted.is_empty());
    assert_pixels_eq(&render_cpu(&on, 320, 120), &render_cpu(&off, 320, 120), 320, "resized");

    // Re-promote, then verify TTL expiry drops RigidTranslate cleanly.
    with_spatial_nodes_enabled(true, || {
        on.state.spacer_w.set(120.0);
        on.frame(1.0 / 60.0);
        assert_eq!(rigid_entries(&on), 1);
        for _ in 0..=RIGID_PROMOTE_TTL {
            let _ = on.build();
        }
        assert_eq!(rigid_entries(&on), 0, "TTL expiry must drop RigidTranslate");
        assert!(on.core().paint.spatial.rigid.promoted.is_empty());

        // Re-promote, then verify `rest(true)` releases all rigid heap capacity to 0 B.
        on.state.spacer_w.set(140.0);
        on.frame(1.0 / 60.0);
        assert_eq!(rigid_entries(&on), 1);
        on.core_mut().paint.spatial.rest(true);
        assert_eq!(on.core().paint.spatial.rigid.heap_bytes(), 0);
        let _ = on.build();
        assert_eq!(rigid_entries(&on), 0);
    });
}

#[test]
fn rigid_translate_damage_and_scroll_blit_exclusion() {
    fn view(w: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let rows = (0..20).map(|i| {
            el().key(format!("r{i}")).size(160.0, 20.0).shrink_by(0.0).fill(palette(i))
        });
        let left = col()
            .key("vp")
            .size(160.0, 160.0)
            .shrink_by(0.0)
            .scroll(ScrollSpec::default())
            .children(rows);
        let card = col()
            .key("card")
            .size(48.0, 48.0)
            .shrink_by(0.0)
            .fill(rgb(0.85, 0.35, 0.25))
            .paint_contained_self()
            .child(el().size(24.0, 24.0).fill(rgb(0.95, 0.90, 0.40)));
        let right = row()
            .size(160.0, 160.0)
            .shrink_by(0.0)
            .child(el().w(16.0).h_full().shrink_by(0.0).live_width(w))
            .child(card);
        row().size(320.0, 160.0).fill(rgb(0.05, 0.06, 0.08)).child(left).child(right)
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(Live::new(16.0), view, (320.0, 160.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);

        // Promote `card`.
        rt.state.set(32.0);
        rt.frame(1.0 / 60.0);
        let (card_sid, card_kind, _) = entry_sid_of(&rt, "card").expect("card scope");
        assert_eq!(card_kind, SpatialKind::RigidTranslate);

        // Move `card` again: full-build damage emits tight rects and no ScrollBlit.
        let mut retained = render_cpu(&rt, 320, 160);
        rt.state.set(48.0);
        rt.frame(1.0 / 60.0);
        let hints = *rt.damage_hints().expect("damage hints");
        assert!(hints.full_reason.is_none(), "unexpected full damage: {:?}", hints.full_reason);
        assert!(hints.scroll_blit.is_none(), "RigidTranslate must not trigger ScrollBlit");
        let area: u64 =
            hints.dirty_rects().iter().map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1])).sum();
        assert!(area < 320 * 160 / 2, "expected tight dirty rects, got area={area}");
        let fresh = render_cpu(&rt, 320, 160);
        apply_hints(&mut retained, &fresh, 320, &hints);
        assert_pixels_eq(&retained, &fresh, 320, "rigid move damage");

        // Directly verify `emit_pure_scroll_damage` excludes a RigidTranslate-only offset delta
        // from ScrollBlit and emits tight bounds.
        let mut prev_nodes = rt.core().paint.spatial.nodes.clone();
        prev_nodes[usize::from(card_sid)].offset[0] -= 8.0;
        let inst_stamp = rt.core().instances_digest_key();
        let (ps_hints, _) = emit_pure_scroll_damage(
            &prev_nodes,
            &rt.core().paint.spatial,
            inst_stamp,
            rt.core().paint.drawn_gen(),
            [0.0, 0.0, 320.0, 160.0],
        );
        assert!(ps_hints.full_reason.is_none());
        assert!(ps_hints.scroll_blit.is_none(), "RigidTranslate-only move must not emit ScrollBlit");
        let ps_area: u64 = ps_hints
            .dirty_rects()
            .iter()
            .map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1]))
            .sum();
        assert!(ps_area < 320 * 160 / 4, "expected tight pure-scroll rigid damage, got {ps_area}");

        // Pure scroll works while `card` is stationary, and rejects when `card` changes.
        let hits0 = rt.core().paint.spatial.fast_scroll_hits;
        set_scroll(&mut rt, "vp", 12.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1);
        let fresh_scroll = render_cpu(&rt, 320, 160);
        let scroll_hints = *rt.damage_hints().expect("scroll hints");
        if scroll_hints.full_reason.is_none() {
            apply_hints(&mut retained, &fresh_scroll, 320, &scroll_hints);
            assert_pixels_eq(&retained, &fresh_scroll, 320, "pure scroll beside RigidTranslate");
        }

        let card_id = node_id_of(&rt, "card");
        set_scroll(&mut rt, "vp", 20.0);
        rt.core_mut().scene_land_frame(card_id, rune_motion::Rect::new(220.0, 0.0, 48.0, 48.0));
        rt.core_mut().scene.present();
        assert!(!rt.core_mut().try_spatial_pure_scroll(1.0));
    });
}

#[test]
fn rigid_translate_comoving_scroll_blit_and_offscreen_safety() {
    fn view(w: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let rows = (0..12).map(|i| {
            row()
                .key(format!("r{i}"))
                .w_full()
                .max_w(120.0)
                .h(24.0)
                .shrink_by(0.0)
                .fill(palette(i))
                .child(el().size(40.0, 12.0).fill(rgb(0.92, 0.94, 0.98)))
        });
        let vp = col()
            .key("vp")
            .grow(1.0)
            .min_w(0.0)
            .h_full()
            .fill(rgb(0.05, 0.06, 0.08))
            .scroll(ScrollSpec::default())
            .child(col().w_full().center().children(rows));
        let side = el().w(0.0).min_w(0.0).h_full().shrink_by(0.0).live_width(w);
        row().size(240.0, 120.0).fill(rgb(0.05, 0.06, 0.08)).child(vp).child(side)
    }

    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(Live::new(0.0), view, (240.0, 120.0), Env::new(true, 1.0));
            rt.core_mut().reduced_motion = true;
            rt.set_paint_keep_copies(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let (mut off, mut on) = (mk(false), mk(true));
    for w in [20.0f32, 40.0] {
        with_spatial_nodes_enabled(false, || { off.state.set(w); off.frame(1.0 / 60.0); });
        with_spatial_nodes_enabled(true, || { on.state.set(w); on.frame(1.0 / 60.0); });
        assert_pixels_eq(&render_cpu(&on, 240, 120), &render_cpu(&off, 240, 120), 240, "comoving shift");
    }
    let (vp_sid, vp_kind, _) = entry_sid_of(&on, "vp").expect("vp scroll");
    assert_eq!(vp_kind, SpatialKind::Scroll);
    assert_eq!(entry_sid_of(&on, "r0").map(|(_, k, p)| (k, p)), Some((SpatialKind::RigidTranslate, vp_sid)));

    // Scrolling `vp` shifts `vp` and its promoted `RigidTranslate` children identically: preserve ScrollBlit.
    let mut retained = render_cpu(&on, 240, 120);
    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    with_spatial_nodes_enabled(false, || { set_scroll(&mut off, "vp", 16.0); off.frame(1.0 / 60.0); });
    with_spatial_nodes_enabled(true, || { set_scroll(&mut on, "vp", 16.0); on.frame(1.0 / 60.0); });
    assert_eq!(on.core().paint.spatial.fast_scroll_hits, hits0 + 1);
    let hints = *on.damage_hints().expect("scroll hints");
    assert!(hints.full_reason.is_none(), "unexpected full damage: {:?}", hints.full_reason);
    let blit = hints.scroll_blit.expect("co-moving RigidTranslate children must preserve ScrollBlit");
    assert_eq!(blit.delta, [0, -16]);
    let fresh = render_cpu(&on, 240, 120);
    apply_hints(&mut retained, &fresh, 240, &hints);
    assert_pixels_eq(&retained, &fresh, 240, "comoving scroll blit");
    assert_pixels_eq(&fresh, &render_cpu(&off, 240, 120), 240, "comoving scroll parity");
}

#[test]
fn growth_stack_settled_at_nonpow2_leaves_row_dy_empty_and_opens_spatial_scroll() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let rows = (0..10).map(|i| {
            el().key(format!("g{i}")).size(200.0, 56.0).shrink_by(0.0).fill(palette(i))
        });
        col()
            .key("vp")
            .size(400.0, 200.0)
            .scroll(ScrollSpec::default())
            .child(col().w_full().growth(GrowthSpec::default()).gap(8.0).children(rows))
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 1.0520834));
        rt.frame(0.0);
        for _ in 0..120 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
        assert!(rt.core().paint.row_dy.is_empty(), "settled growth stack must leave row_dy empty");
        assert!(!rt.core().motion.growth_active(), "growth stack must be settled");
        // Settling clears `growth_active` on an idle frame without forcing a repaint; the next
        // scroll runs `build()` and promotes `vp` into `SpatialKind::Scroll`.
        set_scroll(&mut rt, "vp", 4.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.row_dy.is_empty());
        assert_eq!(entry_sid_of(&rt, "vp").map(|(_, k, _)| k), Some(SpatialKind::Scroll));
    });
}

#[test]
fn rigid_reconcile_moving_active_parent_and_scratch_rest_cleanup() {
    struct State { w: Live<f32>, dim: Live<f32> }
    fn view(st: &State, _: &mut Cx<State>) -> El {
        let rows = (0..6).map(|i| {
            let mut child = el().size(40.0, 12.0).fill(rgb(0.92, 0.94, 0.98));
            if i == 0 {
                child = child.live_opacity(st.dim.smooth(Spring::new(0.2, 0.0)));
            }
            row().key(format!("r{i}")).w_full().max_w(120.0).h(20.0).shrink_by(0.0).fill(palette(i)).child(child)
        });
        let vp = col().key("vp").grow(1.0).min_w(0.0).h_full().fill(rgb(0.05, 0.06, 0.08))
            .scroll(ScrollSpec::default()).child(col().w_full().center().children(rows));
        let side = el().w(0.0).min_w(0.0).h_full().shrink_by(0.0).live_width(st.w.smooth(Spring::new(0.2, 0.0)));
        row().size(240.0, 120.0).fill(rgb(0.05, 0.06, 0.08)).child(vp).child(side)
    }
    let mk = |en: bool| {
        with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(State { w: Live::new(0.0), dim: Live::new(1.0) }, view, (240.0, 120.0), Env::new(true, 1.25));
            rt.set_paint_keep_copies(true);
            rt.frame(0.0);
            rt
        })
    };
    let (mut off, mut on) = (mk(false), mk(true));
    for step in 0..4 {
        with_spatial_nodes_enabled(false, || { if step == 0 { off.state.w.set(48.0); off.state.dim.set(0.5); } off.frame(1.0 / 60.0); });
        with_spatial_nodes_enabled(true, || { if step == 0 { on.state.w.set(48.0); on.state.dim.set(0.5); } on.frame(1.0 / 60.0); });
        assert_pixels_eq(&render_cpu(&on, 300, 150), &render_cpu(&off, 300, 150), 300, &format!("rigid-step-{step}"));
    }
    let sp = &mut on.core_mut().paint.spatial;
    assert!(sp.rigid.from_scene_scratch.is_empty());
    sp.rigid.from_scene_scratch.reserve(32);
    let with_scratch = sp.heap_bytes();
    assert!(with_scratch >= 32 * core::mem::size_of::<u32>());
    sp.rigid.rest(true);
    assert_eq!(sp.rigid.from_scene_scratch.capacity(), 0);
    assert!(sp.heap_bytes() < with_scratch);
}

#[test]
fn sliding_pane_keeps_rigid_scope_after_slot_scattering_edits() {
    struct State {
        w: Live<f32>,
        rows: Vec<usize>,
        note: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = s.rows.iter().map(|&i| {
            el().key(format!("r{i}"))
                .size(176.0, 16.0)
                .shrink_by(0.0)
                .fill(palette(i))
                .child(el().absolute(4.0 + i as f32, 4.0).size(20.0, 8.0).fill(rgb(1.0, 1.0, 1.0)))
        });
        let pane = col().key("pane").size(200.0, 200.0).shrink_by(0.0).fill(rgb(0.12, 0.14, 0.18)).children(rows);
        let region = el().key("region").w(40.0).min_w(0.0).h_full().shrink_by(0.0).live_width(&s.w).clip_soft(0.0).motion_snaps().child(pane);
        let note = s.note.then(|| {
            el().key("note").absolute(4.0, 4.0).size(30.0, 10.0).fill(rgb(1.0, 0.4, 0.4))
                .child(el().size(5.0, 5.0).fill(rgb(1.0, 1.0, 1.0)))
        });
        row().size(400.0, 200.0).fill(rgb(0.05, 0.06, 0.08))
            .child(el().key("main").grow(1.0).min_w(0.0).h_full().fill(rgb(0.08, 0.09, 0.12)).children(note))
            .child(region)
    }
    let mk = |en: bool| with_spatial_nodes_enabled(en, || {
        let mut rt = Runtime::new(State { w: Live::new(40.0), rows: (0..6).collect(), note: false }, view, (400.0, 200.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    type Edit = fn(&mut State);
    let cases: [(&str, &[Edit]); 7] = [
        ("none", &[]),
        ("add_last", &[|s| s.rows.push(6)]),
        ("add_first", &[|s| s.rows.insert(0, 7)]),
        ("remove", &[|s| { s.rows.remove(3); }]),
        ("swap", &[|s| s.rows.swap(1, 4)]),
        ("elsewhere", &[|s| s.note = true]),
        ("elsewhere_removed", &[|s| s.note = true, |s| s.note = false]),
    ];
    for (name, edits) in cases {
        let (mut off, mut on) = (mk(false), mk(true));
        for (en, rt) in [(false, &mut off), (true, &mut on)] {
            with_spatial_nodes_enabled(en, || {
                for edit in edits {
                    rt.update(|s, tx| { tx.instant(); edit(s); });
                }
                for _ in 0..130 {
                    rt.frame(1.0 / 60.0);
                }
            });
        }
        let mut open = 0usize;
        for w in [87.3_f32, 131.7, 164.6, 189.2, 200.0, 171.1] {
            for (en, rt) in [(false, &mut off), (true, &mut on)] {
                with_spatial_nodes_enabled(en, || {
                    rt.state.w.set(w);
                    rt.frame(1.0 / 60.0);
                });
            }
            open += on.core().paint.spatial.entries.iter().filter(|e| e.kind == SpatialKind::RigidTranslate).count();
            assert_pixels_eq(&render_cpu(&on, 400, 200), &render_cpu(&off, 400, 200), 400, &format!("{name} w={w}"));
        }
        assert!(open >= 5, "pane lost its RigidTranslate scope after {name}: open {open}/6");
    }
}
#[test]
fn live_offset_subtree_opens_rigid_scope_with_cpu_parity() {
    struct State {
        off: Live<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..6).map(|i| {
            el().key(format!("r{i}"))
                .size(180.0, 18.0)
                .shrink_by(0.0)
                .fill(palette(i))
                .child(el().absolute(6.0 + i as f32, 4.0).size(24.0, 10.0).fill(rgb(1.0, 1.0, 1.0)))
        });
        let list = col().key("list").size(180.0, 108.0).live_offset(&s.off).children(rows);
        el().size(240.0, 160.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().absolute(20.0, 20.0).size(200.0, 120.0).clip_y().child(list))
    }
    for scale in [1.0_f32, 2.0] {
        let (pw, ph) = ((240.0 * scale) as u32, (160.0 * scale) as u32);
        let mk = |en: bool| with_spatial_nodes_enabled(en, || {
            let mut rt = Runtime::new(State { off: Live::new([0.0, 0.0]) }, view, (240.0, 160.0), Env::new(true, scale));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        });
        let (mut off, mut on) = (mk(false), mk(true));
        let mut opened = 0usize;
        for pos in [[0.0, -7.3], [3.2, -19.8], [3.2, -31.5], [-2.4, -12.1], [0.0, 0.0]] {
            for (en, rt) in [(false, &mut off), (true, &mut on)] {
                with_spatial_nodes_enabled(en, || {
                    rt.state.off.set(pos);
                    rt.frame(1.0 / 60.0);
                });
            }
            if entry_sid_of(&on, "list").is_some_and(|(_, k, _)| k == SpatialKind::RigidTranslate) {
                opened += 1;
            }
            assert_pixels_eq(&render_cpu(&on, pw, ph), &render_cpu(&off, pw, ph), pw, &format!("s={scale} pos={pos:?}"));
        }
        assert!(opened >= 4, "expected live_offset list to open RigidTranslate at scale {scale}, got {opened}/5");
    }
}

#[test]
fn live_offset_spring_glides_with_outline_and_stays_closed_for_atlas_text() {
    struct State {
        off: Live<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let rows = (0..5).map(|i| {
            el().key(format!("r{i}")).size(200.0, 20.0).child(crate::text(format!("row {i} harbor")))
        });
        let list = col().key("list").size(200.0, 100.0).live_offset(s.off.smooth(Spring::new(0.4, 0.0))).children(rows);
        el().size(240.0, 140.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().absolute(10.0, 10.0).size(220.0, 120.0).clip_y().child(list))
    }
    with_spatial_nodes_enabled(true, || {
        // Outline-gliding mode (`WindfoilChromium`) promotes with fractional `outline_glide`.
        let mut rt = Runtime::new(State { off: Live::new([0.0, 0.0]) }, view, (240.0, 140.0), Env::new(true, 2.0));
        rt.set_font_smoothing(crate::FontSmoothing::WindfoilChromium);
        rt.frame(0.0);
        rt.state.off.set([0.0, -40.0]);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sid, kind, _) = entry_sid_of(&rt, "list").expect("outline-gliding live_offset opens scope");
        assert_eq!(kind, SpatialKind::RigidTranslate);
        let e = rt.core().paint.spatial.entries[usize::from(sid)];
        assert!(e.outline_glide && e.snap_int == [false, false]);

        // Atlas-mask mode (`FontSmoothing::On`) promotes with whole-pixel snapping (matching scroll)
        // so glyphs keep their exact rasterized phase and stay eligible for off-thread stall redraw.
        let mut atlas = Runtime::new(State { off: Live::new([0.0, 0.0]) }, view, (240.0, 140.0), Env::new(true, 2.0));
        atlas.set_font_smoothing(crate::FontSmoothing::On);
        atlas.frame(0.0);
        atlas.state.off.set([0.0, -40.0]);
        atlas.frame(1.0 / 60.0);
        atlas.frame(1.0 / 60.0);
        let (asid, akind, _) = entry_sid_of(&atlas, "list").expect("atlas-mask gliding live_offset opens snapped scope");
        assert_eq!(akind, SpatialKind::RigidTranslate);
        let ae = atlas.core().paint.spatial.entries[usize::from(asid)];
        assert!(!ae.outline_glide && ae.snap_int == [true, true]);
    });
}

#[test]
fn live_offset_spring_text_free_card_opens_rigid_scope_under_atlas_smoothing() {
    struct State {
        off: Live<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        el().size(400.0, 200.0).fill(rgb(0.0, 0.0, 0.0)).child(
            el().absolute(0.0, 60.0)
                .key("card")
                .size(72.0, 48.0)
                .fill(rgb(0.3, 0.7, 0.6))
                .live_offset(s.off.smooth(Spring::new(0.65, 0.0))),
        )
    }
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(State { off: Live::new([0.0, 0.0]) }, view, (400.0, 200.0), Env::new(true, 2.0));
        rt.set_font_smoothing(crate::FontSmoothing::On);
        rt.frame(0.0);
        rt.state.off.set([300.0, 0.0]);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        let (sid, kind, _) = entry_sid_of(&rt, "card").expect("text-free gliding card opens scope");
        assert_eq!(kind, SpatialKind::RigidTranslate);
        let e = rt.core().paint.spatial.entries[usize::from(sid)];
        assert!(!e.outline_glide && e.snap_int == [false, false]);
    });
}

#[test]
fn rigid_translate_glyph_panel_matches_fresh_draw_across_live_resize() {
    static TRI: crate::Icon = crate::Icon {
        name: "rigid_translate_glyph_tri",
        view: 16.0,
        body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
    };
    struct State {
        w: Live<f32>,
        self_origin: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let card = col()
            .key("card")
            .size(160.0, 64.0)
            .shrink_by(0.0)
            .child(crate::text("Calm water").key("words").color(Color::WHITE))
            .child(col().w_full().center().child(crate::text("Centered label").color(Color::WHITE)))
            .child(crate::icon(&TRI, 13.0).color(Color::WHITE))
            .child(el().size(40.0, 10.0).fill(rgb(0.92, 0.94, 0.98)));
        let card = if s.self_origin { card.paint_contained_self() } else { card };
        let pane = col().key("pane").grow(1.0).min_w(0.0).h_full().center().child(card);
        row()
            .size(360.0, 80.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().key("side").w(40.0).h_full().shrink_by(0.0).live_width(&s.w))
            .child(pane)
    }
    let mk = |scale: f32, w: f32, self_origin: bool, copies: bool| {
        with_spatial_nodes_enabled(true, || {
            let mut rt = Runtime::new(State { w: Live::new(w), self_origin }, view, (360.0, 80.0), Env::new(true, scale));
            rt.set_paint_keep_copies(copies);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    // `card.x` shifts by `dw / 2`; `dw = 8.0` is a whole device pixel at 1.0, 1.25, 1.5, and 2.0.
    let widths = [48.0_f32, 56.0, 57.0, 58.3, 61.7, 68.0, 76.0, 84.0, 83.0, 71.2, 40.0];
    for self_origin in [false, true] {
        for scale in [1.0_f32, 1.25, 1.5, 2.0] {
            let (pw, ph) = ((360.0 * scale) as u32, (80.0 * scale) as u32);
            let mut live = mk(scale, 40.0, self_origin, true);
            let mut dbg = mk(scale, 40.0, self_origin, false);
            let mut translated = 0usize;
            for w in widths {
                for rt in [&mut live, &mut dbg] {
                    with_spatial_nodes_enabled(true, || {
                        rt.state.w.set(w);
                        rt.frame(1.0 / 60.0);
                    });
                }
                if live.core().paint.spatial.rigid.scopes.iter().any(|rs| rs.delta_px != [0.0, 0.0]) {
                    translated += 1;
                }
                let label = format!("self_origin={self_origin} scale={scale} w={w}");
                assert_eq!(dbg.core().paint.keep_check_mismatches(), 0, "keep_check {label}");
                assert_pixels_eq(&render_cpu(&live, pw, ph), &render_cpu(&mk(scale, w, self_origin, true), pw, ph), pw, &label);
            }
            assert!(translated > 0, "whole-pixel moves must still slide via RigidTranslate (self_origin={self_origin} scale={scale})");
        }
    }
}

#[test]
fn rigid_translate_glyph_panel_matches_fresh_draw_after_slowing_to_rest() {
    fn view(w: &Live<f32>, _: &mut Cx<Live<f32>>) -> El {
        let card = col()
            .key("card")
            .size(160.0, 48.0)
            .shrink_by(0.0)
            .child(crate::text("Settled sidebar text").color(Color::WHITE))
            .child(el().size(32.0, 10.0).fill(rgb(0.85, 0.90, 0.95)));
        row()
            .size(360.0, 64.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(el().key("side").w(40.0).h_full().shrink_by(0.0).live_width(w))
            .child(col().grow(1.0).min_w(0.0).h_full().center().child(card))
    }
    let mk = |scale: f32, w: f32| {
        with_spatial_nodes_enabled(true, || {
            let mut rt = Runtime::new(Live::new(w), view, (360.0, 64.0), Env::new(true, scale));
            rt.set_paint_keep_copies(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    // Whole-pixel drag decelerating through sub-pixel and sub-1/64 px steps into quiet rest.
    let steps = [48.0_f32, 56.0, 56.5, 56.75, 56.875, 56.92, 56.95, 56.97, 56.98, 56.98, 56.98, 56.98];
    for scale in [1.0_f32, 1.25, 1.5, 2.0] {
        let (pw, ph) = ((360.0 * scale) as u32, (64.0 * scale) as u32);
        let mut live = mk(scale, 40.0);
        for (idx, w) in steps.into_iter().enumerate() {
            with_spatial_nodes_enabled(true, || {
                live.state.set(w);
                live.frame(1.0 / 60.0);
            });
            let label = format!("settle scale={scale} step={idx} w={w}");
            assert_pixels_eq(&render_cpu(&live, pw, ph), &render_cpu(&mk(scale, w), pw, ph), pw, &label);
        }
    }
}

#[test]
fn resting_offsets_do_not_set_offset_motion_during_unrelated_animation() {
    struct State {
        moved: bool,
        alpha: Live<f32>,
        off: Live<[f32; 2]>,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let aside = el()
            .key("aside")
            .size(8.0, 8.0)
            .fill(Color::WHITE)
            .offset(if s.moved { 3.0 } else { 0.0 }, 0.0)
            .offset_motion(Spring::new(0.08, 0.0));
        let dot = el()
            .key("dot")
            .size(8.0, 8.0)
            .fill(Color::WHITE)
            .opacity(if s.moved { 1.0 } else { 0.1 })
            .opacity_motion(Spring::new(60.0, 0.0));
        let live = el().key("live").size(8.0, 8.0).fill(Color::WHITE).live_opacity(&s.alpha);
        let rows = (0..5).map(|i| el().key(format!("r{i}")).size(120.0, 12.0).fill(palette(i)));
        let list = col().key("list").size(120.0, 60.0).live_offset(&s.off).children(rows);
        col().size(200.0, 160.0).fill(rgb(0.05, 0.06, 0.08)).child(aside).child(dot).child(live).child(list)
    }
    with_spatial_nodes_enabled(true, || {
        let init = State { moved: false, alpha: Live::new(0.5), off: Live::new([0.0, 0.0]) };
        let mut rt = Runtime::new(init, view, (200.0, 160.0), Env::new(true, 1.0));
        rt.frame(0.0);
        assert!(!rt.core().paint.spatial.rigid.offset_motion);

        rt.update(|s, tx| {
            s.moved = true;
            tx.animated();
        });
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.rigid.offset_motion, "active offset spring sets offset_motion");

        // Let the short offset spring settle and any promoted scope's TTL expire while opacity keeps running.
        for step in 0..(usize::from(RIGID_PROMOTE_TTL) + 40) {
            rt.state.alpha.set(if step % 2 == 0 { 0.3 } else { 0.7 });
            rt.frame(1.0 / 60.0);
        }
        assert!(rt.core().scene.store().has_prop_bucket(rune_motion::prop::OFFSET.id));
        assert!(rt.animating(), "unrelated opacity spring should still be running");
        assert!(!rt.core().paint.spatial.rigid.offset_motion, "resting offset must not keep offset_motion set");
        assert!(!rt.core().paint.spatial.needs_promoted_scope_check(), "no per-node promoted-scope check at rest");

        // A subsequent direct live_offset change re-enables offset_motion and promotes the list.
        rt.state.off.set([0.0, -12.0]);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.rigid.offset_motion);
        assert!(entry_sid_of(&rt, "list").is_some_and(|(_, k, _)| k == SpatialKind::RigidTranslate));

        // Next frame with only live_opacity changing clears offset_motion while keeping the promoted scope.
        rt.state.alpha.set(0.4);
        rt.frame(1.0 / 60.0);
        assert!(!rt.core().paint.spatial.rigid.offset_motion);
        assert!(entry_sid_of(&rt, "list").is_some_and(|(_, k, _)| k == SpatialKind::RigidTranslate));
    });
}
