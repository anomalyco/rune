//! Regression tests for identity-only `SpatialNode` tables and `El::cache` partial-damage recovery.

#![forbid(unsafe_code)]

use rune_motion::NodeId;
use rune_paint::{NO_CLIP, SpatialNode};
use rune_runtime::runtime::paint::spatial::{
    RIGID_PROMOTE_TTL, SpatialEntry, SpatialRigidState, SpatialTree, with_spatial_nodes_enabled,
};

use super::{Damage, GlyphAtlas, MOST_PCT, Plan};
use crate::window::host::render::prepare::{
    flat_fallback_spatial_nodes, prepare_default_ui_for_upload, spatial_forces_whole_frame,
};
use crate::{Color, Cx, El, Env, Live, Runtime, col, el, row};

const CLEAR: [f32; 4] = [0.05, 0.06, 0.08, 1.0];
const DT: f64 = 1.0 / 60.0;

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn plan_with_prev<S: 'static>(
    damage: &mut Damage,
    prev: Option<&[crate::render::Instance]>,
    rt: &Runtime<S>,
    w: u32,
    h: u32,
    in_place: bool,
) -> Plan {
    let atlas = GlyphAtlas::of(&rt.core().text.atlas);
    damage.plan_with_hints(
        prev,
        &rt.instances,
        (w, h),
        CLEAR,
        1,
        atlas,
        rt.core().fade_stops(),
        in_place,
        false,
        false,
        MOST_PCT,
        rt.damage_hints(),
    )
}

