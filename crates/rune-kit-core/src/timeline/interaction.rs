//! Hit testing, snap target collection, transactional drag lifecycle, and live GPU vector layer
//! synchronization on [`TimelineState`].

use rune::{LiveShape, LiveText, Tx};

use super::machine::{TimelineEffect, TimelineEvent, TimelinePhase, step_timeline_phase};
use super::math::SnapCandidate;
use super::paint::{
    LanesPaintInput, OverlayPaintInput, RulerPaintInput, TimelineTheme, build_lanes_shape,
    build_overlay_shape, build_ruler_shape,
};
use super::state::index::{IDX_MARKERS, IDX_SNAPS, IDX_SPANS};
use super::state::{
    DragValidator, SHAPE_ALL, SHAPE_LANES, SHAPE_OVERLAY, SHAPE_RULER, TimelineState,
};
use super::transaction::{
    PreviewInput, SnapScan, build_diffs_and_validate, compute_drag_preview, drag_snap_edges,
    pick_best_snap,
};
use super::types::{
    ClipId, ClipSnapshot, Frame, FrameDelta, RippleScope, SnapMatch, SnapSource, TimelineClip,
    TimelineDragKind, TimelineDragPreview, TimelineDragTransaction, TimelineHit,
    TimelineRejectReason, TimelineTrack, TrackId, sanitize_track_height,
};
use crate::Kit;

impl TimelineState {
    // -------------------------------------------------------------------------
    // Whole-frame hit testing and hover
    // -------------------------------------------------------------------------

    fn track_index_at_y(&self, lane_y: f32) -> Option<usize> {
        if !lane_y.is_finite() { return None; }
        let sy = if self.scroll_y.is_finite() { self.scroll_y.max(0.0) } else { 0.0 };
        let content_y = lane_y + sy;
        if !content_y.is_finite() || content_y < 0.0 { return None; }
        let mut cursor_y = 0.0_f32;
        for (idx, track) in self.tracks.iter().enumerate() {
            let h = sanitize_track_height(track.height);
            if content_y >= cursor_y && content_y < cursor_y + h { return Some(idx); }
            cursor_y += h;
        }
        None
    }

    /// Returns the track containing lane-local vertical coordinate `lane_y`, if any.
    pub fn track_at_y(&self, lane_y: f32) -> Option<&TimelineTrack> {
        self.track_index_at_y(lane_y).map(|idx| &self.tracks[idx])
    }

    /// Performs whole-frame hit testing in lane-local coordinates `[lane_x, lane_y]`.
    pub fn hit_test(&self, lane_x: f32, lane_y: f32) -> TimelineHit {
        let frame = self.x_to_frame(lane_x);
        let Some(track_idx) = self.track_index_at_y(lane_y) else {
            return TimelineHit::Empty { frame };
        };
        let track_id = self.tracks[track_idx].id.clone();
        let indices = self.borrow_indices_with(IDX_SPANS);
        let bucket = indices.bucket_for_track(&self.tracks, track_idx);
        let Some((ci, interior)) = indices.find_hit_in_track(&self.clips, bucket, lane_x, self.scroll_frame, self.px_per_frame) else {
            return TimelineHit::TrackEmpty { track_id, frame };
        };
        let clip = &self.clips[ci];
        let x0 = self.frame_to_x(clip.start as f64);
        let clip_id = clip.id.clone();
        if interior {
            let x1 = self.frame_to_x(clip.end() as f64);
            let width_px = (x1 - x0).max(0.0);
            let handle = self.trim_handle_px.min(width_px / 3.0);
            if width_px >= 6.0 && lane_x - x0 <= handle {
                return TimelineHit::ClipTrimStart { track_id, clip_id, frame };
            }
            if width_px >= 6.0 && x1 - lane_x <= handle {
                return TimelineHit::ClipTrimEnd { track_id, clip_id, frame };
            }
            TimelineHit::ClipBody { track_id, clip_id, frame }
        } else if lane_x < x0 {
            TimelineHit::ClipTrimStart { track_id, clip_id, frame }
        } else {
            TimelineHit::ClipTrimEnd { track_id, clip_id, frame }
        }
    }

