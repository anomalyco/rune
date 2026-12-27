use super::*;
mod bounds;
#[doc(hidden)] pub mod reports;
#[doc(hidden)] pub mod resolve;
#[doc(hidden)] pub use rune_el::runtime::layout_read::*;
#[doc(hidden)] pub use super::selection_rects_host as selection_rects;
#[doc(hidden)] pub use selection_rects::{FieldSelectionBoundsCache, FieldSelectionCache};

/// Maximum retained cold `LayoutSeen` rect entries across inactive tabs.
#[doc(hidden)] pub const COLD_LAYOUT_RECTS_CAP: usize = 256;
/// Maximum retained cold `LayoutSeen` anchor placement entries across inactive tabs.
#[doc(hidden)] pub const COLD_LAYOUT_PLACEMENTS_CAP: usize = 64;

/// Viewport and scale at which retained cold layout coordinates were settled.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColdLayoutEnv {
    viewport: (f32, f32),
    scale: f32,
}

/// Clock stamp of a cold `LayoutSeen` entry for `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum ColdStamp {
    /// Transitioned to cold during settle; awaiting the end-of-commit clock stamp.
    Pending,
    /// Stamped with a finite `RuntimeCore::memo_cold_clock()` reading (seconds).
    At(f64),
    /// Stamped with a non-finite reading: never age-expires (still bounded by LRU cap,
    /// `rest()`, `clear_memo()`, and viewport/scale changes).
    Unstamped,
}

impl ColdStamp {
    #[inline]
    fn from_clock(now_s: f64) -> Self {
        if now_s.is_finite() {
            Self::At(now_s)
        } else {
            Self::Unstamped
        }
    }
}

/// Explicit retention lifecycle for a cached `LayoutSeen` rect or anchor placement.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub enum RetentionPhase {
    /// Read in the most recently settled commit.
    Live,
    /// Not read in the latest commit; retained across tab switches until aged out or LRU-evicted.
    Cold {
        stamp: ColdStamp,
    },
}

impl RetentionPhase {
    #[inline]
    const fn new_cold() -> Self {
        Self::Cold {
            stamp: ColdStamp::Pending,
        }
    }

    #[inline]
    const fn is_cold(self) -> bool {
        matches!(self, Self::Cold { .. })
    }
}

/// Per-key retention metadata for a `LayoutSeen` rect or anchor placement.
#[derive(Clone, Copy, Debug, PartialEq)]
#[doc(hidden)] pub struct LayoutKeyRetention {
    /// Monotonic settle sequence (`LayoutSeen::settle_seq`) when this key was last read live.
    #[doc(hidden)] pub last_read_commit: u64,
    #[doc(hidden)] pub phase: RetentionPhase,
}

/// The last view's layout reads, what each key resolved to, and bounded cold entries retained
/// across tab switches so resident tabs see their last settled rects on Pass 1.
#[derive(Default)]
#[doc(hidden)] pub struct LayoutSeen {
    #[doc(hidden)] pub rects: LayoutRects,
    #[doc(hidden)] pub reads: LayoutReads,
    rect_retention: HashMap<String, LayoutKeyRetention>,
    placement_retention: HashMap<String, LayoutKeyRetention>,
    settle_seq: u64,
    settled_env: Option<ColdLayoutEnv>,
    /// Cached unclipped selection rectangles for the active watched text field (no layout `Rc` held).
    #[doc(hidden)] pub field_selection_cache: std::cell::RefCell<Option<FieldSelectionCache>>,
    /// Cached device-pixel union bounds and incremental paragraph summary for `Cx::field_selection_bounds`.
    #[doc(hidden)] pub field_selection_bounds_cache: std::cell::RefCell<Option<FieldSelectionBoundsCache>>,
    /// Whether `rects` are the last launch's, for the first view (`layout_seed`).
    #[cfg(not(target_arch = "wasm32"))]
    #[doc(hidden)] pub seeded: super::layout_seed::Seeded,
    /// Outer-frame ID that already ran a post-motion layout-read re-commit (caps re-commits
    /// and feedback reopens to one per outer frame across timer substeps).
    #[doc(hidden)] pub scroll_read_recommitted_frame: Option<u64>,
    /// Fallback per-`frame_step` guard used only when `last_outer_frame_id() == 0`.
    #[doc(hidden)] pub scroll_read_recommitted: bool,
    /// Whether `last_scroll_offsets` currently holds a recorded snapshot (distinct from empty).
    #[doc(hidden)] pub has_scroll_offsets: bool,
    /// Exact sorted `(node_id, offset_bits, x_shift_bits)` snapshot recorded when layout reads
    /// were last checked or committed; populated only while `!self.is_empty()`.
    #[doc(hidden)] pub last_scroll_offsets: Vec<(u64, u64, u64)>,
    /// Preserves unprompted commit semantics across a `PoseOnly` rejection or deferred
    /// post-clamp / timer-substep follow-up frame.
    #[doc(hidden)] pub pending_unprompted_scroll_read: bool,
}

