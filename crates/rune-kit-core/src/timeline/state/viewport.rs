//! Viewport transforms, culling, and pointer-anchored zoom for the timeline.

use rune::{MagnifyEvent, Tx, WheelEvent};

use super::TimelineState;
use super::index::IDX_SPANS;
use crate::timeline::math::{
    RulerTick, compute_ruler_ticks, frame_to_x, visible_frame_range, x_to_frame, x_to_frame_f64,
    zoom_around_x,
};
use crate::timeline::paint::visible_track_bands;
use crate::timeline::types::{
    ClipId, DEFAULT_PX_PER_FRAME, Frame, TimelineViewport, sanitize_track_height,
};
use crate::zoom_pan::{magnify_zoom_factor, wheel_zoom_factor};

impl TimelineState {
    /// Snapshot of the current viewport camera and dimensions.
    pub fn viewport(&self) -> TimelineViewport {
        TimelineViewport {
            scroll_frame: self.scroll_frame,
            scroll_y: self.scroll_y,
            px_per_frame: self.px_per_frame,
            min_px_per_frame: self.min_px_per_frame,
            max_px_per_frame: self.max_px_per_frame,
            viewport_size: self.cached_viewport.get(),
        }
    }

    /// Updates the measured lane viewport dimensions (in logical points).
    pub fn set_viewport_size(&self, size: [f32; 2]) {
        let w = if size[0].is_finite() { size[0].max(1.0) } else { 1.0 };
        let h = if size[1].is_finite() { size[1].max(1.0) } else { 1.0 };
        self.cached_viewport.set([w, h]);
    }

    /// Left-edge horizontal scroll offset in fractional frames (`>= 0.0`).
    pub fn scroll_frame(&self) -> f64 {
        self.scroll_frame
    }

    /// Sets horizontal scroll offset in frames (clamped to `>= 0.0`).
    pub fn set_scroll_frame(&mut self, frame: f64) {
        if frame.is_finite() {
            let next = frame.max(0.0);
            if !self.scroll_frame.is_finite() || (next - self.scroll_frame).abs() > 1e-9 {
                self.scroll_frame = next;
                self.sync_live_shapes();
            }
        } else if !self.scroll_frame.is_finite() {
            self.scroll_frame = 0.0;
            self.sync_live_shapes();
        }
    }

    /// Vertical scroll offset in logical points (`>= 0.0`).
    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Sets vertical scroll offset in logical points (clamped to valid track range).
    pub fn set_scroll_y(&mut self, y: f32) {
        if y.is_finite() {
            let max_y = self.max_scroll_y();
            let next = y.clamp(0.0, max_y);
            if !self.scroll_y.is_finite() || (next - self.scroll_y).abs() > 1e-4 {
                self.scroll_y = next;
                self.sync_lanes_shape();
            }
        } else if !self.scroll_y.is_finite() {
            self.scroll_y = 0.0;
            self.sync_lanes_shape();
        }
    }

    /// Total stacked height of all tracks in logical points.
    pub fn total_tracks_height(&self) -> f32 {
        self.tracks.iter().map(|t| sanitize_track_height(t.height)).sum()
    }

    pub(in crate::timeline) fn max_scroll_y(&self) -> f32 {
        let vh = self.cached_viewport.get()[1];
        (self.total_tracks_height() - vh).clamp(0.0, f32::MAX)
    }

    pub(super) fn clamp_scroll_y(&mut self) {
        let cur = if self.scroll_y.is_finite() { self.scroll_y } else { 0.0 };
        self.scroll_y = cur.clamp(0.0, self.max_scroll_y());
    }

    /// Highest ending frame among all clips and markers (or `0` when empty).
    pub fn content_end_frame(&self) -> Frame {
        let mut idx = self.indices.borrow_mut();
        if idx.needs_sync(self.tracks.len(), self.clips.len()) {
            idx.sync(&self.tracks, &self.clips);
        }
        idx.content_end_frame(&self.clips, &self.markers)
    }

    /// Converts a frame coordinate to a lane-local horizontal position in logical points.
    pub fn frame_to_x(&self, frame: f64) -> f32 {
        frame_to_x(frame, self.scroll_frame, self.px_per_frame)
    }

    /// Converts a lane-local horizontal position in logical points to a fractional frame.
    pub fn x_to_frame_f64(&self, x: f32) -> f64 {
        x_to_frame_f64(x, self.scroll_frame, self.px_per_frame)
    }

    /// Converts a lane-local horizontal position in logical points to a quantized whole [`Frame`].
    pub fn x_to_frame(&self, x: f32) -> Frame {
        x_to_frame(x, self.scroll_frame, self.px_per_frame)
    }

    /// Inclusive visible `[start_frame, end_frame]` range for the current lane viewport.
    pub fn visible_frame_range(&self, overscan_px: f32) -> (Frame, Frame) {
        visible_frame_range(
            self.scroll_frame,
            self.px_per_frame,
            self.cached_viewport.get()[0],
            overscan_px,
        )
    }

    /// Visible ruler ticks for the current viewport and zoom scale.
    pub fn visible_ruler_ticks(&self) -> Vec<RulerTick> {
        compute_ruler_ticks(
            self.scroll_frame,
            self.px_per_frame,
            self.cached_viewport.get()[0],
            self.fps,
        )
    }

