//! Headless scroll bar primitives: pure thumb geometry, track-page / drag-to-offset mapping,
//! row-pitch drag steering, and WAI-ARIA `scrollbar` attribute wiring.

use rune::{El, Orientation, ScrollPos};

use crate::nonblank;

/// Rest duration (seconds) after which a thumb drag move counts as a fine nudge (100 ms).
pub const NUDGE_REST_SECS: f64 = 0.1;

/// Resolved position and length of a scroll bar thumb along its track, in logical points.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ThumbGeometry {
    /// Distance from the start of the track to the start of the thumb, in points.
    pub offset: f32,
    /// Length of the thumb along the track, in points.
    pub length: f32,
}

impl ThumbGeometry {
    /// Maximum distance the thumb's leading edge can travel along a track of length `track_len`.
    pub fn travel(self, track_len: f32) -> f32 {
        (track_len - self.length).max(0.0)
    }

    /// Whether track coordinate `pos` (from the track's start) falls inside `[offset, offset + length]`.
    pub fn contains(self, pos: f32) -> bool {
        (self.offset..=self.offset + self.length).contains(&pos)
    }
}

fn nonneg_finite(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

fn nonneg_finite_f64(v: f64) -> f64 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Computes the thumb's start offset and length along a track `track_len` points long.
///
/// When `device_pixels > 0.0`, snaps length and position to whole device pixels following
/// Chromium's `ScrollbarTheme` rules: length rounded, position truncated, and a thumb that has
/// moved less than one device pixel past the start nudged to one pixel in.
pub fn thumb_geometry(
    shown: f32,
    max: f32,
    offset: f32,
    track_len: f32,
    min_thumb: f32,
    device_pixels: f32,
) -> ThumbGeometry {
    let shown = nonneg_finite(shown);
    let max = nonneg_finite(max);
    let offset = nonneg_finite(offset);
    let track_len = nonneg_finite(track_len);
    let min_thumb = nonneg_finite(min_thumb);
    let total = (f64::from(shown) + f64::from(max)).max(1.0);
    if device_pixels.is_finite() && device_pixels > 0.0 && (track_len * device_pixels).is_finite() {
        let track = (track_len * device_pixels).round();
        let len = ((f64::from(track) * f64::from(shown) / total) as f32)
            .round()
            .max((min_thumb * device_pixels).round())
            .min(track);
        let pos = if max > 0.0 {
            (track - len) * (offset / max).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let pos = if pos > 0.0 && pos < 1.0 { 1.0 } else { pos.trunc() };
        let snapped = ThumbGeometry { offset: pos / device_pixels, length: len / device_pixels };
        if snapped.offset.is_finite() && snapped.length.is_finite() {
            return snapped;
        }
    }
    let len = ((f64::from(track_len) * f64::from(shown) / total) as f32)
        .max(min_thumb)
        .min(track_len);
    let top = if max > 0.0 {
        (track_len - len) * (offset / max).clamp(0.0, 1.0)
    } else {
        0.0
    };
    ThumbGeometry { offset: top, length: len }
}

/// Computes [`ThumbGeometry`] from a [`ScrollPos`] along `axis` (`0` horizontal, `1` vertical).
pub fn thumb_along(
    pos: ScrollPos,
    track_len: f32,
    min_thumb: f32,
    axis: usize,
    device_pixels: f32,
) -> ThumbGeometry {
    if axis >= 2 {
        return ThumbGeometry::default();
    }
    thumb_geometry(pos.viewport[axis], pos.max[axis], pos.offset[axis], track_len, min_thumb, device_pixels)
}

/// Maps a desired thumb leading-edge `thumb_offset` on a track `track_len` points long back to
/// a clamped content scroll offset in `0.0..=max`.
///
/// Returns `current_offset` unchanged when the thumb fills the track (`travel <= 0.0`).
pub fn offset_from_thumb(
    shown: f32,
    max: f32,
    current_offset: f32,
    track_len: f32,
    thumb_offset: f32,
    min_thumb: f32,
    device_pixels: f32,
) -> f32 {
    let current = if current_offset.is_finite() { current_offset } else { 0.0 };
    let track_len = nonneg_finite(track_len);
    let max = nonneg_finite(max);
    let travel = track_len
        - thumb_geometry(shown, max, current, track_len, min_thumb, device_pixels).length;
    if !travel.is_finite() || travel <= 0.0 {
        return current;
    }
    if !thumb_offset.is_finite() {
        return current.clamp(0.0, max);
    }
    let next = f64::from(thumb_offset) / f64::from(travel) * f64::from(max);
    if !next.is_finite() {
        return current.clamp(0.0, max);
    }
    (next as f32).clamp(0.0, max)
}

/// Maps a desired thumb leading-edge `thumb_offset` back to a clamped scroll offset along `axis`
/// (`0` horizontal, `1` vertical) of `pos`.
pub fn offset_along(
    pos: ScrollPos,
    track_len: f32,
    thumb_offset: f32,
    min_thumb: f32,
    axis: usize,
    device_pixels: f32,
) -> f32 {
    if axis >= 2 {
        return 0.0;
    }
    offset_from_thumb(
        pos.viewport[axis],
        pos.max[axis],
        pos.offset[axis],
        track_len,
        thumb_offset,
        min_thumb,
        device_pixels,
    )
}

/// Computes `(track_length, shows)` for a scroll bar on a viewport of size `viewport` and
/// maximum scroll offset `max`, subtracting leading `top`, symmetrical `inset`, far-end `corner`
/// clearance, and both end `arrow` buttons.
pub fn track_length(
    viewport: f32,
    max: f32,
    top: f32,
    inset: f32,
    corner: f32,
    arrow: f32,
    min_thumb: f32,
) -> (f32, bool) {
    let len = viewport - top - 2.0 * inset - corner - 2.0 * arrow;
    (len, max > 0.5 && len >= min_thumb)
}

/// Outcome of pressing the track or thumb at a local coordinate along the track.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackPressAction {
    /// Page toward the press (`-1` toward start, `1` toward end).
    Page { toward: i32 },
    /// Jump so the thumb centres on the press and begin dragging with `grab`.
    Jump { offset: f32, grab: f32 },
    /// Begin dragging the thumb caught `grab` points past its leading edge.
    GrabThumb { offset: f32, grab: f32 },
}

/// Classifies a pointer press at `pos` along the track against `thumb`.
///
/// When `pos` lies inside `thumb`, returns [`TrackPressAction::GrabThumb`] preserving the caught
/// point. Otherwise, returns [`TrackPressAction::Jump`] if `jump` is true, or
/// [`TrackPressAction::Page`] toward the press if `jump` is false.
pub fn classify_track_press(
    pos: f32,
    thumb: ThumbGeometry,
    jump: bool,
    map_offset: impl FnOnce(f32) -> f32,
) -> TrackPressAction {
    if thumb.contains(pos) {
        let grab = pos - thumb.offset;
        TrackPressAction::GrabThumb { offset: map_offset(pos - grab), grab }
    } else if jump {
        let grab = thumb.length * 0.5;
        TrackPressAction::Jump { offset: map_offset(pos - grab), grab }
    } else {
        TrackPressAction::Page { toward: if pos < thumb.offset { -1 } else { 1 } }
    }
}

/// Quarter-row steered offset for a continuous thumb drag or fine nudge.
///
/// - When `pitch <= 0.0`, or at exact ends (`0.0` or `max`), returns `to`.
/// - After resting `dt >= NUDGE_REST_SECS`, moves by the exact raw delta `to - last_to` from
///   `shown`, preserving any sub-row offset so fine 1 px nudges do not trigger a catch-up jump.
/// - During continuous dragging, steps under `0.5 * pitch` move linearly; larger steps snap to
///   `(round(|to - shown| / pitch - 0.25) + 0.25) * pitch` in the drag direction.
pub fn steer_drag(shown: f32, to: f32, last_to: f32, dt: f64, max: f32, pitch: f32) -> f32 {
    let max = nonneg_finite(max);
    let shown = if shown.is_finite() { shown.clamp(0.0, max) } else { 0.0 };
    if !to.is_finite() {
        return shown;
    }
    let to = to.clamp(0.0, max);
    if !pitch.is_finite() || pitch <= 0.0 || to <= 0.0 || to >= max {
        return to;
    }
    if dt >= NUDGE_REST_SECS {
        let last_to = if last_to.is_finite() { last_to } else { to };
        let next = f64::from(shown) + (f64::from(to) - f64::from(last_to));
        return next.clamp(0.0, f64::from(max)) as f32;
    }
    let delta = to - shown;
    if delta.abs() < 0.5 * pitch {
        return to;
    }
    let step = ((delta.abs() / pitch - 0.25).round() + 0.25) * pitch;
    (shown + step.copysign(delta)).clamp(0.0, max)
}

/// Quarter-row steered page step when `0.9 * visible` holds at least one row of `pitch`;
/// `None` falls back to the linear `0.9 * visible` page step.
pub fn page_step(visible: f32, pitch: f32) -> Option<f32> {
    let raw = visible * 0.9;
    if pitch > 0.0 && raw >= pitch {
        Some(((raw / pitch - 0.25).round() + 0.25) * pitch)
    } else {
        None
    }
}

/// Next clamped scroll offset after paging by one step (`toward`: `-1` toward start, `1` toward end).
pub fn page_offset(current: f32, max: f32, visible: f32, pitch: f32, toward: i32) -> f32 {
    let max = nonneg_finite(max);
    let current = if current.is_finite() { current.clamp(0.0, max) } else { 0.0 };
    let visible = nonneg_finite(visible);
    let pitch = if pitch.is_finite() { pitch } else { 0.0 };
    let step = page_step(visible, pitch)
        .filter(|s| s.is_finite())
        .unwrap_or_else(|| (visible * 0.9).max(1.0));
    let next = f64::from(current) + f64::from(step) * f64::from(toward);
    if next.is_finite() {
        next.clamp(0.0, f64::from(max)) as f32
    } else {
        current
    }
}

/// WAI-ARIA `scrollbar` attribute descriptor (`aria-orientation`, `aria-valuenow`,
/// `aria-valuemin`, `aria-valuemax`, `aria-controls`, and optional `aria-label`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScrollBarAria<'a> {
    pub orientation: Orientation,
    pub value_now: f64,
    pub value_min: f64,
    pub value_max: f64,
    pub controls: Option<&'a str>,
    pub label: Option<&'a str>,
}

