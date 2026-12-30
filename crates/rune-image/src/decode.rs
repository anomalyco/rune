//! Decoders: the process's decoder queue, the raster/SVG/AVIF decode paths, and the header and
//! file reads an untrusted image goes through first.

use std::sync::{Arc, OnceLock};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::{Mutex, Weak};

use crate::animated;
use crate::avif;
use crate::header::{bmff, jxl_probe};
use crate::heif;
use crate::jxl;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
mod gif;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
pub(crate) mod jpeg;
pub(crate) mod orient;
#[cfg(feature = "png")]
mod png;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
mod queue;
mod raster;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
mod webp;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use queue::{
    DECODERS, DecodeQueue, DecodeWork, INLINE_RGBA_PIXELS, Job, JobTarget, Ktx2LevelRegister,
};
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "ico"))]
pub(crate) use png::decode_png_rgba;
#[cfg(feature = "png")]
pub(crate) use png::png_filter_overhead;
#[cfg(feature = "svg-raster")]
pub(crate) use raster::decode_svg_embedded_raster;
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
pub(crate) use raster::decode_still_raster;
#[cfg(any(
    feature = "png",
    all(
        not(all(target_arch = "wasm32", target_os = "unknown")),
        any(feature = "jpeg", feature = "gif", feature = "webp", feature = "bmp", feature = "ico", feature = "exr")
    )
))]
#[allow(unused_imports)]
pub(crate) use raster::decode_still_raster_alive;
#[allow(unused_imports)]
pub(crate) use raster::{StillRaster, oriented_intrinsic, swaps_axes};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) use raster::disabled_codec_error;
pub use raster::{RgbaImage, RgbaPixel};
#[cfg(feature = "png")]
pub use raster::{
    ColorSpaceConversion, PngDecodeOptions, png_rgba_bytes, png_rgba_bytes_srgb, png_rgba8,
    png_rgba8_with_limits, png_rgba8_with_options,
};

use crate::image::EncodedBytes;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::image::Image;
use crate::mips::{
    ResizeTarget, downsample_rgba_to_with_max_source_alive, mip_chain_from_owned_alive,
};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::DecodeFailure;
use crate::{ColorGamut, Decoded, ImageError, ImageLimits, State, MAX_SIDE};
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::MAX_ALLOC;
#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
use crate::from_url;

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static DECODING: Mutex<DecodeQueue> = Mutex::new(DecodeQueue::new());

