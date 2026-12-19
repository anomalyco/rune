//! Certified scroll-chrome evaluation and sync for the GPU pose fast path on [`PresentBridge`].

use rune_motion::{NodeId, Vec2};

use super::super::PresentBridge;
use super::super::latch::used;
use crate::pose::{ArmedScrollChrome, EvaluatedScrollChrome, POSE_MAX_ARMED_LAYERS};
use crate::query::HitQuery;
use crate::types::FrameId;

impl PresentBridge {
    /// Returns `true` while an armed pose layer owns certified scroll chrome or a `PoseOnly`
    /// chrome mutation has not yet been superseded by a full paint.
    #[inline]
    pub fn needs_input_chrome_sync(&self) -> bool {
        used()
            && (self.chrome_pose_dirty
                || self
                    .pose_state
                    .armed_or_pending()
                    .is_some_and(|a| a.scroll_chrome.is_some()))
    }

    /// Evaluates the certified scroll-chrome state matching the exact [`PresentedFrame`](crate::frame::PresentedFrame) visible
    /// at `event_time_s` (ignoring retired/discarded frames and unpresented future frames), or
    /// `None` when no certified chrome is active or no eligible frame is available.
    #[inline]
    pub fn evaluate_presented_chrome_at(
        &self,
        event_time_s: f64,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        if !used() {
            return None;
        }
        self.evaluate_presented_chrome_at_cold(event_time_s)
    }

    #[cold]
    #[inline(never)]
    fn evaluate_presented_chrome_at_cold(
        &self,
        event_time_s: f64,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        if self.contents.len() != POSE_MAX_ARMED_LAYERS {
            return None;
        }
        let content = &self.contents[0];
        let chrome = content.scroll_chrome?;
        let query = HitQuery::hover(Vec2::ZERO, event_time_s);
        let (frame, _, _) = self.select_frame_for_query(&query).ok()?;
        let sample = frame.layer(content.layer_id)?;
        let logical_y = chrome.logical_scroll_y_for_sample(sample.scroll_offset.y);
        let eval = chrome.evaluate(logical_y)?;
        Some((content.root_node, chrome, eval))
    }

    fn sync_base_chrome_and_occluders(
        &mut self,
        root_node: NodeId,
        chrome: &ArmedScrollChrome,
        eval: &EvaluatedScrollChrome,
        allow_occluder: bool,
    ) -> bool {
        if !allow_occluder
            && chrome.spec.thumb_only
            && let Some(nr) = ArmedScrollChrome::press_present_rect(eval)
            && let Some(c0) = self.contents.first_mut()
            && let Some(pos) = c0.overlay_occluders.iter().position(|&r| r == nr)
        {
            c0.overlay_occluders.swap_remove(pos);
        }
        let next_key = (root_node, eval.logical_scroll_y.to_bits());
        if self.last_applied_chrome == Some(next_key) {
            return false;
        }
        let prev_logical_y = self
            .last_applied_chrome
            .filter(|(n, _)| *n == root_node)
            .map_or(chrome.arm_logical_scroll_y, |(_, bits)| {
                f32::from_bits(bits)
            });
        let prev_eval = chrome.evaluate(prev_logical_y);
        if let (Some(base_slot), Some(inst)) = (chrome.base_thumb_slot, eval.thumb_instance)
            && let Some(dst) = self.base_instances.get_mut(base_slot as usize)
        {
            *dst = inst;
            self.invalidate_base_fingerprint();
            self.pose_baseline_diverged = true;
        }
        if chrome.spec.thumb_only && !self.contents.is_empty() {
            let old_rect = prev_eval
                .as_ref()
                .and_then(ArmedScrollChrome::press_present_rect);
            let new_rect = allow_occluder
                .then(|| ArmedScrollChrome::press_present_rect(eval))
                .flatten();
            let occluders = &mut self.contents[0].overlay_occluders;
            // `overlay_occluders` is only queried via order-independent containment
            // (`RetainedLayerContent::is_occluded_at`), so O(1) `swap_remove` / `push`
            // preserve exact hit-testing semantics without shifting up to 512 rects.
            if let Some(old_r) = old_rect
                && let Some(pos) = occluders.iter().position(|&r| r == old_r)
            {
                match new_rect {
                    Some(nr) => occluders[pos] = nr,
                    None => {
                        occluders.swap_remove(pos);
                    }
                }
            } else if let Some(nr) = new_rect
                && !occluders.contains(&nr)
            {
                occluders.push(nr);
            }
        }
        self.last_applied_chrome = Some(next_key);
        true
    }

    /// Evaluates the certified scroll-chrome state matching the exact [`PresentedFrame`](crate::frame::PresentedFrame) visible
    /// at `event_time_s`, returning `Some` (and reverting `base_instances` + `.thumb_only()`
    /// `overlay_occluders`) only when the visible frame's scroll offset differs from the last
    /// applied chrome state (`None` O(1) no-op on repeated pointer moves at the same frame).
    #[inline]
    pub fn sync_input_chrome_at(
        &mut self,
        event_time_s: f64,
        allow_occluder: bool,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        if !used() {
            return None;
        }
        self.sync_input_chrome_at_cold(event_time_s, allow_occluder)
    }

    #[cold]
    #[inline(never)]
    fn sync_input_chrome_at_cold(
        &mut self,
        event_time_s: f64,
        allow_occluder: bool,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome)> {
        let (root_node, chrome, eval) = self.evaluate_presented_chrome_at_cold(event_time_s)?;
        if !self.sync_base_chrome_and_occluders(root_node, &chrome, &eval, allow_occluder) {
            return None;
        }
        Some((root_node, chrome, eval))
    }

    /// Evaluates the certified scroll-chrome state for a specific prepared `frame_id` (falling
    /// back to `latest_frame`), updating `base_instances` and `thumb_only` `overlay_occluders` so
    /// subsequent CPU re-composites and occlusion checks stay in lockstep with GPU pose draws.
    #[inline]
    pub fn apply_pose_chrome_for_frame(
        &mut self,
        frame_id: FrameId,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome, bool)> {
        if !used() {
            return None;
        }
        self.apply_pose_chrome_for_frame_cold(frame_id)
    }

    #[cold]
    #[inline(never)]
    fn apply_pose_chrome_for_frame_cold(
        &mut self,
        frame_id: FrameId,
    ) -> Option<(NodeId, ArmedScrollChrome, EvaluatedScrollChrome, bool)> {
        if self.contents.len() != POSE_MAX_ARMED_LAYERS {
            return None;
        }
        let frame = self
            .latest_frame()
            .filter(|f| f.frame_id == frame_id || !f.is_discarded())?;
        let content = &self.contents[0];
        let chrome = content.scroll_chrome?;
        let sample = frame.layer(content.layer_id)?;
        let logical_y = chrome.logical_scroll_y_for_sample(sample.scroll_offset.y);
        let eval = chrome.evaluate(logical_y)?;
        let root_node = content.root_node;
        let changed = self.sync_base_chrome_and_occluders(root_node, &chrome, &eval, true);
        Some((root_node, chrome, eval, changed))
    }
}
