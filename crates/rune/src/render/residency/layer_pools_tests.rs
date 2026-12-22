//! Reconciliation tests for the opt-in capture-time `LayerSurfaces` allocation-class breakdown.

use super::*;

const OPS: [(LayerSurfaceClass, bool, u64, u64, u32); 7] = [
    (LayerSurfaceClass::ActiveMonolithic, true, 4096, 4096, 1),
    (LayerSurfaceClass::ShaderScratch, false, 1024, 0, 1),
    (LayerSurfaceClass::RetainedMonolithic, false, 2048, 2048, 1),
    (LayerSurfaceClass::Spare, false, 8192, 0, 1),
    // `used > allocated` clamps the same way in the owner total and in the class.
    (LayerSurfaceClass::SharedSlabs, true, 512, 9000, 2),
    (LayerSurfaceClass::ActiveTiled, true, 65536, 65536, 1),
    (LayerSurfaceClass::RetainedDamage, false, 300, 0, 1),
];

fn add_ops(tally: &mut LayerTally<'_>) {
    for (class, pinned, allocated, used, n) in OPS {
        if pinned {
            tally.add_pinned(class, allocated, used, n);
        } else {
            tally.add_evictable(class, allocated, used, n);
        }
    }
}

#[test]
fn layer_surface_classes_are_dense_unique_and_stable() {
    assert_eq!(LayerSurfaceClass::ALL.len(), LayerSurfaceClass::COUNT);
    for (i, class) in LayerSurfaceClass::ALL.into_iter().enumerate() {
        assert_eq!(class.index(), i, "{class:?} must sit at slot {i}");
        for other in &LayerSurfaceClass::ALL[..i] {
            assert_ne!(class.as_str(), other.as_str());
        }
    }
    assert_eq!(LayerSurfacePools::default(), LayerSurfacePools::ZERO);
    assert!(LayerSurfacePools::ZERO.is_empty());
    assert_eq!(LayerSurfacePools::ZERO.total(), OwnerResidency::ZERO);
}

#[test]
fn layer_tally_reconciles_every_class_and_keeps_the_disabled_total_identical() {
    let mut plain = OwnerResidency::ZERO;
    for (_, pinned, allocated, used, n) in OPS {
        if pinned {
            plain.add_pinned(allocated, used, n);
        } else {
            plain.add_evictable(allocated, used, n);
        }
    }
    plain.add_pinned(700, 700, 1);

    // Disabled path (the per-frame publish path): the owner total only, exactly as before.
    let mut disabled = OwnerResidency::ZERO;
    let mut tally = LayerTally::new(&mut disabled, None);
    add_ops(&mut tally);
    let strips = tally.attribute(LayerSurfaceClass::ScrollFadeBlur, |l| {
        l.add_pinned(700, 700, 1);
        3u64
    });
    assert_eq!(strips, 3);
    assert_eq!(
        disabled, plain,
        "a tally without a breakdown must equal plain owner adds"
    );

    // Capture path: the same owner total, and the class sums equal it field for field.
    let (mut total, mut pools) = (OwnerResidency::ZERO, LayerSurfacePools::ZERO);
    let mut tally = LayerTally::new(&mut total, Some(&mut pools));
    add_ops(&mut tally);
    tally.attribute(LayerSurfaceClass::ScrollFadeBlur, |l| {
        l.add_pinned(700, 700, 1)
    });
    assert_eq!(total, plain);
    assert_eq!(pools.total(), total);
    assert!(pools.reconciles_with(total));
    assert!(pools.check_invariants() && total.check_invariants());

    let slabs = pools.class(LayerSurfaceClass::SharedSlabs);
    assert_eq!(
        (
            slabs.allocated_bytes,
            slabs.used_bytes,
            slabs.pinned_bytes,
            slabs.allocations
        ),
        (512, 512, 512, 2),
    );
    let sfb = pools.class(LayerSurfaceClass::ScrollFadeBlur);
    assert_eq!(
        (sfb.allocated_bytes, sfb.pinned_bytes, sfb.allocations),
        (700, 700, 1)
    );
    assert_eq!(
        pools.class(LayerSurfaceClass::RetainedTiled),
        OwnerResidency::ZERO
    );

    let mut report = String::new();
    pools.write_report(&mut report, "pool ");
    assert_eq!(
        report.lines().count(),
        8,
        "one line per non-zero class:\n{report}"
    );
    assert!(
        report.contains("pool shared_slabs alloc=512 used=512 pinned=512"),
        "{report}"
    );
    assert!(
        !report.contains("retained_tiled"),
        "zero classes stay out of the report"
    );
}

