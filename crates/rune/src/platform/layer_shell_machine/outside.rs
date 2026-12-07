//! Pure state machines and hole-region math for a Wayland layer-shell outside-press catcher.
//!
//! Keeps hole rounding/subtraction, catcher surface lifecycle, and pointer/touch gesture
//! filtering cross-platform so every invariant runs headless on every target.

use crate::machine::Effects;
use crate::PointerButton;

/// Borrowed view of an [`OutsideArea`](crate::OutsideArea)'s click-through holes and CSS
/// `[top, right, bottom, left]` edge bands in logical output/window points, with an optional
/// `(ox, oy)` translation applied to `holes` before rounding and clipping to the catcher bounds.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) struct AreaRef<'a> {
    pub holes: &'a [[f32; 4]],
    pub bands: [f32; 4],
    pub hole_origin: (f64, f64),
}

/// Resolves the catcher's `zwlr_layer_surface_v1.set_exclusive_zone` value from the owning
/// overlay's resolved exclusive zone: `0` whenever the overlay resolves to `>= 0` (`Auto` on
/// non-fullscreen placements, `None`, and `Reserve(n)`) so the catcher stays clear of every
/// zone-holding surface, and `-1` when it resolves to `< 0` (`Ignore`, or `Auto` on
/// `FullScreen`) so it spans the full output.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
pub(crate) const fn catcher_exclusive_zone(overlay_exclusive_zone: i32) -> i32 {
    if overlay_exclusive_zone < 0 { -1 } else { 0 }
}

/// Resolves the `zwlr_layer_shell_v1` layer for outside-press catchers: returns `layer_override`
/// when configured via `ConfiguredOverlay::outside_layer`, otherwise follows `overlay_layer`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
pub(crate) const fn catcher_layer(
    overlay_layer: crate::WaylandLayer,
    layer_override: Option<crate::WaylandLayer>,
) -> crate::WaylandLayer {
    match layer_override {
        Some(layer) => layer,
        None => overlay_layer,
    }
}

/// True when catchers should follow live `set_wayland_layer` updates on the owning overlay.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
pub(crate) const fn catcher_follows_overlay_layer(
    layer_override: Option<crate::WaylandLayer>,
) -> bool {
    layer_override.is_none()
}

#[cfg(test)]
#[inline]
pub(crate) const fn area_for_output<'a>(
    area: AreaRef<'a>,
    target_output: u32,
    overlay_output: Option<u32>,
) -> AreaRef<'a> {
    match overlay_output {
        Some(own) if own == target_output => area,
        _ => AreaRef { holes: &[], bands: area.bands, hole_origin: (0.0, 0.0) },
    }
}

/// Resolves click-through exclusions for a catcher of `catcher_size` on `target_output`: `bands`
/// always stay in the catcher's frame on every output, while `holes` apply only on the overlay's
/// own output, translated into the catcher's frame under `OutsideHoleFrame::Overlay` (or dropped
/// under positive `ExclusiveZone::Reserve(n)`).
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
#[inline]
pub(crate) fn area_for_catcher<'a>(
    area: AreaRef<'a>,
    ctx: super::placement::CatcherHoleContext,
    target_output: u32,
    catcher_size: (u32, u32),
) -> AreaRef<'a> {
    match ctx.origin_for(target_output, catcher_size) {
        Some(hole_origin) => AreaRef { holes: area.holes, bands: area.bands, hole_origin },
        None => AreaRef { holes: &[], bands: area.bands, hole_origin: (0.0, 0.0) },
    }
}

/// Resolves the sorted, deduplicated `wl_output` global names that should host an outside-press
/// catcher: only `overlay_output` when `all_outputs` is `false`, or every entry in
/// `connected_outputs` when `all_outputs` is `true`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn target_outputs(
    all_outputs: bool,
    overlay_output: Option<u32>,
    connected_outputs: &[u32],
) -> Vec<u32> {
    if !all_outputs {
        return overlay_output.into_iter().collect();
    }
    let mut out = connected_outputs.to_vec();
    out.sort_unstable();
    out.dedup();
    out
}

