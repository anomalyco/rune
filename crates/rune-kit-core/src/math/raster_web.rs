//! Browser `wasm32` KaTeX display-list rasteriser backed by Canvas 2D (`OffscreenCanvas` with
//! `HTMLCanvasElement` fallback) and `Path2D`, keeping native math rasterization out of `app_bg.wasm`.

use std::fmt::Write as _;

use rune_font::{FontRef, GlyphId, GlyphScratch, OutlineSink};
use wasm_bindgen::{JsCast, JsValue};

use super::raster::{FontFaces, PreparedFallbacks, RasterBackend, walk_display_list};
use super::wire::{DisplayList, PathCmd};

struct WebPen {
    path: web_sys::Path2d,
    ox: f64,
    oy: f64,
    has_ops: bool,
}

impl OutlineSink for WebPen {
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
    fn draw_text(&self, font_css: &str, text: &str, x: f64, y: f64) -> bool;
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

            fn draw_text(&self, font_css: &str, text: &str, x: f64, y: f64) -> bool {
                self.set_font(font_css);
                self.set_text_align("left");
                self.set_text_baseline("alphabetic");
                self.fill_text(text, x, y).is_ok()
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

struct WebBackend<'a> {
    ctx: &'a dyn Canvas2d,
    paint: PaintState,
}

impl RasterBackend for WebBackend<'_> {
    fn draw_glyph(
        &mut self,
        font: &FontRef<'_>,
        gid: GlyphId,
        scale: f32,
        scratch: &mut GlyphScratch,
        ox: f32,
        oy: f32,
        rgba: [u8; 4],
    ) -> Option<()> {
        let path = web_sys::Path2d::new().ok()?;
        let mut pen = WebPen { path, ox: f64::from(ox), oy: f64::from(oy), has_ops: false };
        if font.outline_glyph_scaled(gid, &[], scale, scratch, &mut pen).is_err() {
            return Some(());
        }
        if pen.has_ops {
            self.paint.set_fill(self.ctx, rgba);
            self.ctx.fill_path_nonzero(&pen.path);
        }
        Some(())
    }

    fn draw_fallback_char(&mut self, ch: char, font_px: f32, ox: f32, oy: f32, rgba: [u8; 4]) -> Option<()> {
        self.paint.set_fill(self.ctx, rgba);
        let mut font_css = String::with_capacity(24);
        write!(font_css, "{font_px:.2}px sans-serif").ok()?;
        let mut buf = [0u8; 4];
        let text = ch.encode_utf8(&mut buf);
        self.ctx.draw_text(&font_css, text, f64::from(ox), f64::from(oy)).then_some(())
    }

    fn fill_rect(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, rgba: [u8; 4]) {
        self.paint.set_fill(self.ctx, rgba);
        self.ctx.fill_box(f64::from(x0), f64::from(y0), f64::from(x1 - x0), f64::from(y1 - y0));
    }

    fn draw_path(
        &mut self,
        ox: f32,
        oy: f32,
        em_px: f32,
        fill: bool,
        rgba: [u8; 4],
        commands: &[PathCmd],
    ) -> Option<()> {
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
            if fill {
                self.paint.set_fill(self.ctx, rgba);
                self.ctx.fill_path_nonzero(&path);
            } else {
                self.paint.set_stroke(self.ctx, rgba, em_px);
                self.ctx.stroke_path(&path);
            }
        }
        Some(())
    }
}

#[allow(clippy::too_many_arguments)]
fn render_display_list(
    ctx: &dyn Canvas2d,
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    fallbacks: &PreparedFallbacks,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    top_px: f32,
    default_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    let canvas_w_f64 = f64::from(px_w);
    let canvas_h_f64 = f64::from(px_h);
    if !ctx.set_identity_transform() {
        return None;
    }
    ctx.set_alpha(1.0);
    ctx.clear(canvas_w_f64, canvas_h_f64);

    let mut backend = WebBackend { ctx, paint: PaintState::new() };
    walk_display_list(&mut backend, dl, faces, fallbacks, px_w, px_h, em_px, margin_px, top_px, default_rgba)?;

    // Canvas 2D `getImageData` already yields straight (non-premultiplied) sRGB RGBA8 bytes,
    // matching `rune::Pixels` directly.
    let image = ctx.read_image_data(canvas_w_f64, canvas_h_f64)?;
    let rgba = image.data().0;
    let expected = (px_w as usize).checked_mul(px_h as usize)?.checked_mul(4)?;
    (rgba.len() == expected).then_some(rgba)
}

/// Rasterises a validated `DisplayList` onto a transient Canvas 2D surface and returns straight
/// RGBA8 pixels (`px_w * px_h * 4` bytes).
#[allow(clippy::too_many_arguments)]
pub(super) fn rasterize_rgba(
    dl: &DisplayList<'_>,
    faces: &FontFaces<'_>,
    fallbacks: &PreparedFallbacks,
    px_w: u32,
    px_h: u32,
    em_px: f32,
    margin_px: f32,
    top_px: f32,
    default_rgba: [u8; 4],
) -> Option<Vec<u8>> {
    let surface = CanvasSurface::new(px_w, px_h)?;
    render_display_list(surface.as_ctx(), dl, faces, fallbacks, px_w, px_h, em_px, margin_px, top_px, default_rgba)
}
