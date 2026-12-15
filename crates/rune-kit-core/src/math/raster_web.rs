//! Browser `wasm32` KaTeX display-list rasteriser backed by Canvas 2D (`OffscreenCanvas` with
//! `HTMLCanvasElement` fallback) and `Path2D`, keeping native math rasterization out of `app_bg.wasm`.

use std::fmt::Write as _;

use skrifa::MetadataProvider;
use skrifa::outline::{DrawSettings, OutlinePen};
use skrifa::prelude::{LocationRef, Size};
use wasm_bindgen::{JsCast, JsValue};

use super::raster::{FontFaces, MAIN_REGULAR_IDX, MAX_DASHES, resolve_color};
use super::wire::{DisplayItem, DisplayList, PathCmd};

struct WebPen {
    path: web_sys::Path2d,
    ox: f64,
    oy: f64,
    has_ops: bool,
}

impl OutlinePen for WebPen {
    fn move_to(&mut self, x: f32, y: f32) {
        self.has_ops = true;
        self.path.move_to(self.ox + f64::from(x), self.oy - f64::from(y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.has_ops = true;
        self.path.line_to(self.ox + f64::from(x), self.oy - f64::from(y));
    }

    fn quad_to(&mut self, cx0: f32, cy0: f32, x: f32, y: f32) {
        self.has_ops = true;
        self.path.quadratic_curve_to(
            self.ox + f64::from(cx0),
            self.oy - f64::from(cy0),
            self.ox + f64::from(x),
            self.oy - f64::from(y),
        );
    }

    fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
        self.has_ops = true;
        self.path.bezier_curve_to(
            self.ox + f64::from(cx0),
            self.oy - f64::from(cy0),
            self.ox + f64::from(cx1),
            self.oy - f64::from(cy1),
            self.ox + f64::from(x),
            self.oy - f64::from(y),
        );
    }

    fn close(&mut self) {
        self.path.close_path();
    }
}

trait Canvas2d {
    fn set_identity_transform(&self) -> bool;
    fn set_alpha(&self, alpha: f64);
    fn clear(&self, w: f64, h: f64);
    fn set_fill_style(&self, css: &str);
    fn set_stroke_style(&self, css: &str);
    fn fill_path_nonzero(&self, path: &web_sys::Path2d);
    fn fill_box(&self, x: f64, y: f64, w: f64, h: f64);
    fn configure_stroke(&self, width: f64);
    fn stroke_path(&self, path: &web_sys::Path2d);
    fn read_image_data(&self, w: f64, h: f64) -> Option<web_sys::ImageData>;
}

macro_rules! impl_canvas_2d {
    ($ty:ty) => {
        impl Canvas2d for $ty {
            fn set_identity_transform(&self) -> bool {
                self.set_transform(1.0, 0.0, 0.0, 1.0, 0.0, 0.0).is_ok()
            }

            fn set_alpha(&self, alpha: f64) {
                self.set_global_alpha(alpha);
            }

            fn clear(&self, w: f64, h: f64) {
                self.clear_rect(0.0, 0.0, w, h);
            }

            fn set_fill_style(&self, css: &str) {
                self.set_fill_style_str(css);
            }

            fn set_stroke_style(&self, css: &str) {
                self.set_stroke_style_str(css);
            }

            fn fill_path_nonzero(&self, path: &web_sys::Path2d) {
                self.fill_with_path_2d_and_winding(path, web_sys::CanvasWindingRule::Nonzero);
            }

            fn fill_box(&self, x: f64, y: f64, w: f64, h: f64) {
                self.fill_rect(x, y, w, h);
            }

            fn configure_stroke(&self, width: f64) {
                self.set_line_width(width);
                self.set_line_cap("butt");
                self.set_line_join("miter");
                self.set_miter_limit(4.0);
            }

            fn stroke_path(&self, path: &web_sys::Path2d) {
                self.stroke_with_path(path);
            }

            fn read_image_data(&self, w: f64, h: f64) -> Option<web_sys::ImageData> {
                self.get_image_data(0.0, 0.0, w, h).ok()
            }
        }
    };
}

impl_canvas_2d!(web_sys::OffscreenCanvasRenderingContext2d);
impl_canvas_2d!(web_sys::CanvasRenderingContext2d);

/// Scoped Canvas 2D backing store that zeroes `width`/`height` on drop so WebKit frees the
/// backing surface immediately on both normal completion and early bailouts.
enum CanvasSurface {
    Offscreen(web_sys::OffscreenCanvas, web_sys::OffscreenCanvasRenderingContext2d),
    Html(web_sys::HtmlCanvasElement, web_sys::CanvasRenderingContext2d),
}

impl CanvasSurface {
    fn new(px_w: u32, px_h: u32) -> Option<Self> {
        let opts = js_sys::Object::new();
        js_sys::Reflect::set(&opts, &JsValue::from_str("willReadFrequently"), &JsValue::TRUE).ok();

        if let Ok(canvas) = web_sys::OffscreenCanvas::new(px_w, px_h) {
            if let Ok(Some(ctx_obj)) = canvas.get_context_with_context_options("2d", opts.as_ref())
                && let Ok(ctx) = ctx_obj.dyn_into::<web_sys::OffscreenCanvasRenderingContext2d>()
            {
                return Some(Self::Offscreen(canvas, ctx));
            }
            canvas.set_width(0);
            canvas.set_height(0);
        }

        let document = web_sys::window()?.document()?;
        let canvas: web_sys::HtmlCanvasElement = document.create_element("canvas").ok()?.dyn_into().ok()?;
        canvas.set_width(px_w);
        canvas.set_height(px_h);
        if let Ok(Some(ctx_obj)) = canvas.get_context_with_context_options("2d", opts.as_ref())
            && let Ok(ctx) = ctx_obj.dyn_into::<web_sys::CanvasRenderingContext2d>()
        {
            return Some(Self::Html(canvas, ctx));
        }
        canvas.set_width(0);
        canvas.set_height(0);
        None
    }

