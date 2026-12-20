//! Interactive [`MediaViewer`] Rune component rendering an aspect-locked Single, Two-Up, or
//! A/B Split/Wipe media stage with normalized `[0.0, 1.0]` GPU vector annotations and frame
//! ghosting overlays.

use std::rc::Rc;

use rune::{Cursor, Drag, El, KeyEvent, LiveRegion, Tx, canvas_live, el, text};

use super::machine::{MediaViewerKeyAction, MediaViewerPhase, decode_media_viewer_key};
use super::state::MediaViewerState;
use super::types::{
    AnnotationTool, GhostFrameLayer, PaneLayout, ViewerMode, WipeOrientation,
};
use crate::Kit;
use crate::timeline::Frame;
use crate::zoom_pan::{ZOOM_STEP, ZoomPanKeyAction};

type StateLens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut MediaViewerState>;
type PlayheadCallback<S> = Rc<dyn Fn(&mut S, Frame, &mut Tx)>;
type ModeCallback<S> = Rc<dyn Fn(&mut S, ViewerMode, &mut Tx)>;
type WipeCallback<S> = Rc<dyn Fn(&mut S, f32, &mut Tx)>;
type AnnotationCallback<S> = Rc<dyn Fn(&mut S, &mut Tx)>;

/// Aspect-locked multi-mode media review viewer backed by [`MediaViewerState`].
///
/// Renders [`ViewerMode::Single`], side-by-side [`ViewerMode::TwoUp`], and A/B
/// [`ViewerMode::SplitWipe`] views with letterbox/pillarbox matte framing, synchronized camera
/// zoom/pan, normalized `[0.0, 1.0]` GPU-painted vector annotations, and `±N` frame ghosting.
///
/// ```
/// # use rune::el;
/// # use rune_kit_core::{AspectRatio, Kit, MediaViewer, MediaViewerState, ViewerMode};
/// # struct App { viewer: MediaViewerState }
/// # let app = App { viewer: MediaViewerState::new().with_aspect(AspectRatio::HD_16_9).with_mode(ViewerMode::SplitWipe) };
/// # let kit = Kit::neutral(true);
/// # let _el =
/// MediaViewer::new(|s: &mut App| &mut s.viewer, el())
///     .secondary(el())
///     .label("Shot review viewer")
///     .build(&app.viewer, [960.0, 540.0], &kit)
/// # ;
/// ```
pub struct MediaViewer<S> {
    lens: StateLens<S>,
    primary: El,
    secondary: Option<El>,
    ghost_frames: Vec<GhostFrameLayer>,
    key: String,
    label: Option<String>,
    primary_badge: Option<String>,
    secondary_badge: Option<String>,
    show_badges: bool,
    read_only: bool,
    on_playhead: Option<PlayheadCallback<S>>,
    on_mode_change: Option<ModeCallback<S>>,
    on_wipe_change: Option<WipeCallback<S>>,
    on_annotation_change: Option<AnnotationCallback<S>>,
}

struct SharedCtx<S: 'static> {
    key: String,
    lens: StateLens<S>,
    read_only: bool,
    on_playhead: Option<PlayheadCallback<S>>,
    on_mode_change: Option<ModeCallback<S>>,
    on_wipe_change: Option<WipeCallback<S>>,
    on_annotation_change: Option<AnnotationCallback<S>>,
}

enum MediaKeyEffect {
    Handled,
    Playhead { frame: Frame, annotations: bool },
    Mode { mode: ViewerMode, annotations: bool },
    Wipe(f32),
    Annotations,
}