    /// Identifiers of clips that survive both horizontal and vertical viewport culling.
    pub fn visible_clip_ids(&self, overscan_px: f32) -> Vec<ClipId> {
        if self.clips.is_empty() || self.tracks.is_empty() {
            return Vec::new();
        }
        let [_, vh] = self.cached_viewport.get();
        let bands = visible_track_bands(&self.tracks, self.scroll_y, vh);
        if bands.is_empty() {
            return Vec::new();
        }
        let (vis_start, vis_end) = self.visible_frame_range(overscan_px);
        let indices = self.borrow_indices_with(IDX_SPANS);
        let unique_tracks = indices.track_index.len() == self.tracks.len();
        let mut clip_idxs = Vec::new();
        for (band_pos, band) in bands.iter().enumerate() {
            let bucket = indices.bucket_for_track(&self.tracks, band.track_index);
            if !unique_tracks
                && bands[..band_pos].iter().any(|b| indices.bucket_for_track(&self.tracks, b.track_index) == bucket)
            {
                continue;
            }
            indices.for_each_overlapping_span(bucket, vis_start, vis_end, |span| {
                if span.raw_end >= vis_start {
                    clip_idxs.push(span.clip_idx);
                }
            });
        }
        if clip_idxs.len() > 1 {
            rune_core::sort::sort_usize(&mut clip_idxs);
        }
        clip_idxs.into_iter().map(|ci| self.clips[ci].id.clone()).collect()
    }

    /// Zooms horizontally by `factor`, anchoring the frame under lane-local `anchor_x`.
    ///
    /// Returns `true` when the zoom scale or horizontal scroll changed.
    pub fn zoom_around_x(&mut self, factor: f64, anchor_x: f32) -> bool {
        let (next_scroll, next_ppf) = zoom_around_x(
            self.scroll_frame,
            self.px_per_frame,
            factor,
            anchor_x,
            self.min_px_per_frame,
            self.max_px_per_frame,
        );
        let changed = (next_ppf - self.px_per_frame).abs() > 1e-9
            || (next_scroll - self.scroll_frame).abs() > 1e-9;
        if changed {
            self.scroll_frame = next_scroll;
            self.px_per_frame = next_ppf;
            self.sync_live_shapes();
        }
        changed
    }

    /// Zooms horizontally by `factor` anchored at the horizontal midpoint of the lane viewport.
    pub fn zoom_by(&mut self, factor: f64) -> bool {
        let center_x = self.cached_viewport.get()[0] * 0.5;
        self.zoom_around_x(factor, center_x)
    }

    /// Pans the timeline by `(dx, dy)` viewport points (positive moving content right/down).
    pub fn pan_by_px(&mut self, dx: f32, dy: f32) -> bool {
        let cur_scroll = if self.scroll_frame.is_finite() { self.scroll_frame.max(0.0) } else { 0.0 };
        let cur_y = if self.scroll_y.is_finite() { self.scroll_y.max(0.0) } else { 0.0 };
        let next_scroll = if dx.is_finite() && self.px_per_frame.is_finite() && self.px_per_frame > 0.0 {
            let candidate = cur_scroll - f64::from(dx) / self.px_per_frame;
            if candidate.is_finite() { candidate.max(0.0) } else { 0.0 }
        } else {
            cur_scroll
        };
        let next_y = if dy.is_finite() {
            let candidate = cur_y - dy;
            let finite = if candidate.is_finite() { candidate } else { 0.0 };
            finite.clamp(0.0, self.max_scroll_y())
        } else {
            cur_y
        };
        let changed = !self.scroll_frame.is_finite()
            || !self.scroll_y.is_finite()
            || (next_scroll - cur_scroll).abs() > 1e-9
            || (next_y - cur_y).abs() > 1e-4;
        if changed {
            self.scroll_frame = next_scroll;
            self.scroll_y = next_y;
            self.sync_live_shapes();
        }
        changed
    }

    /// Fits all clips and markers into the current lane viewport width with `padding_px` margin.
    pub fn fit_content(&mut self, padding_px: f32) -> bool {
        let end = self.content_end_frame();
        let vw = self.cached_viewport.get()[0];
        let pad = if padding_px.is_finite() { padding_px.max(0.0) } else { 0.0 };
        let usable = (vw - pad * 2.0).max(16.0);
        let next_ppf = if end > 0 {
            (f64::from(usable) / (end as f64)).clamp(self.min_px_per_frame, self.max_px_per_frame)
        } else {
            DEFAULT_PX_PER_FRAME.clamp(self.min_px_per_frame, self.max_px_per_frame)
        };
        let changed = (next_ppf - self.px_per_frame).abs() > 1e-9 || self.scroll_frame > 1e-9;
        self.scroll_frame = 0.0;
        self.px_per_frame = next_ppf;
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    /// Handles wheel panning and `Ctrl`/`Cmd` + wheel cursor-anchored horizontal zoom.
    pub fn handle_wheel(&mut self, ev: WheelEvent, tx: &mut Tx) -> bool {
        if ev.mods.ctrl || ev.mods.cmd {
            let factor = f64::from(wheel_zoom_factor(-ev.dy));
            if self.zoom_around_x(factor, ev.x) {
                tx.instant();
            }
            return true;
        }
        let (dx, dy) = if ev.mods.shift && ev.dx == 0.0 { (ev.dy, 0.0) } else { (ev.dx, ev.dy) };
        if self.pan_by_px(dx, dy) {
            tx.instant();
            return true;
        }
        if ev.touch {
            tx.live_only();
            return true;
        }
        false
    }

    /// Handles trackpad pinch / magnification zooming anchored at the pointer.
    pub fn handle_magnify(&mut self, ev: MagnifyEvent, tx: &mut Tx) -> bool {
        let factor = f64::from(magnify_zoom_factor(ev.delta));
        if self.zoom_around_x(factor, ev.x) {
            tx.instant();
        }
        true
    }
}
