//! Where an overlay goes: its screen and its position on that screen's edge.

use winit::dpi::PhysicalPosition;
use winit::event_loop::ActiveEventLoop;

use super::{Placement, ScreenEdge, options};
use crate::el::Align;
use crate::{DisplayTarget, OverlayOptions, OverlayPlacement};

/// Places an overlay on its target display. Edge and pointer placements (`None`,
/// `OverlayPlacement::Edge`, `OverlayPlacement::AtPointer`, and
/// `OverlayPlacement::FollowPointer`) anchor inside all four sides of the display's work area on
/// Windows (excluding taskbars and docked app bars); `Rect` and `FullScreen` stay in full
/// display coordinates.
#[doc(hidden)] pub fn position(
    event_loop: &ActiveEventLoop,
    at: Placement,
    options: &OverlayOptions,
    policy: crate::PointerEdgePolicy,
) -> Option<PhysicalPosition<i32>> {
    position_with_pointer(event_loop, at, options, None, policy)
}

/// Like [`position`], reusing an already-sampled physical desktop `sampled` pointer coordinate
/// when present instead of querying the OS again.
#[doc(hidden)] pub fn position_with_pointer(
    event_loop: &ActiveEventLoop,
    at: Placement,
    options: &OverlayOptions,
    sampled: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
) -> Option<PhysicalPosition<i32>> {
    position_with_pointer_resolved(event_loop, at, options, sampled, policy).map(|(pos, _)| pos)
}

/// Like [`position_with_pointer`], returning both the physical desktop origin and the resolved
/// monitor handle so the caller can pin the display across subsequent `AllowOverflow` moves.
#[doc(hidden)] pub fn position_with_pointer_resolved(
    event_loop: &ActiveEventLoop,
    at: Placement,
    options: &OverlayOptions,
    sampled: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
) -> Option<(PhysicalPosition<i32>, winit::monitor::MonitorHandle)> {
    let monitor = monitor_at(event_loop, &options.display, sampled)?;
    let pointer = if options
        .placement
        .is_some_and(|p| p.pointer_offset().is_some())
    {
        sampled.or_else(|| sample_pointer(event_loop))
    } else {
        None
    };
    let pos = position_on_monitor_with_insets(&monitor, at, options.placement, pointer, policy, options.pointer_insets);
    Some((pos, monitor))
}

/// Computes the physical desktop origin and resolved monitor for an already-shown window, pinning a
/// `DisplayTarget::UnderPointer` pointer-anchored overlay to its originally resolved `pinned`
/// monitor when `options.follow_pointer` is `false` (independent of `window.current_monitor()`,
/// which shifts onto an adjacent monitor when `AllowOverflow` extends >50% past the border).
#[cfg_attr(target_os = "macos", allow(dead_code))]
#[doc(hidden)] pub fn position_for_live_window(
    event_loop: &ActiveEventLoop,
    window: &winit::window::Window,
    at: Placement,
    options: &OverlayOptions,
    sampled: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
    pinned: Option<&winit::monitor::MonitorHandle>,
) -> Option<(PhysicalPosition<i32>, winit::monitor::MonitorHandle)> {
    if options.display == DisplayTarget::UnderPointer
        && !options.follow_pointer
        && options
            .placement
            .is_some_and(|p| p.pointer_offset().is_some())
    {
        let monitor = pinned
            .and_then(|p| event_loop.available_monitors().find(|m| crate::overlay::options::same_monitor(m, p)))
            .or_else(|| window.current_monitor());
        if let Some(monitor) = monitor {
            let pointer = sampled.or_else(|| sample_pointer(event_loop));
            let pos = position_on_monitor_with_insets(&monitor, at, options.placement, pointer, policy, options.pointer_insets);
            return Some((pos, monitor));
        }
    }
    position_with_pointer_resolved(event_loop, at, options, sampled, policy)
}

/// Places an overlay on a resolved `monitor` using an optional physical desktop `pointer`.
#[doc(hidden)] pub fn position_on_monitor(
    monitor: &winit::monitor::MonitorHandle,
    at: Placement,
    placement: Option<OverlayPlacement>,
    pointer: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
) -> PhysicalPosition<i32> {
    position_on_monitor_with_insets(monitor, at, placement, pointer, policy, [0.0; 4])
}

