//! Frame-by-frame WebM `V_VP9` (+ paired `BlockAdditions` alpha) decoder backed by runtime-loaded
//! `libvpx`.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_int, c_uint};
use std::mem::size_of;
use std::ptr;
use std::sync::Arc;

use super::abi::{
    self, LibVpx, VPX_CODEC_MEM_ERROR, VPX_CODEC_OK, VPX_CR_FULL_RANGE, VPX_DECODER_ABI_VERSION,
    VPX_IMG_FMT_HIGHBITDEPTH, VPX_IMG_FMT_I420, VPX_IMG_FMT_I42016, VPX_IMG_FMT_I422,
    VPX_IMG_FMT_I42216, VPX_IMG_FMT_I440, VPX_IMG_FMT_I44016, VPX_IMG_FMT_I444, VPX_IMG_FMT_I44416,
    VPX_IMG_FMT_YV12, VPX_PLANE_U, VPX_PLANE_V, VPX_PLANE_Y, VpxCodecCtx, VpxCodecDecCfg,
    VpxCodecIter, VpxCodecStreamInfo, VpxImage,
};
use super::demux::{DemuxedWebm, demux};
use super::yuv::{AlphaPlane, ColorMatrix, YuvFrame, yuv_to_rgba8};
use super::{
    OpenedWebmSequence, WebmError, WebmSeqFrame, checked_plane_len, checked_rgba_bytes_with,
    fit_to_canvas,
};
use crate::{ColorGamut, ImageLimits};

/// Default delay (ms) if a decoded visible frame exceeds the pre-scanned delay table.
const FALLBACK_DELAY_MS: f64 = 1000.0 / 30.0;

/// Single-threaded owning wrapper around one `libvpx` VP9 decoder context.
///
/// Field order matters: `ctx` is destroyed in `Drop` before `_cfg` and `lib` are dropped.
struct VpxDecoder {
    ctx: Box<VpxCodecCtx>,
    _cfg: Box<VpxCodecDecCfg>,
    lib: Arc<LibVpx>,
}

// SAFETY: `VpxDecoder` uniquely owns its single-threaded `vpx_codec_ctx_t` (`threads = 1`) and
// keeps `ctx` and `_cfg` at stable heap addresses; `Arc<LibVpx>` is `Send + Sync`.
unsafe impl Send for VpxDecoder {}

impl Drop for VpxDecoder {
    fn drop(&mut self) {
        // SAFETY: `self.ctx` was successfully initialized by `dec_init_ver` and is destroyed once
        // while `self.lib` keeps `libvpx` loaded.
        unsafe {
            (self.lib.destroy)(&mut *self.ctx);
        }
    }
}

impl VpxDecoder {
    fn new(lib: Arc<LibVpx>, width: u32, height: u32) -> Result<Self, WebmError> {
        let mut ctx = Box::new(VpxCodecCtx::zeroed());
        let cfg = Box::new(VpxCodecDecCfg {
            threads: 1,
            w: width,
            h: height,
        });
        // SAFETY: `ctx` and `cfg` are pinned on the heap and live for the entire `VpxDecoder`
        // lifetime; `lib.vp9_iface` was verified against `VPX_DECODER_ABI_VERSION` on load.
        let rc = unsafe {
            (lib.dec_init_ver)(
                &mut *ctx,
                lib.vp9_iface,
                &*cfg,
                0,
                VPX_DECODER_ABI_VERSION,
            )
        };
        if rc != VPX_CODEC_OK {
            return Err(map_vpx_err(&lib, &ctx, rc));
        }
        Ok(Self {
            ctx,
            _cfg: cfg,
            lib,
        })
    }

