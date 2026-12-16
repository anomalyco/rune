//! Application-owned [`MediaViewerState`]: aspect-locked layout, synchronized A/B camera and
//! playhead, normalized `[0.0, 1.0]` annotation store with undo/redo, and frame ghosting.

use std::cell::Cell;
use std::collections::VecDeque;

use rune::{Color, LiveShape, Shape};

use super::annotation::{sanitize_ghost_opacities, visible_annotations_for_frame};
use super::machine::MediaViewerPhase;
use super::math::{
    clamp_camera, compute_viewer_layout, media_to_screen, pan_camera_by, pane_at_point,
    screen_to_media, zoom_camera_at,
};
use super::paint::ViewerTheme;
use super::types::{
    AnnotationId, AnnotationStroke, AnnotationTool, AspectRatio, DEFAULT_ERASER_RADIUS,
    DEFAULT_MAX_ZOOM, DEFAULT_MIN_ZOOM, DEFAULT_STROKE_WIDTH, DEFAULT_TWO_UP_GAP,
    DEFAULT_WIPE_HIT_SLOP, DEFAULT_WIPE_POSITION, EraseMode, GhostConfig, GhostVisibility,
    MediaRect, MediaSlot, NormPoint, ViewerCamera, ViewerLayout, ViewerMode, WipeOrientation,
};
use crate::timeline::{Frame, FrameDelta};

const MAX_UNDO_HISTORY: usize = 128;

/// Application-owned controller for [`MediaViewer`](super::MediaViewer).
///
/// Holds the project [`AspectRatio`], [`ViewerMode`] (`Single`, `TwoUp`, `SplitWipe`), wipe
/// divider state, locked playhead [`Frame`] (with optional `secondary_frame_offset`), synchronized
/// [`ViewerCamera`], normalized `[0.0, 1.0]` annotations with undo/redo, [`GhostConfig`]
/// onion-skin settings, and GPU-bound [`LiveShape`] overlay layers.
pub struct MediaViewerState {
    pub(super) aspect: AspectRatio,
    pub(super) mode: ViewerMode,
    pub(super) wipe_position: f32,
    pub(super) wipe_orientation: WipeOrientation,
    pub(super) wipe_hit_slop: f32,
    pub(super) two_up_gap: f32,
    pub(super) playhead: Frame,
    pub(super) secondary_frame_offset: i64,
    pub(super) camera: ViewerCamera,
    pub(super) min_zoom: f32,
    pub(super) max_zoom: f32,
    pub(super) tool: AnnotationTool,
    pub(super) annotation_slot: MediaSlot,
    pub(super) brush_color: Color,
    pub(super) brush_width: f32,
    pub(super) brush_opacity: f32,
    pub(super) brush_hold_frames: u32,
    pub(super) eraser_radius: f32,
    pub(super) erase_mode: EraseMode,
    pub(super) ghost: GhostConfig,
    pub(super) annotations: Vec<AnnotationStroke>,
    pub(super) active_stroke: Option<AnnotationStroke>,
    pub(super) active_draw_origin: Option<NormPoint>,
    pub(super) eraser_preview: Option<(MediaSlot, NormPoint)>,
    pub(super) erase_snapshot: Option<Vec<AnnotationStroke>>,
    pub(super) undo_stack: VecDeque<Vec<AnnotationStroke>>,
    pub(super) redo_stack: Vec<Vec<AnnotationStroke>>,
    pub(super) next_annotation_id: u64,
    pub(super) phase: MediaViewerPhase,
    pub(super) wipe_hovered: bool,
    pub(super) overlay_primary: LiveShape,
    pub(super) overlay_secondary: LiveShape,
    pub(super) overlay_shared: LiveShape,
    pub(super) chrome_shape: LiveShape,
    pub(super) cached_theme: Cell<ViewerTheme>,
    pub(super) cached_viewport: Cell<[f32; 2]>,
}

impl Default for MediaViewerState {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for MediaViewerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MediaViewerState")
            .field("aspect", &self.aspect)
            .field("mode", &self.mode)
            .field("wipe_position", &self.wipe_position)
            .field("playhead", &self.playhead)
            .field("secondary_frame_offset", &self.secondary_frame_offset)
            .field("camera", &self.camera)
            .field("tool", &self.tool)
            .field("annotations", &self.annotations.len())
            .field("ghost", &self.ghost)
            .field("phase", &self.phase)
            .finish()
    }
}

