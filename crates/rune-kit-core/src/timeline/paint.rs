//! Semantic theme snapshots and viewport-culled GPU [`Shape`] builders for the timeline ruler,
//! virtualized clip lanes, and playhead/snap overlay.

use std::collections::{BTreeSet, HashMap};

use rune::{Color, LineCap, Shape};

use super::math::{RulerTick, frame_to_x, visible_frame_range};
use super::types::{
    ClipId, ClipTone, Frame, TimelineClip, TimelineDragPreview, TimelineMarker, TimelineTrack,
    TrackId, sanitize_track_height,
};
use crate::Kit;

/// Semantic palette snapshot extracted from [`Kit`] so `Tx::live_only()` handlers can repaint
/// vector layers without borrowing `&Kit`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TimelineTheme {
    pub ruler_bg: Color,
    pub lane_even: Color,
    pub lane_odd: Color,
    pub lane_locked: Color,
    pub lane_divider: Color,
    pub grid_major: Color,
    pub grid_minor: Color,
    pub clip_neutral: Color,
    pub clip_accent: Color,
    pub clip_success: Color,
    pub clip_warning: Color,
    pub clip_danger: Color,
    pub clip_info: Color,
    pub clip_border: Color,
    pub clip_selected_border: Color,
    pub clip_hover_border: Color,
    pub clip_handle: Color,
    pub clip_ghost: Color,
    pub clip_ripple_outline: Color,
    pub clip_invalid_fill: Color,
    pub clip_invalid_border: Color,
    pub playhead: Color,
    pub snap_guide: Color,
    pub tick_major: Color,
    pub tick_minor: Color,
}

impl Default for TimelineTheme {
    fn default() -> Self {
        Self::from_kit(&Kit::neutral(true))
    }
}

impl TimelineTheme {
    /// Captures the active semantic colours from `kit`.
    pub(crate) fn from_kit(kit: &Kit) -> Self {
        Self {
            ruler_bg: kit.c.layer_01,
            lane_even: kit.c.bg_base,
            lane_odd: kit.c.layer_01,
            lane_locked: kit.alpha(kit.c.bg_deep, 0.45),
            lane_divider: kit.c.border_muted,
            grid_major: kit.alpha(kit.c.border_strong, 0.55),
            grid_minor: kit.alpha(kit.c.border_muted, 0.45),
            clip_neutral: kit.c.layer_03,
            clip_accent: kit.alpha(kit.c.icon_accent, 0.32),
            clip_success: kit.alpha(kit.c.success.icon, 0.32),
            clip_warning: kit.alpha(kit.c.warning.icon, 0.32),
            clip_danger: kit.alpha(kit.c.danger.icon, 0.32),
            clip_info: kit.alpha(kit.c.info.icon, 0.32),
            clip_border: kit.c.border_base,
            clip_selected_border: kit.c.border_focus,
            clip_hover_border: kit.c.border_strong,
            clip_handle: kit.alpha(kit.c.text_base, 0.55),
            clip_ghost: kit.alpha(kit.c.text_muted, 0.16),
            clip_ripple_outline: kit.c.info.icon,
            clip_invalid_fill: kit.alpha(kit.c.danger.icon, 0.38),
            clip_invalid_border: kit.c.danger.icon,
            playhead: kit.c.danger.icon,
            snap_guide: kit.c.warning.icon,
            tick_major: kit.c.text_muted,
            tick_minor: kit.c.border_strong,
        }
    }

    /// Resolves a semantic [`ClipTone`] to a clip body fill colour.
    pub(crate) fn clip_tone(&self, tone: ClipTone) -> Color {
        match tone {
            ClipTone::Neutral => self.clip_neutral,
            ClipTone::Accent => self.clip_accent,
            ClipTone::Success => self.clip_success,
            ClipTone::Warning => self.clip_warning,
            ClipTone::Danger => self.clip_danger,
            ClipTone::Info => self.clip_info,
        }
    }

    /// Resolves a semantic [`ClipTone`] to an opaque accent/marker colour.
    pub(crate) fn marker_tone(&self, tone: ClipTone) -> Color {
        match tone {
            ClipTone::Neutral => self.tick_major,
            ClipTone::Accent => self.clip_selected_border,
            ClipTone::Success => self.clip_success.alpha(0.95),
            ClipTone::Warning => self.snap_guide,
            ClipTone::Danger => self.playhead,
            ClipTone::Info => self.clip_ripple_outline,
        }
    }
}

/// Vertical viewport band for one visible [`TimelineTrack`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct TrackBand {
    pub track_index: usize,
    pub y: f32,
    pub height: f32,
}

