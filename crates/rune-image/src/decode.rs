//! Decoders: the process's decoder queue, the raster/SVG/AVIF decode paths, and the header and
//! file reads an untrusted image goes through first.

use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::{Mutex, Weak};

use crate::animated;
use crate::avif;
use crate::heif;
use crate::jxl;
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::icc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::image::{Image, Input};
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
use crate::mips;
use crate::mips::{downsample_rgba_to_with_max_source, mip_chain_with_options};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::pixels;
use crate::svg::svg_rgba_with_size_and_limits;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::DecodeFailure;
use crate::{ColorGamut, Decoded, ImageError, ImageLimits, State, MAX_SIDE};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::MAX_ALLOC;
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
use crate::from_url;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct Ktx2LevelRegister {
    pub(crate) cache: Weak<Mutex<crate::cache::CacheEntries>>,
    pub(crate) path: std::path::PathBuf,
    pub(crate) limits: Option<ImageLimits>,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) enum JobTarget {
    Image(Weak<State>),
    Pixels { target: pixels::WeakPixels, ticket: u64 },
    Reload(Arc<crate::GpuOnlyImage>),
}
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct Job {
    pub(crate) target: JobTarget,
    pub(crate) input: Input,
    pub(crate) waker: rune_core::Waker,
    pub(crate) ktx2_register: Option<Ktx2LevelRegister>,
}
/// Decoder threads for the process, at most one per core.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const DECODERS: usize = 4;
/// Straight RGBA images up to this many pixels (64 x 64) finish on the calling thread.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) const INLINE_RGBA_PIXELS: u64 = 64 * 64;

