//! Runtime-loaded `libheif` 1.20+ sequence/track decoder for animated HEIF/HEIC image sequences
//! on non-Apple Unix and Windows.
//!
//! Resolves `heif_sequences.h` symbols dynamically from the shared [`super::abi::LibHeif`] handle
//! so hosts with `libheif` 1.17–1.19 keep still HEIF decoding (`heif_available() == true`) while
//! `heif_sequences_available()` reports `false` and sequence opens return
//! [`HeifError::CodecUnavailable`].
#![allow(unsafe_code)]

use std::ffi::{c_int, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::ptr;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};

use super::abi::{
    self, HEIF_CHANNEL_INTERLEAVED, HEIF_CHROMA_INTERLEAVED_RGB, HEIF_CHROMA_INTERLEAVED_RGBA,
    HEIF_COLORSPACE_RGB, HEIF_COMPRESSION_HEVC, HEIF_ERROR_OK, HeifContext, HeifImage, LibGuard,
    LibHeif, RawHeifError,
};
use super::codec::copy_strided_plane_ptr;
use super::guard::ScopedHandle;
use super::{
    HeifError, HeifSeqFrame, OpenedHeifSequence, checked_handle_dims, checked_rgba_bytes_with,
    fit_to_canvas,
};
use crate::header::heif_seq;
use crate::{ColorGamut, ImageLimits};

/// `heif_error_End_of_sequence` (added in `libheif` 1.20).
const HEIF_ERROR_END_OF_SEQUENCE: c_int = 13;
/// Default frame delay in milliseconds when neither `libheif` nor `stts` reports one.
const DEFAULT_DELAY_MS: f64 = 100.0;

