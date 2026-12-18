//! Generic gutter markers ([`GutterMarker`], [`MarkerTone`], [`MarkerEvent`], [`MARKER_LANE_WIDTH`])
//! shared by [`CodeEditor`](crate::code_editor::CodeEditor),
//! [`CodeView`](crate::code_editor::CodeView), and
//! [`LineNumberGutter`](crate::code_editor::LineNumberGutter).

use std::collections::BTreeMap;
use std::rc::Rc;

use rune::{
    Color, Cursor, El, IconSource, MotionIntent, Side, Spring, StateAccess, TextStyle, Tx, TxHandler, el, icon,
};

use super::plan::GutterPlan;
use super::{FOLD_LANE_WIDTH, GUTTER_PAD_X};
use crate::Kit;

/// Width in points reserved on the left edge of the line-number gutter for each active marker lane
/// when no explicit `gutter_width` override is supplied.
pub const MARKER_LANE_WIDTH: f32 = 20.0;

/// Outer edge inset (in points) before lane `0` (mirrors the fold lane's `4.0` pt trailing inset).
const MARKER_EDGE_INSET: f32 = 4.0;

/// Type-erased callback invoked when an interactive gutter marker is activated.
pub(in crate::code_editor) type MarkerPressFn = Rc<dyn Fn(StateAccess<'_>, MarkerEvent, &mut Tx)>;

/// Wraps a typed gutter-marker press handler into a type-erased [`MarkerPressFn`].
pub(in crate::code_editor) fn erase_marker_press<S: 'static>(
    f: impl Fn(&mut S, MarkerEvent, &mut Tx) + 'static,
) -> MarkerPressFn {
    Rc::new(move |s: StateAccess<'_>, ev, tx| {
        if let Some(state) = s.cast::<S>() {
            f(state, ev, tx);
        }
    })
}

/// Semantic colour role for a [`GutterMarker`], mapped onto [`Kit`]'s theme tokens unless
/// overridden via [`GutterMarker::color`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum MarkerTone {
    /// Muted neutral icon colour (`k.c.icon_muted`).
    #[default]
    Neutral,
    /// Informational accent (`k.c.info.icon`).
    Info,
    /// Positive / success accent (`k.c.success.icon`).
    Success,
    /// Warning accent (`k.c.warning.icon`).
    Warning,
    /// Danger / error accent (`k.c.danger.icon`).
    Danger,
}

impl MarkerTone {
    fn color(self, k: &Kit) -> Color {
        match self {
            Self::Neutral => k.c.icon_muted,
            Self::Info => k.c.info.icon,
            Self::Success => k.c.success.icon,
            Self::Warning => k.c.warning.icon,
            Self::Danger => k.c.danger.icon,
        }
    }
}

/// One domain-neutral glyph placed on a 0-based source line in the gutter's leading marker lanes.
///
/// At most one marker is rendered per `(line, lane)` pair: highest [`Self::priority`] wins, with
/// ties going to the first supplied marker. Markers on lines concealed inside collapsed folds are
/// omitted; markers on wrapped or fold-header lines align to the line's first visual row.
#[derive(Clone, Debug)]
pub struct GutterMarker {
    id: String,
    line: usize,
    glyph: IconSource,
    lane: u8,
    tone: MarkerTone,
    color: Option<Color>,
    label: Option<String>,
    help: Option<String>,
    priority: i32,
    disabled: bool,
}

impl GutterMarker {
    /// Creates a marker identified by `id` on 0-based source `line` drawing `glyph` in lane `0`.
    pub fn new(id: impl Into<String>, line: usize, glyph: impl Into<IconSource>) -> Self {
        Self {
            id: id.into(),
            line,
            glyph: glyph.into(),
            lane: 0,
            tone: MarkerTone::Neutral,
            color: None,
            label: None,
            help: None,
            priority: 0,
            disabled: false,
        }
    }

    /// Selects the 0-based marker lane (`0` sits nearest the outer left edge of the gutter).
    pub fn lane(mut self, lane: u8) -> Self {
        self.lane = lane;
        self
    }

    /// Selects a semantic [`MarkerTone`] resolved from the active [`Kit`] (default `Neutral`).
    pub fn tone(mut self, tone: MarkerTone) -> Self {
        self.tone = tone;
        self
    }

    /// Overrides the glyph colour directly, taking precedence over [`Self::tone`].
    pub fn color(mut self, color: Color) -> Self {
        self.color = Some(color);
        self
    }

    /// Sets the accessible name (falls back to `"Marker at line N"` using the 1-based line number).
    pub fn label(mut self, text: impl Into<String>) -> Self {
        self.label = Some(text.into());
        self
    }

    /// Sets hover tooltip text rendered with Rune's shared theme-token tooltip (`El::help`).
    pub fn help(mut self, text: impl Into<String>) -> Self {
        self.help = Some(text.into());
        self
    }