/// The images waiting to decode, shared by every cache, and how many decoders are draining them.
/// A decoder is a task on Rune's shared threads (`task::spawn`) that decodes until none is left:
/// a session opening on several screenshots decodes them side by side, and with nothing to
/// decode no thread stays for it (each kept decoder thread held its stack and its allocator
/// pages for the process's life). Task threads reserve the stack `MAX_SVG_DEPTH` needs
/// (`rune_core::task`'s `STACK`).
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
enum DecodeWork {
    Job(Job),
    PublishTail(Weak<State>),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static DECODING: Mutex<(std::collections::VecDeque<DecodeWork>, usize)> =
    Mutex::new((std::collections::VecDeque::new(), 0));

/// Queues `job`, and starts a decoder for it while fewer than one per core (at most
/// [`DECODERS`]) run. False when no decoder runs and none could start.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn decode_later(job: Job) -> bool {
    enqueue_work(DecodeWork::Job(job))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn publish_tail_later(state: Weak<State>) -> bool {
    enqueue_work(DecodeWork::PublishTail(state))
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn enqueue_work(work: DecodeWork) -> bool {
    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
    d.0.push_back(work);
    let most = DECODERS.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
    if d.1 >= most {
        return true;
    }
    d.1 += 1;
    drop(d);
    let err = match rune_core::task::spawn("rune-images", decode_jobs) {
        Ok(()) => return true,
        Err(err) => err,
    };
    let has_worker = {
        let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
        d.1 -= 1;
        if d.1 > 0 {
            true
        } else {
            d.0.pop_back();
            false
        }
    };
    let severity = if has_worker {
        rune_core::diagnostic::DiagnosticSeverity::Degraded
    } else {
        rune_core::diagnostic::DiagnosticSeverity::Error
    };
    rune_core::diagnostic::emit(
        rune_core::diagnostic::DiagnosticSubsystem::Image,
        severity,
        rune_core::diagnostic::DiagnosticCode::ImageWorkerUnavailable,
        None,
        format!("image decode worker could not start: {err}"),
    );
    has_worker
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn decode_jobs() {
    struct DecodeGuard {
        active: bool,
    }
    impl Drop for DecodeGuard {
        fn drop(&mut self) {
            if !self.active {
                return;
            }
            let respawn = {
                let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
                if d.0.is_empty() {
                    d.1 -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn
                && let Err(err) = rune_core::task::spawn("rune-images", decode_jobs)
            {
                {
                    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
                    d.1 -= 1;
                }
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Image,
                    rune_core::diagnostic::DiagnosticSeverity::Error,
                    rune_core::diagnostic::DiagnosticCode::ImageWorkerUnavailable,
                    None,
                    format!("image decode worker could not respawn: {err}"),
                );
            }
        }
    }
    let mut guard = DecodeGuard { active: true };
    loop {
        let work = {
            let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
            let Some(work) = d.0.pop_front() else {
                d.1 -= 1;
                guard.active = false;
                return;
            };
            work
        };
        let job = match work {
            DecodeWork::PublishTail(weak) => {
                if let Some(state) = weak.upgrade() {
                    crate::gpu_upload::run_publish_tail_job(state);
                }
                continue;
            }
            DecodeWork::Job(job) => job,
        };
        match job.target {
            JobTarget::Image(state) => {
                if !wanted(&state) {
                    continue;
                }
                let alive = || wanted(&state);
                let ktx2_reg = job.ktx2_register;
                let state_ref = &state;
                let on_ktx2 = |header: crate::ktx2::Ktx2FileHeader, start_level: usize| {
                    if let Some(reg) = &ktx2_reg
                        && let Some(cache) = reg.cache.upgrade()
                        && let Some(my_state) = state_ref.upgrade()
                    {
                        let mut entries = cache.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(canonical) = entries.claim_or_follow_ktx2_level(
                            &reg.path,
                            reg.limits,
                            header,
                            start_level,
                            &my_state,
                        ) {
                            return crate::ktx2::Ktx2PreBodyDecision::Follow(canonical);
                        }
                    }
                    crate::ktx2::Ktx2PreBodyDecision::DecodeBody
                };
                let Some(outcome) = job.input.decode_caught_with_ktx2_hook(&alive, &on_ktx2) else {
                    continue;
                };
                let Some(state) = state.upgrade() else {
                    continue;
                };
                match outcome {
                    crate::image::DecodeOutcome::Decoded(decoded) => {
                        if Image::new(state).finish_from_worker(decoded) {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.waker)())).ok();
                        }
                    }
                    crate::image::DecodeOutcome::Followed(canonical) => {
                        enum AttachState { Decoding, AwaitingTail, Done }
                        let attach = {
                            let mut followers = canonical.followers.lock().unwrap_or_else(|e| e.into_inner());
                            match &mut *followers {
                                crate::Followers::Decoding(list) => {
                                    state.set_following(Some(Arc::clone(&canonical)));
                                    list.push((Arc::downgrade(&state), job.waker.clone()));
                                    AttachState::Decoding
                                }
                                crate::Followers::AwaitingTail(list) => {
                                    state.set_following(Some(Arc::clone(&canonical)));
                                    list.push((Arc::downgrade(&state), job.waker.clone()));
                                    AttachState::AwaitingTail
                                }
                                crate::Followers::Done => AttachState::Done,
                            }
                        };
                        match attach {
                            AttachState::Decoding => {}
                            AttachState::AwaitingTail => {
                                Image::new(state).populate_decoded_from_canonical(&canonical);
                            }
                            AttachState::Done => {
                                if Image::new(state).finish_from_canonical(&canonical) {
                                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.waker)())).ok();
                                }
                            }
                        }
                    }
                }
            }
            JobTarget::Pixels { target, ticket } => {
                let alive = || target.is_current(ticket);
                if !alive() {
                    continue;
                }
                match job.input.decode_caught(&alive) {
                    Some(Ok(decoded)) => {
                        if target.store_mips_if_current(ticket, Arc::new(decoded)) {
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.waker)())).ok();
                        }
                    }
                    Some(Err(err)) => {
                        rune_core::diagnostic::emit(
                            rune_core::diagnostic::DiagnosticSubsystem::Image,
                            rune_core::diagnostic::DiagnosticSeverity::Error,
                            rune_core::diagnostic::DiagnosticCode::ImagePixelUpdateDropped,
                            None,
                            format!("pixel update failed and was dropped: {}", err.error),
                        );
                    }
                    None => {}
                }
            }
            JobTarget::Reload(handle) => {
                let guard = crate::gpu_only::ReloadGuard::new(Arc::clone(&handle));
                let alive = || handle.is_wanted();
                if !alive() {
                    continue;
                }
                let Some(Ok(decoded)) = job.input.decode_caught(&alive) else {
                    continue;
                };
                if decoded.motion.is_none() && decoded.is_non_empty() {
                    guard.finish(Arc::new(decoded));
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (job.waker)())).ok();
                }
            }
        }
    }
}