#[inline(never)]
fn plan_media_viewer_key(
    mv: &mut MediaViewerState,
    action: MediaViewerKeyAction,
    read_only: bool,
    tx: &mut Tx,
) -> Option<MediaKeyEffect> {
    match action {
        MediaViewerKeyAction::Zoom(ZoomPanKeyAction::ZoomIn) => {
            if mv.zoom_at(ZOOM_STEP, mv.layout().primary.stage.center()) {
                tx.instant();
            }
            Some(MediaKeyEffect::Handled)
        }
        MediaViewerKeyAction::Zoom(ZoomPanKeyAction::ZoomOut) => {
            if mv.zoom_at(1.0 / ZOOM_STEP, mv.layout().primary.stage.center()) {
                tx.instant();
            }
            Some(MediaKeyEffect::Handled)
        }
        MediaViewerKeyAction::Zoom(ZoomPanKeyAction::Fit) => {
            if mv.reset_camera() {
                tx.instant();
            }
            Some(MediaKeyEffect::Handled)
        }
        MediaViewerKeyAction::StepFrames(delta) => {
            let prev_frame = mv.playhead();
            let next_frame = prev_frame.saturating_add(delta).max(0);
            let annotations = next_frame != prev_frame && mv.settle_active_annotation_gesture();
            let frame = mv.step_playhead(delta);
            tx.live_only();
            Some(MediaKeyEffect::Playhead { frame, annotations })
        }
        MediaViewerKeyAction::SetMode(mode) => {
            if mv.mode() == mode {
                return Some(MediaKeyEffect::Handled);
            }
            let annotations = mv.settle_active_annotation_gesture();
            mv.set_mode(mode);
            tx.instant();
            Some(MediaKeyEffect::Mode { mode, annotations })
        }
        MediaViewerKeyAction::ToggleGhosting => {
            let next = !mv.ghost_config().enabled;
            mv.set_ghost_enabled(next);
            tx.live_only();
            tx.announce(
                if next { "Frame ghosting enabled" } else { "Frame ghosting disabled" },
                LiveRegion::Polite,
            );
            Some(MediaKeyEffect::Handled)
        }
        MediaViewerKeyAction::NudgeWipe(delta) => {
            if mv.mode() != ViewerMode::SplitWipe {
                return None;
            }
            let next = (mv.wipe_position() + delta).clamp(0.0, 1.0);
            if mv.set_wipe_position(next) {
                tx.instant();
                return Some(MediaKeyEffect::Wipe(next));
            }
            Some(MediaKeyEffect::Handled)
        }
        MediaViewerKeyAction::Undo | MediaViewerKeyAction::Redo => {
            if read_only {
                return None;
            }
            let had_gesture = mv.phase().is_drawing() || mv.phase().is_erasing();
            let settled = mv.settle_active_annotation_gesture();
            let changed =
                if matches!(action, MediaViewerKeyAction::Undo) { mv.undo() } else { mv.redo() };
            if !changed && had_gesture {
                mv.sync_live_shapes();
            }
            if settled || changed || had_gesture {
                tx.live_only();
            }
            Some(if settled || changed {
                MediaKeyEffect::Annotations
            } else {
                MediaKeyEffect::Handled
            })
        }
        MediaViewerKeyAction::Escape => {
            if !matches!(mv.phase(), MediaViewerPhase::Idle) {
                let prev_wipe = mv.wipe_position();
                let cancelled = mv.cancel_interaction(tx);
                let next_wipe = mv.wipe_position();
                if cancelled {
                    tx.announce("Cancelled viewer gesture", LiveRegion::Polite);
                    if (next_wipe - prev_wipe).abs() > f32::EPSILON {
                        return Some(MediaKeyEffect::Wipe(next_wipe));
                    }
                }
                Some(MediaKeyEffect::Handled)
            } else if mv.camera().zoom > 1.0 {
                if mv.reset_camera() {
                    tx.instant();
                }
                Some(MediaKeyEffect::Handled)
            } else {
                None
            }
        }
    }
}

impl<S: 'static> SharedCtx<S> {
    fn handle_key(&self, state: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(action) = decode_media_viewer_key(ev) else {
            return false;
        };
        let Some(effect) = plan_media_viewer_key((self.lens)(state), action, self.read_only, tx) else {
            return false;
        };
        let annotations = match effect {
            MediaKeyEffect::Handled => false,
            MediaKeyEffect::Playhead { frame, annotations } => {
                if let Some(cb) = &self.on_playhead {
                    cb(state, frame, tx);
                }
                annotations
            }
            MediaKeyEffect::Mode { mode, annotations } => {
                if let Some(cb) = &self.on_mode_change {
                    cb(state, mode, tx);
                }
                annotations
            }
            MediaKeyEffect::Wipe(pos) => {
                if let Some(cb) = &self.on_wipe_change {
                    cb(state, pos, tx);
                }
                false
            }
            MediaKeyEffect::Annotations => true,
        };
        if annotations && let Some(cb) = &self.on_annotation_change {
            cb(state, tx);
        }
        true
    }
}

