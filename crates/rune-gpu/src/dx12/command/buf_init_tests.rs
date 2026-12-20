use super::super::init::LazyInitShadow;
use super::super::scratch::{
    Dx12EncoderScratch, RecordedBufferState, SCRATCH_MAP_RETAIN_CAP, SCRATCH_VEC_RETAIN_CAP,
};
use super::{
    collect_pending_buffer_inits, is_fully_covered, merge_leading_overwrite, uncovered_spans,
};

#[test]
fn full_and_padded_overwrite_coverage() {
    let mut covered = None;
    assert!(!is_fully_covered(256, covered));
    assert_eq!(uncovered_spans(256, covered), (0, 0, 256));

    // Zero-sized aligned buffer needs no zero-fill even without coverage.
    assert!(is_fully_covered(0, None));
    assert_eq!(uncovered_spans(0, None), (0, 0, 0));

    // Full logical overwrite of a 64-byte buffer padded to 256 leaves [64..256) uncovered.
    merge_leading_overwrite(&mut covered, false, 0, 64);
    assert_eq!(covered, Some((0, 64)));
    assert!(!is_fully_covered(256, covered));
    assert_eq!(uncovered_spans(256, covered), (0, 64, 192));

    // Covering the full 0..aligned_size range eliminates all preamble zero-fills.
    merge_leading_overwrite(&mut covered, false, 0, 256);
    assert_eq!(covered, Some((0, 256)));
    assert!(is_fully_covered(256, covered));
    assert_eq!(uncovered_spans(256, covered), (0, 256, 0));

    // Coverage extending past aligned_size still clamps cleanly to fully covered.
    assert!(is_fully_covered(128, Some((0, 256))));
    assert_eq!(uncovered_spans(128, Some((0, 256))), (0, 128, 0));
}

#[test]
fn partial_overwrite_leaves_prefix_and_suffix_uncovered() {
    let mut covered = None;
    merge_leading_overwrite(&mut covered, false, 64, 960);
    assert_eq!(covered, Some((64, 1024)));
    assert!(!is_fully_covered(2048, covered));
    assert_eq!(uncovered_spans(2048, covered), (64, 1024, 1024));
    assert!(!is_fully_covered(1024, covered));
    assert_eq!(uncovered_spans(1024, covered), (64, 1024, 0));

    // Non-empty range starting past aligned_size leaves the full prefix uncovered.
    assert!(!is_fully_covered(256, Some((512, 1024))));
    assert_eq!(uncovered_spans(256, Some((512, 1024))), (256, 256, 0));
}

#[test]
fn adjacent_and_overlapping_overwrites_merge_into_one_span() {
    let mut covered = None;
    merge_leading_overwrite(&mut covered, false, 64, 64);
    assert_eq!(covered, Some((64, 128)));

    // Right-adjacent.
    merge_leading_overwrite(&mut covered, false, 128, 64);
    assert_eq!(covered, Some((64, 192)));

    // Left-adjacent closes the prefix.
    merge_leading_overwrite(&mut covered, false, 0, 64);
    assert_eq!(covered, Some((0, 192)));

    // Overlapping tail extends through aligned_size.
    merge_leading_overwrite(&mut covered, false, 160, 96);
    assert_eq!(covered, Some((0, 256)));
    assert!(is_fully_covered(256, covered));

    // Strictly contained write is a no-op; superset write expands both ends.
    let mut mid = Some((64, 192));
    merge_leading_overwrite(&mut mid, false, 80, 32);
    assert_eq!(mid, Some((64, 192)));
    merge_leading_overwrite(&mut mid, false, 32, 224);
    assert_eq!(mid, Some((32, 256)));
}

#[test]
fn disjoint_overwrite_keeps_wider_interval_and_earlier_on_tie() {
    // Later span strictly wider replaces earlier span.
    let mut covered = Some((0, 64));
    merge_leading_overwrite(&mut covered, false, 128, 256);
    assert_eq!(covered, Some((128, 384)));

    // Later span strictly narrower is discarded so the gap stays zero-filled.
    merge_leading_overwrite(&mut covered, false, 512, 64);
    assert_eq!(covered, Some((128, 384)));

    // Equal-width disjoint span keeps the earlier span.
    let mut tie = Some((0, 64));
    merge_leading_overwrite(&mut tie, false, 128, 64);
    assert_eq!(tie, Some((0, 64)));

    // Earlier-offset strictly wider disjoint span replaces the later span.
    let mut rev = Some((512, 576));
    merge_leading_overwrite(&mut rev, false, 0, 256);
    assert_eq!(rev, Some((0, 256)));
}

