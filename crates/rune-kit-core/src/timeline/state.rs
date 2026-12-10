//! Application-owned timeline state, track/clip/marker CRUD, viewport transforms, hit testing,
//! zoom-invariant snapping, transactional drag lifecycle, and live GPU vector layer sync.

use std::cell::Cell;
use std::collections::BTreeSet;

use rune::{LiveShape, LiveText, MagnifyEvent, Shape, Tx, WheelEvent};

use super::machine::TimelinePhase;
use super::math::{
    RulerTick, compute_ruler_ticks, frame_to_x, visible_frame_range, x_to_frame, x_to_frame_f64,
    zoom_around_x,
};
use super::paint::{TimelineTheme, visible_track_bands};
use super::types::{
    ClipId, DEFAULT_FPS, DEFAULT_MAX_PX_PER_FRAME, DEFAULT_MIN_PX_PER_FRAME,
    DEFAULT_PX_PER_FRAME, DEFAULT_RULER_HEIGHT, DEFAULT_TRIM_HANDLE_PX, Frame, MarkerId,
    RippleScope, SnapConfig, TimelineClip, TimelineDragPreview, TimelineMarker, TimelineTrack,
    TimelineViewport, TrackId, format_timecode,
};
use crate::zoom_pan::{magnify_zoom_factor, wheel_zoom_factor};

/// Optional validation callback invoked on each drag preview before commit.
pub type DragValidator<'a> = &'a dyn Fn(&TimelineDragPreview) -> Result<(), String>;

/// Application-owned state for a virtualized frame-accurate [`Timeline`](super::Timeline).
///
/// Owns tracks, clips, markers, selection, playhead, horizontal/vertical viewport state,
/// zoom-invariant snap settings, the explicit [`TimelinePhase`] state machine, GPU-bound
/// [`LiveShape`] layers, and [`LiveText`] readouts.
///
/// During an active drag, committed clips in [`Self::clips`] remain untouched until a valid
/// release commits them atomically in one transaction.
pub struct TimelineState {
    pub(super) tracks: Vec<TimelineTrack>,
    pub(super) clips: Vec<TimelineClip>,
    pub(super) markers: Vec<TimelineMarker>,
    pub(super) selected_clips: BTreeSet<ClipId>,
    pub(super) hovered_clip: Option<ClipId>,
    pub(super) playhead: Frame,
    pub(super) fps: f64,
    pub(super) scroll_frame: f64,
    pub(super) scroll_y: f32,
    pub(super) px_per_frame: f64,
    pub(super) min_px_per_frame: f64,
    pub(super) max_px_per_frame: f64,
    pub(super) snap: SnapConfig,
    pub(super) ripple_scope: RippleScope,
    pub(super) ripple_mode: bool,
    pub(super) trim_handle_px: f32,
    pub(super) phase: TimelinePhase,
    pub(super) next_tx_id: u64,
    pub(super) ruler_shape: LiveShape,
    pub(super) lanes_shape: LiveShape,
    pub(super) overlay_shape: LiveShape,
    pub(super) readout_text: LiveText,
    pub(super) playhead_text: LiveText,
    pub(super) cached_theme: Cell<TimelineTheme>,
    pub(super) cached_viewport: Cell<[f32; 2]>,
    pub(super) cached_ruler_height: Cell<f32>,
}

impl Default for TimelineState {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for TimelineState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TimelineState")
            .field("tracks", &self.tracks.len())
            .field("clips", &self.clips.len())
            .field("markers", &self.markers.len())
            .field("playhead", &self.playhead)
            .field("fps", &self.fps)
            .field("scroll_frame", &self.scroll_frame)
            .field("scroll_y", &self.scroll_y)
            .field("px_per_frame", &self.px_per_frame)
            .field("snap", &self.snap)
            .field("phase", &self.phase)
            .finish()
    }
}

