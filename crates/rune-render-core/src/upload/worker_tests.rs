use rune_image::{BlockFormat, TailPageMeta};

use crate::upload::tail_pool::{
    checked_tail_page_dims, expected_tail_mip_dims, validate_block_fallback_source,
    validate_tail_block_fallback_source, validate_tail_decoded_fallback,
    validate_tail_write_layout,
};

use super::encode::{
    checked_rgba_half_split, expected_mip_dims, plan_block_levels, plan_per_mip_block_levels,
    plan_rgba_levels, should_use_per_mip_block,
    run_validated_head_before_tail, validate_block_mip_level, validate_rgba_mip_chain_header,
    validate_rgba_mip_level,
};
use super::{UploadJob, UploadJobQueue};

#[derive(Debug, Clone, PartialEq, Eq)]
struct FakeJob {
    label: &'static str,
    source_id: u64,
    tail_level: Option<usize>,
    generation: u64,
    alive: bool,
    published: bool,
}

impl FakeJob {
    fn head(label: &'static str, source_id: u64, generation: u64) -> Self {
        Self {
            label,
            source_id,
            tail_level: None,
            generation,
            alive: true,
            published: false,
        }
    }
}

impl UploadJob for FakeJob {
    fn dedup_key(&self) -> (u64, Option<usize>) {
        (self.source_id, self.tail_level)
    }

    fn generation(&self) -> u64 {
        self.generation
    }

    fn is_alive(&self) -> bool {
        self.alive
    }

    fn is_already_published(&self, _device_key: u64) -> bool {
        self.published
    }
}