impl<'a> ScrollBarAria<'a> {
    /// Creates an ARIA descriptor spanning `0.0..=value_max` at `value_now`.
    pub fn new(orientation: Orientation, value_now: f64, value_max: f64) -> Self {
        let value_max = nonneg_finite_f64(value_max);
        let value_now = if value_now.is_finite() { value_now.clamp(0.0, value_max) } else { 0.0 };
        Self {
            orientation,
            value_now,
            value_min: 0.0,
            value_max,
            controls: None,
            label: None,
        }
    }

    /// Creates an ARIA descriptor from a viewport's [`ScrollPos`] along `orientation`.
    pub fn from_scroll_pos(pos: ScrollPos, orientation: Orientation) -> Self {
        let axis = match orientation {
            Orientation::Horizontal => 0,
            Orientation::Vertical => 1,
        };
        let max = f64::from(nonneg_finite(pos.max[axis]));
        let now = if pos.offset[axis].is_finite() {
            f64::from(pos.offset[axis]).clamp(0.0, max)
        } else {
            0.0
        };
        Self::new(orientation, now, max)
    }

    /// Overrides `aria-valuemin` (default `0.0`).
    pub fn value_min(mut self, min: f64) -> Self {
        self.value_min = min;
        self
    }

    /// Sets `aria-controls` to the controlled scroll viewport's element key.
    pub fn controls(mut self, key: &'a str) -> Self {
        self.controls = Some(key);
        self
    }