/// Returns only the tracks whose vertical band intersects `[0.0, viewport_height]`.
pub(crate) fn visible_track_bands(
    tracks: &[TimelineTrack],
    scroll_y: f32,
    viewport_height: f32,
) -> Vec<TrackBand> {
    if !viewport_height.is_finite() || viewport_height <= 0.0 {
        return Vec::new();
    }
    let sy = if scroll_y.is_finite() { scroll_y.max(0.0) } else { 0.0 };
    let mut bands = Vec::with_capacity(tracks.len().min(32));
    let mut cursor_y = -sy;
    for (idx, track) in tracks.iter().enumerate() {
        let h = sanitize_track_height(track.height);
        let bottom = cursor_y + h;
        if bottom >= 0.0 && cursor_y <= viewport_height {
            bands.push(TrackBand { track_index: idx, y: cursor_y, height: h });
        }
        cursor_y = bottom;
        if cursor_y > viewport_height {
            break;
        }
    }
    bands
}

/// Inputs for building the virtualized time-ruler GPU [`Shape`].
pub(crate) struct RulerPaintInput<'a> {
    pub ticks: &'a [RulerTick],
    pub markers: &'a [TimelineMarker],
    pub scroll_frame: f64,
    pub px_per_frame: f64,
    pub width: f32,
    pub height: f32,
    pub playhead: Frame,
    pub theme: TimelineTheme,
}

/// Paints the time ruler background, adaptive culled ticks, markers, and playhead cap.
pub(crate) fn build_ruler_shape(mut buf: Shape, input: &RulerPaintInput<'_>) -> Shape {
    let w = input.width;
    let h = input.height;
    if !w.is_finite() || !h.is_finite() || w <= 0.0 || h <= 0.0 {
        return buf;
    }

    buf = buf.rect([0.0, 0.0, w, h], input.theme.ruler_bg);
    buf = buf.rect([0.0, (h - 1.0).max(0.0), w, 1.0], input.theme.lane_divider);

    for tick in input.ticks {
        let x = tick.x.round();
        if x < -1.0 || x > w + 1.0 {
            continue;
        }
        let (top, color) = if tick.major {
            ((h * 0.35).floor(), input.theme.tick_major)
        } else {
            ((h * 0.68).floor(), input.theme.tick_minor)
        };
        buf = buf.line([x, top], [x, h], 1.0, LineCap::Butt, color);
    }

    let (vis_start, vis_end) =
        visible_frame_range(input.scroll_frame, input.px_per_frame, w, 12.0);
    for marker in input.markers {
        if marker.frame < vis_start || marker.frame > vis_end {
            continue;
        }
        let mx = frame_to_x(marker.frame as f64, input.scroll_frame, input.px_per_frame);
        let color = input.theme.marker_tone(marker.tone);
        let top = (h - 9.0).max(2.0);
        buf = buf.fill(
            vec![[mx - 4.0, top], [mx + 4.0, top], [mx, h - 1.0]],
            color,
        );
    }

    let px = frame_to_x(input.playhead as f64, input.scroll_frame, input.px_per_frame);
    if px >= -8.0 && px <= w + 8.0 {
        buf = buf.fill(
            vec![[px - 5.5, 2.0], [px + 5.5, 2.0], [px + 5.5, 9.0], [px, 16.0], [px - 5.5, 9.0]],
            input.theme.playhead,
        );
    }

    buf
}

/// Inputs for building the virtualized track lanes & clips GPU [`Shape`].
pub(crate) struct LanesPaintInput<'a> {
    pub tracks: &'a [TimelineTrack],
    pub clips: &'a [TimelineClip],
    pub ticks: &'a [RulerTick],
    pub selected_clips: &'a BTreeSet<ClipId>,
    pub hovered_clip: Option<&'a ClipId>,
    pub preview: Option<&'a TimelineDragPreview>,
    pub scroll_frame: f64,
    pub scroll_y: f32,
    pub px_per_frame: f64,
    pub viewport: [f32; 2],
    pub theme: TimelineTheme,
}

