//! Windows Imaging Component (WIC) fallback AVIF still decoder.
//!
//! Used on Windows when neither `dav1d.dll` nor `heif.dll` (with AV1) is available. Succeeds
//! when the Microsoft Store AV1 Video Extension is installed; otherwise `CreateDecoderFromStream`
//! returns `WINCODEC_ERR_COMPONENTNOTFOUND`, `WINCODEC_ERR_UNKNOWNIMAGEFORMAT`, or (from
//! Windows' built-in WIC AVIF stub when the extension is absent)
//! `WINCODEC_ERR_COMPONENTINITIALIZEFAILURE` (`0x88982F8B`), mapped to
//! [`BackendError::Unavailable`].
#![allow(unsafe_code)]

use std::ffi::c_void;
use std::mem::size_of;
use std::ptr;
use std::sync::OnceLock;

use rune_core::com::{ComInterface, ComPtr, Guid, HResult, IUnknown, IUnknownVtbl, co_create};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CO_MTA_USAGE_COOKIE, CoIncrementMTAUsage,
};

use super::super::checked_rgba_bytes_with;
use super::super::color::NclxColor;
use super::super::limits::too_large;
use super::dynlib::DynLib;
use super::{BackendError, DecodedAvif, invalid};
use crate::{ColorGamut, ImageLimits};

/// `CLSID_WICImagingFactory2` (`wincodec.h`).
const CLSID_WIC_IMAGING_FACTORY_2: Guid = Guid::from_values(
    0x317d_06e8,
    0x5f24,
    0x433d,
    [0xbd, 0xf7, 0x79, 0xce, 0x68, 0xd8, 0xab, 0xc2],
);
/// `GUID_WICPixelFormat32bppRGBA` (straight-alpha `[R, G, B, A]`, `wincodec.h`).
const GUID_WIC_PIXEL_FORMAT_32BPP_RGBA: Guid = Guid::from_values(
    0xf5c7_ad2d,
    0x6a8d,
    0x43dd,
    [0xa7, 0xa8, 0xa2, 0x99, 0x35, 0x26, 0x1a, 0xe9],
);

const WIC_DECODE_METADATA_CACHE_ON_DEMAND: u32 = 0;
const WIC_BITMAP_DITHER_TYPE_NONE: u32 = 0;
const WIC_BITMAP_PALETTE_TYPE_MEDIAN_CUT: u32 = 1;

const WINCODEC_ERR_UNKNOWNIMAGEFORMAT: i32 = 0x8898_2F07_u32 as i32;
const WINCODEC_ERR_COMPONENTNOTFOUND: i32 = 0x8898_2F50_u32 as i32;
const WINCODEC_ERR_COMPONENTINITIALIZEFAILURE: i32 = 0x8898_2F8B_u32 as i32;

#[repr(C)]
#[allow(dead_code)]
struct WicImagingFactoryVtbl {
    base: IUnknownVtbl,
    _create_decoder_from_filename: *const c_void,
    create_decoder_from_stream: unsafe extern "system" fn(
        this: *mut c_void,
        stream: *mut c_void,
        vendor: *const Guid,
        metadata_options: u32,
        decoder: *mut *mut c_void,
    ) -> HResult,
    _pad0: [*const c_void; 5],
    create_format_converter:
        unsafe extern "system" fn(this: *mut c_void, converter: *mut *mut c_void) -> HResult,
    _pad1: [*const c_void; 17],
}

#[repr(C)]
#[allow(dead_code)]
struct WicBitmapDecoderVtbl {
    base: IUnknownVtbl,
    _pad: [*const c_void; 9],
    get_frame_count: unsafe extern "system" fn(this: *mut c_void, count: *mut u32) -> HResult,
    get_frame: unsafe extern "system" fn(
        this: *mut c_void,
        index: u32,
        frame: *mut *mut c_void,
    ) -> HResult,
}

