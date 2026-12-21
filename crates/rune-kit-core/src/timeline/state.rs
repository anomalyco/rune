//! Application-owned timeline state, track/clip/marker CRUD, viewport transforms, hit testing,
//! zoom-invariant snapping, transactional drag lifecycle, and live GPU vector layer sync.

mod viewport;

use std::cell::{Cell, Ref, RefCell};
use std::collections::{BTreeSet, HashMap};

use rune::{LiveShape, LiveText, Shape};

use super::machine::TimelinePhase;
use super::paint::TimelineTheme;
use super::transaction::apply_diffs;
use super::types::{
    ClipDiff, ClipId, DEFAULT_FPS, DEFAULT_MAX_PX_PER_FRAME, DEFAULT_MIN_PX_PER_FRAME,
    DEFAULT_PX_PER_FRAME, DEFAULT_RULER_HEIGHT, DEFAULT_TRIM_HANDLE_PX, Frame, MarkerId,
    RippleScope, SnapConfig, TimelineClip, TimelineDragPreview, TimelineMarker, TimelineTrack,
    TrackId, format_timecode, sanitize_track_height,
};

pub(super) const SHAPE_RULER: u8 = 1 << 0;
pub(super) const SHAPE_LANES: u8 = 1 << 1;
pub(super) const SHAPE_OVERLAY: u8 = 1 << 2;
pub(super) const SHAPE_ALL: u8 = SHAPE_RULER | SHAPE_LANES | SHAPE_OVERLAY;

/// SipHash-backed ID maps and per-track clip index lists in strictly ascending `clips` order.
#[derive(Default)]
pub(super) struct TimelineIndices {
    pub(super) clip_index: HashMap<ClipId, usize>,
    pub(super) track_index: HashMap<TrackId, usize>,
    pub(super) track_clips: Vec<Vec<usize>>,
    clip_track: Vec<Option<usize>>,
    orphan_clips: usize,
    pending_clip: Option<usize>,
    pending_track: Option<usize>,
}

impl TimelineIndices {
    #[inline]
    fn needs_sync(&self, t: usize, c: usize) -> bool {
        self.track_clips.len() != t || self.clip_track.len() != c || self.pending_clip.is_some() || self.pending_track.is_some()
    }

    #[inline]
    pub(super) fn bucket_for_track(&self, tracks: &[TimelineTrack], ti: usize) -> usize {
        if self.track_index.len() == tracks.len() { ti } else { self.track_index.get(&tracks[ti].id).copied().unwrap_or(ti) }
    }

    fn sync(&mut self, tracks: &[TimelineTrack], clips: &[TimelineClip]) {
        if self.track_clips.len() != tracks.len() || self.clip_track.len() != clips.len() {
            self.rebuild(tracks, clips);
            return;
        }
        if let Some(ti) = self.pending_track.take()
            && tracks.get(ti).is_none_or(|t| self.track_index.get(&t.id) != Some(&ti))
        {
            self.rebuild(tracks, clips);
            return;
        }
        let Some(ci) = self.pending_clip.take() else { return };
        let Some(clip) = clips.get(ci) else { self.rebuild(tracks, clips); return };
        if self.clip_index.get(&clip.id) != Some(&ci) { self.rebuild(tracks, clips); return; }
        let prev = self.clip_track[ci];
        let same = match prev {
            Some(ti) => tracks.get(ti).is_some_and(|t| t.id == clip.track_id),
            None => !self.track_index.contains_key(&clip.track_id),
        };
        if !same { self.set_clip_track(ci, prev, self.track_index.get(&clip.track_id).copied()); }
    }

