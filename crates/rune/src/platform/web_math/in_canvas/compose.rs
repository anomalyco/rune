//! Shared GPU (`Renderer::draw_over`) and CPU (`CpuPainter`) instance staging and premultiplied
//! BGRA8 compositing for in-canvas web windows and overlays.

use rune_paint::{MAX_SPATIAL_NODES, SpatialNode};

use crate::render::{Instance, KIND_RECT, KIND_SEGMENT, KIND_SHADOW, Kind, NO_CLIP};

use super::{CORNER_RADIUS, FrameMetrics, sanitize_scale};

/// Open clip threshold matching `rune_paint::place::OPEN_EDGE`.
const OPEN_EDGE: f32 = 1e6;

/// Drop shadow parameters matching `tooling/virtual_desktop/composite.rs` proportions:
/// `(sigma_pt, offset_y_pt, opacity)`.
const KEY_SHADOW: (f32, f32, f32) = (14.0, 10.0, 0.36);
const INACTIVE_SHADOW: (f32, f32, f32) = (6.0, 4.0, 0.22);

/// Visual and geometric inputs for staging one visible in-canvas window or overlay.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ChromeStyle {
    /// Outer window rect `[x, y, w, h]` in logical points relative to the target buffer origin.
    pub(crate) outer: [f32; 4],
    /// Content rect `[x, y, w, h]` in logical points relative to the target buffer origin.
    pub(crate) content: [f32; 4],
    /// Device pixels per logical point.
    pub(crate) scale: f32,
    /// Draws a rounded frame, title bar, close button, and 1 px border ring.
    pub(crate) titled: bool,
    /// Draws a drop shadow behind the outer frame.
    pub(crate) shadow: bool,
    /// Leaves the window content backdrop clear when `true`.
    pub(crate) transparent: bool,
    /// Whether this window currently holds keyboard focus.
    pub(crate) focused: bool,
    /// Whether the window's effective theme is dark.
    pub(crate) dark: bool,
    /// Whether the target composites premultiplied sRGB bytes (`true`) or linear light (`false`).
    pub(crate) srgb_blend: bool,
    /// Whether the pointer hovers this window's close button.
    pub(crate) close_hovered: bool,
    /// Whether the primary pointer is actively pressed inside this window's close button.
    pub(crate) close_pressed: bool,
    /// Runtime clear color (`rt.clear_color()`), used for opaque content backdrop.
    pub(crate) clear_color: [f32; 4],
}

#[inline]
fn encode_color(rgba: [u8; 4], srgb_blend: bool) -> [f32; 4] {
    let a = f32::from(rgba[3]) / 255.0;
    let ch = |v: u8| {
        let s = f32::from(v) / 255.0;
        let c = if srgb_blend { s } else { crate::color::srgb_decode(s) };
        c * a
    };
    [ch(rgba[0]), ch(rgba[1]), ch(rgba[2]), a]
}