impl TimelineState {
    /// Creates an empty timeline at 24 fps, `8.0 px/frame`, and `10 px` zoom-invariant snapping.
    pub fn new() -> Self {
        Self {
            tracks: Vec::new(),
            clips: Vec::new(),
            markers: Vec::new(),
            selected_clips: BTreeSet::new(),
            hovered_clip: None,
            playhead: 0,
            fps: DEFAULT_FPS,
            scroll_frame: 0.0,
            scroll_y: 0.0,
            px_per_frame: DEFAULT_PX_PER_FRAME,
            min_px_per_frame: DEFAULT_MIN_PX_PER_FRAME,
            max_px_per_frame: DEFAULT_MAX_PX_PER_FRAME,
            snap: SnapConfig::default(),
            ripple_scope: RippleScope::ActiveTrack,
            ripple_mode: false,
            trim_handle_px: DEFAULT_TRIM_HANDLE_PX,
            phase: TimelinePhase::Idle,
            next_tx_id: 1,
            ruler_shape: LiveShape::new(Shape::new()),
            lanes_shape: LiveShape::new(Shape::new()),
            overlay_shape: LiveShape::new(Shape::new()),
            readout_text: LiveText::new(""),
            playhead_text: LiveText::new(format_timecode(0, DEFAULT_FPS)),
            cached_theme: Cell::new(TimelineTheme::default()),
            cached_viewport: Cell::new([800.0, 320.0]),
            cached_ruler_height: Cell::new(DEFAULT_RULER_HEIGHT),
        }
    }

    // -------------------------------------------------------------------------
    // Configuration
    // -------------------------------------------------------------------------

    /// Builder-style frame rate setter.
    pub fn with_fps(mut self, fps: f64) -> Self {
        self.set_fps(fps);
        self
    }

    /// Sets the timeline frame rate (must be finite and `>= 1.0`).
    pub fn set_fps(&mut self, fps: f64) {
        if fps.is_finite() && fps >= 1.0 {
            self.fps = fps;
            self.playhead_text.set(format_timecode(self.playhead, self.fps));
            self.sync_live_shapes();
        }
    }

    /// Current frame rate in frames per second.
    pub fn fps(&self) -> f64 {
        self.fps
    }

    /// Builder-style zoom scale setter in logical points per frame.
    pub fn with_px_per_frame(mut self, px_per_frame: f64) -> Self {
        self.set_px_per_frame(px_per_frame);
        self
    }

    /// Sets horizontal zoom scale directly (clamped to `[min_px_per_frame, max_px_per_frame]`).
    pub fn set_px_per_frame(&mut self, px_per_frame: f64) {
        if px_per_frame.is_finite() && px_per_frame > 0.0 {
            self.px_per_frame = px_per_frame.clamp(self.min_px_per_frame, self.max_px_per_frame);
            self.sync_live_shapes();
        }
    }

    /// Current horizontal zoom scale in logical points per frame.
    pub fn px_per_frame(&self) -> f64 {
        self.px_per_frame
    }

    /// Sets minimum and maximum allowed zoom scales in points per frame.
    pub fn set_zoom_limits(&mut self, min_px_per_frame: f64, max_px_per_frame: f64) {
        if min_px_per_frame.is_finite()
            && max_px_per_frame.is_finite()
            && min_px_per_frame > 0.0
            && max_px_per_frame >= min_px_per_frame
        {
            self.min_px_per_frame = min_px_per_frame;
            self.max_px_per_frame = max_px_per_frame;
            self.px_per_frame = self.px_per_frame.clamp(min_px_per_frame, max_px_per_frame);
            self.sync_live_shapes();
        }
    }

    /// Builder-style snap configuration.
    pub fn with_snap_config(mut self, snap: SnapConfig) -> Self {
        self.snap = snap;
        self
    }

    /// Current zoom-invariant snap configuration.
    pub fn snap_config(&self) -> SnapConfig {
        self.snap
    }

    /// Replaces the snap configuration.
    pub fn set_snap_config(&mut self, snap: SnapConfig) {
        self.snap = snap;
    }

    /// Enables or disables snapping while preserving threshold and source filters.
    pub fn set_snap_enabled(&mut self, enabled: bool) {
        self.snap.enabled = enabled;
    }

    /// Current ripple trim scope (`ActiveTrack` or `AllUnlockedTracks`).
    pub fn ripple_scope(&self) -> RippleScope {
        self.ripple_scope
    }

    /// Sets which tracks shift during ripple trim edits.
    pub fn set_ripple_scope(&mut self, scope: RippleScope) {
        self.ripple_scope = scope;
    }

    /// Whether pointer trim drags default to ripple mode (Shift also activates ripple mode).
    pub fn ripple_mode(&self) -> bool {
        self.ripple_mode
    }