    fn hit_clip_id(&self, lane_x: f32, lane_y: f32) -> Option<&ClipId> {
        let track_idx = self.track_index_at_y(lane_y)?;
        let indices = self.borrow_indices_with(IDX_SPANS);
        let bucket = indices.bucket_for_track(&self.tracks, track_idx);
        let (ci, _) = indices.find_hit_in_track(&self.clips, bucket, lane_x, self.scroll_frame, self.px_per_frame)?;
        Some(&self.clips[ci].id)
    }

    /// Updates hovered clip state from a lane-local pointer position. Returns `true` if changed.
    pub fn update_hover(&mut self, lane_x: f32, lane_y: f32) -> bool {
        let next = self.hit_clip_id(lane_x, lane_y);
        if next == self.hovered_clip.as_ref() { return false; }
        let next = next.cloned();
        self.hovered_clip = next;
        self.mark_shapes_dirty(SHAPE_LANES, false);
        true
    }

    /// Clears any active clip hover state. Returns `true` if a clip was hovered.
    pub fn clear_hover(&mut self) -> bool {
        if self.hovered_clip.take().is_some() {
            self.mark_shapes_dirty(SHAPE_LANES, false);
            true
        } else {
            false
        }
    }

    // -------------------------------------------------------------------------
    // Snap targets and transactional drag lifecycle
    // -------------------------------------------------------------------------

    /// Collects all enabled snap candidates (excluding `exclude_clip` itself).
    pub fn collect_snap_candidates(&self, exclude_clip: &ClipId) -> Vec<SnapCandidate> {
        let cap = usize::from(self.snap.snap_to_playhead)
            + if self.snap.snap_to_markers { self.markers.len() } else { 0 }
            + if self.snap.snap_to_clips { self.clips.len().saturating_mul(2) } else { 0 };
        let mut out = Vec::with_capacity(cap);
        if self.snap.snap_to_playhead {
            out.push(SnapCandidate { frame: self.playhead, source: SnapSource::Playhead });
        }
        if self.snap.snap_to_markers {
            for marker in &self.markers {
                out.push(SnapCandidate {
                    frame: marker.frame,
                    source: SnapSource::Marker(marker.id.clone()),
                });
            }
        }
        if self.snap.snap_to_clips {
            for clip in &self.clips {
                if &clip.id == exclude_clip {
                    continue;
                }
                out.push(SnapCandidate {
                    frame: clip.start,
                    source: SnapSource::ClipStart(clip.id.clone()),
                });
                out.push(SnapCandidate {
                    frame: clip.end(),
                    source: SnapSource::ClipEnd(clip.id.clone()),
                });
            }
        }
        if self.snap.snap_to_grid {
            for tick in self.visible_ruler_ticks() {
                if tick.major {
                    out.push(SnapCandidate { frame: tick.frame, source: SnapSource::Grid });
                }
            }
        }
        out
    }

    pub(super) fn find_best_snap_for_edges(
        &self,
        edges: &[(f64, Frame)],
        exclude_clip: &ClipId,
        alt_bypass: bool,
    ) -> Option<(FrameDelta, SnapMatch)> {
        if !self.snap.enabled
            || alt_bypass
            || !self.snap.threshold_px.is_finite()
            || self.snap.threshold_px <= 0.0
            || !self.px_per_frame.is_finite()
            || self.px_per_frame <= 0.0
            || !edges.iter().any(|&(raw, _)| raw.is_finite())
        {
            return None;
        }
        let grid_ticks = if self.snap.snap_to_grid { self.visible_ruler_ticks() } else { Vec::new() };
        let mask = if self.snap.snap_to_clips { IDX_SNAPS } else { 0 }
            | if self.snap.snap_to_markers { IDX_MARKERS } else { 0 };
        let indices = self.borrow_indices_with(mask);
        pick_best_snap(&SnapScan {
            edges,
            playhead: self.playhead,
            markers: &self.markers,
            markers_by_frame: if self.snap.snap_to_markers { &indices.markers_by_frame } else { &[] },
            clips: &self.clips,
            snap_points: if self.snap.snap_to_clips { &indices.snap_points } else { &[] },
            exclude_clip,
            grid_ticks: &grid_ticks,
            snap: self.snap,
            px_per_frame: self.px_per_frame,
        })
    }