#[test]
fn lifo_queue_pops_newest_viewport_jobs_first() {
    let mut q = UploadJobQueue::default();
    q.push(FakeJob::head("old_card", 1, 1));
    q.push(FakeJob::head("mid_card", 2, 1));
    q.push(FakeJob::head("newest_card", 3, 1));

    let mut batch = Vec::new();
    let mut skipped = Vec::new();
    q.pop_lifo_batch(0, 2, &mut batch, &mut skipped);
    assert!(skipped.is_empty());
    let labels: Vec<_> = batch.iter().map(|j| j.label).collect();
    assert_eq!(labels, vec!["newest_card", "mid_card"]);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));

    batch.clear();
    q.pop_lifo_batch(0, 2, &mut batch, &mut skipped);
    let labels2: Vec<_> = batch.iter().map(|j| j.label).collect();
    assert_eq!(labels2, vec!["old_card"]);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert!(q.is_empty());
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn lifo_queue_skips_dead_superseded_and_already_published_jobs_with_zero_batch_slots() {
    let mut q = UploadJobQueue::default();
    // Superseded older generation for source 10.
    q.push(FakeJob::head("src10_gen1", 10, 1));
    // Dropped image (scrolled off and handle released).
    q.push(FakeJob {
        alive: false,
        ..FakeJob::head("dead_card", 20, 1)
    });
    // Tail job that was already published concurrently.
    q.push(FakeJob {
        tail_level: Some(2),
        published: true,
        ..FakeJob::head("tail_done", 30, 1)
    });
    // Live older card that must still upload.
    q.push(FakeJob::head("live_old", 40, 1));
    // Newer generation superseding `src10_gen1`.
    q.push(FakeJob::head("src10_gen2", 10, 2));

    let mut batch = Vec::new();
    let mut skipped = Vec::new();
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);

    let ran: Vec<_> = batch.iter().map(|j| j.label).collect();
    let skip: Vec<_> = skipped.iter().map(|j| j.label).collect();
    assert_eq!(ran, vec!["src10_gen2", "live_old"]);
    assert_eq!(skip, vec!["tail_done", "dead_card", "src10_gen1"]);
    assert!(q.is_empty());
    // Skipped entries (20, 30) were pruned immediately; only active batch keys (10, 40) remain.
    assert_eq!(q.tracked_len(), 2);

    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert_eq!(q.tracked_len(), 0);

    // After completion, re-uploading the same generation after eviction is allowed.
    batch.clear();
    skipped.clear();
    q.push(FakeJob::head("src10_reupload_gen1", 10, 1));
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].label, "src10_reupload_gen1");
    assert!(skipped.is_empty());
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn lifo_queue_keeps_generation_map_bounded_under_sustained_scroll() {
    let mut q = UploadJobQueue::default();
    let mut batch = Vec::new();
    let mut skipped = Vec::new();

    // Prime 2 jobs so the queue stays continuously non-empty across 500 distinct images.
    q.push(FakeJob::head("seed0", 0, 1));
    q.push(FakeJob::head("seed1", 1, 1));

    for id in 2..502u64 {
        q.push(FakeJob::head("card", id, 1));
        batch.clear();
        skipped.clear();
        q.pop_lifo_batch(0, 1, &mut batch, &mut skipped);
        assert_eq!(batch.len(), 1);
        q.finish_keys(batch.iter().map(UploadJob::dedup_key));
        assert!(
            q.tracked_len() <= 3,
            "generation tracking map must stay O(in_flight_jobs) during sustained scroll (len={})",
            q.tracked_len()
        );
    }

    batch.clear();
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert!(q.is_empty());
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn encode_layout_validators_reject_invalid_formats_dims_mips_and_short_slices() {
    assert_eq!(expected_mip_dims(10, 5, 0), (10, 5));
    assert_eq!(expected_mip_dims(10, 5, 1), (5, 2));
    assert_eq!(expected_mip_dims(10, 5, 2), (2, 1));
    assert_eq!(expected_mip_dims(10, 5, 32), (1, 1));
    assert_eq!(expected_mip_dims(10, 5, u32::MAX), (1, 1));

    assert!(validate_rgba_mip_chain_header(8, 4, 4, 8));
    assert!(!validate_rgba_mip_chain_header(0, 4, 1, 8));
    assert!(!validate_rgba_mip_chain_header(8, 0, 1, 8));
    assert!(!validate_rgba_mip_chain_header(8, 4, 1, 0));
    assert!(!validate_rgba_mip_chain_header(8, 4, 1, 7));
    assert!(!validate_rgba_mip_chain_header(8, 4, 0, 8));
    assert!(!validate_rgba_mip_chain_header(8, 4, 5, 8));

    let m0 = [1u8; 64];
    let m1 = [2u8; 16];
    let m1_extra = [3u8; 20];
    let planned = plan_rgba_levels(4, 4, 2, 4096, |lv| match lv {
        0 => Some((4, 4, &m0[..])),
        1 => Some((2, 2, &m1_extra[..])),
        _ => None,
    })
    .expect("valid 2-mip RGBA plan");
    assert_eq!(planned.len(), 2);
    assert_eq!((planned[0].0, planned[0].1, planned[0].2, planned[0].3), (0, 4, 4, 16));
    assert_eq!((planned[1].0, planned[1].1, planned[1].2, planned[1].3), (1, 2, 2, 8));

    let mut calls = 0usize;
    assert!(plan_rgba_levels(4, 4, 4, 4096, |_| {
        calls += 1;
        Some((4, 4, &m0[..]))
    })
    .is_none());
    assert_eq!(calls, 0, "header check must reject excessive mip_count before reading mips");

    assert!(plan_rgba_levels(4, 4, 2, 4096, |lv| (lv == 0).then_some((4, 4, &m0[..]))).is_none());
    assert!(plan_rgba_levels(4, 4, 2, 4096, |lv| match lv {
        0 => Some((4, 4, &m0[..])),
        1 => Some((2, 2, &m1[..15])),
        _ => None,
    })
    .is_none());
    let m1_wide = [0u8; 32];
    assert!(plan_rgba_levels(4, 4, 2, 4096, |lv| match lv {
        0 => Some((4, 4, &m0[..])),
        1 => Some((4, 2, &m1_wide[..])),
        _ => None,
    })
    .is_none());
    assert_eq!(validate_rgba_mip_level(4, 4, 0, 4, 4, 4096, 64), Some(16));
    assert_eq!(validate_rgba_mip_level(u32::MAX, 1, 0, u32::MAX, 1, u32::MAX, usize::MAX), None);

    assert_eq!(checked_rgba_half_split(4, 4, 64), Some((2, 32)));
    assert_eq!(checked_rgba_half_split(4, 3, 48), Some((1, 16)));
    assert_eq!(checked_rgba_half_split(4, 1, 16), None);
    assert_eq!(checked_rgba_half_split(0, 4, 64), None);
    assert_eq!(checked_rgba_half_split(4, 4, 63), None);
    assert_eq!(checked_rgba_half_split(4, 4, 32), None);
    assert_eq!(checked_rgba_half_split(u32::MAX, 2, usize::MAX), None);

    // Block validators reject invalid footprints (including zero) without panicking.
    for bad in [
        BlockFormat::Astc { w: 0, h: 0 },
        BlockFormat::Astc { w: 0, h: 4 },
        BlockFormat::Astc { w: 4, h: 0 },
        BlockFormat::Astc { w: 7, h: 7 },
    ] {
        assert!(plan_block_levels(bad, 4, 4, 1, 4096, |_| Some((4, 4, &m1[..]))).is_none());
        assert_eq!(validate_block_mip_level(bad, 4, 4, 0, 4, 4, 4096, 16), None);
    }

    let b0 = [4u8; 144]; // 10x10 virtual -> 12x12 physical (3x3 BC7 blocks)
    let b1 = [5u8; 64]; // 5x5 virtual -> 8x8 physical (2x2 BC7 blocks, matching 6x6 mip of 12x12)
    let blk = plan_block_levels(BlockFormat::Bc7, 12, 12, 2, 4096, |lv| match lv {
        0 => Some((10, 10, &b0[..])),
        1 => Some((5, 5, &b1[..])),
        _ => None,
    })
    .expect("valid 2-mip non-multiple BC7 plan");
    assert_eq!(blk.len(), 2);
    assert_eq!((blk[0].0, blk[0].1, blk[0].2, blk[0].3, blk[0].4), (0, 12, 12, 48, 3));
    assert_eq!((blk[1].0, blk[1].1, blk[1].2, blk[1].3, blk[1].4), (1, 8, 8, 32, 2));

    assert!(plan_block_levels(BlockFormat::Bc7, 5, 4, 1, 4096, |_| Some((5, 4, &b1[..]))).is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 0, 4096, |_| Some((10, 10, &b0[..]))).is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 5, 4096, |_| Some((10, 10, &b0[..]))).is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 1, 8, |_| Some((10, 10, &b0[..]))).is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 2, 4096, |lv| {
        (lv == 0).then_some((10, 10, &b0[..]))
    })
    .is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 2, 4096, |lv| match lv {
        0 => Some((10, 10, &b0[..])),
        1 => Some((5, 5, &b1[..63])),
        _ => None,
    })
    .is_none());
    assert!(plan_block_levels(BlockFormat::Bc7, 12, 12, 2, 4096, |lv| match lv {
        0 => Some((10, 10, &b0[..])),
        1 => Some((4, 4, &b1[..])),
        _ => None,
    })
    .is_none());
    assert_eq!(
        validate_block_mip_level(BlockFormat::Bc7, 4, 4, 0, u32::MAX, 4, u32::MAX, usize::MAX),
        None,
    );
}