fn position_on_monitor_with_insets(
    monitor: &winit::monitor::MonitorHandle,
    at: Placement,
    placement: Option<OverlayPlacement>,
    pointer: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
    insets: [f32; 4],
) -> PhysicalPosition<i32> {
    let scale = monitor.scale_factor();
    let (origin, area) = (monitor.position(), monitor.size());
    let display = ((origin.x, origin.y), (area.width, area.height));
    // Inside the taskbar and app bars of whichever Windows display it's on.
    #[cfg(target_os = "windows")]
    let work = crate::platform::win32::work_area(monitor).unwrap_or(display);
    #[cfg(not(target_os = "windows"))]
    let work = display;
    position_in_with_pointer_policy_and_insets(display, work, scale, at, placement, pointer, policy, insets)
}

/// The pointer in physical desktop pixels, read now, on hosts where overlays can sample it.
#[doc(hidden)] pub fn sample_pointer(event_loop: &ActiveEventLoop) -> Option<(i32, i32)> {
    #[cfg(target_os = "windows")]
    {
        let _ = event_loop;
        crate::platform::win32::pointer_position()
    }
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    {
        (!crate::window::is_wayland(event_loop))
            .then(crate::platform::x11::overlay::pointer_position)
            .flatten()
    }
    #[cfg(not(any(target_os = "windows", all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))))]
    {
        let _ = event_loop;
        None
    }
}

/// Projects any desktop physical `pointer` into logical points relative to `work_area` without
/// rejecting coordinates outside the display. Used by `OverlayPlacement::FollowPointer` so a
/// cursor on another monitor pins smoothly against the nearest edge instead of centering.
#[doc(hidden)] pub fn project_pointer_to_work_area(
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    pointer: Option<(i32, i32)>,
) -> Option<(f32, f32)> {
    let (px, py) = pointer?;
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let ((wx, wy), _) = work_area;
    Some((
        ((f64::from(px) - f64::from(wx)) / scale) as f32,
        ((f64::from(py) - f64::from(wy)) / scale) as f32,
    ))
}

/// Converts a desktop physical `pointer` into logical points relative to `work_area` when
/// `pointer` lies within `display`, or `None` if absent or on another display.
#[doc(hidden)] pub fn pointer_in_work_area(
    display: ((i32, i32), (u32, u32)),
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    pointer: Option<(i32, i32)>,
) -> Option<(f32, f32)> {
    let (px, py) = pointer?;
    let ((dx, dy), (dw, dh)) = display;
    if i64::from(px) < i64::from(dx)
        || i64::from(py) < i64::from(dy)
        || i64::from(px) >= i64::from(dx) + i64::from(dw)
        || i64::from(py) >= i64::from(dy) + i64::from(dh)
    {
        return None;
    }
    project_pointer_to_work_area(work_area, scale, Some((px, py)))
}

/// Computes an overlay's physical desktop origin from the display's full bounds and its usable
/// work area (both `(origin, size)` in physical desktop pixels).
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn position_in(
    display: ((i32, i32), (u32, u32)),
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    at: Placement,
    placement: Option<OverlayPlacement>,
) -> PhysicalPosition<i32> {
    position_in_with_pointer(display, work_area, scale, at, placement, None)
}

/// Computes an overlay's physical desktop origin from the display's full bounds, its usable
/// work area, and an optional desktop physical `pointer` for `OverlayPlacement::AtPointer`.
///
/// Edge and pointer placements (`None`, `Some(OverlayPlacement::Edge { .. })`, and
/// `Some(OverlayPlacement::AtPointer { .. })`) anchor inside all four sides of `work_area`.
/// `OverlayPlacement::Rect` and `OverlayPlacement::FullScreen` anchor to `display` so
/// full-screen pickers and explicit desktop rects keep full-monitor coordinates.
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn position_in_with_pointer(
    display: ((i32, i32), (u32, u32)),
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    at: Placement,
    placement: Option<OverlayPlacement>,
    pointer: Option<(i32, i32)>,
) -> PhysicalPosition<i32> {
    position_in_with_pointer_policy(
        display,
        work_area,
        scale,
        at,
        placement,
        pointer,
        crate::PointerEdgePolicy::Clamp,
    )
}