/// Opaque C `struct heif_track` (`libheif/heif_sequences.h`).
#[repr(C)]
struct HeifTrack {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

type ContextHasSequenceFn = unsafe extern "C" fn(*const HeifContext) -> c_int;
type ContextGetTrackFn = unsafe extern "C" fn(*const HeifContext, u32) -> *mut HeifTrack;
type TrackReleaseFn = unsafe extern "C" fn(*mut HeifTrack);
type TrackGetTimescaleFn = unsafe extern "C" fn(*const HeifTrack) -> u32;
type TrackGetResolutionFn =
    unsafe extern "C" fn(*const HeifTrack, *mut u16, *mut u16) -> RawHeifError;
type TrackDecodeNextImageFn = unsafe extern "C" fn(
    *mut HeifTrack,
    *mut *mut HeifImage,
    c_int,
    c_int,
    *const c_void,
) -> RawHeifError;
type ImageGetDurationFn = unsafe extern "C" fn(*const HeifImage) -> u32;
type TrackHasAlphaFn = unsafe extern "C" fn(*const HeifTrack) -> c_int;
type TrackGetRepetitionsFn = unsafe extern "C" fn(*const HeifTrack) -> u32;
type ImageIsPremultipliedAlphaFn = unsafe extern "C" fn(*mut HeifImage) -> c_int;

#[derive(Clone, Copy)]
struct SeqFns {
    context_has_sequence: ContextHasSequenceFn,
    context_get_track: ContextGetTrackFn,
    track_release: TrackReleaseFn,
    track_get_timescale: TrackGetTimescaleFn,
    track_get_image_resolution: TrackGetResolutionFn,
    track_decode_next_image: TrackDecodeNextImageFn,
    image_get_duration: ImageGetDurationFn,
    track_has_alpha_channel: Option<TrackHasAlphaFn>,
    track_get_number_of_repetitions: Option<TrackGetRepetitionsFn>,
    image_is_premultiplied_alpha: Option<ImageIsPremultipliedAlphaFn>,
}

impl SeqFns {
    fn resolve(lib: &LibHeif) -> Option<Self> {
        // SAFETY: `lib` owns a live `libheif` handle and each signature matches
        // `libheif/heif_sequences.h` (1.20+) and `libheif/heif.h` (1.12+) C ABI.
        unsafe {
            Some(Self {
                context_has_sequence: lib.lookup_symbol(c"heif_context_has_sequence")?,
                context_get_track: lib.lookup_symbol(c"heif_context_get_track")?,
                track_release: lib.lookup_symbol(c"heif_track_release")?,
                track_get_timescale: lib.lookup_symbol(c"heif_track_get_timescale")?,
                track_get_image_resolution: lib.lookup_symbol(c"heif_track_get_image_resolution")?,
                track_decode_next_image: lib.lookup_symbol(c"heif_track_decode_next_image")?,
                image_get_duration: lib.lookup_symbol(c"heif_image_get_duration")?,
                track_has_alpha_channel: lib.lookup_symbol(c"heif_track_has_alpha_channel"),
                track_get_number_of_repetitions: lib
                    .lookup_symbol(c"heif_track_get_number_of_repetitions"),
                image_is_premultiplied_alpha: lib
                    .lookup_symbol(c"heif_image_is_premultiplied_alpha"),
            })
        }
    }
}

/// Probes whether system `libheif` can load, has an HEVC decoder plugin, and exports the
/// `libheif` 1.20+ sequence APIs. Caches the result in an `AtomicU8` like `heif_available`.
#[cfg_attr(not(feature = "animated"), allow(dead_code))]
pub(super) fn sequences_available() -> bool {
    const SEQ_UNKNOWN: u8 = 0;
    const SEQ_UNAVAILABLE: u8 = 1;
    const SEQ_AVAILABLE: u8 = 2;
    static SEQ_CACHE: AtomicU8 = AtomicU8::new(SEQ_UNKNOWN);
    static PROBE_LOCK: Mutex<()> = Mutex::new(());
    match SEQ_CACHE.load(Ordering::Acquire) {
        SEQ_AVAILABLE => return true,
        SEQ_UNAVAILABLE => return false,
        _ => {}
    }
    let _guard = PROBE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    match SEQ_CACHE.load(Ordering::Acquire) {
        SEQ_AVAILABLE => return true,
        SEQ_UNAVAILABLE => return false,
        _ => {}
    }
    let available = abi::load().is_ok_and(|lib| {
        // SAFETY: `lib` owns a live `libheif` handle and `HEIF_COMPRESSION_HEVC` is valid.
        let has_hevc = unsafe { (lib.have_decoder_for_format)(HEIF_COMPRESSION_HEVC) != 0 };
        has_hevc && SeqFns::resolve(&lib).is_some()
    });
    SEQ_CACHE.store(
        if available { SEQ_AVAILABLE } else { SEQ_UNAVAILABLE },
        Ordering::Release,
    );
    available
}

/// Frame-by-frame `libheif` 1.20+ decoder for an animated HEIF/HEIC image sequence.
///
/// `Drop` releases `track` and then `ctx` before `_bytes` and `lib` drop, keeping both the
/// zero-copy input buffer and the pinned `libheif` dynamic library alive for the full lifetime
/// of the C handles.
pub(crate) struct HeifFrames {
    track: *mut HeifTrack,
    ctx: *mut HeifContext,
    seq: SeqFns,
    canvas: (u32, u32),
    timescale: u32,
    has_alpha: bool,
    max_frames: usize,
    decoded: usize,
    ended: bool,
    first_frame_only: bool,
    fallback_delays_ms: Vec<f64>,
    limits: ImageLimits,
    _bytes: Arc<[u8]>,
    lib: LibGuard,
}

impl Drop for HeifFrames {
    fn drop(&mut self) {
        if !self.track.is_null() {
            // SAFETY: `self.track` was returned by `heif_context_get_track` and is released once
            // before `self.ctx` and `self.lib` are released.
            unsafe { (self.seq.track_release)(self.track) };
            self.track = ptr::null_mut();
        }
        if !self.ctx.is_null() {
            // SAFETY: `self.ctx` was returned by `heif_context_alloc` and is freed once before
            // `self._bytes` and `self.lib` drop.
            unsafe { (self.lib.context_free)(self.ctx) };
            self.ctx = ptr::null_mut();
        }
    }
}

impl HeifFrames {
    /// Opens a HEIF/HEIC sequence from shared encoded bytes after bounded pure-Rust preflight.
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedHeifSequence, HeifError> {
        let src_limits = if scaled { limits.for_source_decode() } else { limits };
        let first_frame_only = limits.first_frame_only();
        let info = if first_frame_only {
            heif_seq::parse_with_limits(&bytes, src_limits)?
        } else {
            heif_seq::parse_with_delays(&bytes, src_limits)?
        };

        let lib = abi::load()?;
        let seq = SeqFns::resolve(&lib).ok_or_else(|| {
            HeifError::CodecUnavailable(
                "system libheif lacks sequence decoding support (requires 1.20+)".into(),
            )
        })?;

        // SAFETY: `heif_context_alloc` returns a newly allocated context or NULL on OOM.
        let ctx_ptr = unsafe { (lib.context_alloc)() };
        if ctx_ptr.is_null() {
            return Err(HeifError::DecodeFailed(
                "heif_context_alloc returned null".into(),
            ));
        }
        let context_free = lib.context_free;
        let ctx_guard = ScopedHandle::new(ctx_ptr, move |p| {
            // SAFETY: `p` was returned non-null by `heif_context_alloc` and is freed once.
            unsafe { context_free(p) };
        });

        if let Some(set_threads) = lib.context_set_max_decoding_threads {
            // SAFETY: `ctx_ptr` is live; `0` decodes on the caller's thread.
            unsafe { set_threads(ctx_ptr, 0) };
        }
        if let Some(set_max_size) = lib.context_set_max_image_size_limit {
            let max_side = src_limits.max_side().min(c_int::MAX as u32) as c_int;
            // SAFETY: `ctx_ptr` is live and `max_side >= 0`.
            unsafe { set_max_size(ctx_ptr, max_side) };
        }

        let read_err = if let Some(read_no_copy) = lib.context_read_without_copy {
            // SAFETY: `ctx_ptr` is live and `bytes` (`Arc<[u8]>`) stays immutable at a stable
            // heap address until after `ctx_ptr` is freed (either by `ctx_guard` on error or in
            // `HeifFrames::drop`).
            unsafe {
                read_no_copy(
                    ctx_ptr,
                    bytes.as_ptr().cast::<c_void>(),
                    bytes.len(),
                    ptr::null(),
                )
            }
        } else if let Some(read_copy) = lib.context_read_copy {
            // SAFETY: `ctx_ptr` is live and `bytes` is valid for `bytes.len()` bytes.
            unsafe {
                read_copy(
                    ctx_ptr,
                    bytes.as_ptr().cast::<c_void>(),
                    bytes.len(),
                    ptr::null(),
                )
            }
        } else {
            return Err(HeifError::CodecUnavailable(
                "libheif missing context_read_from_memory symbol".into(),
            ));
        };
        if read_err.code != HEIF_ERROR_OK {
            return Err(abi::map_error(read_err));
        }

        // SAFETY: `ctx_ptr` is a live, parsed `heif_context`.
        if unsafe { (seq.context_has_sequence)(ctx_ptr) } == 0 {
            return Err(HeifError::InvalidInput(
                "HEIF container has no sequence track".into(),
            ));
        }
        // SAFETY: `ctx_ptr` is live and `id = 0` selects the first visual track (or NULL).
        let track_ptr = unsafe { (seq.context_get_track)(ctx_ptr, 0) };
        if track_ptr.is_null() {
            return Err(HeifError::InvalidInput(
                "HEIF sequence has no visual track".into(),
            ));
        }
        let track_guard = ScopedHandle::new(track_ptr, |p| {
            // SAFETY: `p` was returned non-null by `heif_context_get_track` and is released once.
            unsafe { (seq.track_release)(p) };
        });

        let (mut raw_w, mut raw_h) = (0u16, 0u16);
        // SAFETY: `track_ptr` is live and `&mut raw_w`/`&mut raw_h` are valid writable storage.
        let res_err =
            unsafe { (seq.track_get_image_resolution)(track_ptr, &mut raw_w, &mut raw_h) };
        if res_err.code != HEIF_ERROR_OK {
            return Err(abi::map_error(res_err));
        }
        let (cw, ch, _) =
            checked_rgba_bytes_with(u32::from(raw_w), u32::from(raw_h), src_limits)?;

        // SAFETY: `track_ptr` is live.
        let timescale = unsafe { (seq.track_get_timescale)(track_ptr) };
        // On `libheif` 1.20 (before `heif_track_has_alpha_channel` in 1.21), request RGBA so
        // alpha is preserved whenever present.
        let has_alpha = seq.track_has_alpha_channel.is_none_or(|f| {
            // SAFETY: `track_ptr` is live.
            unsafe { f(track_ptr) != 0 }
        });
        let plays = match seq.track_get_number_of_repetitions {
            Some(get_reps) => {
                // SAFETY: `track_ptr` is live.
                match unsafe { get_reps(track_ptr) } {
                    u32::MAX => None,
                    0 => Some(1),
                    n => Some(n),
                }
            }
            None => info.plays,
        };

        // Transfer ownership of `track_ptr` and `ctx_ptr` into `HeifFrames` without running the
        // temporary error-path drop guards.
        std::mem::forget(track_guard);
        std::mem::forget(ctx_guard);

        Ok(OpenedHeifSequence {
            frames: Self {
                track: track_ptr,
                ctx: ctx_ptr,
                seq,
                canvas: (cw, ch),
                timescale,
                has_alpha,
                // Cap at one unrepeated media pass so `libheif`'s edit-list repetition cannot
                // loop forever on infinite-loop sequences.
                max_frames: info.frame_count as usize,
                decoded: 0,
                ended: false,
                first_frame_only,
                fallback_delays_ms: info.delays_ms,
                limits: src_limits,
                _bytes: bytes,
                lib,
            },
            size: (cw, ch),
            gamut: ColorGamut::Srgb,
            plays,
        })
    }