    /// Peeks the packet's declared dimensions against `limits`, feeds it to `libvpx`, and returns
    /// the decoded `VpxImage` pointer (or `None` for an invisible/alt-ref frame). The returned
    /// pointer stays valid until the next call to `decode` or `Drop`.
    fn decode_packet(
        &mut self,
        data: &[u8],
        limits: ImageLimits,
    ) -> Result<Option<*const VpxImage>, WebmError> {
        let len = c_uint::try_from(data.len())
            .map_err(|_| WebmError::InvalidInput("VP9 packet exceeds u32::MAX bytes".into()))?;
        let mut si = VpxCodecStreamInfo {
            sz: size_of::<VpxCodecStreamInfo>() as c_uint,
            w: 0,
            h: 0,
            is_kf: 0,
        };
        // SAFETY: `data` is valid for `len` bytes and `si.sz` is initialized per `libvpx` contract.
        let peek_rc =
            unsafe { (self.lib.peek_stream_info)(self.lib.vp9_iface, data.as_ptr(), len, &mut si) };
        if peek_rc == VPX_CODEC_OK && (si.w > 0 || si.h > 0) {
            checked_rgba_bytes_with(si.w, si.h, limits)?;
        }

        // SAFETY: `self.ctx` is a live initialized decoder and `data` is valid for `len` bytes.
        let rc = unsafe { (self.lib.decode)(&mut *self.ctx, data.as_ptr(), len, ptr::null_mut(), 0) };
        if rc != VPX_CODEC_OK {
            return Err(map_vpx_err(&self.lib, &self.ctx, rc));
        }

        let mut iter: VpxCodecIter = ptr::null();
        let mut last: *const VpxImage = ptr::null();
        loop {
            // SAFETY: `self.ctx` is live and `iter` starts as NULL per `vpx_codec_get_frame`.
            let img = unsafe { (self.lib.get_frame)(&mut *self.ctx, &mut iter) };
            if img.is_null() {
                break;
            }
            last = img;
        }
        Ok((!last.is_null()).then_some(last))
    }
}

fn map_vpx_err(lib: &LibVpx, ctx: &VpxCodecCtx, rc: c_int) -> WebmError {
    if rc == VPX_CODEC_MEM_ERROR {
        return WebmError::OverBudget {
            width: 0,
            height: 0,
        };
    }
    // SAFETY: `vpx_codec_error` returns a static NUL-terminated C string (or NULL).
    let base = unsafe { (lib.error)(ctx) };
    let mut msg = if base.is_null() {
        format!("libvpx error {rc}")
    } else {
        // SAFETY: `base` is non-null and NUL-terminated.
        unsafe { CStr::from_ptr(base) }.to_string_lossy().into_owned()
    };
    if let Some(detail_fn) = lib.error_detail {
        // SAFETY: `vpx_codec_error_detail` returns NULL or a NUL-terminated string owned by `ctx`.
        let detail = unsafe { detail_fn(ctx) };
        if !detail.is_null() {
            // SAFETY: `detail` is non-null and NUL-terminated.
            let d = unsafe { CStr::from_ptr(detail) }.to_string_lossy();
            if !d.is_empty() {
                msg.push_str(": ");
                msg.push_str(&d);
            }
        }
    }
    WebmError::DecodeFailed(msg)
}

/// Streaming frame iterator over a demuxed WebM `V_VP9` clip.
pub(crate) struct WebmFrames {
    bytes: Arc<[u8]>,
    demuxed: DemuxedWebm,
    limits: ImageLimits,
    color_dec: VpxDecoder,
    alpha_dec: Option<VpxDecoder>,
    lib: Arc<LibVpx>,
    packet_idx: usize,
    visible_idx: usize,
    ended: bool,
    // Reusable tightly packed plane scratch buffers so inter-row FFI stride padding is never sliced.
    y_buf: Vec<u8>,
    u_buf: Vec<u8>,
    v_buf: Vec<u8>,
    a_buf: Vec<u8>,
}