#[inline]
fn clamp_i32(v: i64) -> i32 {
    v.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

/// Computes an overlay's physical desktop origin from the display's full bounds, its usable
/// work area, an optional desktop physical `pointer`, and a `PointerEdgePolicy`.
///
/// `Clamp` and `Flip` anchor pointer placements inside `work_area` (excluding Windows taskbars);
/// `AllowOverflow` uses full `display` bounds so pointer indicators track 1:1 over taskbars right
/// to all four monitor edges while still capping coordinates to the display.
#[doc(hidden)] pub fn position_in_with_pointer_policy(
    display: ((i32, i32), (u32, u32)),
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    at: Placement,
    placement: Option<OverlayPlacement>,
    pointer: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
) -> PhysicalPosition<i32> {
    position_in_with_pointer_policy_and_insets(display, work_area, scale, at, placement, pointer, policy, [0.0; 4])
}

#[allow(clippy::too_many_arguments)]
fn position_in_with_pointer_policy_and_insets(
    display: ((i32, i32), (u32, u32)),
    work_area: ((i32, i32), (u32, u32)),
    scale: f64,
    at: Placement,
    placement: Option<OverlayPlacement>,
    pointer: Option<(i32, i32)>,
    policy: crate::PointerEdgePolicy,
    insets: [f32; 4],
) -> PhysicalPosition<i32> {
    let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let px = |v: f32| {
        let scaled = f64::from(options::sanitize_coord(v)) * scale;
        if scaled.is_finite() {
            scaled.round().clamp(i64::MIN as f64, i64::MAX as f64) as i64
        } else if scaled.is_sign_positive() {
            i64::MAX
        } else {
            i64::MIN
        }
    };
    let ((dx, dy), (dw, dh)) = display;
    let (edge, margin, align, inset) = match placement {
        Some(OverlayPlacement::FullScreen | OverlayPlacement::Rect { .. }) => {
            let r = options::local_rect(at, placement, logical_area_from((dw, dh), scale));
            return PhysicalPosition::new(
                clamp_i32(i64::from(dx).saturating_add(px(r[0]))),
                clamp_i32(i64::from(dy).saturating_add(px(r[1]))),
            );
        }
        Some(OverlayPlacement::AtPointer { offset } | OverlayPlacement::FollowPointer { offset }) => {
            let bounds = match policy {
                crate::PointerEdgePolicy::AllowOverflow => display,
                crate::PointerEdgePolicy::Clamp | crate::PointerEdgePolicy::Flip => work_area,
            };
            let ((bx, by), (bw, bh)) = bounds;
            let area = logical_area_from((bw, bh), scale);
            let local_ptr = if matches!(placement, Some(OverlayPlacement::FollowPointer { .. })) {
                project_pointer_to_work_area(bounds, scale, pointer)
            } else {
                pointer_in_work_area(display, bounds, scale, pointer)
            };
            let (lx, ly) = options::place_at_pointer_with_insets(at.size, offset, local_ptr, area, policy, insets);
            return PhysicalPosition::new(
                clamp_i32(i64::from(bx).saturating_add(px(lx))),
                clamp_i32(i64::from(by).saturating_add(px(ly))),
            );
        }
        Some(OverlayPlacement::Edge {
            edge,
            margin,
            align,
            inset,
        }) => (edge, margin, align, inset),
        None => (at.edge, at.margin, at.align, at.inset),
    };
    let ((wx, wy), (ww, wh)) = work_area;
    let (w, h) = (px(options::sanitize_dim(at.size.0)), px(options::sanitize_dim(at.size.1)));
    let left = i64::from(wx);
    let top = i64::from(wy);
    let right = left.saturating_add(i64::from(ww));
    let bottom = top.saturating_add(i64::from(wh));
    let (x, y) = match edge {
        ScreenEdge::Top => (
            match align {
                Align::Start => left.saturating_add(px(inset)),
                Align::Center => left.saturating_add(i64::from(ww).saturating_sub(w) / 2),
                Align::End => right.saturating_sub(w).saturating_sub(px(inset)),
            },
            top.saturating_add(px(margin)),
        ),
        ScreenEdge::Bottom => (
            match align {
                Align::Start => left.saturating_add(px(inset)),
                Align::Center => left.saturating_add(i64::from(ww).saturating_sub(w) / 2),
                Align::End => right.saturating_sub(w).saturating_sub(px(inset)),
            },
            bottom.saturating_sub(h).saturating_sub(px(margin)),
        ),
        ScreenEdge::Left => (
            left.saturating_add(px(margin)),
            match align {
                Align::Start => top.saturating_add(px(inset)),
                Align::Center => top.saturating_add(i64::from(wh).saturating_sub(h) / 2),
                Align::End => bottom.saturating_sub(h).saturating_sub(px(inset)),
            },
        ),
        ScreenEdge::Right => (
            right.saturating_sub(w).saturating_sub(px(margin)),
            match align {
                Align::Start => top.saturating_add(px(inset)),
                Align::Center => top.saturating_add(i64::from(wh).saturating_sub(h) / 2),
                Align::End => bottom.saturating_sub(h).saturating_sub(px(inset)),
            },
        ),
    };
    PhysicalPosition::new(clamp_i32(x), clamp_i32(y))
}