impl<S: 'static> MediaViewer<S> {
    /// Creates a media viewer bound to the app's [`MediaViewerState`] via `lens`, displaying
    /// `primary` as Slot A.
    pub fn new(
        lens: impl for<'a> Fn(&'a mut S) -> &'a mut MediaViewerState + 'static,
        primary: El,
    ) -> Self {
        Self {
            lens: Rc::new(lens),
            primary,
            secondary: None,
            ghost_frames: Vec::new(),
            key: "media-viewer".into(),
            label: None,
            primary_badge: Some("A".into()),
            secondary_badge: Some("B".into()),
            show_badges: true,
            read_only: false,
            on_playhead: None,
            on_mode_change: None,
            on_wipe_change: None,
            on_annotation_change: None,
        }
    }

    /// Supplies Slot B media for [`ViewerMode::TwoUp`] and [`ViewerMode::SplitWipe`].
    pub fn secondary(mut self, secondary: El) -> Self {
        self.secondary = Some(secondary);
        self
    }

    /// Adds one decoded adjacent-frame media ghost layer composited at `opacity` over the primary
    /// media frame.
    pub fn ghost_frame(mut self, frame_offset: i64, opacity: f32, content: El) -> Self {
        self.ghost_frames.push(GhostFrameLayer::new(frame_offset, opacity, content));
        self
    }

    /// Replaces the list of adjacent-frame media ghost layers.
    pub fn ghost_frames(mut self, layers: Vec<GhostFrameLayer>) -> Self {
        self.ghost_frames = layers;
        self
    }

    /// Unique element key prefix for this viewer instance (default `"media-viewer"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Accessible name for the media viewer region.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Corner badge text for Slot A in comparison modes (default `"A"`).
    pub fn primary_badge(mut self, badge: impl Into<String>) -> Self {
        self.primary_badge = crate::nonblank(badge);
        self
    }

    /// Corner badge text for Slot B in comparison modes (default `"B"`).
    pub fn secondary_badge(mut self, badge: impl Into<String>) -> Self {
        self.secondary_badge = crate::nonblank(badge);
        self
    }

    /// Controls whether A/B slot badges show in Two-Up and Split/Wipe modes (default `true`).
    pub fn show_badges(mut self, show: bool) -> Self {
        self.show_badges = show;
        self
    }

    /// Disables drawing and erasing while keeping zoom, pan, wipe dragging, and playhead stepping.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Callback invoked when keyboard stepping changes the locked playhead frame.
    pub fn on_playhead(mut self, f: impl Fn(&mut S, Frame, &mut Tx) + 'static) -> Self {
        self.on_playhead = Some(Rc::new(f));
        self
    }

    /// Callback invoked when keyboard mode switching changes [`ViewerMode`].
    pub fn on_mode_change(mut self, f: impl Fn(&mut S, ViewerMode, &mut Tx) + 'static) -> Self {
        self.on_mode_change = Some(Rc::new(f));
        self
    }

    /// Callback invoked when dragging or nudging changes the A/B wipe divider position.
    pub fn on_wipe_change(mut self, f: impl Fn(&mut S, f32, &mut Tx) + 'static) -> Self {
        self.on_wipe_change = Some(Rc::new(f));
        self
    }

    /// Callback invoked when an annotation stroke is committed, erased, undone, or redone.
    pub fn on_annotation_change(mut self, f: impl Fn(&mut S, &mut Tx) + 'static) -> Self {
        self.on_annotation_change = Some(Rc::new(f));
        self
    }

    /// Builds the interactive media viewer element at `viewport` (`[width, height]` logical points).
    pub fn build(self, state: &MediaViewerState, viewport: [f32; 2], k: &Kit) -> El {
        let shared = Rc::new(SharedCtx {
            key: self.key.clone(),
            lens: self.lens,
            read_only: self.read_only,
            on_playhead: self.on_playhead,
            on_mode_change: self.on_mode_change,
            on_wipe_change: self.on_wipe_change,
            on_annotation_change: self.on_annotation_change,
        });
        let spec = MediaViewerSpec {
            primary: self.primary,
            secondary: self.secondary,
            ghost_frames: self.ghost_frames,
            key: self.key,
            label: self.label,
            primary_badge: self.primary_badge,
            secondary_badge: self.secondary_badge,
            show_badges: self.show_badges,
            read_only: self.read_only,
        };
        build_media_viewer_el(spec, state, viewport, k, &shared)
    }
}