#[repr(C)]
#[allow(dead_code)]
struct WicBitmapFrameDecodeVtbl {
    base: IUnknownVtbl,
    get_size:
        unsafe extern "system" fn(this: *mut c_void, width: *mut u32, height: *mut u32) -> HResult,
    _rest: [*const c_void; 7],
}

#[repr(C)]
#[allow(dead_code)]
struct WicFormatConverterVtbl {
    base: IUnknownVtbl,
    _source_head: [*const c_void; 4],
    copy_pixels: unsafe extern "system" fn(
        this: *mut c_void,
        rect: *const c_void,
        stride: u32,
        buffer_size: u32,
        buffer: *mut u8,
    ) -> HResult,
    initialize: unsafe extern "system" fn(
        this: *mut c_void,
        source: *mut c_void,
        dst_format: *const Guid,
        dither: u32,
        palette: *mut c_void,
        alpha_threshold_percent: f64,
        palette_translate: u32,
    ) -> HResult,
    _can_convert: *const c_void,
}

const _: () = {
    assert!(size_of::<WicImagingFactoryVtbl>() == 28 * size_of::<usize>());
    assert!(size_of::<WicBitmapDecoderVtbl>() == 14 * size_of::<usize>());
    assert!(size_of::<WicBitmapFrameDecodeVtbl>() == 11 * size_of::<usize>());
    assert!(size_of::<WicFormatConverterVtbl>() == 10 * size_of::<usize>());
};

struct WicImagingFactory;
// SAFETY: `WicImagingFactoryVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IWICImagingFactory` (`wincodec.h`, 28 slots).
unsafe impl ComInterface for WicImagingFactory {
    type Vtbl = WicImagingFactoryVtbl;
    const IID: Guid = Guid::from_u128(0xec5e_c8a9_c395_4314_9c77_54d7_a935_ff70);
}

struct WicBitmapDecoder;
// SAFETY: `WicBitmapDecoderVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IWICBitmapDecoder` (`wincodec.h`, 14 slots).
unsafe impl ComInterface for WicBitmapDecoder {
    type Vtbl = WicBitmapDecoderVtbl;
    const IID: Guid = Guid::from_u128(0x9edd_e9e7_8dee_47ea_99df_e6fa_f2ed_44bf);
}

struct WicBitmapFrameDecode;
// SAFETY: `WicBitmapFrameDecodeVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IWICBitmapFrameDecode` (`wincodec.h`, 11 slots).
unsafe impl ComInterface for WicBitmapFrameDecode {
    type Vtbl = WicBitmapFrameDecodeVtbl;
    const IID: Guid = Guid::from_u128(0x3b16_811b_6a43_4ec9_a813_3d93_0c13_b940);
}

struct WicFormatConverter;
// SAFETY: `WicFormatConverterVtbl` embeds `IUnknownVtbl` at offset 0 and matches
// `IID_IWICFormatConverter` (`wincodec.h`, 10 slots).
unsafe impl ComInterface for WicFormatConverter {
    type Vtbl = WicFormatConverterVtbl;
    const IID: Guid = Guid::from_u128(0x0000_0301_a8f2_4877_ba0a_fd2b_6645_fb94);
}

type ShCreateMemStreamFn =
    unsafe extern "system" fn(p_init: *const u8, cb_init: u32) -> *mut c_void;

struct Shlwapi {
    _lib: DynLib,
    create_mem_stream: ShCreateMemStreamFn,
}

fn shlwapi() -> Result<&'static Shlwapi, String> {
    static LIB: OnceLock<Result<Shlwapi, String>> = OnceLock::new();
    LIB.get_or_init(|| {
        let lib = DynLib::open_system(c"shlwapi.dll")?;
        // SAFETY: `SHCreateMemStream` matches `shlwapi.h` (`IStream *SHCreateMemStream(const BYTE *, UINT)`),
        // and `lib` stays pinned inside `Shlwapi`.
        let create_mem_stream = unsafe { lib.sym_req(c"SHCreateMemStream") }?;
        Ok(Shlwapi {
            _lib: lib,
            create_mem_stream,
        })
    })
    .as_ref()
    .map_err(Clone::clone)
}