    /// Opens a HEIF/HEIC sequence from a borrowed slice for single-frame decoding.
    pub(super) fn open_slice(
        bytes: &[u8],
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedHeifSequence, HeifError> {
        let src_limits = if scaled { limits.for_source_decode() } else { limits };
        // Run pure-Rust preflight before copying `bytes` into an `Arc<[u8]>`.
        heif_seq::parse_with_limits(bytes, src_limits)?;
        Self::open(Arc::from(bytes), limits, scaled)
    }

    /// Returns per-frame delays (in milliseconds) parsed from `stts` without decoding pixels.
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) fn scan_delays_ms(&self) -> Option<Vec<f64>> {
        (!self.fallback_delays_ms.is_empty()).then(|| self.fallback_delays_ms.clone())
    }

    /// Decodes the next frame as straight-alpha RGBA8 sized to the sequence canvas.
    pub(crate) fn next_frame(&mut self) -> Option<Result<HeifSeqFrame, HeifError>> {
        if self.ended
            || self.decoded >= self.max_frames
            || (self.first_frame_only && self.decoded > 0)
        {
            return None;
        }
        let idx = self.decoded;
        let chroma = if self.has_alpha {
            HEIF_CHROMA_INTERLEAVED_RGBA
        } else {
            HEIF_CHROMA_INTERLEAVED_RGB
        };
        let mut img_ptr: *mut HeifImage = ptr::null_mut();
        // SAFETY: `self.track` is live and `&mut img_ptr` is valid writable storage; NULL options
        // applies container transforms by default.
        let err = unsafe {
            (self.seq.track_decode_next_image)(
                self.track,
                &mut img_ptr,
                HEIF_COLORSPACE_RGB,
                chroma,
                ptr::null(),
            )
        };
        if err.code == HEIF_ERROR_END_OF_SEQUENCE {
            self.ended = true;
            return None;
        }
        if err.code != HEIF_ERROR_OK {
            self.ended = true;
            return Some(Err(abi::map_error(err)));
        }
        if img_ptr.is_null() {
            self.ended = true;
            return Some(Err(HeifError::DecodeFailed(
                "heif_track_decode_next_image returned null image".into(),
            )));
        }
        self.decoded += 1;
        let res = self.unpack_image(img_ptr, idx);
        if res.is_err() {
            self.ended = true;
        }
        Some(res)
    }

