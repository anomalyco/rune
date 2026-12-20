//! Unit and CPU pixel-parity tests for lazy `SpatialKind::LiveRect` promotion, waiting-opacity
//! plateau absorption, hidden-ancestor absorption + `PaintKeep` invalidation, `ScrollBlit` damage
//! soundness, and rollback on `flatten_within_populated` failure (EG1-PR7E).

#![forbid(unsafe_code)]

use std::time::Duration;

use rune_runtime::runtime::hooks::paint::{
    idle_paint_state_ready, idle_paint_state_ready_ignoring_moved,
};
use rune_runtime::runtime::paint::spatial::with_spatial_nodes_enabled;
use crate::runtime::paint_ext::PaintBuildSpatialScopeCoreExt;

use super::cpu_boot::{self, Scene, Target};
use crate::{Anim, Color, Cx, El, Env, Live, Runtime, ScrollSpec, col, el};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn palette(i: usize) -> Color {
    let k = (i % 7) as f32;
    rgb(0.18 + 0.10 * k, 0.80 - 0.09 * k, 0.28 + 0.08 * ((i % 5) as f32))
}

#[derive(Clone)]
struct BarState {
    slot: Live<[f32; 4]>,
    op: Live<f32>,
    pulsed: bool,
    with_scroll: bool,
    scroll_key: &'static str,
    clickable_thumb: bool,
    rows: usize,
}

impl BarState {
    fn new(slot: [f32; 4], op: f32, pulsed: bool, with_scroll: bool) -> Self {
        Self {
            slot: Live::new(slot),
            op: Live::new(op),
            pulsed,
            with_scroll,
            scroll_key: "vp",
            clickable_thumb: false,
            rows: 40,
        }
    }
}

fn bar_view(s: &BarState, _: &mut Cx<BarState>) -> El {
    let mut thumb = el()
        .key("thumb")
        .absolute(2.0, 0.0)
        .size(4.0, 30.0)
        .fill(rgb(0.92, 0.94, 0.98));
    if s.clickable_thumb {
        thumb = thumb.on_drag_any(|_, _| {});
    }
    let slot = el()
        .key("thumb-slot")
        .absolute(0.0, 0.0)
        .live_rect(&s.slot)
        .child(thumb);
    let track = el()
        .key("track")
        .absolute(0.0, 0.0)
        .size(160.0, 100.0)
        .child(slot);
    let track = if s.pulsed {
        track.live_opacity(s.op.smooth_with(Anim::INSTANT).rest_with(Anim::INSTANT))
    } else {
        track.live_opacity(&s.op)
    };
    let mut root = col().size(160.0, 100.0).fill(rgb(0.05, 0.06, 0.08));
    if s.with_scroll {
        let vp = col()
            .key(s.scroll_key)
            .size(160.0, 100.0)
            .scroll(ScrollSpec::default())
            .children((0..s.rows).map(|i| {
                el().key(format!("r{i}")).size(160.0, 20.0).shrink_by(0.0).fill(palette(i))
            }));
        root = root.child(vp);
    }
    root.child(track)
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

fn set_scroll<S: 'static>(rt: &mut Runtime<S>, key: &str, y: f64) {
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("scroll node")
        .id;
    rt.core_mut().scroll.scrolls.get_mut(&id).expect("scroll state").offset = y;
}

fn node_id_of<S: 'static>(rt: &Runtime<S>, key: &str) -> rune_motion::NodeId {
    rt.core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .expect("node")
        .id
}

fn live_rect_entries<S: 'static>(rt: &Runtime<S>) -> usize {
    rt.core().paint.spatial.entries.iter().skip(1).filter(|e| e.is_live_rect()).count()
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