    fn evaluate_drag_preview(
        &self,
        kind: &TimelineDragKind,
        raw_delta_f64: f64,
        alt_bypass: bool,
        validator: Option<DragValidator<'_>>,
    ) -> Result<TimelineDragPreview, TimelineRejectReason> {
        let clip_id = kind.clip_id();
        let clip = self
            .clip(clip_id)
            .ok_or_else(|| TimelineRejectReason::ClipMissing { clip_id: clip_id.clone() })?;
        let (edges, edge_count) = drag_snap_edges(clip, kind, raw_delta_f64);
        let snap_match = self.find_best_snap_for_edges(&edges[..edge_count], clip_id, alt_bypass);
        let mut preview = {
            let indices = self.borrow_indices_with(IDX_SPANS);
            compute_drag_preview(PreviewInput {
                tracks: &self.tracks,
                clips: &self.clips,
                indices: &indices,
                clip,
                kind,
                raw_delta_f64,
                snap_match,
                alt_bypass,
                ripple_scope: self.ripple_scope,
            })
        };
        if preview.rejection.is_none()
            && let Some(validate) = validator
            && let Err(msg) = validate(&preview)
        {
            preview.rejection = Some(TimelineRejectReason::Custom(msg));
        }
        Ok(preview)
    }

    /// Current explicit interaction phase.
    pub fn phase(&self) -> &TimelinePhase {
        &self.phase
    }

    /// Active drag preview, if a transactional clip drag is in flight.
    pub fn active_preview(&self) -> Option<&TimelineDragPreview> {
        self.phase.active_preview()
    }

    /// Formatted live `Δ frames` readout for the active drag, if any.
    pub fn active_delta_readout(&self) -> Option<String> {
        self.active_preview().map(TimelineDragPreview::delta_readout)
    }

    pub(crate) fn allocate_tx_id(&mut self) -> u64 {
        let id = self.next_tx_id;
        self.next_tx_id = self.next_tx_id.wrapping_add(1).max(1);
        id
    }

    pub(crate) fn capture_snapshot(&self, kind: &TimelineDragKind) -> Vec<ClipSnapshot> {
        let clip_id = kind.clip_id();
        let Some(primary) = self.clip(clip_id) else {
            return Vec::new();
        };
        let mut snaps = vec![primary.snapshot()];
        if kind.is_ripple() {
            let pivot = primary.end();
            let indices = self.borrow_indices_with(IDX_SPANS);
            let unique_clips = indices.clip_index.len() == self.clips.len();
            let active_ti = indices.track_index.get(&primary.track_id).copied();
            if !unique_clips || (self.ripple_scope == RippleScope::ActiveTrack && active_ti.is_none()) {
                for c in &self.clips {
                    if c.id == primary.id || c.start < pivot { continue; }
                    let in_scope = match self.ripple_scope {
                        RippleScope::ActiveTrack => c.track_id == primary.track_id,
                        RippleScope::AllUnlockedTracks => {
                            indices.track_index.get(&c.track_id).is_some_and(|&ti| !self.tracks[ti].locked)
                        }
                    };
                    if in_scope { snaps.push(c.snapshot()); }
                }
                return snaps;
            }
            let mut cis = Vec::new();
            match self.ripple_scope {
                RippleScope::ActiveTrack => {
                    if let Some(ti) = active_ti {
                        for span in indices.spans_from(ti, pivot) {
                            if self.clips[span.clip_idx].id != primary.id { cis.push(span.clip_idx); }
                        }
                    }
                }
                RippleScope::AllUnlockedTracks => {
                    let unique = indices.track_index.len() == self.tracks.len();
                    for (ti, track) in self.tracks.iter().enumerate() {
                        if track.locked || (!unique && indices.track_index.get(&track.id) != Some(&ti)) { continue; }
                        for span in indices.spans_from(ti, pivot) {
                            if self.clips[span.clip_idx].id != primary.id { cis.push(span.clip_idx); }
                        }
                    }
                }
            }
            if cis.len() > 1 { rune_core::sort::sort_usize(&mut cis); }
            snaps.reserve(cis.len());
            for ci in cis { snaps.push(self.clips[ci].snapshot()); }
        }
        snaps
    }

