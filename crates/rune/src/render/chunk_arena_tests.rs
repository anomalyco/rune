//! Unit, runtime-emission, and GPU parity tests for persistent per-chunk GPU upload slices
//! (`ChunkArena`, `Renderer::prepare_chunks`, `Runtime::draw_chunks`).

#![forbid(unsafe_code)]

use bytemuck::Zeroable as _;
use rune_paint::{
    Instance, KIND_GLYPH, KIND_LAYER, KIND_LAYER_END, KIND_RECT, KIND_SHADOW, NO_CLIP, SpatialNode,
};
use rune_runtime::runtime::paint::spatial::{spatial_nodes_enabled, with_spatial_nodes_enabled};

use super::upload::Uploads;
use super::upload::chunks::{
    BUDGET_EVICT_FRAMES, COMPACT_MIN_CAP, ChunkArena, EVICT_BUDGET_CAP, MIN_CHUNK_CAP,
    POW2_BUCKET_MAX, STALE_EVICT_FRAMES, bucket_capacity,
};
use super::{DrawChunkRef, Gpu, Offscreen, Renderer};
use crate::pixels::ImageAtlas;
use crate::text::TextSystem;
use crate::{Color, Cx, El, Env, Icon, Runtime, ScrollSpec, col, el};

const CLEAR: [f32; 4] = [0.05, 0.07, 0.11, 1.0];

const TEST_ICON: Icon = Icon {
    name: "chunk_arena_test_tri",
    view: 16.0,
    body: r#"<path d="M2 14 L8 2 L14 14 Z" fill="currentColor"/>"#,
};

fn rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill,
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn bordered_rect(x: f32, y: f32, w: f32, h: f32, fill: [f32; 4], border: [f32; 4]) -> Instance {
    Instance {
        radii: [6.0; 4],
        border,
        params: [2.0, KIND_RECT, 0.0, 1.0],
        ..rect(x, y, w, h, fill)
    }
}