fn apply_hints(
    retained: &mut [u8],
    fresh: &[u8],
    w: u32,
    hints: &rune_runtime::runtime::paint::damage_emit::FrameDamageHints,
) {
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

#[test]
fn live_rect_lazy_promotion_and_pixel_parity_1x_and_150x() {
    for scale in [1.0f32, 1.5f32] {
        let (pw, ph) = ((160.0 * scale) as u32, (100.0 * scale) as u32);
        let init = [150.0, 4.0, 8.0, 30.0];
        let mut off = with_spatial_nodes_enabled(false, || {
            let mut rt = Runtime::new(BarState::new(init, 1.0, false, true), bar_view, (160.0, 100.0), Env::new(true, scale));
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        });
        let mut on = with_spatial_nodes_enabled(true, || {
            let mut rt = Runtime::new(BarState::new(init, 1.0, false, true), bar_view, (160.0, 100.0), Env::new(true, scale));
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        });
        assert_eq!(live_rect_entries(&on), 0, "idle mount must allocate 0 LiveRect slots");
        assert!(on.core().paint.spatial.promoted_live_rects.is_empty());

        let mut pure_hits_after_promo = 0u64;
        for step in 1..=10u32 {
            let sy = f64::from(step) * 4.0;
            let ty = 4.0 + (step as f32) * 2.0;
            let hits_before = on.core().paint.spatial.fast_scroll_hits;
            let revs_before: Vec<u64> = on.draw_chunks().iter().map(|c| c.revision).collect();
            with_spatial_nodes_enabled(false, || {
                set_scroll(&mut off, "vp", sy);
                off.state.slot.snap([150.0, ty, 8.0, 30.0]);
                off.frame(1.0 / 60.0);
            });
            with_spatial_nodes_enabled(true, || {
                set_scroll(&mut on, "vp", sy);
                on.state.slot.snap([150.0, ty, 8.0, 30.0]);
                on.frame(1.0 / 60.0);
            });
            if step == 1 {
                assert_eq!(live_rect_entries(&on), 1, "scale={scale}: frame 1 must promote thumb-slot");
            } else if on.core().paint.spatial.fast_scroll_hits > hits_before {
                pure_hits_after_promo += 1;
                let revs_after: Vec<u64> = on.draw_chunks().iter().map(|c| c.revision).collect();
                assert_eq!(revs_after, revs_before, "scale={scale} step={step}: draw_chunk revisions must hold");
            }
            assert_pixels_eq(&render_cpu(&on, pw, ph), &render_cpu(&off, pw, ph), pw, &format!("scale={scale} step={step}"));
        }
        assert!(pure_hits_after_promo >= 8, "scale={scale}: expected pure scroll hits, got {pure_hits_after_promo}");
    }
}

#[test]
fn hidden_ancestor_absorbs_live_rect_and_invalidates_keep_on_reveal() {
    let init = [150.0, 4.0, 8.0, 30.0];
    let mut off = with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new(BarState::new(init, 0.0, false, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(BarState::new(init, 0.0, false, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    let hits0 = on.core().paint.spatial.fast_scroll_hits;
    for step in 1..=5u32 {
        let sy = f64::from(step) * 8.0;
        let ty = 4.0 + (step as f32) * 8.0;
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "vp", sy);
            off.state.slot.snap([150.0, ty, 8.0, 30.0]);
            off.frame(1.0 / 60.0);
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "vp", sy);
            on.state.slot.snap([150.0, ty, 8.0, 30.0]);
            on.frame(1.0 / 60.0);
        });
        assert_eq!(live_rect_entries(&on), 0, "hidden bar must stay at 0 LiveRect slots");
        assert!(on.core().paint.spatial.promoted_live_rects.is_empty());
        assert_pixels_eq(&render_cpu(&on, 160, 100), &render_cpu(&off, 160, 100), 160, "hidden");
    }
    assert_eq!(on.core().paint.spatial.fast_scroll_hits, hits0 + 5, "hidden ticks must be absorbed on frame 1");

    // Reveal track: PaintKeep must not reuse the stale y=4 thumb position.
    let full0 = on.core().paint.spatial.full_builds;
    with_spatial_nodes_enabled(false, || {
        off.state.op.snap(1.0);
        off.frame(1.0 / 60.0);
    });
    with_spatial_nodes_enabled(true, || {
        on.state.op.snap(1.0);
        on.frame(1.0 / 60.0);
    });
    assert!(on.core().paint.spatial.full_builds > full0, "reveal must exit pure scroll");
    assert_pixels_eq(&render_cpu(&on, 160, 100), &render_cpu(&off, 160, 100), 160, "revealed after hidden move");
}

#[test]
fn waiting_opacity_pulse_plateau_absorbed_and_exits_on_expiry() {
    let init = [150.0, 4.0, 8.0, 30.0];
    let mut off = with_spatial_nodes_enabled(false, || {
        let mut rt = Runtime::new(BarState::new(init, 0.0, true, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.state.op.pulse(1.0, 0.0, Duration::from_millis(800));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    let mut on = with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(BarState::new(init, 0.0, true, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.state.op.pulse(1.0, 0.0, Duration::from_millis(800));
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt
    });
    assert!(on.core().scene.store().running(), "waiting pulse track must be running");
    assert!(on.core().scene.store().waiting_until().is_some(), "pulse must sit in Mode::Waiting");

    let mut plateau_hits = 0u64;
    for step in 1..=8u32 {
        let sy = f64::from(step) * 4.0;
        let ty = 4.0 + (step as f32) * 3.0;
        let hb = on.core().paint.spatial.fast_scroll_hits;
        with_spatial_nodes_enabled(false, || {
            set_scroll(&mut off, "vp", sy);
            off.state.slot.snap([150.0, ty, 8.0, 30.0]);
            off.state.op.pulse(1.0, 0.0, Duration::from_millis(800));
            off.frame(1.0 / 60.0);
        });
        with_spatial_nodes_enabled(true, || {
            set_scroll(&mut on, "vp", sy);
            on.state.slot.snap([150.0, ty, 8.0, 30.0]);
            on.state.op.pulse(1.0, 0.0, Duration::from_millis(800));
            on.frame(1.0 / 60.0);
        });
        if on.core().paint.spatial.fast_scroll_hits > hb {
            plateau_hits += 1;
        }
        assert_pixels_eq(&render_cpu(&on, 160, 100), &render_cpu(&off, 160, 100), 160, "waiting plateau");
    }
    assert!(plateau_hits >= 5, "expected waiting-plateau pure scroll hits, got {plateau_hits}");

    // Advance past 800 ms hold: pulse expires to 0.0 and exits fast path.
    let full0 = on.core().paint.spatial.full_builds;
    with_spatial_nodes_enabled(true, || {
        for _ in 0..70 {
            on.frame(1.0 / 60.0);
        }
    });
    let track_id = node_id_of(&on, "track");
    assert!(on.core().paint.spatial.full_builds > full0);
    assert!(on.core().scene.presented(track_id).unwrap().opacity <= 0.001);
}

#[test]
fn overlay_live_rect_preserves_scroll_blit_and_damage_soundness() {
    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(BarState::new([150.0, 4.0, 8.0, 30.0], 1.0, false, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        // Promote on step 1.
        set_scroll(&mut rt, "vp", 8.0);
        rt.state.slot.snap([150.0, 10.0, 8.0, 30.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(live_rect_entries(&rt), 1);

        let mut retained = render_cpu(&rt, 160, 100);
        let hits0 = rt.core().paint.spatial.fast_scroll_hits;
        set_scroll(&mut rt, "vp", 20.0);
        rt.state.slot.snap([150.0, 24.0, 8.0, 30.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits0 + 1);
        let hints = *rt.damage_hints().expect("damage hints");
        assert!(hints.full_reason.is_none(), "unexpected full damage: {:?}", hints.full_reason);
        assert!(hints.scroll_blit.is_some(), "overlay LiveRect must preserve ScrollBlit");
        let fresh = render_cpu(&rt, 160, 100);
        apply_hints(&mut retained, &fresh, 160, &hints);
        assert_pixels_eq(&retained, &fresh, 160, "scroll blit + overlay LiveRect");

        // LiveRect-only move (moved_scroll == 0) emits tight dirty rects, not full viewport.
        rt.state.slot.snap([150.0, 36.0, 8.0, 30.0]);
        rt.frame(1.0 / 60.0);
        let hints2 = *rt.damage_hints().expect("damage hints 2");
        assert!(hints2.full_reason.is_none());
        let area: u64 = hints2.dirty_rects().iter().map(|r| u64::from(r[2] - r[0]) * u64::from(r[3] - r[1])).sum();
        assert!(area < 160 * 100 / 2, "LiveRect-only move dirtied too much area: {area}");
        let fresh2 = render_cpu(&rt, 160, 100);
        apply_hints(&mut retained, &fresh2, 160, &hints2);
        assert_pixels_eq(&retained, &fresh2, 160, "LiveRect-only tight damage");
    });
}

#[test]
fn live_rect_resize_fail_closed_rollback_and_empty_without_scroll() {
    with_spatial_nodes_enabled(true, || {
        // Without any scroll scope, a standalone live_rect keeps SpatialTree empty.
        let mut solo = Runtime::new(BarState::new([10.0, 10.0, 8.0, 30.0], 1.0, false, false), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        solo.frame(0.0);
        solo.frame(1.0 / 60.0);
        assert!(solo.spatial_nodes().is_empty());
        assert!(solo.core().paint.spatial.entries.is_empty());

        let mut rt = Runtime::new(BarState::new([150.0, 4.0, 8.0, 30.0], 1.0, false, true), bar_view, (160.0, 100.0), Env::new(true, 1.0));
        rt.core_mut().reduced_motion = true;
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        set_scroll(&mut rt, "vp", 8.0);
        rt.state.slot.snap([150.0, 10.0, 8.0, 30.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(live_rect_entries(&rt), 1);

        // Resize fails closed and evicts promotion.
        let full0 = rt.core().paint.spatial.full_builds;
        set_scroll(&mut rt, "vp", 12.0);
        rt.state.slot.snap([150.0, 12.0, 8.0, 44.0]);
        rt.frame(1.0 / 60.0);
        assert!(rt.core().paint.spatial.full_builds > full0);
        assert_eq!(live_rect_entries(&rt), 0, "resize must evict promoted LiveRect");

        // Re-promote, then jump far outside populated_local_rect to trigger rollback.
        set_scroll(&mut rt, "vp", 16.0);
        rt.state.slot.snap([150.0, 16.0, 8.0, 44.0]);
        rt.frame(1.0 / 60.0);
        assert_eq!(live_rect_entries(&rt), 1);

        let slot_id = node_id_of(&rt, "thumb-slot");
        let saved_entries = rt.core().paint.spatial.entries.clone();
        let saved_node_bits: Vec<_> = rt
            .core()
            .paint
            .spatial
            .nodes
            .iter()
            .map(|n| (n.offset.map(f32::to_bits), n.clip.map(f32::to_bits), n.opacity.to_bits(), n.meta, n.fade))
            .collect();
        let saved_delta = rt.core().paint.spatial.live_rects[0].delta_px;
        set_scroll(&mut rt, "vp", 600.0);
        rt.core_mut().scene.land_frame(slot_id, rune_motion::Rect::new(150.0, 28.0, 8.0, 44.0));
        rt.core_mut().scene.present();
        rune_runtime::runtime::hooks::paint::record_moved_slice(&mut rt.core_mut().paint, &[slot_id]);
        assert!(!idle_paint_state_ready(&rt.core().paint));
        assert!(idle_paint_state_ready_ignoring_moved(&rt.core().paint));
        assert!(!rt.core_mut().try_spatial_pure_scroll(1.0), "overscan miss must fail closed");
        assert!(rt.core().paint.spatial.entries == saved_entries, "entries must roll back");
        let after_node_bits: Vec<_> = rt
            .core()
            .paint
            .spatial
            .nodes
            .iter()
            .map(|n| (n.offset.map(f32::to_bits), n.clip.map(f32::to_bits), n.opacity.to_bits(), n.meta, n.fade))
            .collect();
        assert_eq!(after_node_bits, saved_node_bits, "nodes must roll back");
        assert_eq!(rt.core().paint.spatial.live_rects[0].delta_px, saved_delta, "delta_px must roll back");
        assert!(!idle_paint_state_ready(&rt.core().paint), "keep.moved must stay intact after rollback");
        let _ = rt.build();

        // Idle rest drops side vectors and clears pure_scroll_stamp.
        rt.core_mut().paint.spatial.rest(true);
        assert_eq!(rt.core().paint.spatial.live_rects.capacity(), 0);
        assert_eq!(rt.core().paint.spatial.live_children.capacity(), 0);
        assert_eq!(rt.core().paint.spatial.waiting_nodes.capacity(), 0);
        assert!(rt.core().paint.spatial.pure_scroll_stamp.is_none());
    });
}

#[test]
fn clear_spatial_without_scroll_clears_tags_and_hit_runs() {
    let init = [150.0, 4.0, 8.0, 30.0];
    let make = |enabled: bool| {
        with_spatial_nodes_enabled(enabled, || {
            let mut st = BarState::new(init, 1.0, false, true);
            st.clickable_thumb = true;
            let mut rt = Runtime::new(st, bar_view, (160.0, 100.0), Env::new(true, 1.0));
            rt.core_mut().reduced_motion = true;
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt
        })
    };
    let (mut off, mut on) = (make(false), make(true));

    // Promote thumb-slot while "vp" is mounted.
    for (en, rt) in [(false, &mut off), (true, &mut on)] {
        with_spatial_nodes_enabled(en, || {
            set_scroll(rt, "vp", 8.0);
            rt.state.slot.snap([150.0, 10.0, 8.0, 30.0]);
            rt.frame(1.0 / 60.0);
        });
    }
    assert_eq!(live_rect_entries(&on), 1);

    // Unmount "vp" immediately (bypassing default Transition::opacity exit): LiveRect opens alone,
    // then clear_spatial_without_scroll clears all tags and hit runs.
    for (en, rt) in [(false, &mut off), (true, &mut on)] {
        with_spatial_nodes_enabled(en, || {
            rt.update(|st, tx| {
                st.with_scroll = false;
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
        });
    }
    assert!(on.spatial_nodes().is_empty());
    assert!(on.core().paint.spatial.entries.is_empty());
    assert!(on.instances.iter().all(|i| i.spatial_id() == 0), "stale instance spatial_id");
    assert!(on.core().hit.spatial_runs.is_empty());
    assert!(on.core().hit.wheel_spatial_runs.is_empty());
    assert!(on.core().hit.help_spatial_runs.is_empty());
    assert!(on.core().hit.drop_spatial_runs.is_empty());
    assert_pixels_eq(&render_cpu(&on, 160, 100), &render_cpu(&off, 160, 100), 160, "unmounted scroll");

    // Mount an unrelated scrollport immediately (bypassing default Transition::opacity enter layer
    // so vp2 opens at sid=1) and scroll it: thumb must stay stationary at y=10.
    for (en, rt) in [(false, &mut off), (true, &mut on)] {
        with_spatial_nodes_enabled(en, || {
            rt.update(|st, tx| {
                st.with_scroll = true;
                st.scroll_key = "vp2";
                tx.instant();
            });
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            set_scroll(rt, "vp2", 40.0);
            rt.frame(1.0 / 60.0);
        });
    }
    let max_sid = on.core().paint.spatial.entries.len();
    assert!(max_sid >= 2, "vp2 must mount as spatial scrollport, got entries_len={max_sid}");
    assert!(on.instances.iter().all(|i| usize::from(i.spatial_id()) < max_sid));
    assert_pixels_eq(&render_cpu(&on, 160, 100), &render_cpu(&off, 160, 100), 160, "remounted vp2");
}