/// Encoded bytes a web build hands to the browser's codecs. With the default `png` feature,
/// PNG and ICNS decode in Rust (for exact alpha, APNG and ICC); without `png` on `wasm32`,
/// raster formats (including PNG and ICNS's embedded PNG) decode in the browser. Without `svg`
/// on browser `wasm32`, SVG and SVGZ bytes also route to native browser `<img>` + Canvas 2D
/// rasterization.
#[cfg_attr(not(any(test, all(target_arch = "wasm32", target_os = "unknown"))), allow(dead_code))]
pub(crate) fn browser_decodes(bytes: &[u8]) -> bool {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    { !bytes.starts_with(b"\x89PNG\r\n\x1a\n") && !bytes.starts_with(b"icns") && !is_svg(bytes) && !crate::ktx2::is_ktx2(bytes) }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "png", feature = "svg"))]
    { !bytes.starts_with(b"\x89PNG\r\n\x1a\n") && !bytes.starts_with(b"icns") && !is_svg(bytes) && !crate::ktx2::is_ktx2(bytes) }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png"), feature = "svg"))]
    { !is_svg(bytes) && !crate::ktx2::is_ktx2(bytes) }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", feature = "png", not(feature = "svg")))]
    { !bytes.starts_with(b"\x89PNG\r\n\x1a\n") && !bytes.starts_with(b"icns") && !crate::ktx2::is_ktx2(bytes) }
    #[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png"), not(feature = "svg")))]
    { !crate::ktx2::is_ktx2(bytes) }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) async fn decode_encoded_in_browser(
    bytes: &[u8],
    limits: ImageLimits,
    max_raster_px: Option<u32>,
    allow_animation: bool,
    keep_going: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    #[cfg(not(feature = "svg"))]
    if is_svg(bytes) {
        return from_url::decode_svg_in_browser(
            "image",
            bytes,
            max_raster_px.unwrap_or(0),
            limits,
            keep_going,
        )
        .await;
    }
    let bytes = if bytes.starts_with(b"icns") {
        match icns_png_with_limits(bytes, limits) {
            Ok(b) => b,
            Err(e) => return Some(Err(e)),
        }
    } else {
        bytes
    };
    from_url::decode_and_land_in_browser("image", bytes, "", limits, max_raster_px, allow_animation, keep_going).await
}

/// Whether anything still holds the image (a handle or its drawn `Pixels`).
pub(crate) fn wanted(state: &std::sync::Weak<State>) -> bool { state.strong_count() > 0 }

fn px_capped(size_pt: f32, scale: f32, max: f32) -> u32 {
    let px = (size_pt * scale).ceil();
    if px.is_finite() { px.clamp(1.0, max) as u32 } else { 1 }
}

pub(crate) fn icon_pixels(size_pt: f32, scale: f32) -> u32 {
    px_capped(size_pt, scale, 1024.0)
}

pub(crate) fn scaled_pixels(size_pt: f32, scale: f32) -> u32 {
    px_capped(size_pt, scale, MAX_SIDE as f32)
}

#[cfg_attr(all(target_arch = "wasm32", target_os = "unknown"), allow(dead_code))]
pub(crate) fn has_svg_extension(path: &std::path::Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("svg") || e.eq_ignore_ascii_case("svgz"))
}