struct MediaViewerSpec {
    primary: El,
    secondary: Option<El>,
    ghost_frames: Vec<GhostFrameLayer>,
    key: String,
    label: Option<String>,
    primary_badge: Option<String>,
    secondary_badge: Option<String>,
    show_badges: bool,
    read_only: bool,
}

trait MediaViewerBind {
    fn bind_root(&self, root: El) -> El;
}

const _: Option<&dyn MediaViewerBind> = None;

impl<S: 'static> MediaViewerBind for Rc<SharedCtx<S>> {
    fn bind_root(&self, root: El) -> El {
        let (drag_ctx, wheel_ctx, mag_ctx) = (Rc::clone(self), Rc::clone(self), Rc::clone(self));
        let (move_ctx, hover_ctx, key_ctx) = (Rc::clone(self), Rc::clone(self), Rc::clone(self));
        root.on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
            let flags = (drag_ctx.lens)(s).handle_drag(d, drag_ctx.read_only, &drag_ctx.key, tx);
            if flags.wipe_changed && let Some(cb) = &drag_ctx.on_wipe_change {
                let pos = (drag_ctx.lens)(s).wipe_position();
                cb(s, pos, tx);
            }
            if flags.annotations_changed && let Some(cb) = &drag_ctx.on_annotation_change {
                cb(s, tx);
            }
        })
        .on_wheel(move |s: &mut S, ev, tx| (wheel_ctx.lens)(s).handle_wheel(ev, tx))
        .on_magnify(move |s: &mut S, ev, tx| (mag_ctx.lens)(s).handle_magnify(ev, tx))
        .on_pointer_move_local(move |s: &mut S, ev, tx| {
            if !ev.pressing {
                update_viewer_hover((move_ctx.lens)(s), ev.x, ev.y, tx);
            }
        })
        .on_hover_change(move |s: &mut S, hovered, tx| {
            if !hovered && (hover_ctx.lens)(s).clear_hover() {
                tx.live_only();
            }
        })
        .on_key(move |s: &mut S, ev: &KeyEvent, tx: &mut Tx| key_ctx.handle_key(s, ev, tx))
    }
}

#[inline(never)]
fn update_viewer_hover(mv: &mut MediaViewerState, x: f32, y: f32, tx: &mut Tx) {
    if matches!(mv.phase(), MediaViewerPhase::Idle) && mv.update_hover(x, y) {
        tx.live_only();
    }
}

#[inline(never)]
fn build_media_viewer_el(
    spec: MediaViewerSpec,
    state: &MediaViewerState,
    viewport: [f32; 2],
    k: &Kit,
    bind: &dyn MediaViewerBind,
) -> El {
    let vw = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
    let vh = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
    state.prepare_build(k, [vw, vh]);

    let layout = state.layout();
    let badge_a = if spec.show_badges { spec.primary_badge.as_deref() } else { None };
    let badge_b = if spec.show_badges { spec.secondary_badge.as_deref() } else { None };
    let mut children = Vec::with_capacity(4);
    match layout.mode {
        ViewerMode::Single => {
            children.push(build_single_stage(
                &spec.key,
                "primary",
                layout.primary,
                spec.primary,
                spec.ghost_frames,
                state.overlay_primary(),
                None,
                k,
            ));
        }
        ViewerMode::TwoUp => {
            children.push(build_single_stage(
                &spec.key,
                "primary",
                layout.primary,
                spec.primary,
                spec.ghost_frames,
                state.overlay_primary(),
                badge_a,
                k,
            ));
            if let Some(sec_layout) = layout.secondary {
                let sec_media = spec.secondary.unwrap_or_else(|| el().w_full().h_full().fill(k.c.layer_01));
                children.push(build_single_stage(
                    &spec.key,
                    "secondary",
                    sec_layout,
                    sec_media,
                    Vec::new(),
                    state.overlay_secondary(),
                    badge_b,
                    k,
                ));
            }
        }
        ViewerMode::SplitWipe => {
            let sec_layout = layout.secondary.unwrap_or(layout.primary);
            let sec_media = spec.secondary.unwrap_or_else(|| el().w_full().h_full().fill(k.c.layer_01));
            children.push(build_wipe_stage(
                &spec.key,
                layout.primary,
                sec_layout,
                spec.primary,
                sec_media,
                spec.ghost_frames,
                state,
                badge_a,
                badge_b,
                k,
            ));
        }
    }

    // Top-level GPU chrome layer (stage borders + interactive A/B wipe divider & handle).
    children.push(
        canvas_live(state.chrome_shape())
            .key([spec.key.as_str(), ":chrome"].concat())
            .absolute(0.0, 0.0)
            .size(vw, vh)
            .paint_order(200)
            .a11y_hidden(),
    );

    let mode_desc = match state.mode() {
        ViewerMode::Single => "Single view",
        ViewerMode::TwoUp => "Side-by-side two-up comparison",
        ViewerMode::SplitWipe => "A/B split wipe comparison",
    };

    bind.bind_root(
        el().key(spec.key)
            .role("group")
            .role_description("media viewer")
            .label(spec.label.unwrap_or_else(|| "Media viewer".into()))
            .description(format!(
                "{mode_desc}, frame {}, aspect {:.2}:1. Scroll+Cmd/Ctrl to zoom, Left/Right to step frames, 1/2/3 to switch mode, G to toggle frame ghosting.",
                state.playhead(),
                state.aspect().ratio(),
            ))
            .size(vw, vh)
            .fill(k.c.bg_deep)
            .clip_soft(0.0)
            .focusable(true)
            .cursor(resolve_cursor(state, spec.read_only)),
    )
    .children(children)
}