/// Translates `hole` (`[x, y, width, height]` in logical points) by `origin`, grows it outward to
/// whole points, and clips it only to `[0, 0, bounds.0, bounds.1]`. Returns `None` for non-finite,
/// non-positive, or out-of-bounds holes.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn grow_hole_at(hole: [f32; 4], origin: (f64, f64), bounds: (u32, u32)) -> Option<[i32; 4]> {
    let [x, y, w, h] = hole;
    let (ox, oy) = origin;
    if bounds.0 == 0 || bounds.1 == 0 {
        return None;
    }
    if !x.is_finite()
        || !y.is_finite()
        || !w.is_finite()
        || !h.is_finite()
        || !ox.is_finite()
        || !oy.is_finite()
        || w <= 0.0
        || h <= 0.0
    {
        return None;
    }
    let max_w = i64::from(bounds.0.min(i32::MAX as u32));
    let max_h = i64::from(bounds.1.min(i32::MAX as u32));
    let x0 = (ox + f64::from(x)).floor().clamp(0.0, max_w as f64) as i64;
    let y0 = (oy + f64::from(y)).floor().clamp(0.0, max_h as f64) as i64;
    let x1 = (ox + f64::from(x) + f64::from(w)).ceil().clamp(0.0, max_w as f64) as i64;
    let y1 = (oy + f64::from(y) + f64::from(h)).ceil().clamp(0.0, max_h as f64) as i64;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as i32, y0 as i32, (x1 - x0) as i32, (y1 - y0) as i32])
}

#[cfg(test)]
pub(crate) fn grow_hole(hole: [f32; 4], bounds: (u32, u32)) -> Option<[i32; 4]> {
    grow_hole_at(hole, (0.0, 0.0), bounds)
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
fn grow_band(thickness: f32, max_axis: i64) -> Option<i32> {
    if max_axis <= 0 || !thickness.is_finite() || thickness <= 0.0 {
        return None;
    }
    let grown = f64::from(thickness).ceil().clamp(0.0, max_axis as f64) as i64;
    (grown > 0).then_some(grown as i32)
}

/// Converts CSS `[top, right, bottom, left]` click-through edge bands (logical output/window
/// points) into whole-point rectangles clipped to `[0, 0, bounds.0, bounds.1]`. Each positive
/// finite band is grown inward via `ceil` (matching [`grow_hole_at`]'s outward rounding) and
/// clamped to `bounds` without underflow; non-finite or non-positive values are omitted.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn grow_bands(bands: [f32; 4], bounds: (u32, u32)) -> [Option<[i32; 4]>; 4] {
    if bounds.0 == 0 || bounds.1 == 0 {
        return [None; 4];
    }
    let max_w = i64::from(bounds.0.min(i32::MAX as u32));
    let max_h = i64::from(bounds.1.min(i32::MAX as u32));
    let w = max_w as i32;
    let h = max_h as i32;
    let [top, right, bottom, left] = bands;
    [
        grow_band(top, max_h).map(|t| [0, 0, w, t]),
        grow_band(right, max_w).map(|r| [w - r, 0, r, h]),
        grow_band(bottom, max_h).map(|b| [0, h - b, w, b]),
        grow_band(left, max_w).map(|l| [0, 0, l, h]),
    ]
}

/// Normalizes every caller-supplied hole and CSS `[top, right, bottom, left]` edge band against
/// `bounds`, growing each outward to whole points and discarding empty or invalid exclusions.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn normalize_area(bounds: (u32, u32), area: AreaRef<'_>) -> Vec<[i32; 4]> {
    let band_rects = grow_bands(area.bands, bounds);
    let band_count = band_rects.iter().filter(|rect| rect.is_some()).count();
    let mut out = Vec::with_capacity(area.holes.len() + band_count);
    // Emit edge bands before interior holes so subtraction trims the outer frame first.
    out.extend(band_rects.into_iter().flatten());
    out.extend(area.holes.iter().filter_map(|&hole| grow_hole_at(hole, area.hole_origin, bounds)));
    out
}