/// Gzip (SVGZ), or markup after an optional BOM and whitespace. No raster format starts with `<`.
pub(crate) fn is_svg(bytes: &[u8]) -> bool {
    if bytes.starts_with(&[0x1f, 0x8b]) { return true; }
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    bytes.iter().find(|b| !b.is_ascii_whitespace()) == Some(&b'<')
}

/// Reads a regular file up to [`MAX_ALLOC`] bytes, refusing directories, FIFOs, sockets and
/// device files before and after opening so a special file cannot block or exhaust memory.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn read_regular_file(path: &std::path::Path) -> Result<Vec<u8>, ImageError> {
    read_regular_file_checked(path).map_err(|f| f.error)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn read_regular_file_checked(path: &std::path::Path) -> Result<Vec<u8>, DecodeFailure> {
    read_regular_file_checked_max(path, MAX_ALLOC)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn read_regular_file_checked_max(path: &std::path::Path, max_bytes: u64) -> Result<Vec<u8>, DecodeFailure> {
    use std::io::Read;
    #[cfg(any(test, feature = "test-hooks"))]
    crate::ktx2::note_fs_op_on_current_thread();
    let err = |e: std::io::Error| {
        let msg = format!("{}: {e}", path.display());
        if e.kind() == std::io::ErrorKind::NotFound { DecodeFailure::not_found(msg) } else { DecodeFailure::from(ImageError(msg)) }
    };
    let meta = std::fs::metadata(path).map_err(err)?;
    if !meta.is_file() { return Err(DecodeFailure::from(ImageError(format!("{}: not a regular file", path.display())))); }
    if meta.len() > max_bytes { return Err(DecodeFailure::from(ImageError(format!("{}: file is too large", path.display())))); }
    let file = std::fs::File::open(path).map_err(err)?;
    let handle_meta = file.metadata().map_err(err)?;
    if !handle_meta.is_file() { return Err(DecodeFailure::from(ImageError(format!("{}: not a regular file", path.display())))); }
    let cap = handle_meta.len().min(max_bytes) as usize;
    let mut out = Vec::with_capacity(cap.min(64 * 1024));
    file.take(max_bytes.saturating_add(1)).read_to_end(&mut out).map_err(err)?;
    if out.len() as u64 > max_bytes { return Err(DecodeFailure::from(ImageError(format!("{}: file is too large", path.display())))); }
    Ok(out)
}

pub(crate) fn hash_limits(hash: &mut blake3::Hasher, limits: ImageLimits) {
    hash.update(&limits.max_side().to_le_bytes());
    hash.update(&limits.max_pixels().to_le_bytes());
    hash.update(&limits.max_alloc().to_le_bytes());
    hash.update(&limits.max_source_side().to_le_bytes());
    hash.update(&limits.max_source_pixels().to_le_bytes());
    hash.update(&limits.max_source_alloc().to_le_bytes());
    match limits.stream_animations_over() {
        None => { hash.update(&[0]); }
        Some(bytes) => {
            hash.update(&[1]);
            hash.update(&bytes.to_le_bytes());
        }
    }
    hash.update(&[
        u8::from(limits.first_frame_only()),
        u8::from(limits.mips()),
        u8::from(limits.gpu_only()),
    ]);
}

#[cfg(test)]
pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded, ImageError> {
    decode_with_limits_alive(Arc::from(bytes), ImageLimits::new(), &|| true).expect("always alive")
}

#[cfg(test)]
pub(crate) fn decode_scaled(bytes: &[u8], max_px: u32) -> Result<Decoded, ImageError> {
    decode_scaled_with_limits_alive(Arc::from(bytes), max_px, ImageLimits::new(), &|| true).expect("always alive")
}

pub(crate) fn decode_with_limits_alive(
    bytes: Arc<[u8]>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    decode_alive(bytes, None, limits, alive)
}

pub(crate) fn decode_scaled_with_limits_alive(
    bytes: Arc<[u8]>,
    max_px: u32,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    decode_alive(bytes, Some(max_px), limits, alive)
}

fn decode_alive(
    bytes: Arc<[u8]>,
    max_px: Option<u32>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    if crate::ktx2::is_ktx2(&bytes) {
        return crate::ktx2::decode_bytes_with_limits(&bytes, max_px, limits, alive);
    }
    if is_svg(&bytes) {
        let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, max_px.unwrap_or(0), limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        return Some(mip_chain_with_options(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips()));
    }
    let (w, h, rgba, gamut) = if avif::is_avif(&bytes) {
        let avif_limits = if max_px.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba) = match avif::rgba_with_limits(&bytes, avif_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        if let Some(max_px) = max_px {
            let (nw, nh) = crate::mips::scaled_dimensions(w, h, max_px);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            match downsample_rgba_to_with_max_source(w, h, rgba, nw, nh, limits.max_source_side()) {
                Ok((rw, rh, rgba)) => (rw, rh, rgba, ColorGamut::Srgb),
                Err(e) => return Some(Err(e)),
            }
        } else {
            return Some(mip_chain_with_options(w, h, &rgba, None, ColorGamut::Srgb, limits.mips()));
        }
    } else if jxl::is_jxl(&bytes) {
        let jxl_limits = if max_px.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba) = match jxl::rgba_with_limits(&bytes, jxl_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        if let Some(max_px) = max_px {
            let (nw, nh) = crate::mips::scaled_dimensions(w, h, max_px);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            match downsample_rgba_to_with_max_source(w, h, rgba, nw, nh, limits.max_source_side()) {
                Ok((rw, rh, rgba)) => (rw, rh, rgba, ColorGamut::Srgb),
                Err(e) => return Some(Err(e)),
            }
        } else {
            return Some(mip_chain_with_options(w, h, &rgba, None, ColorGamut::Srgb, limits.mips()));
        }
    } else if heif::is_heif(&bytes) {
        let heif_limits = if max_px.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba, gamut) = match heif::rgba_with_limits(&bytes, heif_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e.into())),
        };
        if !alive() { return None; }
        if let Some(max_px) = max_px {
            let (nw, nh) = crate::mips::scaled_dimensions(w, h, max_px);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            match downsample_rgba_to_with_max_source(w, h, rgba, nw, nh, limits.max_source_side()) {
                Ok((rw, rh, rgba)) => (rw, rh, rgba, gamut),
                Err(e) => return Some(Err(e)),
            }
        } else {
            return Some(mip_chain_with_options(w, h, &rgba, None, gamut, limits.mips()));
        }
    } else {
        let bytes: Arc<[u8]> = if bytes.starts_with(b"icns") {
            let icns_limits = if max_px.is_some() { limits.for_source_decode() } else { limits };
            match icns_png_with_limits(&bytes, icns_limits) {
                Ok(b) => Arc::from(b),
                Err(e) => return Some(Err(e)),
            }
        } else {
            bytes
        };
        if limits.first_frame_only() || max_px.is_none() || limits.stream_animations_over().is_some() {
            match animated::decode_with_limits(&bytes, max_px, limits, alive) {
                animated::AnimatedDecode::Done(res) => return Some(res),
                animated::AnimatedDecode::Cancelled => return None,
                animated::AnimatedDecode::NotAnimated => {}
            }
        }
        if !alive() { return None; }
        match decode_still_raster_with_limits(&bytes, limits, max_px, alive) {
            Some(Ok(v)) => v,
            Some(Err(e)) => return Some(Err(e)),
            None => return None,
        }
    };
    if !alive() { return None; }
    Some(mip_chain_with_options(w, h, &rgba, None, gamut, limits.mips()))
}