impl MediaViewerState {
    /// Creates a viewer state locked to 16:9 in [`ViewerMode::Single`] at frame `0`.
    pub fn new() -> Self {
        let theme = ViewerTheme::default();
        Self {
            aspect: AspectRatio::HD_16_9,
            mode: ViewerMode::Single,
            wipe_position: DEFAULT_WIPE_POSITION,
            wipe_orientation: WipeOrientation::Vertical,
            wipe_hit_slop: DEFAULT_WIPE_HIT_SLOP,
            two_up_gap: DEFAULT_TWO_UP_GAP,
            playhead: 0,
            secondary_frame_offset: 0,
            camera: ViewerCamera::FIT,
            min_zoom: DEFAULT_MIN_ZOOM,
            max_zoom: DEFAULT_MAX_ZOOM,
            tool: AnnotationTool::Navigate,
            annotation_slot: MediaSlot::Shared,
            brush_color: theme.default_stroke,
            brush_width: DEFAULT_STROKE_WIDTH,
            brush_opacity: 1.0,
            brush_hold_frames: 0,
            eraser_radius: DEFAULT_ERASER_RADIUS,
            erase_mode: EraseMode::Segment,
            ghost: GhostConfig::default(),
            annotations: Vec::new(),
            active_stroke: None,
            active_draw_origin: None,
            eraser_preview: None,
            erase_snapshot: None,
            undo_stack: VecDeque::new(),
            redo_stack: Vec::new(),
            next_annotation_id: 1,
            phase: MediaViewerPhase::Idle,
            wipe_hovered: false,
            overlay_primary: LiveShape::new(Shape::new()),
            overlay_secondary: LiveShape::new(Shape::new()),
            overlay_shared: LiveShape::new(Shape::new()),
            chrome_shape: LiveShape::new(Shape::new()),
            cached_theme: Cell::new(theme),
            cached_viewport: Cell::new([960.0, 540.0]),
        }
    }

    // -------------------------------------------------------------------------
    // Builder-style initializers
    // -------------------------------------------------------------------------

    /// Sets the initial project [`AspectRatio`].
    pub fn with_aspect(mut self, aspect: AspectRatio) -> Self {
        self.set_aspect(aspect);
        self
    }

    /// Sets the initial [`ViewerMode`].
    pub fn with_mode(mut self, mode: ViewerMode) -> Self {
        self.set_mode(mode);
        self
    }

    /// Sets the initial [`AnnotationTool`].
    pub fn with_tool(mut self, tool: AnnotationTool) -> Self {
        self.set_tool(tool);
        self
    }

    /// Sets the initial [`GhostConfig`].
    pub fn with_ghost(mut self, ghost: GhostConfig) -> Self {
        self.set_ghost_config(ghost);
        self
    }

    // -------------------------------------------------------------------------
    // Aspect ratio, mode, wipe, and layout
    // -------------------------------------------------------------------------

    /// Active locked aspect ratio.
    pub fn aspect(&self) -> AspectRatio {
        self.aspect
    }

    /// Sets the aspect ratio locked by the viewer stage(s).
    pub fn set_aspect(&mut self, aspect: AspectRatio) {
        self.aspect = AspectRatio::new(aspect.width, aspect.height);
        self.sync_live_shapes();
    }

    /// Active viewer mode (`Single`, `TwoUp`, `SplitWipe`).
    pub fn mode(&self) -> ViewerMode {
        self.mode
    }

    /// Switches the viewer presentation mode while preserving camera, playhead, and annotations.
    pub fn set_mode(&mut self, mode: ViewerMode) {
        if self.mode != mode {
            self.settle_active_annotation_gesture();
            self.mode = mode;
            self.wipe_hovered = false;
            if (mode != ViewerMode::SplitWipe && self.phase.is_dragging_wipe())
                || (mode == ViewerMode::Single
                    && matches!(
                        self.phase,
                        MediaViewerPhase::Panning { slot: MediaSlot::Secondary, .. }
                    ))
            {
                self.phase = MediaViewerPhase::Idle;
            }
            self.sync_live_shapes();
        }
    }

