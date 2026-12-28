//! Unit tests for tiled `El::cache` partial-damage hazard identity.

#![forbid(unsafe_code)]

use std::num::NonZeroU32;

use crate::damaged::hazards::{
    BlurPrefix, FrameRenderMode, RetainedHazards, check_hazards_for_rects,
};
use crate::hash_bits::{LayerContentSig, LayerHazards, LayerPartialMode};
use crate::layers::Layers;
use crate::layers::bindings::PageBindings;
use crate::layers::cutout::InlineCutout;
use crate::layers::plan::{Disposition, Layer, Planned};
use crate::layers::tiles::ActiveTiledLayer;
use crate::layers_core::PendingEffectSlices;
use crate::{Blend, BlendMode, NO_CLIP};

fn cached_layer(begin: u32, end: u32, node: u64) -> Layer {
    Layer {
        begin,
        end,
        parent: None,
        edges: [0.0, 0.0, 5000.0, 5000.0],
        vis: [0.0, 0.0, 128.0, 128.0],
        clip: [0.0, 0.0, 128.0, 128.0],
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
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
        drop_shadow_reach: [0.0; 4], render_effect: None, render_effect_reach: [0.0; 4],
        fade_stops: None,
        support: 0.0,
        cache: Some((node, 1)),
        cached_hit: false,
        planned: Planned::Inline,
        turn: None,
        free: false,
        hw_bilinear: false,
        frame: [0.0; 4],
        hole: [0.0; 4],
        inline_cutout: InlineCutout::None, dither: Default::default(),
    }
}

fn record_two_overlapping(
    nodes: [u64; 2],
    tiled_idx: usize,
    with_active_backing: bool,
) -> LayerHazards {
    let rect = [0.0, 0.0, 128.0, 128.0];
    let mut layers = Layers::default();
    layers.plan = vec![cached_layer(0, 2, nodes[0]), cached_layer(3, 5, nodes[1])];
    layers.planner.dispositions = vec![Disposition::Inline, Disposition::Inline];
    layers.planner.dispositions[tiled_idx] = Disposition::Tiled { rect };
    layers.tiled.by_layer = vec![None, None];
    if with_active_backing {
        layers.tiled.by_layer[tiled_idx] = NonZeroU32::new(1);
        layers.tiled.active.push(ActiveTiledLayer {
            layer_index: tiled_idx,
            node: nodes[tiled_idx],
            sig: 1,
            tile_size: 512,
            layer_size: [5000, 5000],
            complete: true,
            tiles: Vec::new(),
        });
    }
    let pending = PendingEffectSlices {
        shaders: &[],
        masks: &[],
        motion_blurs: &[],
        drop_shadows: &[],
        render_effects: &[],
        scroll_fade_blurs: &[],
    };
    let mut out = LayerHazards::default();
    layers.record_hazards(
        &mut out,
        (320, 320),
        None,
        &PageBindings::default(),
        0,
        pending,
        &[],
        false,
    );
    out
}

#[test]
fn overlapping_identical_envelope_tiled_swap_rejects_partial_damage() {
    let mode = FrameRenderMode {
        viewport_matches: true,
        dst_copy_src: false,
        srgb_blend: true,
        fade_stops: [0, 0],
        allow_layer_redraw: true,
    };
    let uncovered: [&[[i32; 4]]; 4] = [
        &[],
        &[[0, 0, 1, 1]],
        &[[200, 0, 216, 16]],
        &[[0, 0, 64, 64]],
    ];
    let full = [[0, 0, 129, 129]];

    for pair in [[0, 1], [1, 1 | (1 << 63)], [u64::MAX - 1, u64::MAX]] {
        let haz_a = record_two_overlapping(pair, 0, true);
        let haz_b = record_two_overlapping(pair, 1, true);
        assert!(!haz_a.non_finite && !haz_b.non_finite);
        assert_eq!(haz_a.entries.len(), 1);
        assert_eq!(haz_b.entries.len(), 1);
        assert_eq!(haz_a.entries[0].partial_mode, LayerPartialMode::Pointwise);
        assert_eq!(
            haz_a.entries[0].content,
            LayerContentSig::Tiled { node: pair[0] }
        );
        assert_eq!(
            haz_b.entries[0].content,
            LayerContentSig::Tiled { node: pair[1] }
        );
        assert!(haz_a.entries[0].same_envelope_and_effect(&haz_b.entries[0]));
        assert_ne!(haz_a.entries[0], haz_b.entries[0]);

        let prev_a = RetainedHazards {
            layers: haz_a.entries.clone(),
            srgb_blend: true,
            ..Default::default()
        };
        let prev_b = RetainedHazards {
            layers: haz_b.entries.clone(),
            srgb_blend: true,
            ..Default::default()
        };

        // Unchanged tiled node keeps accepting partial damage.
        assert_eq!(
            check_hazards_for_rects(
                Some(&prev_a),
                &[],
                &haz_a,
                &[[0, 0, 64, 64]],
                mode,
                BlurPrefix::NONE
            ),
            Ok(()),
        );

        // Swapping `Tiled <-> Inline` across two identical-envelope nodes requires full coverage.
        for (prev, curr) in [(&prev_a, &haz_b), (&prev_b, &haz_a)] {
            for rects in uncovered {
                assert_eq!(
                    check_hazards_for_rects(Some(prev), &[], curr, rects, mode, BlurPrefix::NONE),
                    Err("layer"),
                );
            }
            assert_eq!(
                check_hazards_for_rects(Some(prev), &[], curr, &full, mode, BlurPrefix::NONE),
                Ok(()),
            );
        }

        // `Tiled { node }` never aliases `Cached { target_identity: node, .. }` (even for 0 or high bit).
        let mut cached_entry = haz_a.entries[0].clone();
        cached_entry.content = LayerContentSig::Cached {
            target_identity: pair[0],
            cache: None,
            content_size: [0, 0],
        };
        let curr_cached = LayerHazards {
            entries: vec![cached_entry],
            ..Default::default()
        };
        assert_eq!(
            check_hazards_for_rects(
                Some(&prev_a),
                &[],
                &curr_cached,
                &[[0, 0, 64, 64]],
                mode,
                BlurPrefix::NONE
            ),
            Err("layer"),
        );
        assert_eq!(
            check_hazards_for_rects(
                Some(&prev_a),
                &[],
                &curr_cached,
                &full,
                mode,
                BlurPrefix::NONE
            ),
            Ok(()),
        );
    }

    // Missing active tiled backing fails closed even when the full layer rect is covered.
    let missing = record_two_overlapping([10, 20], 0, false);
    assert!(missing.non_finite);
    assert_eq!(
        check_hazards_for_rects(None, &[], &missing, &full, mode, BlurPrefix::NONE),
        Err("layer"),
    );
}