pub(crate) type DecodedRgba = (u32, u32, Vec<u8>, ColorGamut);

/// The pixel-budget refusal the still decode paths share, outlined off them.
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
fn decode_still_raster_with_limits(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
    alive: &dyn Fn() -> bool,
) -> Option<Result<DecodedRgba, ImageError>> {
    if let Some(max_px) = max_px {
        if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            match crate::scaled::decode_png_scaled(bytes, budget, max_px, alive) {
                crate::scaled::ScaledDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ScaledDecodeOutcome::Cancelled => return None,
                crate::scaled::ScaledDecodeOutcome::Fallback => {}
            }
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if bytes.starts_with(&[0xff, 0xd8]) {
            match crate::scaled::decode_jpeg_scaled(bytes, budget, max_px) {
                crate::scaled::ScaledDecodeOutcome::Decoded(res) => return Some(res),
                crate::scaled::ScaledDecodeOutcome::Cancelled => return None,
                crate::scaled::ScaledDecodeOutcome::Fallback => {}
            }
        }
    }
    if !alive() {
        return None;
    }
    Some(decode_still_raster_image_crate(bytes, budget, max_px))
}

#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
pub(crate) fn decode_still_raster_image_crate(
    bytes: &[u8],
    budget: ImageLimits,
    max_px: Option<u32>,
) -> Result<DecodedRgba, ImageError> {
    if crate::exr::is_exr(bytes) {
        #[cfg(not(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown")))))]
        return Err(ImageError("OpenEXR images need rune's `exr` feature".into()));
        #[cfg(all(feature = "exr", not(all(target_arch = "wasm32", target_os = "unknown"))))]
        {
            let exr_budget = if max_px.is_some() { budget.for_source_decode() } else { budget };
            let (_w, _h) = crate::exr::dimensions_with_limits(bytes, exr_budget)?;
        }
    }
    use image::ImageDecoder;
    let error = |e: image::ImageError| ImageError(e.to_string());
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format().map_err(|e| ImageError(e.to_string()))?;
    let source_side = if max_px.is_some() { budget.max_source_side() } else { budget.max_side() };
    let source_alloc = if max_px.is_some() { budget.max_source_alloc() } else { budget.max_alloc() };
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(source_side);
    limits.max_image_height = Some(source_side);
    limits.max_alloc = Some(source_alloc);
    reader.limits(limits.clone());
    // `ImageReader::decode`, keeping the decoder to read its EXIF orientation (a phone's JPEG
    // stores its pixels as the sensor saw them and says how to turn them upright).
    let mut decoder = reader.into_decoder().map_err(error)?;
    let (dw, dh) = decoder.dimensions();
    let total_bytes = decoder.total_bytes();
    if let Some(max_px) = max_px {
        if !budget.source_fits_dimensions(dw, dh) {
            return Err(over_budget());
        }
        let (tw, th) = mips::scaled_dimensions(dw, dh, max_px);
        if !budget.fits(tw, th, 4) {
            return Err(over_budget());
        }
        let is_rgb8_downscale = decoder.color_type() == image::ColorType::Rgb8 && (tw, th) != (dw, dh);
        let bpp = if is_rgb8_downscale { 3 } else { 4 };
        if !budget.source_fits_alloc(dw, dh, bpp) || total_bytes > source_alloc {
            return Err(over_budget());
        }
    } else if !budget.fits(dw, dh, 4) || total_bytes > source_alloc {
        return Err(over_budget());
    }
    limits.reserve(total_bytes).map_err(error)?;
    decoder.set_limits(limits).map_err(error)?;
    let mut orientation = decoder.orientation().unwrap_or(image::metadata::Orientation::NoTransforms);
    if orientation == image::metadata::Orientation::NoTransforms && bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        orientation = crate::scaled::png_exif_orientation(bytes);
    }
    let icc = decoder.icc_profile().ok().flatten();
    let cicp = icc::png_cicp_gamut(bytes);
    let image = image::DynamicImage::from_decoder(decoder).map_err(error)?;
    let (w, h) = (image.width(), image.height());
    let (tw, th) = max_px.map_or((w, h), |max_px| mips::scaled_dimensions(w, h, max_px));
    if (tw, th) != (w, h) {
        // Downsample in sensor coordinates before applying EXIF orientation so rotating a large
        // source operates on the small output buffer rather than duplicating a full-size frame.
        let (sw, sh, rgba, gamut) = match image {
            // Skip the full-size RGBA8 intermediate for opaque RGB8 images that are downscaling:
            // classify/convert ICC in place on the 3-byte RGB8 buffer and resample directly to RGBA8.
            image::DynamicImage::ImageRgb8(rgb) => {
                let mut raw = rgb.into_raw();
                let gamut = icc::apply_rgb(icc.as_deref(), cicp, &mut raw);
                let (sw, sh, rgba) = mips::downsample_rgb_to_rgba_with_max_source(w, h, &raw, tw, th, source_side)?;
                (sw, sh, rgba, gamut)
            }
            image::DynamicImage::ImageRgb32F(rgb) => {
                let (sw, sh, rgba) = crate::exr::downsample_linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw(), tw, th)?;
                (sw, sh, rgba, ColorGamut::Srgb)
            }
            image::DynamicImage::ImageRgba32F(rgba) => {
                let (sw, sh, rgba) = crate::exr::downsample_linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw(), tw, th)?;
                (sw, sh, rgba, ColorGamut::Srgb)
            }
            other => {
                let mut raw = other.into_rgba8().into_raw();
                let gamut = icc::apply_rgba(icc.as_deref(), cicp, &mut raw);
                let (sw, sh, rgba) = mips::downsample_rgba_to_with_max_source(w, h, raw, tw, th, source_side)?;
                (sw, sh, rgba, gamut)
            }
        };
        let (ow, oh, rgba) = crate::scaled::apply_orientation_rgba(sw, sh, rgba, orientation)?;
        if !budget.fits(ow, oh, 4) {
            return Err(over_budget());
        }
        Ok((ow, oh, rgba, gamut))
    } else {
        let mut image = image;
        image.apply_orientation(orientation);
        let (w, h) = (image.width(), image.height());
        if !budget.fits(w, h, 4) {
            return Err(over_budget());
        }
        let (raw, gamut) = match image {
            image::DynamicImage::ImageRgb32F(rgb) => (
                crate::exr::linear_rgb32f_to_srgb_rgba(w, h, rgb.as_raw())?,
                ColorGamut::Srgb,
            ),
            image::DynamicImage::ImageRgba32F(rgba) => (
                crate::exr::linear_rgba32f_to_srgb_rgba(w, h, rgba.as_raw())?,
                ColorGamut::Srgb,
            ),
            other => {
                let mut raw = other.into_rgba8().into_raw();
                let gamut = icc::apply_rgba(icc.as_deref(), cicp, &mut raw);
                (raw, gamut)
            }
        };
        let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
        if expected != Some(raw.len()) {
            return Err(ImageError("RGBA image dimensions or byte length are invalid".into()));
        }
        Ok((w, h, raw, gamut))
    }
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown", not(feature = "png")))]
fn decode_still_raster_with_limits(
    _bytes: &[u8],
    _budget: ImageLimits,
    _max_px: Option<u32>,
    _alive: &dyn Fn() -> bool,
) -> Option<Result<DecodedRgba, ImageError>> {
    Some(Err(ImageError("Rust raster decoding is disabled on wasm32 without the `png` feature".into())))
}

