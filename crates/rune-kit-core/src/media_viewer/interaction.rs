//! Pointer gesture handling, wheel/magnify zoom, wipe-handle dragging, freehand/shape drawing,
//! vector erasing, and GPU [`LiveShape`] layer synchronization on [`MediaViewerState`].

use rune::{Drag, LiveShape, MagnifyEvent, Phase, Tx, WheelEvent};

use super::annotation::erase_annotations_along_segment;
use super::machine::{
    MediaViewerEffect, MediaViewerEvent, MediaViewerPhase, step_media_viewer_phase,
};
use super::math::{
    clamp_camera, hit_test_wipe_handle, media_to_screen, pan_camera_by, pane_at_point,
    screen_to_media_clamped, screen_to_wipe_position,
};
use super::paint::{
    AnnotationPaintInput, ChromePaintInput, OverlaySlotFilter, ViewerTheme,
    build_annotation_shape, build_chrome_shape,
};
use super::state::MediaViewerState;
use super::types::{
    AnnotationKind, AnnotationStroke, AnnotationTool, MediaRect, MediaSlot, NormPoint,
    ViewerCamera, ViewerMode, WipeOrientation,
};
use crate::Kit;
use crate::zoom_pan::{magnify_zoom_factor, wheel_zoom_factor};

/// Outcome of a drag step on [`MediaViewerState`], telling the view which callbacks to emit.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct DragOutcomeFlags {
    pub wipe_changed: bool,
    pub annotations_changed: bool,
}

impl MediaViewerState {
    /// Active interaction phase.
    pub fn phase(&self) -> &MediaViewerPhase {
        &self.phase
    }

    /// True while the pointer hovers the A/B wipe divider handle.
    pub fn wipe_hovered(&self) -> bool {
        self.wipe_hovered
    }

    pub(crate) fn overlay_primary(&self) -> &LiveShape {
        &self.overlay_primary
    }

    pub(crate) fn overlay_secondary(&self) -> &LiveShape {
        &self.overlay_secondary
    }

    pub(crate) fn overlay_shared(&self) -> &LiveShape {
        &self.overlay_shared
    }

    pub(crate) fn chrome_shape(&self) -> &LiveShape {
        &self.chrome_shape
    }

    pub(crate) fn prepare_build(&self, kit: &Kit, viewport: [f32; 2]) {
        self.cached_theme.set(ViewerTheme::from_kit(kit));
        self.set_viewport_size(viewport);
        self.sync_live_shapes();
    }

    /// Rebuilds all GPU [`LiveShape`] overlay and chrome layers from current state.
    pub fn sync_live_shapes(&self) {
        let layout = self.layout();
        let theme = self.cached_theme.get();

        let primary_stage = [layout.primary.stage.width, layout.primary.stage.height];
        let secondary_stage = layout
            .secondary
            .map(|p| [p.stage.width, p.stage.height])
            .unwrap_or([0.0, 0.0]);

        let (filter_primary, filter_secondary, paint_shared) = match self.mode {
            ViewerMode::Single => (OverlaySlotFilter::PrimaryAndShared, None, false),
            ViewerMode::TwoUp => (
                OverlaySlotFilter::PrimaryAndShared,
                Some(OverlaySlotFilter::SecondaryAndShared),
                false,
            ),
            ViewerMode::SplitWipe => (
                OverlaySlotFilter::PrimaryOnly,
                Some(OverlaySlotFilter::SecondaryOnly),
                true,
            ),
        };

        let eraser_for = |slot: MediaSlot| -> Option<(NormPoint, f32)> {
            let (ep_slot, pt) = self.eraser_preview?;
            if ep_slot == slot || ep_slot == MediaSlot::Shared || slot == MediaSlot::Shared {
                Some((pt, self.eraser_radius))
            } else {
                None
            }
        };

        let primary_in = AnnotationPaintInput {
            annotations: &self.annotations,
            active_stroke: self.active_stroke.as_ref(),
            current_frame: self.playhead,
            ghost: &self.ghost,
            stage_size: primary_stage,
            camera: self.camera,
            filter: filter_primary,
            eraser_preview: if self.mode == ViewerMode::SplitWipe {
                None
            } else {
                eraser_for(MediaSlot::Primary)
            },
            theme,
        };
        self.overlay_primary.update(|buf| build_annotation_shape(buf, &primary_in));

        if let Some(sec_filter) = filter_secondary {
            let sec_in = AnnotationPaintInput {
                annotations: &self.annotations,
                active_stroke: self.active_stroke.as_ref(),
                current_frame: if self.mode == ViewerMode::TwoUp {
                    self.secondary_frame()
                } else {
                    self.playhead
                },
                ghost: &self.ghost,
                stage_size: secondary_stage,
                camera: self.camera,
                filter: sec_filter,
                eraser_preview: if self.mode == ViewerMode::TwoUp {
                    eraser_for(MediaSlot::Secondary)
                } else {
                    None
                },
                theme,
            };
            self.overlay_secondary.update(|buf| build_annotation_shape(buf, &sec_in));
        } else {
            self.overlay_secondary.update(|mut buf| {
                buf.clear();
                buf
            });
        }

        if paint_shared {
            let shared_in = AnnotationPaintInput {
                annotations: &self.annotations,
                active_stroke: self.active_stroke.as_ref(),
                current_frame: self.playhead,
                ghost: &self.ghost,
                stage_size: primary_stage,
                camera: self.camera,
                filter: OverlaySlotFilter::SharedOnly,
                eraser_preview: eraser_for(MediaSlot::Shared),
                theme,
            };
            self.overlay_shared.update(|buf| build_annotation_shape(buf, &shared_in));
        } else {
            self.overlay_shared.update(|mut buf| {
                buf.clear();
                buf
            });
        }

        let chrome_in = ChromePaintInput {
            layout: &layout,
            wipe_orientation: self.wipe_orientation,
            wipe_hovered: self.wipe_hovered,
            wipe_dragging: self.phase.is_dragging_wipe(),
            theme,
        };
        self.chrome_shape.update(|buf| build_chrome_shape(buf, &chrome_in));
    }

