use super::*;
pub(in crate::runtime) mod reports;
mod resolve;
pub(crate) use rune_el::runtime::layout_read::*;
pub(crate) use super::selection_rects_host as selection_rects;
pub(crate) use selection_rects::FieldSelectionCache;

/// Maximum retained cold `LayoutSeen` rect entries across inactive tabs.
pub(crate) const COLD_LAYOUT_RECTS_CAP: usize = 256;
/// Maximum retained cold `LayoutSeen` anchor placement entries across inactive tabs.
pub(crate) const COLD_LAYOUT_PLACEMENTS_CAP: usize = 64;

/// Viewport and scale at which retained cold layout coordinates were settled.
#[derive(Clone, Copy, Debug, PartialEq)]
struct ColdLayoutEnv {
    viewport: (f32, f32),
    scale: f32,
}

/// Clock stamp of a cold `LayoutSeen` entry for `TrimUnused` age expiry.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum ColdStamp {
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
pub(crate) enum RetentionPhase {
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
pub(crate) struct LayoutKeyRetention {
    /// Monotonic settle sequence (`LayoutSeen::settle_seq`) when this key was last read live.
    pub(crate) last_read_commit: u64,
    pub(crate) phase: RetentionPhase,
}

/// The last view's layout reads, what each key resolved to, and bounded cold entries retained
/// across tab switches so resident tabs see their last settled rects on Pass 1.
#[derive(Default)]
pub(crate) struct LayoutSeen {
    pub(crate) rects: LayoutRects,
    pub(super) reads: LayoutReads,
    rect_retention: HashMap<String, LayoutKeyRetention>,
    placement_retention: HashMap<String, LayoutKeyRetention>,
    settle_seq: u64,
    settled_env: Option<ColdLayoutEnv>,
    /// Cached unclipped selection rectangles for the active watched text field (no layout `Rc` held).
    pub(in crate::runtime) field_selection_cache: std::cell::RefCell<Option<FieldSelectionCache>>,
    /// Whether `rects` are the last launch's, for the first view (`layout_seed`).
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) seeded: super::layout_seed::Seeded,
}

impl LayoutSeen {
    pub(crate) fn is_empty(&self) -> bool {
        self.reads.is_empty()
    }
}


impl RuntimeCore {
    /// Whether layout feedback may still cause a commit (see the module docs).
    pub(super) fn layout_feedback_open(&self) -> bool {
        self.commit.feedback_open()
    }

    /// Counts a frame's commit toward [`ECHOES`]: `feedback` when layout reads or `on_layout`
    /// caused it, `other` when anything else did.
    pub(super) fn count_layout_echo(&mut self, feedback: bool, other: bool) {
        let event = if other || self.scrolling() { FeedbackEvent::Reopened } else { FeedbackEvent::Commit { feedback, other } };
        self.commit.step_feedback(event);
    }

    /// A hand, momentum, an instant scroll or a glide moves a viewport.
    pub(crate) fn scrolling(&self) -> bool {
        self.scroll.scrolls.values().any(|st| st.direct() || st.moving())
    }

    /// Whether web GPU partial-damage planning should short-circuit to whole-frame rendering
    /// because any scroll viewport is actively moving or held by a touch scroll.
    ///
    /// Covers active touch pan/hold, wheel ease, momentum coast, glide/jump, and the final
    /// coast-landing snap tick while returning `false` on resting `ScrollMode::Pinned` viewports
    /// and expiring automatically on the next settled outer frame.
    #[cfg_attr(not(any(target_arch = "wasm32", test)), allow(dead_code))]
    pub(crate) fn web_scroll_damage_active(&self) -> bool {
        let frame_id = self.frame.last_outer_frame_id();
        self.scrolling()
            || self.pointer.touch_scroll().is_some()
            || (frame_id != 0 && self.scroll.scroll_motion_frame == frame_id)
    }

    /// Whether any scroll viewport has ongoing scroll motion right now (active touch scroll,
    /// pending direct scroll, momentum coast, glide, or wheel ease). Unlike [`Self::scrolling`],
    /// this does not stay true from the one-step `hand.scrolling` latch after a scroll finishes
    /// and no later frame steps it.
    #[cfg_attr(not(any(target_arch = "wasm32", target_os = "android", target_os = "macos", all(feature = "accessibility", target_os = "ios"), test)), allow(dead_code))]
    pub(crate) fn a11y_scroll_active(&self) -> bool {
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

#[cfg(test)]
mod tests;
#[cfg(all(test, feature = "text-edit", feature = "text-full"))]
mod field_selection_cache_tests;