#[cfg(all(test, not(all(target_arch = "wasm32", target_os = "unknown"))))]
#[allow(dead_code)]
pub(crate) fn reset_aging_if_empty_for_test() {
    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
    d.reset_aging_if_empty();
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct DecodeHooks {
    decode_later: fn(Job) -> bool,
    publish_tail_later: fn(Weak<State>) -> bool,
}

#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
struct DecodeHooks {
    reload_gpu_only: fn(Arc<crate::GpuOnlyImage>, crate::image::Input),
}

/// Lazy dispatch table for the native decode worker queue and `wasm32` `gpu_only` reload entry
/// point. Binaries that never construct an [`crate::ImageCache`], [`crate::GpuOnlyImage`], or
/// deferred GPU tail leave `DECODE_HOOKS` unset so LTO and linker GC dead-strip `decode_jobs`,
/// `DECODING`, and the reachable codec/header/KTX2/icon decode graph.
static DECODE_HOOKS: OnceLock<DecodeHooks> = OnceLock::new();

/// Registers [`DECODE_HOOKS`] once so `gpu_only` reloads and deferred GPU tail publication can
/// dispatch work without statically rooting the decode subsystem from `Pixels`, `ImageAtlas`, or
/// `gpu_upload`.
#[inline]
pub(crate) fn register_decode_hooks() {
    if DECODE_HOOKS.get().is_some() {
        return;
    }
    register_decode_hooks_cold();
}

#[cold]
#[inline(never)]
fn register_decode_hooks_cold() {
    #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
    DECODE_HOOKS
        .set(DecodeHooks {
            decode_later: decode_later_impl,
            publish_tail_later: publish_tail_later_impl,
        })
        .ok();
    #[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
    DECODE_HOOKS
        .set(DecodeHooks { reload_gpu_only: crate::gpu_only::run_reload_wasm })
        .ok();
}

/// Queues `job`, and starts a decoder for it while fewer than one per core (at most
/// [`DECODERS`]) run. False when [`DECODE_HOOKS`] is unregistered or no decoder runs and none
/// could start.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn decode_later(job: Job) -> bool {
    let Some(hooks) = DECODE_HOOKS.get() else {
        debug_assert!(false, "decode_later called without register_decode_hooks()");
        return false;
    };
    (hooks.decode_later)(job)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn decode_later_impl(job: Job) -> bool {
    enqueue_work(DecodeWork::Job(job))
}

/// Queues deferred GPU tail publication for `state`. False when [`DECODE_HOOKS`] is unregistered
/// or no decoder runs and none could start.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn publish_tail_later(state: Weak<State>) -> bool {
    let Some(hooks) = DECODE_HOOKS.get() else {
        debug_assert!(false, "publish_tail_later called without register_decode_hooks()");
        return false;
    };
    (hooks.publish_tail_later)(state)
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn publish_tail_later_impl(state: Weak<State>) -> bool {
    enqueue_work(DecodeWork::PublishTail(state))
}

/// Schedules an on-demand `wasm32` reload for a `with_gpu_only(true)` image through
/// [`DECODE_HOOKS`]. Returns `false` when [`DECODE_HOOKS`] is unregistered.
#[cfg(all(target_arch = "wasm32", target_os = "unknown"))]
pub(crate) fn reload_gpu_only_later(
    handle: Arc<crate::GpuOnlyImage>,
    input: crate::image::Input,
) -> bool {
    let Some(hooks) = DECODE_HOOKS.get() else {
        debug_assert!(false, "reload_gpu_only_later called without register_decode_hooks()");
        return false;
    };
    (hooks.reload_gpu_only)(handle, input);
    true
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) fn cached_parallelism_or(fallback: usize) -> usize {
    static PARALLELISM: OnceLock<usize> = OnceLock::new();
    match *PARALLELISM.get_or_init(|| std::thread::available_parallelism().map_or(0, |n| n.get())) { 0 => fallback, n => n }
}

/// Cached logical CPU count (at least `1`), queried once per process.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
#[inline]
pub(crate) fn cached_parallelism() -> usize { cached_parallelism_or(1) }

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn fail_close_batch(items: Vec<queue::QueuedWork>, msg: &str) {
    if items.is_empty() { return; }
    let mut wakes = Vec::with_capacity(items.len());
    for queued in items {
        match queued.work {
            DecodeWork::Job(job) => match job.target {
                JobTarget::Image(weak) => if let Some(state) = weak.upgrade() {
                    crate::image::fail_close_prepare(state, Some(job.waker), msg, &mut wakes);
                },
                JobTarget::Reload(handle) => handle.clear_reloading(),
                JobTarget::Pixels { .. } => {}
            },
            DecodeWork::PublishTail(weak) => if let Some(state) = weak.upgrade() {
                let waker = state.waker.clone();
                crate::image::fail_close_prepare(state, waker, msg, &mut wakes);
            },
        }
    }
    crate::image::fail_close_notify_all(wakes);
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
fn enqueue_work(work: DecodeWork) -> bool {
    let most = DECODERS.min(cached_parallelism());
    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
    d.push(work);
    if d.workers >= most { return true; }
    d.workers += 1;
    drop(d);
    let err = match rune_core::task::spawn("rune-images", decode_jobs) {
        Ok(()) => return true,
        Err(err) => err,
    };
    let (has_worker, dropped_work) = {
        let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
        d.workers -= 1;
        if d.workers > 0 { (true, Vec::new()) } else { (false, std::mem::take(&mut d.pending)) }
    };
    fail_close_batch(dropped_work, "image worker stopped");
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
                if d.pending.is_empty() {
                    d.workers -= 1;
                    false
                } else {
                    true
                }
            };
            if respawn
                && let Err(err) = rune_core::task::spawn("rune-images", decode_jobs)
            {
                let stranded = {
                    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
                    d.workers -= 1;
                    if d.workers == 0 { std::mem::take(&mut d.pending) } else { Vec::new() }
                };
                fail_close_batch(stranded, "image worker stopped");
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
    let mut dead = Vec::new();
    let mut retired = Vec::new();
    loop {
        let work = {
            let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
            let next = d.pop_next(&mut dead, &mut retired);
            if next.is_none() {
                d.workers -= 1;
                guard.active = false;
            }
            next
        };
        // Drop dead jobs and temporary strong `State` refs outside the `DECODING` lock.
        dead.clear();
        retired.clear();
        let Some(work) = work else {
            return;
        };
        let job = match work {
            DecodeWork::PublishTail(weak) => {
                if let Some(state) = weak.upgrade() {
                    let guard = crate::image::FailCloseGuard::new(weak, None, "image tail publication panicked");
                    crate::gpu_upload::run_publish_tail_job(state);
                    guard.disarm();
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
                let Some(outcome) = job.input.decode_caught_with_ktx2_hook(&job.svg_fonts, &alive, &on_ktx2) else {
                    continue;
                };
                let Some(state) = state.upgrade() else {
                    continue;
                };
                match outcome {
                    crate::image::DecodeOutcome::Decoded(decoded) => {
                        Image::new(state).finish_from_worker(decoded, &job.waker);
                    }
                    crate::image::DecodeOutcome::Followed(canonical) => {
                        enum AttachState { Decoding, AwaitingTail, Done }
                        let guard = crate::image::FailCloseGuard::new(Arc::downgrade(&state), Some(job.waker.clone()), "image follower attach panicked");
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
                            AttachState::Decoding => guard.disarm(),
                            AttachState::AwaitingTail => {
                                let pending = Image::new(state).populate_decoded_from_canonical_deferred(&canonical);
                                drop(canonical);
                                guard.disarm();
                                pending.complete();
                            }
                            AttachState::Done => {
                                let pending = Image::new(state).finish_from_canonical_pending(&canonical);
                                drop(canonical);
                                guard.disarm();
                                if let Some(pending) = pending { pending.complete(Some(&job.waker)); }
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
                match job.input.decode_caught(&job.svg_fonts, &alive) {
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
                let Some(Ok(decoded)) = job.input.decode_caught(&job.svg_fonts, &alive) else {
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
#[cfg_attr(not(any(test, all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))), allow(dead_code))]
pub(crate) fn browser_decodes(bytes: &[u8]) -> bool {
    if !cfg!(feature = "web-browser") { return false; }
    let rust_png = cfg!(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png"));
    let rust_svg = cfg!(any(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "svg"));
    !(rust_png && (bytes.starts_with(b"\x89PNG\r\n\x1a\n") || bytes.starts_with(b"icns")))
        && !(rust_svg && is_svg(bytes))
        && !crate::ktx2::is_ktx2(bytes)
}

#[cfg(all(all(target_arch = "wasm32", target_os = "unknown"), feature = "web-browser"))]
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

#[cfg(all(unix, any(feature = "avif", feature = "heif", feature = "webm")))]
const UNIX_O_NONBLOCK: Option<i32> = Some(libc::O_NONBLOCK);
#[cfg(all(unix, not(any(feature = "avif", feature = "heif", feature = "webm")), target_vendor = "apple"))]
const UNIX_O_NONBLOCK: Option<i32> = Some(0x0004);
#[cfg(all(unix, not(any(feature = "avif", feature = "heif", feature = "webm")), any(target_os = "linux", target_os = "android"), any(target_arch = "x86", target_arch = "x86_64", target_arch = "arm", target_arch = "aarch64", target_arch = "riscv64")))]
const UNIX_O_NONBLOCK: Option<i32> = Some(0x0800);
#[cfg(all(unix, not(any(feature = "avif", feature = "heif", feature = "webm", target_vendor = "apple", all(any(target_os = "linux", target_os = "android"), any(target_arch = "x86", target_arch = "x86_64", target_arch = "arm", target_arch = "aarch64", target_arch = "riscv64"))))))]
const UNIX_O_NONBLOCK: Option<i32> = None;

/// Reads a regular file up to [`MAX_ALLOC`] bytes, refusing directories, FIFOs, sockets and
/// device files (opening with `O_NONBLOCK` + `fstat` where supported) so special files cannot block.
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
    const MAX_PREALLOC: usize = 16 * 1024 * 1024;
    #[cfg(any(test, feature = "test-hooks"))]
    crate::ktx2::note_fs_op_on_current_thread();
    let err = |e: std::io::Error| {
        let msg = format!("{}: {e}", path.display());
        if e.kind() == std::io::ErrorKind::NotFound { DecodeFailure::not_found(msg) } else { DecodeFailure::from(ImageError(msg)) }
    };
    let not_reg = || DecodeFailure::from(ImageError(format!("{}: not a regular file", path.display())));
    let too_large = || DecodeFailure::from(ImageError(format!("{}: file is too large", path.display())));
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    let nonblocking = if let Some(f) = UNIX_O_NONBLOCK { std::os::unix::fs::OpenOptionsExt::custom_flags(&mut opts, f); true } else { false };
    #[cfg(not(unix))]
    let nonblocking = false;
    if !nonblocking {
        let meta = std::fs::metadata(path).map_err(err)?;
        if !meta.is_file() { return Err(not_reg()); }
        if meta.len() > max_bytes { return Err(too_large()); }
    }
    let file = opts.open(path).map_err(err)?;
    let handle_meta = file.metadata().map_err(err)?;
    if !handle_meta.is_file() { return Err(not_reg()); }
    if handle_meta.len() > max_bytes { return Err(too_large()); }
    let cap = usize::try_from(handle_meta.len().min(max_bytes)).unwrap_or(MAX_PREALLOC).min(MAX_PREALLOC);
    let mut out = Vec::new();
    if out.try_reserve_exact(cap).is_err() { return Err(too_large()); }
    file.take(max_bytes.saturating_add(1)).read_to_end(&mut out).map_err(err)?;
    if out.len() as u64 > max_bytes { return Err(too_large()); }
    Ok(out)
}

pub(crate) fn hash_limits(hash: &mut rune_core::blake3::Hasher, limits: ImageLimits) {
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
    hash.update(&limits.max_encoded_bytes().to_le_bytes());
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded, ImageError> {
    decode_with_limits_alive(Arc::from(bytes), ImageLimits::new(), &|| true).expect("always alive")
}

fn may_be_animated(bytes: &[u8]) -> bool {
    #[cfg(all(any(feature = "animated", test), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
    if bytes.starts_with(b"GIF8") { return true; }
    #[cfg(all(any(feature = "animated", test), not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
    if bytes.len() >= 21 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" && &bytes[12..16] == b"VP8X" && (bytes[20] & 0x02) != 0 { return true; }
    #[cfg(feature = "png")]
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        let mut pos = 8usize;
        while pos + 12 <= bytes.len() {
            let len = u32::from_be_bytes([bytes[pos], bytes[pos + 1], bytes[pos + 2], bytes[pos + 3]]) as usize;
            let Some(next) = (pos + 12).checked_add(len).filter(|&n| n <= bytes.len()) else { break };
            match &bytes[pos + 4..pos + 8] { b"acTL" => return true, b"IDAT" | b"IEND" => break, _ => pos = next }
        }
    }
    #[cfg(all(any(feature = "animated", test), feature = "heif", any(unix, windows)))]
    if crate::header::heif_seq::is_heif_sequence(bytes) { return true; }
    #[cfg(all(any(feature = "animated", test), feature = "webm", any(unix, windows)))]
    if crate::header::webm_probe::is_webm(bytes) { return true; }
    #[cfg(not(any(feature = "png", all(any(feature = "animated", test), not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp", all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows)))))))]
    let _ = bytes;
    false
}

#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn decode_scaled(bytes: &[u8], max_px: u32) -> Result<Decoded, ImageError> {
    decode_alive(EncodedBytes::Shared(Arc::from(bytes)), Some(ResizeTarget::max_square(max_px)), ImageLimits::new(), &crate::cache::SvgFontSnapshot::empty(), &|| true).expect("always alive")
}

pub(crate) fn decode_with_limits_alive(bytes: Arc<[u8]>, limits: ImageLimits, alive: &dyn Fn() -> bool) -> Option<Result<Decoded, ImageError>> {
    decode_alive(EncodedBytes::Shared(bytes), None, limits, &crate::cache::SvgFontSnapshot::empty(), alive)
}

pub(crate) fn finish_rgba_decoded_alive(
    w: u32, h: u32, rgba: Vec<u8>, gamut: ColorGamut,
    source_size: (u32, u32), resize: Option<ResizeTarget>, limits: ImageLimits, alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    if let Some(target) = resize {
        let (sw, sh) = source_size;
        let (nw, nh) = target.dimensions(sw, sh);
        if !limits.fits(nw, nh, 4) { return Some(Err(over_budget())); }
        let (rw, rh, rgba) = match downsample_rgba_to_with_max_source_alive(
            w, h, rgba, nw, nh, limits.max_source_side(), alive,
        )? {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let intrinsic = target.preserve_intrinsic.then_some([sw as f32, sh as f32]);
        mip_chain_from_owned_alive(rw, rh, rgba, intrinsic, gamut, limits.mips(), alive)
    } else {
        mip_chain_from_owned_alive(w, h, rgba, None, gamut, limits.mips(), alive)
    }
}

pub(crate) fn decode_alive(
    bytes: EncodedBytes,
    resize: Option<ResizeTarget>,
    limits: ImageLimits,
    svg_fonts: &crate::cache::SvgFontSnapshot,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    let max_px = resize.map(ResizeTarget::max_px);
    if crate::ktx2::is_ktx2(&bytes) {
        let mut res = crate::ktx2::decode_bytes_with_limits(&bytes, max_px, limits, alive)?;
        if resize.is_some_and(|r| r.preserve_intrinsic)
            && let Ok(ref mut decoded) = res
            && decoded.intrinsic.is_none()
            && bytes.len() >= 28
        {
            let ow = u32::from_le_bytes(bytes[20..24].try_into().unwrap());
            let oh = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
            if ow > 0 && oh > 0 {
                decoded.intrinsic = Some([ow as f32, oh as f32]);
            }
        }
        return Some(res);
    }
    if is_svg(&bytes) {
        if let Some(target) = resize {
            return crate::scaled::decode_svg_resized_alive(&bytes, target, limits, svg_fonts, alive);
        }
        return crate::cache::svg_fonts::mip_chain_alive(&bytes, 0, limits, svg_fonts, alive);
    }
    let src_limits = if resize.is_some() { limits.for_source_decode() } else { limits };
    if bmff::is_avif(&bytes) {
        #[cfg(all(feature = "avif", any(feature = "animated", test), not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
        let bytes = match avif::try_decode_animated_alive(bytes, resize, max_px, limits, alive) {
            Ok(done) => return done,
            Err(bytes) => bytes,
        };
        #[cfg(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown")))))]
        let res = avif::rgba_with_gamut_and_limits(&bytes, src_limits);
        #[cfg(not(all(feature = "avif", not(any(target_arch = "arm", all(target_arch = "wasm32", target_os = "unknown"))))))]
        let res = avif::rgba_with_limits(&bytes, src_limits).map(|(w, h, rgba)| (w, h, rgba, ColorGamut::Srgb));
        let (w, h, rgba, gamut) = match res { Ok(v) => v, Err(e) => return Some(Err(e)) };
        return finish_rgba_decoded_alive(w, h, rgba, gamut, (w, h), resize, limits, alive);
    }
    if jxl_probe::is_jxl(&bytes) {
        let (w, h, rgba) = match jxl::rgba_with_limits(&bytes, src_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        return finish_rgba_decoded_alive(w, h, rgba, ColorGamut::Srgb, (w, h), resize, limits, alive);
    }
    let raster = {
        let mut bytes = if bytes.starts_with(b"icns") {
            match icns_png_with_limits(&bytes, src_limits) {
                Ok(b) => EncodedBytes::Shared(Arc::from(b)),
                Err(e) => return Some(Err(e)),
            }
        } else {
            bytes
        };
        #[cfg(any(
            feature = "png",
            all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp", all(feature = "heif", any(unix, windows)), all(feature = "webm", any(unix, windows))))
        ))]
        if let Some(target) = resize
            && target.preserve_intrinsic
            && (limits.first_frame_only() || limits.stream_animations_over().is_none())
            && may_be_animated(&bytes)
        {
            match animated::decode_first_frame_rgba(&bytes, src_limits) {
                animated::AnimatedFirstFrame::Done(Ok((w, h, rgba, gamut))) => {
                    return finish_rgba_decoded_alive(w, h, rgba, gamut, (w, h), Some(target), limits, alive);
                }
                animated::AnimatedFirstFrame::Done(Err(e)) => return Some(Err(e)),
                animated::AnimatedFirstFrame::NotAnimated => {}
            }
        }
        if (resize.is_none() || !resize.is_some_and(|r| r.preserve_intrinsic) || limits.stream_animations_over().is_some())
            && (limits.first_frame_only() || resize.is_none() || limits.stream_animations_over().is_some())
            && may_be_animated(&bytes)
        {
            let orig_size = resize.filter(|r| r.preserve_intrinsic).and_then(|_| {
                crate::probe::probe_raster(&bytes, limits)
                    .ok()
                    .map(|info| info.upright_size.unwrap_or(info.encoded_size))
            });
            let anim_max_px = match (resize, orig_size) {
                (Some(t), Some([ow, oh])) if t.preserve_intrinsic => {
                    let (tw, th) = t.dimensions(ow, oh);
                    Some(tw.max(th))
                }
                _ => max_px,
            };
            let shared = bytes.into_arc();
            match animated::decode_with_limits(&shared, anim_max_px, limits, alive) {
                animated::AnimatedDecode::Done(mut res) => {
                    if let (Ok(decoded), Some([ow, oh])) = (&mut res, orig_size)
                        && decoded.intrinsic.is_none()
                    {
                        decoded.intrinsic = Some([ow as f32, oh as f32]);
                    }
                    return Some(res);
                }
                animated::AnimatedDecode::Cancelled => return None,
                animated::AnimatedDecode::NotAnimated => bytes = EncodedBytes::Shared(shared),
            }
        }
        if !alive() { return None; }
        if bmff::is_heif(&bytes) {
            let decoded = match heif::rgba_for_target_with_limits(
                &bytes,
                resize.map(heif::ThumbnailTarget::Resize),
                src_limits,
            ) {
                Ok(v) => v,
                Err(e) => return Some(Err(e.into())),
            };
            return finish_rgba_decoded_alive(
                decoded.width, decoded.height, decoded.rgba, decoded.gamut,
                decoded.primary_size, resize, limits, alive,
            );
        }
        #[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
        if crate::header::webm_probe::is_webm(&bytes) {
            let (w, h, rgba, gamut) = match crate::webm::rgba_with_limits(&bytes, src_limits) {
                Ok(v) => v,
                Err(e) => return Some(Err(e.into())),
            };
            return finish_rgba_decoded_alive(w, h, rgba, gamut, (w, h), resize, limits, alive);
        }
        match raster::decode_still_raster_with_limits(&bytes, limits, resize, alive) {
            Some(Ok(v)) => v,
            Some(Err(e)) => return Some(Err(e)),
            None => return None,
        }
    };
    if !alive() { return None; }
    mip_chain_from_owned_alive(
        raster.width,
        raster.height,
        raster.rgba,
        raster.intrinsic,
        raster.gamut,
        limits.mips(),
        alive,
    )
}

pub(crate) type DecodedRgba = (u32, u32, Vec<u8>, ColorGamut);

/// The pixel-budget refusal the still decode paths share, outlined off them.
#[cold]
#[inline(never)]
fn over_budget() -> ImageError {
    ImageError("image exceeds pixel budget".into())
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
    use crate::image::Input;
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
                crate::cache::SvgFontSnapshot::empty(),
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
            crate::cache::SvgFontSnapshot::empty(),
            Input::Hook(Box::new(|| crate::mips::mip_chain(1, 1, &[40, 50, 60, 255]).map_err(DecodeFailure::from))),
        );
        assert!(
            rx.recv_timeout(Duration::from_millis(500)).is_ok(),
            "decoder slots leaked after panicking wakers"
        );
        assert_eq!(img.wait(), Ok([1, 1]));
    }

    #[test]
    fn fail_close_batch_is_two_phase_and_animation_sniff_skips_stills() {
        let a = Image::new(Arc::new(State::new([0xE9; 32], crate::Pixels::new())));
        let b = Image::new(Arc::new(State::new([0xEA; 32], crate::Pixels::new())));
        let b_for_waker = b.clone();
        let (seen_tx, seen_rx) = mpsc::channel();
        let waker_a: rune_core::Waker = Arc::new(move || {
            let ready = b_for_waker.state().decoded.get().is_some()
                && b_for_waker.state().ready_wait.state.load(std::sync::atomic::Ordering::Acquire) == crate::WAIT_READY;
            if !ready {
                seen_tx.send((None, Err(mpsc::RecvTimeoutError::Timeout))).ok();
                return;
            }
            let same = Some(b_for_waker.wait().map_err(|e| e.0.clone()));
            let b_ext = b_for_waker.clone();
            let (etx, erx) = mpsc::channel();
            let h = std::thread::spawn(move || { etx.send(b_ext.wait().map_err(|e| e.0.clone())).ok(); });
            let ext = match erx.recv_timeout(Duration::from_secs(5)) {
                Ok(res) => { h.join().ok(); Ok(res) }
                Err(err) => Err(err),
            };
            seen_tx.send((same, ext)).ok();
        });
        let b_woke = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let b_woke_c = Arc::clone(&b_woke);
        let mk = |img: &Image, waker: rune_core::Waker, seq: u64| queue::QueuedWork {
            work: DecodeWork::Job(Job {
                target: JobTarget::Image(Arc::downgrade(img.state())),
                input: Input::Encoded(Arc::from(b"".as_slice())),
                svg_fonts: crate::cache::SvgFontSnapshot::empty(),
                waker,
                ktx2_register: None,
            }),
            enqueued_seq: seq,
        };
        fail_close_batch(vec![
            mk(&a, waker_a, 1),
            mk(&b, Arc::new(move || b_woke_c.store(true, std::sync::atomic::Ordering::Release)), 2),
        ], "image worker stopped");
        let (same, ext) = seen_rx.recv_timeout(Duration::from_secs(5)).expect("waker_a must run");
        assert_eq!(same, Some(Err("image worker stopped".into())), "B must already be WAIT_READY before waker_a");
        assert_eq!(ext, Ok(Err("image worker stopped".into())), "external B.wait() must not time out inside waker_a");
        assert!(b_woke.load(std::sync::atomic::Ordering::Acquire));
        assert_eq!(a.state().ready_wait.state.load(std::sync::atomic::Ordering::Acquire), crate::WAIT_READY);
        assert_eq!(b.state().ready_wait.state.load(std::sync::atomic::Ordering::Acquire), crate::WAIT_READY);
        assert_eq!(a.wait(), Err(&ImageError("image worker stopped".into())));

        assert!(!may_be_animated(b"\xff\xd8\xff\xe0"));
        assert!(!may_be_animated(b"RIFF\x10\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x00"));
        assert!(!may_be_animated(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00IDAT\x00\x00\x00\x00"));
        #[cfg(feature = "png")]
        assert!(may_be_animated(b"\x89PNG\r\n\x1a\n\x00\x00\x00\x00acTL\x00\x00\x00\x00"));
        #[cfg(feature = "webp")]
        assert!(may_be_animated(b"RIFF\x10\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00\x02"));
        #[cfg(feature = "gif")]
        assert!(may_be_animated(b"GIF89a"));
    }
}