    fn unpack_image(&self, img_ptr: *mut HeifImage, idx: usize) -> Result<HeifSeqFrame, HeifError> {
        let img = ScopedHandle::new(img_ptr, |p| {
            // SAFETY: `p` was returned non-null by `heif_track_decode_next_image`.
            unsafe { (self.lib.image_release)(p) };
        });
        // SAFETY: `*img.get()` is a live `heif_image`.
        let dec_w = unsafe { (self.lib.image_get_width)(*img.get(), HEIF_CHANNEL_INTERLEAVED) };
        // SAFETY: `*img.get()` is a live `heif_image`.
        let dec_h = unsafe { (self.lib.image_get_height)(*img.get(), HEIF_CHANNEL_INTERLEAVED) };
        let (w, h, _) = checked_handle_dims(dec_w, dec_h, self.limits)?;

        let premultiplied = self.has_alpha
            && self.seq.image_is_premultiplied_alpha.is_some_and(|f| {
                // SAFETY: `*img.get()` is a live `heif_image`.
                unsafe { f(*img.get()) != 0 }
            });

        let mut raw_stride: c_int = 0;
        // SAFETY: `*img.get()` is live and `&raw mut raw_stride` is valid writable storage.
        let plane_ptr = unsafe {
            (self.lib.image_get_plane_readonly)(
                *img.get(),
                HEIF_CHANNEL_INTERLEAVED,
                &raw mut raw_stride,
            )
        };
        if plane_ptr.is_null() || raw_stride <= 0 {
            return Err(HeifError::DecodeFailed(
                "missing interleaved RGB/RGBA plane".into(),
            ));
        }
        // SAFETY: `plane_ptr` is non-null, belongs to `*img.get()`, and `libheif` initializes the
        // active `0..w * bpp` bytes of every row `0..h` at stride `raw_stride as usize`.
        let rgba = unsafe {
            copy_strided_plane_ptr(
                plane_ptr,
                w,
                h,
                raw_stride as usize,
                self.has_alpha,
                premultiplied,
                self.limits,
            )?
        };
        let rgba = fit_to_canvas(w, h, rgba, self.canvas.0, self.canvas.1, self.limits)?;

        // SAFETY: `*img.get()` is a live `heif_image`.
        let dur_ticks = unsafe { (self.seq.image_get_duration)(*img.get()) };
        let delay_ms = if dur_ticks > 0 && self.timescale > 0 {
            f64::from(dur_ticks) * 1000.0 / f64::from(self.timescale)
        } else {
            self.fallback_delays_ms
                .get(idx)
                .copied()
                .unwrap_or(DEFAULT_DELAY_MS)
        };
        Ok(HeifSeqFrame {
            width: self.canvas.0,
            height: self.canvas.1,
            rgba,
            delay_ms,
        })
    }
}