    /// Normalized A/B wipe divider position in `[0.0, 1.0]`.
    pub fn wipe_position(&self) -> f32 {
        self.wipe_position
    }

    /// Sets the normalized A/B wipe position clamped to `[0.0, 1.0]`. Returns `true` if changed.
    pub fn set_wipe_position(&mut self, position: f32) -> bool {
        if !position.is_finite() {
            return false;
        }
        let next = position.clamp(0.0, 1.0);
        if (next - self.wipe_position).abs() <= f32::EPSILON {
            return false;
        }
        self.wipe_position = next;
        self.sync_live_shapes();
        true
    }

    /// Active A/B wipe divider orientation.
    pub fn wipe_orientation(&self) -> WipeOrientation {
        self.wipe_orientation
    }

    /// Sets the A/B wipe divider orientation (`Vertical` or `Horizontal`).
    pub fn set_wipe_orientation(&mut self, orientation: WipeOrientation) {
        if self.wipe_orientation != orientation {
            self.wipe_orientation = orientation;
            self.sync_live_shapes();
        }
    }

    /// Horizontal gap between panes in [`ViewerMode::TwoUp`].
    pub fn two_up_gap(&self) -> f32 {
        self.two_up_gap
    }

    /// Sets the horizontal gap in logical points between Two-Up panes.
    pub fn set_two_up_gap(&mut self, gap: f32) {
        if gap.is_finite() && gap >= 0.0 {
            self.two_up_gap = gap;
            self.sync_live_shapes();
        }
    }

    /// Updates the cached viewport dimensions `[width, height]` in logical points.
    pub fn set_viewport_size(&self, viewport: [f32; 2]) {
        let w = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
        let h = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
        self.cached_viewport.set([w, h]);
    }

    /// Resolves the current [`ViewerLayout`] for the cached viewport size.
    pub fn layout(&self) -> ViewerLayout {
        compute_viewer_layout(
            self.cached_viewport.get(),
            self.aspect,
            self.mode,
            self.camera,
            self.wipe_position,
            self.wipe_orientation,
            self.two_up_gap,
        )
    }

    // -------------------------------------------------------------------------
    // Locked playhead & secondary offset
    // -------------------------------------------------------------------------

    /// Current locked primary playhead frame.
    pub fn playhead(&self) -> Frame {
        self.playhead
    }

    /// Sets the locked playhead frame (`>= 0`). Both A and B panes track this playhead.
    pub fn set_playhead(&mut self, frame: Frame) {
        let clamped = frame.max(0);
        if self.playhead != clamped {
            self.settle_active_annotation_gesture();
            self.playhead = clamped;
            self.sync_live_shapes();
        }
    }

    /// Steps the locked playhead by `delta` frames, clamping at frame `0`.
    pub fn step_playhead(&mut self, delta: FrameDelta) -> Frame {
        let next = self.playhead.saturating_add(delta).max(0);
        self.set_playhead(next);
        next
    }

    /// Signed frame offset applied to the secondary (B) pane relative to [`Self::playhead`].
    ///
    /// Defaults to `0` (exact frame lock). Non-zero offsets support cut/trim review (e.g. comparing
    /// outgoing tail vs incoming head).
    pub fn secondary_frame_offset(&self) -> i64 {
        self.secondary_frame_offset
    }

    /// Sets the signed frame offset for the secondary (B) pane.
    pub fn set_secondary_frame_offset(&mut self, offset: i64) {
        if self.secondary_frame_offset != offset {
            self.settle_active_annotation_gesture();
            self.secondary_frame_offset = offset;
            self.sync_live_shapes();
        }
    }

    /// Resolved frame index displayed by the secondary (B) pane (`(playhead + offset).max(0)`).
    pub fn secondary_frame(&self) -> Frame {
        self.playhead.saturating_add(self.secondary_frame_offset).max(0)
    }

    // -------------------------------------------------------------------------
    // Synchronized camera & coordinate transforms
    // -------------------------------------------------------------------------

    /// Current synchronized [`ViewerCamera`].
    pub fn camera(&self) -> ViewerCamera {
        self.camera
    }