fn ensure_com_mta() -> Result<(), String> {
    static MTA: OnceLock<Result<(), String>> = OnceLock::new();
    MTA.get_or_init(|| {
        let mut cookie: CO_MTA_USAGE_COOKIE = ptr::null_mut();
        // SAFETY: `CoIncrementMTAUsage` is thread-safe, leaves the calling thread's own COM
        // apartment untouched, and anchors the process MTA; the cookie is kept for process lifetime.
        let hr = HResult(unsafe { CoIncrementMTAUsage(&raw mut cookie) });
        hr.ok()
            .map_err(|e| format!("CoIncrementMTAUsage failed: {e}"))
    })
    .clone()
}

fn wic_unavailable(step: &str, hr: HResult) -> BackendError {
    BackendError::Unavailable(format!(
        "WIC AV1 codec not installed ({step}: {hr}; install Microsoft AV1 Video Extension)"
    ))
}

fn map_wic_err(step: &str, hr: HResult) -> BackendError {
    if hr.0 == HResult::E_OUTOFMEMORY.0 {
        BackendError::Fatal(too_large())
    } else if hr.0 == WINCODEC_ERR_COMPONENTNOTFOUND || hr.0 == WINCODEC_ERR_UNKNOWNIMAGEFORMAT {
        wic_unavailable(step, hr)
    } else {
        BackendError::Fatal(invalid(&format!("WIC {step} failed: {hr}")))
    }
}

fn map_wic_create_decoder_err(hr: HResult) -> BackendError {
    if hr.0 == WINCODEC_ERR_COMPONENTINITIALIZEFAILURE {
        wic_unavailable("CreateDecoderFromStream", hr)
    } else {
        map_wic_err("CreateDecoderFromStream", hr)
    }
}