    pub(crate) fn update_hover(&mut self, x: f32, y: f32) -> bool {
        let layout = self.layout();
        let next_wipe = hit_test_wipe_handle([x, y], &layout, self.wipe_hit_slop);
        let mut changed = next_wipe != self.wipe_hovered;
        self.wipe_hovered = next_wipe;

        let next_eraser = if self.tool == AnnotationTool::Eraser && !next_wipe {
            pane_at_point([x, y], &layout).map(|pane| {
                let pt = screen_to_media_clamped([x, y], pane.stage, self.camera, 1.0);
                (pane.slot, pt)
            })
        } else {
            None
        };
        if next_eraser != self.eraser_preview {
            self.eraser_preview = next_eraser;
            changed = true;
        }
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    pub(crate) fn clear_hover(&mut self) -> bool {
        let changed = self.wipe_hovered || self.eraser_preview.is_some();
        self.wipe_hovered = false;
        self.eraser_preview = None;
        if changed {
            self.sync_live_shapes();
        }
        changed
    }

    pub(crate) fn handle_wheel(&mut self, ev: WheelEvent, tx: &mut Tx) -> bool {
        let pinch = (ev.mods.ctrl || ev.mods.cmd) && !ev.mods.alt;
        if pinch {
            let factor = wheel_zoom_factor(-ev.dy);
            if self.zoom_at(factor, [ev.x, ev.y]) {
                tx.instant();
            }
            return true;
        }
        if self.camera.zoom > 1.0 {
            let layout = self.layout();
            let slot = pane_at_point([ev.x, ev.y], &layout)
                .map(|p| p.slot)
                .unwrap_or(MediaSlot::Primary);
            if self.pan_by([ev.dx, ev.dy], slot) {
                tx.instant();
            }
            return true;
        }
        false
    }

    pub(crate) fn handle_magnify(&mut self, ev: MagnifyEvent, tx: &mut Tx) -> bool {
        let factor = magnify_zoom_factor(ev.delta);
        if self.zoom_at(factor, [ev.x, ev.y]) {
            tx.instant();
        }
        true
    }

    /// Cancels any active drag, stroke, or erase gesture cleanly. Returns `true` if one was active.
    pub fn cancel_interaction(&mut self, tx: &mut Tx) -> bool {
        if matches!(self.phase, MediaViewerPhase::Idle) {
            return false;
        }
        let _outcome = self.run_phase_event(MediaViewerEvent::CancelInteraction, tx);
        true
    }

    pub(crate) fn handle_drag(
        &mut self,
        d: &mut Drag,
        read_only: bool,
        viewer_key: &str,
        tx: &mut Tx,
    ) -> DragOutcomeFlags {
        let layout = self.layout();
        match d.phase {
            Phase::Down => {
                tx.focus(viewer_key.to_string(), false);
                if hit_test_wipe_handle([d.start_x, d.start_y], &layout, self.wipe_hit_slop) {
                    return self.run_phase_event(
                        MediaViewerEvent::WipeDown { start_position: self.wipe_position },
                        tx,
                    );
                }

                let Some(pane) = pane_at_point([d.start_x, d.start_y], &layout).copied() else {
                    return DragOutcomeFlags::default();
                };

                let force_pan = read_only
                    || self.tool == AnnotationTool::Navigate
                    || d.press_mods().alt;

                if force_pan {
                    if d.clicks == 2 {
                        if self.camera.zoom > 1.05 {
                            if self.reset_camera() {
                                tx.instant();
                            }
                        } else if self.zoom_at(2.0, [d.start_x, d.start_y]) {
                            tx.instant();
                        }
                        return DragOutcomeFlags::default();
                    }
                    return self.run_phase_event(
                        MediaViewerEvent::PanDown {
                            anchor_px: [d.start_x, d.start_y],
                            start_pan: self.camera.pan,
                            slot: pane.slot,
                        },
                        tx,
                    );
                }

                let pressure = d.metrics().and_then(|m| m.pressure).unwrap_or(1.0);
                let norm =
                    screen_to_media_clamped([d.start_x, d.start_y], pane.stage, self.camera, pressure);

                if self.tool == AnnotationTool::Eraser {
                    self.erase_snapshot = Some(self.annotations.clone());
                    self.eraser_preview = Some((pane.slot, norm));
                    return self.run_phase_event(
                        MediaViewerEvent::EraseDown { slot: pane.slot, at: norm },
                        tx,
                    );
                }

                let id = self.allocate_annotation_id();
                let kind = match self.tool {
                    AnnotationTool::Pen => AnnotationKind::Freehand(vec![norm]),
                    AnnotationTool::Line => AnnotationKind::Line { start: norm, end: norm },
                    AnnotationTool::Arrow => AnnotationKind::Arrow { start: norm, end: norm },
                    AnnotationTool::Rect => AnnotationKind::Rect { min: norm, max: norm },
                    AnnotationTool::Ellipse => {
                        AnnotationKind::Ellipse { center: norm, radius: [0.0, 0.0] }
                    }
                    AnnotationTool::Navigate | AnnotationTool::Eraser => {
                        return DragOutcomeFlags::default();
                    }
                };
                let target_frame =
                    if self.mode == ViewerMode::TwoUp && pane.slot == MediaSlot::Secondary {
                        self.secondary_frame()
                    } else {
                        self.playhead
                    };
                self.active_draw_origin = Some(norm);
                self.active_stroke = Some(
                    AnnotationStroke::new(
                        id,
                        target_frame,
                        kind,
                        self.brush_color,
                        self.brush_width,
                    )
                    .slot(self.annotation_slot)
                    .opacity(self.brush_opacity)
                    .hold_frames(self.brush_hold_frames),
                );
                let flags = self.run_phase_event(
                    MediaViewerEvent::DrawDown { slot: pane.slot, stroke_id: id },
                    tx,
                );
                self.sync_live_shapes();
                tx.live_only();
                flags
            }
            Phase::Move => match self.phase {
                MediaViewerPhase::DraggingWipe { .. } => {
                    let pos = screen_to_wipe_position(
                        [d.x, d.y],
                        layout.primary.stage,
                        self.wipe_orientation,
                    );
                    self.run_phase_event(MediaViewerEvent::WipeMove { position: pos }, tx)
                }
                MediaViewerPhase::Panning { .. } => self.run_phase_event(
                    MediaViewerEvent::PanMove { current_px: [d.x, d.y] },
                    tx,
                ),
                MediaViewerPhase::Drawing { slot, .. } => {
                    let stage = self.stage_for_slot(&layout, slot);
                    let pressure = d.metrics().and_then(|m| m.pressure).unwrap_or(1.0);
                    let pt = screen_to_media_clamped([d.x, d.y], stage, self.camera, pressure);
                    self.extend_active_stroke(pt);
                    let flags = self.run_phase_event(MediaViewerEvent::DrawMove, tx);
                    self.sync_live_shapes();
                    tx.live_only();
                    flags
                }
                MediaViewerPhase::Erasing { slot: prev_slot, last_media, .. } => {
                    let mut cur_slot = prev_slot;
                    if layout.mode == ViewerMode::SplitWipe {
                        let stage = layout.primary.stage;
                        let probe = if !stage.is_empty() && d.x.is_finite() && d.y.is_finite() {
                            [
                                d.x.clamp(stage.x, stage.right()),
                                d.y.clamp(stage.y, stage.bottom()),
                            ]
                        } else {
                            [d.x, d.y]
                        };
                        if let Some(pane) = pane_at_point(probe, &layout) {
                            cur_slot = pane.slot;
                        }
                    }
                    let stage = self.stage_for_slot(&layout, cur_slot);
                    let pt = screen_to_media_clamped([d.x, d.y], stage, self.camera, 1.0);
                    self.eraser_preview = Some((cur_slot, pt));
                    if layout.mode == ViewerMode::SplitWipe && cur_slot != prev_slot {
                        let prev_screen = media_to_screen(last_media.xy(), stage, self.camera);
                        let cur_screen = media_to_screen(pt.xy(), stage, self.camera);
                        let mid_screen = split_wipe_crossing(
                            prev_screen,
                            cur_screen,
                            layout.primary.clip,
                            self.wipe_orientation,
                        );
                        let mid_media =
                            screen_to_media_clamped(mid_screen, stage, self.camera, 1.0);
                        let first =
                            self.run_phase_event(MediaViewerEvent::EraseMove { at: mid_media }, tx);
                        if let MediaViewerPhase::Erasing { slot, .. } = &mut self.phase {
                            *slot = cur_slot;
                        }
                        let second =
                            self.run_phase_event(MediaViewerEvent::EraseMove { at: pt }, tx);
                        DragOutcomeFlags {
                            wipe_changed: first.wipe_changed || second.wipe_changed,
                            annotations_changed: first.annotations_changed
                                || second.annotations_changed,
                        }
                    } else {
                        self.run_phase_event(MediaViewerEvent::EraseMove { at: pt }, tx)
                    }
                }
                MediaViewerPhase::Idle => DragOutcomeFlags::default(),
            },
            Phase::Up if d.cancelled() => {
                let ev = match self.phase {
                    MediaViewerPhase::DraggingWipe { .. } => MediaViewerEvent::WipeCancel,
                    MediaViewerPhase::Panning { .. } => MediaViewerEvent::PanCancel,
                    MediaViewerPhase::Drawing { .. } => MediaViewerEvent::DrawCancel,
                    MediaViewerPhase::Erasing { .. } => MediaViewerEvent::EraseCancel,
                    MediaViewerPhase::Idle => return DragOutcomeFlags::default(),
                };
                self.run_phase_event(ev, tx)
            }
            Phase::Up => {
                let ev = match self.phase {
                    MediaViewerPhase::DraggingWipe { .. } => MediaViewerEvent::WipeUp,
                    MediaViewerPhase::Panning { .. } => MediaViewerEvent::PanUp,
                    MediaViewerPhase::Drawing { .. } => MediaViewerEvent::DrawUp,
                    MediaViewerPhase::Erasing { .. } => MediaViewerEvent::EraseUp,
                    MediaViewerPhase::Idle => return DragOutcomeFlags::default(),
                };
                self.run_phase_event(ev, tx)
            }
        }
    }

    fn extend_active_stroke(&mut self, pt: NormPoint) {
        let Some(stroke) = self.active_stroke.as_mut() else {
            return;
        };
        let origin = self.active_draw_origin.unwrap_or(pt);
        match &mut stroke.kind {
            AnnotationKind::Freehand(points) => {
                let should_push = points
                    .last()
                    .map(|last| (last.x - pt.x).hypot(last.y - pt.y) >= 0.0008)
                    .unwrap_or(true);
                if should_push {
                    points.push(pt);
                }
            }
            AnnotationKind::Line { end, .. } | AnnotationKind::Arrow { end, .. } => {
                *end = pt;
            }
            AnnotationKind::Rect { min, max } => {
                *min = NormPoint::new(origin.x.min(pt.x), origin.y.min(pt.y));
                *max = NormPoint::new(origin.x.max(pt.x), origin.y.max(pt.y));
            }
            AnnotationKind::Ellipse { center, radius } => {
                let cx = 0.5 * (origin.x + pt.x);
                let cy = 0.5 * (origin.y + pt.y);
                *center = NormPoint::new(cx, cy);
                *radius = [0.5 * (pt.x - origin.x).abs(), 0.5 * (pt.y - origin.y).abs()];
            }
        }
    }

    fn run_phase_event(&mut self, event: MediaViewerEvent, tx: &mut Tx) -> DragOutcomeFlags {
        let mut flags = DragOutcomeFlags::default();
        let effects = step_media_viewer_phase(&mut self.phase, event);
        for effect in effects {
            match effect {
                MediaViewerEffect::SetWipePosition { position } => {
                    if self.set_wipe_position(position) {
                        flags.wipe_changed = true;
                        tx.instant();
                    }
                }
                MediaViewerEffect::RestoreWipePosition { position } => {
                    if self.set_wipe_position(position) {
                        flags.wipe_changed = true;
                        tx.instant();
                    }
                }
                MediaViewerEffect::PanFromStart { start_pan, delta_px, slot } => {
                    let layout = self.layout();
                    let stage = self.stage_for_slot(&layout, slot);
                    let base = ViewerCamera { zoom: self.camera.zoom, pan: start_pan };
                    let next = pan_camera_by(base, delta_px, stage, self.min_zoom, self.max_zoom);
                    if next != self.camera {
                        self.camera = next;
                        self.sync_live_shapes();
                        tx.instant();
                    }
                }
                MediaViewerEffect::RestorePan { pan } => {
                    let next = clamp_camera(
                        ViewerCamera { zoom: self.camera.zoom, pan },
                        self.min_zoom,
                        self.max_zoom,
                    );
                    if next != self.camera {
                        self.camera = next;
                        self.sync_live_shapes();
                        tx.instant();
                    }
                }
                MediaViewerEffect::CommitStroke => {
                    self.active_draw_origin = None;
                    if let Some(stroke) = self.active_stroke.take() {
                        self.push_undo_snapshot();
                        self.annotations.push(stroke);
                        self.sync_live_shapes();
                        tx.live_only();
                        flags.annotations_changed = true;
                    }
                }
                MediaViewerEffect::CancelStroke => {
                    self.active_draw_origin = None;
                    self.active_stroke = None;
                    self.sync_live_shapes();
                    tx.live_only();
                }
                MediaViewerEffect::EraseSegment { slot, from, to } => {
                    let target_frame =
                        if self.mode == ViewerMode::TwoUp && slot == MediaSlot::Secondary {
                            self.secondary_frame()
                        } else {
                            self.playhead
                        };
                    let hit = erase_annotations_along_segment(
                        &mut self.annotations,
                        target_frame,
                        slot,
                        from.xy(),
                        to.xy(),
                        self.eraser_radius,
                        self.aspect,
                        self.erase_mode,
                        &mut self.next_annotation_id,
                    );
                    if hit
                        && let MediaViewerPhase::Erasing { erased_any, .. } = &mut self.phase
                    {
                        *erased_any = true;
                    }
                    self.sync_live_shapes();
                    tx.live_only();
                }
                MediaViewerEffect::FinishErase { erased_any } => {
                    self.eraser_preview = None;
                    if let Some(snap) = self.erase_snapshot.take()
                        && erased_any
                    {
                        self.push_undo_snapshot_value(snap);
                        flags.annotations_changed = true;
                    }
                    self.sync_live_shapes();
                    tx.live_only();
                }
                MediaViewerEffect::CancelErase => {
                    self.eraser_preview = None;
                    if let Some(snap) = self.erase_snapshot.take() {
                        self.annotations = snap;
                    }
                    self.sync_live_shapes();
                    tx.live_only();
                }
            }
        }
        flags
    }
}

fn split_wipe_crossing(
    prev: [f32; 2],
    cur: [f32; 2],
    primary_clip: MediaRect,
    orientation: WipeOrientation,
) -> [f32; 2] {
    let (prev_axis, cur_axis, split) = match orientation {
        WipeOrientation::Vertical => {
            (f64::from(prev[0]), f64::from(cur[0]), f64::from(primary_clip.right()))
        }
        WipeOrientation::Horizontal => {
            (f64::from(prev[1]), f64::from(cur[1]), f64::from(primary_clip.bottom()))
        }
    };
    let denom = cur_axis - prev_axis;
    let t = if denom.abs() > f64::EPSILON {
        let raw = (split - prev_axis) / denom;
        if raw.is_finite() { raw.clamp(0.0, 1.0) } else { 0.5 }
    } else {
        0.5
    };
    let px = f64::from(prev[0]);
    let py = f64::from(prev[1]);
    let cx = f64::from(cur[0]);
    let cy = f64::from(cur[1]);
    [(px + (cx - px) * t) as f32, (py + (cy - py) * t) as f32]
}