    /// Configures `[min_zoom, max_zoom]` limits (`min_zoom >= 1.0`).
    pub fn set_zoom_limits(&mut self, min_zoom: f32, max_zoom: f32) {
        if min_zoom.is_finite() && max_zoom.is_finite() && min_zoom >= 1.0 && max_zoom >= min_zoom {
            self.min_zoom = min_zoom;
            self.max_zoom = max_zoom;
            self.camera = clamp_camera(self.camera, self.min_zoom, self.max_zoom);
            self.sync_live_shapes();
        }
    }

    /// Sets camera zoom directly around the stage centre.
    pub fn set_zoom(&mut self, zoom: f32) -> bool {
        let next = clamp_camera(
            ViewerCamera { zoom, pan: self.camera.pan },
            self.min_zoom,
            self.max_zoom,
        );
        if next == self.camera {
            return false;
        }
        self.camera = next;
        self.sync_live_shapes();
        true
    }

    /// Multiplies current zoom by `factor`, anchoring the media coordinate under `screen_pt`.
    pub fn zoom_at(&mut self, factor: f32, screen_pt: [f32; 2]) -> bool {
        if !factor.is_finite() || factor <= 0.0 {
            return false;
        }
        let layout = self.layout();
        let stage = pane_at_point(screen_pt, &layout)
            .map(|p| p.stage)
            .unwrap_or(layout.primary.stage);
        let next = zoom_camera_at(
            self.camera,
            self.camera.zoom * factor,
            screen_pt,
            stage,
            self.min_zoom,
            self.max_zoom,
        );
        if next == self.camera {
            return false;
        }
        self.camera = next;
        self.sync_live_shapes();
        true
    }

    /// Pans the synchronized camera by `delta_px` logical points on `slot`'s stage.
    pub fn pan_by(&mut self, delta_px: [f32; 2], slot: MediaSlot) -> bool {
        let layout = self.layout();
        let stage = self.stage_for_slot(&layout, slot);
        let next = pan_camera_by(self.camera, delta_px, stage, self.min_zoom, self.max_zoom);
        if next == self.camera {
            return false;
        }
        self.camera = next;
        self.sync_live_shapes();
        true
    }

    /// Resets the camera back to fitted view (`zoom = 1.0`, centred).
    pub fn reset_camera(&mut self) -> bool {
        if self.camera == ViewerCamera::FIT {
            return false;
        }
        self.camera = ViewerCamera::FIT;
        self.sync_live_shapes();
        true
    }

    /// Maps a viewer-local screen point into `(MediaSlot, [u, v])` normalized media coordinates
    /// using the pane under `screen_pt`.
    pub fn screen_to_media(&self, screen_pt: [f32; 2]) -> Option<(MediaSlot, [f32; 2])> {
        let layout = self.layout();
        let pane = pane_at_point(screen_pt, &layout)?;
        Some((pane.slot, screen_to_media(screen_pt, pane.stage, self.camera)))
    }

    /// Maps a normalized media point `[u, v]` into viewer-local screen coordinates on `slot`.
    pub fn media_to_screen(&self, slot: MediaSlot, media_pt: [f32; 2]) -> [f32; 2] {
        let layout = self.layout();
        let stage = self.stage_for_slot(&layout, slot);
        media_to_screen(media_pt, stage, self.camera)
    }

    pub(super) fn stage_for_slot(&self, layout: &ViewerLayout, slot: MediaSlot) -> MediaRect {
        match slot {
            MediaSlot::Secondary => layout.secondary.map(|p| p.stage).unwrap_or(layout.primary.stage),
            MediaSlot::Primary | MediaSlot::Shared => layout.primary.stage,
        }
    }

    // -------------------------------------------------------------------------
    // Tools, brush settings, ghosting, and annotations
    // -------------------------------------------------------------------------

    /// Active pointer tool.
    pub fn tool(&self) -> AnnotationTool {
        self.tool
    }

    /// Sets the active pointer tool (`Navigate`, `Pen`, `Eraser`, `Line`, `Arrow`, `Rect`, `Ellipse`).
    pub fn set_tool(&mut self, tool: AnnotationTool) {
        self.settle_active_annotation_gesture();
        self.tool = tool;
        if tool != AnnotationTool::Eraser {
            self.eraser_preview = None;
        }
        self.sync_live_shapes();
    }

