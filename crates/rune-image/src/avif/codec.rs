//! Direct native AVIF decoder built on `rune-avif-parse` and `rav1d`, with safe-Rust YUV conversion.
//!
//! Enforces the caller's [`ImageLimits`] in three layers:
//! 1. Before opening `rav1d`: rejects zero-pixel budgets (since `0` disables `frame_size_limit`).
//! 2. Inside `rav1d`: sets `Dav1dSettings::frame_size_limit` so oversized primary or alpha frames
//!    fail with `ERANGE` before `rav1d` allocates frame planes.
//! 3. After decoding each frame: validates dimensions and checked RGBA8 byte size before calling
//!    `Vec::try_reserve_exact`, converting straight into the final RGBA8 buffer with no intermediate
//!    full-frame RGB/RGBA16 allocation.
#![allow(unsafe_code)]

use std::ffi::c_int;
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};

use rav1d::Dav1dResult;
use rav1d::include::dav1d::data::Dav1dData;
use rav1d::include::dav1d::dav1d::{Dav1dContext, Dav1dLogger, Dav1dSettings};
use rav1d::include::dav1d::picture::Dav1dPicture;
use rav1d::src::lib::{
    dav1d_close, dav1d_data_create, dav1d_data_unref, dav1d_default_settings, dav1d_get_picture,
    dav1d_open, dav1d_picture_unref, dav1d_send_data,
};

use super::limits::too_large;
use crate::{ImageError, ImageLimits};

mod convert;
mod picture;

use convert::{apply_alpha, picture_to_rgba};
use picture::seq_hdr;

#[cold]
#[inline(never)]
fn invalid(msg: &str) -> ImageError { ImageError(format!("AVIF: {msg}")) }

/// Wraps a parser, decoder or YUV conversion failure; outlined so the decode paths keep no formatting code.
#[cold]
#[inline(never)]
fn avif_err(e: &dyn std::fmt::Display) -> ImageError { ImageError(format!("AVIF: {e}")) }

/// Decodes an AVIF still to straight-alpha RGBA8 under `limits`.
pub(super) fn decode_avif(bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let frame_size_limit = limits.rav1d_frame_size_limit().ok_or_else(too_large)?;
    let parse_limits = rune_avif_parse::ParseLimits::new().with_ignore_oversized_icc(true);
    let mut avif = rune_avif_parse::read_avif_with_limits(bytes, parse_limits).map_err(|e| avif_err(&e))?;
    if avif.file_type.major_brand == rune_avif_parse::FourCc::AVIS {
        return Err(invalid("animated AVIF is not supported"));
    }
    if avif.file_type.major_brand != rune_avif_parse::FourCc::AVIF {
        return Err(invalid("ftyp major brand must be avif"));
    }
    if avif.grid.is_some() || avif.alpha_grid.is_some() {
        return Err(invalid("grid-based AVIF collage is not supported"));
    }
    if avif.primary_item_type != Some(rune_avif_parse::FourCc::AV01) {
        return Err(invalid("primary_item_id missing or type is not av01 in iinf box"));
    }

    let mut decoder = Rav1dDecoder::open(frame_size_limit)?;
    let primary_av1 = std::mem::take(&mut avif.primary_item);
    let primary = decoder.decode_still(&primary_av1)?;
    let color_mc = seq_hdr(primary).map(|h| h.mtrx);
    let (w, h, mut pixels) = picture_to_rgba(primary, limits)?;
    drop(primary_av1);

    if let Some(alpha_av1) = avif.alpha_item.take() {
        let alpha = decoder.decode_still(&alpha_av1)?;
        apply_alpha(alpha, w, h, &mut pixels, color_mc, avif.premultiplied_alpha)?;
    }
    Ok((w, h, pixels))
}

#[cfg(test)]
pub(super) fn decode_av1_frame_with_limit(av1_bytes: &[u8], limits: ImageLimits) -> Result<(u32, u32, Vec<u8>), ImageError> {
    let frame_size_limit = limits.rav1d_frame_size_limit().ok_or_else(too_large)?;
    let mut decoder = Rav1dDecoder::open(frame_size_limit)?;
    let pic = decoder.decode_still(av1_bytes)?;
    picture_to_rgba(pic, limits)
}

struct Rav1dDecoder {
    ctx: Option<Dav1dContext>,
    picture: Option<Dav1dPicture>,
}

impl Rav1dDecoder {
    fn open(frame_size_limit: u32) -> Result<Self, ImageError> {
        if frame_size_limit == 0 {
            return Err(too_large());
        }
        let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(32);
        let mut settings = MaybeUninit::<Dav1dSettings>::uninit();
        // SAFETY: `settings` points to valid uninitialized storage for `Dav1dSettings`, which
        // `dav1d_default_settings` completely initializes.
        let settings = unsafe {
            dav1d_default_settings(NonNull::from(&mut settings).cast());
            settings.assume_init_mut()
        };
        settings.n_threads = threads.min(256) as c_int;
        settings.max_frame_delay = 1;
        settings.apply_grain = 1;
        settings.frame_size_limit = frame_size_limit;
        // SAFETY: A `None` callback disables logging without calling any callback function.
        settings.logger = unsafe { Dav1dLogger::new(None, None) };

        let mut ctx = None;
        // SAFETY: Both pointers are valid, non-null, and live for the duration of `dav1d_open`.
        let res = unsafe { dav1d_open(Some(NonNull::from(&mut ctx)), Some(NonNull::from(settings))) };
        check_rav1d(res)?;
        if ctx.is_none() {
            return Err(invalid("rav1d failed to initialize decoder context"));
        }
        Ok(Self { ctx, picture: None })
    }