/// Decodes an AVIF still via Windows Imaging Component into straight-alpha RGBA8 under `limits`.
pub(super) fn decode_avif(bytes: &[u8], limits: ImageLimits) -> Result<DecodedAvif, BackendError> {
    if bytes.is_empty() {
        return Err(BackendError::Fatal(invalid("empty AVIF input")));
    }
    let len_u32 = u32::try_from(bytes.len()).map_err(|_| BackendError::Fatal(too_large()))?;
    ensure_com_mta().map_err(BackendError::Unavailable)?;
    let shl = shlwapi().map_err(BackendError::Unavailable)?;

    // SAFETY: Process MTA is anchored above; `CLSID_WIC_IMAGING_FACTORY_2` supports
    // `IID_IWICImagingFactory` in-process.
    let factory = unsafe {
        co_create::<WicImagingFactory>(&CLSID_WIC_IMAGING_FACTORY_2, CLSCTX_INPROC_SERVER)
    }
    .map_err(|hr| BackendError::Unavailable(format!("WIC factory unavailable: {hr}")))?;

    // SAFETY: `bytes` is valid for `len_u32` readable bytes; `SHCreateMemStream` copies the bytes
    // into an owned `IStream` (which inherits `IUnknown`) or returns NULL on OOM.
    let stream_raw = unsafe { (shl.create_mem_stream)(bytes.as_ptr(), len_u32) };
    // SAFETY: `SHCreateMemStream` transfers one owned `IStream` reference on non-null return.
    let stream = unsafe { ComPtr::<IUnknown>::from_raw(stream_raw) }
        .ok_or_else(|| BackendError::Fatal(too_large()))?;

    let mut decoder_raw = ptr::null_mut();
    // SAFETY: `factory` and `stream` are live COM pointers; `decoder_raw` is writable storage.
    let hr = unsafe {
        (factory.vtbl().create_decoder_from_stream)(
            factory.as_raw(),
            stream.as_raw(),
            ptr::null(),
            WIC_DECODE_METADATA_CACHE_ON_DEMAND,
            &raw mut decoder_raw,
        )
    };
    if hr.is_err() {
        return Err(map_wic_create_decoder_err(hr));
    }
    // SAFETY: `CreateDecoderFromStream` succeeded and transferred one owned reference.
    let decoder = unsafe { ComPtr::<WicBitmapDecoder>::from_raw(decoder_raw) }
        .ok_or_else(|| BackendError::Fatal(invalid("WIC returned null decoder")))?;

    let mut frame_count: u32 = 0;
    // SAFETY: `decoder` is live and `frame_count` is writable storage.
    let hr = unsafe { (decoder.vtbl().get_frame_count)(decoder.as_raw(), &raw mut frame_count) };
    if hr.is_err() {
        return Err(map_wic_err("GetFrameCount", hr));
    }
    if frame_count == 0 {
        return Err(BackendError::Fatal(invalid("AVIF contains no frames")));
    }

    let mut frame_raw = ptr::null_mut();
    // SAFETY: `decoder` is live and `frame_count > 0`.
    let hr = unsafe { (decoder.vtbl().get_frame)(decoder.as_raw(), 0, &raw mut frame_raw) };
    if hr.is_err() {
        return Err(map_wic_err("GetFrame", hr));
    }
    // SAFETY: `GetFrame` succeeded and transferred one owned reference.
    let frame = unsafe { ComPtr::<WicBitmapFrameDecode>::from_raw(frame_raw) }
        .ok_or_else(|| BackendError::Fatal(invalid("WIC returned null frame")))?;

    let mut raw_w: u32 = 0;
    let mut raw_h: u32 = 0;
    // SAFETY: `frame` is live and both out-parameters are writable storage.
    let hr = unsafe { (frame.vtbl().get_size)(frame.as_raw(), &raw mut raw_w, &raw mut raw_h) };
    if hr.is_err() {
        return Err(map_wic_err("GetSize", hr));
    }
    let (width, height, byte_len) = checked_rgba_bytes_with(raw_w as usize, raw_h as usize, limits)
        .map_err(BackendError::Fatal)?;
    let stride = width
        .checked_mul(4)
        .ok_or_else(|| BackendError::Fatal(too_large()))?;
    let buf_len = u32::try_from(byte_len).map_err(|_| BackendError::Fatal(too_large()))?;

    let mut conv_raw = ptr::null_mut();
    // SAFETY: `factory` is live and `conv_raw` is writable storage.
    let hr =
        unsafe { (factory.vtbl().create_format_converter)(factory.as_raw(), &raw mut conv_raw) };
    if hr.is_err() {
        return Err(map_wic_err("CreateFormatConverter", hr));
    }
    // SAFETY: `CreateFormatConverter` succeeded and transferred one owned reference.
    let conv = unsafe { ComPtr::<WicFormatConverter>::from_raw(conv_raw) }
        .ok_or_else(|| BackendError::Fatal(invalid("WIC returned null format converter")))?;

    let dst_format = GUID_WIC_PIXEL_FORMAT_32BPP_RGBA;
    // SAFETY: `conv` and `frame` (`IWICBitmapFrameDecode` inherits `IWICBitmapSource`) are live,
    // and `dst_format` is a live local `Guid`.
    let hr = unsafe {
        (conv.vtbl().initialize)(
            conv.as_raw(),
            frame.as_raw(),
            &raw const dst_format,
            WIC_BITMAP_DITHER_TYPE_NONE,
            ptr::null_mut(),
            0.0,
            WIC_BITMAP_PALETTE_TYPE_MEDIAN_CUT,
        )
    };
    if hr.is_err() {
        return Err(map_wic_err("IWICFormatConverter::Initialize", hr));
    }

    let mut pixels = Vec::new();
    pixels
        .try_reserve_exact(byte_len)
        .map_err(|_| BackendError::Fatal(too_large()))?;
    // SAFETY: `conv` is initialized to `GUID_WIC_PIXEL_FORMAT_32BPP_RGBA` over the `width × height`
    // frame, `width >= 1`, `height >= 1`, and `pixels` has spare capacity for
    // `buf_len == byte_len == height * stride` writable bytes (no `&mut [u8]` is formed).
    // `IWICBitmapSource::CopyPixels` takes a raw `*mut u8` destination without reading it.
    let hr = unsafe {
        (conv.vtbl().copy_pixels)(
            conv.as_raw(),
            ptr::null(),
            stride,
            buf_len,
            pixels.as_mut_ptr(),
        )
    };
    if hr.is_err() {
        return Err(map_wic_err("CopyPixels", hr));
    }
    // SAFETY: `CopyPixels` succeeded with `prc = NULL` (full `width × height` frame), 4 bytes per
    // pixel (`32bppRGBA`), and tightly packed `stride == width * 4` (`0` padding bytes), so all
    // `byte_len == height * stride` bytes within `pixels`'s reserved capacity are initialized.
    unsafe { pixels.set_len(byte_len) };
    Ok(DecodedAvif {
        width,
        height,
        pixels,
        color_applied: false,
        orientation_applied: false,
        gamut: ColorGamut::Srgb,
        cicp: NclxColor::UNSPECIFIED,
    })
}