    /// Sets the tie-breaking priority within `(line, lane)` (higher wins; ties keep first).
    pub fn priority(mut self, priority: i32) -> Self {
        self.priority = priority;
        self
    }

    /// Disables activation and dims this marker while keeping it visible and blocking gutter press
    /// fall-through.
    pub fn disabled(mut self, on: bool) -> Self {
        self.disabled = on;
        self
    }
}

/// Payload delivered to `on_marker_press` when an interactive [`GutterMarker`] is activated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MarkerEvent {
    /// Caller-supplied [`GutterMarker`] identifier.
    pub id: String,
    /// 0-based logical source line of the activated marker.
    pub line: usize,
    /// Stable element key of the rendered marker button for anchoring a popover or menu.
    pub anchor_key: String,
}

/// Owned marker configuration stored on [`super::LineNumberGutter`].
#[derive(Default)]
pub(in crate::code_editor) struct MarkerOpts {
    pub(super) key: Option<String>,
    pub(super) markers: Vec<GutterMarker>,
    pub(super) lanes: usize,
    pub(super) on_press: Option<MarkerPressFn>,
}

impl MarkerOpts {
    pub(super) fn config(&self, explicit_width: bool) -> GutterMarkersConfig<'_> {
        GutterMarkersConfig {
            markers: &self.markers,
            explicit_lanes: self.lanes,
            explicit_width,
            key_prefix: self.key.as_deref(),
            on_press: self.on_press.as_ref(),
        }
    }
}

/// Bundled marker configuration forwarded into [`super::build_gutter`].
#[derive(Clone, Copy, Default)]
pub(in crate::code_editor) struct GutterMarkersConfig<'a> {
    pub(in crate::code_editor) markers: &'a [GutterMarker],
    pub(in crate::code_editor) explicit_lanes: usize,
    pub(in crate::code_editor) explicit_width: bool,
    pub(in crate::code_editor) key_prefix: Option<&'a str>,
    pub(in crate::code_editor) on_press: Option<&'a MarkerPressFn>,
}

impl GutterMarkersConfig<'_> {
    pub(in crate::code_editor) fn lane_count(self) -> usize {
        resolve_marker_lanes(self.markers, self.explicit_lanes)
    }
}

/// Computes the global marker-lane count from the supplied markers (independent of visible rows)
/// and any explicit `gutter_marker_lanes` floor.
pub(in crate::code_editor) fn resolve_marker_lanes(markers: &[GutterMarker], explicit_lanes: usize) -> usize {
    let from_markers = markers.iter().map(|m| usize::from(m.lane) + 1).max().unwrap_or(0);
    explicit_lanes.max(from_markers)
}

/// Computes `(pad_l, pad_r)` inside the gutter so layout order is `[marker lanes][numbers][fold]`,
/// clamping cleanly when an explicit `gutter_width` is narrower than the requested insets.
pub(in crate::code_editor) fn gutter_horizontal_padding(
    gutter_width: f32,
    marker_lanes: usize,
    has_folds: bool,
) -> (f32, f32) {
    if marker_lanes == 0 && !has_folds {
        return (GUTTER_PAD_X, GUTTER_PAD_X);
    }
    let want_l = GUTTER_PAD_X + (marker_lanes as f32) * MARKER_LANE_WIDTH;
    let want_r = if has_folds { FOLD_LANE_WIDTH + MARKER_EDGE_INSET } else { GUTTER_PAD_X };
    if gutter_width >= want_l + want_r + 4.0 {
        (want_l, want_r)
    } else {
        let avail = (gutter_width - 4.0).max(0.0);
        let r = want_r.min(avail);
        let l = want_l.min((avail - r).max(0.0));
        (l, r)
    }
}

/// One winning marker resolved onto its visible first visual row.
pub(in crate::code_editor) struct PlacedMarker<'a> {
    pub(in crate::code_editor) marker: &'a GutterMarker,
    pub(in crate::code_editor) line: usize,
    pub(in crate::code_editor) lane: u8,
    pub(in crate::code_editor) first_line: usize,
    pub(in crate::code_editor) line_number: usize,
    pub(in crate::code_editor) y: f32,
    pub(in crate::code_editor) height: f32,
}

