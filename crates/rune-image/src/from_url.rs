//! `ImageCache::url`: an image by URL. On web the browser fetches it and decodes it with its
//! own codecs (`createImageBitmap`, so WebP and AVIF too) off the main thread, and the straight
//! RGBA lands through the same mip path as `ImageCache::rgba`. On native a URL without a scheme
//! is a path and a `file:` URL names one; both load like `ImageCache::file`.
use super::{Decoded, Image, ImageCache, ImageError, Input, icon_pixels, maybe_downsample_rgba, mip_chain};
#[cfg(any(feature = "svg", target_arch = "wasm32"))]
use super::{mip_chain_with_intrinsic, svg_rgba_with_size};
#[cfg(any(test, target_arch = "wasm32"))]
use super::MAX_SIDE;
#[cfg(target_arch = "wasm32")]
use super::{ImageLimits, header};

#[cfg(target_arch = "wasm32")]
#[wasm_bindgen::prelude::wasm_bindgen(module = "/src/from_url.js")]
extern "C" {
    /// Resolves to `[isSvg, mimeType, Uint8Array]`, the raw bytes fetched from `url`.
    #[wasm_bindgen(js_name = fetchBytes)]
    fn fetch_bytes(url: &str) -> js_sys::Promise;
    /// Resolves to `[width, height, Uint8Array]`, straight sRGB RGBA the browser decoded from
    /// encoded image bytes (PNG, JPEG, GIF's first frame, WebP, BMP, ICO, AVIF, JPEG XL).
    #[wasm_bindgen(js_name = decodeImage)]
    fn decode_image(bytes: &[u8], mime: &str, max_side: u32) -> js_sys::Promise;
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
    /// thread, following the raster formats Chrome decodes in every browser: PNG, JPEG, GIF's
    /// first frame, WebP, BMP, ICO, AVIF (stills and sequence first frame) and JPEG XL, turned
    /// upright by EXIF orientation. `image/svg+xml` and `.svg`/`.svgz` URLs rasterize with
    /// Rune's SVG renderer. Images over 8192 pixels a side, failed requests and cross-origin
    /// images without CORS resolve to [`Image::error`]. On native, where Rune has no HTTP
    /// client, a path or `file:` URL loads like [`ImageCache::file`] and other URLs fail; fetch
    /// those bytes yourself and call [`ImageCache::load`].
    pub fn url(&self, url: &str, size_pt: f32, scale: f32) -> Image {
        let px = icon_pixels(size_pt, scale);
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-url\0");
        hash.update(url.as_bytes());
        hash.update(&[0]);
        hash.update(&px.to_le_bytes());
        self.request(*hash.finalize().as_bytes(), Input::Url(url.to_owned(), px))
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
        sorted.sort_by_key(|s| s.1);
        let Some(&(url, width)) = sorted.iter().find(|s| s.1 as f32 >= need).or(sorted.last()) else {
            return self.url("", size_pt, scale);
        };
        let srcset: String = sorted.iter().map(|(u, w)| format!("{u} {w}w")).collect::<Vec<_>>().join(", ");
        let mut hash = blake3::Hasher::new();
        hash.update(b"rune-url-set\0");
        hash.update(url.as_bytes());
        hash.update(&[0]);
        hash.update(srcset.as_bytes());
        self.request_set(*hash.finalize().as_bytes(), Input::Url(url.to_owned(), width.max(1)), Some(srcset.into()))
    }
}

/// What the browser handed back for a URL.
#[cfg_attr(not(any(test, target_arch = "wasm32")), allow(dead_code))]
pub(super) enum Fetched {
    /// Straight-alpha sRGB RGBA8 the browser decoded.
    Rgba(u32, u32, Vec<u8>),
    /// SVG or SVGZ bytes, which Rune rasterizes at `px`.
    #[cfg(any(feature = "svg", target_arch = "wasm32"))]
    Svg(Vec<u8>),
}

/// The mips for a fetched image, or why not, naming the URL.
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn land(url: &str, fetched: Fetched, px: u32) -> Result<Decoded, ImageError> {
    land_scaled(url, fetched, px, None)
}