    /// Target [`MediaSlot`] assigned to newly drawn annotations (default [`MediaSlot::Shared`]).
    pub fn annotation_slot(&self) -> MediaSlot {
        self.annotation_slot
    }

    /// Sets the target [`MediaSlot`] for newly authored annotations.
    pub fn set_annotation_slot(&mut self, slot: MediaSlot) {
        self.annotation_slot = slot;
    }

    /// Active brush stroke colour.
    pub fn brush_color(&self) -> Color {
        self.brush_color
    }

    /// Sets the brush colour for new annotations.
    pub fn set_brush_color(&mut self, color: Color) {
        self.brush_color = color;
    }

    /// Active normalized brush stroke width (fraction of source media height).
    pub fn brush_width(&self) -> f32 {
        self.brush_width
    }

    /// Sets the normalized brush stroke width (clamped to `[0.0005, 0.25]`).
    pub fn set_brush_width(&mut self, norm_width: f32) {
        if norm_width.is_finite() {
            self.brush_width = norm_width.clamp(0.0005, 0.25);
        }
    }

    /// Sets the base opacity for newly drawn annotations in `[0.0, 1.0]`.
    pub fn set_brush_opacity(&mut self, opacity: f32) {
        if opacity.is_finite() {
            self.brush_opacity = opacity.clamp(0.0, 1.0);
        }
    }

    /// Sets the default per-stroke hold frames applied to newly drawn annotations.
    pub fn set_brush_hold_frames(&mut self, hold_frames: u32) {
        self.brush_hold_frames = hold_frames;
    }

    /// Active normalized eraser radius (fraction of media height).
    pub fn eraser_radius(&self) -> f32 {
        self.eraser_radius
    }

    /// Sets the normalized eraser radius (clamped to `[0.002, 0.25]`).
    pub fn set_eraser_radius(&mut self, radius: f32) {
        if radius.is_finite() {
            self.eraser_radius = radius.clamp(0.002, 0.25);
        }
    }

    /// Active eraser behaviour (`Segment` or `WholeStroke`).
    pub fn erase_mode(&self) -> EraseMode {
        self.erase_mode
    }

    /// Sets how the eraser removes ink (`Segment` or `WholeStroke`).
    pub fn set_erase_mode(&mut self, mode: EraseMode) {
        self.erase_mode = mode;
    }

    /// Active frame-ghosting (onion-skin / hold) configuration.
    pub fn ghost_config(&self) -> GhostConfig {
        self.ghost
    }

    /// Replaces the frame-ghosting configuration.
    pub fn set_ghost_config(&mut self, mut config: GhostConfig) {
        let (max_o, min_o) = sanitize_ghost_opacities(config.max_opacity, config.min_opacity);
        config.max_opacity = max_o;
        config.min_opacity = min_o;
        self.ghost = config;
        self.sync_live_shapes();
    }

    /// Enables or disables `±N` frame ghosting.
    pub fn set_ghost_enabled(&mut self, enabled: bool) {
        if self.ghost.enabled != enabled {
            self.ghost.enabled = enabled;
            self.sync_live_shapes();
        }
    }

    /// Sets the before/after onion-skin frame counts.
    pub fn set_ghost_range(&mut self, before: u32, after: u32) {
        self.ghost.frames_before = before;
        self.ghost.frames_after = after;
        self.sync_live_shapes();
    }

    /// All committed normalized annotations across all frames.
    pub fn annotations(&self) -> &[AnnotationStroke] {
        &self.annotations
    }

    /// Allocates the next unique [`AnnotationId`].
    pub fn allocate_annotation_id(&mut self) -> AnnotationId {
        let id = AnnotationId(self.next_annotation_id);
        self.next_annotation_id = self.next_annotation_id.saturating_add(1);
        id
    }

    /// Commits a normalized [`AnnotationStroke`] onto the annotation stack (recording undo state).
    pub fn add_annotation(&mut self, stroke: AnnotationStroke) {
        self.settle_active_annotation_gesture();
        self.push_undo_snapshot();
        if stroke.id.0 >= self.next_annotation_id {
            self.next_annotation_id = stroke.id.0.saturating_add(1);
        }
        self.annotations.push(stroke);
        self.sync_live_shapes();
    }