#[test]
fn tail_pool_layout_validators_reject_invalid_formats_overflow_and_oversized_tails() {
    assert_eq!(expected_tail_mip_dims([128, 64], 1), (64, 32));
    assert_eq!(expected_tail_mip_dims([128, 64], 40), (1, 1));

    for bad in [
        BlockFormat::Astc { w: 0, h: 0 },
        BlockFormat::Astc { w: 4, h: 0 },
        BlockFormat::Astc { w: 3, h: 5 },
    ] {
        let meta = TailPageMeta::Block { format: bad, srgb: true, premultiplied: false };
        assert_eq!(checked_tail_page_dims(meta, 4096), None);
        assert_eq!(validate_tail_write_layout(meta, true, 4, 4, 512, 512, 4096, 16), None);
        assert_eq!(validate_tail_decoded_fallback(meta, 4, 4, 4, 4, 512, 512, 4096, 64), None);
    }

    let bc7 = TailPageMeta::Block { format: BlockFormat::Bc7, srgb: true, premultiplied: false };
    let astc12 = TailPageMeta::Block {
        format: BlockFormat::Astc { w: 12, h: 12 },
        srgb: false,
        premultiplied: true,
    };
    assert_eq!(checked_tail_page_dims(bc7, 512), Some((512, 512)));
    assert_eq!(checked_tail_page_dims(bc7, 256), None);
    assert_eq!(checked_tail_page_dims(astc12, 512), Some((504, 504)));
    assert_eq!(checked_tail_page_dims(TailPageMeta::Rgba8, 256), Some((256, 256)));
    assert_eq!(checked_tail_page_dims(TailPageMeta::Rgba8, 128), None);

    assert_eq!(
        validate_tail_write_layout(TailPageMeta::Rgba8, false, 16, 12, 256, 256, 512, 768),
        Some((16, 12, 64, 12)),
    );
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, true, 16, 12, 256, 256, 512, 768), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 16, 12, 256, 256, 512, 767), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 0, 12, 256, 256, 512, 768), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 16, 12, 0, 256, 512, 768), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 65, 64, 256, 256, 512, 65 * 64 * 4), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 32, 32, 16, 16, 512, 32 * 32 * 4), None);
    assert_eq!(validate_tail_write_layout(TailPageMeta::Rgba8, false, 16, 12, 256, 256, 128, 768), None);

    assert_eq!(validate_tail_write_layout(bc7, true, 10, 6, 512, 512, 512, 96), Some((12, 8, 48, 2)));
    assert_eq!(validate_tail_write_layout(bc7, true, 10, 6, 512, 512, 512, 95), None);
    assert_eq!(validate_tail_write_layout(bc7, true, 10, 6, 250, 250, 512, 96), None);
    assert_eq!(validate_tail_write_layout(bc7, false, 10, 6, 512, 512, 512, 240), Some((10, 6, 40, 6)));
    // Decoded fallback on a block tail page still checks block-rounded shelf dimensions against page bounds.
    assert_eq!(validate_tail_write_layout(astc12, false, 13, 13, 24, 16, 512, 13 * 13 * 4), None);

    assert_eq!(validate_tail_decoded_fallback(bc7, 10, 6, 10, 6, 512, 512, 512, 240), Some((10, 6, 40, 6)));
    assert_eq!(validate_tail_decoded_fallback(bc7, 10, 6, 12, 6, 512, 512, 512, 288), None);
    assert_eq!(validate_tail_decoded_fallback(bc7, 10, 6, 0, 6, 512, 512, 512, 240), None);
    assert_eq!(validate_tail_decoded_fallback(bc7, 64, 64, 65, 64, 512, 512, 512, 65 * 64 * 4), None);
    assert_eq!(validate_tail_decoded_fallback(bc7, 10, 6, 10, 6, 512, 512, 512, 239), None);
    assert_eq!(validate_tail_decoded_fallback(bc7, 32, 32, 32, 32, 16, 16, 512, 32 * 32 * 4), None);

    // Fallback compressed-source validators reject truncated bytes before calling ASTC/BC7 decoders.
    assert!(validate_block_fallback_source(BlockFormat::Bc7, 10, 6, 4096, 96));
    assert!(!validate_block_fallback_source(BlockFormat::Bc7, 10, 6, 4096, 95));
    assert!(!validate_block_fallback_source(BlockFormat::Astc { w: 0, h: 0 }, 4, 4, 4096, 16));
    assert!(!validate_block_fallback_source(BlockFormat::Bc7, 0, 4, 4096, 16));
    assert!(!validate_block_fallback_source(BlockFormat::Bc7, 16, 16, 8, 256));
    assert!(!validate_block_fallback_source(BlockFormat::Bc7, u32::MAX, 4, u32::MAX, usize::MAX));
    // Decoded RGBA8 target may sit at `max_dim` even when ASTC block-rounded width exceeds `max_dim`.
    let astc12_8190 = (8190usize.div_ceil(12)) * (8190usize.div_ceil(12)) * 16;
    assert!(validate_block_fallback_source(BlockFormat::Astc { w: 12, h: 12 }, 8190, 8190, 8192, astc12_8190));
    assert!(!validate_block_fallback_source(BlockFormat::Astc { w: 12, h: 12 }, 8190, 8190, 8192, astc12_8190 - 1));

    assert!(validate_tail_block_fallback_source(BlockFormat::Bc7, 10, 6, 512, 512, 512, 96));
    assert!(!validate_tail_block_fallback_source(BlockFormat::Bc7, 10, 6, 512, 512, 512, 95));
    assert!(!validate_tail_block_fallback_source(BlockFormat::Astc { w: 12, h: 12 }, 13, 13, 504, 504, 512, 63));
    assert!(validate_tail_block_fallback_source(BlockFormat::Astc { w: 12, h: 12 }, 13, 13, 504, 504, 512, 64));
    assert!(!validate_tail_block_fallback_source(BlockFormat::Astc { w: 12, h: 12 }, 13, 13, 24, 16, 512, 64));
    assert!(!validate_tail_block_fallback_source(BlockFormat::Astc { w: 0, h: 4 }, 4, 4, 512, 512, 512, 16));
    assert!(!validate_tail_block_fallback_source(BlockFormat::Bc7, 65, 64, 512, 512, 512, 17 * 16 * 16));
}