#[doc(hidden)] pub fn monitor(
    event_loop: &ActiveEventLoop,
    target: &DisplayTarget,
) -> Option<winit::monitor::MonitorHandle> {
    monitor_at(event_loop, target, None)
}

/// Logical size `(width, height)` in points from a physical pixel `size` and display `scale`.
#[doc(hidden)] pub fn logical_area_from(size: (u32, u32), scale: f64) -> (f32, f32) {
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    (
        (f64::from(size.0) / scale) as f32,
        (f64::from(size.1) / scale) as f32,
    )
}

/// Logical area `(width, height)` in points for `monitor`.
///
/// On Wayland, queries `wl_output` / `zxdg_output_v1` (via `window::displays::resolve_monitor_geometry`)
/// so fractional scaling and 90°/270° transforms yield the compositor's logical display size rather
/// than winit's integer `wl_output` scale. Falls back to `monitor.size() / monitor.scale_factor()`
/// on other platforms or when `zxdg_output_manager_v1` is unavailable.
#[doc(hidden)] pub fn monitor_logical_area(
    event_loop: &ActiveEventLoop,
    monitor: &winit::monitor::MonitorHandle,
) -> (f32, f32) {
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    if crate::window::is_wayland(event_loop) {
        use winit::platform::wayland::{ActiveEventLoopExtWayland, MonitorHandleExtWayland};
        let fallback = (
            (monitor.position().x, monitor.position().y),
            (monitor.size().width, monitor.size().height),
            monitor.scale_factor(),
        );
        let raw = event_loop
            .wayland_display_ptr()
            .map(|p| crate::platform::wayland::output::query(p.as_ptr() as usize))
            .and_then(|outputs| outputs.get(&monitor.native_id()).copied());
        let (_, size, scale) = crate::window::displays::resolve_monitor_geometry(
            Some(crate::NativeDisplayId::Wayland(monitor.native_id())),
            fallback,
            raw.as_ref(),
        );
        return logical_area_from(size, scale);
    }
    #[cfg(not(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    )))]
    let _ = event_loop;
    let area = monitor.size().to_logical::<f32>(monitor.scale_factor());
    (area.width, area.height)
}