#[cfg(test)]
pub(crate) fn normalize_holes(bounds: (u32, u32), holes: &[[f32; 4]]) -> Vec<[i32; 4]> {
    normalize_area(bounds, AreaRef { holes, bands: [0.0; 4], hole_origin: (0.0, 0.0) })
}

/// Computes disjoint positive-area `[x, y, width, height]` rectangles in logical points covering
/// `[0, 0, bounds.0, bounds.1]` minus every normalized hole and edge band in `area`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn subtract_area(bounds: (u32, u32), area: AreaRef<'_>) -> Vec<[i32; 4]> {
    if bounds.0 == 0 || bounds.1 == 0 {
        return Vec::new();
    }
    let max_w = bounds.0.min(i32::MAX as u32) as i32;
    let max_h = bounds.1.min(i32::MAX as u32) as i32;
    let mut pieces: Vec<[i32; 4]> = vec![[0, 0, max_w, max_h]]; // [x0, y0, x1, y1]
    for hole in normalize_area(bounds, area) {
        let hx0 = hole[0];
        let hy0 = hole[1];
        let hx1 = hole[0].saturating_add(hole[2]);
        let hy1 = hole[1].saturating_add(hole[3]);
        let mut next = Vec::with_capacity(pieces.len());
        for [rx0, ry0, rx1, ry1] in pieces {
            if hx1 <= rx0 || hx0 >= rx1 || hy1 <= ry0 || hy0 >= ry1 {
                next.push([rx0, ry0, rx1, ry1]);
                continue;
            }
            // Top strip above the hole.
            if hy0 > ry0 {
                next.push([rx0, ry0, rx1, hy0]);
            }
            // Bottom strip below the hole.
            if hy1 < ry1 {
                next.push([rx0, hy1, rx1, ry1]);
            }
            let my0 = ry0.max(hy0);
            let my1 = ry1.min(hy1);
            // Left strip beside the hole.
            if hx0 > rx0 && my1 > my0 {
                next.push([rx0, my0, hx0, my1]);
            }
            // Right strip beside the hole.
            if hx1 < rx1 && my1 > my0 {
                next.push([hx1, my0, rx1, my1]);
            }
        }
        pieces = next;
        if pieces.is_empty() {
            break;
        }
    }
    coalesce_pieces(&mut pieces);
    pieces
        .into_iter()
        .map(|[x0, y0, x1, y1]| [x0, y0, x1 - x0, y1 - y0])
        .collect()
}

#[cfg(test)]
pub(crate) fn subtract_holes(bounds: (u32, u32), holes: &[[f32; 4]]) -> Vec<[i32; 4]> {
    subtract_area(bounds, AreaRef { holes, bands: [0.0; 4], hole_origin: (0.0, 0.0) })
}

/// Merges adjacent `[x0, y0, x1, y1]` rectangles sharing an exact edge to keep `wl_region` compact.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
fn coalesce_pieces(pieces: &mut Vec<[i32; 4]>) {
    loop {
        let mut merged = false;
        'outer: for i in 0..pieces.len() {
            for j in (i + 1)..pieces.len() {
                let a = pieces[i];
                let b = pieces[j];
                // Same horizontal span, touching vertically.
                if a[0] == b[0] && a[2] == b[2] && (a[3] == b[1] || b[3] == a[1]) {
                    pieces[i] = [a[0], a[1].min(b[1]), a[2], a[3].max(b[3])];
                    pieces.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
                // Same vertical span, touching horizontally.
                if a[1] == b[1] && a[3] == b[3] && (a[2] == b[0] || b[2] == a[0]) {
                    pieces[i] = [a[0].min(b[0]), a[1], a[2].max(b[2]), a[3]];
                    pieces.swap_remove(j);
                    merged = true;
                    break 'outer;
                }
            }
        }
        if !merged {
            break;
        }
    }
    pieces.sort_unstable();
}

