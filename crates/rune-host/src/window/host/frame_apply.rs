//! Per-platform execution of programmatic window frame requests (`Tx::set_window_frame`,
//! `Tx::resize_window`, `Tx::center_window`, and `WindowHandle::*`), plus `FrameLanded` delivery.

use super::Host;
use super::stepping::FrameMove;
use crate::window::frame::FrameRequest;

/// Selects the logical content size reported in `FrameLanded` when no platform origin plan was
/// computed. When an immediate Wayland resize applied (`applied == true`), reports the live
/// `runtime_viewport` updated by `Host::apply_immediate_resize` (reflecting any compositor clamp,
/// rejection, or fractional-scale rounding); otherwise uses `clamped_size` or `fallback`.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
#[doc(hidden)] pub fn wayland_landed_size(
    applied: bool,
    runtime_viewport: (f32, f32),
    clamped_size: Option<(f32, f32)>,
    fallback: (f32, f32),
) -> (f32, f32) {
    if applied { runtime_viewport } else { clamped_size.unwrap_or(fallback) }
}

impl Host {
    /// Queues an `on_frame_landed` event on the runtime when a hook is registered, requesting a
    /// redraw if requested and the window is currently shown.
    #[doc(hidden)] pub fn push_frame_landed(
        &mut self,
        landed: crate::FrameLanded,
        request_redraw: bool,
    ) {
        if self.app.rt_mut().push_frame_landed(landed)
            && request_redraw
            && let Some(w) = self.shown_win()
        {
            w.request_redraw();
        }
    }

    /// Emits `superseded: true` when a live macOS frame animation is cancelled by an outside
    /// jump such as `WindowHandle::set_outer_frame`.
    #[doc(hidden)] pub fn supersede_frame_move(&mut self) {
        #[cfg(target_os = "macos")]
        if let Some(anim) = FrameMove::take_moving(&mut self.frame_move)
            && anim.notify
        {
            let now = self.frame_secs(crate::time::now());
            let content = self
                .win
                .as_ref()
                .and_then(|w| {
                    let scale = w.window.scale_factor() as f32;
                    let outer = anim.snap_rect(anim.sample(now).0, scale, self.resize_anchor);
                    crate::platform::macos::content_rect_for_outer(&w.window, outer).or(Some(outer))
                })
                .unwrap_or(anim.to);
            self.push_frame_landed(crate::FrameLanded { frame: content, superseded: true }, true);
        }
        #[cfg(not(target_os = "macos"))]
        {
            FrameMove::take_moving(&mut self.frame_move);
        }
    }

    /// Platform-specific application of a clamped `FrameRequest` that changes origin, size, or
    /// centring on a live native window. Returns whether the surface resized synchronously.
    #[doc(hidden)] pub fn apply_live_frame_request(
        &mut self,
        request: FrameRequest,
        min: (f32, f32),
        start: f64,
        painting: bool,
    ) -> bool {
        #[cfg(target_os = "macos")]
        {
            use crate::platform::macos::{
                content_rect_for_outer, outer_rect_for_content, outer_size, set_window_frame,
                visible_area_for_rect, window_geometry,
            };
            use crate::window::frame::{
                AspectConstraint, FrameAnim, snap_anchored, snap_edges, target_with_origin,
            };
            let (frame, visible, scale, outer_origin, outer, min_outer, superseded) = {
                let Some(w) = &self.win else { return false };
                let Some((frame, cur_vis, scale)) = window_geometry(&w.window) else { return false };
                let base = match &self.frame_move {
                    Some(FrameMove::Moving { anim, .. }) => anim.to,
                    _ => frame,
                };
                let (outer_origin, outer, visible) =
                    if let Some((cx, cy)) = request.origin.filter(|_| !request.center) {
                        let (cw, ch) = request.size.unwrap_or_else(|| {
                            content_rect_for_outer(&w.window, base)
                                .map_or((base[2], base[3]), |r| (r[2], r[3]))
                        });
                        if let Some([ox, oy, ow, oh]) =
                            outer_rect_for_content(&w.window, [cx, cy, cw, ch])
                        {
                            let vis = visible_area_for_rect([ox, oy, ow, oh]).unwrap_or(cur_vis);
                            (Some((ox, oy)), request.size.map(|_| (ow, oh)), vis)
                        } else {
                            (None, request.size.and_then(|s| outer_size(&w.window, s)), cur_vis)
                        }
                    } else {
                        (None, request.size.and_then(|s| outer_size(&w.window, s)), cur_vis)
                    };
                let min_outer = outer_size(&w.window, min).unwrap_or(min);
                let superseded = match &self.frame_move {
                    Some(FrameMove::Moving { anim, .. }) if anim.notify => {
                        let cur_outer = anim.snap_rect(anim.sample(start).0, scale, self.resize_anchor);
                        Some(content_rect_for_outer(&w.window, cur_outer).unwrap_or(cur_outer))
                    }
                    _ => None,
                };
                (frame, visible, scale, outer_origin, outer, min_outer, superseded)
            };
            // Resizing again mid-flight keeps the edge the first resize keeps.
            let base = match &self.frame_move {
                Some(FrameMove::Moving { anim, .. }) => anim.to,
                _ => frame,
            };
            let chrome = match (request.size, outer) {
                (Some((cw, ch)), Some((ow, oh))) => ((ow - cw).max(0.0), (oh - ch).max(0.0)),
                _ => (0.0, 0.0),
            };
            let aspect = self.aspect_ratio.map(|ratio| AspectConstraint { ratio, chrome });
            let explicit_origin = outer_origin.is_some();
            let raw_to = target_with_origin(
                base,
                outer_origin,
                outer,
                min_outer,
                request.center,
                visible,
                self.resize_anchor,
                aspect,
            );
            let to = if explicit_origin {
                snap_edges(raw_to, scale)
            } else {
                snap_anchored(raw_to, scale, self.resize_anchor)
            };
            if let (Some((cw, ch)), Some((ow, oh))) = (request.size, outer) {
                self.geometry.size = ((to[2] - (ow - cw)).max(min.0), (to[3] - (oh - ch)).max(min.1));
            }
            if explicit_origin {
                self.logical_position = Some((f64::from(to[0]), f64::from(to[1])));
            }
            if let Some(prev_content) = superseded {
                self.push_frame_landed(
                    crate::FrameLanded { frame: prev_content, superseded: true },
                    !painting,
                );
            }
            // Centring alone carries on with a resize already moving.
            let spring = request.spring.or(
                match &self.frame_move {
                    Some(FrameMove::Moving { anim, .. }) => anim.spring,
                    _ => None,
                }
                .filter(|_| request.size.is_none() && request.origin.is_none()),
            );
            if painting {
                let previous = match &self.frame_move {
                    Some(FrameMove::Moving { anim, .. }) => Some(anim),
                    _ => None,
                };
                let anim = FrameAnim::retarget(previous, spring, start, frame, to)
                    .with_meta(request.notifies(), explicit_origin);
                self.frame_move = Some(FrameMove::animating(anim, [frame[0], frame[1]]));
                false
            } else {
                self.revoke_metal_pose_lease();
                self.frame_move = None;
                let landed = if let Some(w) = &self.win {
                    set_window_frame(&w.window, to);
                    request.notifies().then(|| content_rect_for_outer(&w.window, to).unwrap_or(to))
                } else {
                    None
                };
                if let Some(frame) = landed {
                    self.push_frame_landed(crate::FrameLanded { frame, superseded: false }, true);
                }
                self.sync_origin();
                self.placement_watch.mark_dirty();
                self.sync_surface_size()
            }
        }
        #[cfg(target_os = "windows")]
        {
            let _ = start;
            let requested = request.size;
            if let Some(size) = requested {
                self.frame_move = Some(FrameMove::jumped(size));
            }
            let applied = self.win.as_ref().and_then(|w| {
                let scale = crate::window::handle::sanitize_scale(w.window.scale_factor());
                crate::platform::win32::apply_window_frame(
                    &w.window,
                    request.origin,
                    requested,
                    min,
                    request.center,
                    self.resize_anchor,
                    self.aspect_ratio,
                )
                .map(|plan| (plan, scale))
            });
            if let Some((plan, scale)) = applied {
                if let Some(clamped) = plan.content_size {
                    self.geometry.size = clamped;
                    if plan.resized {
                        self.frame_move = Some(FrameMove::jumped(clamped));
                    }
                }
                if request.origin.is_some() && !request.center {
                    self.logical_position = Some((f64::from(plan.x) / scale, f64::from(plan.y) / scale));
                }
                if !plan.resized && requested.is_some() {
                    self.frame_move = None;
                }
                if plan.moved {
                    self.sync_origin();
                    self.placement_watch.mark_dirty();
                }
                if request.notifies()
                    && let Some(frame) = plan.content_frame
                {
                    self.push_frame_landed(
                        crate::FrameLanded { frame, superseded: false },
                        !painting,
                    );
                }
            }
            false
        }
        #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
        {
            use winit::dpi::PhysicalPosition;
            use crate::window::chrome;
            let _ = start;
            let Some(w) = &self.win else { return false };
            let window = &w.window;
            // Read before the resize request, which may apply at once.
            let (monitor, position, inner_pos, outer, inner) = (
                window.current_monitor(),
                window.outer_position(),
                window.inner_position(),
                window.outer_size(),
                window.inner_size(),
            );
            let scale = window.scale_factor() as f32;
            let border_w = outer.width.saturating_sub(inner.width) as f32;
            let border_h = outer.height.saturating_sub(inner.height) as f32;
            let (inset_x, inset_y) = match (position.as_ref(), inner_pos.as_ref()) {
                (Ok(o), Ok(i)) => (i.x.saturating_sub(o.x).max(0) as f32, i.y.saturating_sub(o.y).max(0) as f32),
                _ => (0.0, 0.0),
            };
            let work_area_for = |m: &winit::monitor::MonitorHandle| {
                let fallback = ((m.position().x, m.position().y), (m.size().width, m.size().height));
                #[cfg(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11"))]
                let ((vx, vy), (vw, vh)) = if self.wayland {
                    fallback
                } else {
                    crate::platform::x11::wm_state::work_area(fallback.0, fallback.1).unwrap_or(fallback)
                };
                #[cfg(not(all(unix, not(any(target_os = "macos", target_os = "ios", target_os = "android")), feature = "x11")))]
                let ((vx, vy), (vw, vh)) = fallback;
                let bounds = [
                    m.position().x as f32,
                    m.position().y as f32,
                    m.size().width as f32,
                    m.size().height as f32,
                ];
                (bounds, [vx as f32, vy as f32, vw as f32, vh as f32])
            };
            let outer_req = request.size.map(|(w, h)| (w * scale + border_w, h * scale + border_h));
            let outer_origin = if self.wayland || request.center {
                None
            } else {
                request.origin.map(|(cx, cy)| (cx * scale - inset_x, cy * scale - inset_y))
            };
            let visible = if let Some((ox, oy)) = outer_origin {
                let (ow, oh) = outer_req.unwrap_or((outer.width as f32, outer.height as f32));
                let screens: Vec<_> = window.available_monitors().map(|m| work_area_for(&m)).collect();
                crate::window::frame::pick_visible_area([ox, oy, ow, oh], &screens)
                    .or_else(|| monitor.as_ref().map(|m| work_area_for(m).1))
            } else {
                monitor.as_ref().map(|m| work_area_for(m).1)
            };
            let min_outer = (min.0 * scale + border_w, min.1 * scale + border_h);
            let current = position
                .ok()
                .map(|p| [p.x as f32, p.y as f32, outer.width as f32, outer.height as f32]);
            let aspect = self.aspect_ratio.map(|ratio| crate::window::frame::AspectConstraint {
                ratio,
                chrome: (border_w, border_h),
            });
            let planned = match (self.wayland, current, visible) {
                (false, Some(cur), Some(vis)) => Some((
                    cur,
                    crate::window::frame::target_with_origin(
                        cur,
                        outer_origin,
                        outer_req,
                        min_outer,
                        request.center,
                        vis,
                        self.resize_anchor,
                        aspect,
                    ),
                )),
                _ => None,
            };
            let clamped_size = request.size.map(|(w, h)| {
                let Some((ow, oh)) = outer_req else { return (w, h) };
                let (target_ow, target_oh) = if let Some((_, rect)) = planned {
                    (rect[2], rect[3])
                } else if let Some([_, _, vw, vh]) = visible {
                    crate::window::frame::clamp_outer_to_visible((ow, oh), min_outer, (vw, vh), aspect)
                } else {
                    (ow, oh)
                };
                (((target_ow - border_w) / scale).max(min.0), ((target_oh - border_h) / scale).max(min.1))
            });
            if let Some(clamped) = clamped_size {
                self.geometry.size = clamped;
            }
            let applied = if let Some(clamped) = clamped_size {
                self.frame_move = Some(FrameMove::jumped(clamped));
                chrome::request_inner_size(window, clamped)
            } else {
                None
            };
            if let Some(size) = applied {
                self.apply_immediate_resize(size, !painting);
            }
            // Wayland windows can't see or set their position.
            let landed_frame = if let Some((cur, [x, y, ow, oh])) = planned {
                if [x, y] != [cur[0], cur[1]]
                    && let Some(w) = &self.win
                {
                    w.window.set_outer_position(PhysicalPosition::new(x.round() as i32, y.round() as i32));
                    if outer_origin.is_some() {
                        let s = if scale > 0.0 && scale.is_finite() { f64::from(scale) } else { 1.0 };
                        self.logical_position = Some((f64::from(x.round()) / s, f64::from(y.round()) / s));
                    }
                    self.sync_origin();
                    self.placement_watch.mark_dirty();
                }
                [
                    (x + inset_x) / scale,
                    (y + inset_y) / scale,
                    ((ow - border_w) / scale).max(min.0),
                    ((oh - border_h) / scale).max(min.1),
                ]
            } else {
                let rt = self.app.rt();
                let (ox, oy) = rt.host.window_origin();
                let (cw, ch) = wayland_landed_size(
                    self.wayland && applied.is_some(),
                    rt.window_viewport(),
                    clamped_size,
                    (inner.width as f32 / scale, inner.height as f32 / scale),
                );
                [ox, oy, cw, ch]
            };
            if request.notifies() {
                self.push_frame_landed(
                    crate::FrameLanded { frame: landed_frame, superseded: false },
                    !painting,
                );
            }
            false
        }
    }
}