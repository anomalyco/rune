//! `ImageCache::url`: an image by URL. On web the browser fetches it and decodes it with its
//! own codecs (WebCodecs `ImageDecoder` for animated GIF, WebP and APNG where available, and
//! `createImageBitmap` otherwise) off the main thread, and the straight RGBA lands through the
//! same mip path as `ImageCache::rgba`. On native a URL without a scheme is a path and a `file:`
//! URL names one; both load like `ImageCache::file`.
pub(crate) mod bitmap;
mod path;

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(unused_imports))]
pub(crate) use path::file_path;
#[cfg(feature = "lottie")]
pub(crate) use path::is_unc_or_device_path;

use super::{Image, ImageCache, Input, icon_pixels};
#[cfg(any(test, not(all(target_arch = "wasm32", target_os = "unknown")), feature = "web-browser"))]
use super::ImageError;
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
use super::Decoded;
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
use crate::mips::maybe_downsample_rgba;
#[cfg(test)]
use crate::mips::mip_chain;
#[cfg(all(test, any(feature = "svg", all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
use crate::mips::mip_chain_with_intrinsic;
#[cfg(all(test, any(feature = "svg", all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
use crate::svg::svg_rgba_with_size;
#[cfg(test)]
use super::MAX_SIDE;
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
use super::ImageLimits;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use super::{animated, header};

