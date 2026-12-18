//! Browser `createImageBitmap` + `OffscreenCanvas`/`HTMLCanvasElement` backend for
//! `rune-image`'s async transform and encode helpers on `wasm32-unknown-unknown`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use wasm_bindgen::JsCast;

use crate::from_url::js_await;
use crate::probe::RasterFormat;
use crate::{ImageError, ImageLimits};

use super::{
    CropRect, EncodeFormat, validate_common_inputs, validate_crop_bounds, validate_crop_syntax,
    validate_format_args, validate_rgba_buffer,
};

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/transform/web.js")]
extern "C" {
    #[wasm_bindgen(js_name = decodeRgbaScaled)]
    fn js_decode_rgba_scaled(
        bytes: &[u8],
        mime: &str,
        max_side: u32,
        max_side_limit: u32,
        max_pixels_limit: f64,
        max_source_side: u32,
        max_source_pixels: f64,
        resize_width: u32,
        resize_height: u32,
    ) -> js_sys::Promise;

    #[wasm_bindgen(js_name = cropAndEncode)]
    fn js_crop_and_encode(
        bytes: &[u8],
        mime: &str,
        has_crop: bool,
        crop_x: u32,
        crop_y: u32,
        crop_w: u32,
        crop_h: u32,
        max_side: u32,
        max_side_limit: u32,
        max_pixels_limit: f64,
        max_source_side: u32,
        max_source_pixels: f64,
        out_mime: &str,
        quality: u8,
        has_matte: bool,
        matte_r: u8,
        matte_g: u8,
        matte_b: u8,
    ) -> js_sys::Promise;

    #[wasm_bindgen(js_name = encodeRgbaPng)]
    fn js_encode_rgba_png(rgba: &[u8], width: u32, height: u32) -> js_sys::Promise;
}

fn format_mime(format: RasterFormat) -> &'static str {
    match format {
        RasterFormat::Png => "image/png",
        RasterFormat::Jpeg => "image/jpeg",
        RasterFormat::Gif => "image/gif",
        RasterFormat::Webp => "image/webp",
        RasterFormat::Bmp => "image/bmp",
        RasterFormat::Ico => "image/x-icon",
        RasterFormat::Avif => "image/avif",
        RasterFormat::Jxl => "image/jxl",
        RasterFormat::Heif => "image/heif",
        _ => "",
    }
}

fn source_pixel_cap(limits: ImageLimits) -> u64 {
    let side_sq = u64::from(limits.max_source_side()) * u64::from(limits.max_source_side());
    let alloc_px = limits.max_source_alloc() / 4;
    limits.max_source_pixels().min(side_sq).min(alloc_px)
}

pub(super) async fn decode_rgba_scaled(
    bytes: Arc<[u8]>,
    max_side: u32,
    limits: ImageLimits,
) -> Result<(u32, u32, Vec<u8>), ImageError> {
    validate_common_inputs(&bytes, max_side, limits)?;
    crate::header::check_with_limits(&bytes, limits.for_web_scaled_preflight())?;
    let mime = crate::probe::probe_raster_with_format(&bytes, limits)
        .map(|(_, fmt)| format_mime(fmt))
        .unwrap_or("");
    let (rw, rh) = crate::scaled::web_resize_target(&bytes, max_side, limits)?.unwrap_or((0, 0));
    let reply: js_sys::Array = js_await(
        "decode_rgba_scaled",
        js_decode_rgba_scaled(
            &bytes,
            mime,
            max_side,
            limits.max_side(),
            limits.effective_max_pixels() as f64,
            limits.max_source_side(),
            source_pixel_cap(limits) as f64,
            rw,
            rh,
        ),
    )
    .await?
    .unchecked_into();
    let w = reply.get(0).as_f64().unwrap_or(0.0) as u32;
    let h = reply.get(1).as_f64().unwrap_or(0.0) as u32;
    if !limits.fits(w, h, 4) {
        return Err(ImageError("image exceeds pixel budget".into()));
    }
    let rgba = reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec();
    validate_rgba_buffer(w, h, rgba.len())?;
    Ok((w, h, rgba))
}

pub(super) async fn crop_and_encode(
    bytes: Arc<[u8]>,
    crop_rect: Option<CropRect>,
    max_side: u32,
    format: EncodeFormat,
    limits: ImageLimits,
) -> Result<Vec<u8>, ImageError> {
    validate_common_inputs(&bytes, max_side, limits)?;
    validate_format_args(format)?;
    if let Some(rect) = crop_rect {
        validate_crop_syntax(rect)?;
        let (out_w, out_h) = crate::mips::scaled_dimensions(rect.width, rect.height, max_side);
        if !limits.fits(out_w, out_h, 4) {
            return Err(ImageError("image exceeds pixel budget".into()));
        }
    }
    let preflight = if crop_rect.is_some() {
        limits.for_source_decode()
    } else {
        limits.for_web_scaled_preflight()
    };
    crate::header::check_with_limits(&bytes, preflight)?;
    let mime = match crate::probe::probe_raster_with_format(&bytes, limits) {
        Ok((info, fmt)) => {
            if let (Some(rect), Some([up_w, up_h])) = (crop_rect, info.upright_size) {
                validate_crop_bounds(rect, up_w, up_h)?;
            }
            format_mime(fmt)
        }
        Err(_) => "",
    };
    let (has_crop, cx, cy, cw, ch) = match crop_rect {
        Some(r) => (true, r.x, r.y, r.width, r.height),
        None => (false, 0, 0, 0, 0),
    };
    let (out_mime, quality, has_matte, mr, mg, mb) = match format {
        EncodeFormat::Png => ("image/png", 0, false, 0, 0, 0),
        EncodeFormat::Jpeg { quality, matte } => {
            ("image/jpeg", quality, true, matte[0], matte[1], matte[2])
        }
        EncodeFormat::Webp => ("image/webp", 0, false, 0, 0, 0),
    };
    let out = js_await(
        "crop_and_encode",
        js_crop_and_encode(
            &bytes,
            mime,
            has_crop,
            cx,
            cy,
            cw,
            ch,
            max_side,
            limits.max_side(),
            limits.effective_max_pixels() as f64,
            limits.max_source_side(),
            source_pixel_cap(limits) as f64,
            out_mime,
            quality,
            has_matte,
            mr,
            mg,
            mb,
        ),
    )
    .await?;
    Ok(out.unchecked_into::<js_sys::Uint8Array>().to_vec())
}

pub(super) async fn to_png(
    width: u32,
    height: u32,
    rgba: Arc<[u8]>,
) -> Result<Vec<u8>, ImageError> {
    validate_rgba_buffer(width, height, rgba.len())?;
    let out = js_await("to_png", js_encode_rgba_png(&rgba, width, height)).await?;
    Ok(out.unchecked_into::<js_sys::Uint8Array>().to_vec())
}
