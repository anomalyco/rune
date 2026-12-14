//! Decoders: the process's decoder queue, the raster/SVG/AVIF decode paths, and the header and
//! file reads an untrusted image goes through first.

use std::sync::Arc;
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use std::sync::{Mutex, Weak};

use crate::animated;
use crate::avif;
use crate::heif;
use crate::jxl;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "gif"))]
mod gif;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "jpeg"))]
mod jpeg;
pub(crate) mod orient;
#[cfg(feature = "png")]
mod png;
mod raster;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "webp"))]
mod webp;
#[cfg(all(not(all(target_arch = "wasm32", target_os = "unknown")), feature = "png", feature = "ico"))]
pub(crate) use png::decode_png_rgba;
#[cfg(feature = "png")]
pub(crate) use png::png_buffer_to_rgba8;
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
pub use raster::{png_rgba_bytes, png_rgba8};

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
use crate::image::{Image, Input};
use crate::mips::{
    ResizeTarget, downsample_rgba_to_with_max_source_alive, mip_chain_with_options_alive,
};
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
pub(crate) enum DecodeWork {
    Job(Job),
    PublishTail(Weak<State>),
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
struct QueuedWork {
    work: DecodeWork,
    enqueued_seq: u64,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(crate) struct DecodeQueue {
    pending: Vec<QueuedWork>,
    workers: usize,
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
impl DecodeQueue {
    pub(crate) const fn new() -> Self {
        Self { pending: Vec::new(), workers: 0 }
    }

    pub(crate) fn push(&mut self, work: DecodeWork) -> u64 {
        let seq = crate::next_request_seq();
        self.pending.push(QueuedWork { work, enqueued_seq: seq });
        seq
    }

    /// Pops the highest-recency live work item (LIFO across scroll bursts, dynamically promoted
    /// when `State::touch_request_seq` is bumped on cache hit or draw), collecting cancelled/dead
    /// entries into `dead` so the caller drops them outside the queue lock.
    pub(crate) fn pop_next(&mut self, dead: &mut Vec<DecodeWork>) -> Option<DecodeWork> {
        let mut i = 0;
        let mut best_idx: Option<usize> = None;
        let mut best_key: (u64, u64) = (0, 0);
        while i < self.pending.len() {
            let enqueued = self.pending[i].enqueued_seq;
            let prio = match &self.pending[i].work {
                DecodeWork::PublishTail(weak) => (weak.strong_count() > 0).then_some(u64::MAX),
                DecodeWork::Job(job) => match &job.target {
                    JobTarget::Image(weak) => {
                        weak.upgrade().map(|s| s.request_seq().max(enqueued))
                    }
                    JobTarget::Reload(handle) => {
                        handle.is_wanted().then(|| handle.request_seq().max(enqueued))
                    }
                    JobTarget::Pixels { target, ticket } => {
                        target.is_current(*ticket).then_some(enqueued)
                    }
                },
            };
            let Some(priority) = prio else {
                dead.push(self.pending.swap_remove(i).work);
                continue;
            };
            let key = (priority, enqueued);
            if best_idx.is_none() || key > best_key {
                best_idx = Some(i);
                best_key = key;
            }
            i += 1;
        }
        best_idx.map(|idx| self.pending.swap_remove(idx).work)
    }
}

#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
static DECODING: Mutex<DecodeQueue> = Mutex::new(DecodeQueue::new());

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
    let seq = d.push(work);
    let most = DECODERS.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
    if d.workers >= most {
        return true;
    }
    d.workers += 1;
    drop(d);
    let err = match rune_core::task::spawn("rune-images", decode_jobs) {
        Ok(()) => return true,
        Err(err) => err,
    };
    let mut dropped_work = None;
    let has_worker = {
        let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
        d.workers -= 1;
        if d.workers > 0 {
            true
        } else {
            if let Some(pos) = d.pending.iter().rposition(|w| w.enqueued_seq == seq) {
                dropped_work = Some(d.pending.swap_remove(pos).work);
            }
            false
        }
    };
    drop(dropped_work);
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
                {
                    let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
                    d.workers -= 1;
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
    let mut dead = Vec::new();
    loop {
        let work = {
            let mut d = DECODING.lock().unwrap_or_else(|e| e.into_inner());
            let next = d.pop_next(&mut dead);
            if next.is_none() {
                d.workers -= 1;
                guard.active = false;
            }
            next
        };
        // Drop dead/cancelled jobs outside the `DECODING` lock.
        dead.clear();
        let Some(work) = work else {
            return;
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
#[allow(dead_code)]
pub(crate) fn decode(bytes: &[u8]) -> Result<Decoded, ImageError> {
    decode_with_limits_alive(Arc::from(bytes), ImageLimits::new(), &|| true).expect("always alive")
}

#[cfg(test)]
#[allow(dead_code)]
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
    decode_alive(bytes, Some(ResizeTarget::max_square(max_px)), limits, alive)
}

pub(crate) fn decode_resized_with_limits_alive(
    bytes: Arc<[u8]>,
    resize: ResizeTarget,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    decode_alive(bytes, Some(resize), limits, alive)
}

pub(crate) fn svg_target_px(bytes: &[u8], target: ResizeTarget, limits: ImageLimits) -> u32 {
    if !target.preserve_intrinsic {
        return target.max_px();
    }
    let Ok((iw, ih)) = crate::svg::svg_preflight_dimensions(bytes, limits) else {
        return target.max_px();
    };
    if iw == 0 || ih == 0 {
        return target.max_px();
    }
    let (iwf, ihf) = (f64::from(iw), f64::from(ih));
    let (twf, thf) = (f64::from(target.width), f64::from(target.height));
    let scale = match target.fit {
        crate::place::SurfaceFit::Fit => (twf / iwf).min(thf / ihf),
        crate::place::SurfaceFit::Fill => (twf / iwf).max(thf / ihf),
        crate::place::SurfaceFit::Stretch => return target.max_px(),
    };
    (iwf.max(ihf) * scale).round().clamp(1.0, f64::from(MAX_SIDE)) as u32
}

fn decode_alive(
    bytes: Arc<[u8]>,
    resize: Option<ResizeTarget>,
    limits: ImageLimits,
    alive: &dyn Fn() -> bool,
) -> Option<Result<Decoded, ImageError>> {
    if !alive() { return None; }
    let max_px = resize.map(ResizeTarget::max_px);
    if crate::ktx2::is_ktx2(&bytes) {
        return crate::ktx2::decode_bytes_with_limits(&bytes, max_px, limits, alive);
    }
    if is_svg(&bytes) {
        let svg_px = resize.map_or(0, |t| svg_target_px(&bytes, t, limits));
        let (w, h, intrinsic, rgba) = match svg_rgba_with_size_and_limits(&bytes, svg_px, limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        return mip_chain_with_options_alive(w, h, &rgba, Some(intrinsic), ColorGamut::Srgb, limits.mips(), alive);
    }
    let raster = if avif::is_avif(&bytes) {
        let avif_limits = if resize.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba) = match avif::rgba_with_limits(&bytes, avif_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        if let Some(target) = resize {
            let (nw, nh) = target.dimensions(w, h);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            let (rw, rh, rgba) = match downsample_rgba_to_with_max_source_alive(w, h, rgba, nw, nh, limits.max_source_side(), alive)? {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            StillRaster {
                width: rw,
                height: rh,
                rgba,
                gamut: ColorGamut::Srgb,
                intrinsic: target.preserve_intrinsic.then_some([w as f32, h as f32]),
            }
        } else {
            return mip_chain_with_options_alive(w, h, &rgba, None, ColorGamut::Srgb, limits.mips(), alive);
        }
    } else if jxl::is_jxl(&bytes) {
        let jxl_limits = if resize.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba) = match jxl::rgba_with_limits(&bytes, jxl_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        if !alive() { return None; }
        if let Some(target) = resize {
            let (nw, nh) = target.dimensions(w, h);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            let (rw, rh, rgba) = match downsample_rgba_to_with_max_source_alive(w, h, rgba, nw, nh, limits.max_source_side(), alive)? {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            StillRaster {
                width: rw,
                height: rh,
                rgba,
                gamut: ColorGamut::Srgb,
                intrinsic: target.preserve_intrinsic.then_some([w as f32, h as f32]),
            }
        } else {
            return mip_chain_with_options_alive(w, h, &rgba, None, ColorGamut::Srgb, limits.mips(), alive);
        }
    } else if heif::is_heif(&bytes) {
        let heif_limits = if resize.is_some() { limits.for_source_decode() } else { limits };
        let (w, h, rgba, gamut) = match heif::rgba_with_limits(&bytes, heif_limits) {
            Ok(v) => v,
            Err(e) => return Some(Err(e.into())),
        };
        if !alive() { return None; }
        if let Some(target) = resize {
            let (nw, nh) = target.dimensions(w, h);
            if !limits.fits(nw, nh, 4) {
                return Some(Err(over_budget()));
            }
            let (rw, rh, rgba) = match downsample_rgba_to_with_max_source_alive(w, h, rgba, nw, nh, limits.max_source_side(), alive)? {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            StillRaster {
                width: rw,
                height: rh,
                rgba,
                gamut,
                intrinsic: target.preserve_intrinsic.then_some([w as f32, h as f32]),
            }
        } else {
            return mip_chain_with_options_alive(w, h, &rgba, None, gamut, limits.mips(), alive);
        }
    } else {
        let bytes: Arc<[u8]> = if bytes.starts_with(b"icns") {
            let icns_limits = if resize.is_some() { limits.for_source_decode() } else { limits };
            match icns_png_with_limits(&bytes, icns_limits) {
                Ok(b) => Arc::from(b),
                Err(e) => return Some(Err(e)),
            }
        } else {
            bytes
        };
        #[cfg(any(
            feature = "png",
            all(not(all(target_arch = "wasm32", target_os = "unknown")), any(feature = "gif", feature = "webp"))
        ))]
        if let Some(target) = resize
            && target.preserve_intrinsic
            && (limits.first_frame_only() || limits.stream_animations_over().is_none())
        {
            match animated::decode_first_frame_rgba(&bytes, limits.for_source_decode()) {
                animated::AnimatedFirstFrame::Done(Ok((w, h, rgba, gamut))) => {
                    if !alive() { return None; }
                    let (nw, nh) = target.dimensions(w, h);
                    if !limits.fits(nw, nh, 4) {
                        return Some(Err(over_budget()));
                    }
                    let (rw, rh, rgba) = match downsample_rgba_to_with_max_source_alive(
                        w,
                        h,
                        rgba,
                        nw,
                        nh,
                        limits.max_source_side(),
                        alive,
                    )? {
                        Ok(v) => v,
                        Err(e) => return Some(Err(e)),
                    };
                    return mip_chain_with_options_alive(
                        rw,
                        rh,
                        &rgba,
                        Some([w as f32, h as f32]),
                        gamut,
                        limits.mips(),
                        alive,
                    );
                }
                animated::AnimatedFirstFrame::Done(Err(e)) => return Some(Err(e)),
                animated::AnimatedFirstFrame::NotAnimated => {}
            }
        }
        if (resize.is_none() || !resize.is_some_and(|r| r.preserve_intrinsic) || limits.stream_animations_over().is_some())
            && (limits.first_frame_only() || resize.is_none() || limits.stream_animations_over().is_some())
        {
            match animated::decode_with_limits(&bytes, max_px, limits, alive) {
                animated::AnimatedDecode::Done(res) => return Some(res),
                animated::AnimatedDecode::Cancelled => return None,
                animated::AnimatedDecode::NotAnimated => {}
            }
        }
        if !alive() { return None; }
        match raster::decode_still_raster_with_limits(&bytes, limits, resize, alive) {
            Some(Ok(v)) => v,
            Some(Err(e)) => return Some(Err(e)),
            None => return None,
        }
    };
    if !alive() { return None; }
    mip_chain_with_options_alive(
        raster.width,
        raster.height,
        &raster.rgba,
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
