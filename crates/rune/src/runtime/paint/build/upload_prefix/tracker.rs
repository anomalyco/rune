//! Per-runtime upload-prefix stream tracker (`UploadPrefixTracker`) and lazy build-proof snapshot.

#![forbid(unsafe_code)]

use std::cell::Cell;

use super::retained;

/// Minimum instance count (and minimum combined skipped prefix + suffix) required to engage
/// `PaintKeep` upload-prefix certification (`1` upload diff block = `64` instances).
///
/// Below one block, `diff_with_shadow` compares the entire frame in a single vectorized sub-block
/// pass, which is cheaper than tree certification plus renderer-side proof and sentinel guards.
pub(in crate::runtime) const MIN_UPLOAD_PREFIX_INSTANCES: usize = 64;

static NEXT_UPLOAD_STREAM_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Lightweight `O(1)` snapshot captured at the end of [`crate::runtime::RuntimeCore::build`] so
/// prefix/suffix certification can run lazily on the first
/// [`crate::runtime::RuntimeCore::upload_prefix_proof`] query.
#[derive(Clone, Copy)]
pub(in crate::runtime) struct PendingBuildProof {
    pub(in crate::runtime) paint_count: u64,
    pub(in crate::runtime) keep_frame: u64,
    pub(in crate::runtime) nodes_gen: u64,
    pub(in crate::runtime) scale_bits: u32,
    pub(in crate::runtime) paint_vp_bits: [u32; 2],
    pub(in crate::runtime) text_emit_key: u64,
    pub(in crate::runtime) eligible: bool,
}

/// Per-runtime stream generation and lazily materialized certified same-offset prefix/suffix proof
/// emitted by `build()` or synchronized across in-place `loop_step` and shape-splice mutations.
pub(in crate::runtime) struct UploadPrefixTracker {
    pub(in crate::runtime) active_paint: u64,
    pub(in crate::runtime) active_stream_gen: u64,
    pub(in crate::runtime) active_len: usize,
    pub(in crate::runtime) uploaded_paint: u64,
    pub(in crate::runtime) uploaded_stream_gen: u64,
    pub(in crate::runtime) uploaded_len: usize,
    pub(in crate::runtime) prev_paint: u64,
    pub(in crate::runtime) prev_stream_gen: u64,
    pub(in crate::runtime) prev_len: usize,
    pub(in crate::runtime) prev_keep_len: usize,
    pub(super) retained_prev: Option<retained::PrevRetainedUpload>,
    pub(super) active_retained_single: Option<retained::PrevSingleRetainedLayer>,
    pub(in crate::runtime) loop_dirty_min_inst: usize,
    pub(in crate::runtime) loop_dirty_max_end: usize,
    pub(in crate::runtime) prev_loop_dirty_min: usize,
    pub(in crate::runtime) prev_loop_dirty_max_end: usize,
    pub(in crate::runtime) hold_build_frame: Option<u64>,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) check_mismatches_before: usize,
    #[cfg(debug_assertions)]
    pub(in crate::runtime) verify_mismatches_before: usize,
    pub(in crate::runtime) pending_build: Option<PendingBuildProof>,
    pub(in crate::runtime) last_proof: Cell<Option<crate::render::UploadPrefixProof>>,
    #[cfg(test)]
    pub(in crate::runtime) cert_scans: Cell<u64>,
    #[cfg(test)]
    pub(in crate::runtime) inh_eq_calls: Cell<u64>,
}

impl Default for UploadPrefixTracker {
    #[inline]
    fn default() -> Self {
        Self {
            active_paint: 0,
            active_stream_gen: 0,
            active_len: 0,
            uploaded_paint: 0,
            uploaded_stream_gen: 0,
            uploaded_len: 0,
            prev_paint: 0,
            prev_stream_gen: 0,
            prev_len: 0,
            prev_keep_len: 0,
            retained_prev: None,
            active_retained_single: None,
            loop_dirty_min_inst: usize::MAX,
            loop_dirty_max_end: 0,
            prev_loop_dirty_min: usize::MAX,
            prev_loop_dirty_max_end: 0,
            hold_build_frame: None,
            #[cfg(debug_assertions)]
            check_mismatches_before: 0,
            #[cfg(debug_assertions)]
            verify_mismatches_before: 0,
            pending_build: None,
            last_proof: Cell::new(None),
            #[cfg(test)]
            cert_scans: Cell::new(0),
            #[cfg(test)]
            inh_eq_calls: Cell::new(0),
        }
    }
}

impl UploadPrefixTracker {
    #[inline]
    pub(in crate::runtime) fn alloc_stream_gen(&self) -> u64 {
        NEXT_UPLOAD_STREAM_GEN
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .max(1)
    }

    #[inline]
    pub(in crate::runtime) fn invalidate(&mut self) {
        self.active_paint = 0;
        self.active_stream_gen = 0;
        self.active_len = 0;
        self.uploaded_paint = 0;
        self.uploaded_stream_gen = 0;
        self.uploaded_len = 0;
        self.prev_paint = 0;
        self.prev_stream_gen = 0;
        self.prev_len = 0;
        self.prev_keep_len = 0;
        self.retained_prev = None;
        self.active_retained_single = None;
        self.loop_dirty_min_inst = usize::MAX;
        self.loop_dirty_max_end = 0;
        self.prev_loop_dirty_min = usize::MAX;
        self.prev_loop_dirty_max_end = 0;
        self.hold_build_frame = None;
        #[cfg(debug_assertions)]
        {
            self.check_mismatches_before = 0;
            self.verify_mismatches_before = 0;
        }
        self.pending_build = None;
        self.last_proof.set(None);
    }
}