#[inline]
fn rect_instance(rect: [f32; 4], radii: [f32; 4], fill: [f32; 4]) -> Instance {
    Instance {
        rect,
        radii,
        fill,
        border: [0.0; 4],
        params: [0.0, KIND_RECT, 0.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

#[inline]
fn segment_instance(a: [f32; 2], b: [f32; 2], half_width: f32, fill: [f32; 4]) -> Instance {
    let pad = half_width.max(0.5) + 1.0;
    let x0 = a[0].min(b[0]) - pad;
    let y0 = a[1].min(b[1]) - pad;
    let x1 = a[0].max(b[0]) + pad;
    let y1 = a[1].max(b[1]) + pad;
    Instance {
        rect: [x0, y0, (x1 - x0).max(1.0), (y1 - y0).max(1.0)],
        radii: [a[0], a[1], b[0], b[1]],
        fill,
        border: [0.0; 4],
        params: [half_width, KIND_SEGMENT, 1.0, 1.0],
        uv: [0.0; 4],
        clip: NO_CLIP,
        fade: [0; 4],
    }
}

/// Returns the rounded drop-shadow parameters `(sigma_px, offset_y_px, opacity)` at `scale`.
#[inline]
fn shadow_params(focused: bool, scale: f32) -> (f32, f32, f32) {
    let (sigma_pt, offset_pt, opacity) = if focused { KEY_SHADOW } else { INACTIVE_SHADOW };
    ((sigma_pt * scale * 0.5).max(0.5), offset_pt * scale, opacity)
}

/// Returns the rounded device-pixel content rect `[x, y, w, h]` (`w, h >= 1`) used by
/// [`build_window_instances`], so callers shifting [`SpatialNode`] clips share the exact box.
#[inline]
pub(crate) fn content_rect_px(style: ChromeStyle) -> [f32; 4] {
    let s = sanitize_scale(style.scale);
    [
        (style.content[0] * s).round(),
        (style.content[1] * s).round(),
        (style.content[2] * s).round().max(1.0),
        (style.content[3] * s).round().max(1.0),
    ]
}

/// Clamps `clip` inside `bounds`, preserving closed rounded/faded clip boxes (`fade != [0; 4]`)
/// by clamping only open edges (`<= -OPEN_EDGE` / `>= OPEN_EDGE`) and leaving `NaN` edges empty.
#[inline]
fn clamp_clip(clip: &mut [f32; 4], fade: [u32; 4], bounds: [f32; 4]) {
    if fade == [0; 4] {
        if !clip[0].is_nan() { clip[0] = clip[0].max(bounds[0]); }
        if !clip[1].is_nan() { clip[1] = clip[1].max(bounds[1]); }
        if !clip[2].is_nan() { clip[2] = clip[2].min(bounds[2]); }
        if !clip[3].is_nan() { clip[3] = clip[3].min(bounds[3]); }
    } else {
        if clip[0] <= -OPEN_EDGE { clip[0] = bounds[0]; }
        if clip[1] <= -OPEN_EDGE { clip[1] = bounds[1]; }
        if clip[2] >= OPEN_EDGE { clip[2] = bounds[2]; }
        if clip[3] >= OPEN_EDGE { clip[3] = bounds[3]; }
    }
}

/// Copies `nodes` (up to [`MAX_SPATIAL_NODES`]) into `out`, shifting each active (`sid >= 1`)
/// node's finite closed window-space `clip` edge (`|edge| < OPEN_EDGE`, matching
/// `Instance::translate` and `rune-cpu-boot::shift_spatial_nodes_clips`) by
/// `(content_px[0], content_px[1])` and clamping it to `content_px` via [`clamp_clip`].
///
/// Clears `out` with no work when `nodes` is empty. Slot `0` (identity), `offset` (content
/// instances are already translated by [`build_window_instances`]), `opacity`, `meta`, and
/// `fade` (translation-invariant packed widths, relative origin offsets, and clip radii) stay
/// unchanged.
pub(crate) fn shift_window_spatial_nodes(
    nodes: &[SpatialNode],
    content_px: [f32; 4],
    out: &mut Vec<SpatialNode>,
) {
    out.clear();
    if nodes.is_empty() {
        return;
    }
    let len = nodes.len().min(MAX_SPATIAL_NODES);
    out.extend_from_slice(&nodes[..len]);
    let (dx, dy) = (content_px[0], content_px[1]);
    let bounds = [dx, dy, dx + content_px[2], dy + content_px[3]];
    for node in out.iter_mut().skip(1) {
        for (k, edge) in node.clip.iter_mut().enumerate() {
            let delta = if k & 1 == 0 { dx } else { dy };
            if delta != 0.0 && edge.is_finite() && edge.abs() < OPEN_EDGE {
                *edge += delta;
            }
        }
        clamp_clip(&mut node.clip, node.fade, bounds);
    }
}

/// Builds the full device-pixel `Instance` list for one in-canvas window or overlay into `out`.
///
/// The same staged list feeds both `Renderer::draw_over` (WebGPU / WebGL2) and `CpuPainter`
/// (CPU 2D canvas), keeping shadows, rounded chrome, close affordance, and content clipping
/// visually identical across backends with zero custom WGSL shaders.
pub(crate) fn build_window_instances(
    content: &[Instance],
    style: ChromeStyle,
    out: &mut Vec<Instance>,
) {
    out.clear();
    let s = sanitize_scale(style.scale);
    let outer_px = [
        (style.outer[0] * s).round(),
        (style.outer[1] * s).round(),
        (style.outer[2] * s).round().max(1.0),
        (style.outer[3] * s).round().max(1.0),
    ];
    let content_px = content_rect_px(style);
    let radius = if style.titled {
        (CORNER_RADIUS * s).min(outer_px[2] * 0.5).min(outer_px[3] * 0.5)
    } else {
        0.0
    };
    let extra = if style.titled { 8 } else { 2 };
    out.reserve(content.len() + extra);

    if style.shadow {
        let (sigma, offset_y, opacity) = shadow_params(style.focused, s);
        let alpha = (opacity * 255.0).round().clamp(0.0, 255.0) as u8;
        out.push(Instance {
            rect: [outer_px[0], outer_px[1] + offset_y, outer_px[2], outer_px[3]],
            radii: [radius; 4],
            fill: encode_color([0, 0, 0, alpha], style.srgb_blend),
            border: [0.0; 4],
            params: [0.0, KIND_SHADOW, sigma, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }

    let metrics = FrameMetrics { titled: style.titled, resizable: false };
    if style.titled {
        let frame_bg = match (style.dark, style.focused) {
            (true, true) => [34, 36, 42, 255],
            (true, false) => [28, 30, 35, 255],
            (false, true) => [242, 243, 246, 255],
            (false, false) => [232, 234, 238, 255],
        };
        let sep_rgba = if style.dark { [255, 255, 255, 28] } else { [0, 0, 0, 26] };
        let title_h = (content_px[1] - outer_px[1]).max(0.0);
        if !style.transparent {
            out.push(rect_instance(outer_px, [radius; 4], encode_color(frame_bg, style.srgb_blend)));
        }
        if title_h > 0.0 {
            out.push(rect_instance(
                [outer_px[0], outer_px[1], outer_px[2], title_h],
                [radius, radius, 0.0, 0.0],
                encode_color(frame_bg, style.srgb_blend),
            ));
            let line_h = (1.0 * s).max(1.0).min(title_h);
            out.push(rect_instance(
                [outer_px[0], outer_px[1] + title_h - line_h, outer_px[2], line_h],
                [0.0; 4],
                encode_color(sep_rgba, style.srgb_blend),
            ));
        }
        if let Some(cb) = metrics.close_button_rect(style.outer) {
            let cb_px = [
                (cb[0] * s).round(),
                (cb[1] * s).round(),
                (cb[2] * s).round().max(1.0),
                (cb[3] * s).round().max(1.0),
            ];
            let btn_rgba = if style.close_pressed {
                [214, 62, 62, 255]
            } else if style.close_hovered {
                [235, 82, 82, 255]
            } else if style.dark {
                [255, 255, 255, 24]
            } else {
                [0, 0, 0, 20]
            };
            let btn_r = cb_px[2].min(cb_px[3]) * 0.5;
            out.push(rect_instance(cb_px, [btn_r; 4], encode_color(btn_rgba, style.srgb_blend)));
            let icon_rgba = if style.close_hovered || style.close_pressed {
                [255, 255, 255, 245]
            } else if style.dark {
                [225, 228, 234, 210]
            } else {
                [48, 52, 60, 210]
            };
            let icon_fill = encode_color(icon_rgba, style.srgb_blend);
            let inset = (cb_px[2].min(cb_px[3]) * 0.30).max(2.0);
            let x0 = cb_px[0] + inset;
            let y0 = cb_px[1] + inset;
            let x1 = cb_px[0] + cb_px[2] - inset;
            let y1 = cb_px[1] + cb_px[3] - inset;
            if x1 > x0 && y1 > y0 {
                let hw = (0.75 * s).max(0.6);
                out.push(segment_instance([x0, y0], [x1, y1], hw, icon_fill));
                out.push(segment_instance([x1, y0], [x0, y1], hw, icon_fill));
            }
        }
    }

    if !style.transparent && style.clear_color[3] > 0.0 {
        let bottom_radii = if style.titled { [0.0, 0.0, radius, radius] } else { [0.0; 4] };
        out.push(rect_instance(content_px, bottom_radii, style.clear_color));
    }

    let content_clip = [
        content_px[0],
        content_px[1],
        content_px[0] + content_px[2],
        content_px[1] + content_px[3],
    ];
    let (dx, dy) = (content_px[0], content_px[1]);
    for src in content {
        if src.kind() == Some(Kind::LayerEnd) {
            out.push(*src);
            continue;
        }
        let mut inst = *src;
        inst.translate(dx, dy);
        // Spatially tagged instances store `clip` in content-local space; `shift_window_spatial_nodes`
        // shifts and clamps the window-space `SpatialNode::clip` applied after `offset`.
        if inst.spatial_id() == 0 {
            clamp_clip(&mut inst.clip, inst.fade, content_clip);
        }
        out.push(inst);
    }

    if style.titled {
        let border_rgba = match (style.dark, style.focused) {
            (true, true) => [255, 255, 255, 64],
            (true, false) => [255, 255, 255, 32],
            (false, true) => [0, 0, 0, 58],
            (false, false) => [0, 0, 0, 30],
        };
        let border_w = (1.0 * s).max(1.0);
        out.push(Instance {
            rect: outer_px,
            radii: [radius; 4],
            fill: [0.0; 4],
            border: encode_color(border_rgba, style.srgb_blend),
            params: [border_w, KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: NO_CLIP,
            fade: [0; 4],
        });
    }
}

/// Shifts `LayerRenderEffectDraw` indices past the chrome prefix emitted by
/// [`build_window_instances`] and translates `box_rect` into the staged window's content origin.
pub(crate) fn shift_window_render_effects<'a>(
    effects: &'a [rune_paint::LayerRenderEffectDraw],
    staged_len: usize,
    content_len: usize,
    style: ChromeStyle,
) -> std::borrow::Cow<'a, [rune_paint::LayerRenderEffectDraw]> {
    if effects.is_empty() {
        return std::borrow::Cow::Borrowed(effects);
    }
    let suffix = usize::from(style.titled);
    let prefix = staged_len.saturating_sub(content_len.saturating_add(suffix)) as u32;
    let content_px = content_rect_px(style);
    if prefix == 0 && content_px[0] == 0.0 && content_px[1] == 0.0 {
        return std::borrow::Cow::Borrowed(effects);
    }
    let shifted = effects
        .iter()
        .cloned()
        .map(|mut d| {
            if prefix > 0 {
                d.shift_instances_from(0, prefix);
            }
            d.translate(content_px[0], content_px[1]);
            d
        })
        .collect();
    std::borrow::Cow::Owned(shifted)
}

/// Tight clamped pixel rect `[x0, y0, x1, y1)` covering a window and its drop shadow inside
/// `canvas_px`, for sizing a per-window CPU scratch buffer.
pub(crate) fn padded_shadow_bounds_px(
    outer: [f32; 4],
    shadow: bool,
    focused: bool,
    scale: f32,
    canvas_px: (u32, u32),
) -> Option<[u32; 4]> {
    if canvas_px.0 == 0 || canvas_px.1 == 0 {
        return None;
    }
    let s = sanitize_scale(scale);
    let (pad, offset_y) = if shadow {
        let (sigma, oy, _) = shadow_params(focused, s);
        ((sigma * 3.0).ceil() + 2.0, oy)
    } else {
        (2.0, 0.0)
    };
    let x0 = ((outer[0] * s).floor() - pad).max(0.0);
    let y0 = ((outer[1] * s).floor() - pad).max(0.0);
    let x1 = (((outer[0] + outer[2]) * s).ceil() + pad).min(canvas_px.0 as f32);
    let y1 = (((outer[1] + outer[3]) * s).ceil() + offset_y.max(0.0) + pad).min(canvas_px.1 as f32);
    if x1 <= x0 || y1 <= y0 {
        return None;
    }
    Some([x0 as u32, y0 as u32, x1 as u32, y1 as u32])
}

/// Composites premultiplied BGRA8 `src` over `dst` at `dst_origin` using source-over blending.
pub(crate) fn composite_bgra_over(
    dst: &mut [u8],
    dst_size: (u32, u32),
    src: &[u8],
    src_size: (u32, u32),
    dst_origin: (u32, u32),
) {
    let (dw, dh) = (dst_size.0 as usize, dst_size.1 as usize);
    let (sw, sh) = (src_size.0 as usize, src_size.1 as usize);
    let (ox, oy) = (dst_origin.0 as usize, dst_origin.1 as usize);
    if ox >= dw || oy >= dh || sw == 0 || sh == 0 {
        return;
    }
    let copy_w = sw.min(dw - ox);
    let copy_h = sh.min(dh - oy);
    let Some(dst_stride) = dw.checked_mul(4) else { return };
    let Some(dst_need) = dst_stride.checked_mul(dh) else { return };
    let Some(src_stride) = sw.checked_mul(4) else { return };
    let Some(src_need) = src_stride.checked_mul(sh) else { return };
    let Some(copy_bytes) = copy_w.checked_mul(4) else { return };
    if dst.len() < dst_need || src.len() < src_need {
        return;
    }
    let ox_bytes = ox * 4;
    for row in 0..copy_h {
        let d_off = (oy + row) * dst_stride + ox_bytes;
        let s_off = row * src_stride;
        let d_row = &mut dst[d_off..d_off + copy_bytes];
        let s_row = &src[s_off..s_off + copy_bytes];
        for (dp, sp) in d_row.chunks_exact_mut(4).zip(s_row.chunks_exact(4)) {
            let sa = sp[3];
            if sa == 0 {
                continue;
            }
            if sa == 255 {
                dp.copy_from_slice(sp);
                continue;
            }
            let inv = u16::from(255 - sa);
            for c in 0..4 {
                let blended = u16::from(sp[c]) + ((u16::from(dp[c]) * inv + 127) / 255);
                dp[c] = blended.min(255) as u8;
            }
        }
    }
}