#[allow(clippy::too_many_arguments)]
fn build_single_stage(
    viewer_key: &str,
    slot_name: &str,
    pane: PaneLayout,
    media: El,
    ghost_frames: Vec<GhostFrameLayer>,
    overlay: &rune::LiveShape,
    badge: Option<&str>,
    k: &Kit,
) -> El {
    let media_rel_x = pane.media.x - pane.stage.x;
    let media_rel_y = pane.media.y - pane.stage.y;

    let mut stage_children = Vec::with_capacity(ghost_frames.len() + 3);
    stage_children.push(
        media
            .key([viewer_key, ":", slot_name, "-media"].concat())
            .absolute(media_rel_x, media_rel_y)
            .size(pane.media.width, pane.media.height)
            .instant_changes(),
    );

    for (idx, layer) in ghost_frames.into_iter().enumerate() {
        if layer.opacity <= 0.001 {
            continue;
        }
        stage_children.push(
            layer
                .content
                .key(format!("{viewer_key}:{slot_name}-ghost-{idx}"))
                .absolute(media_rel_x, media_rel_y)
                .size(pane.media.width, pane.media.height)
                .opacity(layer.opacity)
                .instant_changes()
                .a11y_hidden(),
        );
    }

    stage_children.push(
        canvas_live(overlay)
            .key([viewer_key, ":", slot_name, "-annotations"].concat())
            .absolute(0.0, 0.0)
            .size(pane.stage.width, pane.stage.height)
            .paint_order(100)
            .a11y_hidden(),
    );

    if let Some(label) = badge {
        stage_children.push(build_corner_badge(
            [viewer_key, ":", slot_name, "-badge"].concat(),
            label,
            8.0,
            8.0,
            k,
        ));
    }

    el().key([viewer_key, ":", slot_name, "-stage"].concat())
        .role("region")
        .label(["Media ", slot_name, " stage"].concat())
        .absolute(pane.stage.x, pane.stage.y)
        .size(pane.stage.width, pane.stage.height)
        .clip_soft(0.0)
        .instant_changes()
        .children(stage_children)
}