#[test]
fn budgeted_upload_validates_head_before_allocating_tail() {
    let trace = std::cell::RefCell::new(Vec::new());
    let short = [0u8; 63];
    assert!(run_validated_head_before_tail(
        true,
        || {
            trace.borrow_mut().push("validate_head");
            plan_rgba_levels(4, 4, 1, 4096, |_| Some((4, 4, &short[..])))
        },
        || trace.borrow_mut().push("ensure_tail"),
    )
    .is_none());
    assert_eq!(*trace.borrow(), vec!["validate_head"]);

    let full = [0u8; 64];
    trace.borrow_mut().clear();
    assert!(run_validated_head_before_tail(
        true,
        || {
            trace.borrow_mut().push("validate_head");
            plan_rgba_levels(4, 4, 1, 4096, |_| Some((4, 4, &full[..])))
        },
        || trace.borrow_mut().push("ensure_tail"),
    )
    .is_some());
    assert_eq!(*trace.borrow(), vec!["validate_head", "ensure_tail"]);

    trace.borrow_mut().clear();
    assert!(run_validated_head_before_tail(
        false,
        || {
            trace.borrow_mut().push("validate_head");
            plan_rgba_levels(4, 4, 1, 4096, |_| Some((4, 4, &full[..])))
        },
        || trace.borrow_mut().push("ensure_tail"),
    )
    .is_some());
    assert_eq!(*trace.borrow(), vec!["validate_head"]);
}

#[test]
fn plan_per_mip_block_levels_handles_diverging_oversized_astc_and_compression_override() {
    use crate::upload::compressed::all_mip_block_grids_match;
    use crate::upload::head_control::checked_block_phys_dims;

    let astc4 = BlockFormat::Astc { w: 4, h: 4 };
    assert!(!all_mip_block_grids_match([512, 369], [512, 372], 3, 4, 4));
    assert!(should_use_per_mip_block(true, false, 512, 372, 8192));
    assert!(!should_use_per_mip_block(false, false, 512, 372, 8192));
    assert!(!should_use_per_mip_block(true, true, 512, 372, 8192));

    let l0 = vec![1u8; (512 / 4) * (372 / 4) * 16];
    let l1 = vec![2u8; (256 / 4) * (184 / 4) * 16];
    let l2 = vec![3u8; (128 / 4) * (92 / 4) * 16];
    let get = |lv: u32| match lv {
        0 => Some((512, 369, l0.as_slice())),
        1 => Some((256, 184, l1.as_slice())),
        2 => Some((128, 92, l2.as_slice())),
        _ => None,
    };
    assert!(plan_block_levels(astc4, 512, 372, 3, 8192, get).is_none());
    for fmt in [astc4, BlockFormat::Bc7] {
        let levels = plan_per_mip_block_levels(fmt, 512, 369, 3, 8192, get)
            .expect("per-mip planner accepts diverging non-aligned mip chains");
        assert_eq!(levels.len(), 3);
        assert_eq!((levels[0].0, levels[0].1, levels[0].2, levels[0].3, levels[0].4), (0, 512, 372, 2048, 93));
        assert_eq!((levels[1].0, levels[1].1, levels[1].2, levels[1].3, levels[1].4), (1, 256, 184, 1024, 46));
        assert_eq!((levels[2].0, levels[2].1, levels[2].2, levels[2].3, levels[2].4), (2, 128, 92, 512, 23));
    }

    // 8192x120 ASTC 6x6 rounds to 8196x120 (> 8192): both single-mip and multi-mip must decline
    // per-mip native upload (falling back to RGBA8) instead of skipping mip 0 or cancelling.
    let astc6 = BlockFormat::Astc { w: 6, h: 6 };
    assert_eq!(checked_block_phys_dims(astc6, 8192, 120, u32::MAX), Some((8196, 120)));
    assert_eq!(checked_block_phys_dims(astc6, 8192, 120, 8192), None);
    assert!(!should_use_per_mip_block(true, false, 8196, 120, 8192));
    assert!(plan_per_mip_block_levels(astc6, 8192, 120, 1, 8192, |_| Some((8192, 120, &[]))).is_none());
    assert!(plan_per_mip_block_levels(astc6, 8192, 120, 3, 8192, |_| Some((8192, 120, &[]))).is_none());

    // Rejects truncated slices, mismatched virtual mip dims, and avoids publishing orphaned tails.
    let short_l1 = vec![0u8; l1.len() - 1];
    assert!(plan_per_mip_block_levels(astc4, 512, 369, 3, 8192, |lv| match lv {
        0 => Some((512, 369, l0.as_slice())),
        1 => Some((256, 184, short_l1.as_slice())),
        2 => Some((128, 92, l2.as_slice())),
        _ => None,
    })
    .is_none());
    assert!(plan_per_mip_block_levels(astc4, 512, 369, 3, 8192, |lv| match lv {
        0 => Some((512, 369, l0.as_slice())),
        1 => Some((256, 186, l1.as_slice())),
        2 => Some((128, 92, l2.as_slice())),
        _ => None,
    })
    .is_none());
    let mut tail_called = false;
    assert!(run_validated_head_before_tail(
        true,
        || plan_per_mip_block_levels(astc6, 8192, 120, 3, 8192, |_| Some((8192, 120, &[]))),
        || tail_called = true,
    )
    .is_none());
    assert!(!tail_called);

    // Per-device disabled compression override isolates device keys and clears cleanly.
    let (k1, k2) = (0xfeed_0001_u64, 0xfeed_0002_u64);
    super::set_disabled_compression_features(k1, rune_gpu::Features::TEXTURE_COMPRESSION_ASTC);
    assert_eq!(super::worker_disabled_compression_features(k1), rune_gpu::Features::TEXTURE_COMPRESSION_ASTC);
    assert_eq!(super::worker_disabled_compression_features(k2), rune_gpu::Features::empty());
    super::set_disabled_compression_features(k1, rune_gpu::Features::empty());
    assert_eq!(super::worker_disabled_compression_features(k1), rune_gpu::Features::empty());
}