    /// Returns all committed annotations authored directly on `frame`.
    pub fn annotations_on_frame(&self, frame: Frame) -> Vec<&AnnotationStroke> {
        self.annotations.iter().filter(|a| a.frame == frame).collect()
    }

    /// Returns all annotations visible on [`Self::playhead`] (active, held, and `±N` ghosts) in
    /// paint order.
    pub fn visible_annotations(&self) -> Vec<(&AnnotationStroke, GhostVisibility)> {
        visible_annotations_for_frame(&self.annotations, self.playhead, &self.ghost)
    }

    /// Removes all annotations authored on `frame`. Returns `true` if any were removed.
    pub fn clear_frame_annotations(&mut self, frame: Frame) -> bool {
        let had_gesture = self.phase.is_drawing() || self.phase.is_erasing();
        self.settle_active_annotation_gesture();
        if !self.annotations.iter().any(|a| a.frame == frame) {
            if had_gesture {
                self.sync_live_shapes();
            }
            return false;
        }
        self.push_undo_snapshot();
        self.annotations.retain(|a| a.frame != frame);
        self.sync_live_shapes();
        true
    }

    /// Removes all annotations across all frames. Returns `true` if any were removed.
    pub fn clear_all_annotations(&mut self) -> bool {
        let had_gesture = self.phase.is_drawing() || self.phase.is_erasing();
        self.settle_active_annotation_gesture();
        if self.annotations.is_empty() {
            if had_gesture {
                self.sync_live_shapes();
            }
            return false;
        }
        self.push_undo_snapshot();
        self.annotations.clear();
        self.sync_live_shapes();
        true
    }

    /// True if an annotation edit can be undone.
    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    /// True if an undone annotation edit can be redone.
    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    /// Undoes the previous annotation edit. Returns `true` if state changed.
    pub fn undo(&mut self) -> bool {
        let had_gesture = self.phase.is_drawing() || self.phase.is_erasing();
        self.settle_active_annotation_gesture();
        let Some(prev) = self.undo_stack.pop_back() else {
            if had_gesture {
                self.sync_live_shapes();
            }
            return false;
        };
        self.redo_stack.push(std::mem::replace(&mut self.annotations, prev));
        self.sync_live_shapes();
        true
    }

    /// Redoes the most recently undone annotation edit. Returns `true` if state changed.
    pub fn redo(&mut self) -> bool {
        let had_gesture = self.phase.is_drawing() || self.phase.is_erasing();
        self.settle_active_annotation_gesture();
        let Some(next) = self.redo_stack.pop() else {
            if had_gesture {
                self.sync_live_shapes();
            }
            return false;
        };
        self.undo_stack.push_back(std::mem::replace(&mut self.annotations, next));
        self.sync_live_shapes();
        true
    }

    /// Clears any active drawing or erasing gesture before a state mutation changes its context.
    /// Returns `true` when an erasing gesture had removed ink and its undo snapshot was pushed.
    pub(crate) fn settle_active_annotation_gesture(&mut self) -> bool {
        match self.phase {
            MediaViewerPhase::Drawing { .. } => {
                self.phase = MediaViewerPhase::Idle;
                self.active_draw_origin = None;
                self.active_stroke = None;
                false
            }
            MediaViewerPhase::Erasing { erased_any, .. } => {
                self.phase = MediaViewerPhase::Idle;
                self.eraser_preview = None;
                if let Some(snap) = self.erase_snapshot.take()
                    && erased_any
                {
                    self.push_undo_snapshot_value(snap);
                    true
                } else {
                    false
                }
            }
            MediaViewerPhase::Idle
            | MediaViewerPhase::Panning { .. }
            | MediaViewerPhase::DraggingWipe { .. } => false,
        }
    }

    pub(super) fn push_undo_snapshot(&mut self) {
        self.push_undo_snapshot_value(self.annotations.clone());
    }

    pub(super) fn push_undo_snapshot_value(&mut self, snapshot: Vec<AnnotationStroke>) {
        if self.undo_stack.len() >= MAX_UNDO_HISTORY {
            self.undo_stack.pop_front();
        }
        self.undo_stack.push_back(snapshot);
        self.redo_stack.clear();
    }
}