impl WebmFrames {
    /// Demuxes `bytes`, validates metadata against `limits`, and opens a `libvpx` VP9 decoder.
    pub(crate) fn open(
        bytes: Arc<[u8]>,
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedWebmSequence, WebmError> {
        let src_limits = if scaled {
            limits.for_source_decode()
        } else {
            limits
        };
        let demuxed = demux(&bytes, src_limits, limits.first_frame_only())?;
        let lib = abi::load()?;
        let (w, h) = (demuxed.header.track.width, demuxed.header.track.height);
        let color_dec = VpxDecoder::new(Arc::clone(&lib), w, h)?;
        let gamut = if demuxed.header.track.primaries == Some(12) {
            ColorGamut::DisplayP3
        } else {
            ColorGamut::Srgb
        };
        Ok(OpenedWebmSequence {
            frames: Self {
                bytes,
                demuxed,
                limits: src_limits,
                color_dec,
                alpha_dec: None,
                lib,
                packet_idx: 0,
                visible_idx: 0,
                ended: false,
                y_buf: Vec::new(),
                u_buf: Vec::new(),
                v_buf: Vec::new(),
                a_buf: Vec::new(),
            },
            size: (w, h),
            gamut,
            plays: None,
        })
    }

    /// Convenience wrapper for callers holding a borrowed slice (such as still/first-frame loads).
    pub(crate) fn open_slice(
        bytes: &[u8],
        limits: ImageLimits,
        scaled: bool,
    ) -> Result<OpenedWebmSequence, WebmError> {
        Self::open(Arc::from(bytes), limits, scaled)
    }

    /// Returns the pre-scanned per-visible-frame delays (in milliseconds) without decoding frames.
    #[cfg_attr(not(any(feature = "animated", test)), allow(dead_code))]
    pub(crate) fn scan_delays_ms(&self) -> Option<Vec<f64>> {
        Some(self.demuxed.visible_delays_ms.clone())
    }

    /// Decodes and returns the next visible straight-alpha RGBA8 frame.
    pub(crate) fn next_frame(&mut self) -> Option<Result<WebmSeqFrame, WebmError>> {
        if self.ended {
            return None;
        }
        while self.packet_idx < self.demuxed.packets.len() {
            let idx = self.packet_idx;
            self.packet_idx += 1;
            let color_range = self.demuxed.packets[idx].color.clone();
            let alpha_range = self.demuxed.packets[idx].alpha.clone();

            let color_img = match self
                .color_dec
                .decode_packet(&self.bytes[color_range], self.limits)
            {
                Ok(img) => img,
                Err(err) => {
                    self.ended = true;
                    return Some(Err(err));
                }
            };

            let alpha_img = if let Some(ar) = alpha_range {
                if self.alpha_dec.is_none() {
                    let t = &self.demuxed.header.track;
                    match VpxDecoder::new(Arc::clone(&self.lib), t.width, t.height) {
                        Ok(dec) => self.alpha_dec = Some(dec),
                        Err(err) => {
                            self.ended = true;
                            return Some(Err(err));
                        }
                    }
                }
                let dec = self.alpha_dec.as_mut()?;
                match dec.decode_packet(&self.bytes[ar], self.limits) {
                    Ok(img) => img,
                    Err(err) => {
                        self.ended = true;
                        return Some(Err(err));
                    }
                }
            } else {
                None
            };

            let Some(color_ptr) = color_img else {
                // Invisible alt-ref frame: keep feeding subsequent packets.
                continue;
            };

            let res = self.convert_pair(color_ptr, alpha_img);
            if res.is_err() {
                self.ended = true;
            }
            return Some(res);
        }
        self.ended = true;
        None
    }

    fn convert_pair(
        &mut self,
        color_ptr: *const VpxImage,
        alpha_ptr: Option<*const VpxImage>,
    ) -> Result<WebmSeqFrame, WebmError> {
        // SAFETY: `color_ptr` was returned non-null by `vpx_codec_get_frame` on `self.color_dec`
        // and remains valid until the next `decode_packet` or `Drop`.
        let img = unsafe { &*color_ptr };
        let (dw, dh, _) = checked_rgba_bytes_with(img.d_w, img.d_h, self.limits)?;
        if dw > img.w || dh > img.h {
            return Err(WebmError::InvalidInput(
                "VP9 display dimensions exceed stored plane dimensions".into(),
            ));
        }
        let (x_shift, y_shift, high_bd) = match img.fmt {
            VPX_IMG_FMT_I420 | VPX_IMG_FMT_YV12 => (1, 1, false),
            VPX_IMG_FMT_I422 => (1, 0, false),
            VPX_IMG_FMT_I444 => (0, 0, false),
            VPX_IMG_FMT_I440 => (0, 1, false),
            VPX_IMG_FMT_I42016 => (1, 1, true),
            VPX_IMG_FMT_I42216 => (1, 0, true),
            VPX_IMG_FMT_I44416 => (0, 0, true),
            VPX_IMG_FMT_I44016 => (0, 1, true),
            other => {
                return Err(WebmError::InvalidInput(format!(
                    "unsupported VP9 pixel format {other:#x}"
                )));
            }
        };
        let bit_depth = if high_bd { img.bit_depth } else { 8 };
        if !matches!(bit_depth, 8 | 10 | 12) || (high_bd && bit_depth == 8) {
            return Err(WebmError::InvalidInput(format!(
                "unsupported VP9 bit depth {bit_depth}"
            )));
        }
        let bps = if high_bd { 2 } else { 1 };
        let cw = (dw + ((1u32 << x_shift) - 1)) >> x_shift;
        let ch = (dh + ((1u32 << y_shift) - 1)) >> y_shift;

        // SAFETY: `img.planes` and `img.stride` come from a live `vpx_image_t` with `d_w <= w` and
        // `d_h <= h`; `copy_plane` validates non-null pointer, positive stride, and `isize::MAX`.
        unsafe {
            copy_plane(img.planes[VPX_PLANE_Y], img.stride[VPX_PLANE_Y], dw, dh, bps, &mut self.y_buf)?;
            copy_plane(img.planes[VPX_PLANE_U], img.stride[VPX_PLANE_U], cw, ch, bps, &mut self.u_buf)?;
            copy_plane(img.planes[VPX_PLANE_V], img.stride[VPX_PLANE_V], cw, ch, bps, &mut self.v_buf)?;
        }

        let alpha_bd = if let Some(aptr) = alpha_ptr {
            // SAFETY: `aptr` was returned non-null by `vpx_codec_get_frame` on `self.alpha_dec`.
            let aimg = unsafe { &*aptr };
            if aimg.d_w != dw || aimg.d_h != dh {
                return Err(WebmError::InvalidInput(
                    "VP9 alpha frame dimensions do not match color frame".into(),
                ));
            }
            if aimg.d_w > aimg.w || aimg.d_h > aimg.h {
                return Err(WebmError::InvalidInput(
                    "VP9 alpha display dimensions exceed stored plane dimensions".into(),
                ));
            }
            let a_high = (aimg.fmt & VPX_IMG_FMT_HIGHBITDEPTH) != 0;
            let abd = if a_high { aimg.bit_depth } else { 8 };
            if !matches!(abd, 8 | 10 | 12) || (a_high && abd == 8) {
                return Err(WebmError::InvalidInput(format!(
                    "unsupported VP9 alpha bit depth {abd}"
                )));
            }
            let abps = if a_high { 2 } else { 1 };
            // SAFETY: `aimg.planes[VPX_PLANE_Y]` is the live alpha frame's Y plane.
            unsafe {
                copy_plane(
                    aimg.planes[VPX_PLANE_Y],
                    aimg.stride[VPX_PLANE_Y],
                    dw,
                    dh,
                    abps,
                    &mut self.a_buf,
                )?;
            }
            Some(abd)
        } else {
            None
        };

        let track = &self.demuxed.header.track;
        let matrix = ColorMatrix::resolve(img.cs, track.matrix_coefficients, dw, dh);
        let full_range = matrix == ColorMatrix::Srgb
            || img.range == VPX_CR_FULL_RANGE
            || track.full_range.unwrap_or(false);

        let yuv = YuvFrame {
            width: dw,
            height: dh,
            bit_depth,
            x_shift,
            y_shift,
            matrix,
            full_range,
            y: &self.y_buf,
            u: &self.u_buf,
            v: &self.v_buf,
        };
        let alpha = alpha_bd.map(|bd| AlphaPlane {
            bit_depth: bd,
            data: &self.a_buf,
        });
        let rgba = yuv_to_rgba8(&yuv, alpha.as_ref(), self.limits)?;
        let (canvas_w, canvas_h) = (track.width, track.height);
        let rgba = fit_to_canvas(dw, dh, rgba, canvas_w, canvas_h, self.limits)?;

        let delay_ms = self
            .demuxed
            .visible_delays_ms
            .get(self.visible_idx)
            .copied()
            .unwrap_or(FALLBACK_DELAY_MS);
        self.visible_idx += 1;

        Ok(WebmSeqFrame {
            width: canvas_w,
            height: canvas_h,
            rgba,
            delay_ms,
        })
    }
}

/// Copies `height` active rows of `width * bps` bytes from a strided `libvpx` plane into `dst`
/// without ever slicing inter-row stride padding.
///
/// # Safety
/// When non-null and `stride > 0`, `ptr` must point to a readable `libvpx` plane covering at least
/// `(height - 1) * stride + width * bps` bytes.
unsafe fn copy_plane(
    ptr: *const u8,
    stride: c_int,
    width: u32,
    height: u32,
    bps: usize,
    dst: &mut Vec<u8>,
) -> Result<(), WebmError> {
    if ptr.is_null() {
        return Err(WebmError::InvalidInput("VP9 plane pointer is null".into()));
    }
    let stride = usize::try_from(stride)
        .map_err(|_| WebmError::InvalidInput("VP9 plane stride is negative".into()))?;
    let (row_bytes, _) = checked_plane_len(width, height, stride, bps)?;
    let total = row_bytes
        .checked_mul(height as usize)
        .ok_or_else(|| WebmError::InvalidInput("VP9 plane size overflow".into()))?;
    dst.clear();
    if dst.capacity() < total {
        dst.try_reserve_exact(total)
            .map_err(|_| WebmError::OverBudget { width, height })?;
    }
    for row in 0..height as usize {
        // SAFETY: `checked_plane_len` verified `(height - 1) * stride + row_bytes <= isize::MAX`
        // and caller guarantees `ptr` spans the full plane; only active `row_bytes` are sliced.
        let src = unsafe { std::slice::from_raw_parts(ptr.add(row * stride), row_bytes) };
        dst.extend_from_slice(src);
    }
    Ok(())
}