#[cfg(test)]
#[deny(unsafe_code)]
mod tests {
    use super::*;

    const POST_CREATE_STEPS: [&str; 6] = [
        "GetFrameCount",
        "GetFrame",
        "GetSize",
        "CreateFormatConverter",
        "IWICFormatConverter::Initialize",
        "CopyPixels",
    ];

    #[test]
    fn create_decoder_maps_missing_codec_and_init_failure_to_unavailable() {
        for code in [
            WINCODEC_ERR_COMPONENTNOTFOUND,
            WINCODEC_ERR_UNKNOWNIMAGEFORMAT,
            WINCODEC_ERR_COMPONENTINITIALIZEFAILURE,
        ] {
            match map_wic_create_decoder_err(HResult(code)) {
                BackendError::Unavailable(msg) => {
                    assert!(msg.contains("CreateDecoderFromStream"), "missing step in {msg}");
                    assert!(
                        crate::avif::is_codec_unavailable(&super::super::codec_unavailable(&msg)),
                        "expected codec_unavailable match for {code:#010x}: {msg}"
                    );
                }
                BackendError::Fatal(err) => {
                    panic!("expected Unavailable for {code:#010x}, got Fatal({err:?})");
                }
            }
        }
    }

    #[test]
    fn post_creation_steps_treat_init_failure_as_fatal() {
        for step in POST_CREATE_STEPS {
            assert!(
                matches!(
                    map_wic_err(step, HResult(WINCODEC_ERR_COMPONENTINITIALIZEFAILURE)),
                    BackendError::Fatal(_)
                ),
                "expected Fatal for {step} on WINCODEC_ERR_COMPONENTINITIALIZEFAILURE"
            );
        }
    }

    #[test]
    fn oom_and_bad_header_remain_fatal() {
        match map_wic_create_decoder_err(HResult::E_OUTOFMEMORY) {
            BackendError::Fatal(err) => assert_eq!(err, too_large()),
            BackendError::Unavailable(msg) => panic!("expected Fatal(too_large), got {msg}"),
        }
        for step in POST_CREATE_STEPS {
            match map_wic_err(step, HResult::E_OUTOFMEMORY) {
                BackendError::Fatal(err) => assert_eq!(err, too_large(), "{step}"),
                BackendError::Unavailable(msg) => {
                    panic!("{step}: expected Fatal(too_large), got {msg}");
                }
            }
        }
        const WINCODEC_ERR_BADHEADER: i32 = 0x8898_2F61_u32 as i32;
        assert!(matches!(
            map_wic_create_decoder_err(HResult(WINCODEC_ERR_BADHEADER)),
            BackendError::Fatal(_)
        ));
    }
}
