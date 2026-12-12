use bytemuck::Zeroable;

use super::*;

const SIZE: (u32, u32) = (64, 32);

fn square(x: f32, y: f32) -> Instance {
    Instance { rect: [x, y, 8.0, 8.0], fill: [1.0, 0.0, 0.0, 1.0], clip: NO_CLIP, ..Zeroable::zeroed() }
}

#[test]
fn block_hash_finds_one_changed_bit_in_any_word() {
    let base: Vec<Instance> = (0..BLOCK).map(|i| square(i as f32, 0.0)).collect();
    let base_hash = hash_block_bytes(&base);
    assert_eq!(hash_block_bytes(&base.clone()), base_hash);
    assert_ne!(hash_block_bytes(&base[..BLOCK - 1]), base_hash, "length change must alter digest");
    for word in 0..size_of::<Instance>() / 4 {
        let mut mutated = base.clone();
        let words: &mut [u32] = bytemuck::cast_slice_mut(&mut mutated[BLOCK - 1..]);
        words[word] ^= 1 << 31;
        assert_ne!(hash_block_bytes(&mutated), base_hash, "missed bit flip in word {word}");
    }
}

#[test]
fn block_hash_takes_lists_at_any_word_offset() {
    let n = size_of::<Instance>() / 4;
    let words: Vec<u32> = (0..3 * n as u32 + 1).collect();
    let mut other = words.clone();
    for skip in [0, 1] {
        let a: &[Instance] = bytemuck::cast_slice(&words[skip..skip + 3 * n]);
        let h = hash_block_bytes(a);
        other[skip + 2 * n] ^= 1;
        assert_ne!(hash_block_bytes(bytemuck::cast_slice(&other[skip..skip + 3 * n])), h, "offset {skip}");
        other[skip + 2 * n] ^= 1;
        assert_eq!(hash_block_bytes(bytemuck::cast_slice(&other[skip..skip + 3 * n])), h, "restored offset {skip}");
    }
}

#[test]
fn block_batch_hash_tracks_only_batch_fields() {
    let mut a = vec![
        square(0.0, 0.0),
        Instance { params: [0.0, KIND_IMAGE, 0.0, 0.0], ..square(4.0, 0.0) },
        Instance { params: [0.0, KIND_GLYPH, 0.0, 1.0], uv: [0.0, 0.0, 18.0, 18.0], ..square(8.0, 0.0) },
    ];
    let h0 = hash_block_batch(&a);
    // Moving a rect or rotating a grayscale glyph must keep the batch digest identical.
    a[0].rect[0] = 24.0;
    a[2].params[0] = 1.25;
    assert_eq!(hash_block_batch(&a), h0);
    // Changing image page or glyph page must alter the batch digest.
    a[1].params[0] = 1.0;
    assert_ne!(hash_block_batch(&a), h0);
    a[1].params[0] = 0.0;
    a[2].params[2] = 1.0;
    assert_ne!(hash_block_batch(&a), h0);
}

