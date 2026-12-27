//! Deterministic unit, struct-size, `PaintKeep` invalidation, and instance-emission tests for
//! [`LayerFilter`], [`El::layer_filter`], and [`El::layer_mips`].

#[allow(unused_imports)]
use crate::runtime::paint::PaintSlotExt as _;
use std::f32::consts::FRAC_PI_4;
use std::mem::{align_of, size_of};

use crate::el::{Visual, VisualCold};
use crate::render::{Instance, LayerSpec, unpack_u64_f32};
use crate::runtime::{Node, same_visual};
use crate::{Color, Cx, El, Env, LayerFilter, Runtime, Tx, el};

fn enable_strict_keep<S: 'static>(_rt: &mut Runtime<S>) {
    #[cfg(debug_assertions)]
    {
        _rt.core_mut().paint.keep.or_insert().strict_check = true;
    }
}

fn assert_no_keep_mismatches<S: 'static>(_rt: &Runtime<S>) {
    #[cfg(debug_assertions)]
    assert_eq!(_rt.core().paint.keep.or_init().check_mismatches, 0);
}

#[test]
fn hot_struct_sizes_and_defaults_preserved() {
    #[cfg(target_pointer_width = "64")]
    {
        assert_eq!(size_of::<El>(), 160, "El must remain strictly 160 bytes");
        assert!(size_of::<Node>() <= 104, "Node must remain <= 104 bytes");
        assert_eq!(size_of::<Visual>(), 32, "Visual must remain strictly 32 bytes");
        assert!(size_of::<VisualCold>() <= 128, "VisualCold must remain <= 128 bytes");
        assert!(size_of::<Tx>() <= 400, "Tx must remain <= 400 bytes");
    }
    assert_eq!(size_of::<LayerSpec>(), 16, "LayerSpec ABI must remain 16 bytes");
    assert_eq!(size_of::<Instance>(), 128, "Instance ABI must remain 128 bytes");
    assert_eq!(size_of::<LayerFilter>(), 1);
    assert_eq!(align_of::<LayerFilter>(), 1);
    assert_eq!(size_of::<Option<LayerFilter>>(), 1);
    assert_eq!(LayerFilter::default(), LayerFilter::Linear);

    let default_el = el();
    assert_eq!(default_el.vis.layer_filter(), LayerFilter::Linear);
    assert!(!default_el.vis.layer_mips());
    assert!(default_el.vis.cold.is_empty());

    let linear_el = el().layer_filter(LayerFilter::Linear).layer_mips(false);
    assert!(linear_el.vis.cold.is_empty(), "defaults must not allocate cold visual storage");

    let reset_el = el()
        .layer_filter(LayerFilter::Sharp)
        .layer_mips(true)
        .layer_filter(LayerFilter::Linear)
        .layer_mips(false);
    assert_eq!(reset_el.vis.layer_filter(), LayerFilter::Linear);
    assert!(!reset_el.vis.layer_mips());
}