/// A PNG decoded to 8-bit RGBA by the PNG decoder alone. `image::load_from_memory_with_format`
/// dispatches on the format at run time, which links every codec the crate is built with (JPEG,
/// WebP, GIF, BMP, ICO) into an app that only ever reads PNGs from the clipboard or a cursor.
/// The same decoder and limits as that call's PNG arm, with embedded RGB ICC profiles converted
/// to sRGB.
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[doc(hidden)]
pub fn png_rgba8(bytes: &[u8]) -> image::ImageResult<image::RgbaImage> {
    use image::ImageDecoder;
    let mut decoder = image::codecs::png::PngDecoder::with_limits(std::io::Cursor::new(bytes), image::Limits::default())?;
    let icc = decoder.icc_profile().ok().flatten();
    let cicp = icc::png_cicp_gamut(bytes);
    let mut rgba = image::DynamicImage::from_decoder(decoder)?.into_rgba8();
    match cicp {
        Some(ColorGamut::DisplayP3) => mips::convert_straight_p3_to_srgb(&mut rgba),
        Some(ColorGamut::Bt2020) => mips::convert_straight_bt2020_to_srgb(&mut rgba),
        Some(ColorGamut::Srgb) => {}
        None => icc::convert_rgba_to_srgb(icc.as_deref(), &mut rgba),
    }
    Ok(rgba)
}