/// Active UI frames keep `Baseline::Shadow` with zero block hashing; visible idle rest
/// (`give_back(false)`) lazily hashes once, drops the shadow (`0 B`), and clears cached
/// `loop_units` so waking uploads only the changed block(s) without rebatching or stale loop
/// culling bounds; hidden rest (`give_back(true)`) releases everything.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_visible_rest_drops_ui_shadow_and_wake_uploads_only_changed_blocks() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();
    let mut instances: Vec<Instance> = (0..4 * BLOCK).map(|i| square((i % 16) as f32 * 4.0, (i / 16) as f32 * 4.0)).collect();

    renderer.next_instances(1, None, &instances);
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK);
    assert_eq!(renderer.uploads.hash_block_capacity(), 0, "active UI frame computes zero block hashes");
    assert!(renderer.last_instances().is_some());
    let runs_after_init = renderer.uploads.batch_runs;

    // Seed cached `loop_units` via `arm_loop` so visible rest must invalidate it alongside shadow drop.
    instances[0].fill = [0.0, 1.0, 0.0, 1.0];
    renderer.arm_loop(device, queue, 1, &instances, &[0], [0.0, 0.0, 0.0, 1.0], SIZE, OFFSCREEN_FORMAT, true).expect("arm_loop populates loop_units");
    assert!(renderer.has_damage_loop_units());
    renderer.next_instances(1, Some(vec![0]), &instances);
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);

    // Visible idle rest lazily hashes once, drops the 128 B/instance shadow, and clears `loop_units`.
    renderer.give_back(false, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.shadow_capacity(), 0, "give_back(false) must drop ui_shadow");
    assert!(renderer.last_instances().is_none(), "give_back(false) clears UI Damage baseline");
    assert_eq!(renderer.uploads.hash_block_count(), 4, "give_back(false) keeps compact block digests");
    assert!(!renderer.has_damage_loop_units(), "give_back(false) must clear cached loop_units");

    // Wake with 1 instance changed in block 2: uploads only block 2 (64 instances), zero rebatch.
    instances[2 * BLOCK + 7].rect[0] += 1.0;
    let before = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after = renderer.uploads.stats();
    assert_eq!(after.writes - before.writes, 1, "wake writes only the single changed block");
    assert_eq!(after.bytes - before.bytes, (BLOCK * size_of::<Instance>()) as u64, "wake skips the 3 unchanged blocks");
    assert_eq!(renderer.uploads.batch_runs, runs_after_init, "position-only wake change must not rebatch");
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK, "active UI frame restores shadow for subsequent Damage");
    assert_eq!(renderer.uploads.hash_block_capacity(), 0, "returning to Shadow drops block digests");

    // Hidden rest drops both shadow and digests.
    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.shadow_capacity(), 0);
    assert_eq!(renderer.uploads.hash_block_capacity(), 0);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_unused_shadow_keeps_recent_shadow_and_demotes_after_quiet_threshold() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let mut instances: Vec<Instance> = (0..4 * BLOCK).map(|i| square((i % 16) as f32 * 4.0, (i / 16) as f32 * 4.0)).collect();

    let before_upload = crate::time::now();
    renderer.next_instances(1, None, &instances);
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let runs_after_init = renderer.uploads.batch_runs;

    // Active streaming/animating (< SHADOW_QUIET_AFTER): shadow stays resident.
    assert!(!renderer.uploads.trim_unused_shadow(before_upload + SHADOW_QUIET_AFTER / 2));
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK);
    assert_eq!(renderer.uploads.hash_block_capacity(), 0);
    assert!(renderer.last_instances().is_some());

    // A follow-up UI upload refreshes `last_used` and delays quiet demotion.
    instances[0].rect[0] += 1.0;
    let before_second = crate::time::now();
    renderer.next_instances(2, None, &instances);
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after_second = crate::time::now();
    assert!(!renderer.uploads.trim_unused_shadow(before_second + SHADOW_QUIET_AFTER / 2));
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK);

    // Quiet active period (>= SHADOW_QUIET_AFTER): demotes Shadow -> Hashes once and drops shadow.
    assert!(renderer.uploads.trim_unused_shadow(after_second + SHADOW_QUIET_AFTER));
    assert_eq!(renderer.uploads.shadow_capacity(), 0, "quiet active trim must drop UI shadow");
    assert!(renderer.last_instances().is_none());
    assert_eq!(renderer.uploads.hash_block_count(), 4);
    assert!(!renderer.uploads.trim_unused_shadow(after_second + SHADOW_QUIET_AFTER * 2), "already demoted");

    // First identical no-op UI wake redraw (e.g. OS expose) stays in compact Hashes (0 B shadow).
    let before_noop1 = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after_noop1 = renderer.uploads.stats();
    assert_eq!(after_noop1.writes - before_noop1.writes, 0, "first identical wake writes 0 blocks");
    assert_eq!(renderer.uploads.shadow_capacity(), 0, "single no-op wake stays in Hashes");
    assert_eq!(renderer.uploads.hash_block_count(), 4);

    // Second consecutive identical UI frame restores Shadow (still 0 GPU writes) so continuous
    // animations or image-atlas updates regain partial Damage.
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after_noop2 = renderer.uploads.stats();
    assert_eq!(after_noop2.writes - after_noop1.writes, 0, "second identical wake writes 0 blocks");
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK, "second consecutive UI frame restores Shadow");

    // Re-demote cleanly, then mutate 1 instance: uploads only that block with zero rebatch.
    let after_restore = crate::time::now();
    assert!(renderer.uploads.trim_unused_shadow(after_restore + SHADOW_QUIET_AFTER));
    assert_eq!(renderer.uploads.shadow_capacity(), 0);
    instances[BLOCK + 3].rect[0] += 2.0;
    let before = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after = renderer.uploads.stats();
    assert_eq!(after.writes - before.writes, 1, "post-demotion upload writes only the single changed block");
    assert_eq!(after.bytes - before.bytes, (BLOCK * size_of::<Instance>()) as u64);
    assert_eq!(renderer.uploads.batch_runs, runs_after_init, "position-only update must not rebatch");
    assert_eq!(renderer.uploads.shadow_len(), 4 * BLOCK);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn active_trim_unused_shrinks_oversized_shadow_drops_promoted_and_shrinks_instance_buffer() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();

    let mut peak: Vec<Instance> = (0..8_192)
        .map(|i| square((i % 64) as f32, (i / 64) as f32))
        .collect();
    let unit_img = |x: f32| Instance {
        rect: [x, 4.0, 16.0, 16.0],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, 0.0, 1.0],
        uv: [0.0, 0.0, 16.0, 16.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    };
    peak[100] = unit_img(4.0);
    peak[500] = unit_img(24.0);

    renderer.prepare_ui(device, queue, &mut atlas, &peak, SIZE);
    assert!(renderer.uploads.shadow_capacity() >= 8_192);
    assert_eq!(renderer.instances.capacity(), 8_192);
    assert!(
        renderer.uploads.promoted_capacity() >= 401 && renderer.uploads.promoted_capacity() < 2_048,
        "promoted scratch should span only [100..=500], got cap {}",
        renderer.uploads.promoted_capacity(),
    );

    // Active workload settles to 1024 instances (< SHADOW_QUIET_AFTER): shadow trims burst slack
    // down to 1.0625x warm headroom and promoted scratch drops to 0 without demoting Shadow -> Hashes.
    let steady: Vec<Instance> = (0..1_024).map(|i| square((i % 32) as f32, (i / 32) as f32)).collect();
    renderer.prepare_ui(device, queue, &mut atlas, &steady, SIZE);
    assert_eq!(renderer.uploads.shadow_len(), 1_024);
    assert!(renderer.uploads.shadow_capacity() >= 8_192);

    assert!(
        !renderer.uploads.trim_unused_shadow(crate::time::now()),
        "active shadow must not demote before SHADOW_QUIET_AFTER",
    );
    assert_eq!(renderer.uploads.shadow_len(), 1_024);
    assert!(
        renderer.uploads.shadow_capacity() <= 1_150,
        "oversized active shadow must trim burst slack to 1.0625x headroom, got cap {}",
        renderer.uploads.shadow_capacity(),
    );
    assert_eq!(renderer.uploads.promoted_capacity(), 0, "active trim must drop promoted scratch");

    // Full Renderer::trim_unused shrinks the 8x oversized GPU instance buffer (8192 -> 1024)
    // and forgets the baseline so the next active frame repopulates cleanly.
    renderer.trim_unused(&mut atlas.resident_caches, &images);
    assert_eq!(renderer.instances.capacity(), 1_024);
    assert_eq!(renderer.uploads.shadow_capacity(), 0);

    renderer.prepare_ui(device, queue, &mut atlas, &steady, SIZE);
    assert_eq!(renderer.uploads.shadow_len(), 1_024);
    assert_eq!(renderer.instances.capacity(), 1_024);

    // Calling trim_unused again at the same size must not thrash below 1024 (4x hysteresis).
    renderer.trim_unused(&mut atlas.resident_caches, &images);
    assert_eq!(renderer.instances.capacity(), 1_024);

    // Out-of-sight give_back(true) clears count/batches and shrinks the instance buffer to its
    // 256-slot floor so `count <= instances.capacity()` always holds.
    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.count, 0);
    assert!(renderer.image_batches.is_empty());
    assert!(renderer.effects.is_empty());
    assert_eq!(renderer.instances.capacity(), 256);
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn trim_unused_fourth_quiet_tick_preserves_direct_draw_and_shrinks_on_next_prepare() {
    let Some(gpu) = Gpu::test_headless() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();

    // Grow `self.instances` to 1 MiB (8,192 slots), then settle at 2,400 red squares (300 KiB,
    // 2x..4x cooldown band) covering pixel (4, 4).
    let peak: Vec<Instance> = (0..6_000).map(|_| square(0.0, 0.0)).collect();
    renderer.prepare_ui(device, queue, &mut atlas, &peak, SIZE);
    assert_eq!(renderer.instances.capacity(), 8_192);

    let steady: Vec<Instance> = (0..2_400).map(|_| square(0.0, 0.0)).collect();
    renderer.prepare_ui(device, queue, &mut atlas, &steady, SIZE);
    assert_eq!(renderer.instances.capacity(), 8_192);

    let draw_and_sample = |renderer: &Renderer| -> [u8; 3] {
        let target = Offscreen::new(device, SIZE.0, SIZE.1);
        let mut encoder = device.create_command_encoder(&Default::default());
        renderer.draw(&mut encoder, &target.view, [0.0, 0.0, 0.0, 1.0]);
        target.copy(&mut encoder);
        renderer.submit(queue, encoder);
        let out = target.read(device);
        let o = (4 * SIZE.0 as usize + 4) * 4;
        [out[o], out[o + 1], out[o + 2]]
    };

    // Four consecutive quiet trim ticks arm `ReadyToShrink` without replacing the populated GPU
    // buffer, so an immediate `draw()` without `prepare()` still renders live red pixels.
    for tick in 1..=4 {
        renderer.trim_unused(&mut atlas.resident_caches, &images);
        assert_eq!(
            renderer.instances.capacity(),
            8_192,
            "tick {tick}: live buffer must stay intact until next prepare()",
        );
    }
    let after_trim_px = draw_and_sample(&renderer);
    assert!(
        after_trim_px[0] > 230 && after_trim_px[1] < 15 && after_trim_px[2] < 15,
        "direct draw() after 4th quiet trim must still render live red geometry, got {after_trim_px:?}",
    );

    // Next prepare() executes the deferred 2x shrink (8,192 -> 4,096) right before uploading,
    // and subsequent draw() renders the exact same red pixels without thrashing on repeat trim.
    renderer.prepare_ui(device, queue, &mut atlas, &steady, SIZE);
    assert_eq!(renderer.instances.capacity(), 4_096);
    let after_prepare_px = draw_and_sample(&renderer);
    assert!(
        after_prepare_px[0] > 230 && after_prepare_px[1] < 15 && after_prepare_px[2] < 15,
        "draw() after deferred 2x shrink + prepare() must render red geometry, got {after_prepare_px:?}",
    );
    renderer.trim_unused(&mut atlas.resident_caches, &images);
    assert_eq!(renderer.instances.capacity(), 4_096);
}