/// True when `(x, y)` lies inside `[0, bounds.0) x [0, bounds.1)` and outside every grown hole
/// `[hx, hy, hw, hh]`. Used to reject drags that end over a hole or over the overlay while the
/// compositor still holds an implicit pointer/touch grab on the catcher surface.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn point_outside_holes(bounds: (u32, u32), grown_holes: &[[i32; 4]], x: f32, y: f32) -> bool {
    if !x.is_finite() || !y.is_finite() || bounds.0 == 0 || bounds.1 == 0 {
        return false;
    }
    let bx = bounds.0 as f64;
    let by = bounds.1 as f64;
    let px = f64::from(x);
    let py = f64::from(y);
    if px < 0.0 || py < 0.0 || px >= bx || py >= by {
        return false;
    }
    !grown_holes.iter().any(|&[hx, hy, hw, hh]| {
        let x0 = f64::from(hx);
        let y0 = f64::from(hy);
        let x1 = x0 + f64::from(hw);
        let y1 = y0 + f64::from(hh);
        px >= x0 && py >= y0 && px < x1 && py < y1
    })
}

/// Lifecycle state of a layer surface's companion outside-press catcher surface.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleState {
    /// No catcher surface currently exists.
    #[default]
    Inactive,
    /// Catcher `wl_surface` / `zwlr_layer_surface_v1` / `wp_viewport` created on `output` and
    /// committed bufferless; awaiting its first non-zero `configure`.
    Configuring { output: u32 },
    /// Catcher is mapped on `output` with logical size `size` and its last committed input region
    /// `committed_rects`.
    Mapped {
        output: u32,
        size: (u32, u32),
        committed_rects: Vec<[i32; 4]>,
    },
    /// Owning overlay surface is closing, closed, lost its output, failed, or dropping.
    Ended,
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl LifecycleState {
    /// True while a catcher surface exists (`Configuring` or `Mapped`).
    pub(crate) fn has_surface(&self) -> bool {
        matches!(self, Self::Configuring { .. } | Self::Mapped { .. })
    }

    /// Logical size of the mapped catcher surface, if mapped.
    pub(crate) fn mapped_size(&self) -> Option<(u32, u32)> {
        match *self {
            Self::Mapped { size, .. } => Some(size),
            _ => None,
        }
    }

    /// True once the owning overlay has ended and no catcher may be created.
    #[cfg(test)]
    pub(crate) fn is_ended(&self) -> bool {
        matches!(self, Self::Ended)
    }
}

/// Input to the catcher surface lifecycle state machine.
#[derive(Clone, Debug, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleEvent<'a> {
    /// Reconcile desired state against current overlay readiness, output, click-through area, and
    /// protocol support.
    Sync {
        overlay_ready: bool,
        output: Option<u32>,
        area: Option<AreaRef<'a>>,
        protocols_available: bool,
    },
    /// The catcher's own `zwlr_layer_surface_v1.configure` arrived (already acked on the wire).
    Configure {
        width: u32,
        height: u32,
        area: AreaRef<'a>,
    },
    /// The compositor sent `zwlr_layer_surface_v1.closed` for the catcher itself, or buffer
    /// creation failed.
    CatcherClosed,
    /// Owning overlay surface is closing, closed, lost its output, failed, or dropping.
    End,
}

/// Protocol work requested by a catcher lifecycle transition.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum LifecycleEffect {
    /// Create catcher surface, layer role on `output`, empty input region, viewport, and send the
    /// initial bufferless commit.
    Create { output: u32 },
    /// Attach the 1x1 transparent buffer, set viewport destination `(width, height)`, apply
    /// `input_rects`, and commit.
    Map { width: u32, height: u32, input_rects: Vec<[i32; 4]> },
    /// Update viewport destination `(width, height)`, apply `input_rects`, and commit.
    Resize { width: u32, height: u32, input_rects: Vec<[i32; 4]> },
    /// Apply updated `input_rects` and commit the catcher surface alone.
    UpdateRegion { input_rects: Vec<[i32; 4]> },
    /// Destroy catcher objects strictly in order: viewport, layer role, surface, buffer.
    Destroy,
}