/// Decodes PNG bytes into straight-alpha sRGB RGBA8 `(width, height, bytes)` without exposing
/// `image::RgbaImage` to downstream crates (used by `rune-text` for `sbix`/`CBDT` emoji strikes).
#[cfg(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"))]
#[doc(hidden)]
pub fn png_rgba_bytes(bytes: &[u8]) -> Option<(u32, u32, Vec<u8>)> {
    let img = png_rgba8(bytes).ok()?;
    Some((img.width(), img.height(), img.into_raw()))
}

pub(crate) fn icns_png_with_limits(bytes: &[u8], limits: ImageLimits) -> Result<&[u8], ImageError> {
    let invalid = || ImageError("invalid ICNS container or no supported PNG representation".into());
    let len = u32::from_be_bytes(bytes.get(4..8).ok_or_else(invalid)?.try_into().unwrap()) as usize;
    if len != bytes.len() { return Err(invalid()); }
    let mut pos = 8;
    let mut best = None;
    let mut area = 0u64;
    while pos < len {
        let header = bytes.get(pos..pos + 8).ok_or_else(invalid)?;
        let size = u32::from_be_bytes(header[4..8].try_into().unwrap()) as usize;
        if size < 8 { return Err(invalid()); }
        let end = pos.checked_add(size).filter(|end| *end <= len).ok_or_else(invalid)?;
        let chunk = &bytes[pos + 8..end];
        if chunk.starts_with(b"\x89PNG\r\n\x1a\n") && chunk.len() >= 24 {
            let w = u32::from_be_bytes(chunk[16..20].try_into().unwrap());
            let h = u32::from_be_bytes(chunk[20..24].try_into().unwrap());
            let candidate = u64::from(w) * u64::from(h);
            if limits.fits(w, h, 4) && candidate > area { best = Some(chunk); area = candidate; }
        }
        pos = end;
    }
    best.ok_or_else(invalid)
}