/// Paints only the viewport-visible track lanes, grid lines, clips, trim handles, and preview
/// ghosts into `buf` without creating per-clip or per-tick UI elements.
pub(crate) fn build_lanes_shape(mut buf: Shape, input: &LanesPaintInput<'_>) -> Shape {
    let [vw, vh] = input.viewport;
    if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return buf;
    }

    let bands = visible_track_bands(input.tracks, input.scroll_y, vh);
    let mut track_band_map = (bands.len() > SMALL_LOOKUP_LIMIT && !input.clips.is_empty())
        .then(|| HashMap::with_capacity(bands.len()));

    for band in &bands {
        let track = &input.tracks[band.track_index];
        let bg = if band.track_index.is_multiple_of(2) {
            input.theme.lane_even
        } else {
            input.theme.lane_odd
        };
        buf = buf.rect([0.0, band.y, vw, band.height], bg);
        if track.locked {
            buf = buf.rect([0.0, band.y, vw, band.height], input.theme.lane_locked);
        }
        buf = buf.rect([0.0, band.y + band.height - 1.0, vw, 1.0], input.theme.lane_divider);
        if let Some(map) = &mut track_band_map {
            map.insert(&track.id, (band.y, band.height));
        }
    }

    for tick in input.ticks {
        let x = tick.x.round();
        if x < -1.0 || x > vw + 1.0 {
            continue;
        }
        let color = if tick.major { input.theme.grid_major } else { input.theme.grid_minor };
        buf = buf.line([x, 0.0], [x, vh], 1.0, LineCap::Butt, color);
    }

    if bands.is_empty() || input.clips.is_empty() {
        return buf;
    }

    let track_bands = match track_band_map {
        Some(map) => TrackBands::Map(map),
        None => TrackBands::Inline { tracks: input.tracks, bands: &bands },
    };

    let (vis_start, vis_end) =
        visible_frame_range(input.scroll_frame, input.px_per_frame, vw, 8.0);

    let overrides = ClipOverrides::from_preview(input.preview);
    let preview_invalid = input.preview.is_some_and(|p| p.rejection.is_some());

    for clip in input.clips {
        let ov = overrides.get(&clip.id);

        // Paint original ghost when clip is actively previewed at a different position/duration.
        if ov.is_some()
            && clip.end() >= vis_start
            && clip.start <= vis_end
            && let Some((orig_y, orig_h)) = track_bands.get(&clip.track_id)
        {
            let gx0 = frame_to_x(clip.start as f64, input.scroll_frame, input.px_per_frame).max(-2.0);
            let gx1 = frame_to_x(clip.end() as f64, input.scroll_frame, input.px_per_frame).min(vw + 2.0);
            let gw = (gx1 - gx0).max(2.0);
            let pad = 4.0_f32.min(orig_h * 0.15);
            buf = buf.rounded_rect([gx0, orig_y + pad, gw, (orig_h - pad * 2.0).max(4.0)], 4.0, input.theme.clip_ghost);
        }

        let (eff_track, eff_start, eff_dur, is_ripple) =
            ov.unwrap_or((&clip.track_id, clip.start, clip.duration, false));
        let eff_end = eff_start.saturating_add(eff_dur.max(0));

        // Strict horizontal and vertical viewport culling.
        if eff_end < vis_start || eff_start > vis_end {
            continue;
        }
        let Some((lane_y, lane_h)) = track_bands.get(eff_track) else {
            continue;
        };

        let raw_x0 = frame_to_x(eff_start as f64, input.scroll_frame, input.px_per_frame);
        let raw_x1 = frame_to_x(eff_end as f64, input.scroll_frame, input.px_per_frame);
        let x0 = raw_x0.max(-2.0);
        let x1 = raw_x1.min(vw + 2.0);
        let w = (x1 - x0).max(2.0);
        let pad = 4.0_f32.min(lane_h * 0.15);
        let y = lane_y + pad;
        let h = (lane_h - pad * 2.0).max(4.0);
        let radius = 4.0_f32.min(w * 0.25).min(h * 0.25);

        let is_affected = ov.is_some();
        let selected = input.selected_clips.contains(&clip.id);
        let hovered = input.hovered_clip == Some(&clip.id);

        let fill = if is_affected && preview_invalid {
            input.theme.clip_invalid_fill
        } else {
            clip.color.unwrap_or_else(|| input.theme.clip_tone(clip.tone))
        };

        let border = if is_affected && preview_invalid {
            input.theme.clip_invalid_border
        } else if is_ripple {
            input.theme.clip_ripple_outline
        } else if selected {
            input.theme.clip_selected_border
        } else if hovered {
            input.theme.clip_hover_border
        } else {
            input.theme.clip_border
        };

        let border_w = if selected || (is_affected && preview_invalid) || is_ripple {
            1.5
        } else {
            1.0
        };

        buf = buf.rounded_rect([x0, y, w, h], radius, border);
        if w > border_w * 2.0 && h > border_w * 2.0 {
            buf = buf.rounded_rect(
                [x0 + border_w, y + border_w, w - border_w * 2.0, h - border_w * 2.0],
                (radius - border_w).max(0.0),
                fill,
            );
        }

        // Trim handle accent bars on clips wide enough to display them.
        if (raw_x1 - raw_x0) >= 14.0 {
            let handle_h = (h - 10.0).max(4.0);
            let hy = y + (h - handle_h) * 0.5;
            if raw_x0 >= -2.0 && raw_x0 <= vw {
                buf = buf.rounded_rect([raw_x0 + 3.0, hy, 2.0, handle_h], 1.0, input.theme.clip_handle);
            }
            if raw_x1 >= 0.0 && raw_x1 <= vw + 2.0 {
                buf = buf.rounded_rect([raw_x1 - 5.0, hy, 2.0, handle_h], 1.0, input.theme.clip_handle);
            }
        }
    }

    buf
}