    /// Sets `aria-label` on the scrollbar element.
    pub fn label(mut self, label: &'a str) -> Self {
        self.label = Some(label);
        self
    }

    /// Applies these WAI-ARIA attributes onto `el`.
    pub fn apply(self, el: El) -> El {
        aria_scroll_bar(el, self)
    }
}

/// Decorates `el` with `role="scrollbar"`, `aria-orientation`, `aria-valuenow`/`min`/`max`,
/// optional `aria-controls`, and optional `aria-label`.
pub fn aria_scroll_bar(el: El, spec: ScrollBarAria<'_>) -> El {
    let mut e = el
        .role("scrollbar")
        .orientation(spec.orientation)
        .range_value(spec.value_now, spec.value_min, spec.value_max);
    if let Some(ctrl) = spec.controls.and_then(nonblank) {
        e = e.controls(ctrl);
    }
    if let Some(label) = spec.label.and_then(nonblank) {
        e = e.label(label);
    }
    e
}

#[cfg(test)]
mod tests {
    use rune::{Cx, El, Env, Orientation, Runtime, ScrollPos, el};

    use super::*;

    fn find_a11y<'a>(v: &'a rune::rune_json::Value, key: &str) -> Option<&'a rune::rune_json::Value> {
        if v["key"] == key {
            return Some(v);
        }
        v["children"].as_array()?.iter().find_map(|c| find_a11y(c, key))
    }

    #[test]
    fn thumb_geometry_scales_clamps_and_round_trips_offset() {
        let g = thumb_geometry(200.0, 600.0, 300.0, 200.0, 24.0, 0.0);
        assert!((g.length - 50.0).abs() < 1e-4);
        assert!((g.offset - 75.0).abs() < 1e-4);
        let back = offset_from_thumb(200.0, 600.0, 0.0, 200.0, g.offset, 24.0, 0.0);
        assert!((back - 300.0).abs() < 1e-3);

        // Minimum thumb clamping when content is huge.
        let tiny = thumb_geometry(100.0, 10_000.0, 10_000.0, 200.0, 30.0, 0.0);
        assert_eq!(tiny.length, 30.0);
        assert_eq!(tiny.offset, 170.0);

        // No travel preserves current offset.
        assert_eq!(offset_from_thumb(200.0, 0.0, 42.0, 200.0, 10.0, 24.0, 0.0), 42.0);
    }

    #[test]
    fn thumb_geometry_device_pixel_snapping_nudges_subpixel_scroll() {
        let g = thumb_geometry(200.0, 1000.0, 1.0, 200.0, 20.0, 2.0);
        // Sub-pixel non-zero scroll snaps to 1 device pixel (0.5 pt at 2x).
        assert_eq!(g.offset, 0.5);
        assert_eq!((g.length * 2.0).fract(), 0.0);
    }

    #[test]
    fn track_length_and_press_classification() {
        assert_eq!(track_length(200.0, 100.0, 20.0, 4.0, 12.0, 16.0, 24.0), (128.0, true));
        assert_eq!(track_length(200.0, 0.4, 0.0, 0.0, 0.0, 0.0, 24.0), (200.0, false));
        assert_eq!(track_length(40.0, 100.0, 0.0, 10.0, 0.0, 0.0, 24.0), (20.0, false));

        let thumb = ThumbGeometry { offset: 50.0, length: 40.0 };
        assert_eq!(
            classify_track_press(65.0, thumb, false, |t| t * 2.0),
            TrackPressAction::GrabThumb { offset: 100.0, grab: 15.0 }
        );
        assert_eq!(
            classify_track_press(20.0, thumb, false, |t| t),
            TrackPressAction::Page { toward: -1 }
        );
        assert_eq!(
            classify_track_press(110.0, thumb, false, |t| t),
            TrackPressAction::Page { toward: 1 }
        );
        assert_eq!(
            classify_track_press(100.0, thumb, true, |t| t * 4.0),
            TrackPressAction::Jump { offset: 320.0, grab: 20.0 }
        );
    }

    #[test]
    fn steer_drag_and_page_step_match_quarter_row_rules() {
        assert_eq!(steer_drag(10.0, 0.0, 10.0, 0.016, 500.0, 20.0), 0.0);
        assert_eq!(steer_drag(10.0, 500.0, 490.0, 0.016, 500.0, 20.0), 500.0);
        assert_eq!(steer_drag(13.0, 50.0, 48.0, 0.2, 500.0, 20.0), 15.0);
        assert_eq!(steer_drag(10.0, 15.0, 10.0, 0.016, 500.0, 20.0), 15.0);
        assert_eq!(steer_drag(0.0, 22.0, 0.0, 0.016, 500.0, 20.0), 25.0);

        assert_eq!(page_step(20.0, 25.0), None);
        assert_eq!(page_step(100.0, 20.0), Some(85.0));
        assert_eq!(page_offset(40.0, 200.0, 100.0, 20.0, 1), 125.0);
        assert_eq!(page_offset(40.0, 200.0, 100.0, 20.0, -1), 0.0);
    }

    #[test]
    fn aria_scroll_bar_wires_role_orientation_range_and_controls() {
        fn view(_: &(), _: &mut Cx<()>) -> El {
            let mut pos = ScrollPos::default();
            pos.viewport = [300.0, 200.0];
            pos.max = [120.0, 600.0];
            pos.offset = [0.0, 150.0];
            let sb = ScrollBarAria::from_scroll_pos(pos, Orientation::Vertical)
                .controls("content-viewport")
                .label("Document scroll")
                .apply(el().key("sb").size(12.0, 200.0));
            el().child(el().key("content-viewport").size(280.0, 200.0)).child(sb)
        }

        let mut rt = Runtime::new((), view, (320.0, 220.0), Env::new(true, 1.0));
        rt.frame(0.0);
        let tree = rt.accessibility_json();
        let node = find_a11y(&tree, "sb").expect("scrollbar node");
        assert_eq!(node["role"], "scroll-bar");
        assert_eq!(node["orientation"], "vertical");
        assert_eq!(node["name"], "Document scroll");
        assert_eq!(node["controls"], rune::rune_json::json!(["content-viewport"]));
        assert_eq!(node["range"], rune::rune_json::json!([150.0, 0.0, 600.0, null]));
    }

    #[test]
    fn scroll_bar_sanitizes_axis_and_non_finite_inputs() {
        let mut pos = ScrollPos::default();
        pos.viewport = [f32::NAN, f32::INFINITY];
        pos.max = [f32::NEG_INFINITY, f32::NAN];
        pos.offset = [f32::INFINITY, f32::NAN];
        assert_eq!(thumb_along(pos, 200.0, 20.0, 2, 1.0), ThumbGeometry::default());
        assert_eq!(thumb_along(pos, 200.0, 20.0, usize::MAX, 1.0), ThumbGeometry::default());
        assert_eq!(offset_along(pos, 200.0, 10.0, 20.0, 2, 1.0), 0.0);

        let g_inf = thumb_geometry(200.0, 600.0, 300.0, 200.0, 24.0, f32::INFINITY);
        assert!((g_inf.length - 50.0).abs() < 1e-4);
        assert!((g_inf.offset - 75.0).abs() < 1e-4);
        let g_ovf = thumb_geometry(200.0, 600.0, 300.0, 1e30, 24.0, 1e20);
        assert!(g_ovf.length.is_finite() && g_ovf.offset.is_finite());
        let g_nan = thumb_geometry(
            f32::NAN,
            f32::INFINITY,
            f32::NEG_INFINITY,
            f32::NAN,
            f32::NAN,
            f32::NAN,
        );
        assert_eq!(g_nan, ThumbGeometry::default());
        let g_max = thumb_geometry(f32::MAX, f32::MAX, f32::MAX, 200.0, 20.0, 1.0);
        assert!(g_max.length.is_finite() && g_max.offset.is_finite());

        assert_eq!(offset_from_thumb(0.0, -10.0, 0.0, 200.0, 10.0, 0.0, 0.0), 0.0);
        assert_eq!(offset_from_thumb(0.0, f32::NAN, 0.0, 200.0, 10.0, 0.0, 0.0), 0.0);
        assert_eq!(offset_from_thumb(200.0, 600.0, 15.0, 200.0, f32::NAN, 24.0, 0.0), 15.0);
        assert_eq!(offset_from_thumb(200.0, 600.0, 15.0, 200.0, f32::INFINITY, 24.0, 0.0), 15.0);
        assert_eq!(offset_from_thumb(200.0, 600.0, f32::NAN, f32::NAN, 10.0, 24.0, 0.0), 0.0);

        assert_eq!(steer_drag(10.0, f32::NAN, 10.0, 0.016, -5.0, 20.0), 0.0);
        assert_eq!(steer_drag(10.0, 50.0, 10.0, 0.016, f32::NAN, 20.0), 0.0);
        assert_eq!(steer_drag(10.0, f32::INFINITY, 10.0, 0.016, 500.0, 20.0), 10.0);
        assert_eq!(steer_drag(10.0, 50.0, 10.0, 0.016, 500.0, f32::NAN), 50.0);
        assert_eq!(steer_drag(10.0, 50.0, f32::NAN, 0.2, 500.0, 20.0), 10.0);

        assert!(page_offset(f32::NAN, f32::NAN, f32::INFINITY, f32::NAN, 1).is_finite());
        assert_eq!(page_offset(f32::NAN, -10.0, 100.0, 20.0, 1), 0.0);
        assert_eq!(page_offset(40.0, 200.0, f32::NAN, f32::INFINITY, 1), 41.0);

        let a = ScrollBarAria::new(Orientation::Vertical, f64::NAN, f64::INFINITY);
        assert_eq!((a.value_now, a.value_max), (0.0, 0.0));
        let b = ScrollBarAria::from_scroll_pos(pos, Orientation::Horizontal);
        assert_eq!((b.value_now, b.value_max), (0.0, 0.0));
        let c = ScrollBarAria::from_scroll_pos(pos, Orientation::Vertical);
        assert_eq!((c.value_now, c.value_max), (0.0, 0.0));
    }
}