/// Advances `state` on `event` and returns the ordered protocol effects to perform.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn step_lifecycle(state: &mut LifecycleState, event: LifecycleEvent<'_>) -> Effects<LifecycleEffect> {
    match event {
        LifecycleEvent::End => {
            let had = state.has_surface();
            *state = LifecycleState::Ended;
            if had {
                Effects::one(LifecycleEffect::Destroy)
            } else {
                Effects::none()
            }
        }
        LifecycleEvent::CatcherClosed => match state {
            LifecycleState::Configuring { .. } | LifecycleState::Mapped { .. } => {
                *state = LifecycleState::Inactive;
                Effects::one(LifecycleEffect::Destroy)
            }
            LifecycleState::Inactive | LifecycleState::Ended => Effects::none(),
        },
        LifecycleEvent::Configure { width, height, area } => {
            if width == 0 || height == 0 {
                return Effects::none();
            }
            match state {
                LifecycleState::Configuring { output } => {
                    let output = *output;
                    let input_rects = subtract_area((width, height), area);
                    *state = LifecycleState::Mapped {
                        output,
                        size: (width, height),
                        committed_rects: input_rects.clone(),
                    };
                    Effects::one(LifecycleEffect::Map { width, height, input_rects })
                }
                LifecycleState::Mapped { size, committed_rects, .. } => {
                    let next_size = (width, height);
                    let input_rects = subtract_area(next_size, area);
                    if *size == next_size && *committed_rects == input_rects {
                        return Effects::none();
                    }
                    *size = next_size;
                    *committed_rects = input_rects.clone();
                    Effects::one(LifecycleEffect::Resize { width, height, input_rects })
                }
                LifecycleState::Inactive | LifecycleState::Ended => Effects::none(),
            }
        }
        LifecycleEvent::Sync {
            overlay_ready,
            output,
            area,
            protocols_available,
        } => {
            if matches!(state, LifecycleState::Ended) {
                return Effects::none();
            }
            let want = match (overlay_ready, output, area) {
                (true, Some(out), Some(area)) => Some((out, area)),
                _ => None,
            };
            match (&mut *state, want) {
                (LifecycleState::Inactive, Some((out, _))) if protocols_available => {
                    *state = LifecycleState::Configuring { output: out };
                    Effects::one(LifecycleEffect::Create { output: out })
                }
                (LifecycleState::Inactive, _) => Effects::none(),
                (LifecycleState::Configuring { .. } | LifecycleState::Mapped { .. }, None) => {
                    *state = LifecycleState::Inactive;
                    Effects::one(LifecycleEffect::Destroy)
                }
                (LifecycleState::Configuring { output: cur }, Some((out, _))) => {
                    if *cur == out {
                        Effects::none()
                    } else if protocols_available {
                        *state = LifecycleState::Configuring { output: out };
                        Effects::two(LifecycleEffect::Destroy, LifecycleEffect::Create { output: out })
                    } else {
                        *state = LifecycleState::Inactive;
                        Effects::one(LifecycleEffect::Destroy)
                    }
                }
                (LifecycleState::Mapped { output: cur, size, committed_rects }, Some((out, area))) => {
                    if *cur != out {
                        if protocols_available {
                            *state = LifecycleState::Configuring { output: out };
                            Effects::two(LifecycleEffect::Destroy, LifecycleEffect::Create { output: out })
                        } else {
                            *state = LifecycleState::Inactive;
                            Effects::one(LifecycleEffect::Destroy)
                        }
                    } else {
                        let input_rects = subtract_area(*size, area);
                        if *committed_rects == input_rects {
                            Effects::none()
                        } else {
                            *committed_rects = input_rects.clone();
                            Effects::one(LifecycleEffect::UpdateRegion { input_rects })
                        }
                    }
                }
                (LifecycleState::Ended, _) => Effects::none(),
            }
        }
    }
}

