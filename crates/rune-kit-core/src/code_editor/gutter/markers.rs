//! Generic gutter markers ([`GutterMarker`], [`MarkerTone`], [`MarkerEvent`], [`MARKER_LANE_WIDTH`])
//! shared by [`CodeEditor`](crate::code_editor::CodeEditor),
//! [`CodeView`](crate::code_editor::CodeView), and
//! [`LineNumberGutter`](crate::code_editor::LineNumberGutter).

use std::rc::Rc;

use rune::{
    Color, Cursor, El, IconSource, MotionIntent, Side, Spring, StateAccess, TextStyle, Tx, TxHandler, el, icon,
};

use super::fills::{StackBuf, StackKey};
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
    let mut entries: Vec<(usize, u8, usize, usize, &'a GutterMarker)> = Vec::new();
    for (seq, m) in markers.iter().enumerate() {
        let Some((vis_idx, _)) = plan.visible_range_for_source_lines(m.line, m.line) else {
            continue;
        };
        entries.push((m.line, m.lane, vis_idx, seq, m));
    }
    if entries.is_empty() {
        return Vec::new();
    }
    if entries.len() > 1 {
        // Include input index so unstable heapsort (>20 entries) preserves first-marker tie-breaking.
        rune_core::sort::small_sort_unstable_by(&mut entries, |a, b| {
            (a.0, a.1, a.3) < (b.0, b.1, b.3)
        });
        let mut write = 0usize;
        for read in 1..entries.len() {
            if entries[read].0 == entries[write].0 && entries[read].1 == entries[write].1 {
                if entries[read].4.priority > entries[write].4.priority {
                    entries[write].4 = entries[read].4;
                }
            } else {
                write += 1;
                if write != read {
                    entries[write] = entries[read];
                }
            }
        }
        entries.truncate(write + 1);
    }
    let mut out = Vec::with_capacity(entries.len());
    for (line, lane, vis_idx, _, marker) in entries {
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
            line_number: plan.first_line.saturating_add(line),
            y,
            height: first_subrow_h,
        });
    }
    out
}

/// Stack-backed marker anchor key with a lossless heap fallback for unusually long user prefixes.
/// `96` bytes holds every unprefixed key through `u64::MAX` (`<= 60` B) and typical prefixed keys
/// without heap allocation.
enum MarkerAnchorKey {
    Inline(StackBuf<96>),
    Owned(String),
}

impl MarkerAnchorKey {
    #[inline]
    fn as_str(&self) -> &str {
        match self {
            Self::Inline(buf) => buf.as_str(),
            Self::Owned(s) => s.as_str(),
        }
    }

    #[inline]
    fn into_string(self) -> String {
        match self {
            Self::Inline(buf) => buf.as_str().to_owned(),
            Self::Owned(s) => s,
        }
    }
}

fn format_marker_anchor_key(prefix: Option<&str>, first_line: usize, lane: u8, line: usize) -> MarkerAnchorKey {
    let lane_usize = usize::from(lane);
    let prefix = prefix.filter(|s| !s.is_empty());
    let mut buf = StackBuf::<96>::new();
    let fits = match prefix {
        Some(p) => {
            buf.try_push_str("gutter-marker-p")
                && buf.try_push_usize(p.len())
                && buf.try_push_str(":")
                && buf.try_push_str(p)
                && buf.try_push_str(":l")
                && buf.try_push_usize(first_line)
                && buf.try_push_str(":")
                && buf.try_push_usize(lane_usize)
                && buf.try_push_str(":")
                && buf.try_push_usize(line)
        }
        None => {
            buf.try_push_str("gutter-marker-l")
                && buf.try_push_usize(first_line)
                && buf.try_push_str(":")
                && buf.try_push_usize(lane_usize)
                && buf.try_push_str(":")
                && buf.try_push_usize(line)
        }
    };
    if fits {
        return MarkerAnchorKey::Inline(buf);
    }
    MarkerAnchorKey::Owned(match prefix {
        Some(p) => format!("gutter-marker-p{}:{p}:l{first_line}:{lane}:{line}", p.len()),
        None => format!("gutter-marker-l{first_line}:{lane}:{line}"),
    })
}