/// Resolves at most one marker per visible `(line, lane)` in ascending `(line, lane)` order.
/// Highest `priority` wins; ties stay with the first supplied marker. Concealed/out-of-range lines
/// are skipped, and wrapped/fold-header lines align to their first visual subrow.
pub(in crate::code_editor) fn resolve_visible_markers<'a>(
    plan: &GutterPlan,
    markers: &'a [GutterMarker],
) -> Vec<PlacedMarker<'a>> {
    if markers.is_empty() || plan.vis_count == 0 {
        return Vec::new();
    }
    let mut winners: BTreeMap<(usize, u8), (&'a GutterMarker, usize)> = BTreeMap::new();
    for m in markers {
        let Some((vis_idx, _)) = plan.visible_range_for_source_lines(m.line, m.line) else {
            continue;
        };
        winners
            .entry((m.line, m.lane))
            .and_modify(|(cur, _)| {
                if m.priority > cur.priority {
                    *cur = m;
                }
            })
            .or_insert((m, vis_idx));
    }
    let mut out = Vec::with_capacity(winners.len());
    for ((line, lane), (marker, vis_idx)) in winners {
        let Some((y, _, first_subrow_h)) = plan.visible_line_bounds(vis_idx) else {
            continue;
        };
        if !y.is_finite() || !first_subrow_h.is_finite() || first_subrow_h <= 0.0 {
            continue;
        }
        out.push(PlacedMarker {
            marker,
            line,
            lane,
            first_line: plan.first_line,
            line_number: plan.first_line.saturating_add(line),
            y,
            height: first_subrow_h,
        });
    }
    out
}

pub(in crate::code_editor) fn marker_anchor_key(
    prefix: Option<&str>,
    first_line: usize,
    lane: u8,
    line: usize,
) -> String {
    match (prefix.filter(|s| !s.is_empty()), first_line > 1) {
        (Some(p), true) => format!("{p}-l{first_line}-gutter-marker-{lane}-{line}"),
        (Some(p), false) => format!("{p}-gutter-marker-{lane}-{line}"),
        (None, true) => format!("l{first_line}-gutter-marker-{lane}-{line}"),
        (None, false) => format!("gutter-marker-{lane}-{line}"),
    }
}

/// Builds pinned marker buttons (when `on_press` is set) or labeled images (when unset) aligned to
/// each resolved marker's first visual row and lane slot.
#[allow(clippy::too_many_arguments)]
pub(in crate::code_editor) fn build_marker_controls(
    k: &Kit,
    placed: &[PlacedMarker<'_>],
    style: TextStyle,
    pad_y: f32,
    first_line: usize,
    key_prefix: Option<&str>,
    on_press: Option<&MarkerPressFn>,
    block_pointer: bool,
    disabled: bool,
) -> Vec<El> {
    let glyph_size = (style.size * 0.9).clamp(11.0, 14.0);
    let mut out = Vec::with_capacity(placed.len());
    for pm in placed {
        let m = pm.marker;
        let m_disabled = disabled || m.disabled;
        let has_handler = on_press.is_some();
        let interactive = !m_disabled && has_handler;
        let anchor_key = marker_anchor_key(key_prefix, first_line, pm.lane, pm.line);
        let label = m
            .label
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .map_or_else(|| format!("Marker at line {}", pm.line_number), str::to_owned);
        let tint = m.color.unwrap_or_else(|| m.tone.color(k));
        let x = MARKER_EDGE_INSET + (pm.lane as f32) * MARKER_LANE_WIDTH;
        let mut node = el()
            .key(anchor_key.clone())
            .role(if has_handler { "button" } else { "image" })
            .label(label)
            .focusable(interactive)
            .disabled(m_disabled)
            .pin(Some(x), Some(pad_y + pm.y), None, None)
            .size(MARKER_LANE_WIDTH, pm.height)
            .center()
            .radius(k.radius_xs().min(2.0))
            .motion(Spring::NONE)
            .motion_intent(MotionIntent::STEP)
            .transition(rune::Transition::none())
            .child(icon(m.glyph.clone(), glyph_size).color(tint).a11y_hidden());
        if m.disabled && !disabled {
            node = k.disabled_dim(node, true);
        }
        if let Some(help) = m.help.as_deref().filter(|s| !s.trim().is_empty()) {
            node = node.help(help).help_side(Side::Bottom);
        }
        if !m_disabled && let Some(cb) = on_press {
            let cb = cb.clone();
            let ev = MarkerEvent { id: m.id.clone(), line: pm.line, anchor_key };
            node =
                k.focus_ring(node, 2.0, -2.0).press_on_return().cursor(Cursor::Pointer).hover_fill(k.c.hover).on_press(
                    TxHandler::from_erased(move |s, tx| {
                        cb(s, ev.clone(), tx);
                    }),
                );
        } else if !disabled && block_pointer {
            node = node.hit().preserve_focus_on_press(true).cursor(Cursor::Default);
            // `.hit()` only claims primary presses for `role("button")`; static `role("image")`
            // markers attach a no-op drag handler so clicks cannot fall through to the gutter's
            // press/selection drag handler without advertising `Action::Click` or `role("button")`.
            if !has_handler {
                node = node.on_drag_any(|_, tx| tx.live_only());
            }
        }
        out.push(node);
    }
    out
}