/// Active pointer/touch contact tracking on the catcher surface.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
enum Contact {
    #[default]
    Idle,
    /// Exactly one pointer button is held on the catcher (started outside holes), with no touch.
    PointerArmed { button: PointerButton, pos: (f32, f32) },
    /// Exactly one touch contact is active on the catcher (started outside holes), with no pointer button.
    TouchArmed { id: i32, pos: (f32, f32) },
    /// Current gesture was invalidated (started in a hole, multi-button, multi-touch, cross-modality,
    /// or covered by updated holes / resize): ignore releases until every active button and touch ends.
    Cancelled { buttons: Vec<PointerButton>, touches: Vec<i32> },
}

/// Pure gesture state machine for the outside-press catcher surface.
#[derive(Clone, Debug, Default, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) struct GestureState {
    hover: Option<(f32, f32)>,
    contact: Contact,
}

#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
impl GestureState {
    /// True when `id` belongs to a touch contact that started on the catcher surface.
    pub(crate) fn owns_touch(&self, id: i32) -> bool {
        match &self.contact {
            Contact::TouchArmed { id: armed, .. } => *armed == id,
            Contact::Cancelled { touches, .. } => touches.contains(&id),
            Contact::Idle | Contact::PointerArmed { .. } => false,
        }
    }
}

/// Input event to the catcher's gesture state machine.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum GestureEvent {
    PointerEnter { x: f32, y: f32 },
    PointerMotion { x: f32, y: f32 },
    PointerLeave,
    PointerButton { button: PointerButton, pressed: bool },
    TouchDown { id: i32, x: f32, y: f32 },
    TouchMotion { id: i32, x: f32, y: f32 },
    TouchUp { id: i32 },
    TouchCancel,
    /// `set_outside` updated the holes (or catcher resized): cancel an in-flight press only if its
    /// position is no longer outside the updated holes/bounds, keeping pointer hover intact.
    Invalidate,
    /// Catcher destroyed, overlay hid, or seat lost: clear hover and all contacts.
    Reset,
}

/// Output of the catcher gesture state machine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) enum GestureEffect {
    Press(PointerButton),
}

fn push_unique<T: PartialEq>(list: &mut Vec<T>, item: T) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn collapse_cancelled(contact: &mut Contact) {
    if let Contact::Cancelled { buttons, touches } = contact
        && buttons.is_empty()
        && touches.is_empty()
    {
        *contact = Contact::Idle;
    }
}