    fn as_ctx(&self) -> &dyn Canvas2d {
        match self {
            Self::Offscreen(_, ctx) => ctx,
            Self::Html(_, ctx) => ctx,
        }
    }
}

impl Drop for CanvasSurface {
    fn drop(&mut self) {
        match self {
            Self::Offscreen(canvas, _) => {
                canvas.set_width(0);
                canvas.set_height(0);
            }
            Self::Html(canvas, _) => {
                canvas.set_width(0);
                canvas.set_height(0);
            }
        }
    }
}

#[inline]
fn format_rgb(buf: &mut String, r: u8, g: u8, b: u8) {
    buf.clear();
    write!(buf, "rgb({r},{g},{b})").ok();
}

struct PaintState {
    css: String,
    fill_rgb: Option<[u8; 3]>,
    stroke_rgb: Option<[u8; 3]>,
    alpha: u8,
    stroke_configured: bool,
}

impl PaintState {
    fn new() -> Self {
        Self { css: String::with_capacity(16), fill_rgb: None, stroke_rgb: None, alpha: 255, stroke_configured: false }
    }

    fn set_fill(&mut self, ctx: &dyn Canvas2d, rgba: [u8; 4]) {
        let rgb = [rgba[0], rgba[1], rgba[2]];
        if self.fill_rgb != Some(rgb) {
            format_rgb(&mut self.css, rgb[0], rgb[1], rgb[2]);
            ctx.set_fill_style(&self.css);
            self.fill_rgb = Some(rgb);
        }
        if self.alpha != rgba[3] {
            ctx.set_alpha(f64::from(rgba[3]) / 255.0);
            self.alpha = rgba[3];
        }
    }