#[test]
fn sealing_blocks_coverage_before_write_and_between_writes() {
    // Read-before-clear: sealed before any write keeps coverage at None.
    let mut read_first = None;
    let sealed = true;
    merge_leading_overwrite(&mut read_first, sealed, 0, 256);
    assert_eq!(read_first, None);
    assert!(!is_fully_covered(256, read_first));

    // Read-between-two-clears: keeps the first clear and ignores the second.
    let mut covered = None;
    let mut sealed_between = false;
    merge_leading_overwrite(&mut covered, sealed_between, 0, 64);
    assert_eq!(covered, Some((0, 64)));
    sealed_between = true;
    merge_leading_overwrite(&mut covered, sealed_between, 64, 192);
    assert_eq!(covered, Some((0, 64)));
    assert_eq!(uncovered_spans(256, covered), (0, 64, 192));
}

#[test]
fn zero_length_and_overflowing_overwrites_are_ignored() {
    let mut covered = None;
    merge_leading_overwrite(&mut covered, false, 0, 0);
    merge_leading_overwrite(&mut covered, false, u64::MAX, 0);
    merge_leading_overwrite(&mut covered, false, u64::MAX, 1);
    merge_leading_overwrite(&mut covered, false, u64::MAX - 3, 4);
    merge_leading_overwrite(&mut covered, false, 1, u64::MAX);
    merge_leading_overwrite(&mut covered, false, u64::MAX, u64::MAX);
    assert_eq!(covered, None);

    // Non-overflowing range ending at u64::MAX is preserved and subsequent zero/overflow calls
    // leave it intact.
    merge_leading_overwrite(&mut covered, false, u64::MAX - 3, 3);
    assert_eq!(covered, Some((u64::MAX - 3, u64::MAX)));
    merge_leading_overwrite(&mut covered, false, u64::MAX, 0);
    merge_leading_overwrite(&mut covered, false, u64::MAX, 1);
    assert_eq!(covered, Some((u64::MAX - 3, u64::MAX)));

    let mut full_u64 = None;
    merge_leading_overwrite(&mut full_u64, false, 0, u64::MAX);
    assert_eq!(full_u64, Some((0, u64::MAX)));
    assert!(is_fully_covered(u64::MAX, full_u64));
    assert_eq!(uncovered_spans(u64::MAX, full_u64), (0, u64::MAX, 0));
}

#[test]
fn scratch_reset_and_empty_collection_preserve_clean_state() {
    fn assert_send<T: Send>() {}
    fn assert_coverage_fields(rec: &RecordedBufferState) -> (Option<(u64, u64)>, bool) {
        (rec.first_overwrite, rec.sealed_before_write)
    }
    assert_send::<RecordedBufferState>();
    let _ = assert_coverage_fields;

    let mut scratch = Dx12EncoderScratch::default();
    scratch.local_buf_states.reserve(SCRATCH_MAP_RETAIN_CAP * 2);
    scratch.initial_buf_states.reserve(SCRATCH_VEC_RETAIN_CAP * 2);
    scratch.finalize_local_states();
    assert!(scratch.local_buf_states.is_empty());
    assert!(scratch.initial_buf_states.is_empty());

    scratch.clear();
    assert!(scratch.is_empty());
    assert!(scratch.local_buf_states.capacity() <= SCRATCH_MAP_RETAIN_CAP);
    assert!(scratch.initial_buf_states.capacity() <= SCRATCH_VEC_RETAIN_CAP);

    let mut owner = LazyInitShadow::default();
    let shadow = owner.begin();
    let pending = collect_pending_buffer_inits(&scratch.initial_buf_states, &shadow);
    assert!(pending.entries.is_empty());
    assert!(!pending.needs_zero_copy);
}