    /// Begins a headless transactional clip drag without mutating committed clips.
    pub fn begin_drag(
        &mut self,
        kind: TimelineDragKind,
        anchor_frame: Frame,
    ) -> Result<TimelineDragTransaction, TimelineRejectReason> {
        let clip_id = kind.clip_id().clone();
        if self.clip(&clip_id).is_none() {
            return Err(TimelineRejectReason::ClipMissing { clip_id });
        }
        let tx_id = self.allocate_tx_id();
        let snapshot = self.capture_snapshot(&kind);
        self.phase = TimelinePhase::DraggingClip {
            tx_id,
            kind: kind.clone(),
            anchor_frame,
            anchor_px: [0.0, 0.0],
            snapshot: snapshot.clone(),
            preview: None,
            moved: true,
        };
        self.preview_validated_by_custom = false;
        Ok(TimelineDragTransaction::Begin { id: tx_id, kind, anchor_frame, snapshot })
    }

    /// Evaluates a live drag preview without mutating committed clips.
    ///
    /// Updates the live GPU lane/overlay shapes and the live `Δ frames` readout.
    pub fn preview_drag(
        &mut self,
        raw_delta_f64: f64,
        target_track_id: Option<TrackId>,
        alt_bypass: bool,
        validator: Option<DragValidator<'_>>,
    ) -> Option<TimelineDragTransaction> {
        let (tx_id, mut kind) = match &self.phase {
            TimelinePhase::DraggingClip { tx_id, kind, .. } => (*tx_id, kind.clone()),
            _ => return None,
        };
        if let (TimelineDragKind::Move { target_track_id: dst, .. }, Some(next_track)) =
            (&mut kind, target_track_id)
        {
            *dst = next_track;
        }
        let preview = match self.evaluate_drag_preview(&kind, raw_delta_f64, alt_bypass, validator) {
            Ok(p) => p,
            Err(reason) => return self.reject_drag(reason),
        };
        self.readout_text.set(preview.delta_readout());
        self.preview_validated_by_custom = validator.is_some() && preview.is_valid();
        if let TimelinePhase::DraggingClip { kind: phase_kind, preview: slot, moved, .. } =
            &mut self.phase
        {
            *phase_kind = kind;
            *slot = Some(preview.clone());
            *moved = true;
        }
        self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
        Some(TimelineDragTransaction::Preview { id: tx_id, preview })
    }

    /// Commits the active drag atomically (writing committed clips once) or rejects and rolls back
    /// with a structured [`TimelineRejectReason`] if the preview is invalid.
    pub fn commit_drag(&mut self) -> Option<TimelineDragTransaction> {
        let prev = std::mem::take(&mut self.phase);
        let TimelinePhase::DraggingClip { tx_id, kind, snapshot, preview, .. } = prev else {
            self.phase = prev;
            return None;
        };
        Some(self.finalize_commit(tx_id, kind, snapshot, preview, None))
    }