#[test]
fn shadow_diff_early_skip_and_classify_shadow_span_preserve_flags_and_image_scan() {
    let base: Vec<Instance> = (0..4 * BLOCK)
        .map(|i| square((i % 16) as f32 * 8.0, (i / 16) as f32 * 8.0))
        .collect();
    let mut next = base.clone();
    // Mutate across all 4 blocks with `occ_valid = false` and empty layer scopes so
    // `classify_shadow_span_counted` skips redundant 128 B `same()` comparisons.
    for idx in (0..next.len()).step_by(BLOCK) {
        next[idx].rect[0] += 3.0;
    }
    let mut held_empty_scopes = base.clone();
    let mut held_with_scope = base.clone();
    let (out_empty, cmp_empty) = diff_shadow_with(
        &mut held_empty_scopes,
        &next,
        false,
        Some(&[]),
        0,
        |_, _| {},
    );
    let (out_scoped, cmp_scoped) = diff_shadow_with(
        &mut held_with_scope,
        &next,
        false,
        Some(&[(240, 255)]),
        0,
        |_, _| {},
    );
    assert!(!out_empty.rebatch && !out_empty.layer_structure_changed && !out_empty.layers_touched);
    assert!(out_empty.invalidate_occlusion);
    assert!(same(&held_empty_scopes, &next));
    assert!(
        cmp_empty < cmp_scoped,
        "empty-scope early skip must compare strictly fewer slots than scoped diff ({cmp_empty} vs {cmp_scoped})"
    );
    assert_eq!(out_scoped.uploaded_instances, out_empty.uploaded_instances);

    // Direct `classify_shadow_span` check: empty scopes + invalidated occlusion still detects
    // a newly introduced `Kind::Layer`, sets all 4 flags, and exits immediately at `offset + 1`.
    let mut with_layer = base.clone();
    with_layer[12] = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    let mut outcome = DiffOutcome {
        invalidate_occlusion: true,
        ..DiffOutcome::default()
    };
    let scan = block_hash::classify_shadow_span(&base, &with_layer, 0..BLOCK, &[], &mut outcome);
    assert!(
        outcome.invalidate_occlusion
            && outcome.layers_touched
            && outcome.rebatch
            && outcome.layer_structure_changed
    );
    assert_eq!(
        scan,
        image_fast::SpanImageScan::Prefix {
            scanned: 13,
            bounds: None,
        }
    );
}
