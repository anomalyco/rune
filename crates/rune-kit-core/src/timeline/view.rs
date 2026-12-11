//! Interactive [`Timeline`] Rune component separating fixed track headers from a virtualized
//! GPU-painted lane surface with cursor-anchored zoom, zoom-invariant snapping, live `Δ frames`
//! readout, and transactional clip drags.

use std::rc::Rc;

use rune::{Cursor, Drag, El, KeyEvent, LiveRegion, Phase, Tx, canvas_live, col, el, row, text};

use super::machine::{TimelineEvent, TimelineKeyAction, TimelinePhase, decode_timeline_key};
use super::paint::{TimelineTheme, visible_track_bands};
use super::state::TimelineState;
use super::types::{
    DEFAULT_HEADER_WIDTH, DEFAULT_RULER_HEIGHT, Frame, TimelineDragKind, TimelineDragPreview,
    TimelineDragTransaction, TimelineHit, TimelineRejectReason, TimelineTrack, TrackId,
    format_timecode,
};
use crate::Kit;
use crate::zoom_pan::{ZOOM_STEP, ZoomPanKeyAction};

type StateLens<S> = Rc<dyn for<'a> Fn(&'a mut S) -> &'a mut TimelineState>;
type TransactionCallback<S> = Rc<dyn Fn(&mut S, TimelineDragTransaction, &mut Tx)>;
type PlayheadCallback<S> = Rc<dyn Fn(&mut S, Frame, &mut Tx)>;
type TrackHeaderFn = Box<dyn Fn(&TimelineTrack, usize, &Kit) -> El>;
type ValidatorRc = Rc<dyn Fn(&TimelineDragPreview) -> Result<(), String>>;

/// Stable element key for a track header row inside a [`Timeline`].
pub fn track_header_el_key(timeline_key: &str, track_id: &TrackId) -> String {
    [timeline_key, ":header:", track_id.as_str()].concat()
}

/// Virtualized, frame-accurate timeline surface backed by [`TimelineState`].
///
/// Renders fixed, vertically culled track headers alongside a GPU-painted [`LiveShape`](rune::LiveShape)
/// ruler and clip-lane canvas (no per-tick or per-clip widget tree), cursor-anchored horizontal
/// zoom, zoom-invariant screen-space snapping with live `Alt`/`Option` bypass, live `Δ frames`
/// readout via [`LiveText`](rune::LiveText), and transactional `Begin -> Preview -> Commit | Reject`
/// clip drags.
///
/// ```
/// # use rune_kit_core::{Kit, Timeline, TimelineClip, TimelineState, TimelineTrack};
/// # struct App { timeline: TimelineState }
/// # let mut timeline = TimelineState::new();
/// # timeline.add_track(TimelineTrack::new("v1", "Video 1"));
/// # timeline.add_clip(TimelineClip::new("c1", "v1", 0, 48));
/// # let app = App { timeline };
/// # let kit = Kit::neutral(true);
/// # let _el =
/// Timeline::new(|s: &mut App| &mut s.timeline)
///     .label("Sequence timeline")
///     .build(&app.timeline, [960.0, 320.0], &kit)
/// # ;
/// ```
pub struct Timeline<S> {
    lens: StateLens<S>,
    key: String,
    label: Option<String>,
    header_width: f32,
    ruler_height: f32,
    read_only: bool,
    show_timecode: bool,
    track_header: Option<TrackHeaderFn>,
    validator: Option<ValidatorRc>,
    on_transaction: Option<TransactionCallback<S>>,
    on_playhead: Option<PlayheadCallback<S>>,
}

struct SharedCtx<S: 'static> {
    key: String,
    lens: StateLens<S>,
    validator: Option<ValidatorRc>,
    on_transaction: Option<TransactionCallback<S>>,
    on_playhead: Option<PlayheadCallback<S>>,
    read_only: bool,
}