/// Upper bound on linear-scan entries before promoting a per-frame ID lookup to SipHash `HashMap`.
const SMALL_LOOKUP_LIMIT: usize = 16;

enum TrackBands<'a> {
    Inline { tracks: &'a [TimelineTrack], bands: &'a [TrackBand] },
    Map(HashMap<&'a TrackId, (f32, f32)>),
}

impl TrackBands<'_> {
    #[inline]
    fn get(&self, id: &TrackId) -> Option<(f32, f32)> {
        match self {
            Self::Inline { tracks, bands } => {
                // Reverse scan preserves last-wins parity with `BTreeMap::insert` on duplicate IDs.
                let band = bands.iter().rev().find(|band| &tracks[band.track_index].id == id)?;
                Some((band.y, band.height))
            }
            Self::Map(map) => map.get(id).copied(),
        }
    }
}

type ClipOverride<'a> = (&'a TrackId, Frame, Frame, bool);

enum ClipOverrides<'a> {
    None,
    Inline(&'a TimelineDragPreview),
    Map(HashMap<&'a ClipId, ClipOverride<'a>>),
}

impl<'a> ClipOverrides<'a> {
    fn from_preview(preview: Option<&'a TimelineDragPreview>) -> Self {
        let Some(prev) = preview else {
            return Self::None;
        };
        if prev.ripple_diffs.len() < SMALL_LOOKUP_LIMIT {
            return Self::Inline(prev);
        }
        let mut map = HashMap::with_capacity(prev.ripple_diffs.len() + 1);
        map.insert(
            &prev.primary_diff.clip_id,
            (
                &prev.primary_diff.after_track_id,
                prev.primary_diff.after_start,
                prev.primary_diff.after_duration,
                false,
            ),
        );
        for d in &prev.ripple_diffs {
            map.insert(&d.clip_id, (&d.after_track_id, d.after_start, d.after_duration, true));
        }
        Self::Map(map)
    }

    #[inline]
    fn get(&self, id: &ClipId) -> Option<ClipOverride<'a>> {
        match self {
            Self::None => None,
            Self::Inline(prev) => {
                // Reverse scan preserves last-wins parity with inserting `primary_diff` then `ripple_diffs`.
                if let Some(d) = prev.ripple_diffs.iter().rev().find(|d| &d.clip_id == id) {
                    return Some((&d.after_track_id, d.after_start, d.after_duration, true));
                }
                (&prev.primary_diff.clip_id == id).then_some((
                    &prev.primary_diff.after_track_id,
                    prev.primary_diff.after_start,
                    prev.primary_diff.after_duration,
                    false,
                ))
            }
            Self::Map(map) => map.get(id).copied(),
        }
    }
}

/// Inputs for building the overlay GPU [`Shape`] (markers, playhead line, active snap guide).
pub(crate) struct OverlayPaintInput<'a> {
    pub markers: &'a [TimelineMarker],
    pub playhead: Frame,
    pub preview: Option<&'a TimelineDragPreview>,
    pub scroll_frame: f64,
    pub px_per_frame: f64,
    pub viewport: [f32; 2],
    pub theme: TimelineTheme,
}

/// Paints marker vertical hairlines, the full-height playhead line, and the active snap guide.
pub(crate) fn build_overlay_shape(mut buf: Shape, input: &OverlayPaintInput<'_>) -> Shape {
    let [vw, vh] = input.viewport;
    if !vw.is_finite() || !vh.is_finite() || vw <= 0.0 || vh <= 0.0 {
        return buf;
    }

    let (vis_start, vis_end) =
        visible_frame_range(input.scroll_frame, input.px_per_frame, vw, 4.0);

    for marker in input.markers {
        if marker.frame < vis_start || marker.frame > vis_end {
            continue;
        }
        let mx = frame_to_x(marker.frame as f64, input.scroll_frame, input.px_per_frame).round();
        let color = input.theme.marker_tone(marker.tone).alpha(0.35);
        buf = buf.line([mx, 0.0], [mx, vh], 1.0, LineCap::Butt, color);
    }

    if let Some(prev) = input.preview
        && let Some(snap) = &prev.snap
    {
        let sx = frame_to_x(snap.frame as f64, input.scroll_frame, input.px_per_frame).round();
        if sx >= -2.0 && sx <= vw + 2.0 {
            buf = buf.line([sx, 0.0], [sx, vh], 1.5, LineCap::Butt, input.theme.snap_guide);
        }
    }

    let px = frame_to_x(input.playhead as f64, input.scroll_frame, input.px_per_frame).round();
    if px >= -2.0 && px <= vw + 2.0 {
        buf = buf.line([px, 0.0], [px, vh], 1.5, LineCap::Butt, input.theme.playhead);
    }

    buf
}