#[test]
fn spatial_node_is_identity_rejects_every_non_identity_field() {
    assert!(SpatialNode::IDENTITY.is_identity());
    assert_eq!(SpatialNode::IDENTITY.clip, NO_CLIP);
    assert!(!SpatialNode { offset: [-0.0, 0.0], ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { offset: [1.0, 0.0], ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { offset: [0.0, -0.5], ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { opacity: 0.99, ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { opacity: f32::NAN, ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { meta: 1, ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { clip: [0.0, 0.0, 100.0, 100.0], ..SpatialNode::IDENTITY }.is_identity());
    assert!(!SpatialNode { fade: [1, 0, 0, 0], ..SpatialNode::IDENTITY }.is_identity());
}

#[test]
fn all_identity_spatial_nodes_with_cached_layer_stay_on_partial_damage() {
    struct State {
        spacer_w: Live<f32>,
        badge_op: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pane = col()
            .key("pane")
            .size(80.0, 60.0)
            .shrink_by(0.0)
            .fill(rgb(0.2, 0.5, 0.8))
            .paint_contained_self()
            .child(el().size(40.0, 20.0).fill(rgb(0.9, 0.9, 0.9)));
        let cached = el()
            .key("cached")
            .size(60.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(0.3, 0.4, 0.5))
            .cache()
            .child(el().size(20.0, 20.0).fill(rgb(0.8, 0.8, 0.2)));
        let badge = el()
            .key("badge")
            .size(20.0, 20.0)
            .shrink_by(0.0)
            .opacity(s.badge_op)
            .fill(rgb(0.9, 0.2, 0.2));
        col()
            .size(320.0, 160.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(
                row()
                    .size(320.0, 80.0)
                    .shrink_by(0.0)
                    .child(el().w(0.0).h_full().shrink_by(0.0).live_width(&s.spacer_w))
                    .child(pane),
            )
            .child(row().size(320.0, 60.0).shrink_by(0.0).child(cached).child(badge))
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(
            State { spacer_w: Live::new(0.0), badge_op: 0.2 },
            view,
            (320.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.set_system_reduced_motion(false);
        rt.set_paint_keep_copies(true);
        rt.core_mut().wall_start = Some(crate::time::now());
        rt.frame(0.0);
        rt.frame(DT);

        // Start the opacity tween first so its track is already recorded, then run one live-width
        // shift to promote `pane` with an all-identity SpatialNode alongside El::cache.
        let tween = rune_motion::Curve::tween(0.4, rune_motion::Easing::LINEAR);
        rt.update(|s, tx| {
            s.badge_op = 0.9;
            tx.motion_curve(tween);
        });
        rt.frame(DT);
        rt.state.spacer_w.set(24.0);
        rt.frame(DT);
        assert!(rt.spatial_nodes().len() > 1, "expected promoted RigidTranslate spatial node");
        assert!(
            !rt.has_non_identity_spatial_nodes(),
            "first promotion frame must hold only IDENTITY nodes",
        );
        assert!(rt.has_layer_effects_in_chunks(), "El::cache must abort draw chunks");
        assert!(rt.damage_hints().is_none());
        assert!(flat_fallback_spatial_nodes(rt.core()).is_empty());
        assert!(!spatial_forces_whole_frame(false, false, false, false));

        let mut damage = Damage::default();
        let _ = plan_with_prev(&mut damage, None, &rt, 320, 160, true);
        let prev_inst = rt.instances.clone();

        // Advance one loop_step while identity-only spatial nodes remain active.
        let mut loop_hits = 0usize;
        let mut last_prev = prev_inst;
        for step in 0..4 {
            let patched = rt
                .core_mut()
                .loop_step(DT)
                .unwrap_or_else(|why| panic!("step {step}: expected loop_step Ok, got Err({why})"));
            assert!(!patched.is_empty());
            assert!(rt.spatial_nodes().len() > 1);
            assert!(!rt.has_non_identity_spatial_nodes());
            assert!(!spatial_forces_whole_frame(false, rt.has_non_identity_spatial_nodes(), false, false));
            let atlas = GlyphAtlas::of(&rt.core().text.atlas);
            assert_eq!(
                damage.can_patch_loop(
                    Some(&last_prev),
                    &rt.instances,
                    &patched,
                    (320, 160),
                    CLEAR,
                    1,
                    atlas,
                    rt.core().fade_stops(),
                ),
                Ok(()),
            );
            let plan = plan_with_prev(&mut damage, Some(&last_prev), &rt, 320, 160, true);
            assert!(matches!(plan, Plan::Part { .. }), "expected Plan::Part on loop_step, got {plan:?}");
            last_prev = rt.instances.clone();
            loop_hits += 1;
        }
        assert!(loop_hits >= 1, "expected at least one loop_step hit");
    });
}

#[test]
fn non_identity_to_identity_transition_forces_one_whole_redraw_then_resumes_partial() {
    // Verify SpatialTree flips `has_non_identity_nodes` across push, flatten, and reset.
    let mut tree = SpatialTree::default();
    tree.begin_pass(false, [0.0, 0.0, 200.0, 200.0], 1, true);
    assert!(!tree.has_non_identity_nodes());
    let mut entry = SpatialEntry::IDENTITY;
    entry.kind = rune_runtime::runtime::paint::spatial::SpatialKind::RigidTranslate;
    let sid = tree.push_entry(entry, 1.0).expect("push identity entry");
    assert_eq!(sid, 1);
    assert!(tree.is_active());
    assert!(!tree.has_non_identity_nodes());

    tree.entries[1] = SpatialEntry { local_clip_px: [0.0, 0.0, 100.0, 100.0], ..SpatialEntry::IDENTITY };
    let _ = tree.flatten(1.0);
    assert!(tree.has_non_identity_nodes());

    tree.entries[1] = entry;
    let _ = tree.flatten(1.0);
    assert!(!tree.has_non_identity_nodes());

    // Gate contract: non-identity -> identity forces one clean whole redraw, then clears to partial.
    assert!(spatial_forces_whole_frame(false, true, false, false));
    assert!(spatial_forces_whole_frame(true, false, true, false));
    assert!(!spatial_forces_whole_frame(false, false, false, false));
    assert!(!spatial_forces_whole_frame(true, true, true, true));

    // Also exercise the real runtime + flat fallback (and headless GPU renderer when available).
    struct State {
        spacer_w: Live<f32>,
        tick: u32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let pane = col()
            .key("pane")
            .size(80.0, 60.0)
            .shrink_by(0.0)
            .fill(rgb(0.2, 0.5, 0.8))
            .paint_contained_self()
            .child(el().size(40.0, 20.0).fill(rgb(0.9, 0.9, 0.9)));
        let cached = el()
            .key("cached")
            .size(60.0, 40.0)
            .shrink_by(0.0)
            .fill(rgb(0.3, 0.4, 0.5))
            .cache()
            .child(el().size(20.0, 20.0).fill(rgb(0.8, 0.8, 0.2)));
        let dot_color = if s.tick % 2 == 0 { rgb(0.9, 0.2, 0.2) } else { rgb(0.2, 0.9, 0.2) };
        col()
            .size(320.0, 160.0)
            .fill(rgb(0.05, 0.06, 0.08))
            .child(
                row()
                    .size(320.0, 80.0)
                    .shrink_by(0.0)
                    .child(el().w(0.0).h_full().shrink_by(0.0).live_width(&s.spacer_w))
                    .child(pane),
            )
            .child(
                row()
                    .size(320.0, 60.0)
                    .shrink_by(0.0)
                    .child(cached)
                    .child(el().key("dot").size(16.0, 16.0).shrink_by(0.0).fill(dot_color)),
            )
    }

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(
            State { spacer_w: Live::new(0.0), tick: 0 },
            view,
            (320.0, 160.0),
            Env::new(true, 1.0),
        );
        rt.core_mut().reduced_motion = true;
        rt.set_paint_keep_copies(true);
        rt.frame(0.0);
        rt.frame(DT);
        // Step 1: promote (identity). Step 2: translate rigidly (non-identity).
        rt.state.spacer_w.set(24.0);
        rt.frame(DT);
        rt.state.spacer_w.set(48.0);
        rt.frame(DT);
        assert!(rt.has_layer_effects_in_chunks());
        assert!(rt.has_non_identity_spatial_nodes());
        assert!(!flat_fallback_spatial_nodes(rt.core()).is_empty());

        let mut damage = Damage::default();
        let _ = plan_with_prev(&mut damage, None, &rt, 320, 160, false);
        let mut prev_inst = rt.instances.clone();
        let gpu_and_ren = crate::render::Gpu::test_headless().map(|gpu| {
            let mut r = crate::render::Renderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
            let _ = prepare_default_ui_for_upload(&gpu, &mut r, rt.core_mut(), (320, 160), 1);
            assert!(r.has_non_identity_spatial_nodes());
            (gpu, r)
        });

        // Motion stops with a small sibling edit: promoted RigidTranslate drops immediately.
        let had_non_id = true;
        rt.update(|s, tx| {
            s.tick += 1;
            tx.instant();
        });
        rt.frame(DT);
        assert!(!rt.has_non_identity_spatial_nodes());
        assert!(rt.core().paint.spatial.rigid.promoted.is_empty());
        assert!(flat_fallback_spatial_nodes(rt.core()).is_empty());
        assert!(spatial_forces_whole_frame(had_non_id, false, had_non_id, false));
        let _ = plan_with_prev(&mut damage, Some(&prev_inst), &rt, 320, 160, false);
        prev_inst = rt.instances.clone();

        let gpu_and_ren = gpu_and_ren.map(|(gpu, mut r)| {
            let _ = prepare_default_ui_for_upload(&gpu, &mut r, rt.core_mut(), (320, 160), 2);
            assert!(!r.has_non_identity_spatial_nodes());
            assert!(!r.has_active_spatial_nodes());
            (gpu, r)
        });

        // Subsequent frame: resumes partial damage cleanly.
        rt.update(|s, tx| {
            s.tick += 1;
            tx.instant();
        });
        rt.frame(DT);
        assert!(!rt.has_non_identity_spatial_nodes());
        assert!(!spatial_forces_whole_frame(false, false, false, false));
        let plan = plan_with_prev(&mut damage, Some(&prev_inst), &rt, 320, 160, true);
        assert!(matches!(plan, Plan::Part { .. }), "expected Plan::Part after settling, got {plan:?}");
        if let Some((gpu, mut r)) = gpu_and_ren {
            let _ = prepare_default_ui_for_upload(&gpu, &mut r, rt.core_mut(), (320, 160), 3);
            assert!(!r.has_non_identity_spatial_nodes());
        }
    });
}

#[test]
fn rigid_state_clears_promoted_immediately_after_layer_effects_when_motion_stops() {
    let mut rigid = SpatialRigidState::default();
    assert!(rigid.promote(NodeId(7), 16));
    assert_eq!(rigid.promoted[0].ttl, RIGID_PROMOTE_TTL);

    // Without layer effects, quiet frames only decrement TTL by 1.
    rigid.begin_frame_swap(true, false);
    rigid.sync_motion(false, false, 1);
    rigid.begin_frame_swap(true, false);
    rigid.sync_motion(false, false, 1);
    assert_eq!(rigid.promoted.len(), 1);
    assert_eq!(rigid.promoted[0].ttl, RIGID_PROMOTE_TTL - 2);

    // With layer effects while motion continues, promoted entries remain intact.
    rigid.begin_frame_swap(true, true);
    rigid.sync_motion(true, false, 1);
    assert_eq!(rigid.promoted.len(), 1);

    // With layer effects once motion stops, promoted entries clear immediately.
    rigid.begin_frame_swap(true, true);
    rigid.sync_motion(false, false, 1);
    assert!(rigid.promoted.is_empty());

    // `clear()` resets `prev_had_layer_effects` so later promotions without layers keep TTL.
    rigid.begin_frame_swap(false, true);
    rigid.clear();
    assert!(rigid.promote(NodeId(9), 16));
    rigid.sync_motion(false, false, 1);
    assert_eq!(rigid.promoted.len(), 1);
    assert_eq!(rigid.promoted[0].ttl, RIGID_PROMOTE_TTL - 1);
}
