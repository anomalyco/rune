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

/// Visible idle rest (`give_back(false)`) drops `ui_shadow` (`0 B`) while keeping per-64-instance
/// `block_hashes`, so waking uploads only the changed block(s) without rebatching; hidden rest
/// (`give_back(true)`) releases both.
#[cfg(not(target_arch = "wasm32"))]
#[test]
fn give_back_visible_rest_drops_ui_shadow_and_wake_uploads_only_changed_blocks() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();
    let mut instances: Vec<Instance> = (0..4 * BLOCK).map(|i| square((i % 16) as f32 * 4.0, (i / 16) as f32 * 4.0)).collect();

    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    assert_eq!(renderer.uploads.ui_shadow.len(), 4 * BLOCK);
    assert_eq!(renderer.uploads.block_hashes.len(), 4);
    assert!(renderer.last_instances().is_some());
    let runs_after_init = renderer.uploads.batch_runs;

    // Visible idle rest drops the 128 B/instance UI shadow while retaining 24 B/block hashes.
    renderer.give_back(false, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.ui_shadow.capacity(), 0, "give_back(false) must drop ui_shadow");
    assert!(renderer.last_instances().is_none(), "give_back(false) clears UI Damage baseline");
    assert_eq!(renderer.uploads.block_hashes.len(), 4, "give_back(false) keeps compact block_hashes");

    // Wake with 1 instance changed in block 2: uploads only block 2 (64 instances), zero rebatch.
    instances[2 * BLOCK + 7].rect[0] += 1.0;
    let before = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &instances, SIZE);
    let after = renderer.uploads.stats();
    assert_eq!(after.writes - before.writes, 1, "wake writes only the single changed block");
    assert_eq!(after.bytes - before.bytes, (BLOCK * size_of::<Instance>()) as u64, "wake skips the 3 unchanged blocks");
    assert_eq!(renderer.uploads.batch_runs, runs_after_init, "position-only wake change must not rebatch");
    assert_eq!(renderer.uploads.ui_shadow.len(), 4 * BLOCK, "active UI frame restores shadow for subsequent Damage");

    // Hidden rest drops both `ui_shadow` and `block_hashes`.
    renderer.give_back(true, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.ui_shadow.capacity(), 0);
    assert_eq!(renderer.uploads.block_hashes.capacity(), 0);
    assert_eq!(renderer.uploads.gpu_len, 0);
}