fn shadow(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        radii: [6.0; 4],
        fill: [0.0, 0.0, 0.0, 0.45],
        params: [0.0, KIND_SHADOW, 4.0, 1.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn gray_glyph(x: f32, y: f32, uv: [f32; 2], page: f32, fill: [f32; 4]) -> Instance {
    Instance {
        rect: [x, y, 16.0, 16.0],
        fill,
        params: [0.0, KIND_GLYPH, page, 1.0],
        uv: [uv[0], uv[1], 0.0, 0.0],
        clip: NO_CLIP,
        ..Instance::zeroed()
    }
}

fn seed_text() -> (TextSystem, [f32; 2], f32) {
    let mut text = TextSystem::new(&[], ("Inter", "Inter"));
    text.begin_frame();
    let q = text
        .icon_quad(&TEST_ICON, 16, [0.0, 0.0])
        .expect("seed icon glyph");
    (text, q.atlas_uv(), q.atlas_page() as f32)
}

fn draw_once(gpu: &Gpu, renderer: &Renderer, target: &Offscreen) -> Vec<u8> {
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    renderer.draw(&mut enc, &target.view, CLEAR);
    target.copy(&mut enc);
    renderer.submit(&gpu.queue, enc);
    target.read(&gpu.device)
}

fn diff_count(a: &[u8], b: &[u8]) -> usize {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).filter(|(x, y)| x != y).count()
}

fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn set_scroll_y(rt: &mut Runtime<u32>, key: &str, y: f64) {
    let id = rt
        .core()
        .tree
        .nodes
        .iter()
        .find(|n| n.key.as_deref() == Some(key))
        .unwrap_or_else(|| panic!("missing scroll node {key:?}"))
        .id;
    rt.core_mut()
        .scroll
        .scrolls
        .get_mut(&id)
        .unwrap_or_else(|| panic!("missing scroll state {key:?}"))
        .offset = y;
}

#[test]
fn chunk_arena_unused_is_zero_heap_and_bucket_rounding() {
    let uploads = Uploads::default();
    assert!(!uploads.is_chunk_mode_active());
    assert!(!uploads.has_chunk_arena());

    let arena = ChunkArena::new(0);
    assert_eq!(arena.heap_bytes(), 0);
    assert_eq!(arena.slot_count(), 0);
    assert_eq!(arena.total_cap(), 0);
    assert!(!arena.is_active());

    assert_eq!(bucket_capacity(0), 0);
    assert_eq!(bucket_capacity(1), MIN_CHUNK_CAP);
    assert_eq!(bucket_capacity(16), MIN_CHUNK_CAP);
    assert_eq!(bucket_capacity(17), 32);
    assert_eq!(bucket_capacity(513), POW2_BUCKET_MAX);
    assert_eq!(bucket_capacity(POW2_BUCKET_MAX), POW2_BUCKET_MAX);
    assert_eq!(bucket_capacity(1_025), 1_536);
    assert_eq!(bucket_capacity(1_536), 2_048);
    assert_eq!(bucket_capacity(2_048), 2_560);
    assert_eq!(bucket_capacity(u32::MAX), u32::MAX);
}

#[test]
fn chunk_arena_alloc_grow_coalesce_left_right_both_and_tail_trim() {
    let mut arena = ChunkArena::new(0);
    arena.advance_frame();

    let a = arena.alloc_range(16).expect("a");
    let b = arena.alloc_range(16).expect("b");
    let c = arena.alloc_range(16).expect("c");
    let d = arena.alloc_range(16).expect("d sentinel");
    assert_eq!((a, b, c, d), (0, 16, 32, 48));
    assert_eq!(arena.total_cap(), 64);

    // Coalesce right: free b, then free a -> (0, 32).
    arena.free_range(b, 16);
    assert_eq!(arena.free_list(), &[(16, 16)]);
    arena.free_range(a, 16);
    assert_eq!(arena.free_list(), &[(0, 32)]);
    assert_eq!(arena.free_instances(), 32);

    // Re-alloc a and b from best-fit free list without growing total_cap.
    assert_eq!(arena.alloc_range(16), Some(0));
    assert_eq!(arena.alloc_range(16), Some(16));
    assert_eq!(arena.free_list(), &[]);
    assert_eq!(arena.total_cap(), 64);

    // Coalesce both: free a and c, then free b -> (0, 48).
    arena.free_range(a, 16);
    arena.free_range(c, 16);
    assert_eq!(arena.free_list(), &[(0, 16), (32, 16)]);
    arena.free_range(b, 16);
    assert_eq!(arena.free_list(), &[(0, 48)]);
    assert_eq!(arena.free_instances(), 48);

    // Coalesce left + tail trim: free d -> collapses total_cap back to 0.
    arena.free_range(d, 16);
    assert_eq!(arena.free_list(), &[]);
    assert_eq!(arena.free_instances(), 0);
    assert_eq!(arena.total_cap(), 0);

    // place_chunk hit, in-place reuse within bucket, and grow-relocate past bucket.
    assert_eq!(arena.place_chunk(10, 8, 1), Some((0, true)));
    assert_eq!(arena.place_chunk(20, 8, 1), Some((16, true)));
    assert_eq!(arena.place_chunk(10, 8, 1), Some((0, false)));
    assert_eq!(arena.place_chunk(10, 16, 2), Some((0, true)));
    let (new_off, dirty) = arena.place_chunk(10, 20, 3).expect("grow");
    assert!(dirty);
    assert_eq!(new_off, 32);
    assert_eq!(arena.slot(10).expect("slot 10").cap, 32);
    assert_eq!(arena.free_list(), &[(0, 16)]);
}

#[test]
fn chunk_arena_eviction_compaction_and_atlas_reset_epoch() {
    let mut arena = ChunkArena::new(3);
    arena.advance_frame(); // frame 1
    assert_eq!(arena.place_chunk(1, 5_000, 1), Some((0, true)));
    let cap1 = arena.slot(1).expect("slot 1").cap;
    assert_eq!(arena.place_chunk(2, 16, 1), Some((cap1, true)));
    let total = arena.total_cap();
    assert!(total > COMPACT_MIN_CAP - 2_000);
    assert!(cap1 > 6_000);

    // Refresh only chunk 2 for STALE_EVICT_FRAMES frames; chunk 1 survives at exact boundary.
    for _ in 0..STALE_EVICT_FRAMES {
        arena.advance_frame();
        assert_eq!(arena.place_chunk(2, 16, 1).map(|x| x.1), Some(false));
        assert_eq!(arena.evict_stale(), 0);
    }
    // One more frame crosses last_used_frame + 60 < frame -> chunk 1 evicted.
    arena.advance_frame();
    assert_eq!(arena.place_chunk(2, 16, 1).map(|x| x.1), Some(false));
    assert_eq!(arena.evict_stale(), 1);
    assert!(arena.slot(1).is_none());
    assert_eq!(arena.free_instances(), cap1);

    // Compaction checks total_cap > 8192, free * 2 > total_cap, and outstanding_encoders == 0.
    let mut big = ChunkArena::new(3);
    big.advance_frame();
    let _ = big.place_chunk(1, 7_000, 1).expect("big 1");
    let big_cap1 = big.slot(1).expect("big slot 1").cap;
    let _ = big.place_chunk(2, 16, 1).expect("big 2 sentinel");
    assert!(big.total_cap() > COMPACT_MIN_CAP);
    assert!(!big.should_compact(0));
    assert_eq!(big.place_chunk(1, 0, 2), Some((0, false)));
    assert_eq!(big.free_instances(), big_cap1);
    assert!(
        !big.should_compact(1),
        "must not compact with outstanding encoder"
    );
    assert!(big.should_compact(0));
    assert!(big.compact_if_needed(0));
    assert_eq!(big.slot_count(), 0);
    assert_eq!(big.total_cap(), 0);

    // Tightened eviction once total_cap exceeds EVICT_BUDGET_CAP.
    let mut huge = ChunkArena::new(0);
    huge.advance_frame(); // frame 1
    let _ = huge.place_chunk(1, EVICT_BUDGET_CAP, 1).expect("huge");
    let _ = huge.place_chunk(2, 16, 1).expect("sentinel");
    assert!(huge.total_cap() > EVICT_BUDGET_CAP);
    for _ in 0..BUDGET_EVICT_FRAMES {
        huge.advance_frame();
        assert_eq!(huge.place_chunk(2, 16, 1).map(|x| x.1), Some(false));
        assert_eq!(huge.evict_stale(), 0);
    }
    huge.advance_frame();
    assert_eq!(huge.place_chunk(2, 16, 1).map(|x| x.1), Some(false));
    assert_eq!(huge.evict_stale(), 1);

    // Atlas resets bump epoch and invalidate hits.
    let mut ep = ChunkArena::new(5);
    ep.advance_frame();
    let _ = ep.place_chunk(7, 4, 99).expect("ep");
    let e0 = ep.epoch();
    assert!(!ep.sync_atlas_resets(5));
    assert_eq!(ep.epoch(), e0);
    assert!(ep.sync_atlas_resets(6));
    assert_ne!(ep.epoch(), e0);
    assert_eq!(ep.place_chunk(7, 4, 99).map(|x| x.1), Some(true));
}

#[test]
fn runtime_draw_chunks_pure_scroll_and_dirty_sibling() {
    fn view(counter: &u32, _: &mut Cx<u32>) -> El {
        let footer_color = if *counter % 2 == 0 {
            rgb(0.2, 0.4, 0.8)
        } else {
            rgb(0.8, 0.3, 0.2)
        };
        col()
            .size(160.0, 140.0)
            .child(
                col()
                    .key("vp")
                    .size(160.0, 100.0)
                    .scroll(ScrollSpec::default())
                    .children((0..20).map(|i| {
                        el().size(160.0, 24.0).shrink_by(0.0).fill(rgb(
                            0.1 + 0.03 * i as f32,
                            0.5,
                            0.6,
                        ))
                    })),
            )
            .child(el().key("footer").size(160.0, 40.0).fill(footer_color))
    }

    with_spatial_nodes_enabled(false, || {
        assert!(!spatial_nodes_enabled());
        let mut rt = Runtime::new(0u32, view, (160.0, 140.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert!(rt.draw_chunks().is_empty());
        assert_eq!(rt.core().paint.spatial.heap_bytes(), 0);
    });

    with_spatial_nodes_enabled(true, || {
        let mut rt = Runtime::new(0u32, view, (160.0, 140.0), Env::new(true, 1.0));
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.spatial_nodes().len(), 2);
        let initial = rt.draw_chunks().to_vec();
        assert!(initial.len() >= 2, "expected scrollport and chrome chunks");
        let covered: usize = initial.iter().map(|c| c.range.len()).sum();
        assert_eq!(covered, rt.instances.len());
        let scroll_chunk = initial
            .iter()
            .find(|c| c.spatial_id == 1)
            .expect("scrollport chunk")
            .clone();

        // Pure scroll keeps chunks and revisions completely untouched.
        let hits_before = rt.core().paint.spatial.fast_scroll_hits;
        let builds_before = rt.core().paint.spatial.full_builds;
        set_scroll_y(&mut rt, "vp", 20.0);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.core().paint.spatial.fast_scroll_hits, hits_before + 1);
        assert_eq!(rt.core().paint.spatial.full_builds, builds_before);
        assert_eq!(rt.draw_chunks(), initial.as_slice());

        // Mutating sibling footer preserves scrollport chunk_id and revision.
        rt.state = 1;
        rt.invalidate();
        rt.frame(1.0 / 60.0);
        let after = rt.draw_chunks().to_vec();
        let scroll_after = after
            .iter()
            .find(|c| c.spatial_id == 1)
            .expect("scrollport chunk after sibling edit");
        assert_eq!(scroll_after.chunk_id, scroll_chunk.chunk_id);
        assert_eq!(scroll_after.revision, scroll_chunk.revision);
        assert_ne!(
            after, initial,
            "dirty sibling footer must bump its revision"
        );
    });
}

#[test]
fn prepare_chunks_gpu_parity_pure_scroll_dirty_chunk_and_fallback() {
    let Some(gpu) = Gpu::test_headless() else {
        return;
    };
    rune_render_fx::layers::register_layer_effects();
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let size = (256u32, 192u32);
    let target = Offscreen::with_format(&gpu.device, size.0, size.1, format);
    let images = ImageAtlas::default();

    let make_renderer = || {
        let mut r = Renderer::try_create(&gpu.device, format, false).expect("renderer");
        r.set_srgb_blend(true);
        r.set_compact_glyphs_enabled(false);
        r.uploads.retain_cpu_for_handover = true;
        r.pinned_building.cancel_and_join();
        r.pinned = Some(Vec::new());
        r
    };

    let (mut text_flat, uv, page) = seed_text();
    let (mut text_chunk, _, _) = seed_text();

    let chunk_header = vec![
        rect(0.0, 0.0, 256.0, 192.0, CLEAR),
        bordered_rect(
            8.0,
            8.0,
            100.0,
            28.0,
            [0.2, 0.35, 0.7, 1.0],
            [0.9, 0.85, 0.3, 1.0],
        ),
    ];
    let chunk_scroll = vec![
        shadow(16.0, 52.0, 84.0, 44.0).with_spatial_id(1),
        rect(16.0, 52.0, 84.0, 44.0, [0.25, 0.62, 0.38, 1.0]).with_spatial_id(1),
        gray_glyph(28.0, 64.0, uv, page, [0.95, 0.95, 0.98, 1.0]).with_spatial_id(1),
        bordered_rect(
            116.0,
            52.0,
            72.0,
            44.0,
            [0.68, 0.28, 0.26, 1.0],
            [1.0, 1.0, 1.0, 1.0],
        )
        .with_spatial_id(1),
    ];
    let mut chunk_footer = vec![rect(8.0, 148.0, 240.0, 32.0, [0.16, 0.18, 0.24, 1.0])];

    let mut nodes = [
        SpatialNode::IDENTITY,
        SpatialNode {
            offset: [12.0, 6.0],
            opacity: 1.0,
            meta: 0,
            clip: [8.0, 44.0, 248.0, 140.0],
            fade: [0; 4],
        },
    ];

    let flatten = |a: &[Instance], b: &[Instance], c: &[Instance]| {
        let mut all = Vec::with_capacity(a.len() + b.len() + c.len());
        all.extend_from_slice(a);
        all.extend_from_slice(b);
        all.extend_from_slice(c);
        all
    };

    let mut r_flat = make_renderer();
    let mut r_chunk = make_renderer();
    assert!(!r_chunk.has_chunk_arena());
    assert!(!r_chunk.is_chunk_mode_active());

    // Frame 1: initial multi-chunk upload matches flat prepare_ui 0 bytes diff.
    let all1 = flatten(&chunk_header, &chunk_scroll, &chunk_footer);
    r_flat.set_spatial_nodes(&nodes);
    r_flat.prepare_ui(&gpu.device, &gpu.queue, &mut text_flat.atlas, &all1, size);
    let px_flat1 = draw_once(&gpu, &r_flat, &target);

    let refs1 = [
        DrawChunkRef {
            chunk_id: 1,
            revision: 1,
            spatial_id: 0,
            instances: &chunk_header,
        },
        DrawChunkRef {
            chunk_id: 2,
            revision: 1,
            spatial_id: 1,
            instances: &chunk_scroll,
        },
        DrawChunkRef {
            chunk_id: 3,
            revision: 1,
            spatial_id: 0,
            instances: &chunk_footer,
        },
    ];
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs1,
        size,
    );
    assert!(r_chunk.has_chunk_arena());
    assert!(r_chunk.is_chunk_mode_active());
    let px_chunk1 = draw_once(&gpu, &r_chunk, &target);
    assert_eq!(
        diff_count(&px_chunk1, &px_flat1),
        0,
        "frame 1 parity mismatch"
    );

    // Frame 2: pure scroll -> 0 B chunk upload, 48 B spatial upload, 3 hits, 0 misses.
    r_chunk.reset_chunk_arena_stats();
    nodes[1].offset = [-10.0, 22.0];
    r_flat.set_spatial_nodes(&nodes);
    let px_flat2 = draw_once(&gpu, &r_flat, &target);

    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs1,
        size,
    );
    let s_scroll = r_chunk.chunk_arena_stats();
    assert_eq!(s_scroll.chunk_hits, 3);
    assert_eq!(s_scroll.chunk_misses, 0);
    assert_eq!(s_scroll.chunk_bytes_uploaded, 0);
    assert_eq!(s_scroll.spatial_bytes_uploaded, 48);
    let px_chunk2 = draw_once(&gpu, &r_chunk, &target);
    assert_eq!(
        diff_count(&px_chunk2, &px_flat2),
        0,
        "pure scroll parity mismatch"
    );
    assert_ne!(
        px_chunk2, px_chunk1,
        "pure scroll must move scrolled pixels"
    );

    // Frame 3: draw-without-prepare picks up 48 B spatial update with 0 B chunk upload.
    r_chunk.reset_chunk_arena_stats();
    nodes[1].offset = [4.0, -8.0];
    r_flat.set_spatial_nodes(&nodes);
    let px_flat3 = draw_once(&gpu, &r_flat, &target);
    r_chunk.set_spatial_nodes(&nodes);
    let s_dwp = r_chunk.chunk_arena_stats();
    assert_eq!(s_dwp.chunk_bytes_uploaded, 0);
    assert_eq!(s_dwp.spatial_bytes_uploaded, 48);
    let px_chunk3 = draw_once(&gpu, &r_chunk, &target);
    assert_eq!(
        diff_count(&px_chunk3, &px_flat3),
        0,
        "draw-without-prepare parity mismatch"
    );

    // Frame 4: mutate only footer chunk -> 2 hits, 1 miss, only footer bytes uploaded.
    r_chunk.reset_chunk_arena_stats();
    chunk_footer[0].fill = [0.85, 0.25, 0.55, 1.0];
    let all4 = flatten(&chunk_header, &chunk_scroll, &chunk_footer);
    r_flat.prepare_ui(&gpu.device, &gpu.queue, &mut text_flat.atlas, &all4, size);
    let px_flat4 = draw_once(&gpu, &r_flat, &target);

    let refs4 = [
        DrawChunkRef {
            chunk_id: 1,
            revision: 1,
            spatial_id: 0,
            instances: &chunk_header,
        },
        DrawChunkRef {
            chunk_id: 2,
            revision: 1,
            spatial_id: 1,
            instances: &chunk_scroll,
        },
        DrawChunkRef {
            chunk_id: 3,
            revision: 2,
            spatial_id: 0,
            instances: &chunk_footer,
        },
    ];
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs4,
        size,
    );
    let s_dirty = r_chunk.chunk_arena_stats();
    assert_eq!(s_dirty.chunk_hits, 2);
    assert_eq!(s_dirty.chunk_misses, 1);
    assert_eq!(
        s_dirty.chunk_bytes_uploaded,
        (chunk_footer.len() * std::mem::size_of::<Instance>()) as u64
    );
    assert_eq!(s_dirty.spatial_bytes_uploaded, 0);
    let px_chunk4 = draw_once(&gpu, &r_chunk, &target);
    assert_eq!(
        diff_count(&px_chunk4, &px_flat4),
        0,
        "dirty chunk parity mismatch"
    );

    // Frame 5: atlas.resets() forces an identical cached chunk (same id, revision, len) to re-upload.
    let rect_only = [rect(10.0, 10.0, 40.0, 40.0, [0.3, 0.7, 0.9, 1.0])];
    let refs_reset = [DrawChunkRef {
        chunk_id: 1,
        revision: 1,
        spatial_id: 0,
        instances: &rect_only,
    }];
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs_reset,
        size,
    );
    r_chunk.reset_chunk_arena_stats();
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs_reset,
        size,
    );
    assert_eq!(r_chunk.chunk_arena_stats().chunk_hits, 1);
    assert_eq!(r_chunk.chunk_arena_stats().chunk_misses, 0);
    r_chunk.reset_chunk_arena_stats();
    let resets_before = text_chunk.atlas.resets();
    text_chunk.atlas.release_masks();
    assert!(text_chunk.atlas.resets() > resets_before);
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs_reset,
        size,
    );
    let s_reset = r_chunk.chunk_arena_stats();
    assert_eq!(s_reset.chunk_hits, 0);
    assert_eq!(s_reset.chunk_misses, 1);

    // Frame 6: Kind::Layer triggers clean fallback to flat prepare_ui.
    let with_layer = [
        Instance {
            params: [0.0, KIND_LAYER, 0.0, 0.5],
            rect: [0.0, 0.0, 32.0, 32.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
        rect(4.0, 4.0, 24.0, 24.0, [0.9, 0.1, 0.1, 1.0]),
        Instance {
            params: [0.0, KIND_LAYER_END, 0.0, 0.0],
            clip: NO_CLIP,
            ..Instance::zeroed()
        },
    ];
    let refs_layer = [DrawChunkRef {
        chunk_id: 9,
        revision: 1,
        spatial_id: 0,
        instances: &with_layer,
    }];
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs_layer,
        size,
    );
    assert!(!r_chunk.is_chunk_mode_active());

    // Switching back to chunk mode then calling prepare_ui deactivates; give_back drops arena.
    r_chunk.prepare_chunks(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &nodes,
        &refs_reset,
        size,
    );
    assert!(r_chunk.is_chunk_mode_active());
    r_chunk.prepare_ui(
        &gpu.device,
        &gpu.queue,
        &mut text_chunk.atlas,
        &rect_only,
        size,
    );
    assert!(!r_chunk.is_chunk_mode_active());
    let mut kept = Default::default();
    let _ = r_chunk.give_back(true, &mut kept, &images);
    assert!(!r_chunk.has_chunk_arena());
}