#[test]
fn lifo_queue_separates_tail_levels_shrinks_after_burst_and_clears_on_take_all() {
    let mut q = UploadJobQueue::default();
    q.push(FakeJob::head("head_g1", 7, 1));
    q.push(FakeJob { tail_level: Some(1), ..FakeJob::head("tail1_g1", 7, 1) });
    q.push(FakeJob { tail_level: Some(1), ..FakeJob::head("tail1_g2", 7, 2) });
    q.push(FakeJob { tail_level: Some(2), ..FakeJob::head("tail2_g1", 7, 1) });
    assert_eq!(q.tracked_len(), 3);

    let mut batch = Vec::new();
    let mut skipped = Vec::new();
    q.pop_lifo_batch(0, 16, &mut batch, &mut skipped);
    assert_eq!(batch.iter().map(|j| j.label).collect::<Vec<_>>(), vec!["tail2_g1", "tail1_g2", "head_g1"]);
    assert_eq!(skipped.iter().map(|j| j.label).collect::<Vec<_>>(), vec!["tail1_g1"]);
    assert_eq!(q.tracked_len(), 3);

    // Releasing one key leaves sibling `(source_id, tail_level)` entries tracked.
    q.finish_keys([(7, Some(1))]);
    assert_eq!(q.tracked_len(), 2);
    q.finish_keys([(7, None), (7, Some(2))]);
    assert_eq!(q.tracked_len(), 0);

    // Exceed the 64-entry hysteresis threshold, finish all keys, then confirm `take_all` clears.
    for id in 0..200u64 {
        q.push(FakeJob::head("burst", id, 1));
    }
    assert_eq!(q.tracked_len(), 200);
    batch.clear();
    skipped.clear();
    q.pop_lifo_batch(0, 200, &mut batch, &mut skipped);
    assert_eq!(batch.len(), 200);
    q.finish_keys(batch.iter().map(UploadJob::dedup_key));
    assert_eq!(q.tracked_len(), 0);

    q.push(FakeJob::head("pending", 99, 1));
    q.push(FakeJob { tail_level: Some(0), ..FakeJob::head("pending_tail", 99, 1) });
    assert_eq!(q.take_all().len(), 2);
    assert!(q.is_empty());
    assert_eq!(q.tracked_len(), 0);
}

#[test]
fn touch_active_and_evict_stale_retain_active_and_drop_expired_with_empty_keep_set() {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex, Weak};
    use std::time::Duration;

    use rune_image::{
        GpuImageUploader, GpuUploadPayload, ImageCache, ImageId, register_gpu_uploader_no_flush,
        unregister_gpu_uploader,
    };

    const DEV_KEY: u64 = 0xfeed_0059_u64;

    struct CaptureUploader {
        wanted: [ImageId; 2],
        alive: Arc<AtomicBool>,
        enqueued: Mutex<Vec<GpuUploadPayload>>,
    }

    impl GpuImageUploader for CaptureUploader {
        fn device_key(&self) -> u64 {
            DEV_KEY
        }

        fn max_texture_dim(&self) -> u32 {
            4096
        }

        fn is_live(&self) -> bool {
            self.alive.load(Ordering::Acquire)
        }

        fn enqueue(&self, payload: GpuUploadPayload) -> bool {
            if !self.is_live()
                || payload.target_tail_level.is_some()
                || !self.wanted.contains(&payload.id)
            {
                return false;
            }
            self.enqueued
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .push(payload);
            true
        }
    }

    struct UploaderGuard(Arc<CaptureUploader>);
    impl Drop for UploaderGuard {
        fn drop(&mut self) {
            self.0.alive.store(false, Ordering::Release);
            unregister_gpu_uploader(DEV_KEY);
        }
    }

    struct WorkerRegistryGuard {
        worker: Arc<super::ImageUploadWorker>,
    }
    impl Drop for WorkerRegistryGuard {
        fn drop(&mut self) {
            self.worker.alive.store(false, Ordering::Release);
            let mut reg = super::WORKER_REGISTRY
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            reg.retain(|(_, w)| w.upgrade().is_some_and(|u| u.device_key != DEV_KEY));
        }
    }

    let cache = ImageCache::new(Arc::new(|| {}));
    let mut pixels_a = vec![0x59u8; 16 * 16 * 4];
    pixels_a[0] = 1;
    let mut pixels_b = vec![0x59u8; 16 * 16 * 4];
    pixels_b[0] = 2;
    let img_a = cache.rgba(16, 16, pixels_a);
    let img_b = cache.rgba(16, 16, pixels_b);
    assert_eq!(img_a.wait(), Ok([16, 16]));
    assert_eq!(img_b.wait(), Ok([16, 16]));

    let alive = Arc::new(AtomicBool::new(true));
    let uploader = Arc::new(CaptureUploader {
        wanted: [img_a.id(), img_b.id()],
        alive: Arc::new(AtomicBool::new(true)),
        enqueued: Mutex::new(Vec::new()),
    });
    let uploader_guard = UploaderGuard(Arc::clone(&uploader));
    assert!(register_gpu_uploader_no_flush(
        Arc::downgrade(&uploader) as Weak<dyn GpuImageUploader>,
    ));

    img_a.warm();
    img_b.warm();

    let payloads =
        std::mem::take(&mut *uploader.enqueued.lock().unwrap_or_else(|e| e.into_inner()));
    let payload_a = payloads
        .iter()
        .find(|p| p.id == img_a.id())
        .expect("img_a enqueued");
    let payload_b = payloads
        .iter()
        .find(|p| p.id == img_b.id())
        .expect("img_b enqueued");
    let slot_a = payload_a
        .publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(1u8))
        .expect("slot_a live")
        .upgrade()
        .expect("slot_a strong");
    let slot_b = payload_b
        .publish(DEV_KEY, Arc::downgrade(&alive), Arc::new(2u8))
        .expect("slot_b live")
        .upgrade()
        .expect("slot_b strong");
    assert!(img_a.is_resident_on(DEV_KEY));
    assert!(img_b.is_resident_on(DEV_KEY));
    drop(uploader_guard);

    let t0 = rune_core::time::now();
    let worker = Arc::new(super::ImageUploadWorker {
        device_key: DEV_KEY,
        device_id: None,
        max_texture_dim: 4096,
        alive,
        lost: Arc::new(AtomicBool::new(false)),
        tail_pool: crate::upload::tail_pool::DeviceTailPool::new(DEV_KEY, 4096),
        state: Mutex::new(super::WorkerState {
            closed: false,
            active_workers: 0,
            queue: UploadJobQueue::default(),
            gpu: None,
            lru: VecDeque::from([
                super::ResidentRecord {
                    slot: Arc::downgrade(&slot_a),
                    bytes: 1024,
                    last_used: t0,
                },
                super::ResidentRecord {
                    slot: Arc::downgrade(&slot_b),
                    bytes: 1024,
                    last_used: t0,
                },
            ]),
            resident_bytes: 2048,
            max_entries: super::DEFAULT_MAX_RESIDENT_ENTRIES,
            max_bytes: super::DEFAULT_MAX_RESIDENT_BYTES,
        }),
        done_cvar: Condvar::new(),
    });
    super::WORKER_REGISTRY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((None, Arc::downgrade(&worker)));
    let _worker_guard = WorkerRegistryGuard {
        worker: Arc::clone(&worker),
    };

    rune_core::render_used::mark_image();
    let min_age = Duration::from_secs(2);
    let mut active = rune_core::HashSet::default();
    active.insert(Arc::as_ptr(&slot_a) as usize);

    // Touching `slot_a` refreshes its timestamp so an empty keep-set evicts only `slot_b`.
    let t1 = t0 + Duration::from_secs(1);
    super::touch_active_for_device(DEV_KEY, &active, t1);
    let t2 = t0 + min_age;
    assert!(super::evict_stale_for_device(
        DEV_KEY,
        &Default::default(),
        t2,
        min_age
    ));
    assert!(
        img_a.is_resident_on(DEV_KEY),
        "touched slot must stay resident before min_age"
    );
    assert!(
        !img_b.is_resident_on(DEV_KEY),
        "expired untouched slot must evict"
    );

    // Passing `slot_a` in `keep_slot_ptrs` retains it past `min_age` and refreshes `last_used`.
    let t3 = t2 + Duration::from_secs(5);
    assert!(!super::evict_stale_for_device(
        DEV_KEY, &active, t3, min_age
    ));
    assert!(
        img_a.is_resident_on(DEV_KEY),
        "active keep-set slot must stay resident"
    );

    // Once `slot_a` ages out again, an empty `Default::default()` keep-set evicts it.
    let t4 = t3 + min_age;
    assert!(super::evict_stale_for_device(
        DEV_KEY,
        &Default::default(),
        t4,
        min_age
    ));
    assert!(
        !img_a.is_resident_on(DEV_KEY),
        "empty keep-set must evict expired slot"
    );
    let st = worker.state.lock().unwrap_or_else(|e| e.into_inner());
    assert!(st.lru.is_empty());
    assert_eq!(st.resident_bytes, 0);
}