#[allow(clippy::too_many_arguments)]
fn build_wipe_stage(
    viewer_key: &str,
    primary: PaneLayout,
    secondary: PaneLayout,
    media_a: El,
    media_b: El,
    ghost_frames: Vec<GhostFrameLayer>,
    state: &MediaViewerState,
    badge_a: Option<&str>,
    badge_b: Option<&str>,
    k: &Kit,
) -> El {
    let stage = primary.stage;
    let media_rel_x = primary.media.x - stage.x;
    let media_rel_y = primary.media.y - stage.y;

    let clip_a_x = primary.clip.x - stage.x;
    let clip_a_y = primary.clip.y - stage.y;
    let mut a_children = Vec::with_capacity(ghost_frames.len() + 2);
    a_children.push(
        media_a
            .key([viewer_key, ":primary-media"].concat())
            .absolute(media_rel_x - clip_a_x, media_rel_y - clip_a_y)
            .size(primary.media.width, primary.media.height)
            .instant_changes(),
    );
    for (idx, layer) in ghost_frames.into_iter().enumerate() {
        if layer.opacity <= 0.001 {
            continue;
        }
        a_children.push(
            layer
                .content
                .key(format!("{viewer_key}:primary-ghost-{idx}"))
                .absolute(media_rel_x - clip_a_x, media_rel_y - clip_a_y)
                .size(primary.media.width, primary.media.height)
                .opacity(layer.opacity)
                .instant_changes()
                .a11y_hidden(),
        );
    }
    a_children.push(
        canvas_live(state.overlay_primary())
            .key([viewer_key, ":primary-annotations"].concat())
            .absolute(-clip_a_x, -clip_a_y)
            .size(stage.width, stage.height)
            .paint_order(90)
            .a11y_hidden(),
    );
    let clip_a = el()
        .key([viewer_key, ":wipe-clip-a"].concat())
        .absolute(clip_a_x, clip_a_y)
        .size(primary.clip.width, primary.clip.height)
        .clip_soft(0.0)
        .instant_changes()
        .children(a_children);

    let clip_b_x = secondary.clip.x - stage.x;
    let clip_b_y = secondary.clip.y - stage.y;
    let clip_b = el()
        .key([viewer_key, ":wipe-clip-b"].concat())
        .absolute(clip_b_x, clip_b_y)
        .size(secondary.clip.width, secondary.clip.height)
        .clip_soft(0.0)
        .instant_changes()
        .child(
            media_b
                .key([viewer_key, ":secondary-media"].concat())
                .absolute(media_rel_x - clip_b_x, media_rel_y - clip_b_y)
                .size(secondary.media.width, secondary.media.height)
                .instant_changes(),
        )
        .child(
            canvas_live(state.overlay_secondary())
                .key([viewer_key, ":secondary-annotations"].concat())
                .absolute(-clip_b_x, -clip_b_y)
                .size(stage.width, stage.height)
                .paint_order(90)
                .a11y_hidden(),
        );

    let shared_overlay = canvas_live(state.overlay_shared())
        .key([viewer_key, ":shared-annotations"].concat())
        .absolute(0.0, 0.0)
        .size(stage.width, stage.height)
        .paint_order(110)
        .a11y_hidden();

    let mut stage_children = vec![clip_a, clip_b, shared_overlay];
    if let Some(label) = badge_a {
        stage_children.push(build_corner_badge(
            [viewer_key, ":primary-badge"].concat(),
            label,
            8.0,
            8.0,
            k,
        ));
    }
    if let Some(label) = badge_b {
        let bx = (stage.width - 36.0).max(8.0);
        stage_children.push(build_corner_badge(
            [viewer_key, ":secondary-badge"].concat(),
            label,
            bx,
            8.0,
            k,
        ));
    }

    el().key([viewer_key, ":wipe-stage"].concat())
        .role("region")
        .label("A/B wipe comparison stage")
        .absolute(stage.x, stage.y)
        .size(stage.width, stage.height)
        .clip_soft(0.0)
        .instant_changes()
        .children(stage_children)
}

fn build_corner_badge(key: String, label: &str, x: f32, y: f32, k: &Kit) -> El {
    el().key(key)
        .absolute(x, y)
        .px(6.0)
        .py(2.0)
        .radius(k.radius.sm)
        .fill(k.alpha(k.c.bg_deep, 0.72))
        .border(1.0, k.c.border_base)
        .paint_order(150)
        .a11y_hidden()
        .child(text(label).font(k.ty.small_medium).color(k.c.text_strong))
}

fn resolve_cursor(state: &MediaViewerState, read_only: bool) -> Cursor {
    if state.phase().is_dragging_wipe() || state.wipe_hovered() {
        return match state.wipe_orientation() {
            WipeOrientation::Vertical => Cursor::ResizeEw,
            WipeOrientation::Horizontal => Cursor::ResizeNs,
        };
    }
    if state.phase().is_panning() {
        return Cursor::Grabbing;
    }
    if !read_only && state.tool() != AnnotationTool::Navigate {
        return Cursor::Crosshair;
    }
    if state.camera().zoom > 1.0 {
        Cursor::Grab
    } else {
        Cursor::Default
    }
}