#[cfg(test)]
pub(in crate::code_editor) fn marker_anchor_key(
    prefix: Option<&str>,
    first_line: usize,
    lane: u8,
    line: usize,
) -> String {
    format_marker_anchor_key(prefix, first_line, lane, line).into_string()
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
        let anchor_key = format_marker_anchor_key(key_prefix, first_line, pm.lane, pm.line);
        let fallback_label;
        let label = match m.label.as_deref().filter(|s| !s.trim().is_empty()) {
            Some(custom) => custom,
            None => {
                fallback_label = StackKey::prefixed("Marker at line ", pm.line_number);
                fallback_label.as_str()
            }
        };
        let tint = m.color.unwrap_or_else(|| m.tone.color(k));
        let x = MARKER_EDGE_INSET + (pm.lane as f32) * MARKER_LANE_WIDTH;
        let mut node = el()
            .key(anchor_key.as_str())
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
            let ev = MarkerEvent { id: m.id.clone(), line: pm.line, anchor_key: anchor_key.into_string() };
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

#[cfg(test)]
mod tests {
    use rune::{Env, Runtime};

    use super::{
        GutterMarker, Kit, MarkerAnchorKey, MarkerEvent, PlacedMarker, build_marker_controls, el, erase_marker_press,
        format_marker_anchor_key, marker_anchor_key,
    };

    #[test]
    fn marker_keys_and_labels_match_formatted_strings_across_boundaries() {
        let long_prefix = "p".repeat(120);
        for line in (0..=200usize).chain([1000, usize::MAX]) {
            for (prefix, first_line, lane, expect_inline) in [
                (None, 1usize, 0u8, true),
                (Some(""), 1, 0, true),
                (Some("ed"), 101, 2, true),
                (Some("é:l1"), 0, u8::MAX, true),
                (Some(long_prefix.as_str()), 1, 0, false),
            ] {
                let got = format_marker_anchor_key(prefix, first_line, lane, line);
                let expected = match prefix.filter(|s| !s.is_empty()) {
                    Some(p) => format!("gutter-marker-p{}:{p}:l{first_line}:{lane}:{line}", p.len()),
                    None => format!("gutter-marker-l{first_line}:{lane}:{line}"),
                };
                assert_eq!(got.as_str(), expected);
                assert_eq!(marker_anchor_key(prefix, first_line, lane, line), expected);
                if expect_inline {
                    assert!(matches!(got, MarkerAnchorKey::Inline(_)), "expected inline for {expected:?}");
                } else {
                    assert!(matches!(got, MarkerAnchorKey::Owned(_)), "expected owned fallback for len={}", expected.len());
                }
            }
        }
        let max_unprefixed = format_marker_anchor_key(None, usize::MAX, u8::MAX, usize::MAX);
        assert!(matches!(max_unprefixed, MarkerAnchorKey::Inline(_)));
        assert_eq!(max_unprefixed.as_str(), format!("gutter-marker-l{}:{}:{}", usize::MAX, u8::MAX, usize::MAX));

        let k = Kit::neutral(true);
        let glyph = k.glyph.triangle_right;
        let cb = erase_marker_press(|_: &mut (), _, _| {});
        let lines: Vec<usize> = (0..=200).chain([1000, usize::MAX]).collect();
        let markers: Vec<GutterMarker> = lines.iter().map(|&n| GutterMarker::new("m", n, glyph)).collect();
        let placed: Vec<PlacedMarker<'_>> = markers
            .iter()
            .zip(&lines)
            .map(|(marker, &n)| PlacedMarker { marker, line: n, lane: 0, line_number: n, y: 0.0, height: 18.0 })
            .collect();
        for (on_press, disabled) in [(None, false), (Some(&cb), false), (Some(&cb), true)] {
            let nodes = build_marker_controls(&k, &placed, k.ty.mono, 0.0, 1, Some("ed"), on_press, true, disabled);
            assert_eq!(nodes.len(), lines.len());
            for (node, &n) in nodes.iter().zip(&lines) {
                assert_eq!(node.key_ref(), Some(format!("gutter-marker-p2:ed:l1:0:{n}").as_str()));
                assert_eq!(node.label_ref(), Some(format!("Marker at line {n}").as_str()));
            }
        }
    }

    #[test]
    fn marker_controls_interactive_disabled_and_readonly_events() {
        let mut rt = Runtime::new(
            Vec::<MarkerEvent>::new(),
            |_, _| {
                let k = Kit::neutral(true);
                let g = k.glyph.triangle_right;
                let long_prefix = "p".repeat(120);
                let cb = erase_marker_press(|s: &mut Vec<MarkerEvent>, ev, _| s.push(ev));
                let m_int = GutterMarker::new("int-64", 64, g);
                let m_ws = GutterMarker::new("ws-1000", 1000, g).label("  \t ");
                let m_dis = GutterMarker::new("dis-65", 65, g).disabled(true);
                let m_long = GutterMarker::new("long-1", 1, g).label("Keep me").lane(2);
                let m_ro = GutterMarker::new("ro-0", 0, g);
                let m_gdis = GutterMarker::new("gdis-2", 2, g);
                let mut nodes = build_marker_controls(
                    &k,
                    &[
                        PlacedMarker { marker: &m_int, line: 64, lane: 0, line_number: 65, y: 0.0, height: 20.0 },
                        PlacedMarker { marker: &m_ws, line: 1000, lane: 0, line_number: 1001, y: 20.0, height: 20.0 },
                        PlacedMarker { marker: &m_dis, line: 65, lane: 0, line_number: 66, y: 40.0, height: 20.0 },
                    ],
                    k.ty.mono,
                    0.0,
                    1,
                    Some("ed"),
                    Some(&cb),
                    true,
                    false,
                );
                nodes.extend(build_marker_controls(
                    &k,
                    &[PlacedMarker { marker: &m_long, line: 1, lane: 2, line_number: 2, y: 60.0, height: 20.0 }],
                    k.ty.mono,
                    0.0,
                    1,
                    Some(long_prefix.as_str()),
                    Some(&cb),
                    true,
                    false,
                ));
                nodes.extend(build_marker_controls(
                    &k,
                    &[PlacedMarker { marker: &m_ro, line: 0, lane: 0, line_number: 1, y: 80.0, height: 20.0 }],
                    k.ty.mono,
                    0.0,
                    1,
                    None,
                    None,
                    true,
                    false,
                ));
                nodes.extend(build_marker_controls(
                    &k,
                    &[PlacedMarker { marker: &m_gdis, line: 2, lane: 0, line_number: 3, y: 100.0, height: 20.0 }],
                    k.ty.mono,
                    0.0,
                    1,
                    Some("ed"),
                    Some(&cb),
                    true,
                    true,
                ));
                el().size(400.0, 200.0).children(nodes)
            },
            (400.0, 200.0),
            Env::new(true, 1.0),
        );
        rt.frame(0.0);
        rt.settle_all();
        rt.frame(1.0 / 60.0);

        let find = |rt: &Runtime<Vec<MarkerEvent>>, key: &str| {
            rt.elements()
                .into_iter()
                .find(|e| e.key.as_deref() == Some(key) && !e.exiting)
                .unwrap_or_else(|| panic!("missing marker {key:?}"))
        };
        let click = |rt: &mut Runtime<Vec<MarkerEvent>>, key: &str| {
            let r = find(rt, key).rect;
            let (cx, cy) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
            rt.pointer_move(cx, cy);
            rt.frame(1.0 / 60.0);
            rt.pointer_down(cx, cy);
            rt.frame(1.0 / 60.0);
            rt.pointer_up(cx, cy);
            rt.frame(0.0);
            rt.settle_all();
            rt.frame(1.0 / 60.0);
        };

        let long_key = format!("gutter-marker-p120:{}:l1:2:1", "p".repeat(120));
        for (key, role, label, focusable, disabled) in [
            ("gutter-marker-p2:ed:l1:0:64", "button", "Marker at line 65", true, false),
            ("gutter-marker-p2:ed:l1:0:1000", "button", "Marker at line 1001", true, false),
            ("gutter-marker-p2:ed:l1:0:65", "button", "Marker at line 66", false, true),
            (long_key.as_str(), "button", "Keep me", true, false),
            ("gutter-marker-l1:0:0", "image", "Marker at line 1", false, false),
            ("gutter-marker-p2:ed:l1:0:2", "button", "Marker at line 3", false, true),
        ] {
            let info = find(&rt, key);
            assert_eq!(info.role, role, "key={key}");
            assert_eq!(info.label.as_deref(), Some(label), "key={key}");
            assert_eq!(info.focusable, focusable, "key={key}");
            assert_eq!(info.disabled, disabled, "key={key}");
        }

        click(&mut rt, "gutter-marker-p2:ed:l1:0:65");
        click(&mut rt, "gutter-marker-l1:0:0");
        click(&mut rt, "gutter-marker-p2:ed:l1:0:2");
        assert!(rt.state.is_empty(), "disabled and read-only markers must not emit MarkerEvent");

        click(&mut rt, "gutter-marker-p2:ed:l1:0:64");
        click(&mut rt, "gutter-marker-p2:ed:l1:0:1000");
        click(&mut rt, long_key.as_str());
        assert_eq!(
            rt.state,
            vec![
                MarkerEvent { id: "int-64".into(), line: 64, anchor_key: "gutter-marker-p2:ed:l1:0:64".into() },
                MarkerEvent { id: "ws-1000".into(), line: 1000, anchor_key: "gutter-marker-p2:ed:l1:0:1000".into() },
                MarkerEvent { id: "long-1".into(), line: 1, anchor_key: long_key },
            ]
        );
    }
}