#[derive(Debug, PartialEq, Eq)]
struct StagingDropRecord {
    id: u32,
    pool_unlocked: bool,
    reg_unlocked: bool,
}

struct StagingTestBuf {
    id: u32,
    pool: std::sync::Weak<super::staging_pool::BatchStagingPool<StagingTestBuf>>,
    reg: Option<std::sync::Weak<super::staging_pool::PoolRegistry<StagingTestBuf>>>,
    drops: std::sync::Arc<std::sync::Mutex<Vec<StagingDropRecord>>>,
}

impl Drop for StagingTestBuf {
    fn drop(&mut self) {
        let pool_unlocked = self.pool.upgrade().is_none_or(|p| p.is_lock_free());
        let reg_unlocked =
            self.reg.as_ref().and_then(std::sync::Weak::upgrade).is_none_or(|r| r.is_lock_free());
        self.drops
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(StagingDropRecord { id: self.id, pool_unlocked, reg_unlocked });
    }
}

fn make_staging_test_buf(
    id: u32,
    pool: &std::sync::Arc<super::staging_pool::BatchStagingPool<StagingTestBuf>>,
    reg: Option<&std::sync::Arc<super::staging_pool::PoolRegistry<StagingTestBuf>>>,
    drops: &std::sync::Arc<std::sync::Mutex<Vec<StagingDropRecord>>>,
) -> StagingTestBuf {
    StagingTestBuf {
        id,
        pool: std::sync::Arc::downgrade(pool),
        reg: reg.map(std::sync::Arc::downgrade),
        drops: std::sync::Arc::clone(drops),
    }
}

fn submit_and_complete<B>(
    pool: &super::staging_pool::BatchStagingPool<B>,
    size: usize,
    buf: B,
    trim_gen: u64,
) {
    if let Some(slot_id) = pool.register_in_flight(size, buf, trim_gen) {
        pool.complete_in_flight(slot_id, trim_gen, true);
    }
}

fn take_staging_drops(
    drops: &std::sync::Arc<std::sync::Mutex<Vec<StagingDropRecord>>>,
) -> Vec<StagingDropRecord> {
    std::mem::take(&mut *drops.lock().unwrap_or_else(|e| e.into_inner()))
}