#[cfg(not(target_arch = "wasm32"))]
fn isolated_group(x: f32) -> [Instance; 3] {
    let bounds = [x, 0.0, 12.0, 12.0];
    [
        Instance::begin_layer(
            bounds,
            NO_CLIP,
            LayerSpec {
                opacity: 0.5,
                ..Default::default()
            },
        ),
        Instance {
            rect: bounds,
            fill: [0.2, 0.4, 0.8, 1.0],
            clip: NO_CLIP,
            ..bytemuck::Zeroable::zeroed()
        },
        Instance::end_layer(),
    ]
}

/// Captures the breakdown and checks it against `owners.layer_surfaces` and the live pools.
#[cfg(not(target_arch = "wasm32"))]
fn capture(renderer: &Renderer, what: &str) -> LayerSurfacePools {
    use LayerSurfaceClass as C;

    let plain = renderer.residency();
    let (snap, pools) = renderer.residency_snapshot_with_layer_pools(0, None, None);
    assert_eq!(
        snap, plain,
        "{what}: a breakdown must not change the snapshot"
    );
    assert_eq!(
        renderer.layer_surface_pools(),
        pools,
        "{what}: standalone query must match"
    );
    assert!(
        snap.check_invariants() && pools.check_invariants(),
        "{what}"
    );

    let owner = snap.owner(ResourceOwner::LayerSurfaces);
    let sum = pools.total();
    assert_eq!(
        (
            sum.allocated_bytes,
            sum.used_bytes,
            sum.pinned_bytes,
            sum.evictable_bytes,
            sum.in_flight_bytes,
            sum.allocations,
        ),
        (
            owner.allocated_bytes,
            owner.used_bytes,
            owner.pinned_bytes,
            owner.evictable_bytes,
            owner.in_flight_bytes,
            owner.allocations,
        ),
        "{what}: class sums must equal owners.layer_surfaces: {pools:?}",
    );

    let layers = renderer.layers_fx();
    let count = |c: C| pools.class(c).allocations as usize;
    let active_tiles: usize = layers.tiled.active.iter().map(|al| al.tiles.len()).sum();
    assert_eq!(
        count(C::ActiveMonolithic),
        layers.targets.iter().flatten().count(),
        "{what}"
    );
    assert_eq!(count(C::ActiveTiled), active_tiles, "{what}");
    assert_eq!(
        count(C::RetainedMonolithic),
        layers.retained.len(),
        "{what}"
    );
    assert_eq!(
        count(C::RetainedTiled),
        layers.tiled.retained.len(),
        "{what}"
    );
    assert_eq!(count(C::Spare), layers.spare.len(), "{what}");
    let (proj, quad) = layers.slabs.buffer_bytes();
    assert_eq!(
        (
            pools.class(C::SharedSlabs).allocated_bytes,
            count(C::SharedSlabs)
        ),
        (proj + quad, usize::from(proj > 0) + usize::from(quad > 0)),
        "{what}: shared slabs",
    );
    let damage = renderer.retained_damage_residency();
    assert_eq!(
        (
            pools.class(C::RetainedDamage).allocated_bytes,
            count(C::RetainedDamage)
        ),
        (
            damage.map_or(0, |(bytes, _)| bytes),
            usize::from(damage.is_some())
        ),
        "{what}: retained damage",
    );
    pools
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn fresh_renderer_reports_empty_layer_surface_pools() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    let pools = capture(&renderer, "fresh");
    assert!(pools.is_empty(), "{pools:?}");
}