/// Like [`land`], optionally downsampling raster pixels to fit `max_raster_px` before building
/// mips (used by [`ImageCache::load_scaled`] on web).
#[cfg_attr(not(test), allow(dead_code))]
pub(super) fn land_scaled(url: &str, fetched: Fetched, px: u32, max_raster_px: Option<u32>) -> Result<Decoded, ImageError> {
    #[cfg(not(any(feature = "svg", target_arch = "wasm32")))]
    let _ = px;
    match fetched {
        Fetched::Rgba(w, h, bytes) => maybe_downsample_rgba(w, h, bytes, max_raster_px)
            .and_then(|(w, h, bytes)| mip_chain(w, h, &bytes)),
        #[cfg(any(feature = "svg", target_arch = "wasm32"))]
        Fetched::Svg(bytes) => svg_rgba_with_size(&bytes, px)
            .and_then(|(w, h, intrinsic, bytes)| mip_chain_with_intrinsic(w, h, &bytes, Some(intrinsic))),
    }
    .map_err(|e| ImageError(format!("{url}: {e}")))
}

/// [`land_scaled`] on the browser's main thread, where frames draw too: the mips are built a
/// slice at a time with a task between slices, so no slice holds a frame or input up for long.
#[cfg(target_arch = "wasm32")]
pub(super) async fn land_in_slices(
    url: &str,
    fetched: Fetched,
    px: u32,
    max_raster_px: Option<u32>,
    keep_going: impl Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    /// About a few milliseconds of mip work on a phone.
    const SLICE: usize = 1 << 15;
    if !keep_going() {
        return None;
    }
    let named = |e: ImageError| ImageError(format!("{url}: {e}"));
    let (w, h, intrinsic, bytes) = match fetched {
        Fetched::Rgba(w, h, bytes) => {
            let (w, h, bytes) = match maybe_downsample_rgba(w, h, bytes, max_raster_px) {
                Ok(v) => v,
                Err(e) => return Some(Err(named(e))),
            };
            (w, h, None, bytes)
        }
        Fetched::Svg(bytes) => {
            let (w, h, intrinsic, bytes) = match svg_rgba_with_size(&bytes, px) {
                Ok(v) => v,
                Err(e) => return Some(Err(named(e))),
            };
            (w, h, Some(intrinsic), bytes)
        }
    };
    if !keep_going() {
        return None;
    }
    let mut steps = match super::mips::MipSteps::new(w, h, &bytes) {
        Ok(steps) => steps,
        Err(e) => return Some(Err(named(e))),
    };
    while !steps.step(SLICE) {
        wasm_bindgen_futures::JsFuture::from(next_task()).await.ok();
        if !keep_going() {
            return None;
        }
    }
    let mut decoded = steps.finish();
    decoded.intrinsic = intrinsic;
    Some(Ok(decoded))
}

/// Builds linear-light mips for straight-alpha `bytes` in main-thread slices, stopping early and
/// returning `None` if `keep_going` becomes false between slices.
#[cfg(target_arch = "wasm32")]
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
        wasm_bindgen_futures::JsFuture::from(next_task()).await.ok();
        if !keep_going() {
            return None;
        }
    }
    Some(Ok(steps.finish()))
}

/// Fetch and decode `url` in the browser, checking declared dimensions before the browser
/// allocates a raster and resolving in a task of its own so each image's mips are a separate
/// piece of main-thread work.
#[cfg(target_arch = "wasm32")]
pub(super) async fn fetch(url: &str) -> Result<Fetched, ImageError> {
    use wasm_bindgen::JsCast;
    let reply: js_sys::Array = js_await(url, fetch_bytes(url)).await?.unchecked_into();
    let is_svg = reply.get(0).as_bool().unwrap_or(false);
    let mime = reply.get(1).as_string().unwrap_or_default();
    let bytes = reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec();
    if is_svg {
        wasm_bindgen_futures::JsFuture::from(next_task()).await.ok();
        return Ok(Fetched::Svg(bytes));
    }
    header::check(&bytes).map_err(|e| ImageError(format!("{url}: {e}")))?;
    browser_reply(url, decode_image(&bytes, &mime, MAX_SIDE)).await
}

