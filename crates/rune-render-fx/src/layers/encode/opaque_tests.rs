//! Unit tests for the conservative write-only (`blend: None`) `Kind::Layer` composite fast path.

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;

use super::*;
use crate::layers::cutout::InlineCutout;

fn make_layer(begin: u32, end: u32, clip: [f32; 4]) -> Layer {
    Layer {
        begin,
        end,
        parent: None,
        edges: [0.0; 4],
        vis: [0.0; 4],
        clip,
        limit: NO_CLIP,
        fade: [0; 4],
        opacity: 1.0,
        blend: Blend::SourceOver,
        blend_mode: BlendMode::Normal,
        isolated: true,
        filter: crate::LayerFilter::Linear,
        mips: false,
        blur: 0.0,
        blur_atlas: false,
        shader: None,
        mask: None,
        motion_blur: None,
        motion_blur_reach: [0.0; 2],
        scroll_fade_blur: None,
        drop_shadow: None,
        drop_shadow_reach: [0.0; 4],
        render_effect: None,
        render_effect_reach: [0.0; 4],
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
        dither: Default::default(),
    }
}

fn flat_rect(rect: [f32; 4], fill: [f32; 4], clip: [f32; 4]) -> Instance {
    Instance {
        rect,
        fill,
        clip,
        params: [0.0, Kind::Rect.as_f32(), 0.0, 0.0],
        ..Instance::zeroed()
    }
}

#[test]
fn scan_accepts_full_rect_and_grow_pad_inset_card() {
    let instances = [
        Instance::begin_layer([9.0, 9.0, 202.0, 102.0], NO_CLIP, LayerSpec::default()),
        flat_rect([10.0, 10.0, 200.0, 100.0], [0.2, 0.3, 0.4, 1.0], NO_CLIP),
        // Translucent child rect touching the top edge (still inside [10, 10, 210, 110]).
        flat_rect([10.0, 10.0, 200.0, 24.0], [0.1, 0.1, 0.1, 0.5], NO_CLIP),
        Instance::end_layer(),
    ];
    let plan = [make_layer(0, 3, NO_CLIP)];
    let summary = scan_opaque_summary(&plan, 0, &instances, false, true).expect("opaque card");

    // Exact full-target coverage (e.g. clipped card or interior tile).
    assert_eq!(
        summary.for_target_rect([10.0, 10.0, 200.0, 100.0], [256, 128]),
        Some([0.0, 0.0, 200.0, 100.0]),
    );
    // Unclipped `El::cache` target with 1 px `GROW_RECT_PAD` transparent halo.
    assert_eq!(
        summary.for_target_rect([9.0, 9.0, 202.0, 102.0], [256, 128]),
        Some([1.0, 1.0, 201.0, 101.0]),
    );
    // Backing texture smaller than target rect fails closed.
    assert_eq!(summary.for_target_rect([10.0, 10.0, 200.0, 100.0], [199, 100]), None);
    // Fractional target rect fails closed.
    assert_eq!(summary.for_target_rect([10.5, 10.0, 200.0, 100.0], [256, 128]), None);
}