/// Advances `state` on `event` against the catcher's current `bounds` and `grown_holes`.
#[cfg_attr(
    not(any(test, all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))),
    allow(dead_code)
)]
pub(crate) fn step_gesture(
    state: &mut GestureState,
    event: GestureEvent,
    bounds: (u32, u32),
    grown_holes: &[[i32; 4]],
) -> Effects<GestureEffect> {
    match event {
        GestureEvent::PointerEnter { x, y } => {
            state.hover = Some((x, y));
            if let Contact::PointerArmed { pos, .. } = &mut state.contact {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::PointerMotion { x, y } => {
            state.hover = Some((x, y));
            if let Contact::PointerArmed { pos, .. } = &mut state.contact {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::PointerLeave => {
            state.hover = None;
            match &mut state.contact {
                Contact::PointerArmed { .. } => {
                    state.contact = Contact::Idle;
                }
                Contact::Cancelled { buttons, .. } => {
                    buttons.clear();
                    collapse_cancelled(&mut state.contact);
                }
                Contact::Idle | Contact::TouchArmed { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::PointerButton { button, pressed: true } => {
            let Some((x, y)) = state.hover else {
                return Effects::none();
            };
            match &mut state.contact {
                Contact::Idle => {
                    if point_outside_holes(bounds, grown_holes, x, y) {
                        state.contact = Contact::PointerArmed { button, pos: (x, y) };
                    } else {
                        state.contact = Contact::Cancelled { buttons: vec![button], touches: Vec::new() };
                    }
                }
                Contact::PointerArmed { button: first, .. } => {
                    let mut buttons = vec![*first];
                    push_unique(&mut buttons, button);
                    state.contact = Contact::Cancelled { buttons, touches: Vec::new() };
                }
                Contact::TouchArmed { id, .. } => {
                    state.contact = Contact::Cancelled { buttons: vec![button], touches: vec![*id] };
                }
                Contact::Cancelled { buttons, .. } => {
                    push_unique(buttons, button);
                }
            }
            Effects::none()
        }
        GestureEvent::PointerButton { button, pressed: false } => match &mut state.contact {
            Contact::PointerArmed { button: armed, pos } if *armed == button => {
                let (x, y) = state.hover.unwrap_or(*pos);
                state.contact = Contact::Idle;
                if point_outside_holes(bounds, grown_holes, x, y) {
                    Effects::one(GestureEffect::Press(button))
                } else {
                    Effects::none()
                }
            }
            Contact::PointerArmed { button: armed, .. } => {
                // Release of an unrelated button cancels the in-flight press.
                state.contact = Contact::Cancelled { buttons: vec![*armed], touches: Vec::new() };
                Effects::none()
            }
            Contact::Cancelled { buttons, .. } => {
                buttons.retain(|b| *b != button);
                collapse_cancelled(&mut state.contact);
                Effects::none()
            }
            Contact::Idle | Contact::TouchArmed { .. } => Effects::none(),
        },
        GestureEvent::TouchDown { id, x, y } => {
            match &mut state.contact {
                Contact::Idle => {
                    if point_outside_holes(bounds, grown_holes, x, y) {
                        state.contact = Contact::TouchArmed { id, pos: (x, y) };
                    } else {
                        state.contact = Contact::Cancelled { buttons: Vec::new(), touches: vec![id] };
                    }
                }
                Contact::TouchArmed { id: first, .. } => {
                    let mut touches = vec![*first];
                    push_unique(&mut touches, id);
                    state.contact = Contact::Cancelled { buttons: Vec::new(), touches };
                }
                Contact::PointerArmed { button, .. } => {
                    state.contact = Contact::Cancelled { buttons: vec![*button], touches: vec![id] };
                }
                Contact::Cancelled { touches, .. } => {
                    push_unique(touches, id);
                }
            }
            Effects::none()
        }
        GestureEvent::TouchMotion { id, x, y } => {
            if let Contact::TouchArmed { id: armed, pos } = &mut state.contact
                && *armed == id
            {
                *pos = (x, y);
            }
            Effects::none()
        }
        GestureEvent::TouchUp { id } => match &mut state.contact {
            Contact::TouchArmed { id: armed, pos } if *armed == id => {
                let (x, y) = *pos;
                state.contact = Contact::Idle;
                if point_outside_holes(bounds, grown_holes, x, y) {
                    Effects::one(GestureEffect::Press(PointerButton::Primary))
                } else {
                    Effects::none()
                }
            }
            Contact::Cancelled { touches, .. } => {
                touches.retain(|&t| t != id);
                collapse_cancelled(&mut state.contact);
                Effects::none()
            }
            Contact::Idle | Contact::PointerArmed { .. } | Contact::TouchArmed { .. } => Effects::none(),
        },
        GestureEvent::TouchCancel => {
            match &mut state.contact {
                Contact::TouchArmed { .. } => {
                    state.contact = Contact::Idle;
                }
                Contact::Cancelled { touches, .. } => {
                    touches.clear();
                    collapse_cancelled(&mut state.contact);
                }
                Contact::Idle | Contact::PointerArmed { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::Invalidate => {
            match &state.contact {
                Contact::PointerArmed { button, pos } => {
                    if !point_outside_holes(bounds, grown_holes, pos.0, pos.1) {
                        state.contact = Contact::Cancelled { buttons: vec![*button], touches: Vec::new() };
                    }
                }
                Contact::TouchArmed { id, pos } => {
                    if !point_outside_holes(bounds, grown_holes, pos.0, pos.1) {
                        state.contact = Contact::Cancelled { buttons: Vec::new(), touches: vec![*id] };
                    }
                }
                Contact::Idle | Contact::Cancelled { .. } => {}
            }
            Effects::none()
        }
        GestureEvent::Reset => {
            state.hover = None;
            state.contact = Contact::Idle;
            Effects::none()
        }
    }
}

#[cfg(test)]
#[path = "outside_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "outside_frame_tests.rs"]
mod frame_tests;