#[doc(hidden)] pub fn monitor_at(
    event_loop: &ActiveEventLoop,
    target: &DisplayTarget,
    sampled: Option<(i32, i32)>,
) -> Option<winit::monitor::MonitorHandle> {
    let monitors: Vec<_> = event_loop.available_monitors().collect();
    let primary = event_loop
        .primary_monitor()
        .and_then(|p| monitors.iter().position(|m| crate::overlay::options::same_monitor(m, &p)));
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    let resolved = if let DisplayTarget::Native(crate::NativeDisplayId::X11Output(output)) = target
    {
        if !crate::window::is_wayland(event_loop) {
            crate::platform::x11::overlay::output_crtc(*output)
                .map(|id| DisplayTarget::Native(crate::NativeDisplayId::X11Crtc(id)))
        } else {
            None
        }
    } else {
        None
    };
    #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
    let target = resolved.as_ref().unwrap_or(target);
    let requested = match target {
        DisplayTarget::Id(id) => monitors.iter().position(|m| id.matches_monitor(m)),
        DisplayTarget::Native(id) => monitors.iter().position(|m| {
            crate::DisplayId::from_monitor(m.clone(), crate::window::is_wayland(event_loop))
                .native_id()
                == Some(*id)
        }),
        _ => None,
    };
    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    if *target == DisplayTarget::UnderPointer
        && sampled.is_none()
        && crate::window::is_wayland(event_loop)
    {
        use winit::platform::wayland::MonitorHandleExtWayland;
        use winit::raw_window_handle::HasDisplayHandle;
        let output_ids: Vec<u32> = monitors.iter().map(|m| m.native_id()).collect();
        let display_key = event_loop
            .display_handle()
            .ok()
            .and_then(|d| crate::platform::wayland::pointer::display_key(d.as_raw()));
        if let Some(i) = crate::platform::wayland::pointer::choose_under_pointer_index(
            display_key,
            &output_ids,
            primary,
        ) {
            return Some(monitors[i].clone());
        }
    }
    let bounds: Vec<_> = monitors
        .iter()
        .map(|m| {
            let (p, s) = (m.position(), m.size());
            [
                f64::from(p.x),
                f64::from(p.y),
                f64::from(p.x) + f64::from(s.width),
                f64::from(p.y) + f64::from(s.height),
            ]
        })
        .collect();
    let i = resolve_display_index(
        &bounds,
        primary,
        requested,
        *target == DisplayTarget::UnderPointer,
        sampled,
        || sample_pointer(event_loop),
    )?;
    Some(monitors[i].clone())
}

/// Resolves the monitor index for a `DisplayTarget`. Only `DisplayTarget::UnderPointer` consults
/// the pointer, preferring an already-sampled desktop coordinate over calling `sample_fn` so
/// fixed targets (`Primary`, `Id`, `Native`) never migrate and live pointer tracking avoids
/// redundant OS cursor queries.
#[doc(hidden)] pub fn resolve_display_index(
    bounds: &[[f64; 4]],
    primary: Option<usize>,
    requested: Option<usize>,
    under_pointer: bool,
    sampled: Option<(i32, i32)>,
    sample_fn: impl FnOnce() -> Option<(i32, i32)>,
) -> Option<usize> {
    let pointer = under_pointer
        .then(|| sampled.or_else(sample_fn))
        .flatten()
        .map(|(x, y)| (f64::from(x), f64::from(y)));
    crate::overlay::options::choose_display(bounds, primary, requested, pointer)
}

/// Pure display selection mirror of `position_for_live_window`: prefers `pinned` (while still in
/// `bounds`) over `window_monitor` so `AllowOverflow` extending >50% onto an adjacent monitor
/// never drifts onto that monitor while `follow_pointer == false`.
#[cfg(any(test, feature = "test-hooks"))]
#[allow(clippy::too_many_arguments)]
#[doc(hidden)] pub fn resolve_live_display_index(
    bounds: &[[f64; 4]],
    primary: Option<usize>,
    requested: Option<usize>,
    under_pointer: bool,
    follow_pointer: bool,
    pointer_anchored: bool,
    pinned: Option<usize>,
    window_monitor: Option<usize>,
    sampled: Option<(i32, i32)>,
    sample_fn: impl FnOnce() -> Option<(i32, i32)>,
) -> Option<usize> {
    if under_pointer && !follow_pointer && pointer_anchored {
        if let Some(idx) = pinned.filter(|&i| i < bounds.len()) {
            return Some(idx);
        }
        if let Some(idx) = window_monitor.filter(|&i| i < bounds.len()) {
            return Some(idx);
        }
    }
    resolve_display_index(bounds, primary, requested, under_pointer, sampled, sample_fn)
}
