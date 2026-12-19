//! Unit tests for pose-disjoint stationary layer planning and fail-closed target readiness.

#![forbid(unsafe_code)]

use crate::backdrop_blur::BackdropFilterDraw;
use crate::layers::cutout::InlineCutout;
use crate::layers::{Disposition, Layer, Layers, Planned};
use crate::{Blend, BlendMode, NO_CLIP};

fn make_layer(begin: u32, end: u32) -> Layer {
    Layer {
        begin,
        end,
        parent: None,
        edges: [0.0, 0.0, 100.0, 40.0],
        vis: [0.0, 0.0, 100.0, 40.0],
        clip: NO_CLIP,
        limit: [0.0, 0.0, 100.0, 40.0],
        fade: [0; 4],
        opacity: 0.5,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: false, filter: crate::LayerFilter::Linear, mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: None,
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None,
    }
}

#[test]
fn plan_disjoint_from_pose_range_accepts_disjoint_prefix_and_suffix_layers() {
    let mut layers = Layers::default();
    // Empty plan is trivially disjoint for any valid retained range.
    assert!(layers.plan_disjoint_from_pose_range(10, 50));

    // Prefix chrome layer `[2, 8]` strictly before retained `[10, 50)` and suffix chrome layer
    // `[50, 62]` strictly at/after `retained_end`.
    layers.plan.push(make_layer(2, 8));
    layers.plan.push(make_layer(50, 62));
    layers.planner.dispositions.push(Disposition::Render {
        rect: [0.0, 0.0, 100.0, 40.0],
        cache: None,
    });
    layers.planner.dispositions.push(Disposition::Cached {
        rect: [0.0, 40.0, 100.0, 40.0],
        cache: Some((1, 1)),
    });
    assert!(layers.plan_disjoint_from_pose_range(10, 50));
    // Boundary layer ending at `retained_start - 1` is still strictly in prefix.
    layers.plan[0] = make_layer(2, 9);
    assert!(layers.plan_disjoint_from_pose_range(10, 50));
}

#[test]
fn plan_disjoint_from_pose_range_rejects_overlapping_enclosing_and_effects() {
    // Prefix layer overlapping `retained_start` (end == 10).
    let mut layers = Layers::default();
    layers.plan.push(make_layer(2, 10));
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Layer wholly inside retained range `[10, 50)`.
    layers.plan[0] = make_layer(15, 25);
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Suffix layer starting before `retained_end` (begin == 49).
    layers.plan[0] = make_layer(49, 60);
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Enclosing layer wrapping `[10, 50)` completely.
    layers.plan[0] = make_layer(0, 70);
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Inverted retained range fails closed.
    layers.plan[0] = make_layer(1, 3);
    assert!(!layers.plan_disjoint_from_pose_range(50, 10));

    // Disjoint prefix layer with ScrollFadeBlur disposition or field fails closed.
    layers.plan[0] = make_layer(1, 5);
    layers
        .planner
        .dispositions
        .push(Disposition::ScrollFadeBlur {
            rect: [0.0, 0.0, 100.0, 40.0],
        });
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    layers.planner.dispositions[0] = Disposition::Inline;
    layers.plan[0].scroll_fade_blur = Some(0);
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Disjoint prefix layer with custom element shader fails closed.
    layers.plan[0].scroll_fade_blur = None;
    layers.plan[0].shader = Some(0);
    assert!(!layers.plan_disjoint_from_pose_range(10, 50));

    // Disjoint prefix layer with any pending backdrop filter fails closed.
    layers.plan[0].shader = None;
    assert!(layers.plan_disjoint_from_pose_range(10, 50));
    let mut core = crate::layers_core::LayersCore {
        fx: Some(Box::new(layers)),
        ..Default::default()
    };
    core.pending_backdrop_filters.push(BackdropFilterDraw {
        instance: 4,
        matrix: rune_core::ColorMatrix::IDENTITY,
        state_hash: 1,
    });
    assert!(!core.plan_disjoint_from_pose_range(10, 50));
}

#[test]
fn has_ready_pose_targets_fails_closed_when_stationary_target_or_pipeline_missing() {
    let fmt = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut layers = Layers::default();
    assert!(layers.has_ready_pose_targets(fmt, 0, true));

    // Stationary inline / skip layers need no offscreen target and pass while within `instance_count`.
    layers.plan.push(make_layer(2, 8));
    layers.planner.dispositions.push(Disposition::Inline);
    assert!(layers.has_ready_pose_targets(fmt, 64, true));
    assert!(!layers.has_ready_pose_targets(fmt, 8, true));

    // Isolated `Disposition::Render` with missing/evicted target slot (`None`) fails closed.
    layers.planner.dispositions[0] = Disposition::Render {
        rect: [0.0, 0.0, 100.0, 40.0],
        cache: None,
    };
    layers.targets.push(None);
    assert!(!layers.has_ready_pose_targets(fmt, 64, false));
    assert!(!layers.has_ready_pose_targets(fmt, 64, true));

    // `Disposition::BlurAtlas` with cleared blur-atlas pipelines fails closed.
    layers.planner.dispositions[0] = Disposition::BlurAtlas {
        rect: [0.0, 0.0, 100.0, 40.0],
    };
    assert!(!layers.has_ready_pose_targets(fmt, 64, false));

    // `slices_have_pose_incompatible_markers` rejects scroll-fade-blur markers before side tables clear.
    let mut sfb_open: crate::Instance = bytemuck::Zeroable::zeroed();
    sfb_open.params[1] = crate::KIND_LAYER;
    sfb_open.params[3] = crate::LAYER_SCROLL_FADE_BLUR_PARAM;
    assert!(crate::pose::slices_have_pose_incompatible_markers(
        &[sfb_open],
        &[],
        &[]
    ));
    assert!(!crate::pose::slices_have_pose_incompatible_markers(
        &[],
        &[],
        &[]
    ));
    // Root-pass Kind::BackdropBlur in prefix/suffix is allowed; retained or nested inside a layer is rejected.
    let mut bb: crate::Instance = bytemuck::Zeroable::zeroed();
    bb.params[1] = crate::KIND_BACKDROP_BLUR;
    let mut layer_open: crate::Instance = bytemuck::Zeroable::zeroed();
    layer_open.params[1] = crate::KIND_LAYER;
    let mut layer_close: crate::Instance = bytemuck::Zeroable::zeroed();
    layer_close.params[1] = crate::KIND_LAYER_END;
    assert!(!crate::pose::slices_have_pose_incompatible_markers(
        &[bb],
        &[],
        &[]
    ));
    assert!(!crate::pose::slices_have_pose_incompatible_markers(
        &[],
        &[],
        &[bb]
    ));
    assert!(crate::pose::slices_have_pose_incompatible_markers(
        &[],
        &[bb],
        &[]
    ));
    assert!(crate::pose::slices_have_pose_incompatible_markers(
        &[layer_open, bb, layer_close],
        &[],
        &[]
    ));
}