    fn set_stroke(&mut self, ctx: &dyn Canvas2d, rgba: [u8; 4], em_px: f32) {
        let rgb = [rgba[0], rgba[1], rgba[2]];
        if self.stroke_rgb != Some(rgb) {
            format_rgb(&mut self.css, rgb[0], rgb[1], rgb[2]);
            ctx.set_stroke_style(&self.css);
            self.stroke_rgb = Some(rgb);
        }
        if self.alpha != rgba[3] {
            ctx.set_alpha(f64::from(rgba[3]) / 255.0);
            self.alpha = rgba[3];
        }
        if !self.stroke_configured {
            ctx.configure_stroke(f64::from((0.04 * em_px).max(1.0)));
            self.stroke_configured = true;
        }
    }
}

fn render_display_list(
    ctx: &dyn Canvas2d,
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    default_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    let canvas_w = px_w as f32;
    let canvas_h = px_h as f32;
    let canvas_w_f64 = f64::from(px_w);
    let canvas_h_f64 = f64::from(px_h);
    if !ctx.set_identity_transform() {
        return None;
    }
    ctx.set_alpha(1.0);
    ctx.clear(canvas_w_f64, canvas_h_f64);

    // RaTeX's display list places every item from the box's top edge (`to_display_list` starts at
    // `baseline_y = root.height`), so only the margin offsets it.
    let top = margin_px;
    let mut paint = PaintState::new();

    for item in &dl.items {
        match item {
            DisplayItem::Glyph { x, y, scale: g_scale, char_code, color, font } => {
                let ch = char::from_u32(*char_code)?;
                // Skip whitespace codepoints; fail cleanly on unmapped printable glyphs (e.g.
                // CJK/emoji) so the block falls back to highlighted code instead of leaving blank
                // holes.
                if ch.is_whitespace() {
                    continue;
                }
                let primary = faces.resolve(font)?;
                let (face, gid) = match primary.charmap().map(*char_code) {
                    Some(g) => (primary, g),
                    None => {
                        let fallback = faces.at(MAIN_REGULAR_IDX)?;
                        let g = fallback.charmap().map(*char_code)?;
                        (fallback, g)
                    }
                };
                let gx = margin_px + x * em_px;
                let gy = top + y * em_px;
                if gx < -em_px * 4.0 || gx > canvas_w + em_px * 4.0 || gy < -em_px * 4.0 || gy > canvas_h + em_px * 4.0
                {
                    continue;
                }
                let font_px = (g_scale * em_px).clamp(1.0, 512.0);
                let Some(outline) = face.outline_glyphs().get(gid) else {
                    continue;
                };
                let path = web_sys::Path2d::new().ok()?;
                let mut pen = WebPen { path, ox: f64::from(gx), oy: f64::from(gy), has_ops: false };
                let settings = DrawSettings::unhinted(Size::new(font_px), LocationRef::default());
                if outline.draw(settings, &mut pen).is_err() {
                    continue;
                }
                if pen.has_ops {
                    paint.set_fill(ctx, resolve_color(*color, default_rgba));
                    ctx.fill_path_nonzero(&pen.path);
                }
            }
            DisplayItem::Line { x, y, width, thickness, color, dashed } => {
                let lx = margin_px + x * em_px;
                let lw = width * em_px;
                let lh = (thickness * em_px).max(1.0);
                let ly = top + y * em_px - lh * 0.5;
                // Clip strictly to canvas bounds before iterating dashes (prevents off-canvas
                // and f32-ULP infinite loops on huge `\hdashline` / `\rule` widths).
                let x0 = lx.max(0.0);
                let x1 = (lx + lw).min(canvas_w);
                let y0 = ly.max(0.0);
                let y1 = (ly + lh).min(canvas_h);
                if x1 <= x0 || y1 <= y0 {
                    continue;
                }
                paint.set_fill(ctx, resolve_color(*color, default_rgba));
                if *dashed {
                    let dash = (0.18 * em_px).max(2.0);
                    let gap = (0.12 * em_px).max(1.5);
                    let period = dash + gap;
                    let start_k = ((x0 - lx) / period).floor().max(0.0);
                    let mut cx = lx + start_k * period;
                    for _ in 0..MAX_DASHES {
                        if cx >= x1 {
                            break;
                        }
                        let seg0 = cx.max(x0);
                        let seg1 = (cx + dash).min(x1);
                        if seg1 > seg0 {
                            ctx.fill_box(f64::from(seg0), f64::from(y0), f64::from(seg1 - seg0), f64::from(y1 - y0));
                        }
                        cx += period;
                    }
                } else {
                    ctx.fill_box(f64::from(x0), f64::from(y0), f64::from(x1 - x0), f64::from(y1 - y0));
                }
            }
            DisplayItem::Rect { x, y, width, height, color } => {
                let rx = margin_px + x * em_px;
                let ry = top + y * em_px;
                let rw = width * em_px;
                let rh = height * em_px;
                let x0 = rx.max(0.0);
                let y0 = ry.max(0.0);
                let x1 = (rx + rw).min(canvas_w);
                let y1 = (ry + rh).min(canvas_h);
                if x1 > x0 && y1 > y0 {
                    paint.set_fill(ctx, resolve_color(*color, default_rgba));
                    ctx.fill_box(f64::from(x0), f64::from(y0), f64::from(x1 - x0), f64::from(y1 - y0));
                }
            }
            DisplayItem::Path { x, y, fill, color, commands } => {
                if commands.is_empty() {
                    continue;
                }
                let ox = margin_px + x * em_px;
                let oy = top + y * em_px;
                let path = web_sys::Path2d::new().ok()?;
                let mut has_ops = false;
                let mut has_subpath = false;
                let mut last_move = (0.0_f64, 0.0_f64);
                for &cmd in commands {
                    match cmd {
                        PathCmd::MoveTo(px, py) => {
                            let mx = f64::from(ox + px * em_px);
                            let my = f64::from(oy + py * em_px);
                            has_ops = true;
                            has_subpath = true;
                            last_move = (mx, my);
                            path.move_to(mx, my);
                        }
                        PathCmd::LineTo(px, py) => {
                            if !has_subpath {
                                path.move_to(last_move.0, last_move.1);
                                has_subpath = true;
                            }
                            has_ops = true;
                            path.line_to(f64::from(ox + px * em_px), f64::from(oy + py * em_px));
                        }
                        PathCmd::QuadTo(x1, y1, px, py) => {
                            if !has_subpath {
                                path.move_to(last_move.0, last_move.1);
                                has_subpath = true;
                            }
                            has_ops = true;
                            path.quadratic_curve_to(
                                f64::from(ox + x1 * em_px),
                                f64::from(oy + y1 * em_px),
                                f64::from(ox + px * em_px),
                                f64::from(oy + py * em_px),
                            );
                        }
                        PathCmd::CubicTo(x1, y1, x2, y2, px, py) => {
                            if !has_subpath {
                                path.move_to(last_move.0, last_move.1);
                                has_subpath = true;
                            }
                            has_ops = true;
                            path.bezier_curve_to(
                                f64::from(ox + x1 * em_px),
                                f64::from(oy + y1 * em_px),
                                f64::from(ox + x2 * em_px),
                                f64::from(oy + y2 * em_px),
                                f64::from(ox + px * em_px),
                                f64::from(oy + py * em_px),
                            );
                        }
                        PathCmd::Close => {
                            path.close_path();
                            has_subpath = false;
                        }
                    }
                }
                if has_ops {
                    let rgba = resolve_color(*color, default_rgba);
                    if *fill {
                        paint.set_fill(ctx, rgba);
                        ctx.fill_path_nonzero(&path);
                    } else {
                        paint.set_stroke(ctx, rgba, em_px);
                        ctx.stroke_path(&path);
                    }
                }
            }
        }
    }

    // Canvas 2D `getImageData` already yields straight (non-premultiplied) sRGB RGBA8 bytes,
    // matching `rune::Pixels` directly.
    let image = ctx.read_image_data(canvas_w_f64, canvas_h_f64)?;
    let rgba = image.data().0;
    let expected = (px_w as usize).checked_mul(px_h as usize)?.checked_mul(4)?;
    (rgba.len() == expected).then_some(rgba)
}

/// Rasterises a validated `DisplayList` onto a transient Canvas 2D surface and returns straight
/// RGBA8 pixels (`px_w * px_h * 4` bytes).
pub(super) fn rasterize_rgba(
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    default_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    let surface = CanvasSurface::new(px_w, px_h)?;
    render_display_list(surface.as_ctx(), dl, faces, px_w, px_h, em_px, margin_px, default_rgba)
}