#[test]
fn same_visual_and_paint_keep_invalidate_on_filter_and_mips_changes() {
    assert!(same_visual(&el().vis, &el().layer_filter(LayerFilter::Linear).layer_mips(false).vis));
    assert!(!same_visual(&el().vis, &el().layer_filter(LayerFilter::Nearest).vis));
    assert!(!same_visual(
        &el().layer_filter(LayerFilter::Nearest).vis,
        &el().layer_filter(LayerFilter::Sharp).vis,
    ));
    assert!(!same_visual(&el().vis, &el().layer_mips(true).vis));
    assert!(same_visual(
        &el().layer_filter(LayerFilter::Sharp).layer_mips(true).vis,
        &el().layer_filter(LayerFilter::Sharp).layer_mips(true).vis,
    ));

    struct St {
        filter: LayerFilter,
        mips: bool,
    }
    fn view(st: &St, _: &mut Cx<St>) -> El {
        el().size(64.0, 64.0).child(
            el().key("card")
                .absolute(8.0, 8.0)
                .size(32.0, 32.0)
                .fill(Color::WHITE)
                .scale_xy(2.0, 3.0)
                .layer_filter(st.filter)
                .layer_mips(st.mips),
        )
    }

    let mut rt = Runtime::new(
        St { filter: LayerFilter::Linear, mips: false },
        view,
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    enable_strict_keep(&mut rt);

    let steps = [
        (LayerFilter::Linear, false),
        (LayerFilter::Nearest, false),
        (LayerFilter::Sharp, false),
        (LayerFilter::Sharp, true),
        (LayerFilter::Linear, true),
        (LayerFilter::Linear, false),
    ];
    for (step, &(filter, mips)) in steps.iter().enumerate() {
        if step > 0 {
            rt.update(|s, tx| {
                s.filter = filter;
                s.mips = mips;
                tx.instant();
            });
        }
        rt.frame(step as f64 * 0.016);
        assert_no_keep_mismatches(&rt);
        let marker = rt
            .instances
            .iter()
            .find(|i| i.kind() == Some(crate::render::Kind::Layer))
            .expect("affine layer emitted");
        assert!(marker.is_affine_layer());
        assert_eq!(marker.layer_filter(), filter, "step {step}");
        assert_eq!(marker.layer_mips(), mips, "step {step}");
    }
}

#[test]
fn rotated_leaf_with_custom_filter_opens_layer_and_cache_sig_tracks_mips() {
    let mut rt_rot = Runtime::new(
        (),
        |_: &(), _: &mut Cx<()>| {
            el().size(64.0, 64.0).child(
                el().absolute(12.0, 12.0)
                    .size(20.0, 20.0)
                    .fill(Color::WHITE)
                    .rotate(FRAC_PI_4)
                    .layer_filter(LayerFilter::Nearest),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    rt_rot.frame(0.0);
    let rot_marker = rt_rot
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer))
        .expect("filtered rotated leaf bypasses direct box turn and opens a layer");
    assert_eq!(rot_marker.layer_filter(), LayerFilter::Nearest);
    assert!(!rot_marker.layer_mips());

    let mut rt_cache = Runtime::new(
        false,
        |&mips: &bool, _: &mut Cx<bool>| {
            el().size(64.0, 64.0).child(
                el().key("cached")
                    .size(32.0, 32.0)
                    .fill(Color::WHITE)
                    .cache()
                    .layer_mips(mips),
            )
        },
        (64.0, 64.0),
        Env::new(true, 1.0),
    );
    enable_strict_keep(&mut rt_cache);
    rt_cache.frame(0.0);
    let sig_off = rt_cache
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
        .map(|i| (i.layer_mips(), unpack_u64_f32(i.uv)))
        .expect("cached layer marker without mips");
    assert!(!sig_off.0);

    rt_cache.update(|mips, tx| {
        *mips = true;
        tx.instant();
    });
    rt_cache.frame(0.016);
    assert_no_keep_mismatches(&rt_cache);
    let sig_on = rt_cache
        .instances
        .iter()
        .find(|i| i.kind() == Some(crate::render::Kind::Layer) && i.params[3] == 1.0)
        .map(|i| (i.layer_mips(), unpack_u64_f32(i.uv)))
        .expect("cached layer marker with mips");
    assert!(sig_on.0);
    assert_ne!(sig_off.1, sig_on.1, "toggling layer_mips must change cache signature");
}

#[test]
fn layer_isolated_emits_isolated_layer_and_invalidates_paint_keep() {
    assert!(!el().vis.layer_isolated());
    let off = el().layer_isolated(false);
    assert!(!off.vis.layer_isolated());
    assert!(off.vis.cold.is_empty(), "layer_isolated(false) must not allocate cold storage");
    let reset = el().layer_isolated(true).layer_isolated(false);
    assert!(!reset.vis.layer_isolated());

    assert!(same_visual(&el().vis, &el().layer_isolated(false).vis));
    assert!(!same_visual(&el().vis, &el().layer_isolated(true).vis));
    assert!(same_visual(&el().layer_isolated(true).vis, &el().layer_isolated(true).vis));

    fn view(&isolated: &bool, _: &mut Cx<bool>) -> El {
        el().size(64.0, 64.0).fill(Color::BLACK).child(
            el().key("group")
                .size(48.0, 48.0)
                .layer_isolated(isolated)
                .child(el().size(32.0, 32.0).fill(Color::WHITE))
                .child(
                    el().absolute(8.0, 8.0)
                        .size(16.0, 16.0)
                        .fill(Color::BLACK)
                        .blend_mode(crate::BlendMode::DstOut),
                ),
        )
    }

    let mut rt = Runtime::new(false, view, (64.0, 64.0), Env::new(true, 1.0));
    enable_strict_keep(&mut rt);
    for (step, isolated) in [false, true, false, true].into_iter().enumerate() {
        if step > 0 {
            rt.update(|s, tx| {
                *s = isolated;
                tx.instant();
            });
        }
        rt.frame(step as f64 * 0.016);
        assert_no_keep_mismatches(&rt);
        let iso_layers: Vec<_> = rt
            .instances
            .iter()
            .filter(|i| i.kind() == Some(crate::render::Kind::Layer) && i.layer_isolated())
            .collect();
        if isolated {
            assert_eq!(iso_layers.len(), 1, "step {step}: expected one isolated group layer");
            assert_eq!(iso_layers[0].fill[3], 1.0, "isolated layer keeps full opacity");
            assert!(iso_layers[0].layer_blend_mode().is_normal());
        } else {
            assert!(iso_layers.is_empty(), "step {step}: expected no isolated group layer");
        }
    }
}