    /// Sets whether pointer trim drags default to ripple mode.
    pub fn set_ripple_mode(&mut self, ripple_mode: bool) {
        self.ripple_mode = ripple_mode;
    }

    /// Screen-space edge width in points that triggers clip trim handles during hit testing.
    pub fn trim_handle_px(&self) -> f32 {
        self.trim_handle_px
    }

    /// Sets screen-space edge width in points for clip trim handles.
    pub fn set_trim_handle_px(&mut self, px: f32) {
        if px.is_finite() && px >= 1.0 {
            self.trim_handle_px = px;
        }
    }

    // -------------------------------------------------------------------------
    // Track, clip, and marker CRUD
    // -------------------------------------------------------------------------

    /// Inserts or replaces a track by its [`TrackId`].
    pub fn add_track(&mut self, track: TimelineTrack) {
        if let Some(existing) = self.tracks.iter_mut().find(|t| t.id == track.id) {
            *existing = track;
        } else {
            self.tracks.push(track);
        }
        self.sync_live_shapes();
    }

    /// Removes a track and all clips belonging to it.
    pub fn remove_track(&mut self, id: &TrackId) -> Option<TimelineTrack> {
        let idx = self.tracks.iter().position(|t| &t.id == id)?;
        let removed = self.tracks.remove(idx);
        self.clips.retain(|c| {
            if &c.track_id == id {
                self.selected_clips.remove(&c.id);
                if self.hovered_clip.as_ref() == Some(&c.id) {
                    self.hovered_clip = None;
                }
                false
            } else {
                true
            }
        });
        self.clamp_scroll_y();
        self.sync_live_shapes();
        Some(removed)
    }

    /// All tracks in top-to-bottom order.
    pub fn tracks(&self) -> &[TimelineTrack] {
        &self.tracks
    }

    /// Looks up a track by [`TrackId`].
    pub fn track(&self, id: &TrackId) -> Option<&TimelineTrack> {
        self.tracks.iter().find(|t| &t.id == id)
    }

    /// Mutably looks up a track by [`TrackId`].
    pub fn track_mut(&mut self, id: &TrackId) -> Option<&mut TimelineTrack> {
        self.tracks.iter_mut().find(|t| &t.id == id)
    }

    /// Inserts or replaces a clip by its [`ClipId`].
    pub fn add_clip(&mut self, clip: TimelineClip) {
        if let Some(existing) = self.clips.iter_mut().find(|c| c.id == clip.id) {
            *existing = clip;
        } else {
            self.clips.push(clip);
        }
        self.sync_live_shapes();
    }

    /// Removes a clip by [`ClipId`].
    pub fn remove_clip(&mut self, id: &ClipId) -> Option<TimelineClip> {
        let idx = self.clips.iter().position(|c| &c.id == id)?;
        let removed = self.clips.remove(idx);
        self.selected_clips.remove(id);
        if self.hovered_clip.as_ref() == Some(id) {
            self.hovered_clip = None;
        }
        self.sync_live_shapes();
        Some(removed)
    }

    /// All committed clips on the timeline.
    pub fn clips(&self) -> &[TimelineClip] {
        &self.clips
    }

    /// Looks up a committed clip by [`ClipId`].
    pub fn clip(&self, id: &ClipId) -> Option<&TimelineClip> {
        self.clips.iter().find(|c| &c.id == id)
    }

    /// Mutably looks up a committed clip by [`ClipId`].
    pub fn clip_mut(&mut self, id: &ClipId) -> Option<&mut TimelineClip> {
        self.clips.iter_mut().find(|c| &c.id == id)
    }

    /// Inserts or replaces a marker by its [`MarkerId`].
    pub fn add_marker(&mut self, marker: TimelineMarker) {
        if let Some(existing) = self.markers.iter_mut().find(|m| m.id == marker.id) {
            *existing = marker;
        } else {
            self.markers.push(marker);
        }
        self.sync_live_shapes();
    }

    /// Removes a marker by [`MarkerId`].
    pub fn remove_marker(&mut self, id: &MarkerId) -> Option<TimelineMarker> {
        let idx = self.markers.iter().position(|m| &m.id == id)?;
        let removed = self.markers.remove(idx);
        self.sync_live_shapes();
        Some(removed)
    }

    /// All markers on the timeline.
    pub fn markers(&self) -> &[TimelineMarker] {
        &self.markers
    }