#[test]
fn batch_staging_pool_bucket_size_and_fit_rules() {
    use super::batch::MAX_BATCH_STAGING_BYTES;
    use super::staging_pool::{BatchStagingPool, MIN_BATCH_STAGING_BYTES, bucket_size};

    const KIB: usize = 1024;
    const MIB: usize = 1024 * 1024;
    assert_eq!((MIN_BATCH_STAGING_BYTES, MAX_BATCH_STAGING_BYTES), (256 * KIB, 8 * MIB));
    assert_eq!(bucket_size(0), None);
    assert_eq!(bucket_size(1), Some(256 * KIB));
    assert_eq!(bucket_size(100 * KIB), Some(256 * KIB));
    assert_eq!(bucket_size(256 * KIB), Some(256 * KIB));
    assert_eq!(bucket_size(256 * KIB + 1), Some(512 * KIB));
    assert_eq!(bucket_size(300 * KIB), Some(512 * KIB));
    assert_eq!(bucket_size(8 * MIB), Some(8 * MIB));
    assert_eq!(bucket_size(8 * MIB + 1), None);

    let pool: BatchStagingPool<u32> = BatchStagingPool::new();
    let (hit, trim_gen) = pool.pop_or_gen(300 * KIB);
    assert_eq!(hit, None);
    submit_and_complete(&pool, 4 * MIB, 4, trim_gen);
    submit_and_complete(&pool, 512 * KIB, 512, trim_gen);

    // 300 KiB hits 512 KiB (not 4 MiB); 4 MiB exceeds 2x 300 KiB and stays pooled for 2 MiB.
    assert_eq!(pool.pop_or_gen(300 * KIB).0, Some((512 * KIB, 512)));
    assert_eq!((pool.pop_or_gen(300 * KIB).0, pool.len()), (None, 1));
    assert_eq!(pool.pop_or_gen(2 * MIB).0, Some((4 * MIB, 4)));

    // Smallest fitting buffer wins; sub-128 KiB reuses the 256 KiB floor; 0 and > 8 MiB miss.
    submit_and_complete(&pool, 512 * KIB, 512, trim_gen);
    submit_and_complete(&pool, 256 * KIB, 256, trim_gen);
    assert_eq!(pool.pop_or_gen(256 * KIB).0, Some((256 * KIB, 256)));
    assert_eq!((pool.pop_or_gen(100 * KIB).0, pool.pop_or_gen(200 * KIB).0), (None, None));
    assert_eq!(pool.pop_or_gen(256 * KIB).0, Some((512 * KIB, 512)));
    submit_and_complete(&pool, 256 * KIB, 256, trim_gen);
    assert_eq!((pool.pop_or_gen(0).0, pool.pop_or_gen(8 * MIB + 4).0), (None, None));
    assert_eq!((pool.pop_or_gen(100 * KIB).0, pool.len()), (Some((256 * KIB, 256)), 0));
}

#[test]
fn batch_staging_pool_evicts_oldest_idle_and_caps_in_flight_outside_lock() {
    use std::sync::{Arc, Mutex};
    use super::staging_pool::{
        BatchStagingPool, MAX_IN_FLIGHT_BUFFERS, MAX_POOLED_BUFFERS, MIN_BATCH_STAGING_BYTES,
    };

    const MIB: usize = 1024 * 1024;
    assert_eq!((MAX_POOLED_BUFFERS, MAX_IN_FLIGHT_BUFFERS), (2, 4));
    let drops = Arc::new(Mutex::new(Vec::new()));
    let pool = Arc::new(BatchStagingPool::new());
    let (_, g0) = pool.pop_or_gen(MIN_BATCH_STAGING_BYTES);

    // 3rd idle completion evicts the oldest idle buffer (id=1) outside the lock so 4 MiB fits.
    submit_and_complete(&pool, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(1, &pool, None, &drops), g0);
    submit_and_complete(&pool, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(2, &pool, None, &drops), g0);
    submit_and_complete(&pool, 4 * MIB, make_staging_test_buf(3, &pool, None, &drops), g0);
    assert_eq!(pool.len(), 2);
    assert_eq!(
        take_staging_drops(&drops),
        vec![StagingDropRecord { id: 1, pool_unlocked: true, reg_unlocked: true }]
    );
    let popped = pool.pop_or_gen(4 * MIB).0.expect("newest 4 MiB retained");
    assert_eq!((popped.0, popped.1.id), (4 * MIB, 3));
    drop(popped);
    take_staging_drops(&drops);

    // In-flight cap drops the 5th registration immediately outside the lock; failed maps drop too.
    let s10 = pool.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(10, &pool, None, &drops), g0).unwrap();
    for id in 11..=13 {
        assert!(pool.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(id, &pool, None, &drops), g0).is_some());
    }
    assert!(pool.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(14, &pool, None, &drops), g0).is_none());
    assert_eq!(pool.in_flight_len(), 4);
    assert_eq!(
        take_staging_drops(&drops),
        vec![StagingDropRecord { id: 14, pool_unlocked: true, reg_unlocked: true }]
    );

    pool.complete_in_flight(s10, g0, false);
    assert_eq!((pool.in_flight_len(), pool.len()), (3, 1));
    assert_eq!(
        take_staging_drops(&drops),
        vec![StagingDropRecord { id: 10, pool_unlocked: true, reg_unlocked: true }]
    );

    assert!(pool.drain());
    assert_eq!((pool.len(), pool.in_flight_len()), (0, 0));
    let drained = take_staging_drops(&drops);
    let mut ids: Vec<_> = drained.iter().map(|r| r.id).collect();
    ids.sort_unstable();
    assert_eq!(ids, vec![2, 11, 12, 13]);
    assert!(drained.iter().all(|r| r.pool_unlocked));
}

#[test]
fn batch_staging_pool_drain_bumps_trim_gen_and_rejects_stale_returns() {
    use std::sync::{Arc, Mutex};
    use super::staging_pool::{BatchStagingPool, MIN_BATCH_STAGING_BYTES};

    let drops = Arc::new(Mutex::new(Vec::new()));
    let pool = Arc::new(BatchStagingPool::new());
    let (_, g0) = pool.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    assert!(!pool.drain());

    let (_, g1) = pool.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    assert_eq!(g1, g0 + 1);
    assert!(pool.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(10, &pool, None, &drops), g0).is_none());
    assert_eq!(
        take_staging_drops(&drops),
        vec![StagingDropRecord { id: 10, pool_unlocked: true, reg_unlocked: true }]
    );

    submit_and_complete(&pool, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(11, &pool, None, &drops), g1);
    let slot = pool.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(12, &pool, None, &drops), g1).unwrap();
    assert!(pool.drain());
    assert_eq!(
        take_staging_drops(&drops).iter().map(|r| (r.id, r.pool_unlocked)).collect::<Vec<_>>(),
        vec![(11, true), (12, true)]
    );
    pool.complete_in_flight(slot, g1, true);
    assert_eq!((pool.len(), pool.in_flight_len()), (0, 0));

    let (_, g2) = pool.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    assert_eq!(g2, g1 + 1);
    submit_and_complete(&pool, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(13, &pool, None, &drops), g2);
    assert_eq!(pool.len(), 1);
}