#[test]
fn residency_detail_round_trips_and_owner_samples_carry_no_breakdown() {
    assert_eq!(ResidencyDetail::default(), ResidencyDetail::Owners);
    for detail in [ResidencyDetail::Owners, ResidencyDetail::LayerPools] {
        assert_eq!(ResidencyDetail::from_u8(detail.as_u8()), detail);
    }
    assert_eq!(ResidencyDetail::from_u8(u8::MAX), ResidencyDetail::Owners);

    let mut snap = WindowResidency::new(1, 2);
    let mut pools = LayerSurfacePools::ZERO;
    add_ops(&mut LayerTally::new(
        snap.owner_mut(ResourceOwner::LayerSurfaces),
        Some(&mut pools),
    ));
    let owners = ResidencySample::owners(snap);
    assert_eq!((owners.residency(), owners.layer_pools()), (snap, None));
    assert!(
        owners.reconciles(),
        "nothing to reconcile without a breakdown"
    );
    let paired = ResidencySample::new(snap, Some(pools));
    assert_eq!(paired.layer_pools(), Some(pools));
    assert!(paired.reconciles());
    // Pools from another walk do not reconcile with these owners.
    let mut other = OwnerResidency::ZERO;
    let mut other_pools = LayerSurfacePools::ZERO;
    LayerTally::new(&mut other, Some(&mut other_pools)).add_pinned(
        LayerSurfaceClass::Spare,
        1,
        1,
        1,
    );
    assert!(!other_pools.reconciles_with(snap.owner(ResourceOwner::LayerSurfaces)));
}