    /// Explicitly rejects and rolls back an active drag with `reason`.
    pub fn reject_drag(&mut self, reason: TimelineRejectReason) -> Option<TimelineDragTransaction> {
        let prev = std::mem::take(&mut self.phase);
        let TimelinePhase::DraggingClip { tx_id, kind, snapshot, .. } = prev else {
            self.phase = prev;
            return None;
        };
        self.preview_validated_by_custom = false;
        self.readout_text.set("");
        self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
        Some(TimelineDragTransaction::Reject { id: tx_id, kind, reason, restored: snapshot })
    }

    /// Cancels any active interaction (clip drag, pan, or playhead scrub).
    pub fn cancel_interaction(&mut self, tx: &mut Tx) -> Vec<TimelineDragTransaction> {
        self.step_interaction(TimelineEvent::CancelInteraction, tx, None)
    }

    fn finalize_commit(
        &mut self,
        tx_id: u64,
        kind: TimelineDragKind,
        snapshot: Vec<ClipSnapshot>,
        preview: Option<TimelineDragPreview>,
        validator: Option<DragValidator<'_>>,
    ) -> TimelineDragTransaction {
        self.readout_text.set("");
        let preview_validated_by_custom = std::mem::take(&mut self.preview_validated_by_custom);
        let Some(p) = preview else {
            self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
            return TimelineDragTransaction::Reject {
                id: tx_id,
                kind,
                reason: TimelineRejectReason::Cancelled,
                restored: snapshot,
            };
        };
        if let Some(reason) = p.rejection {
            self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
            return TimelineDragTransaction::Reject {
                id: tx_id,
                kind,
                reason,
                restored: snapshot,
            };
        }
        let clip_id = kind.clip_id().clone();
        let Some(primary) = self.clip(&clip_id) else {
            self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
            return TimelineDragTransaction::Reject {
                id: tx_id,
                kind,
                reason: TimelineRejectReason::ClipMissing { clip_id },
                restored: snapshot,
            };
        };
        let (primary_diff, ripple_diffs, mut rejection) = {
            let indices = self.borrow_indices_with(IDX_SPANS);
            build_diffs_and_validate(
                &self.tracks,
                &self.clips,
                &indices,
                primary,
                &kind,
                p.delta,
                self.ripple_scope,
            )
        };
        let validated = TimelineDragPreview {
            kind: kind.clone(),
            raw_delta: p.raw_delta,
            delta: p.delta,
            snap: p.snap,
            alt_bypass: p.alt_bypass,
            primary_diff,
            ripple_diffs,
            rejection: None,
        };
        if rejection.is_none() {
            if let Some(validate) = validator {
                if let Err(msg) = validate(&validated) {
                    rejection = Some(TimelineRejectReason::Custom(msg));
                }
            } else if preview_validated_by_custom
                && (validated.primary_diff != p.primary_diff
                    || validated.ripple_diffs != p.ripple_diffs)
            {
                rejection = Some(TimelineRejectReason::Custom(
                    "drag preview changed after custom validation".to_owned(),
                ));
            }
        }
        if let Some(reason) = rejection {
            self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
            return TimelineDragTransaction::Reject {
                id: tx_id,
                kind,
                reason,
                restored: snapshot,
            };
        }
        let mut diffs = validated.all_diffs();
        diffs.retain(|d| !d.is_noop());
        self.apply_committed_diffs(&diffs);
        self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, true);
        TimelineDragTransaction::Commit { id: tx_id, kind, delta: validated.delta, diffs }
    }

    /// Steps the explicit [`TimelinePhase`] state machine for `event` and executes its effects.
    pub fn step_interaction(
        &mut self,
        event: TimelineEvent,
        tx: &mut Tx,
        validator: Option<DragValidator<'_>>,
    ) -> Vec<TimelineDragTransaction> {
        let mut emitted = Vec::new();
        for effect in step_timeline_phase(&mut self.phase, event) {
            match effect {
                TimelineEffect::SetPlayhead { frame, live_only } => {
                    self.set_playhead(frame);
                    if live_only {
                        tx.live_only();
                    } else {
                        tx.instant();
                    }
                }
                TimelineEffect::PanTo { scroll_frame, scroll_y, travel } => {
                    let base_scroll = if scroll_frame.is_finite() { scroll_frame.max(0.0) } else { 0.0 };
                    let base_y = if scroll_y.is_finite() { scroll_y.max(0.0) } else { 0.0 };
                    let dx = if travel[0].is_finite() { travel[0] } else { 0.0 };
                    let dy = if travel[1].is_finite() { travel[1] } else { 0.0 };
                    let next_scroll = if self.px_per_frame.is_finite() && self.px_per_frame > 0.0 {
                        let candidate = base_scroll - f64::from(dx) / self.px_per_frame;
                        if candidate.is_finite() { candidate.max(0.0) } else { 0.0 }
                    } else {
                        base_scroll
                    };
                    let candidate_y = base_y - dy;
                    let next_y = (if candidate_y.is_finite() { candidate_y } else { 0.0 })
                        .clamp(0.0, self.max_scroll_y());
                    self.scroll_frame = next_scroll;
                    self.scroll_y = next_y;
                    self.mark_shapes_dirty(SHAPE_ALL, true);
                    tx.instant();
                }
                TimelineEffect::RestoreViewport { scroll_frame, scroll_y } => {
                    self.scroll_frame =
                        if scroll_frame.is_finite() { scroll_frame.max(0.0) } else { 0.0 };
                    let next_y = if scroll_y.is_finite() { scroll_y } else { 0.0 };
                    self.scroll_y = next_y.clamp(0.0, self.max_scroll_y());
                    self.mark_shapes_dirty(SHAPE_ALL, true);
                    tx.instant();
                }
                TimelineEffect::DragBegin { tx_id, kind, anchor_frame, snapshot } => {
                    self.preview_validated_by_custom = false;
                    self.readout_text.set("Δ 0f");
                    self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
                    tx.instant();
                    emitted.push(TimelineDragTransaction::Begin {
                        id: tx_id,
                        kind,
                        anchor_frame,
                        snapshot,
                    });
                }
                TimelineEffect::DragPreview {
                    tx_id,
                    raw_delta_f64,
                    target_track_id,
                    alt_bypass,
                } => {
                    let kind = match &self.phase {
                        TimelinePhase::DraggingClip { kind, .. } => kind.clone(),
                        _ => continue,
                    };
                    let mut eff_kind = kind;
                    if let (TimelineDragKind::Move { target_track_id: dst, .. }, Some(next_track)) =
                        (&mut eff_kind, target_track_id)
                    {
                        *dst = next_track;
                    }
                    match self.evaluate_drag_preview(&eff_kind, raw_delta_f64, alt_bypass, validator) {
                        Ok(preview) => {
                            self.readout_text.set(preview.delta_readout());
                            self.preview_validated_by_custom =
                                validator.is_some() && preview.is_valid();
                            if let TimelinePhase::DraggingClip {
                                kind: phase_kind,
                                preview: slot,
                                ..
                            } = &mut self.phase
                            {
                                *phase_kind = eff_kind;
                                *slot = Some(preview.clone());
                            }
                            self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
                            tx.live_only();
                            emitted.push(TimelineDragTransaction::Preview { id: tx_id, preview });
                        }
                        Err(reason) => {
                            if let Some(rej) = self.reject_drag(reason) {
                                tx.instant();
                                emitted.push(rej);
                            }
                        }
                    }
                }
                TimelineEffect::DragCommit { tx_id, kind, snapshot, preview } => {
                    let result = self.finalize_commit(tx_id, kind, snapshot, preview, validator);
                    tx.instant();
                    emitted.push(result);
                }
                TimelineEffect::DragReject { tx_id, kind, reason, snapshot } => {
                    self.preview_validated_by_custom = false;
                    self.readout_text.set("");
                    self.mark_shapes_dirty(SHAPE_LANES | SHAPE_OVERLAY, false);
                    tx.instant();
                    emitted.push(TimelineDragTransaction::Reject {
                        id: tx_id,
                        kind,
                        reason,
                        restored: snapshot,
                    });
                }
            }
        }
        if !self.phase.is_dragging_clip() {
            self.preview_validated_by_custom = false;
        }
        emitted
    }

    // -------------------------------------------------------------------------
    // Live GPU shapes and text bindings
    // -------------------------------------------------------------------------

    /// GPU-bound live vector shape for the time ruler.
    pub fn ruler_shape(&self) -> &LiveShape {
        self.observe_shape(SHAPE_RULER);
        &self.ruler_shape
    }

    /// GPU-bound live vector shape for the virtualized track lanes and clips.
    pub fn lanes_shape(&self) -> &LiveShape {
        self.observe_shape(SHAPE_LANES);
        &self.lanes_shape
    }

    /// GPU-bound live vector shape for marker hairlines, playhead line, and snap guide.
    pub fn overlay_shape(&self) -> &LiveShape {
        self.observe_shape(SHAPE_OVERLAY);
        &self.overlay_shape
    }

    fn observe_shape(&self, bit: u8) {
        self.shared_shapes.set(self.shared_shapes.get() | bit);
        let flush = self.dirty_shapes.get() & bit;
        if flush != 0 { self.flush_shapes(flush); }
    }

    fn flush_shapes(&self, mask: u8) {
        if mask & SHAPE_RULER != 0 { self.sync_ruler_shape(); }
        if mask & SHAPE_LANES != 0 { self.sync_lanes_shape(); }
        if mask & SHAPE_OVERLAY != 0 { self.sync_overlay_shape(); }
    }

    pub(super) fn mark_shapes_dirty(&self, mask: u8, init_all: bool) {
        let mut need = mask;
        if self.mutated_since_lanes_sync.get() { need |= SHAPE_LANES; }
        if init_all {
            need |= SHAPE_ALL & !self.synced_shapes.get();
            let vp = self.cached_viewport.get();
            let last = self.last_shape_viewports.get();
            if last[0][0] != vp[0] { need |= SHAPE_RULER; }
            if last[1] != vp { need |= SHAPE_LANES; }
            if last[2] != vp { need |= SHAPE_OVERLAY; }
        }
        let shared = self.shared_shapes.get();
        let deferred = need & !shared;
        if deferred != 0 { self.dirty_shapes.set(self.dirty_shapes.get() | deferred); }
        let immediate = need & shared;
        if immediate != 0 { self.flush_shapes(immediate); }
    }

    fn record_shape_synced(&self, bit: u8, slot: usize, viewport: [f32; 2]) {
        self.dirty_shapes.set(self.dirty_shapes.get() & !bit);
        self.synced_shapes.set(self.synced_shapes.get() | bit);
        let mut last = self.last_shape_viewports.get();
        last[slot] = viewport;
        self.last_shape_viewports.set(last);
    }

    pub(super) fn lanes_mask_for_clip_change(
        &self,
        old: Option<&TimelineClip>,
        new: Option<&TimelineClip>,
    ) -> u8 {
        if (self.shared_shapes.get() & SHAPE_LANES) == 0
            || (self.synced_shapes.get() & SHAPE_LANES) == 0
            || self.mutated_since_lanes_sync.get()
            || self.phase.is_dragging_clip()
            || self.last_shape_viewports.get()[1] != self.cached_viewport.get()
            || old.is_some_and(|c| self.clip_visible_in_lanes(c))
            || new.is_some_and(|c| self.clip_visible_in_lanes(c))
        {
            SHAPE_LANES
        } else {
            0
        }
    }

    fn clip_visible_in_lanes(&self, clip: &TimelineClip) -> bool {
        let [vw, vh] = self.cached_viewport.get();
        if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 { return false; }
        let (vis_start, vis_end) = self.visible_frame_range(8.0);
        if clip.start.saturating_add(clip.duration.max(0)) < vis_start || clip.start > vis_end {
            return false;
        }
        let mut cursor_y = -(if self.scroll_y.is_finite() { self.scroll_y.max(0.0) } else { 0.0 });
        for track in &self.tracks {
            let bottom = cursor_y + sanitize_track_height(track.height);
            if bottom >= 0.0 && cursor_y <= vh && track.id == clip.track_id { return true; }
            cursor_y = bottom;
            if cursor_y > vh { break; }
        }
        false
    }

    /// Live text binding for the active drag `Δ frames` readout.
    pub fn readout_text(&self) -> &LiveText {
        &self.readout_text
    }

    /// Live text binding for the current playhead timecode.
    pub fn playhead_text(&self) -> &LiveText {
        &self.playhead_text
    }

    pub(crate) fn prepare_build(&self, kit: &Kit, lane_viewport: [f32; 2], ruler_height: f32) {
        self.cached_theme.set(TimelineTheme::from_kit(kit));
        self.set_viewport_size(lane_viewport);
        if ruler_height.is_finite() && ruler_height > 0.0 {
            self.cached_ruler_height.set(ruler_height);
        }
        self.sync_live_shapes();
    }

    /// Rebuilds all cached GPU [`LiveShape`] layers from the current state and viewport.
    pub fn sync_live_shapes(&self) {
        self.sync_ruler_shape();
        self.sync_lanes_shape();
        self.sync_overlay_shape();
    }

    pub(super) fn sync_ruler_shape(&self) {
        let viewport = self.cached_viewport.get();
        self.record_shape_synced(SHAPE_RULER, 0, viewport);
        let [vw, _] = viewport;
        let rh = self.cached_ruler_height.get();
        let ticks = self.visible_ruler_ticks();
        let indices = self.borrow_indices_with(IDX_MARKERS);
        let input = RulerPaintInput {
            ticks: &ticks,
            markers: &self.markers,
            markers_by_frame: &indices.markers_by_frame,
            scroll_frame: self.scroll_frame,
            px_per_frame: self.px_per_frame,
            width: vw,
            height: rh,
            playhead: self.playhead,
            theme: self.cached_theme.get(),
        };
        self.ruler_shape.update(|buf| build_ruler_shape(buf, &input));
    }

    pub(super) fn sync_lanes_shape(&self) {
        let viewport = self.cached_viewport.get();
        self.record_shape_synced(SHAPE_LANES, 1, viewport);
        self.mutated_since_lanes_sync.set(false);
        let ticks = self.visible_ruler_ticks();
        let indices = self.borrow_indices_with(IDX_SPANS);
        let input = LanesPaintInput {
            tracks: &self.tracks,
            clips: &self.clips,
            indices: &indices,
            ticks: &ticks,
            selected_clips: &self.selected_clips,
            hovered_clip: self.hovered_clip.as_ref(),
            preview: self.phase.active_preview(),
            scroll_frame: self.scroll_frame,
            scroll_y: self.scroll_y,
            px_per_frame: self.px_per_frame,
            viewport,
            theme: self.cached_theme.get(),
        };
        self.lanes_shape.update(|buf| build_lanes_shape(buf, &input));
    }

    pub(super) fn sync_overlay_shape(&self) {
        let viewport = self.cached_viewport.get();
        self.record_shape_synced(SHAPE_OVERLAY, 2, viewport);
        let indices = self.borrow_indices_with(IDX_MARKERS);
        let input = OverlayPaintInput {
            markers: &self.markers,
            markers_by_frame: &indices.markers_by_frame,
            playhead: self.playhead,
            preview: self.phase.active_preview(),
            scroll_frame: self.scroll_frame,
            px_per_frame: self.px_per_frame,
            viewport,
            theme: self.cached_theme.get(),
        };
        self.overlay_shape.update(|buf| build_overlay_shape(buf, &input));
    }
}