#[test]
fn batch_staging_pool_registry_isolates_devices_and_breaks_device_cycle() {
    use std::sync::{Arc, Mutex};
    use super::staging_pool::{MIN_BATCH_STAGING_BYTES, PoolRegistry, finish_shutdown};

    #[derive(Default)]
    struct DeviceProbe {
        pending: Mutex<Vec<Box<dyn FnOnce(Result<(), ()>) + Send + 'static>>>,
    }
    struct ProbeBuf(Arc<DeviceProbe>);

    // Per-device and per-worker isolation plus drop-outside-both-locks & pending_poll tracking.
    let drops = Arc::new(Mutex::new(Vec::new()));
    let reg = Arc::new(PoolRegistry::new());
    let p1 = reg.get_or_insert((1, 0x100));
    assert!(Arc::ptr_eq(&p1, &reg.get_or_insert((1, 0x100))));
    let p2 = reg.get_or_insert((2, 0x200));
    let p1_sib = reg.get_or_insert((1, 0x300));
    assert!(!Arc::ptr_eq(&p1, &p2) && !Arc::ptr_eq(&p1, &p1_sib));
    let (_, g1) = p1.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    let (_, g2) = p2.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    submit_and_complete(&p1, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(1, &p1, Some(&reg), &drops), g1);
    assert!(p1.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(2, &p1, Some(&reg), &drops), g1).is_some());
    submit_and_complete(&p2, MIN_BATCH_STAGING_BYTES, make_staging_test_buf(3, &p2, Some(&reg), &drops), g2);
    assert!(p1_sib.pop_or_gen(MIN_BATCH_STAGING_BYTES).0.is_none());

    let p1_weak = Arc::downgrade(&p1);
    drop(p1);
    reg.remove_and_drain((1, 0x100));
    assert!(p1_weak.upgrade().is_none());
    assert_eq!((reg.len(), reg.pending_poll_len(), p2.len()), (2, 1, 1));
    assert_eq!(
        take_staging_drops(&drops),
        vec![
            StagingDropRecord { id: 1, pool_unlocked: true, reg_unlocked: true },
            StagingDropRecord { id: 2, pool_unlocked: true, reg_unlocked: true },
        ]
    );
    assert!(reg.finish_shutdown((1, 0x100)));
    assert!(!reg.finish_shutdown((2, 0x200)));
    take_staging_drops(&drops);
    // Detached pool is permanently closed and rejects registration even with its bumped trim_gen.
    let (detached_hit, g2_new) = p2.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    assert!(detached_hit.is_none() && g2_new == g2 + 1);
    assert!(p2.register_in_flight(MIN_BATCH_STAGING_BYTES, make_staging_test_buf(4, &p2, Some(&reg), &drops), g2_new).is_none());
    assert_eq!(p2.in_flight_len(), 0);
    assert_eq!(take_staging_drops(&drops), vec![StagingDropRecord { id: 4, pool_unlocked: true, reg_unlocked: true }]);
    assert!(!reg.finish_shutdown((1, 0x300)));
    assert_eq!((reg.len(), reg.pending_poll_len()), (0, 0));
    assert!(!finish_shutdown((0xDEAD_BEEF_CAFE_0001, 0x100)));

    // 1. Weak-only callback (Metal/DX12): pending callback never keeps DeviceProbe alive without poll.
    let probe_reg = PoolRegistry::<ProbeBuf>::new();
    let dev_a = Arc::new(DeviceProbe::default());
    let weak_a = Arc::downgrade(&dev_a);
    let pa = probe_reg.get_or_insert((10, 0x10));
    let (_, ga) = pa.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    let sa = pa.register_in_flight(MIN_BATCH_STAGING_BYTES, ProbeBuf(Arc::clone(&dev_a)), ga).unwrap();
    let pa_weak = Arc::downgrade(&pa);
    dev_a.pending.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(move |res| {
        if let Some(p) = pa_weak.upgrade() { p.complete_in_flight(sa, ga, res.is_ok()); }
    }));
    drop(pa);
    assert!(probe_reg.finish_shutdown((10, 0x10)));
    drop(dev_a);
    assert!(weak_a.upgrade().is_none());

    // 2. Backend-retained buffer (Vulkan/Noop): remove_and_drain preserves pending_poll until shutdown polls.
    let dev_b = Arc::new(DeviceProbe::default());
    let weak_b = Arc::downgrade(&dev_b);
    let pb = probe_reg.get_or_insert((20, 0x20));
    let (_, gb) = pb.pop_or_gen(MIN_BATCH_STAGING_BYTES);
    let sb = pb.register_in_flight(MIN_BATCH_STAGING_BYTES, ProbeBuf(Arc::clone(&dev_b)), gb).unwrap();
    let pb_weak = Arc::downgrade(&pb);
    let backend_hold = ProbeBuf(Arc::clone(&dev_b));
    dev_b.pending.lock().unwrap_or_else(|e| e.into_inner()).push(Box::new(move |res| {
        let _keep = &backend_hold.0;
        if let Some(p) = pb_weak.upgrade() { p.complete_in_flight(sb, gb, res.is_ok()); }
    }));
    drop(pb);
    probe_reg.remove_and_drain((20, 0x20));
    assert!(probe_reg.finish_shutdown((20, 0x20)));
    for cb in std::mem::take(&mut *dev_b.pending.lock().unwrap_or_else(|e| e.into_inner())) {
        cb(Ok(()));
    }
    drop(dev_b);
    assert!(weak_b.upgrade().is_none());
}