/// `residency_sample` takes one walk at either detail; a fresh renderer reports a measured,
/// empty breakdown (`Some`, all zero), not an unavailable one (`None`).
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn residency_sample_is_one_walk_at_either_detail() {
    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let fresh = renderer.residency_sample(5, None, None, ResidencyDetail::LayerPools);
    assert_eq!(fresh.layer_pools(), Some(LayerSurfacePools::ZERO));
    assert!(fresh.reconciles());

    let mut atlas = crate::text::TextSystem::default().atlas;
    let burst: Vec<Instance> = (0..6)
        .flat_map(|i| isolated_group(i as f32 * 16.0))
        .collect();
    renderer.prepare(device, queue, &mut atlas, &burst, (128, 64));
    let pools = capture(&renderer, "sampled");
    let plain = renderer.residency_snapshot(5, None, None);
    let owners = renderer.residency_sample(5, None, None, ResidencyDetail::Owners);
    assert_eq!(owners, ResidencySample::owners(plain));
    let sampled = renderer.residency_sample(5, None, None, ResidencyDetail::LayerPools);
    assert_eq!(
        (sampled.residency(), sampled.layer_pools()),
        (plain, Some(pools))
    );
    assert!(sampled.reconciles() && !pools.is_empty());
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn live_reused_and_rested_layer_pools_reconcile_with_layer_surfaces() {
    use LayerSurfaceClass as C;

    let Some(gpu) = Gpu::test_headless_or_noop() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = crate::text::TextSystem::default().atlas;
    let images = crate::pixels::ImageAtlas::default();

    // 20 live isolated layers: 20 monolithic bases plus 2 shared slab buffers.
    let burst: Vec<Instance> = (0..20)
        .flat_map(|i| isolated_group(i as f32 * 16.0))
        .collect();
    renderer.prepare(device, queue, &mut atlas, &burst, (400, 64));
    let live = capture(&renderer, "live");
    let active = live.class(C::ActiveMonolithic);
    assert_eq!(active.allocations, 20, "{live:?}");
    assert!(active.allocated_bytes > 0 && active.pinned_bytes == active.allocated_bytes);
    assert_eq!(live.class(C::SharedSlabs).allocations, 2, "{live:?}");

    // 2 live layers: the targets the frame no longer draws move to the spare pool.
    let small: Vec<Instance> = (0..2)
        .flat_map(|i| isolated_group(i as f32 * 16.0))
        .collect();
    renderer.prepare(device, queue, &mut atlas, &small, (400, 64));
    let reused = capture(&renderer, "reused");
    assert_eq!(
        reused.class(C::ActiveMonolithic).allocations,
        2,
        "{reused:?}"
    );
    let spare = reused.class(C::Spare);
    assert_eq!(
        (spare.pinned_bytes, spare.used_bytes, spare.evictable_bytes),
        (0, 0, spare.allocated_bytes),
        "spare bases are evictable and hold no content",
    );

    // Rest: every class and the owner drop to zero.
    renderer.prepare(device, queue, &mut atlas, &[], (400, 64));
    renderer.give_back(true, &mut atlas.resident_caches, &images);
    let rested = capture(&renderer, "rested");
    assert!(rested.is_empty(), "{rested:?}");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn tiled_and_retained_cache_layer_pools_reconcile_with_layer_surfaces() {
    use crate::{Color, Cx, El, Env, Runtime, el};
    use LayerSurfaceClass as C;

    const W: u32 = 640;
    const H: u32 = 640;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let green = Color {
            r: 0.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        };
        let blue = Color {
            r: 0.1,
            g: 0.2,
            b: 0.9,
            a: 1.0,
        };
        el().size(W as f32, H as f32)
            .fill(Color {
                r: 0.0,
                g: 0.0,
                b: 0.0,
                a: 1.0,
            })
            // Oversized cached sheet: `Disposition::Tiled`.
            .child(
                el().absolute(0.0, 0.0)
                    .size(640.0, 6000.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.99)
                    .key("tiled-sheet")
                    .cache()
                    .fill(green)
                    .child(el().absolute(520.0, 520.0).size(80.0, 80.0).fill(green)),
            )
            // Small cached layer: one monolithic base.
            .child(
                el().absolute(16.0, 16.0)
                    .size(64.0, 64.0)
                    .motion(crate::Spring::NONE)
                    .opacity(0.99)
                    .key("mono-cache")
                    .cache()
                    .fill(blue)
                    .child(el().size(32.0, 32.0).fill(green)),
            )
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let out = Offscreen::new(device, W, H);
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    renderer.render_runtime_to_offscreen(device, queue, &out, &mut rt);
    let live = capture(&renderer, "tiled live");
    assert!(live.class(C::ActiveTiled).allocations > 0, "{live:?}");

    // A frame without layers parks every cached base and tile in the retained pools.
    renderer.prepare(device, queue, &mut rt.text.atlas, &[], (W, H));
    let retained = capture(&renderer, "tiled retained");
    assert_eq!(
        retained.class(C::ActiveTiled),
        OwnerResidency::ZERO,
        "{retained:?}"
    );
    assert!(
        retained.class(C::RetainedTiled).allocations > 0,
        "{retained:?}"
    );
    assert!(
        retained.class(C::RetainedMonolithic).allocations > 0,
        "{retained:?}"
    );
    let tiles = retained.class(C::RetainedTiled);
    assert_eq!(
        tiles.evictable_bytes, tiles.allocated_bytes,
        "retained tiles are evictable"
    );

    let images = crate::pixels::ImageAtlas::default();
    renderer.give_back(true, &mut rt.text.atlas.resident_caches, &images);
    let rested = capture(&renderer, "tiled rested");
    assert!(rested.is_empty(), "{rested:?}");
}

#[cfg(not(target_arch = "wasm32"))]
fn draw_armed(gpu: &Gpu, renderer: &mut Renderer, rt: &mut crate::Runtime<u8>, size: (u32, u32)) {
    let texture = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("layer-pools-damage-target"),
        size: rune_gpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format: OFFSCREEN_FORMAT,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT
            | rune_gpu::TextureUsages::COPY_SRC
            | rune_gpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let clear = rt.clear_color();
    renderer.set_fade_stops(rt.fade_stops());
    renderer.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut rt.text.atlas,
        &rt.instances,
        size,
    );
    let rects = [[10, 10, 52, 36]];
    renderer.arm_damage(
        &gpu.device,
        &gpu.queue,
        &rects,
        clear,
        size,
        OFFSCREEN_FORMAT,
        true,
    );
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut encoder, &view, clear);
    renderer.submit(&gpu.queue, encoder);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn retained_damage_texture_is_its_own_layer_surface_class() {
    use crate::{Color, Cx, El, Env, Runtime, el};
    use LayerSurfaceClass as C;

    fn view(_: &u8, _: &mut Cx<u8>) -> El {
        el().w_full()
            .h_full()
            .fill(Color {
                r: 0.12,
                g: 0.12,
                b: 0.14,
                a: 1.0,
            })
            .child(el().absolute(12.0, 12.0).size(48.0, 32.0).fill(Color {
                r: 0.2,
                g: 0.6,
                b: 0.9,
                a: 1.0,
            }))
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let size = (120u32, 64u32);
    let mut rt = Runtime::new(
        0u8,
        view,
        (size.0 as f32, size.1 as f32),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);

    // The first armed frame primes; the second allocates the retained damage texture.
    for _ in 0..3 {
        draw_armed(&gpu, &mut renderer, &mut rt, size);
    }
    assert!(renderer.has_retained_damage());
    let armed = capture(&renderer, "retained damage");
    let damage = armed.class(C::RetainedDamage);
    assert_eq!(damage.allocations, 1, "{armed:?}");
    assert!(
        damage.allocated_bytes >= u64::from(size.0) * u64::from(size.1) * 4,
        "{damage:?}"
    );
    assert_eq!(
        damage.evictable_bytes, damage.allocated_bytes,
        "native retained damage must be classified as evictable: {damage:?}"
    );
    assert_eq!(
        damage.pinned_bytes, 0,
        "native retained damage must not be pinned: {damage:?}"
    );
    assert_eq!(
        damage.used_bytes, damage.allocated_bytes,
        "current retained damage counts as used: {damage:?}"
    );

    {
        let core = rt.core_mut();
        renderer.give_back(true, &mut core.text.atlas.resident_caches, &core.images);
    }
    gpu.queue.submit(std::iter::empty());
    gpu.device
        .poll(rune_gpu::PollType::wait_indefinitely())
        .expect("rest retire poll");
    assert!(!renderer.has_retained_damage());
    let rested = capture(&renderer, "retained damage rested");
    assert_eq!(
        rested.class(C::RetainedDamage),
        OwnerResidency::ZERO,
        "{rested:?}"
    );
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn scroll_fade_blur_layer_portion_reconciles_and_keeps_blur_scratch_out() {
    use crate::{Color, Cx, El, Env, Runtime, ScrollFade, col, el, row};
    use LayerSurfaceClass as C;

    const W: u32 = 240;
    const H: u32 = 120;
    fn view(_: &(), _: &mut Cx<()>) -> El {
        let red = Color {
            r: 1.0,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        };
        let green = Color {
            r: 0.0,
            g: 1.0,
            b: 0.0,
            a: 1.0,
        };
        let fade = ScrollFade::strength(48.0)
            .with_end(ScrollFade::strength(16.0))
            .blur(7.7);
        el().size(W as f32, H as f32)
            .fill(Color {
                r: 0.05,
                g: 0.05,
                b: 0.08,
                a: 1.0,
            })
            .child(
                row()
                    .key("hscroll")
                    .size(W as f32, H as f32)
                    .scroll_x()
                    .scroll_fade(fade)
                    .children((0..20).map(|i| {
                        col()
                            .key(format!("col-{i}"))
                            .size(40.0, H as f32)
                            .child(el().size(40.0, 60.0).fill(red))
                            .child(el().size(40.0, 60.0).fill(green))
                    })),
            )
    }

    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    let mut rt = Runtime::new((), view, (W as f32, H as f32), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.update(|_, tx| tx.scroll_to_instant("hscroll", 120.0, 0.0));
    rt.frame(1.0 / 60.0);
    let target = Offscreen::new(&gpu.device, W, H);
    let mut renderer = Renderer::new(&gpu.device, OFFSCREEN_FORMAT);
    renderer.render_runtime_to_offscreen(&gpu.device, &gpu.queue, &target, &mut rt);

    let pools = capture(&renderer, "scroll fade blur");
    let sfb = pools.class(C::ScrollFadeBlur);
    assert!(
        sfb.allocations > 0,
        "scrolled strips must hold source textures: {pools:?}"
    );
    assert_eq!(
        (sfb.pinned_bytes, sfb.used_bytes),
        (sfb.allocated_bytes, sfb.allocated_bytes)
    );
    // Each strip keeps one source texture here and its 2 blur scratch allocations (tmp texture +
    // packed uniform buffer) plus 1 shared `quad_slab` in `BlurSurfaces`; no class counts scratch.
    let blur = renderer.residency().owner(ResourceOwner::BlurSurfaces);
    assert!(
        blur.allocations >= 2 * sfb.allocations + 1,
        "strip blur scratch must stay in BlurSurfaces: blur={blur:?} sfb={sfb:?}",
    );
}