    fn rebuild(&mut self, tracks: &[TimelineTrack], clips: &[TimelineClip]) {
        self.track_index.clear();
        self.track_index.reserve(tracks.len());
        self.track_clips.clear();
        self.track_clips.resize_with(tracks.len(), Vec::new);
        for (ti, t) in tracks.iter().enumerate() { self.track_index.entry(t.id.clone()).or_insert(ti); }
        self.clip_index.clear();
        self.clip_index.reserve(clips.len());
        self.clip_track.clear();
        self.clip_track.reserve(clips.len());
        self.orphan_clips = 0;
        for (ci, c) in clips.iter().enumerate() {
            self.clip_index.entry(c.id.clone()).or_insert(ci);
            let ti = self.track_index.get(&c.track_id).copied();
            match ti { Some(ti) => self.track_clips[ti].push(ci), None => self.orphan_clips += 1 }
            self.clip_track.push(ti);
        }
        self.pending_clip = None;
        self.pending_track = None;
    }

    fn set_clip_track(&mut self, ci: usize, prev: Option<usize>, next: Option<usize>) {
        match prev {
            Some(ti) => { if let Ok(p) = self.track_clips[ti].binary_search(&ci) { self.track_clips[ti].remove(p); } }
            None => self.orphan_clips = self.orphan_clips.saturating_sub(1),
        }
        match next {
            Some(ti) => { if let Err(p) = self.track_clips[ti].binary_search(&ci) { self.track_clips[ti].insert(p, ci); } }
            None => self.orphan_clips += 1,
        }
        self.clip_track[ci] = next;
    }
}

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
    pub(super) preview_validated_by_custom: bool,
    pub(super) next_tx_id: u64,
    pub(super) ruler_shape: LiveShape,
    pub(super) lanes_shape: LiveShape,
    pub(super) overlay_shape: LiveShape,
    pub(super) readout_text: LiveText,
    pub(super) playhead_text: LiveText,
    pub(super) cached_theme: Cell<TimelineTheme>,
    pub(super) cached_viewport: Cell<[f32; 2]>,
    pub(super) cached_ruler_height: Cell<f32>,
    indices: RefCell<TimelineIndices>,
    pub(super) dirty_shapes: Cell<u8>,
    pub(super) synced_shapes: Cell<u8>,
    pub(super) shared_shapes: Cell<u8>,
    pub(super) last_shape_viewports: Cell<[[f32; 2]; 3]>,
    pub(super) mutated_since_lanes_sync: Cell<bool>,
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
            preview_validated_by_custom: false,
            next_tx_id: 1,
            ruler_shape: LiveShape::new(Shape::new()),
            lanes_shape: LiveShape::new(Shape::new()),
            overlay_shape: LiveShape::new(Shape::new()),
            readout_text: LiveText::new(""),
            playhead_text: LiveText::new(format_timecode(0, DEFAULT_FPS)),
            cached_theme: Cell::new(TimelineTheme::default()),
            cached_viewport: Cell::new([800.0, 320.0]),
            cached_ruler_height: Cell::new(DEFAULT_RULER_HEIGHT),
            indices: RefCell::new(TimelineIndices::default()),
            dirty_shapes: Cell::new(0),
            synced_shapes: Cell::new(0),
            shared_shapes: Cell::new(0),
            last_shape_viewports: Cell::new([[0.0, 0.0]; 3]),
            mutated_since_lanes_sync: Cell::new(false),
        }
    }

    pub(super) fn borrow_indices(&self) -> Ref<'_, TimelineIndices> {
        if self.indices.borrow().needs_sync(self.tracks.len(), self.clips.len()) {
            self.indices.borrow_mut().sync(&self.tracks, &self.clips);
        }
        self.indices.borrow()
    }

    fn sync_indices_mut(&mut self) {
        let idx = self.indices.get_mut();
        if idx.needs_sync(self.tracks.len(), self.clips.len()) {
            idx.sync(&self.tracks, &self.clips);
        }
    }

    pub(super) fn apply_committed_diffs(&mut self, diffs: &[ClipDiff]) {
        self.sync_indices_mut();
        let idx = self.indices.get_mut();
        if idx.clip_index.len() != self.clips.len() {
            apply_diffs(&mut self.clips, diffs);
            idx.rebuild(&self.tracks, &self.clips);
            return;
        }
        for diff in diffs {
            let Some(&ci) = idx.clip_index.get(&diff.clip_id) else { continue };
            let clip = &mut self.clips[ci];
            if clip.track_id != diff.after_track_id {
                idx.set_clip_track(ci, idx.clip_track[ci], idx.track_index.get(&diff.after_track_id).copied());
                clip.track_id.clone_from(&diff.after_track_id);
            }
            (clip.start, clip.duration, clip.source_in) = (diff.after_start, diff.after_duration, diff.after_source_in);
        }
    }

    // -------------------------------------------------------------------------
    // Configuration
    // -------------------------------------------------------------------------

    /// Builder-style frame rate setter.
    pub fn with_fps(mut self, fps: f64) -> Self { self.set_fps(fps); self }

    /// Sets the timeline frame rate (must be finite and `>= 1.0`).
    pub fn set_fps(&mut self, fps: f64) {
        if fps.is_finite() && fps >= 1.0 {
            self.fps = fps;
            self.playhead_text.set(format_timecode(self.playhead, self.fps));
            self.mark_shapes_dirty(SHAPE_ALL, true);
        }
    }

    /// Current frame rate in frames per second.
    pub fn fps(&self) -> f64 { self.fps }

    /// Builder-style zoom scale setter in logical points per frame.
    pub fn with_px_per_frame(mut self, px_per_frame: f64) -> Self { self.set_px_per_frame(px_per_frame); self }

    /// Sets horizontal zoom scale directly (clamped to `[min_px_per_frame, max_px_per_frame]`).
    pub fn set_px_per_frame(&mut self, px_per_frame: f64) {
        if px_per_frame.is_finite() && px_per_frame > 0.0 {
            self.px_per_frame = px_per_frame.clamp(self.min_px_per_frame, self.max_px_per_frame);
            self.mark_shapes_dirty(SHAPE_ALL, true);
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
            self.mark_shapes_dirty(SHAPE_ALL, true);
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
    pub fn add_track(&mut self, mut track: TimelineTrack) {
        track.height = sanitize_track_height(track.height);
        self.sync_indices_mut();
        let idx = self.indices.get_mut();
        if let Some(&ti) = idx.track_index.get(&track.id) {
            self.tracks[ti] = track;
        } else {
            let ti = self.tracks.len();
            idx.track_index.insert(track.id.clone(), ti);
            self.tracks.push(track);
            let mut members = Vec::new();
            if idx.orphan_clips > 0 {
                for (ci, c) in self.clips.iter().enumerate() {
                    if idx.clip_track[ci].is_none() && c.track_id == self.tracks[ti].id {
                        members.push(ci);
                        idx.clip_track[ci] = Some(ti);
                        idx.orphan_clips -= 1;
                    }
                }
            }
            idx.track_clips.push(members);
        }
        self.mark_shapes_dirty(SHAPE_LANES, true);
    }

    /// Removes a track and all clips belonging to it.
    pub fn remove_track(&mut self, id: &TrackId) -> Option<TimelineTrack> {
        self.sync_indices_mut();
        let ti = self.indices.get_mut().track_index.get(id).copied()?;
        let removed = self.tracks.remove(ti);
        self.clips.retain(|c| {
            if &c.track_id == id {
                self.selected_clips.remove(&c.id);
                if self.hovered_clip.as_ref() == Some(&c.id) { self.hovered_clip = None; }
                false
            } else {
                true
            }
        });
        self.indices.get_mut().rebuild(&self.tracks, &self.clips);
        self.clamp_scroll_y();
        let mask = if self.clear_stale_drag_phase() { SHAPE_LANES | SHAPE_OVERLAY } else { SHAPE_LANES };
        self.mark_shapes_dirty(mask, true);
        Some(removed)
    }

    /// All tracks in top-to-bottom order.
    pub fn tracks(&self) -> &[TimelineTrack] { &self.tracks }

    /// Looks up a track by [`TrackId`].
    pub fn track(&self, id: &TrackId) -> Option<&TimelineTrack> { self.tracks.get(self.borrow_indices().track_index.get(id).copied()?) }

    /// Mutably looks up a track by [`TrackId`].
    pub fn track_mut(&mut self, id: &TrackId) -> Option<&mut TimelineTrack> {
        self.sync_indices_mut();
        let idx = self.indices.get_mut();
        let ti = idx.track_index.get(id).copied()?;
        idx.pending_track = Some(ti);
        self.mutated_since_lanes_sync.set(true);
        self.tracks.get_mut(ti)
    }

    /// Inserts or replaces a clip by its [`ClipId`].
    pub fn add_clip(&mut self, clip: TimelineClip) {
        self.sync_indices_mut();
        let existing_ci = self.indices.get_mut().clip_index.get(&clip.id).copied();
        let mask = self.lanes_mask_for_clip_change(existing_ci.map(|ci| &self.clips[ci]), Some(&clip));
        let idx = self.indices.get_mut();
        let next_ti = idx.track_index.get(&clip.track_id).copied();
        if let Some(ci) = existing_ci {
            let prev_ti = idx.clip_track[ci];
            if prev_ti != next_ti { idx.set_clip_track(ci, prev_ti, next_ti); }
            self.clips[ci] = clip;
        } else {
            let ci = self.clips.len();
            idx.clip_index.insert(clip.id.clone(), ci);
            match next_ti { Some(ti) => idx.track_clips[ti].push(ci), None => idx.orphan_clips += 1 }
            idx.clip_track.push(next_ti);
            self.clips.push(clip);
        }
        self.mark_shapes_dirty(mask, true);
    }

    /// Removes a clip by [`ClipId`].
    pub fn remove_clip(&mut self, id: &ClipId) -> Option<TimelineClip> {
        self.sync_indices_mut();
        let ci = self.indices.get_mut().clip_index.get(id).copied()?;
        let mut mask = self.lanes_mask_for_clip_change(Some(&self.clips[ci]), None);
        let removed = self.clips.remove(ci);
        let idx = self.indices.get_mut();
        if ci == self.clips.len() && idx.clip_index.len() == idx.clip_track.len() {
            idx.clip_index.remove(&removed.id);
            match idx.clip_track.pop().flatten() {
                Some(ti) => { if idx.track_clips[ti].last() == Some(&ci) { idx.track_clips[ti].pop(); } }
                None => idx.orphan_clips = idx.orphan_clips.saturating_sub(1),
            }
        } else {
            idx.rebuild(&self.tracks, &self.clips);
        }
        let selection_changed = self.selected_clips.remove(id);
        let hover_changed = self.hovered_clip.as_ref() == Some(id);
        if hover_changed { self.hovered_clip = None; }
        if selection_changed || hover_changed { mask |= SHAPE_LANES; }
        if self.clear_stale_drag_phase() { mask |= SHAPE_LANES | SHAPE_OVERLAY; }
        self.mark_shapes_dirty(mask, true);
        Some(removed)
    }

    fn clear_stale_drag_phase(&mut self) -> bool {
        let stale = matches!(
            &self.phase,
            TimelinePhase::DraggingClip { kind, .. } if self.clip(kind.clip_id()).is_none()
        );
        if stale {
            self.phase = TimelinePhase::Idle;
            self.preview_validated_by_custom = false;
            self.readout_text.set("");
        }
        stale
    }

    /// All committed clips on the timeline.
    pub fn clips(&self) -> &[TimelineClip] { &self.clips }

    /// Looks up a committed clip by [`ClipId`].
    pub fn clip(&self, id: &ClipId) -> Option<&TimelineClip> { self.clips.get(self.borrow_indices().clip_index.get(id).copied()?) }

    /// Mutably looks up a committed clip by [`ClipId`].
    pub fn clip_mut(&mut self, id: &ClipId) -> Option<&mut TimelineClip> {
        self.sync_indices_mut();
        let idx = self.indices.get_mut();
        let ci = idx.clip_index.get(id).copied()?;
        idx.pending_clip = Some(ci);
        self.mutated_since_lanes_sync.set(true);
        self.clips.get_mut(ci)
    }

    /// Inserts or replaces a marker by its [`MarkerId`].
    pub fn add_marker(&mut self, marker: TimelineMarker) {
        if let Some(existing) = self.markers.iter_mut().find(|m| m.id == marker.id) { *existing = marker; }
        else { self.markers.push(marker); }
        self.mark_shapes_dirty(SHAPE_RULER | SHAPE_OVERLAY, true);
    }

    /// Removes a marker by [`MarkerId`].
    pub fn remove_marker(&mut self, id: &MarkerId) -> Option<TimelineMarker> {
        let idx = self.markers.iter().position(|m| &m.id == id)?;
        let removed = self.markers.remove(idx);
        self.mark_shapes_dirty(SHAPE_RULER | SHAPE_OVERLAY, true);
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
            self.mark_shapes_dirty(SHAPE_RULER | SHAPE_OVERLAY, false);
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
        if self.clip(id).is_none() { return false; }
        if additive {
            if !self.selected_clips.remove(id) { self.selected_clips.insert(id.clone()); }
        } else {
            if self.selected_clips.len() == 1 && self.selected_clips.contains(id) { return false; }
            self.selected_clips.clear();
            self.selected_clips.insert(id.clone());
        }
        self.mark_shapes_dirty(SHAPE_LANES, false);
        true
    }

    /// Clears all clip selections.
    pub fn clear_selection(&mut self) -> bool {
        if self.selected_clips.is_empty() { return false; }
        self.selected_clips.clear();
        self.mark_shapes_dirty(SHAPE_LANES, false);
        true
    }

    /// Clip currently hovered by the pointer, if any.
    pub fn hovered_clip(&self) -> Option<&ClipId> {
        self.hovered_clip.as_ref()
    }
}

#[cfg(test)]
mod index_tests {
    use super::*;
    use crate::timeline::math::find_best_snap;
    use crate::timeline::types::{
        TimelineDragKind, TimelineDragTransaction, TimelineHit, TimelineRejectReason,
    };

    fn assert_indices_consistent(state: &TimelineState) {
        let idx = state.borrow_indices();
        assert_eq!(idx.track_clips.len(), state.tracks.len());
        assert_eq!(idx.clip_track.len(), state.clips.len());
        assert_eq!(idx.track_index.len(), state.tracks.len());
        assert_eq!(idx.clip_index.len(), state.clips.len());
        for (ti, track) in state.tracks.iter().enumerate() {
            assert_eq!(idx.track_index.get(&track.id), Some(&ti));
            let list = &idx.track_clips[ti];
            assert!(
                list.windows(2).all(|w| w[0] < w[1]),
                "track_clips[{ti}] must stay strictly ascending: {list:?}",
            );
            for &ci in list {
                assert_eq!(state.clips[ci].track_id, track.id);
                assert_eq!(idx.clip_track[ci], Some(ti));
            }
        }
        let mut expected_orphans = 0usize;
        for (ci, clip) in state.clips.iter().enumerate() {
            assert_eq!(idx.clip_index.get(&clip.id), Some(&ci));
            match idx.track_index.get(&clip.track_id).copied() {
                Some(ti) => {
                    assert_eq!(idx.clip_track[ci], Some(ti));
                    assert!(idx.track_clips[ti].binary_search(&ci).is_ok());
                }
                None => {
                    assert_eq!(idx.clip_track[ci], None);
                    expected_orphans += 1;
                }
            }
        }
        assert_eq!(idx.orphan_clips, expected_orphans);
    }

    #[test]
    fn indices_stay_consistent_across_crud_orphans_and_mutations() {
        let mut state = TimelineState::new();
        state.set_snap_enabled(false);

        // Orphan clip inserted before its target track exists.
        state.add_clip(TimelineClip::new("c_orphan", "v2", 0, 10));
        assert!(state.clip(&"c_orphan".into()).is_some());
        assert_eq!(state.borrow_indices().orphan_clips, 1);
        assert_indices_consistent(&state);

        state.add_track(TimelineTrack::new("v1", "V1"));
        state.add_clip(TimelineClip::new("c1", "v1", 0, 10));
        state.add_clip(TimelineClip::new("c2", "v1", 20, 10));
        assert_indices_consistent(&state);

        // Adding v2 attaches the pre-existing orphan clip.
        state.add_track(TimelineTrack::new("v2", "V2"));
        assert_eq!(state.borrow_indices().track_clips[1], vec![0]);
        assert_indices_consistent(&state);

        state.add_clip(TimelineClip::new("c3", "v2", 40, 10));
        assert_eq!(state.borrow_indices().track_clips[1], vec![0, 3]);
        assert_indices_consistent(&state);

        // Replace on same track, then replace onto a different track, then onto a missing track.
        state.add_clip(TimelineClip::new("c2", "v1", 25, 12));
        assert_indices_consistent(&state);
        state.add_clip(TimelineClip::new("c2", "v2", 25, 12));
        assert_eq!(state.borrow_indices().track_clips[0], vec![1]);
        assert_eq!(state.borrow_indices().track_clips[1], vec![0, 2, 3]);
        assert_indices_consistent(&state);
        state.add_clip(TimelineClip::new("c3", "missing", 40, 10));
        assert_eq!(state.borrow_indices().orphan_clips, 1);
        assert_indices_consistent(&state);

        // Remove middle clip (rebuilds shifted indices) and tail orphan clip (O(1) pop path).
        assert!(state.remove_clip(&"c2".into()).is_some());
        assert_indices_consistent(&state);
        assert!(state.remove_clip(&"c3".into()).is_some());
        assert_indices_consistent(&state);

        // Cross-track drag commit updates track_clips.
        let kind = TimelineDragKind::Move { clip_id: "c1".into(), target_track_id: "v1".into() };
        state.begin_drag(kind, 0).unwrap();
        assert!(state.preview_drag(100.0, Some("v2".into()), false, None).is_some());
        assert!(matches!(state.commit_drag(), Some(TimelineDragTransaction::Commit { .. })));
        assert_indices_consistent(&state);

        // Direct clip_mut / track_mut field mutations (including track_id and id renames).
        state.clip_mut(&"c1".into()).unwrap().start = 105;
        assert_indices_consistent(&state);
        state.clip_mut(&"c1".into()).unwrap().track_id = "v1".into();
        assert_indices_consistent(&state);
        state.clip_mut(&"c1".into()).unwrap().id = "c1_renamed".into();
        assert!(state.clip(&"c1".into()).is_none());
        assert!(state.clip(&"c1_renamed".into()).is_some());
        assert_indices_consistent(&state);
        state.track_mut(&"v1".into()).unwrap().id = "v1_renamed".into();
        assert!(state.track(&"v1".into()).is_none());
        assert!(state.track(&"v1_renamed".into()).is_some());
        assert_indices_consistent(&state);

        // remove_track removes its clips and rebuilds cleanly.
        assert!(state.remove_track(&"v2".into()).is_some());
        assert!(state.clip(&"c_orphan".into()).is_none());
        assert_indices_consistent(&state);

        // Direct vector clear (as used by sibling tests) auto-rebuilds without panicking.
        state.clips.clear();
        assert!(state.clip(&"c1_renamed".into()).is_none());
        assert_indices_consistent(&state);
    }

    #[test]
    fn hit_test_and_hover_preserve_reverse_painter_order() {
        let mut state = TimelineState::new().with_px_per_frame(4.0);
        state.add_track(TimelineTrack::new("v1", "V1").height(40.0).allow_overlap(true));
        state.add_track(TimelineTrack::new("v2", "V2").height(40.0).allow_overlap(true));
        state.add_clip(TimelineClip::new("c_low", "v1", 10, 30));
        state.add_clip(TimelineClip::new("c_high", "v1", 10, 30));
        state.add_clip(TimelineClip::new("c_other", "v2", 10, 30));

        let hit_id = |s: &TimelineState, x: f32, y: f32| match s.hit_test(x, y) {
            TimelineHit::ClipBody { clip_id, .. } => Some(clip_id),
            _ => None,
        };
        assert_eq!(hit_id(&state, 100.0, 20.0), Some("c_high".into()));
        assert!(state.update_hover(100.0, 20.0));
        assert_eq!(state.hovered_clip(), Some(&ClipId::from("c_high")));

        // Replacing an earlier clip stays behind a later clip; moving a later clip onto v1 wins.
        state.add_clip(TimelineClip::new("c_low", "v1", 10, 30));
        assert_eq!(hit_id(&state, 100.0, 20.0), Some("c_high".into()));
        state.add_clip(TimelineClip::new("c_other", "v1", 10, 30));
        assert_eq!(hit_id(&state, 100.0, 20.0), Some("c_other".into()));
        assert!(state.remove_clip(&"c_other".into()).is_some());
        assert_eq!(hit_id(&state, 100.0, 20.0), Some("c_high".into()));
    }

    #[test]
    fn snap_selection_matches_unfiltered_find_best_snap() {
        let mut state = TimelineState::new().with_fps(24.0).with_px_per_frame(5.0);
        state.set_viewport_size([800.0, 200.0]);
        state.add_track(TimelineTrack::new("v1", "V1"));
        state.add_clip(TimelineClip::new("drag", "v1", 10, 20));
        state.add_clip(TimelineClip::new("far", "v1", 5000, 20));
        state.add_clip(TimelineClip::new("tie_a", "v1", 60, 40)); // end 100
        state.add_clip(TimelineClip::new("tie_b", "v1", 100, 20)); // start 100
        state.add_marker(TimelineMarker::new("m1", 100));
        state.set_playhead(120);

        let exclude = ClipId::from("drag");
        let edge_sets: &[&[(f64, Frame)]] = &[
            &[(100.5, 10), (120.5, 30)],
            &[(98.0, 10)],
            &[(102.0, 30)],
            &[(102.1, 30)],
            &[(119.0, 10), (139.0, 30)],
            &[(200.0, 10), (220.0, 30)],
            &[(f64::NAN, 10), (100.2, 30)],
            &[(f64::NAN, 10)],
            &[],
        ];

        for enabled in [false, true] {
            for snap_to_grid in [false, true] {
                for snap_to_playhead in [false, true] {
                    for snap_to_markers in [false, true] {
                        for threshold_px in [0.0_f32, 10.0, f32::NAN] {
                            state.set_snap_config(SnapConfig {
                                enabled,
                                threshold_px,
                                snap_to_clips: true,
                                snap_to_markers,
                                snap_to_playhead,
                                snap_to_grid,
                            });
                            let cands = state.collect_snap_candidates(&exclude);
                            for alt_bypass in [false, true] {
                                for edges in edge_sets {
                                    let got =
                                        state.find_best_snap_for_edges(edges, &exclude, alt_bypass);
                                    let expected = if enabled && !alt_bypass {
                                        find_best_snap(
                                            edges,
                                            &cands,
                                            state.px_per_frame(),
                                            threshold_px,
                                            false,
                                        )
                                    } else {
                                        None
                                    };
                                    assert_eq!(got, expected);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn cross_track_drag_preview_with_offscreen_source_and_target() {
        let make_base = || {
            let mut s = TimelineState::new().with_px_per_frame(8.0);
            s.set_viewport_size([400.0, 20.0]);
            for i in 0..4 {
                s.add_track(
                    TimelineTrack::new(format!("v{i}"), format!("V{i}"))
                        .height(40.0)
                        .allow_overlap(true),
                );
            }
            s.set_snap_enabled(false);
            s
        };

        // Source track v3 scrolled offscreen, target track v0 visible (at scroll_y = 10.0, only v0
        // spans [-10, 30] intersecting [0, 20]). Must paint c_drag once in ascending clip order.
        let mut state = make_base();
        state.add_clip(TimelineClip::new("c_early", "v0", 5, 20));
        state.add_clip(TimelineClip::new("c_drag", "v3", 10, 20));
        state.add_clip(TimelineClip::new("c_late", "v0", 15, 20));
        assert_eq!(state.synced_shapes.get(), 0);
        assert_ne!(state.dirty_shapes.get(), 0);

        state.set_scroll_y(10.0);
        let kind = TimelineDragKind::Move { clip_id: "c_drag".into(), target_track_id: "v3".into() };
        state.begin_drag(kind, 10).unwrap();
        assert!(state.preview_drag(0.0, Some("v0".into()), false, None).is_some());

        let mut reference = make_base();
        reference.add_clip(TimelineClip::new("c_early", "v0", 5, 20));
        reference.add_clip(TimelineClip::new("c_drag", "v0", 10, 20));
        reference.add_clip(TimelineClip::new("c_late", "v0", 15, 20));
        reference.set_scroll_y(10.0);
        assert_eq!(state.lanes_shape().get(), reference.lanes_shape().get());

        // Source track v3 visible (scroll_y = 130.0: v2 is [-50, -10], v3 is [-10, 30]), target v0
        // offscreen. Must paint only the single ghost rounded_rect on v3, no clip body.
        let mut empty = make_base();
        empty.set_scroll_y(130.0);
        state.set_scroll_y(130.0);
        assert_eq!(state.lanes_shape().get().ops.len(), empty.lanes_shape().get().ops.len() + 1);
        assert!(state.reject_drag(TimelineRejectReason::Cancelled).is_some());

        // Once lanes_shape is observed, offscreen inserts skip rebuilding while visible ones sync.
        let rev_before = state.lanes_shape().rev();
        state.add_clip(TimelineClip::new("c_far", "v3", 50_000, 10));
        assert_eq!(state.lanes_shape().rev(), rev_before);
        state.add_clip(TimelineClip::new("c_vis", "v3", 35, 10));
        assert!(state.lanes_shape().rev() > rev_before);
    }

    #[test]
    fn cloned_live_shapes_refresh_after_resize_mut_edits_and_duplicate_removal() {
        // 1. Observe all 3 shapes, resize viewport, then insert an offscreen clip: all 3 refresh.
        let mut state = TimelineState::new().with_px_per_frame(8.0);
        state.add_track(TimelineTrack::new("v0", "V0").height(40.0));
        state.add_clip(TimelineClip::new("c0", "v0", 10, 20));
        let ruler = state.ruler_shape().clone();
        let lanes = state.lanes_shape().clone();
        let overlay = state.overlay_shape().clone();
        let (r0, l0, o0) = (ruler.rev(), lanes.rev(), overlay.rev());
        state.set_viewport_size([400.0, 20.0]);
        state.add_clip(TimelineClip::new("c_off", "v0", 50_000, 10));
        assert!(ruler.rev() > r0);
        assert!(lanes.rev() > l0);
        assert!(overlay.rev() > o0);
        let (r1, l1, o1) = (ruler.rev(), lanes.rev(), overlay.rev());
        state.add_clip(TimelineClip::new("c_off2", "v0", 60_000, 10));
        assert_eq!((ruler.rev(), lanes.rev(), overlay.rev()), (r1, l1, o1));

        // 2. clip_mut and track_mut edits flush cloned lanes on subsequent marker mutation.
        state.clip_mut(&"c0".into()).unwrap().start = 15;
        state.add_marker(TimelineMarker::new("m1", 50));
        assert!(lanes.rev() > l1);
        let l2 = lanes.rev();
        state.track_mut(&"v0".into()).unwrap().height = 60.0;
        state.add_marker(TimelineMarker::new("m2", 80));
        assert!(lanes.rev() > l2);

        // 3. Removing an offscreen first-match duplicate ID that was selected repaints lanes.
        let mut dup = TimelineState::new().with_px_per_frame(8.0);
        dup.set_viewport_size([400.0, 60.0]);
        dup.add_track(TimelineTrack::new("v0", "V0").height(40.0));
        dup.add_clip(TimelineClip::new("c_off", "v0", 50_000, 10));
        dup.add_clip(TimelineClip::new("c_vis", "v0", 10, 20));
        dup.clip_mut(&"c_off".into()).unwrap().id = "c_vis".into();
        assert!(dup.select_clip(&"c_vis".into(), false));
        let dup_lanes = dup.lanes_shape().clone();
        let dl0 = dup_lanes.rev();
        let removed = dup.remove_clip(&"c_vis".into()).unwrap();
        assert_eq!(removed.start, 50_000);
        assert!(!dup.is_clip_selected(&"c_vis".into()));
        assert!(dup_lanes.rev() > dl0);
    }
}