/// Encoded image bytes decoded by the browser's own codecs, off the main thread, so a web build
/// carries no JPEG decoder of its own. Declared and returned dimensions are checked against
/// `limits` before and after `createImageBitmap`.
#[cfg(target_arch = "wasm32")]
pub(super) async fn decode_in_browser_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<Fetched, ImageError> {
    header::check_with_limits(bytes, limits).map_err(|e| ImageError(format!("image: {e}")))?;
    let fetched = browser_reply("image", decode_image(bytes, "", limits.max_side())).await?;
    if let Fetched::Rgba(w, h, _) = &fetched && !limits.fits(*w, *h, 4) {
        return Err(ImageError("image: exceeds pixel budget".into()));
    }
    Ok(fetched)
}

#[cfg(target_arch = "wasm32")]
async fn js_await(url: &str, promise: js_sys::Promise) -> Result<wasm_bindgen::JsValue, ImageError> {
    use wasm_bindgen::JsCast;
    wasm_bindgen_futures::JsFuture::from(promise).await.map_err(|e| {
        let why = e.dyn_ref::<js_sys::Error>().map_or_else(|| format!("{e:?}"), |e| String::from(e.message()));
        ImageError(format!("{url}: {why}"))
    })
}

#[cfg(target_arch = "wasm32")]
async fn browser_reply(url: &str, promise: js_sys::Promise) -> Result<Fetched, ImageError> {
    use wasm_bindgen::JsCast;
    let reply: js_sys::Array = js_await(url, promise).await?.unchecked_into();
    let side = |i| reply.get(i).as_f64().unwrap_or(0.0) as u32;
    let bytes = reply.get(2).unchecked_into::<js_sys::Uint8Array>().to_vec();
    Ok(Fetched::Rgba(side(0), side(1), bytes))
}

/// The file a native `url` names: a path with no scheme, or a `file:` URL.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
pub(super) fn file_path(url: &str) -> Result<std::path::PathBuf, ImageError> {
    let scheme = url.split_once(':').map(|(s, _)| s)
        // A one-letter "scheme" is a Windows drive.
        .filter(|s| s.len() > 1 && s.starts_with(|c: char| c.is_ascii_alphabetic())
            && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '-' | '.')));
    let Some(scheme) = scheme else { return Ok(url.into()) };
    let unsupported = || ImageError(format!("{url}: only web fetches URLs; on native fetch the bytes and call ImageCache::load"));
    if !scheme.eq_ignore_ascii_case("file") { return Err(unsupported()); }
    let rest = &url[scheme.len() + 1..];
    let path = match rest.strip_prefix("//") {
        Some(rest) => rest.strip_prefix("localhost").unwrap_or(rest),
        None => rest,
    };
    if !path.starts_with('/') { return Err(unsupported()); }
    let path = percent_decode(path).ok_or_else(|| ImageError(format!("{url}: not a valid file URL")))?;
    // `file:///C:/x` names `C:/x` on Windows.
    #[cfg(windows)]
    let path = match path.as_bytes() { [b'/', d, b':', ..] if d.is_ascii_alphabetic() => path[1..].to_owned(), _ => path };
    Ok(path.into())
}

/// The bytes of the font file a native `url` names (`App::font_url`).
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)]
pub fn font_file(url: &str) -> Result<Vec<u8>, ImageError> {
    let path = file_path(url)?;
    super::read_regular_file(&path)
}

fn percent_decode(s: &str) -> Option<String> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        if b != b'%' { out.push(b); continue; }
        let digit = |b: Option<u8>| (b? as char).to_digit(16);
        out.push((digit(bytes.next())? * 16 + digit(bytes.next())?) as u8);
    }
    String::from_utf8(out).ok()
}

#[cfg(test)]
#[path = "from_url_tests.rs"]
mod tests;