/// Default browser fetch timeout for URL image loads (milliseconds).
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
const FETCH_TIMEOUT_MS: u32 = 30_000;

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/from_url.js")]
extern "C" {
    /// Resolves to `[isSvg, mimeType, Uint8Array]`, the raw bytes fetched from `url`, rejecting
    /// responses larger than `max_bytes`, aborting after `timeout_ms` ms, and registering an
    /// `AbortController` under `cancel_id` so dropping the image aborts the in-flight request.
    #[wasm_bindgen(js_name = fetchBytes)]
    fn fetch_bytes(url: &str, max_bytes: f64, timeout_ms: u32, cancel_id: u32) -> js_sys::Promise;
    /// Like `fetchBytes`, refusing HTTP redirects so validated Lottie URLs cannot redirect to
    /// unvalidated origins or private hosts.
    #[cfg(feature = "lottie")]
    #[wasm_bindgen(js_name = fetchBytesStrict)]
    fn fetch_bytes_strict(url: &str, max_bytes: f64, timeout_ms: u32, cancel_id: u32) -> js_sys::Promise;
    /// Aborts an in-flight `fetchBytes` request registered under `cancel_id`, if still active.
    #[wasm_bindgen(js_name = cancelFetch)]
    pub(crate) fn cancel_fetch(cancel_id: u32);
    /// Resolves to `[width, height, bitmapId, Uint8Array | null]`. When `allow_bitmap` is true
    /// (provably opaque still) and either side is over 512 px, the image stays registered as a
    /// live `ImageBitmap` (`bitmapId != 0`, fourth slot `null`) for zero-readback
    /// `copyExternalImageToTexture` uploads; otherwise returns straight sRGB RGBA (`bitmapId == 0`,
    /// fourth slot `Uint8Array`).
    #[wasm_bindgen(js_name = decodeStillImage)]
    fn decode_still_image(
        bytes: &[u8],
        mime: &str,
        max_side: u32,
        max_source_side: u32,
        max_raster_px: u32,
        resize_width: u32,
        resize_height: u32,
        allow_bitmap: bool,
    ) -> js_sys::Promise;
    /// Closes and removes a registered `ImageBitmap` returned by `decodeStillImage`.
    #[wasm_bindgen(js_name = closeBitmap)]
    fn close_bitmap(id: u32);
    /// Reads straight-alpha sRGB RGBA8 bytes from live `ImageBitmap` `id` at `(out_w, out_h)`.
    #[cfg_attr(target_feature = "atomics", allow(dead_code))]
    #[wasm_bindgen(catch, js_name = readBitmapRgba)]
    fn read_bitmap_rgba(
        id: u32,
        out_w: u32,
        out_h: u32,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
    /// Returns live `ImageBitmap` `id` directly when `(target_w, target_h)` matches its size, or a
    /// temporary GPU-accelerated 2D canvas blitted to `(target_w, target_h)` when clamped.
    #[cfg_attr(target_feature = "atomics", allow(dead_code))]
    #[wasm_bindgen(catch, js_name = acquireBitmapGpuSource)]
    fn acquire_bitmap_gpu_source(
        id: u32,
        target_w: u32,
        target_h: u32,
    ) -> Result<wasm_bindgen::JsValue, wasm_bindgen::JsValue>;
    /// Releases any temporary clamped canvas allocated by `acquireBitmapGpuSource`.
    #[cfg_attr(target_feature = "atomics", allow(dead_code))]
    #[wasm_bindgen(js_name = releaseBitmapGpuSource)]
    fn release_bitmap_gpu_source();
    /// Resolves to `[session, frameCount, repetitionCount]` via WebCodecs `ImageDecoder`, or
    /// `null` when unavailable, unsupported, or single-frame.
    #[wasm_bindgen(js_name = openAnimatedDecoder)]
    fn open_animated_decoder(bytes: &[u8], mime: &str) -> js_sys::Promise;
    /// Resolves to `[width, height, durationUs, Uint8Array]` for one animated frame.
    #[wasm_bindgen(js_name = decodeAnimatedFrame)]
    fn decode_animated_frame(session: &wasm_bindgen::JsValue, frame_index: u32, max_side: u32) -> js_sys::Promise;
    /// Closes an open `ImageDecoder` session and releases its scratch canvas.
    #[wasm_bindgen(js_name = closeAnimatedDecoder)]
    fn close_animated_decoder(session: &wasm_bindgen::JsValue);
    /// Resolves in a later task, letting the browser draw and handle input in between.
    #[wasm_bindgen(js_name = nextTask)]
    fn next_task() -> js_sys::Promise;
}

impl ImageCache {
    /// The image at `url`, shared by URL, size and scale like [`ImageCache::file`] (SVG
    /// rasterizes to fit `size_pt` at `scale`; other formats ignore both). Pending until it
    /// arrives, then the cache's waker redraws.
    ///
    /// On web the browser fetches `url`, relative to the page, and decodes it off the main
    /// thread, following the raster formats Chrome decodes in every browser: PNG (APNG animates),
    /// JPEG, GIF (animates), WebP (animates), BMP, ICO, AVIF (stills and sequence first frame)
    /// and JPEG XL, turned upright by EXIF orientation. Animated GIF, WebP and APNG decode every
    /// frame through WebCodecs `ImageDecoder` where available (Chrome, Edge and Firefox) and fall
    /// back to their first frame through `createImageBitmap` where `ImageDecoder` is absent.
    /// `image/svg+xml` and `.svg`/`.svgz` URLs rasterize with Rune's SVG renderer. Images over
    /// 8192 pixels a side, failed requests and cross-origin images without CORS resolve to
    /// [`Image::error`]. On native, where Rune has no HTTP client, a path or `file:` URL loads
    /// like [`ImageCache::file`] and other URLs fail; fetch those bytes yourself and call
    /// [`ImageCache::load`].
    pub fn url(&self, url: &str, size_pt: f32, scale: f32) -> Image {
        let px = icon_pixels(size_pt, scale);
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-url\0");
        hash.update(url.as_bytes());
        hash.update(&[0]);
        let svg_fonts = crate::cache::SvgFontSnapshot::capture();
        hash.update(&px.to_le_bytes());
        svg_fonts.mix_hash(&mut hash);
        self.request(*hash.finalize().as_bytes(), svg_fonts, Input::Url(url.to_owned(), px))
    }

    /// One image in several sizes, as an HTML `srcset`: `sources` are `(url, width in pixels)`,
    /// and this loads the narrowest at least `size_pt × scale` pixels wide (or the widest), as
    /// [`ImageCache::url`]. Pass the width the image shows at, so a phone fetches the small
    /// file; images are shared by the file chosen, so a window resizing within one file's range
    /// loads nothing new. An `--html` export writes every source, so the browser picks one
    /// too. SVG sources rasterize at their listed width.
    pub fn url_set(&self, sources: &[(&str, u32)], size_pt: f32, scale: f32) -> Image {
        let need = (size_pt * scale).ceil();
        let mut sorted = sources.to_vec();
        rune_core::sort::sort_by_u64_key_stable(&mut sorted, |s| u64::from(s.1));
        let Some(&(url, width)) = sorted.iter().find(|s| s.1 as f32 >= need).or(sorted.last()) else {
            return self.url("", size_pt, scale);
        };
        let mut srcset = String::with_capacity(
            sorted.iter().map(|(u, _)| u.len() + 10).sum(),
        );
        for (i, (u, w)) in sorted.iter().enumerate() {
            if i > 0 {
                srcset.push_str(", ");
            }
            std::fmt::Write::write_fmt(&mut srcset, format_args!("{u} {w}w")).ok();
        }
        let mut hash = rune_core::blake3::Hasher::new();
        hash.update(b"rune-url-set\0");
        hash.update(url.as_bytes());
        hash.update(&[0]);
        let svg_fonts = crate::cache::SvgFontSnapshot::capture();
        hash.update(srcset.as_bytes());
        svg_fonts.mix_hash(&mut hash);
        self.request_set(*hash.finalize().as_bytes(), svg_fonts, Input::Url(url.to_owned(), width.max(1)), Some(srcset.into()))
    }
}

/// What the browser handed back for a URL.
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(super) enum Fetched {
    /// Straight-alpha sRGB RGBA8 the browser decoded.
    Rgba(u32, u32, Vec<u8>),
    /// SVG or SVGZ bytes, which Rune rasterizes at `px`.
    #[cfg(any(feature = "svg", all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
    Svg(Vec<u8>),
}

/// The mips for a fetched image, or why not, naming the URL.
#[cfg(test)]
pub(super) fn land(url: &str, fetched: Fetched, px: u32) -> Result<Decoded, ImageError> {
    land_scaled(url, fetched, px, None)
}

/// Like [`land`], optionally downsampling raster pixels to fit `max_raster_px` before building
/// mips.
#[cfg(test)]
pub(super) fn land_scaled(url: &str, fetched: Fetched, px: u32, max_raster_px: Option<u32>) -> Result<Decoded, ImageError> {
    #[cfg(not(any(feature = "svg", all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))))]
    let _ = px;
    match fetched {
        Fetched::Rgba(w, h, bytes) => maybe_downsample_rgba(w, h, bytes, max_raster_px)
            .and_then(|(w, h, bytes)| mip_chain(w, h, &bytes)),
        #[cfg(any(feature = "svg", all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
        Fetched::Svg(bytes) => svg_rgba_with_size(&bytes, px)
            .and_then(|(w, h, intrinsic, bytes)| mip_chain_with_intrinsic(w, h, &bytes, Some(intrinsic))),
    }
    .map_err(|e| ImageError(format!("{url}: {e}")))
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
async fn build_mips_in_slices(
    url: &str,
    w: u32,
    h: u32,
    intrinsic: Option<[f32; 2]>,
    bytes: &[u8],
    limits: ImageLimits,
    keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    /// About a few milliseconds of mip work on a phone.
    const SLICE: usize = 1 << 15;
    if !keep_going() {
        return None;
    }
    let named = |e: ImageError| ImageError(format!("{url}: {e}"));
    if !limits.mips() {
        let (mip0, has_alpha) = match super::mips::build_mip0(w, h, bytes) {
            Ok(v) => v,
            Err(e) => return Some(Err(named(e))),
        };
        return Some(Ok(Decoded {
            mips: crate::MipChain::from_mip0_only(mip0),
            blocks: None,
            motion: None,
            intrinsic,
            gamut: crate::ColorGamut::Srgb,
            opaque: !has_alpha,
        }));
    }
    let mut steps = match super::mips::MipSteps::new(w, h, bytes) {
        Ok(steps) => steps,
        Err(e) => return Some(Err(named(e))),
    };
    while !steps.step(SLICE) {
        rune_core::web_promise::JsFuture::from(next_task()).await.ok();
        if !keep_going() {
            return None;
        }
    }
    let mut decoded = steps.finish();
    decoded.intrinsic = intrinsic;
    Some(Ok(decoded))
}

/// Rasterizes SVG or SVGZ bytes natively through the browser's isolated `<img>` + Canvas 2D path
/// and builds linear-light mips in main-thread slices when `rune-image`'s `svg` feature is off.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", not(feature = "svg")))]
pub(super) async fn decode_svg_in_browser(
    label: &str,
    bytes: &[u8],
    px: u32,
    limits: ImageLimits,
    keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !keep_going() {
        return None;
    }
    let (w, h, intrinsic, rgba) = match crate::svg::header::rasterize_in_browser(label, bytes, px, limits).await {
        Ok(v) => v,
        Err(e) => return Some(Err(e)),
    };
    build_mips_in_slices(label, w, h, Some(intrinsic), &rgba, limits, keep_going).await
}

/// `land_scaled` on the browser's main thread, where frames draw too: the mips are built a
/// slice at a time with a task between slices, so no slice holds a frame or input up for long.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn land_in_slices(
    url: &str,
    fetched: Fetched,
    px: u32,
    max_raster_px: Option<u32>,
    limits: ImageLimits,
    svg_fonts: &crate::cache::SvgFontSnapshot, keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !keep_going() { return None; }
    let (w, h, intrinsic, bytes) = match fetched {
        Fetched::Rgba(w, h, bytes) => {
            let (w, h, bytes) = match maybe_downsample_rgba(w, h, bytes, max_raster_px) {
                Ok(v) => v,
                Err(e) => return Some(Err(ImageError(format!("{url}: {e}")))),
            };
            (w, h, None, bytes)
        }
        Fetched::Svg(bytes) => {
            #[cfg(feature = "svg")]
            let (w, h, intrinsic, bytes) = match crate::cache::svg_fonts::rgba_with_size_and_limits(&bytes, px, limits, svg_fonts) {
                Ok(v) => v,
                Err(e) => return Some(Err(ImageError(format!("{url}: {e}")))),
            };
            #[cfg(not(feature = "svg"))]
            let (w, h, intrinsic, bytes) = {
                let _ = svg_fonts;
                match crate::svg::header::rasterize_in_browser(url, &bytes, px, limits).await {
                    Ok(v) => v,
                    Err(e) => return Some(Err(e)),
                }
            };
            (w, h, Some(intrinsic), bytes)
        }
    };
    build_mips_in_slices(url, w, h, intrinsic, &bytes, limits, keep_going).await
}

/// Builds linear-light mips for straight-alpha `bytes` in main-thread slices, stopping early and
/// returning `None` if `keep_going` becomes false between slices.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn mip_chain_in_slices(
    width: u32,
    height: u32,
    bytes: &[u8],
    keep_going: impl Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    const SLICE: usize = 1 << 15;
    if !keep_going() {
        return None;
    }
    let mut steps = match super::mips::MipSteps::new(width, height, bytes) {
        Ok(steps) => steps,
        Err(e) => return Some(Err(e)),
    };
    while !steps.step(SLICE) {
        rune_core::web_promise::JsFuture::from(next_task()).await.ok();
        if !keep_going() {
            return None;
        }
    }
    Some(Ok(steps.finish()))
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
fn next_fetch_id() -> u32 {
    use std::sync::atomic::{AtomicU32, Ordering};
    static NEXT_FETCH_ID: AtomicU32 = AtomicU32::new(1);
    loop {
        let id = NEXT_FETCH_ID.fetch_add(1, Ordering::Relaxed);
        if id != 0 {
            return id;
        }
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
struct FetchCancelGuard(u32);

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
impl Drop for FetchCancelGuard {
    fn drop(&mut self) {
        if self.0 != 0 {
            cancel_fetch(self.0);
        }
    }
}

/// Fetches `url` and decodes it in the browser, checking declared dimensions before decoding,
/// animating GIF, WebP and APNG via WebCodecs `ImageDecoder` when available, and building mips
/// in main-thread slices. Returns `None` if `keep_going` turns false mid-decode.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn fetch_and_land_in_slices(
    url: &str, px: u32, svg_fonts: &crate::cache::SvgFontSnapshot,
    state: &std::sync::Weak<crate::State>, keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    fetch_and_land_in_slices_with_limits(url, px, None, ImageLimits::new(), true, svg_fonts, state, keep_going).await
}

/// Fetches `url` and decodes it under `limits` (`ImageCache::file_with_limits` on web).
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn fetch_and_land_with_limits_in_slices(
    url: &str, px: u32, limits: ImageLimits, svg_fonts: &crate::cache::SvgFontSnapshot,
    state: &std::sync::Weak<crate::State>, keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    let allow_anim = animated::web::allow_browser_animation(None, limits);
    fetch_and_land_in_slices_with_limits(url, px, None, limits, allow_anim, svg_fonts, state, keep_going).await
}

/// Fetches `url` and decodes it scaled to `max_px` under `limits` (`ImageCache::file_scaled` /
/// `file_scaled_with_limits` on web).
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn fetch_and_land_scaled_in_slices(
    url: &str, max_px: u32, limits: ImageLimits, svg_fonts: &crate::cache::SvgFontSnapshot,
    state: &std::sync::Weak<crate::State>, keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    let allow_anim = animated::web::allow_browser_animation(Some(max_px), limits);
    fetch_and_land_in_slices_with_limits(url, max_px, Some(max_px), limits, allow_anim, svg_fonts, state, keep_going).await
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
async fn fetch_and_land_in_slices_with_limits(
    url: &str, svg_px: u32, max_raster_px: Option<u32>, limits: ImageLimits,
    allow_animation: bool, svg_fonts: &crate::cache::SvgFontSnapshot,
    state: &std::sync::Weak<crate::State>, keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    use std::sync::atomic::Ordering;
    use wasm_bindgen::JsCast;
    let max_bytes = if max_raster_px.is_some() {
        limits.max_source_alloc()
    } else {
        limits.max_alloc()
    };
    let Some(live_state) = state.upgrade() else {
        return None;
    };
    let cancel_id = next_fetch_id();
    let promise = fetch_bytes(url, max_bytes as f64, FETCH_TIMEOUT_MS, cancel_id);
    live_state.fetch_cancel.store(cancel_id, Ordering::Release);
    drop(live_state);
    let mut guard = FetchCancelGuard(cancel_id);
    let reply = js_await(url, promise).await;
    guard.0 = 0;
    if let Some(live_state) = state.upgrade() {
        live_state.fetch_cancel.store(0, Ordering::Release);
    }
    if !keep_going() {
        return None;
    }
    let reply: js_sys::Array = match reply {
        Ok(v) => v.unchecked_into(),
        Err(e) => return Some(Err(e)),
    };
    let is_svg = reply.get(0).as_bool().unwrap_or(false);
    let mime = reply.get(1).as_string().unwrap_or_default();
    let bytes = reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec();
    if crate::ktx2::is_ktx2(&bytes) {
        rune_core::web_promise::JsFuture::from(next_task()).await.ok();
        return decode_fetched_ktx2(url, &bytes, max_raster_px, limits, keep_going);
    }
    if is_svg {
        rune_core::web_promise::JsFuture::from(next_task()).await.ok();
        return land_in_slices(url, Fetched::Svg(bytes), svg_px, None, limits, svg_fonts, keep_going).await;
    }
    decode_and_land_in_browser(url, &bytes, &mime, limits, max_raster_px, allow_animation, keep_going).await
}

/// Decodes fetched KTX2 bytes through Rune's native KTX2 block decoder instead of the browser's
/// raster image codecs, prefixing errors with `label`.
#[cfg(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser")))]
pub(super) fn decode_fetched_ktx2(
    label: &str,
    bytes: &[u8],
    max_raster_px: Option<u32>,
    limits: ImageLimits,
    keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    crate::ktx2::decode_bytes_with_limits(bytes, max_raster_px, limits, keep_going)
        .map(|r| r.map_err(|e| ImageError(format!("{label}: {e}"))))
}

/// Encoded image bytes decoded by the browser's own codecs, off the main thread, so a web build
/// carries no JPEG/GIF/WebP decoders of its own. Declared and returned dimensions are checked
/// against `limits` before and after decoding; when `allow_animation` is set, animated GIF,
/// WebP and APNG decode every frame through WebCodecs `ImageDecoder` where available and fall
/// back to `createImageBitmap` (first frame) otherwise.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(super) async fn decode_and_land_in_browser(
    label: &str,
    bytes: &[u8],
    mime: &str,
    limits: ImageLimits,
    max_raster_px: Option<u32>,
    allow_animation: bool,
    keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !keep_going() {
        return None;
    }
    if crate::ktx2::is_ktx2(bytes) {
        return decode_fetched_ktx2(label, bytes, max_raster_px, limits, keep_going);
    }
    let preflight_limits = if max_raster_px.is_some() {
        limits.for_web_scaled_preflight()
    } else {
        limits
    };
    if let Err(e) = header::check_with_limits(bytes, preflight_limits) {
        return Some(Err(ImageError(format!("{label}: {e}"))));
    }
    let resize_target = if let Some(max_px) = max_raster_px {
        match crate::scaled::web_resize_target(bytes, max_px, limits) {
            Ok(target) => target,
            Err(e) => return Some(Err(ImageError(format!("{label}: {e}")))),
        }
    } else {
        None
    };
    if allow_animation && !limits.first_frame_only() && let Some(anim_mime) = animated::web::animated_mime(bytes) {
        match decode_animated_in_browser(label, bytes, anim_mime, limits, max_raster_px, keep_going).await {
            AnimatedBrowserOutcome::Decoded(res) => return Some(res),
            AnimatedBrowserOutcome::Cancelled => return None,
            AnimatedBrowserOutcome::FallbackToStill => {}
        }
    }
    if !keep_going() {
        return None;
    }
    // Restrict the zero-readback `ImageBitmap` fast path to provably opaque stills on
    // single-realm (`not(target_feature = "atomics")`) wasm32:
    // - Rune's `Mip` contract uses linear-light premultiplication (`srgb_encode(C_linear * A)`),
    //   whereas browser `copyExternalImageToTexture` premultiplies in encoded sRGB (identical only
    //   when `A == 1.0` everywhere).
    // - Under `+atomics`, each Web Worker owns an independent JS `liveBitmaps` module realm, so
    //   disabling `allowBitmap` avoids leaking bitmaps dropped on another worker.
    #[cfg(not(target_feature = "atomics"))]
    let proven_opaque = bitmap::header_proven_opaque(bytes);
    #[cfg(target_feature = "atomics")]
    let proven_opaque = false;
    let max_source_side = if max_raster_px.is_some() { limits.max_source_side() } else { limits.max_side() };
    let (rw, rh) = resize_target.unwrap_or((0, 0));
    let still = match browser_still_reply(
        label,
        decode_still_image(
            bytes,
            mime,
            limits.max_side(),
            max_source_side,
            max_raster_px.unwrap_or(0),
            rw,
            rh,
            proven_opaque,
        ),
    )
    .await
    {
        Ok(still) => still,
        Err(e) => return Some(Err(e)),
    };
    match still {
        StillReply::Bitmap(w, h, id) => {
            #[cfg(target_feature = "atomics")]
            {
                let _ = (w, h);
                close_bitmap(id.get());
                return Some(Err(ImageError(format!("{label}: bitmap fast path is disabled with wasm atomics"))));
            }
            #[cfg(not(target_feature = "atomics"))]
            {
                if !proven_opaque {
                    close_bitmap(id.get());
                    return Some(Err(ImageError(format!("{label}: bitmap fast path requires proven-opaque image"))));
                }
                // Wrap immediately so dropping on cancellation or budget failure closes the bitmap.
                let web_bitmap = bitmap::WebBitmap::new(w, h, id, !limits.mips());
                if !keep_going() {
                    return None;
                }
                if w == 0 || h == 0 || !limits.fits(w, h, 4) {
                    return Some(Err(ImageError(format!("{label}: exceeds pixel budget"))));
                }
                Some(Ok(Decoded {
                    mips: crate::MipChain::from_web_bitmap(web_bitmap),
                    blocks: None,
                    motion: None,
                    intrinsic: None,
                    gamut: crate::ColorGamut::Srgb,
                    opaque: true,
                }))
            }
        }
        StillReply::Rgba(w, h, rgba) => {
            if !keep_going() {
                return None;
            }
            if !limits.fits(w, h, 4) {
                return Some(Err(ImageError(format!("{label}: exceeds pixel budget"))));
            }
            land_in_slices(label, Fetched::Rgba(w, h, rgba), 0, max_raster_px, limits, &crate::cache::SvgFontSnapshot::empty(), keep_going).await
        }
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
enum AnimatedBrowserOutcome {
    Decoded(Result<Decoded, ImageError>),
    Cancelled,
    FallbackToStill,
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
enum FrameDecodeError {
    Limit(ImageError),
    Decode,
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
struct AnimatedSession(wasm_bindgen::JsValue);

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
impl Drop for AnimatedSession {
    fn drop(&mut self) {
        close_animated_decoder(&self.0);
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
async fn decode_animated_in_browser(
    label: &str,
    bytes: &[u8],
    mime: &str,
    limits: ImageLimits,
    max_raster_px: Option<u32>,
    keep_going: &dyn Fn() -> bool,
) -> AnimatedBrowserOutcome {
    use animated::web::{BrowserAnimationBuilder, BrowserFrameStep};
    use wasm_bindgen::JsCast;

    if !keep_going() {
        return AnimatedBrowserOutcome::Cancelled;
    }
    let opened = match rune_core::web_promise::JsFuture::from(open_animated_decoder(bytes, mime)).await {
        Ok(val) if !val.is_null() && !val.is_undefined() => val,
        _ => return AnimatedBrowserOutcome::FallbackToStill,
    };
    let arr: js_sys::Array = opened.unchecked_into();
    let session = AnimatedSession(arr.get(0));
    if !keep_going() {
        return AnimatedBrowserOutcome::Cancelled;
    }
    let frame_count = arr.get(1).as_f64().unwrap_or(0.0) as usize;
    let repetition_count = arr.get(2).as_f64().unwrap_or(f64::INFINITY);
    if frame_count < 2 {
        return AnimatedBrowserOutcome::FallbackToStill;
    }

    let named = |e: ImageError| ImageError(format!("{label}: {e}"));
    let mut builder = BrowserAnimationBuilder::new(frame_count, repetition_count, limits, max_raster_px);

    for i in 0..frame_count {
        if !keep_going() {
            return AnimatedBrowserOutcome::Cancelled;
        }
        let frame_max_side = if max_raster_px.is_some() { limits.max_source_side() } else { limits.max_side() };
        let (w, h, duration_us, rgba) =
            match decode_one_animated_frame(label, &session.0, i as u32, frame_max_side).await {
                Ok(v) => v,
                Err(FrameDecodeError::Limit(e)) => return AnimatedBrowserOutcome::Decoded(Err(e)),
                Err(FrameDecodeError::Decode) if i == 0 => return AnimatedBrowserOutcome::FallbackToStill,
                // A truncated file plays the frames it has, matching native and browsers.
                Err(FrameDecodeError::Decode) => break,
            };
        if !keep_going() {
            return AnimatedBrowserOutcome::Cancelled;
        }
        match builder.check_frame(w, h) {
            Ok(BrowserFrameStep::Continue) => {}
            Ok(BrowserFrameStep::Stop) | Ok(BrowserFrameStep::FallBackToStill) => break,
            Err(e) => return AnimatedBrowserOutcome::Decoded(Err(named(e))),
        }
        let (fw, fh, rgba) = match crate::mips::maybe_downsample_rgba_with_max_source(
            w,
            h,
            rgba,
            max_raster_px,
            frame_max_side,
        ) {
            Ok(v) => v,
            Err(e) => return AnimatedBrowserOutcome::Decoded(Err(named(e))),
        };
        let mips = if limits.mips() {
            match mip_chain_in_slices(fw, fh, &rgba, keep_going).await {
                Some(Ok(decoded)) => decoded.mips,
                Some(Err(e)) => return AnimatedBrowserOutcome::Decoded(Err(named(e))),
                None => return AnimatedBrowserOutcome::Cancelled,
            }
        } else {
            match crate::mips::build_mip0(fw, fh, &rgba) {
                Ok((mip0, _)) => crate::MipChain::from_mip0_only(mip0),
                Err(e) => return AnimatedBrowserOutcome::Decoded(Err(named(e))),
            }
        };
        drop(rgba);
        if builder.push_frame(duration_us, mips) != BrowserFrameStep::Continue {
            break;
        }
    }

    match builder.finish() {
        Some(decoded) => AnimatedBrowserOutcome::Decoded(Ok(decoded)),
        None => AnimatedBrowserOutcome::FallbackToStill,
    }
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
async fn decode_one_animated_frame(
    label: &str,
    session: &wasm_bindgen::JsValue,
    frame_index: u32,
    max_side: u32,
) -> Result<(u32, u32, f64, Vec<u8>), FrameDecodeError> {
    use wasm_bindgen::JsCast;
    let value = rune_core::web_promise::JsFuture::from(decode_animated_frame(session, frame_index, max_side))
        .await
        .map_err(|e| {
            let is_limit = js_sys::Reflect::get(&e, &wasm_bindgen::JsValue::from_str("runeLimit"))
                .ok()
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if is_limit {
                let why = e
                    .dyn_ref::<js_sys::Error>()
                    .map_or_else(|| format!("{e:?}"), |e| String::from(e.message()));
                FrameDecodeError::Limit(ImageError(format!("{label}: {why}")))
            } else {
                FrameDecodeError::Decode
            }
        })?;
    let reply: js_sys::Array = value.unchecked_into();
    let w = reply.get(0).as_f64().unwrap_or(0.0) as u32;
    let h = reply.get(1).as_f64().unwrap_or(0.0) as u32;
    let duration_us = reply.get(2).as_f64().unwrap_or(0.0);
    let bytes = reply.get(3).unchecked_into::<js_sys::Uint8Array>().to_vec();
    Ok((w, h, duration_us, bytes))
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
pub(crate) async fn js_await(url: &str, promise: js_sys::Promise) -> Result<wasm_bindgen::JsValue, ImageError> {
    use wasm_bindgen::JsCast;
    rune_core::web_promise::JsFuture::from(promise).await.map_err(|e| {
        let why = e.dyn_ref::<js_sys::Error>().map_or_else(|| format!("{e:?}"), |e| String::from(e.message()));
        ImageError(format!("{url}: {why}"))
    })
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
enum StillReply {
    Bitmap(u32, u32, std::num::NonZeroU32),
    Rgba(u32, u32, Vec<u8>),
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "web-browser"))]
async fn browser_still_reply(url: &str, promise: js_sys::Promise) -> Result<StillReply, ImageError> {
    use wasm_bindgen::JsCast;
    let reply: js_sys::Array = js_await(url, promise).await?.unchecked_into();
    let side = |i| reply.get(i).as_f64().unwrap_or(0.0) as u32;
    let w = side(0);
    let h = side(1);
    let raw_id = reply.get(2).as_f64().unwrap_or(0.0) as u32;
    if let Some(id) = std::num::NonZeroU32::new(raw_id) {
        return Ok(StillReply::Bitmap(w, h, id));
    }
    let bytes = reply.get(3).unchecked_into::<js_sys::Uint8Array>().to_vec();
    Ok(StillReply::Rgba(w, h, bytes))
}

/// Fetches raw bytes from `url` in the browser under `max_bytes` and `FETCH_TIMEOUT_MS`,
/// invoking `on_start` with the cancellation id before awaiting and `on_finish` after.
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser", feature = "lottie"))]
pub(crate) async fn fetch_raw_bytes(
    url: &str,
    max_bytes: u64,
    on_start: impl FnOnce(u32),
    on_finish: impl FnOnce(),
) -> Result<Vec<u8>, ImageError> {
    use wasm_bindgen::JsCast;
    let cancel_id = next_fetch_id();
    let promise = fetch_bytes_strict(url, max_bytes as f64, FETCH_TIMEOUT_MS, cancel_id);
    on_start(cancel_id);
    let mut guard = FetchCancelGuard(cancel_id);
    let reply = js_await(url, promise).await;
    guard.0 = 0;
    on_finish();
    let reply: js_sys::Array = reply?.unchecked_into();
    Ok(reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec())
}

/// The bytes of the font file a native `url` names (`App::font_url`).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[doc(hidden)]
pub fn font_file(url: &str) -> Result<Vec<u8>, ImageError> {
    let path = file_path(url)?;
    super::read_regular_file(&path)
}

#[cfg(all(test, feature = "png", feature = "icc"))]
#[path = "from_url_tests.rs"]
mod tests;