    /// Decodes a single AVIF item (one AV1 temporal unit) and keeps its final picture alive until
    /// the next decode call or drop.
    fn decode_still(&mut self, av1_data: &[u8]) -> Result<&Dav1dPicture, ImageError> {
        if av1_data.is_empty() {
            return Err(invalid("empty AV1 bitstream"));
        }
        if let Some(old) = &mut self.picture {
            // SAFETY: `old` was returned by `dav1d_get_picture` and has not yet been unref'd.
            unsafe { dav1d_picture_unref(Some(NonNull::from(old))) };
            self.picture = None;
        }
        let ctx = self.ctx.ok_or_else(|| invalid("decoder closed"))?;
        let pic = decode_temporal_unit(ctx, av1_data)?;
        Ok(self.picture.insert(pic))
    }
}

impl Drop for Rav1dDecoder {
    fn drop(&mut self) {
        if let Some(pic) = &mut self.picture {
            // SAFETY: `pic` was produced by `dav1d_get_picture` and is unref'd once here.
            unsafe { dav1d_picture_unref(Some(NonNull::from(pic))) };
        }
        // SAFETY: `self.ctx` came from `dav1d_open` (or is `None`) and is closed once here.
        unsafe { dav1d_close(Some(NonNull::from(&mut self.ctx))) };
    }
}

/// Feeds one AV1 temporal unit to `ctx` and returns the final decoded layer picture.
fn decode_temporal_unit(ctx: Dav1dContext, av1_data: &[u8]) -> Result<Dav1dPicture, ImageError> {
    let mut data = Dav1dData::default();
    let mut last_pic: Option<Dav1dPicture> = None;

    let send_res = (|| -> Result<(), ImageError> {
        // SAFETY: `data` is a valid default-initialized `Dav1dData`; `dav1d_data_create`
        // allocates `av1_data.len()` writable bytes and returns null on failure.
        let buf = unsafe { dav1d_data_create(Some(NonNull::from(&mut data)), av1_data.len()) };
        let Some(buf) = NonNull::new(buf) else {
            return Err(too_large());
        };
        // SAFETY: `buf` points to a newly allocated, non-overlapping buffer of `av1_data.len()`
        // bytes owned by `data`.
        unsafe { ptr::copy_nonoverlapping(av1_data.as_ptr(), buf.as_ptr(), av1_data.len()) };

        loop {
            // SAFETY: `ctx` is an open `Dav1dContext` and `data` is valid.
            let res = unsafe { dav1d_send_data(Some(ctx), Some(NonNull::from(&mut data))) };
            if res.0 == 0 {
                return Ok(());
            }
            let mut pending = Dav1dPicture::default();
            // SAFETY: `ctx` is open and `pending` is valid default-initialized storage.
            let drain = unsafe { dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pending))) };
            if drain.0 != 0 {
                // SAFETY: `pending` is valid to unref even after a non-zero `dav1d_get_picture`.
                unsafe { dav1d_picture_unref(Some(NonNull::from(&mut pending))) };
                return check_rav1d(res);
            }
            if let Some(mut prev) = last_pic.replace(pending) {
                // SAFETY: `prev` was returned by `dav1d_get_picture` and is being discarded.
                unsafe { dav1d_picture_unref(Some(NonNull::from(&mut prev))) };
            }
        }
    })();

    // SAFETY: `dav1d_data_unref` safely releases any buffer still owned by `data`.
    unsafe { dav1d_data_unref(Some(NonNull::from(&mut data))) };
    if let Err(err) = send_res {
        if let Some(mut prev) = last_pic {
            // SAFETY: `prev` was returned by `dav1d_get_picture` and must be freed on error.
            unsafe { dav1d_picture_unref(Some(NonNull::from(&mut prev))) };
        }
        return Err(err);
    }

    loop {
        let mut pic = Dav1dPicture::default();
        // SAFETY: `ctx` is open and `pic` is valid default-initialized storage.
        let res = unsafe { dav1d_get_picture(Some(ctx), Some(NonNull::from(&mut pic))) };
        if res.0 != 0 {
            // SAFETY: `pic` is valid to unref after a non-zero `dav1d_get_picture`.
            unsafe { dav1d_picture_unref(Some(NonNull::from(&mut pic))) };
            if let Some(pic) = last_pic {
                return Ok(pic);
            }
            if res.0 == -(libc::EAGAIN as c_int) {
                return Err(invalid("no frame decoded"));
            }
            check_rav1d(res)?;
            return Err(invalid("no frame decoded"));
        }
        if let Some(mut prev) = last_pic.replace(pic) {
            // SAFETY: `prev` was returned by `dav1d_get_picture` and is superseded by `pic`.
            unsafe { dav1d_picture_unref(Some(NonNull::from(&mut prev))) };
        }
    }
}

fn check_rav1d(res: Dav1dResult) -> Result<(), ImageError> {
    if res.0 == 0 {
        Ok(())
    } else if res.0 == -(libc::ERANGE as c_int) {
        Err(too_large())
    } else {
        Err(avif_err(&format_args!("rav1d error ({})", res.0.unsigned_abs())))
    }
}