impl<S: 'static> SharedCtx<S> {
    fn emit_transactions(&self, state: &mut S, txs: Vec<TimelineDragTransaction>, tx: &mut Tx) {
        if let Some(cb) = &self.on_transaction {
            for item in txs {
                cb(state, item, tx);
            }
        }
    }

    fn emit_playhead(&self, state: &mut S, frame: Frame, tx: &mut Tx) {
        if let Some(cb) = &self.on_playhead {
            cb(state, frame, tx);
        }
    }

    fn handle_key(&self, state: &mut S, ev: &KeyEvent, tx: &mut Tx) -> bool {
        let Some(action) = decode_timeline_key(ev) else {
            return false;
        };
        let tl = (self.lens)(state);
        match action {
            TimelineKeyAction::Zoom(ZoomPanKeyAction::ZoomIn) => {
                if tl.zoom_by(f64::from(ZOOM_STEP)) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::Zoom(ZoomPanKeyAction::ZoomOut) => {
                if tl.zoom_by(1.0 / f64::from(ZOOM_STEP)) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::Zoom(ZoomPanKeyAction::Fit) => {
                if tl.fit_content(16.0) {
                    tx.instant();
                }
                true
            }
            TimelineKeyAction::StepFrames(delta) => {
                let next = tl.playhead().saturating_add(delta).max(0);
                tl.set_playhead(next);
                tx.live_only();
                self.emit_playhead(state, next, tx);
                true
            }
            TimelineKeyAction::JumpStart => {
                tl.set_playhead(0);
                tx.live_only();
                self.emit_playhead(state, 0, tx);
                true
            }
            TimelineKeyAction::JumpEnd => {
                let end = tl.content_end_frame();
                tl.set_playhead(end);
                tx.live_only();
                self.emit_playhead(state, end, tx);
                true
            }
            TimelineKeyAction::ToggleSnap => {
                let next = !tl.snap_config().enabled;
                tl.set_snap_enabled(next);
                tx.announce(
                    if next { "Timeline snapping enabled" } else { "Timeline snapping disabled" },
                    LiveRegion::Polite,
                );
                true
            }
            TimelineKeyAction::Escape => {
                if !matches!(tl.phase(), TimelinePhase::Idle) {
                    let txs = tl.cancel_interaction(tx);
                    tx.announce("Cancelled timeline edit", LiveRegion::Polite);
                    self.emit_transactions(state, txs, tx);
                    true
                } else if tl.clear_selection() {
                    tx.announce("Cleared clip selection", LiveRegion::Polite);
                    tx.live_only();
                    true
                } else {
                    false
                }
            }
        }
    }
}

impl<S: 'static> Timeline<S> {
    /// Creates a timeline surface bound to the app's [`TimelineState`] via `lens`.
    pub fn new(lens: impl for<'a> Fn(&'a mut S) -> &'a mut TimelineState + 'static) -> Self {
        Self {
            lens: Rc::new(lens),
            key: "timeline".into(),
            label: None,
            header_width: DEFAULT_HEADER_WIDTH,
            ruler_height: DEFAULT_RULER_HEIGHT,
            read_only: false,
            show_timecode: true,
            track_header: None,
            validator: None,
            on_transaction: None,
            on_playhead: None,
        }
    }

    /// Unique element key prefix for this timeline instance (default `"timeline"`).
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = key.into();
        self
    }

    /// Accessible name for the timeline region.
    pub fn label(mut self, label: impl Into<String>) -> Self {
        self.label = crate::nonblank(label);
        self
    }

    /// Width of the fixed left track-header column in logical points (default `180.0`).
    pub fn header_width(mut self, width: f32) -> Self {
        if width.is_finite() && width >= 40.0 {
            self.header_width = width;
        }
        self
    }

    /// Height of the top time-ruler strip in logical points (default `28.0`).
    pub fn ruler_height(mut self, height: f32) -> Self {
        if height.is_finite() && height >= 16.0 {
            self.ruler_height = height;
        }
        self
    }

    /// Disables clip moves and trims while keeping zoom, pan, and playhead scrubbing active.
    pub fn read_only(mut self, read_only: bool) -> Self {
        self.read_only = read_only;
        self
    }

    /// Controls whether the header corner renders live playhead timecode and `Δ frames` readout.
    pub fn show_timecode(mut self, show: bool) -> Self {
        self.show_timecode = show;
        self
    }

    /// Supplies a custom Rune element renderer for each vertically visible fixed track header.
    pub fn track_header(
        mut self,
        render: impl Fn(&TimelineTrack, usize, &Kit) -> El + 'static,
    ) -> Self {
        self.track_header = Some(Box::new(render));
        self
    }

    /// Supplies an application-level validator evaluated on each drag preview before commit.
    ///
    /// Returning `Err(reason)` marks the preview invalid and emits
    /// `TimelineDragTransaction::Reject { reason: TimelineRejectReason::Custom(reason), .. }` on
    /// pointer release, keeping committed state intact.
    pub fn validator(
        mut self,
        f: impl Fn(&TimelineDragPreview) -> Result<(), String> + 'static,
    ) -> Self {
        self.validator = Some(Rc::new(f));
        self
    }

    /// Registers a callback for transactional drag lifecycle events (`Begin`, `Preview`, `Commit`,
    /// `Reject`).
    pub fn on_transaction(
        mut self,
        f: impl Fn(&mut S, TimelineDragTransaction, &mut Tx) + 'static,
    ) -> Self {
        self.on_transaction = Some(Rc::new(f));
        self
    }

    /// Registers a callback invoked when the playhead frame changes via scrubbing or keyboard.
    pub fn on_playhead(mut self, f: impl Fn(&mut S, Frame, &mut Tx) + 'static) -> Self {
        self.on_playhead = Some(Rc::new(f));
        self
    }

    /// Builds the interactive timeline surface at `viewport` (`[width, height]` in logical points).
    pub fn build(self, state: &TimelineState, viewport: [f32; 2], k: &Kit) -> El {
        let vw = if viewport[0].is_finite() { viewport[0].max(1.0) } else { 1.0 };
        let vh = if viewport[1].is_finite() { viewport[1].max(1.0) } else { 1.0 };
        let header_w = self.header_width.min(vw * 0.5).max(40.0);
        let lane_w = (vw - header_w).max(1.0);
        let ruler_h = self.ruler_height.min(vh * 0.5).max(16.0);
        let lane_h = (vh - ruler_h).max(1.0);

        state.prepare_build(k, [lane_w, lane_h], ruler_h);

        let shared = Rc::new(SharedCtx {
            key: self.key.clone(),
            lens: self.lens,
            validator: self.validator,
            on_transaction: self.on_transaction,
            on_playhead: self.on_playhead,
            read_only: self.read_only,
        });

        let theme = TimelineTheme::from_kit(k);

        // Fixed left column: timecode / live Δ frames corner + vertically culled track headers.
        let mut corner = row()
            .key([self.key.as_str(), ":corner"].concat())
            .w(header_w)
            .h(ruler_h)
            .px(8.0)
            .gap(6.0)
            .items_center()
            .justify_between()
            .fill(k.c.layer_01)
            .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted);
        if self.show_timecode {
            corner = corner
                .child(
                    text(format_timecode(state.playhead(), state.fps()))
                        .key([self.key.as_str(), ":playhead-readout"].concat())
                        .min_w(0.0)
                        .grow(1.0)
                        .h(16.0)
                        .font(k.ty.mono)
                        .color(k.c.text_base)
                        .live_text(state.playhead_text()),
                )
                .child(
                    text(state.active_delta_readout().unwrap_or_default())
                        .key([self.key.as_str(), ":delta-readout"].concat())
                        .w(60.0)
                        .h(16.0)
                        .shrink()
                        .font(k.ty.mono)
                        .color(k.c.text_accent)
                        .live_text(state.readout_text()),
                );
        }

        let visible_bands = visible_track_bands(state.tracks(), state.scroll_y(), lane_h);
        let mut header_els = Vec::with_capacity(visible_bands.len());
        for band in visible_bands {
            let track = &state.tracks()[band.track_index];
            let content = match &self.track_header {
                Some(custom) => custom(track, band.track_index, k),
                None => default_track_header(track, theme, k),
            };
            header_els.push(
                el().key(track_header_el_key(&self.key, &track.id))
                    .role("rowheader")
                    .label(track.name.clone())
                    .absolute(0.0, band.y)
                    .size(header_w, band.height)
                    .border_sides([0.0, 0.0, 1.0, 0.0], k.c.border_muted)
                    .child(content),
            );
        }

        let headers_pane = el()
            .key([self.key.as_str(), ":headers"].concat())
            .w(header_w)
            .h(lane_h)
            .fill(k.c.layer_01)
            .clip_soft(0.0)
            .children(header_els);

        let left_column = col()
            .key([self.key.as_str(), ":header-col"].concat())
            .w(header_w)
            .h(vh)
            .shrink()
            .border_sides([0.0, 1.0, 0.0, 0.0], k.c.border_base)
            .clip_soft(0.0)
            .child(corner)
            .child(headers_pane);

        // Right column: virtualized GPU-painted ruler + bounded major tick labels + GPU lanes.
        let ruler_canvas = canvas_live(state.ruler_shape())
            .key([self.key.as_str(), ":ruler-canvas"].concat())
            .absolute(0.0, 0.0)
            .size(lane_w, ruler_h)
            .a11y_hidden();

        let ticks = state.visible_ruler_ticks();
        let major_count = ticks.iter().filter(|t| t.major).count();
        let mut ruler_children = Vec::with_capacity(1 + major_count);
        ruler_children.push(ruler_canvas);
        for tick in ticks {
            if !tick.major || tick.x < -8.0 || tick.x > lane_w - 12.0 {
                continue;
            }
            ruler_children.push(
                text(format!("{}f", tick.frame))
                    .key(format!("{}:tick:{}", self.key, tick.frame))
                    .font(k.ty.small)
                    .color(k.c.text_muted)
                    .absolute(tick.x.round() + 4.0, 2.0)
                    .a11y_hidden(),
            );
        }

        let ruler_drag = shared.clone();
        let ruler_wheel = shared.clone();
        let ruler_magnify = shared.clone();

        let ruler_pane = el()
            .key([self.key.as_str(), ":ruler"].concat())
            .role("slider")
            .role_description("time ruler")
            .label("Timeline ruler")
            .w(lane_w)
            .h(ruler_h)
            .clip_soft(0.0)
            .cursor(Cursor::Pointer)
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let tl = (ruler_drag.lens)(s);
                let before = tl.playhead();
                let event = match d.phase {
                    Phase::Down => {
                        tx.focus(ruler_drag.key.clone(), false);
                        let target_frame = tl.x_to_frame(d.start_x);
                        TimelineEvent::RulerDown { initial_frame: before, target_frame }
                    }
                    Phase::Move => {
                        let target_frame = tl.x_to_frame(d.start_x + d.dx);
                        TimelineEvent::RulerMove { target_frame }
                    }
                    Phase::Up if d.cancelled() => TimelineEvent::RulerCancel,
                    Phase::Up => TimelineEvent::RulerUp,
                };
                tl.step_interaction(event, tx, None);
                let after = tl.playhead();
                if after != before {
                    ruler_drag.emit_playhead(s, after, tx);
                }
            })
            .on_wheel(move |s: &mut S, ev, tx| (ruler_wheel.lens)(s).handle_wheel(ev, tx))
            .on_magnify(move |s: &mut S, ev, tx| (ruler_magnify.lens)(s).handle_magnify(ev, tx))
            .children(ruler_children);

        let lanes_canvas = canvas_live(state.lanes_shape())
            .key([self.key.as_str(), ":lanes-canvas"].concat())
            .absolute(0.0, 0.0)
            .size(lane_w, lane_h)
            .a11y_hidden();

        let overlay_canvas = canvas_live(state.overlay_shape())
            .key([self.key.as_str(), ":overlay-canvas"].concat())
            .absolute(0.0, 0.0)
            .size(lane_w, lane_h)
            .paint_order(100)
            .a11y_hidden();

        let lanes_cursor = match state.phase() {
            TimelinePhase::Panning { moved: true, .. } => Cursor::Grabbing,
            TimelinePhase::DraggingClip { kind, .. } => match kind {
                TimelineDragKind::Move { .. } => Cursor::Grabbing,
                TimelineDragKind::TrimStart { .. } | TimelineDragKind::TrimEnd { .. } => {
                    Cursor::ResizeEw
                }
            },
            _ if state.hovered_clip().is_some() => Cursor::Grab,
            _ => Cursor::Default,
        };

        let lane_drag = shared.clone();
        let lane_wheel = shared.clone();
        let lane_magnify = shared.clone();
        let lane_move = shared.clone();
        let lane_hover = shared.clone();

        let lanes_pane = el()
            .key([self.key.as_str(), ":lanes"].concat())
            .role("group")
            .role_description("timeline lanes")
            .label("Timeline lanes")
            .w(lane_w)
            .h(lane_h)
            .clip_soft(0.0)
            .cursor(lanes_cursor)
            .on_drag(move |s: &mut S, d: &mut Drag, tx: &mut Tx| {
                let tl = (lane_drag.lens)(s);
                let event = match d.phase {
                    Phase::Down => {
                        tx.focus(lane_drag.key.clone(), false);
                        let mods = d.press_mods();
                        let hit = tl.hit_test(d.start_x, d.start_y);
                        if !lane_drag.read_only {
                            let ripple = tl.ripple_mode() || mods.shift;
                            let drag_kind = match hit {
                                TimelineHit::ClipTrimStart { clip_id, .. } => {
                                    Some((clip_id.clone(), TimelineDragKind::TrimStart { clip_id, ripple }))
                                }
                                TimelineHit::ClipTrimEnd { clip_id, .. } => {
                                    Some((clip_id.clone(), TimelineDragKind::TrimEnd { clip_id, ripple }))
                                }
                                TimelineHit::ClipBody { track_id, clip_id, .. } => Some((
                                    clip_id.clone(),
                                    TimelineDragKind::Move { clip_id, target_track_id: track_id },
                                )),
                                TimelineHit::TrackEmpty { .. } | TimelineHit::Empty { .. } => None,
                            };
                            if let Some((cid, kind)) = drag_kind {
                                tl.select_clip(&cid, mods.cmd || mods.ctrl);
                                let tx_id = tl.allocate_tx_id();
                                let snapshot = tl.capture_snapshot(&kind);
                                TimelineEvent::ClipDown {
                                    tx_id,
                                    kind,
                                    anchor_frame: tl.x_to_frame(d.start_x),
                                    anchor_px: [d.start_x, d.start_y],
                                    snapshot,
                                }
                            } else {
                                if !mods.cmd && !mods.ctrl {
                                    tl.clear_selection();
                                }
                                TimelineEvent::BgDown {
                                    scroll_frame: tl.scroll_frame(),
                                    scroll_y: tl.scroll_y(),
                                }
                            }
                        } else {
                            TimelineEvent::BgDown {
                                scroll_frame: tl.scroll_frame(),
                                scroll_y: tl.scroll_y(),
                            }
                        }
                    }
                    Phase::Move => {
                        if tl.phase().is_dragging_clip() {
                            let raw_delta_f64 = f64::from(d.dx) / tl.px_per_frame().max(1e-6);
                            let target_track_id =
                                tl.track_at_y(d.start_y + d.dy).map(|t| t.id.clone());
                            TimelineEvent::ClipMove {
                                travel_px: [d.dx, d.dy],
                                raw_delta_f64,
                                target_track_id,
                                alt_bypass: tx.mods().alt,
                            }
                        } else {
                            TimelineEvent::BgMove { travel: [d.dx, d.dy] }
                        }
                    }
                    Phase::Up if d.cancelled() => {
                        if tl.phase().is_dragging_clip() {
                            TimelineEvent::ClipCancel { reason: TimelineRejectReason::Cancelled }
                        } else {
                            TimelineEvent::BgCancel
                        }
                    }
                    Phase::Up => {
                        if tl.phase().is_dragging_clip() {
                            TimelineEvent::ClipUp
                        } else {
                            TimelineEvent::BgUp
                        }
                    }
                };
                let validator_ref = lane_drag.validator.as_ref().map(Rc::as_ref);
                let txs = tl.step_interaction(event, tx, validator_ref);
                lane_drag.emit_transactions(s, txs, tx);
            })
            .on_wheel(move |s: &mut S, ev, tx| (lane_wheel.lens)(s).handle_wheel(ev, tx))
            .on_magnify(move |s: &mut S, ev, tx| (lane_magnify.lens)(s).handle_magnify(ev, tx))
            .on_pointer_move_local(move |s: &mut S, ev, tx| {
                if ev.pressing {
                    return;
                }
                let tl = (lane_move.lens)(s);
                if matches!(tl.phase(), TimelinePhase::Idle) && tl.update_hover(ev.x, ev.y) {
                    tx.live_only();
                }
            })
            .on_hover_change(move |s: &mut S, hovered, tx| {
                if !hovered {
                    let tl = (lane_hover.lens)(s);
                    if tl.clear_hover() {
                        tx.live_only();
                    }
                }
            })
            .child(lanes_canvas)
            .child(overlay_canvas);

        let right_column = col()
            .key([self.key.as_str(), ":lane-col"].concat())
            .w(lane_w)
            .h(vh)
            .grow(1.0)
            .min_w(0.0)
            .clip_soft(0.0)
            .child(ruler_pane)
            .child(lanes_pane);

        let root_key = shared.clone();
        row()
            .key(self.key)
            .role("group")
            .role_description("timeline")
            .label(self.label.unwrap_or_else(|| "Timeline".into()))
            .description(format!(
                "{} tracks, {} clips. Ctrl/Cmd+scroll to zoom about cursor, drag clips or edges to edit, hold Alt to bypass snap, Shift to ripple trim.",
                state.tracks().len(),
                state.clips().len()
            ))
            .size(vw, vh)
            .fill(k.c.bg_base)
            .clip_soft(0.0)
            .focusable(true)
            .on_key(move |s: &mut S, ev, tx| root_key.handle_key(s, ev, tx))
            .child(left_column)
            .child(right_column)
    }
}

fn default_track_header(track: &TimelineTrack, theme: TimelineTheme, k: &Kit) -> El {
    let accent = theme.marker_tone(track.tone);
    let mut header = row()
        .w_full()
        .h_full()
        .px(8.0)
        .gap(6.0)
        .items_center()
        .justify_between()
        .child(
            row()
                .gap(6.0)
                .items_center()
                .min_w(0.0)
                .grow(1.0)
                .child(el().size(3.0, 18.0).radius(1.5).fill(accent).shrink())
                .child(
                    text(track.name.clone())
                        .font(k.ty.small_medium)
                        .color(if track.locked { k.c.text_muted } else { k.c.text_base })
                        .truncate(),
                ),
        );

    let flags = match (track.locked, track.muted, track.solo) {
        (false, false, false) => "",
        (true, false, false) => "L",
        (false, true, false) => "M",
        (false, false, true) => "S",
        (true, true, false) => "LM",
        (true, false, true) => "LS",
        (false, true, true) => "MS",
        (true, true, true) => "LMS",
    };
    if !flags.is_empty() {
        header = header.child(text(flags).font(k.ty.mono).color(k.c.text_faint).shrink());
    }
    header
}