#[test]
fn scan_fails_closed_on_non_opaque_or_hazardous_content() {
    // 1. Translucent background.
    let semi = [
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
        flat_rect([0.0, 0.0, 40.0, 40.0], [0.5, 0.5, 0.5, 0.99], NO_CLIP),
        Instance::end_layer(),
    ];
    let plan = [make_layer(0, 2, NO_CLIP)];
    assert!(scan_opaque_summary(&plan, 0, &semi, false, true).is_none());

    // 2. Rounded background rect (corners are transparent).
    let mut rounded_bg = flat_rect([0.0, 0.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP);
    rounded_bg.radii = [8.0; 4];
    let rounded = [
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
        rounded_bg,
        Instance::end_layer(),
    ];
    assert!(scan_opaque_summary(&plan, 0, &rounded, false, true).is_none());

    // 3. Non-SDR (float HDR) target or external effect/surface.
    let opaque = [
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
        flat_rect([0.0, 0.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP),
        Instance::end_layer(),
    ];
    assert!(scan_opaque_summary(&plan, 0, &opaque, true, true).is_none());
    assert!(scan_opaque_summary(&plan, 0, &opaque, false, false).is_none());

    // 4. Child primitive overflowing outside the opaque rect into the target halo.
    let overflow = [
        Instance::begin_layer([0.0, 0.0, 60.0, 60.0], NO_CLIP, LayerSpec::default()),
        flat_rect([10.0, 10.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP),
        flat_rect([5.0, 15.0, 10.0, 10.0], [0.5, 0.0, 0.0, 0.5], NO_CLIP),
        Instance::end_layer(),
    ];
    let p3 = [make_layer(0, 3, NO_CLIP)];
    let s = scan_opaque_summary(&p3, 0, &overflow, false, true).expect("summary");
    assert_eq!(s.for_target_rect([0.0, 0.0, 60.0, 60.0], [64, 64]), None);
    // Still opaque on a sub-tile completely inside the opaque rect.
    assert_eq!(s.for_target_rect([10.0, 10.0, 40.0, 40.0], [64, 64]), Some([0.0, 0.0, 40.0, 40.0]));

    // 5. Spatial-node-tagged instance.
    let mut sp = flat_rect([0.0, 0.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP);
    sp.params[1] = rune_paint::pack_kind_spatial(Kind::Rect, 1);
    let sp_insts = [
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
        sp,
        Instance::end_layer(),
    ];
    assert!(scan_opaque_summary(&plan, 0, &sp_insts, false, true).is_none());

    // 6. Custom effect slot or backdrop blur.
    for kind in [Kind::Effect, Kind::BackdropBlur] {
        let mut haz = Instance::zeroed();
        haz.params[1] = kind.as_f32();
        let insts = [
            Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
            flat_rect([0.0, 0.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP),
            haz,
            Instance::end_layer(),
        ];
        assert!(scan_opaque_summary(&p3, 0, &insts, false, true).is_none());
    }

    // 7. Nested non-Normal blend mode (can punch out destination alpha).
    let nested = [
        Instance::begin_layer([0.0, 0.0, 40.0, 40.0], NO_CLIP, LayerSpec::default()),
        flat_rect([0.0, 0.0, 40.0, 40.0], [0.2, 0.2, 0.2, 1.0], NO_CLIP),
        Instance::begin_layer([4.0, 4.0, 10.0, 10.0], NO_CLIP, LayerSpec::default())
            .with_blend_mode(BlendMode::DstIn),
        flat_rect([4.0, 4.0, 10.0, 10.0], [0.0, 0.0, 0.0, 0.5], NO_CLIP),
        Instance::end_layer(),
        Instance::end_layer(),
    ];
    let mut child = make_layer(2, 4, NO_CLIP);
    child.parent = Some(0);
    child.blend_mode = BlendMode::DstIn;
    let nested_plan = [make_layer(0, 5, NO_CLIP), child];
    assert!(scan_opaque_summary(&nested_plan, 0, &nested, false, true).is_none());

    // 8. Layer-level blur, shader, render_effect, or PlusLighter.
    for mutate in [
        (|l: &mut Layer| l.blur = 1.0) as fn(&mut Layer),
        |l| l.shader = Some(0),
        |l| l.render_effect = Some(0),
        |l| l.blend = Blend::PlusLighter,
    ] {
        let mut l = make_layer(0, 2, NO_CLIP);
        mutate(&mut l);
        assert!(scan_opaque_summary(&[l], 0, &opaque, false, true).is_none());
    }
}

#[test]
fn decide_opaque_composite_gates_and_scissor() {
    let base = make_layer(0, 2, NO_CLIP);
    let rect = [10.0, 20.0, 100.0, 50.0];
    let full = Some([0.0, 0.0, 100.0, 50.0]);
    let call = |l: &Layer, r: [f32; 4], cs: [f32; 2], op: Option<[f32; 4]>, unscaled: bool, pb: Blend, orig: [f32; 2], outer: Option<[u32; 4]>| {
        decide_opaque_composite(l, r, cs, op, unscaled, pb, orig, [320, 240], outer, None)
    };

    // Full unclipped -> Direct (no scissor toggle).
    assert_eq!(
        call(&base, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None),
        OpaqueComposite::Direct,
    );
    // 1 px inset halo -> Scissored to exact opaque interior.
    assert_eq!(
        call(&base, [9.0, 19.0, 102.0, 52.0], [102.0, 52.0], Some([1.0, 1.0, 101.0, 51.0]), true, Blend::SourceOver, [0.0, 0.0], None),
        OpaqueComposite::Scissored([10, 20, 100, 50]),
    );
    // Integer hard clip cutting into rect -> Scissored to intersection.
    let clipped = make_layer(0, 2, [20.0, 25.0, 80.0, 60.0]);
    assert_eq!(
        call(&clipped, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None),
        OpaqueComposite::Scissored([20, 25, 60, 35]),
    );
    // Matching outer scissor avoids redundant scissor change.
    assert_eq!(
        call(&clipped, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], Some([20, 25, 60, 35])),
        OpaqueComposite::Direct,
    );
    // Disjoint clip -> Skip.
    let disjoint = make_layer(0, 2, [200.0, 200.0, 250.0, 220.0]);
    assert_eq!(
        call(&disjoint, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None),
        OpaqueComposite::Skip,
    );

    // Every ineligible condition fails closed to Blended.
    assert_eq!(call(&base, rect, [100.0, 50.0], None, true, Blend::SourceOver, [0.0, 0.0], None), OpaqueComposite::Blended);
    assert_eq!(call(&base, rect, [100.0, 50.0], full, false, Blend::SourceOver, [0.0, 0.0], None), OpaqueComposite::Blended);
    assert_eq!(call(&base, rect, [100.0, 50.0], full, true, Blend::PlusLighter, [0.0, 0.0], None), OpaqueComposite::Blended);
    assert_eq!(call(&base, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.5, 0.0], None), OpaqueComposite::Blended);
    assert_eq!(call(&base, [10.5, 20.0, 100.0, 50.0], [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None), OpaqueComposite::Blended);
    assert_eq!(call(&base, rect, [101.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None), OpaqueComposite::Blended);

    for mutate in [
        (|l: &mut Layer| l.opacity = 0.999) as fn(&mut Layer),
        |l| l.opacity = f32::NAN,
        |l| l.blend = Blend::PlusLighter,
        |l| l.blend_mode = BlendMode::Multiply,
        |l| l.fade = [1, 0, 0, 0],
        |l| l.fade = [0, 0, 0, 4.0f32.to_bits()],
        |l| l.fade_stops = Some([0.0, 0.0]),
        |l| l.clip = [10.5, 20.0, 110.0, 70.0],
        |l| l.turn = Some(LayerTransform::Rotate { angle: 0.1, pivot: [0.0, 0.0] }),
        |l| l.mips = true,
        |l| l.hole = [20.0, 30.0, 4.0, 6.0],
        |l| l.blur = 0.5,
        |l| l.mask = Some(0),
        |l| l.motion_blur = Some(0),
        |l| l.drop_shadow = Some(0),
    ] {
        let mut l = base;
        mutate(&mut l);
        assert_eq!(
            call(&l, rect, [100.0, 50.0], full, true, Blend::SourceOver, [0.0, 0.0], None),
            OpaqueComposite::Blended,
        );
    }
}