#[test]
fn pose_rejects_missing_backdrop_filters_and_fully_clipped_blurs() {
    let rect_inst = || -> crate::Instance {
        let mut inst: crate::Instance = bytemuck::Zeroable::zeroed();
        inst.params[1] = crate::KIND_RECT;
        inst
    };
    let blur_inst = |rect: [f32; 4], clip: [f32; 4], filtered: bool| -> crate::Instance {
        let mut inst: crate::Instance = bytemuck::Zeroable::zeroed();
        inst.rect = rect;
        inst.clip = clip;
        inst.params[0] = 8.0;
        inst.params[1] = crate::KIND_BACKDROP_BLUR;
        inst.params[2] = if filtered {
            crate::BACKDROP_FILTER_PARAM
        } else {
            0.0
        };
        inst
    };
    let filter_at = |instance: u32| BackdropFilterDraw {
        instance,
        matrix: rune_core::ColorMatrix::IDENTITY,
        state_hash: 1,
    };

    let bb_plain = blur_inst([0.0, 0.0, 40.0, 20.0], NO_CLIP, false);
    let bb_filt = blur_inst([0.0, 0.0, 40.0, 20.0], NO_CLIP, true);
    let r = rect_inst();

    // Empty filter table with no blur markers is allowed.
    assert!(!crate::pose::slices_missing_backdrop_filters(
        &[r],
        &[r],
        &[r],
        &[]
    ));
    // Empty filter table while any Kind::BackdropBlur marker exists must fail closed.
    assert!(crate::pose::slices_missing_backdrop_filters(
        &[bb_plain],
        &[],
        &[],
        &[]
    ));
    assert!(crate::pose::slices_missing_backdrop_filters(
        &[bb_filt],
        &[],
        &[],
        &[]
    ));
    assert!(crate::pose::slices_missing_backdrop_filters(
        &[r],
        &[r],
        &[bb_filt],
        &[]
    ));
    // Suffix blur sits at global index prefix.len() + retained.len() + 0 = 2.
    assert!(crate::pose::slices_missing_backdrop_filters(
        &[r],
        &[r],
        &[bb_filt],
        &[filter_at(0)]
    ));
    assert!(!crate::pose::slices_missing_backdrop_filters(
        &[r],
        &[r],
        &[bb_filt],
        &[filter_at(2)]
    ));
    // Multiple blur markers require filter metadata for every marker.
    assert!(crate::pose::slices_missing_backdrop_filters(
        &[bb_filt],
        &[r],
        &[bb_plain],
        &[filter_at(0)]
    ));
    assert!(!crate::pose::slices_missing_backdrop_filters(
        &[bb_filt],
        &[r],
        &[bb_plain],
        &[filter_at(0), filter_at(2)],
    ));

    // Fully clipped, empty-clip, out-of-bounds, and non-finite blurs are rejected before proj_buf writes.
    let visible = blur_inst([10.0, 10.0, 40.0, 20.0], NO_CLIP, true);
    let disjoint_clip = blur_inst([10.0, 10.0, 40.0, 20.0], [100.0, 0.0, 120.0, 20.0], true);
    let empty_clip = blur_inst([10.0, 10.0, 40.0, 20.0], [10.0, 10.0, 10.0, 20.0], true);
    let outside_pass = blur_inst([250.0, 10.0, 40.0, 20.0], NO_CLIP, true);
    let nan_rect = blur_inst([f32::NAN, 10.0, 40.0, 20.0], NO_CLIP, true);
    assert!(crate::pose::backdrop_blur_visible_in_pass(
        &visible,
        [0.0, 0.0],
        [200, 100]
    ));
    assert!(!crate::pose::backdrop_blur_visible_in_pass(
        &visible,
        [0.0, 0.0],
        [0, 100]
    ));
    assert!(!crate::pose::slices_have_clipped_backdrop_blur(
        &[visible],
        &[],
        [200, 100]
    ));
    assert!(crate::pose::slices_have_clipped_backdrop_blur(
        &[disjoint_clip],
        &[],
        [200, 100]
    ));
    assert!(crate::pose::slices_have_clipped_backdrop_blur(
        &[empty_clip],
        &[],
        [200, 100]
    ));
    assert!(crate::pose::slices_have_clipped_backdrop_blur(
        &[],
        &[outside_pass],
        [200, 100]
    ));
    assert!(crate::pose::slices_have_clipped_backdrop_blur(
        &[nan_rect],
        &[],
        [200, 100]
    ));
}
