//! Per-runtime upload-prefix stream tracker (`UploadPrefixTracker`) and lazy build-proof snapshot.

#![forbid(unsafe_code)]

use std::cell::Cell;

use super::retained;

/// Minimum instance count (and minimum combined skipped prefix + suffix) required to engage
/// `PaintKeep` upload-prefix certification (`1` upload diff block = `64` instances).
///
/// Below one block, `diff_with_shadow` compares the entire frame in a single vectorized sub-block
/// pass, which is cheaper than tree certification plus renderer-side proof and sentinel guards.
#[doc(hidden)] pub const MIN_UPLOAD_PREFIX_INSTANCES: usize = 64;

static NEXT_UPLOAD_STREAM_GEN: std::sync::atomic::AtomicU64 =
    std::sync::atomic::AtomicU64::new(1);

/// Lightweight `O(1)` snapshot captured at the end of [`crate::runtime::RuntimeCore::build`] so
/// prefix/suffix certification can run lazily on the first
/// [`crate::runtime::RuntimeCore::upload_prefix_proof`] query.
#[derive(Clone, Copy)]
#[doc(hidden)] pub struct PendingBuildProof {
    #[doc(hidden)] pub paint_count: u64,
    #[doc(hidden)] pub keep_frame: u64,
    #[doc(hidden)] pub nodes_gen: u64,
    #[doc(hidden)] pub scale_bits: u32,
    #[doc(hidden)] pub paint_vp_bits: [u32; 2],
    #[doc(hidden)] pub text_emit_key: u64,
    #[doc(hidden)] pub eligible: bool,
}

/// Per-runtime stream generation and lazily materialized certified same-offset prefix/suffix proof
/// emitted by `build()` or synchronized across in-place `loop_step` and shape-splice mutations.
#[doc(hidden)] pub struct UploadPrefixTracker {
    #[doc(hidden)] pub active_paint: u64,
    #[doc(hidden)] pub active_stream_gen: u64,
    #[doc(hidden)] pub active_len: usize,
    #[doc(hidden)] pub uploaded_paint: u64,
    #[doc(hidden)] pub uploaded_stream_gen: u64,
    #[doc(hidden)] pub uploaded_len: usize,
    /// Set once a host/renderer reports any GPU submission; preserved across `invalidate()` so an
    /// invalidated `uploaded_stream_gen == 0` is never mistaken for an untracked headless runtime.
    #[doc(hidden)] pub submission_tracked: bool,
    #[doc(hidden)] pub prev_paint: u64,
    #[doc(hidden)] pub prev_stream_gen: u64,
    #[doc(hidden)] pub prev_len: usize,
    #[doc(hidden)] pub prev_keep_len: usize,
    #[doc(hidden)] pub active_pass0_inst_end: Option<usize>,
    #[doc(hidden)] pub prev_pass0_inst_end: Option<usize>,
    #[doc(hidden)] pub retained_prev: Option<retained::PrevRetainedUpload>,
    #[doc(hidden)] pub active_retained_single: Option<retained::PrevSingleRetainedLayer>,
    #[doc(hidden)] pub loop_dirty_min_inst: usize,
    #[doc(hidden)] pub loop_dirty_max_end: usize,
    #[doc(hidden)] pub prev_loop_dirty_min: usize,
    #[doc(hidden)] pub prev_loop_dirty_max_end: usize,
    #[doc(hidden)] pub hold_build_frame: Option<u64>,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub check_mismatches_before: usize,
    #[cfg(debug_assertions)]
    #[doc(hidden)] pub verify_mismatches_before: usize,
    #[doc(hidden)] pub pending_build: Option<PendingBuildProof>,
    #[doc(hidden)] pub last_proof: Cell<Option<crate::render::UploadPrefixProof>>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub cert_scans: Cell<u64>,
    #[cfg(any(test, feature = "test-helpers"))]
    #[doc(hidden)] pub inh_eq_calls: Cell<u64>,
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
            submission_tracked: false,
            prev_paint: 0,
            prev_stream_gen: 0,
            prev_len: 0,
            prev_keep_len: 0,
            active_pass0_inst_end: None,
            prev_pass0_inst_end: None,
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
            #[cfg(any(test, feature = "test-helpers"))]
            cert_scans: Cell::new(0),
            #[cfg(any(test, feature = "test-helpers"))]
            inh_eq_calls: Cell::new(0),
        }
    }
}

impl UploadPrefixTracker {
    #[inline]
    #[doc(hidden)] pub fn alloc_stream_gen(&self) -> u64 {
        NEXT_UPLOAD_STREAM_GEN
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            .max(1)
    }

    #[inline]
    #[doc(hidden)] pub fn invalidate(&mut self) {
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
        self.active_pass0_inst_end = None;
        self.prev_pass0_inst_end = None;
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

    #[inline]
    pub(super) fn active_submitted(&self) -> bool {
        !self.submission_tracked
            || (self.uploaded_stream_gen != 0
                && self.active_stream_gen == self.uploaded_stream_gen
                && self.active_len == self.uploaded_len)
    }

    #[inline]
    pub(super) fn note_submitted(&mut self, paint: u64, next_gen: u64, len: usize) -> bool {
        self.submission_tracked = true;
        self.uploaded_paint = paint;
        self.uploaded_stream_gen = next_gen;
        self.uploaded_len = len;
        if self.active_stream_gen == next_gen && self.active_len == len {
            self.active_paint = paint;
            true
        } else {
            false
        }
    }

    #[inline]
    pub(super) fn note_untracked_submit(&mut self) {
        self.submission_tracked = true;
        (self.uploaded_paint, self.uploaded_stream_gen, self.uploaded_len) = (0, 0, 0);
        (self.active_paint, self.active_stream_gen, self.active_len) = (0, 0, 0);
    }
}

/// Clears any certified baseline ranges on a cached proof after bridge-only pose divergence while
/// preserving `next_stream_gen` and frame metadata so a subsequent full submission can re-anchor.
#[inline]
pub(super) fn clear_cached_proof(
    slot: &Cell<Option<crate::render::UploadPrefixProof>>,
    proof: crate::render::UploadPrefixProof,
) -> crate::render::UploadPrefixProof {
    if proof.base_stream_gen == 0
        && proof.base_paint == 0
        && proof.base_len == 0
        && !proof.has_clean_ranges()
    {
        return proof;
    }
    let empty = crate::render::UploadPrefixProof {
        base_paint: 0,
        base_stream_gen: 0,
        base_len: 0,
        prefix_len: 0,
        suffix_len: 0,
        clean_spans: [crate::render::upload::prefix::UploadCleanSpan::EMPTY;
            crate::render::upload::prefix::MAX_UPLOAD_CLEAN_SPANS],
        span_count: 0,
        prefix_has_layers: false,
        proof_compared_instances: 0,
        ..proof
    };
    slot.set(Some(empty));
    empty
}