impl LayoutSeen {
    #[doc(hidden)] pub fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }

    /// Drops the cached scroll-offset snapshot and pending unprompted flag when no layout reads
    /// remain, releasing any heap allocation once unused.
    #[inline]
    #[doc(hidden)] pub fn clear_scroll_offsets(&mut self) {
        if self.has_scroll_offsets
            || self.pending_unprompted_scroll_read
            || self.last_scroll_offsets.capacity() > 0
        {
            self.has_scroll_offsets = false;
            self.pending_unprompted_scroll_read = false;
            self.last_scroll_offsets.clear();
            self.last_scroll_offsets.shrink_to_fit();
        }
    }
}


impl RuntimeCore {
    /// Whether layout feedback may still cause a commit (see the module docs).
    #[doc(hidden)] pub fn layout_feedback_open(&self) -> bool {
        self.commit.feedback_open()
    }

    /// Non-mutating check for whether any recorded layout read differs from `layout_seen`.
    #[doc(hidden)] pub fn layout_reads_moved_peek(&mut self) -> bool {
        !self.commit.layout_seen.is_empty() && self.layout_moved_inner(None, None, false, false)
    }

    /// Counts a frame's commit toward [`ECHOES`]: `feedback` when layout reads or `on_layout`
    /// caused it, `other` when anything else did.
    #[doc(hidden)] pub fn count_layout_echo(&mut self, feedback: bool, other: bool) {
        let event = if other || self.scrolling() { FeedbackEvent::Reopened } else { FeedbackEvent::Commit { feedback, other } };
        self.commit.step_feedback(event);
    }

    /// A hand, momentum, an instant scroll or a glide moves a viewport.
    #[doc(hidden)] pub fn scrolling(&self) -> bool {
        self.scroll.scrolls.values().any(|st| st.direct() || st.moving())
    }

    /// Whether web GPU partial-damage planning should short-circuit to whole-frame rendering
    /// because any scroll viewport is actively moving or held by a touch scroll.
    ///
    /// Covers active touch pan/hold, wheel ease, momentum coast, glide/jump, and the final
    /// coast-landing snap tick while returning `false` on resting `ScrollMode::Pinned` viewports
    /// and expiring automatically on the next settled outer frame.
    #[cfg_attr(not(any(target_arch = "wasm32", any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn web_scroll_damage_active(&self) -> bool {
        let frame_id = self.frame.last_outer_frame_id();
        self.scrolling()
            || self.pointer.touch_scroll().is_some()
            || (frame_id != 0 && self.scroll.scroll_motion_frame == frame_id)
    }

    /// Whether any scroll viewport has ongoing scroll motion right now (active touch scroll,
    /// pending direct scroll, momentum coast, glide, or wheel ease). Unlike [`Self::scrolling`],
    /// this does not stay true from the one-step `hand.scrolling` latch after a scroll finishes
    /// and no later frame steps it.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", target_os = "macos", all(feature = "accessibility", target_os = "ios"), any(test, feature = "test-helpers"))), allow(dead_code))]
    #[doc(hidden)] pub fn a11y_scroll_active(&self) -> bool {
        self.pointer.touch_scroll().is_some()
            || self.scroll.scrolls.values().any(|st| {
                st.direct()
                    || st.coast().abs() > 1.0
                    || st.glide().is_some()
                    || st.mode.wheel().is_some()
                    || st.x.coast().abs() > 1.0
                    || st.x.carried()
                    || st.coast_elastic[0]
                    || st.coast_elastic[1]
            })
    }
}