    // -------------------------------------------------------------------------
    // Playhead and selection
    // -------------------------------------------------------------------------

    /// Current playhead position in whole frames.
    pub fn playhead(&self) -> Frame {
        self.playhead
    }

    /// Moves the playhead to whole frame `frame` (clamped to `>= 0`).
    pub fn set_playhead(&mut self, frame: Frame) {
        let next = frame.max(0);
        if next != self.playhead {
            self.playhead = next;
            self.playhead_text.set(format_timecode(next, self.fps));
            self.sync_ruler_shape();
            self.sync_overlay_shape();
        }
    }

    /// Currently selected clip identifiers.
    pub fn selected_clips(&self) -> &BTreeSet<ClipId> {
        &self.selected_clips
    }

    /// True if `id` is currently selected.
    pub fn is_clip_selected(&self, id: &ClipId) -> bool {
        self.selected_clips.contains(id)
    }

    /// Selects `id` (replacing selection unless `additive` is `true`, in which case it toggles).
    pub fn select_clip(&mut self, id: &ClipId, additive: bool) -> bool {
        if !self.clips.iter().any(|c| &c.id == id) {
            return false;
        }
        if additive {
            if !self.selected_clips.remove(id) {
                self.selected_clips.insert(id.clone());
            }
            self.sync_lanes_shape();
            true
        } else {
            if self.selected_clips.len() == 1 && self.selected_clips.contains(id) {
                return false;
            }
            self.selected_clips.clear();
            self.selected_clips.insert(id.clone());
            self.sync_lanes_shape();
            true
        }
    }

    /// Clears all clip selections.
    pub fn clear_selection(&mut self) -> bool {
        if self.selected_clips.is_empty() {
            return false;
        }
        self.selected_clips.clear();
        self.sync_lanes_shape();
        true
    }

    /// Clip currently hovered by the pointer, if any.
    pub fn hovered_clip(&self) -> Option<&ClipId> {
        self.hovered_clip.as_ref()
    }

    // -------------------------------------------------------------------------
    // Viewport, coordinate transforms, cursor-anchored zoom, and culling
    // -------------------------------------------------------------------------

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
            if (next - self.scroll_frame).abs() > 1e-9 {
                self.scroll_frame = next;
                self.sync_live_shapes();
            }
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
            if (next - self.scroll_y).abs() > 1e-4 {
                self.scroll_y = next;
                self.sync_lanes_shape();
            }
        }
    }

    /// Total stacked height of all tracks in logical points.
    pub fn total_tracks_height(&self) -> f32 {
        self.tracks.iter().map(|t| t.height.max(16.0)).sum()
    }

    pub(super) fn max_scroll_y(&self) -> f32 {
        let vh = self.cached_viewport.get()[1];
        (self.total_tracks_height() - vh).max(0.0)
    }

    fn clamp_scroll_y(&mut self) {
        self.scroll_y = self.scroll_y.clamp(0.0, self.max_scroll_y());
    }

    /// Highest ending frame among all clips and markers (or `0` when empty).
    pub fn content_end_frame(&self) -> Frame {
        let clip_end = self.clips.iter().map(TimelineClip::end).max().unwrap_or(0);
        let marker_end = self.markers.iter().map(|m| m.frame).max().unwrap_or(0);
        clip_end.max(marker_end)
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
        let (vis_start, vis_end) = self.visible_frame_range(overscan_px);
        let vis_tracks: BTreeSet<&TrackId> = visible_track_bands(&self.tracks, self.scroll_y, vh)
            .into_iter()
            .map(|b| &self.tracks[b.track_index].id)
            .collect();
        self.clips
            .iter()
            .filter(|c| vis_tracks.contains(&c.track_id) && c.end() >= vis_start && c.start <= vis_end)
            .map(|c| c.id.clone())
            .collect()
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
        let next_scroll = if dx.is_finite() && self.px_per_frame > 0.0 {
            (self.scroll_frame - f64::from(dx) / self.px_per_frame).max(0.0)
        } else {
            self.scroll_frame
        };
        let next_y = if dy.is_finite() {
            (self.scroll_y - dy).clamp(0.0, self.max_scroll_y())
        } else {
            self.scroll_y
        };
        let changed = (next_scroll - self.scroll_frame).abs() > 1e-9
            || (next_y - self.scroll_y).abs() > 1e-4;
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
