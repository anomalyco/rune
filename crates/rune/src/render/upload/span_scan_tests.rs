//! Parity and fast-path proof tests for skipping redundant `image_fast` promotion scans on dirty
//! upload spans already classified during shadow diff, patched slot, and block-hash walks.

use super::block_hash::{
    BlockDigest, MAX_COALESCE_GAP, changes_layer_structure, classify_patched_span,
    classify_shadow_span, diff_with_hashes_with, diff_with_shadow_with, digest_all,
    hash_block_batch_and_images, index_in_scopes, write_patched_slots_with,
};
use super::image_fast::{
    SpanImageScan, is_promotable_unit_image, prepare_promoted_subslice_with_scan,
    write_promoted_with, write_promoted_with_scan,
};
use super::occlude;
use super::*;

type WriteLog = Vec<(u64, Vec<u8>)>;

fn rect(x: f32, y: f32, w: f32, h: f32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.2, 0.4, 0.6, 1.0],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn triangle(x: f32, y: f32, aa: u32) -> Instance {
    Instance {
        rect: [x, y, 24.0, 24.0],
        radii: [x, y, x + 24.0, y],
        fill: [0.3, 0.7, 0.9, 0.5],
        params: [aa as f32, KIND_TRIANGLE, 0.0, 1.0],
        uv: [x + 12.0, y + 24.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn segment(x: f32, y: f32) -> Instance {
    Instance {
        rect: [x, y, 20.0, 12.0],
        radii: [x, y, x + 20.0, y + 12.0],
        fill: [0.9, 0.8, 0.2, 1.0],
        params: [1.5, KIND_SEGMENT, 1.0, 1.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn glyph(x: f32, y: f32, page: u32) -> Instance {
    Instance {
        rect: [x, y, 10.0, 14.0],
        fill: [1.0, 1.0, 1.0, 1.0],
        params: [0.0, KIND_GLYPH, page as f32, 1.0],
        uv: [4.0, 8.0, 0.0, 0.0],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn unit_image(x: f32, y: f32, w: f32, h: f32, flags: u32) -> Instance {
    Instance {
        rect: [x, y, w, h],
        fill: [0.0, 0.0, 0.0, 1.0],
        params: [0.0, KIND_IMAGE, flags as f32, 1.0],
        uv: [0.0, 0.0, w, h],
        clip: NO_CLIP,
        ..Zeroable::zeroed()
    }
}

fn scaled_image(x: f32, y: f32) -> Instance {
    let mut inst = unit_image(x, y, 32.0, 32.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    inst.uv = [0.0, 0.0, 64.0, 32.0];
    inst
}

fn nearest_image(x: f32, y: f32) -> Instance {
    unit_image(x, y, 32.0, 32.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED | shader_consts::IMAGE_FLAG_NEAREST)
}

fn expected_gpu_instance(inst: &Instance) -> Instance {
    let mut out = *inst;
    if is_promotable_unit_image(&out) {
        let flags = (out.params[2] + 0.5) as u32 | shader_consts::IMAGE_FLAG_NEAREST;
        out.params[2] = flags as f32;
    }
    out
}

fn seed_gpu_bytes(instances: &[Instance]) -> Vec<u8> {
    let promoted: Vec<Instance> = instances.iter().map(expected_gpu_instance).collect();
    bytemuck::cast_slice(&promoted).to_vec()
}

fn apply_writes(gpu: &mut Vec<u8>, target_len: usize, writes: &WriteLog) {
    let stride = size_of::<Instance>();
    let target_bytes = target_len * stride;
    if gpu.len() < target_bytes {
        gpu.resize(target_bytes, 0);
    }
    for (offset, bytes) in writes {
        let off = *offset as usize;
        gpu[off..off + bytes.len()].copy_from_slice(bytes);
    }
    gpu.truncate(target_bytes);
}

fn assert_gpu_matches_expected(gpu: &[u8], instances: &[Instance], label: &str) {
    let expected = seed_gpu_bytes(instances);
    assert_eq!(gpu, expected.as_slice(), "{label}: GPU buffer bytes diverge from exact promoted stream");
}

/// Independent reference shadow diff using unconditional full `image_fast::write_promoted_with`.
fn ref_diff_with_shadow(
    prev: &[Instance],
    next: &[Instance],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
) -> (DiffOutcome, WriteLog, Vec<Instance>, usize) {
    let mut held = prev.to_vec();
    let mut scratch = Vec::new();
    let mut writes = WriteLog::new();
    let shared = next.len().min(held.len());
    let same_len = next.len() == held.len();
    let mut outcome = DiffOutcome {
        rebatch: !same_len,
        layer_structure_changed: !same_len || layer_scopes.is_none(),
        invalidate_occlusion: !same_len || !occ_valid,
        layers_touched: !same_len || layer_scopes.is_none(),
        uploaded_spans: 0,
        uploaded_instances: 0,
        first_changed: None,
    };
    let scopes = layer_scopes.unwrap_or(&[]);
    held.resize(next.len(), Instance::zeroed());

    let flush = |held: &mut [Instance],
                 scratch: &mut Vec<Instance>,
                 writes: &mut WriteLog,
                 span: std::ops::Range<usize>,
                 outcome: &mut DiffOutcome| {
        let params = |i: &Instance| bytemuck::cast::<[f32; 4], u128>(i.params);
        for (offset, (h, i)) in held[span.clone()].iter().zip(&next[span.clone()]).enumerate() {
            if !outcome.layer_structure_changed && changes_layer_structure(h, i) {
                outcome.layer_structure_changed = true;
            }
            if !outcome.rebatch
                && (params(h) != params(i)
                    || (matches!(i.kind(), Some(Kind::Rect | Kind::Image | Kind::Glyph | Kind::Gradient))
                        && RunKind::of(h) != RunKind::of(i)))
            {
                outcome.rebatch = true;
            }
            if outcome.invalidate_occlusion && outcome.layers_touched {
                if outcome.rebatch && outcome.layer_structure_changed {
                    break;
                }
                continue;
            }
            if same(std::slice::from_ref(h), std::slice::from_ref(i)) {
                continue;
            }
            let idx = (span.start + offset) as u32;
            if !outcome.invalidate_occlusion && !occlude::preserves_occlusion(h, i) {
                outcome.invalidate_occlusion = true;
            }
            if !outcome.layers_touched
                && (matches!(h.kind(), Some(Kind::Layer | Kind::LayerEnd))
                    || matches!(i.kind(), Some(Kind::Layer | Kind::LayerEnd))
                    || index_in_scopes(idx, scopes))
            {
                outcome.layers_touched = true;
            }
        }
        held[span.clone()].copy_from_slice(&next[span.clone()]);
        outcome.uploaded_spans += 1;
        outcome.uploaded_instances += span.len() as u64;
        write_promoted_with(scratch, span.start, &next[span], |off, bytes| {
            writes.push((off, bytes.to_vec()));
        });
    };

    let mut open: Option<std::ops::Range<usize>> = None;
    for start in (0..shared).step_by(BLOCK) {
        let end = (start + BLOCK).min(shared);
        let differs = |i: &usize| !same(&next[*i..=*i], &held[*i..=*i]);
        let first = if differs(&start) {
            start
        } else if same(&next[start..end], &held[start..end]) {
            continue;
        } else {
            (start + 1..end).find(differs).unwrap_or(start)
        };
        let last = (first..end).rfind(differs).map_or(end, |i| i + 1);
        if outcome.first_changed.is_none() {
            outcome.first_changed = Some(first);
        }
        match &mut open {
            Some(o) if first <= o.end + MAX_COALESCE_GAP as usize => o.end = last,
            _ => {
                if let Some(o) = open.replace(first..last) {
                    flush(&mut held, &mut scratch, &mut writes, o, &mut outcome);
                }
            }
        }
    }
    if !same_len && outcome.first_changed.is_none() {
        outcome.first_changed = Some(shared);
    }
    if next.len() > shared {
        match &mut open {
            Some(o) if shared <= o.end + MAX_COALESCE_GAP as usize => o.end = next.len(),
            _ => {
                if let Some(o) = open.replace(shared..next.len()) {
                    flush(&mut held, &mut scratch, &mut writes, o, &mut outcome);
                }
            }
        }
    }
    if let Some(span) = open {
        flush(&mut held, &mut scratch, &mut writes, span, &mut outcome);
    }
    let cap = scratch.capacity();
    (outcome, writes, held, cap)
}

/// Independent reference hash diff using unconditional full `image_fast::write_promoted_with`.
fn ref_diff_with_hashes(
    prev: &[Instance],
    next: &[Instance],
) -> (DiffOutcome, WriteLog, Vec<BlockDigest>, usize) {
    let mut hashes = digest_all(prev);
    let mut scratch = Vec::new();
    let mut writes = WriteLog::new();
    let new_blocks = next.len().div_ceil(BLOCK);
    let mut rebatch = next.len() != prev.len();
    let mut changed = rebatch;
    let (mut spans, mut written) = (0u64, 0u64);
    let shared_blocks = new_blocks.min(hashes.len());
    hashes.resize(new_blocks, BlockDigest::ZERO);
    let mut first_changed: Option<usize> = None;
    let mut open: Option<std::ops::Range<usize>> = None;
    for b in 0..new_blocks {
        let start = b * BLOCK;
        let end = (start + BLOCK).min(next.len());
        let bytes_hash = hash_block_bytes(&next[start..end]);
        if b < shared_blocks && hashes[b].bytes == bytes_hash {
            if let Some(span) = open.take() {
                spans += 1;
                written += span.len() as u64;
                write_promoted_with(&mut scratch, span.start, &next[span], |off, bytes| {
                    writes.push((off, bytes.to_vec()));
                });
            }
            continue;
        }
        if first_changed.is_none() {
            first_changed = Some(start);
        }
        let batch_hash = hash_block_batch(&next[start..end]);
        if b >= shared_blocks || hashes[b].batch != batch_hash {
            rebatch = true;
        }
        hashes[b] = BlockDigest { bytes: bytes_hash, batch: batch_hash };
        changed = true;
        match &mut open {
            Some(o) if o.end == start => o.end = end,
            _ => {
                if let Some(span) = open.replace(start..end) {
                    spans += 1;
                    written += span.len() as u64;
                    write_promoted_with(&mut scratch, span.start, &next[span], |off, bytes| {
                        writes.push((off, bytes.to_vec()));
                    });
                }
            }
        }
    }
    if let Some(span) = open {
        spans += 1;
        written += span.len() as u64;
        write_promoted_with(&mut scratch, span.start, &next[span], |off, bytes| {
            writes.push((off, bytes.to_vec()));
        });
    }
    let cap = scratch.capacity();
    let shared = next.len().min(prev.len());
    let mut outcome = DiffOutcome::full(changed, rebatch, spans, written);
    outcome.first_changed = first_changed
        .map(|fc| fc.min(shared))
        .or_else(|| (next.len() != prev.len()).then_some(shared));
    (outcome, writes, hashes, cap)
}

fn assert_shadow_and_hash_parity(
    prev: &[Instance],
    next: &[Instance],
    occ_valid: bool,
    layer_scopes: Option<&[(u32, u32)]>,
    expect_zero_scratch: bool,
    label: &str,
) -> (DiffOutcome, WriteLog) {
    // 1. Shadow diff parity against naive reference.
    let (ref_out, ref_writes, ref_held, ref_cap) = ref_diff_with_shadow(prev, next, occ_valid, layer_scopes);
    let mut held = prev.to_vec();
    let mut scratch = Vec::new();
    let mut writes = WriteLog::new();
    let out = diff_with_shadow_with(&mut held, &mut scratch, next, occ_valid, layer_scopes, |off, bytes| {
        writes.push((off, bytes.to_vec()));
    });
    assert_eq!(out, ref_out, "{label}: shadow DiffOutcome mismatch");
    assert_eq!(writes, ref_writes, "{label}: shadow uploaded (offset, bytes) mismatch");
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&held),
        bytemuck::cast_slice::<Instance, u8>(&ref_held),
        "{label}: shadow held baseline must stay exact unpromoted CPU bytes",
    );
    assert_eq!(scratch.capacity(), ref_cap, "{label}: shadow scratch capacity mismatch");
    if expect_zero_scratch {
        assert_eq!(scratch.capacity(), 0, "{label}: non-image shadow span must allocate zero scratch");
    }
    let mut gpu = seed_gpu_bytes(prev);
    apply_writes(&mut gpu, next.len(), &writes);
    assert_gpu_matches_expected(&gpu, next, &format!("{label} (shadow)"));

    // 2. Hash diff parity against naive reference.
    let (href_out, href_writes, href_digests, href_cap) = ref_diff_with_hashes(prev, next);
    let mut hashes = digest_all(prev);
    let mut hscratch = Vec::new();
    let mut hwrites = WriteLog::new();
    let hout = diff_with_hashes_with(&mut hashes, &mut hscratch, next, prev.len(), |off, bytes| {
        hwrites.push((off, bytes.to_vec()));
    });
    assert_eq!(hout, href_out, "{label}: hash DiffOutcome mismatch");
    assert_eq!(hwrites, href_writes, "{label}: hash uploaded (offset, bytes) mismatch");
    assert_eq!(hashes, href_digests, "{label}: hash BlockDigests mismatch");
    assert_eq!(hscratch.capacity(), href_cap, "{label}: hash scratch capacity mismatch");
    if expect_zero_scratch {
        assert_eq!(hscratch.capacity(), 0, "{label}: non-image hash span must allocate zero scratch");
    }
    let mut hgpu = seed_gpu_bytes(prev);
    apply_writes(&mut hgpu, next.len(), &hwrites);
    assert_gpu_matches_expected(&hgpu, next, &format!("{label} (hashes)"));

    (out, writes)
}

#[test]
fn span_image_scan_state_machine_and_direct_write_parity() {
    let r = rect(0.0, 0.0, 16.0, 16.0);
    let g = glyph(4.0, 4.0, 0);
    let s = scaled_image(8.0, 8.0);
    let n = nearest_image(12.0, 12.0);
    let p0 = unit_image(16.0, 16.0, 32.0, 32.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    let p1 = unit_image(48.0, 16.0, 16.0, 16.0, 0);

    // Non-promotable slice (includes scaled + already-nearest images): ProvenNone writes directly.
    let non_promotable = [r, g, s, n, triangle(0.0, 0.0, 7), segment(0.0, 0.0)];
    let mut scan = SpanImageScan::ProvenNone;
    for (idx, inst) in non_promotable.iter().enumerate() {
        scan.observe(idx, inst);
    }
    assert_eq!(scan, SpanImageScan::ProvenNone);
    let mut scratch = Vec::new();
    assert!(prepare_promoted_subslice_with_scan(&non_promotable, &mut scratch, scan).is_none());
    assert_eq!(scratch.capacity(), 0);

    // Mixed slice: observe yields exact Bounds; Prefix and merged block scans match Unknown.
    let mixed = [r, g, p0, s, n, p1, r];
    let mut mixed_scan = SpanImageScan::ProvenNone;
    for (idx, inst) in mixed.iter().enumerate() {
        mixed_scan.observe(idx, inst);
    }
    assert_eq!(mixed_scan, SpanImageScan::Bounds { first: 2, last: 5 });

    // Merge two contiguous halves.
    let mut left = SpanImageScan::ProvenNone;
    for (idx, inst) in mixed[..4].iter().enumerate() {
        left.observe(idx, inst);
    }
    let mut right = SpanImageScan::ProvenNone;
    for (idx, inst) in mixed[4..].iter().enumerate() {
        right.observe(idx, inst);
    }
    assert_eq!(left, SpanImageScan::Bounds { first: 2, last: 2 });
    assert_eq!(right, SpanImageScan::Bounds { first: 1, last: 1 });
    left.merge_shifted(4, right);
    assert_eq!(left, SpanImageScan::Bounds { first: 2, last: 5 });

    // Every valid scan representation emits identical (offset, bytes) writes.
    let scans = [
        SpanImageScan::Unknown,
        SpanImageScan::Bounds { first: 2, last: 5 },
        SpanImageScan::ProvenNone.truncated_at(2),
        SpanImageScan::Bounds { first: 2, last: 2 }.truncated_at(4),
        SpanImageScan::Bounds { first: 2, last: 5 }.truncated_at(6),
        SpanImageScan::ProvenNone.truncated_at(0),
    ];
    let mut baseline_writes = WriteLog::new();
    let mut ref_scratch = Vec::new();
    write_promoted_with(&mut ref_scratch, 11, &mixed, |off, bytes| {
        baseline_writes.push((off, bytes.to_vec()));
    });
    for candidate in scans {
        let mut s_buf = Vec::new();
        let mut out_writes = WriteLog::new();
        write_promoted_with_scan(&mut s_buf, 11, &mixed, candidate, |off, bytes| {
            out_writes.push((off, bytes.to_vec()));
        });
        assert_eq!(out_writes, baseline_writes, "scan={candidate:?} must match full scan");
        assert!(s_buf.is_empty());
    }
}

#[test]
fn unchanged_sparse_and_dense_geometry_only_frames_skip_image_rescan() {
    let base: Vec<Instance> = (0..5 * BLOCK)
        .map(|i| match i % 4 {
            0 => rect((i % 32) as f32 * 4.0, (i / 32) as f32 * 4.0, 6.0, 6.0),
            1 => triangle((i % 32) as f32 * 4.0, (i / 32) as f32 * 4.0, 7),
            2 => segment((i % 32) as f32 * 4.0, (i / 32) as f32 * 4.0),
            _ => glyph((i % 32) as f32 * 4.0, (i / 32) as f32 * 4.0, 0),
        })
        .collect();

    // 1. Unchanged frame: zero spans, zero bytes, zero scratch.
    let (out, writes) = assert_shadow_and_hash_parity(&base, &base, true, Some(&[]), true, "unchanged");
    assert_eq!((out.uploaded_spans, out.uploaded_instances), (0, 0));
    assert!(writes.is_empty());
    assert!(!out.rebatch && !out.invalidate_occlusion && !out.layers_touched && !out.layer_structure_changed);

    // 2. Sparse updates in non-adjacent blocks (blocks 0, 2, 4): three ProvenNone spans, no rebatch.
    let mut sparse = base.clone();
    sparse[3].fill = [0.8, 0.1, 0.1, 1.0];
    sparse[2 * BLOCK + 11].fill = [0.1, 0.8, 0.1, 1.0];
    sparse[4 * BLOCK + 7].fill = [0.1, 0.1, 0.8, 1.0];
    let (out, writes) = assert_shadow_and_hash_parity(&base, &sparse, true, Some(&[]), true, "sparse_geom");
    assert_eq!((out.uploaded_spans, out.uploaded_instances), (3, 3));
    assert_eq!(writes.len(), 3);
    assert!(!out.rebatch && !out.invalidate_occlusion && !out.layers_touched && !out.layer_structure_changed);

    // Verify classifier directly proves ProvenNone on each dirty block and span.
    for span in [3..4, (2 * BLOCK + 11)..(2 * BLOCK + 12), (4 * BLOCK + 7)..(4 * BLOCK + 8)] {
        let mut check = DiffOutcome::default();
        assert_eq!(classify_shadow_span(&base, &sparse, span, &[], &mut check), SpanImageScan::ProvenNone);
    }
    let (batch_h, block_scan) = hash_block_batch_and_images(&sparse[..BLOCK]);
    assert_eq!(batch_h, hash_block_batch(&sparse[..BLOCK]));
    assert_eq!(block_scan, SpanImageScan::ProvenNone);

    // 3. Dense geometry-only frame (all 5 blocks move — Busybody-style): single ProvenNone span!
    let mut dense = base.clone();
    for inst in &mut dense {
        inst.rect[0] += 1.0;
    }
    let mut check = DiffOutcome {
        layer_structure_changed: true,
        layers_touched: true,
        ..DiffOutcome::default()
    };
    assert_eq!(
        classify_shadow_span(&base, &dense, 0..dense.len(), &[], &mut check),
        SpanImageScan::ProvenNone,
        "dense geometry update with no rebatch must prove ProvenNone across entire span",
    );
    assert!(!check.rebatch);
    assert!(check.invalidate_occlusion);
    let (out, writes) = assert_shadow_and_hash_parity(&base, &dense, true, None, true, "dense_geom");
    assert_eq!((out.uploaded_spans, out.uploaded_instances), (1, dense.len() as u64));
    assert_eq!(writes.len(), 1);
    assert!(!out.rebatch);
    assert!(out.invalidate_occlusion && out.layers_touched && out.layer_structure_changed);
}

#[test]
fn mixed_glyph_and_image_frames_preserve_every_promotion_including_unchanged_gap_images() {
    let mut base: Vec<Instance> = (0..4 * BLOCK)
        .map(|i| {
            if i % 2 == 0 {
                glyph((i % 32) as f32 * 8.0, (i / 32) as f32 * 16.0, 0)
            } else {
                rect((i % 32) as f32 * 8.0, (i / 32) as f32 * 16.0, 12.0, 12.0)
            }
        })
        .collect();
    // Place promotable, scaled, and already-nearest images across blocks.
    base[10] = unit_image(0.0, 0.0, 24.0, 24.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    base[40] = scaled_image(32.0, 0.0);
    base[BLOCK + 12] = unit_image(64.0, 0.0, 32.0, 32.0, 0);
    base[2 * BLOCK + 5] = nearest_image(96.0, 0.0);
    base[3 * BLOCK + 20] = unit_image(128.0, 0.0, 16.0, 16.0, shader_consts::IMAGE_FLAG_TINT);

    // 1. Dirty slots at 5 and 30 merge into one span 5..31 containing UNCHANGED promotable image at 10!
    let mut gap_change = base.clone();
    gap_change[5].fill = [0.2, 0.9, 0.3, 1.0];
    gap_change[30].fill = [0.9, 0.2, 0.3, 1.0];
    let mut check = DiffOutcome::default();
    assert_eq!(
        classify_shadow_span(&base, &gap_change, 5..31, &[], &mut check),
        SpanImageScan::Bounds { first: 5, last: 5 },
        "unchanged promotable image inside merged dirty span must be recorded at relative offset 5",
    );
    let (out, writes) = assert_shadow_and_hash_parity(&base, &gap_change, true, Some(&[]), false, "unchanged_gap_image");
    assert_eq!((out.uploaded_spans, out.uploaded_instances), (1, 26));
    // Prefix 5..10, promoted [10], suffix 11..31 -> 3 writes.
    assert_eq!(writes.len(), 3);

    // 2. Dirty span spanning blocks 2 (only nearest_image) stays ProvenNone with zero scratch.
    let mut only_non_promotable = base.clone();
    only_non_promotable[2 * BLOCK + 1].fill = [0.4, 0.5, 0.6, 1.0];
    only_non_promotable[2 * BLOCK + 10].fill = [0.6, 0.5, 0.4, 1.0];
    let mut check_np = DiffOutcome::default();
    assert_eq!(
        classify_shadow_span(&base, &only_non_promotable, (2 * BLOCK + 1)..(2 * BLOCK + 11), &[], &mut check_np),
        SpanImageScan::ProvenNone,
        "already-nearest image inside dirty span must still prove ProvenNone",
    );
    assert_shadow_and_hash_parity(&base, &only_non_promotable, true, Some(&[]), true, "nearest_only_span");

    // 3. Multi-block dirty span touching all 4 blocks: merges bounds across blocks cleanly.
    let mut all_moved = base.clone();
    for inst in &mut all_moved {
        inst.rect[0] += 1.0;
    }
    let (out, writes) = assert_shadow_and_hash_parity(&base, &all_moved, true, Some(&[]), false, "mixed_all_moved");
    assert_eq!((out.uploaded_spans, out.uploaded_instances), (1, all_moved.len() as u64));
    // Promotable images at 10, BLOCK+12, 3*BLOCK+20 -> prefix 0..10, promoted 10..=212, suffix 213..256.
    assert_eq!(writes.len(), 3);

    // 4. Patched loop-only slots: unchanged promotable image inside contiguous patched range [9, 10, 11].
    let mut patched_next = base.clone();
    patched_next[9].fill = [0.7, 0.7, 0.1, 1.0];
    patched_next[11].fill = [0.1, 0.7, 0.7, 1.0];
    let patched = [9u32, 10, 11, (2 * BLOCK + 4) as u32];
    patched_next[2 * BLOCK + 4].fill = [0.5, 0.2, 0.8, 1.0];

    let mut check_p = DiffOutcome::default();
    assert_eq!(
        classify_patched_span(&base, &patched_next, 9, 12, &[], &mut check_p),
        SpanImageScan::Bounds { first: 1, last: 1 },
    );
    assert_eq!(
        classify_patched_span(&base, &patched_next, 2 * BLOCK + 4, 2 * BLOCK + 5, &[], &mut check_p),
        SpanImageScan::ProvenNone,
    );

    let mut held = base.clone();
    let mut scratch = Vec::new();
    let mut pwrites = WriteLog::new();
    let pout = write_patched_slots_with(&mut held, &mut scratch, &patched_next, &patched, true, Some(&[]), |off, bytes| {
        pwrites.push((off, bytes.to_vec()));
    });
    assert_eq!((pout.uploaded_spans, pout.uploaded_instances), (2, 4));
    assert!(!pout.rebatch && !pout.invalidate_occlusion && !pout.layers_touched && !pout.layer_structure_changed);
    assert_eq!(
        bytemuck::cast_slice::<Instance, u8>(&held),
        bytemuck::cast_slice::<Instance, u8>(&patched_next),
        "write_patched_slots must keep held unpromoted",
    );
    let mut pgpu = seed_gpu_bytes(&base);
    apply_writes(&mut pgpu, patched_next.len(), &pwrites);
    assert_gpu_matches_expected(&pgpu, &patched_next, "write_patched_slots mixed");
}

#[test]
fn early_exit_and_changed_length_frames_never_miss_tail_image_promotions() {
    let mut base: Vec<Instance> = (0..3 * BLOCK)
        .map(|i| rect((i % 16) as f32 * 8.0, (i / 16) as f32 * 8.0, 12.0, 12.0))
        .collect();
    base[2] = unit_image(0.0, 0.0, 16.0, 16.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    base[20] = unit_image(20.0, 0.0, 16.0, 16.0, 0);
    base[50] = unit_image(40.0, 0.0, 16.0, 16.0, shader_consts::IMAGE_FLAG_TINT);

    // 1. Mid-span early exit: at slot 10 a Layer record triggers all 4 flags, breaking before slot 20 & 50.
    let mut mid_break = base.clone();
    mid_break[0].rect[0] += 1.0; // invalidates occlusion on slot 0
    mid_break[10] = Instance::begin_layer([0.0, 0.0, 64.0, 64.0], NO_CLIP, LayerSpec::default());
    mid_break[55].rect[0] += 1.0; // stretches dirty span through 0..56 (past promotable images at 2, 20, 50)

    let mut check = DiffOutcome {
        invalidate_occlusion: true,
        layers_touched: true,
        ..DiffOutcome::default()
    };
    let scan = classify_shadow_span(&base, &mid_break, 0..56, &[], &mut check);
    assert_eq!(
        scan,
        SpanImageScan::Prefix { scanned: 10, bounds: Some((2, 2)) },
        "early exit at slot 10 must preserve scanned prefix bounds (2..=2) and defer tail 10..56",
    );
    assert!(check.rebatch && check.layer_structure_changed);
    assert_shadow_and_hash_parity(&base, &mid_break, false, None, false, "early_exit_mid_span");

    // 2. Early exit right ON a promotable image slot (slot 20 transitions Rect -> promotable Image):
    //    slot 20 is NOT in scanned prefix 0..20 and MUST be promoted by the tail scan!
    let mut break_on_img = base.clone();
    break_on_img[2] = rect(0.0, 0.0, 12.0, 12.0);
    break_on_img[20] = rect(20.0, 0.0, 12.0, 12.0);
    let mut next_on_img = break_on_img.clone();
    next_on_img[0].rect[0] += 1.0;
    next_on_img[20] = unit_image(20.0, 0.0, 16.0, 16.0, 0);
    next_on_img[30].rect[0] += 1.0;
    let mut check2 = DiffOutcome {
        invalidate_occlusion: true,
        layers_touched: true,
        layer_structure_changed: true,
        ..DiffOutcome::default()
    };
    assert_eq!(
        classify_shadow_span(&break_on_img, &next_on_img, 0..31, &[], &mut check2),
        SpanImageScan::Prefix { scanned: 20, bounds: None },
    );
    assert_shadow_and_hash_parity(&break_on_img, &next_on_img, false, None, false, "early_exit_on_image_slot");

    // 3. Changed-length grow (appending geometry + promotable images in tail):
    //    all 4 flags start set -> classify_shadow_span exits immediately with Unknown, tail images promote.
    let mut grown = base.clone();
    grown.extend([
        triangle(0.0, 0.0, 7),
        unit_image(80.0, 0.0, 32.0, 32.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED),
        glyph(120.0, 0.0, 0),
    ]);
    let mut check_grow = DiffOutcome {
        rebatch: true,
        layer_structure_changed: true,
        invalidate_occlusion: true,
        layers_touched: true,
        ..DiffOutcome::default()
    };
    assert_eq!(
        classify_shadow_span(&base, &grown, 0..base.len(), &[], &mut check_grow),
        SpanImageScan::Unknown,
    );
    assert_shadow_and_hash_parity(&base, &grown, true, Some(&[]), false, "changed_len_grow");

    // 4. Changed-length grow (pure geometry tail, zero images anywhere): zero scratch allocated.
    let geom_base: Vec<Instance> = (0..2 * BLOCK).map(|i| triangle(i as f32, 0.0, 7)).collect();
    let mut geom_grown = geom_base.clone();
    geom_grown.extend((0..37).map(|i| segment(i as f32, 10.0)));
    assert_shadow_and_hash_parity(&geom_base, &geom_grown, true, Some(&[]), true, "changed_len_geom_grow");

    // 5. Changed-length shrink (with edits in remaining prefix containing promotable image at 20).
    let mut shrunk = base[..BLOCK + 10].to_vec();
    shrunk[15].rect[0] += 2.0;
    assert_shadow_and_hash_parity(&base, &shrunk, true, Some(&[]), false, "changed_len_shrink");
}

#[cfg(not(target_arch = "wasm32"))]
#[test]
fn renderer_upload_paths_preserve_batch_counts_promotion_and_loss_recovery() {
    let Some(gpu) = Gpu::test_headless_or_noop() else { return };
    let (device, queue) = (&gpu.device, &gpu.queue);
    let mut renderer = Renderer::new(device, OFFSCREEN_FORMAT);
    let mut atlas = Atlas::new();
    let images = ImageAtlas::default();
    let viewport = (320, 240);

    // 1. Dense geometry-only UI frame: zero promoted scratch allocation across init, unchanged,
    //    sparse, dense move, and patched frames.
    let mut geom: Vec<Instance> = (0..3 * BLOCK)
        .map(|i| if i % 2 == 0 { triangle((i % 16) as f32 * 4.0, (i / 16) as f32 * 4.0, 7) } else { segment(i as f32, 8.0) })
        .collect();
    renderer.next_instances(1, None, &geom);
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    assert_eq!(renderer.uploads.promoted_capacity(), 0);
    let batches_init = renderer.uploads.batch_runs;
    let kinds_init = renderer.kinds.clone();

    // Unchanged frame writes 0 bytes and does not rebatch.
    let s0 = renderer.uploads.stats();
    renderer.next_instances(2, None, &geom);
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    let s1 = renderer.uploads.stats();
    assert_eq!((s1.writes - s0.writes, s1.bytes - s0.bytes), (0, 0));
    assert_eq!(renderer.uploads.batch_runs, batches_init);
    assert_eq!(renderer.uploads.promoted_capacity(), 0);

    // Dense geometry position update: single direct write, zero rebatch, zero scratch.
    for inst in &mut geom {
        inst.rect[0] += 1.0;
    }
    let s2 = renderer.uploads.stats();
    renderer.next_instances(3, None, &geom);
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    let s3 = renderer.uploads.stats();
    assert_eq!(s3.writes - s2.writes, 1);
    assert_eq!(s3.bytes - s2.bytes, (geom.len() * size_of::<Instance>()) as u64);
    assert_eq!(renderer.uploads.batch_runs, batches_init);
    assert_eq!(renderer.kinds, kinds_init);
    assert_eq!(renderer.uploads.promoted_capacity(), 0);

    // Patched geometry update: single slot write, zero rebatch, zero scratch.
    geom[17].fill = [0.9, 0.1, 0.2, 1.0];
    let s4 = renderer.uploads.stats();
    renderer.next_instances(3, Some(vec![17]), &geom);
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    let s5 = renderer.uploads.stats();
    assert_eq!(s5.writes - s4.writes, 1);
    assert_eq!(s5.bytes - s4.bytes, size_of::<Instance>() as u64);
    assert_eq!(renderer.uploads.batch_runs, batches_init);
    assert_eq!(renderer.uploads.promoted_capacity(), 0);

    // 2. Insert a promotable 1:1 image: triggers rebatch and tight scratch allocation while
    //    keeping `last_instances()` unpromoted.
    geom[BLOCK + 5] = unit_image(16.0, 16.0, 32.0, 32.0, shader_consts::IMAGE_FLAG_PREMULTIPLIED);
    renderer.next_instances(4, None, &geom);
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    assert_eq!(renderer.uploads.batch_runs, batches_init + 1);
    assert!(renderer.uploads.promoted_capacity() >= 1 && renderer.uploads.promoted_capacity() < 32);
    let held = renderer.last_instances().expect("shadow active");
    assert_eq!(
        held[BLOCK + 5].params[2] as u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED,
        "held shadow must stay unpromoted so Damage and future diffs remain exact",
    );

    // 3. Idle demotion (Shadow -> Hashes) and wake with one changed block containing the image.
    renderer.give_back(false, &mut atlas.resident_caches, &images);
    assert_eq!(renderer.uploads.hash_block_count(), 3);
    geom[BLOCK + 1].rect[0] += 2.0;
    let sw0 = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    let sw1 = renderer.uploads.stats();
    assert_eq!(sw1.bytes - sw0.bytes, (BLOCK * size_of::<Instance>()) as u64);
    // Prefix (BLOCK..BLOCK+5) + promoted [BLOCK+5] + suffix (BLOCK+6..2*BLOCK) = 3 writes.
    assert_eq!(sw1.writes - sw0.writes, 3);

    // 4. Abandoned-encoder / device-loss recovery (`resend_uploads`) re-uploads full list cleanly.
    renderer.resend_uploads(&mut atlas);
    assert!(!renderer.uploads.globals_fallback_zeroed());
    assert_eq!(renderer.uploads.shadow_capacity(), 0);
    let globals_before = renderer.uploads.globals_writes;
    let sr0 = renderer.uploads.stats();
    renderer.prepare_ui(device, queue, &mut atlas, &geom, viewport);
    let sr1 = renderer.uploads.stats();
    let globals_delta = renderer.uploads.globals_writes - globals_before;
    assert!(renderer.uploads.globals_fallback_zeroed());
    assert_eq!(globals_delta, 2, "resend_uploads rewrites viewport (8 B) and tail (24 B)");
    assert_eq!(
        sr1.bytes - sr0.bytes,
        (geom.len() * size_of::<Instance>() + std::mem::size_of::<crate::render::Globals>()) as u64
            + rune_render_fx::layers::slab::PROJ_BYTES,
        "full recovery re-upload writes all instances, reset globals, and 16 B fallback projection",
    );
    assert_eq!(
        sr1.writes - sr0.writes,
        3 + globals_delta + 1,
        "full recovery re-upload still promotes [BLOCK+5] in 3 instance writes plus globals and fallback projection",
    );
    assert_eq!(renderer.uploads.shadow_len(), geom.len());
    assert_eq!(
        renderer.last_instances().expect("shadow restored")[BLOCK + 5].params[2] as u32,
        shader_consts::IMAGE_FLAG_PREMULTIPLIED,
        "restored shadow after loss stays unpromoted",
    );
}