#[cfg(test)]
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod unwind_tests {
    use super::*;
    use crate::ImageCache;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn panicking_image_waker_does_not_leak_decoder_slots() {
        for i in 0..(DECODERS + 1) {
            let cache = ImageCache::new(Arc::new(|| panic!("image waker panic")));
            let mut id = [0u8; 32];
            id[0] = 0xE7;
            id[1] = i as u8;
            let img = cache.request(
                id,
                Input::Hook(Box::new(|| crate::mips::mip_chain(1, 1, &[10, 20, 30, 255]).map_err(DecodeFailure::from))),
            );
            let (wtx, wrx) = mpsc::channel();
            std::thread::spawn(move || {
                wtx.send(img.wait().map_err(|e| e.to_string())).ok();
            });
            assert_eq!(
                wrx.recv_timeout(Duration::from_secs(2)).expect("decoder slot leaked and hung wait()"),
                Ok([1, 1]),
            );
        }
        // Give the panicking waker calls after `finish` a moment to unwind on worker threads.
        std::thread::sleep(Duration::from_millis(20));

        let (tx, rx) = mpsc::channel();
        let cache = ImageCache::new(Arc::new(move || {
            tx.send(()).ok();
        }));
        let img = cache.request(
            [0xE8; 32],
            Input::Hook(Box::new(|| crate::mips::mip_chain(1, 1, &[40, 50, 60, 255]).map_err(DecodeFailure::from))),
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_ok(),
            "decoder slots leaked after panicking wakers"
        );
        assert_eq!(img.wait(), Ok([1, 1]));
    }
}
