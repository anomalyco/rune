//! Runtime-loaded `libdav1d` API 7.x (`libdav1d.so.7` / `dav1d.dll`) AV1 still decoder.
//!
//! Strictly pins the `#[repr(C)]` struct definitions to `libdav1d` C API major version `7`
//! (dav1d 1.3.0+), verified via `dav1d_version_api()` (`(api >> 16) & 0xff == 7`) before passing
//! any struct across FFI. Older `.so.6` builds have different `Dav1dPicture` / `Dav1dSettings`
//! offsets and are rejected so the caller falls back cleanly to `libheif` (or WIC on Windows).
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::marker::{PhantomData, PhantomPinned};
use std::mem::MaybeUninit;
use std::ptr::{self, NonNull};
use std::sync::OnceLock;

use super::super::color::{ColorAction, NclxColor, parse_av1_seq_hdr_color, resolve_cicp};
use super::super::limits::too_large;
use super::convert::{apply_alpha, extract_alpha, picture_to_rgba};
use super::dynlib::DynLib;
use super::picture::{picture_color, seq_hdr};
use super::{BackendError, DecodedAvif, avif_err, invalid};
use crate::{ColorGamut, ImageError, ImageLimits};

/// Required `libdav1d` C API major version (`DAV1D_API_VERSION_MAJOR`, matching `libdav1d.so.7`).
const EXPECTED_API_MAJOR: c_uint = 7;

#[cfg(unix)]
const DAV1D_EAGAIN: c_int = -(libc::EAGAIN as c_int);
#[cfg(windows)]
const DAV1D_EAGAIN: c_int = -11; // MSVC UCRT `EAGAIN` (`<errno.h>`).

#[cfg(unix)]
const DAV1D_ERANGE: c_int = -(libc::ERANGE as c_int);
#[cfg(windows)]
const DAV1D_ERANGE: c_int = -34; // MSVC UCRT `ERANGE` (`<errno.h>`).

#[cfg(unix)]
const CANDIDATES: &[&CStr] = &[c"libdav1d.so.7"];

#[cfg(windows)]
const CANDIDATES: &[&CStr] = &[c"dav1d.dll", c"libdav1d-7.dll", c"libdav1d.dll"];

pub(super) type Dav1dPixelLayout = c_uint;
pub(super) const DAV1D_PIXEL_LAYOUT_I400: Dav1dPixelLayout = 0;
pub(super) const DAV1D_PIXEL_LAYOUT_I420: Dav1dPixelLayout = 1;
pub(super) const DAV1D_PIXEL_LAYOUT_I422: Dav1dPixelLayout = 2;
pub(super) const DAV1D_PIXEL_LAYOUT_I444: Dav1dPixelLayout = 3;

pub(super) type Dav1dColorPrimaries = c_uint;
pub(super) type Dav1dTransferCharacteristics = c_uint;
pub(super) type Dav1dMatrixCoefficients = c_uint;
pub(super) const DAV1D_MC_IDENTITY: Dav1dMatrixCoefficients = 0;
pub(super) const DAV1D_MC_BT709: Dav1dMatrixCoefficients = 1;
pub(super) const DAV1D_MC_UNKNOWN: Dav1dMatrixCoefficients = 2;
pub(super) const DAV1D_MC_FCC: Dav1dMatrixCoefficients = 4;
pub(super) const DAV1D_MC_BT470BG: Dav1dMatrixCoefficients = 5;
pub(super) const DAV1D_MC_BT601: Dav1dMatrixCoefficients = 6;
pub(super) const DAV1D_MC_SMPTE240: Dav1dMatrixCoefficients = 7;
pub(super) const DAV1D_MC_SMPTE_YCGCO: Dav1dMatrixCoefficients = 8;
pub(super) const DAV1D_MC_BT2020_NCL: Dav1dMatrixCoefficients = 9;
pub(super) const DAV1D_MC_BT2020_CL: Dav1dMatrixCoefficients = 10;

pub(super) type Dav1dChromaSamplePosition = c_uint;
type Dav1dInloopFilterType = c_uint;
type Dav1dDecodeFrameType = c_uint;

/// Opaque C `struct Dav1dContext`.
#[repr(C)]
struct Dav1dContext {
    _private: [u8; 0],
    _marker: PhantomData<(*mut u8, PhantomPinned)>,
}

/// Prefix of C `struct Dav1dSequenceHeader` (`dav1d/headers.h`, API 7.x).
///
/// Only `pri`, `trc`, `mtrx`, and `color_range` are read through shared pointers owned by
/// `Dav1dPicture`; every field in the full C struct has alignment `<= align_of::<c_int>()`.
#[repr(C)]
#[allow(dead_code)]
pub(super) struct Dav1dSequenceHeader {
    pub(super) profile: u8,
    pub(super) max_width: c_int,
    pub(super) max_height: c_int,
    pub(super) layout: Dav1dPixelLayout,
    pub(super) pri: Dav1dColorPrimaries,
    pub(super) trc: Dav1dTransferCharacteristics,
    pub(super) mtrx: Dav1dMatrixCoefficients,
    pub(super) chr: Dav1dChromaSamplePosition,
    pub(super) hbd: u8,
    pub(super) color_range: u8,
}

#[repr(C)]
#[allow(dead_code)]
struct Dav1dUserData {
    data: *const u8,
    r#ref: *mut c_void,
}

impl Default for Dav1dUserData {
    fn default() -> Self {
        Self {
            data: ptr::null(),
            r#ref: ptr::null_mut(),
        }
    }
}

/// C `struct Dav1dDataProps` (`dav1d/common.h`, API 7.x; `offset` is `int64_t` on all platforms).
#[repr(C)]
#[allow(dead_code)]
struct Dav1dDataProps {
    timestamp: i64,
    duration: i64,
    offset: i64,
    size: usize,
    user_data: Dav1dUserData,
}

impl Default for Dav1dDataProps {
    fn default() -> Self {
        Self {
            timestamp: 0,
            duration: 0,
            offset: 0,
            size: 0,
            user_data: Dav1dUserData::default(),
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
struct Dav1dData {
    data: *const u8,
    sz: usize,
    r#ref: *mut c_void,
    m: Dav1dDataProps,
}

impl Default for Dav1dData {
    fn default() -> Self {
        Self {
            data: ptr::null(),
            sz: 0,
            r#ref: ptr::null_mut(),
            m: Dav1dDataProps::default(),
        }
    }
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Dav1dPictureParameters {
    pub(super) w: c_int,
    pub(super) h: c_int,
    pub(super) layout: Dav1dPixelLayout,
    pub(super) bpc: c_int,
}

/// C `struct Dav1dPicture` (`dav1d/picture.h`, API 7.x, including `n_itut_t35`).
#[repr(C)]
#[allow(dead_code)]
pub(super) struct Dav1dPicture {
    pub(super) seq_hdr: Option<NonNull<Dav1dSequenceHeader>>,
    frame_hdr: *mut c_void,
    pub(super) data: [Option<NonNull<c_void>>; 3],
    pub(super) stride: [isize; 2],
    pub(super) p: Dav1dPictureParameters,
    m: Dav1dDataProps,
    content_light: *mut c_void,
    mastering_display: *mut c_void,
    itut_t35: *mut c_void,
    n_itut_t35: usize,
    reserved: [usize; 4],
    frame_hdr_ref: *mut c_void,
    seq_hdr_ref: *mut c_void,
    content_light_ref: *mut c_void,
    mastering_display_ref: *mut c_void,
    itut_t35_ref: *mut c_void,
    reserved_ref: [usize; 4],
    r#ref: *mut c_void,
    allocator_data: *mut c_void,
}

impl Default for Dav1dPicture {
    fn default() -> Self {
        Self {
            seq_hdr: None,
            frame_hdr: ptr::null_mut(),
            data: [None; 3],
            stride: [0; 2],
            p: Dav1dPictureParameters::default(),
            m: Dav1dDataProps::default(),
            content_light: ptr::null_mut(),
            mastering_display: ptr::null_mut(),
            itut_t35: ptr::null_mut(),
            n_itut_t35: 0,
            reserved: [0; 4],
            frame_hdr_ref: ptr::null_mut(),
            seq_hdr_ref: ptr::null_mut(),
            content_light_ref: ptr::null_mut(),
            mastering_display_ref: ptr::null_mut(),
            itut_t35_ref: ptr::null_mut(),
            reserved_ref: [0; 4],
            r#ref: ptr::null_mut(),
            allocator_data: ptr::null_mut(),
        }
    }
}

#[repr(C)]
#[allow(dead_code)]
struct Dav1dPicAllocator {
    cookie: *mut c_void,
    alloc_picture_callback: Option<unsafe extern "C" fn(*mut Dav1dPicture, *mut c_void) -> c_int>,
    release_picture_callback: Option<unsafe extern "C" fn(*mut Dav1dPicture, *mut c_void)>,
}

#[repr(C)]
#[allow(dead_code)]
struct Dav1dLogger {
    cookie: *mut c_void,
    // Declared as a nullable function pointer; we only assign `None` to disable logging.
    callback: Option<unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void)>,
}

/// C `struct Dav1dSettings` (`dav1d/dav1d.h`, API 7.x).
#[repr(C)]
#[allow(dead_code)]
struct Dav1dSettings {
    n_threads: c_int,
    max_frame_delay: c_int,
    apply_grain: c_int,
    operating_point: c_int,
    all_layers: c_int,
    frame_size_limit: c_uint,
    allocator: Dav1dPicAllocator,
    logger: Dav1dLogger,
    strict_std_compliance: c_int,
    output_invisible_frames: c_int,
    inloop_filters: Dav1dInloopFilterType,
    decode_frame_type: Dav1dDecodeFrameType,
    reserved: [u8; 16],
}

type VersionFn = unsafe extern "C" fn() -> *const c_char;
type VersionApiFn = unsafe extern "C" fn() -> c_uint;
type DefaultSettingsFn = unsafe extern "C" fn(*mut Dav1dSettings);
type OpenFn = unsafe extern "C" fn(*mut *mut Dav1dContext, *const Dav1dSettings) -> c_int;
type SendDataFn = unsafe extern "C" fn(*mut Dav1dContext, *mut Dav1dData) -> c_int;
type GetPictureFn = unsafe extern "C" fn(*mut Dav1dContext, *mut Dav1dPicture) -> c_int;
type CloseFn = unsafe extern "C" fn(*mut *mut Dav1dContext);
type PictureUnrefFn = unsafe extern "C" fn(*mut Dav1dPicture);
type DataCreateFn = unsafe extern "C" fn(*mut Dav1dData, usize) -> *mut u8;
type DataUnrefFn = unsafe extern "C" fn(*mut Dav1dData);

struct LibDav1d {
    _lib: DynLib,
    default_settings: DefaultSettingsFn,
    open: OpenFn,
    send_data: SendDataFn,
    get_picture: GetPictureFn,
    close: CloseFn,
    picture_unref: PictureUnrefFn,
    data_create: DataCreateFn,
    data_unref: DataUnrefFn,
}

static LIB: OnceLock<Result<LibDav1d, String>> = OnceLock::new();

fn load() -> Result<&'static LibDav1d, String> {
    LIB.get_or_init(try_load).as_ref().map_err(Clone::clone)
}

pub(super) fn is_available() -> bool {
    load().is_ok()
}

fn try_load() -> Result<LibDav1d, String> {
    let mut last_err = String::new();
    for &name in CANDIDATES {
        let lib = match DynLib::open(name) {
            Ok(lib) => lib,
            Err(err) => {
                last_err = err;
                continue;
            }
        };
        match resolve(lib) {
            Ok(table) => return Ok(table),
            Err(err) => {
                last_err = format!("{}: {err}", name.to_string_lossy());
            }
        }
    }
    Err(last_err)
}

fn resolve(lib: DynLib) -> Result<LibDav1d, String> {
    // SAFETY: `dav1d_version_api` and `dav1d_version` take no arguments and return the packed
    // C API version (`0x00XXYYZZ`) and a static NUL-terminated release version string.
    let version_api: VersionApiFn = unsafe { lib.sym_req(c"dav1d_version_api") }?;
    // SAFETY: `dav1d_version_api` takes no parameters and has no preconditions.
    let api = unsafe { version_api() };
    let major = (api >> 16) & 0xff;
    // SAFETY: `dav1d_version` returns a static NUL-terminated string in `libdav1d`.
    let version_str = unsafe { lib.sym_opt::<VersionFn>(c"dav1d_version") }
        .and_then(|f| {
            // SAFETY: `dav1d_version` takes no arguments and returns a valid static C string.
            let p = unsafe { f() };
            // SAFETY: `p` is non-null and NUL-terminated per `dav1d/dav1d.h`.
            (!p.is_null()).then(|| unsafe { CStr::from_ptr(p) }.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "unknown".into());
    if major != EXPECTED_API_MAJOR {
        return Err(format!(
            "unsupported dav1d API major {major} (version {version_str}, expected {EXPECTED_API_MAJOR})"
        ));
    }

    // SAFETY: `dav1d_version_api` confirmed C API major 7; each signature matches `dav1d/dav1d.h`,
    // `dav1d/data.h`, and `dav1d/picture.h` for API 7.x, and `lib` is retained inside `LibDav1d`.
    unsafe {
        let default_settings = lib.sym_req(c"dav1d_default_settings")?;
        let open = lib.sym_req(c"dav1d_open")?;
        let send_data = lib.sym_req(c"dav1d_send_data")?;
        let get_picture = lib.sym_req(c"dav1d_get_picture")?;
        let close = lib.sym_req(c"dav1d_close")?;
        let picture_unref = lib.sym_req(c"dav1d_picture_unref")?;
        let data_create = lib.sym_req(c"dav1d_data_create")?;
        let data_unref = lib.sym_req(c"dav1d_data_unref")?;
        Ok(LibDav1d {
            _lib: lib,
            default_settings,
            open,
            send_data,
            get_picture,
            close,
            picture_unref,
            data_create,
            data_unref,
        })
    }
}

/// Decodes a pre-validated AVIF still using runtime-loaded `libdav1d` API 7.x.
pub(super) fn decode_avif(
    mut avif: rune_avif_parse::AvifData,
    limits: ImageLimits,
    frame_size_limit: u32,
    has_icc: bool,
) -> Result<DecodedAvif, BackendError> {
    let lib = load().map_err(BackendError::Unavailable)?;
    let mut decoder = Dav1dDecoder::open(lib, frame_size_limit).map_err(BackendError::Fatal)?;
    let container_nclx = avif.nclx().map(NclxColor::from_parsed);
    let mut alpha_buf = if avif.premultiplied_alpha
        && !has_icc
        && let Some(alpha_av1) = avif.alpha_item.take()
    {
        let alpha = decoder
            .decode_still(&alpha_av1)
            .map_err(BackendError::Fatal)?;
        Some(extract_alpha(alpha, limits).map_err(BackendError::Fatal)?)
    } else {
        None
    };
    let primary_av1 = std::mem::take(&mut avif.primary_item);
    let primary = decoder
        .decode_still(&primary_av1)
        .map_err(BackendError::Fatal)?;
    let color_mc = seq_hdr(primary).map(|h| h.mtrx);
    let seq_color = picture_color(primary).or_else(|| parse_av1_seq_hdr_color(&primary_av1));
    let effective = resolve_cicp(container_nclx, seq_color);
    let cicp_override = container_nclx.map(|_| effective);
    let (transform, gamut, color_applied) = if has_icc {
        (None, ColorGamut::Srgb, false)
    } else {
        match effective.action() {
            ColorAction::SrgbFastPath => (None, ColorGamut::Srgb, true),
            ColorAction::PreserveGamut(gamut) => (None, gamut, true),
            ColorAction::Transform(tf) => (Some(tf), tf.output_gamut(), true),
        }
    };
    let premul_alpha = if transform.is_some() {
        alpha_buf.take()
    } else {
        None
    };
    let (width, height, mut pixels) =
        picture_to_rgba(primary, limits, cicp_override, transform, premul_alpha.as_ref())
            .map_err(BackendError::Fatal)?;
    drop(premul_alpha);
    drop(primary_av1);

    if let Some(alpha) = alpha_buf {
        alpha
            .apply(width, height, &mut pixels, color_mc)
            .map_err(BackendError::Fatal)?;
    } else if let Some(alpha_av1) = avif.alpha_item.take() {
        let alpha = decoder
            .decode_still(&alpha_av1)
            .map_err(BackendError::Fatal)?;
        apply_alpha(
            alpha,
            width,
            height,
            &mut pixels,
            color_mc,
            avif.premultiplied_alpha,
        )
        .map_err(BackendError::Fatal)?;
    }
    Ok(DecodedAvif {
        width,
        height,
        pixels,
        color_applied,
        orientation_applied: false,
        gamut,
        cicp: effective,
    })
}

/// Stateful `libdav1d` API 7.x decoder for animated AVIF (`avis`) sequences.
///
/// Keeps separate `Dav1dContext` instances for the colour and optional auxiliary alpha tracks so
/// inter-frame reference buffers remain isolated across sequential frames.
pub(super) struct Dav1dSequenceDecoder {
    color: Dav1dDecoder,
    alpha: Option<Dav1dDecoder>,
    color_config: Vec<u8>,
    alpha_config: Vec<u8>,
    sent_color_cfg: bool,
    sent_alpha_cfg: bool,
}

impl Dav1dSequenceDecoder {
    pub(super) fn open(
        frame_size_limit: u32,
        has_alpha: bool,
        color_config: Vec<u8>,
        alpha_config: Vec<u8>,
    ) -> Result<Self, BackendError> {
        let lib = load().map_err(BackendError::Unavailable)?;
        let color = Dav1dDecoder::open(lib, frame_size_limit).map_err(BackendError::Fatal)?;
        let alpha = if has_alpha {
            Some(Dav1dDecoder::open(lib, frame_size_limit).map_err(BackendError::Fatal)?)
        } else {
            None
        };
        Ok(Self {
            color,
            alpha,
            color_config,
            alpha_config,
            sent_color_cfg: false,
            sent_alpha_cfg: false,
        })
    }

    pub(super) fn decode_frame(
        &mut self,
        color_sample: &[u8],
        alpha_sample: Option<&[u8]>,
        container_nclx: Option<NclxColor>,
        premultiplied_alpha: bool,
        has_icc: bool,
        limits: ImageLimits,
    ) -> Result<DecodedAvif, ImageError> {
        let color_data =
            with_config_obus(color_sample, &self.color_config, &mut self.sent_color_cfg)?;
        let alpha_data = match alpha_sample {
            Some(sample) => Some(with_config_obus(
                sample,
                &self.alpha_config,
                &mut self.sent_alpha_cfg,
            )?),
            None => None,
        };
        let mut alpha_buf = if premultiplied_alpha
            && !has_icc
            && let (Some(alpha_dec), Some(alpha_av1)) = (self.alpha.as_mut(), alpha_data.as_deref())
        {
            let alpha_pic = alpha_dec.decode_still(alpha_av1)?;
            Some(extract_alpha(alpha_pic, limits)?)
        } else {
            None
        };
        let primary = self.color.decode_still(&color_data)?;
        let color_mc = seq_hdr(primary).map(|h| h.mtrx);
        let seq_color = picture_color(primary).or_else(|| parse_av1_seq_hdr_color(&color_data));
        let effective = resolve_cicp(container_nclx, seq_color);
        let cicp_override = container_nclx.map(|_| effective);
        let (transform, gamut, color_applied) = if has_icc {
            (None, ColorGamut::Srgb, false)
        } else {
            match effective.action() {
                ColorAction::SrgbFastPath => (None, ColorGamut::Srgb, true),
                ColorAction::PreserveGamut(gamut) => (None, gamut, true),
                ColorAction::Transform(tf) => (Some(tf), tf.output_gamut(), true),
            }
        };
        let premul_alpha = if transform.is_some() {
            alpha_buf.take()
        } else {
            None
        };
        let (width, height, mut pixels) =
            picture_to_rgba(primary, limits, cicp_override, transform, premul_alpha.as_ref())?;
        drop(premul_alpha);

        if let Some(alpha) = alpha_buf {
            alpha.apply(width, height, &mut pixels, color_mc)?;
        } else if let (Some(alpha_dec), Some(alpha_av1)) =
            (self.alpha.as_mut(), alpha_data.as_deref())
        {
            let alpha_pic = alpha_dec.decode_still(alpha_av1)?;
            apply_alpha(
                alpha_pic,
                width,
                height,
                &mut pixels,
                color_mc,
                premultiplied_alpha,
            )?;
        }
        Ok(DecodedAvif {
            width,
            height,
            pixels,
            color_applied,
            orientation_applied: false,
            gamut,
            cicp: effective,
        })
    }
}

fn with_config_obus<'a>(
    sample: &'a [u8],
    config_obus: &[u8],
    sent: &mut bool,
) -> Result<std::borrow::Cow<'a, [u8]>, ImageError> {
    if *sent || config_obus.is_empty() || parse_av1_seq_hdr_color(sample).is_some() {
        *sent = true;
        return Ok(std::borrow::Cow::Borrowed(sample));
    }
    *sent = true;
    let total = config_obus
        .len()
        .checked_add(sample.len())
        .ok_or_else(too_large)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(total).map_err(|_| too_large())?;
    buf.extend_from_slice(config_obus);
    buf.extend_from_slice(sample);
    Ok(std::borrow::Cow::Owned(buf))
}

#[cfg(test)]
pub(super) fn decode_av1_frame_with_limit(
    av1_bytes: &[u8],
    limits: ImageLimits,
    frame_size_limit: u32,
) -> Result<(u32, u32, Vec<u8>), BackendError> {
    let lib = load().map_err(BackendError::Unavailable)?;
    let mut decoder = Dav1dDecoder::open(lib, frame_size_limit).map_err(BackendError::Fatal)?;
    let pic = decoder
        .decode_still(av1_bytes)
        .map_err(BackendError::Fatal)?;
    picture_to_rgba(pic, limits, None, None, None).map_err(BackendError::Fatal)
}

struct Dav1dDecoder {
    lib: &'static LibDav1d,
    ctx: *mut Dav1dContext,
    picture: Option<Dav1dPicture>,
}

impl Dav1dDecoder {
    fn open(lib: &'static LibDav1d, frame_size_limit: u32) -> Result<Self, ImageError> {
        if frame_size_limit == 0 {
            return Err(too_large());
        }
        let threads = crate::decode::cached_parallelism_or(4).min(32);
        let mut settings = MaybeUninit::<Dav1dSettings>::zeroed();
        // SAFETY: `settings` points to valid writable storage for API-7 `Dav1dSettings`, which
        // `dav1d_default_settings` initializes completely.
        let settings = unsafe {
            (lib.default_settings)(settings.as_mut_ptr());
            settings.assume_init_mut()
        };
        settings.n_threads = threads.min(256) as c_int;
        settings.max_frame_delay = 1;
        settings.apply_grain = 1;
        settings.frame_size_limit = frame_size_limit;
        settings.logger = Dav1dLogger {
            cookie: ptr::null_mut(),
            callback: None,
        };

        let mut ctx: *mut Dav1dContext = ptr::null_mut();
        // SAFETY: Both pointers are valid, non-null, and live for the duration of `dav1d_open`.
        let res = unsafe { (lib.open)(&raw mut ctx, settings) };
        check_dav1d(res)?;
        if ctx.is_null() {
            return Err(invalid("dav1d failed to initialize decoder context"));
        }
        Ok(Self {
            lib,
            ctx,
            picture: None,
        })
    }

    /// Decodes a single AVIF item (one AV1 temporal unit) and keeps its final picture alive until
    /// the next decode call or drop.
    fn decode_still(&mut self, av1_data: &[u8]) -> Result<&Dav1dPicture, ImageError> {
        if av1_data.is_empty() {
            return Err(invalid("empty AV1 bitstream"));
        }
        if let Some(old) = &mut self.picture {
            // SAFETY: `old` was returned by `dav1d_get_picture` and has not yet been unref'd.
            unsafe { (self.lib.picture_unref)(ptr::from_mut(old)) };
            self.picture = None;
        }
        if self.ctx.is_null() {
            return Err(invalid("decoder closed"));
        }
        let pic = decode_temporal_unit(self.lib, self.ctx, av1_data)?;
        Ok(self.picture.insert(pic))
    }
}

impl Drop for Dav1dDecoder {
    fn drop(&mut self) {
        if let Some(pic) = &mut self.picture {
            // SAFETY: `pic` was produced by `dav1d_get_picture` and is unref'd once here.
            unsafe { (self.lib.picture_unref)(ptr::from_mut(pic)) };
        }
        // SAFETY: `self.ctx` came from `dav1d_open` (or is null) and is closed once here.
        unsafe { (self.lib.close)(&raw mut self.ctx) };
    }
}

/// Feeds one AV1 temporal unit to `ctx` and returns the final decoded layer picture.
fn decode_temporal_unit(
    lib: &LibDav1d,
    ctx: *mut Dav1dContext,
    av1_data: &[u8],
) -> Result<Dav1dPicture, ImageError> {
    let mut data = Dav1dData::default();
    let mut last_pic: Option<Dav1dPicture> = None;

    let send_res = (|| -> Result<(), ImageError> {
        // SAFETY: `data` is a valid zero-initialized `Dav1dData`; `dav1d_data_create` allocates
        // `av1_data.len()` writable bytes and returns null on failure.
        let buf = unsafe { (lib.data_create)(&raw mut data, av1_data.len()) };
        let Some(buf) = NonNull::new(buf) else {
            return Err(too_large());
        };
        // SAFETY: `buf` points to a newly allocated, non-overlapping buffer of `av1_data.len()`
        // bytes owned by `data`.
        unsafe { ptr::copy_nonoverlapping(av1_data.as_ptr(), buf.as_ptr(), av1_data.len()) };

        loop {
            // SAFETY: `ctx` is an open `Dav1dContext` and `data` is valid.
            let res = unsafe { (lib.send_data)(ctx, &raw mut data) };
            if res == 0 {
                return Ok(());
            }
            if res != DAV1D_EAGAIN {
                return check_dav1d(res);
            }
            let mut pending = Dav1dPicture::default();
            // SAFETY: `ctx` is open and `pending` is valid zero-initialized storage.
            let drain = unsafe { (lib.get_picture)(ctx, &raw mut pending) };
            if drain != 0 {
                // SAFETY: `pending` is valid to unref even after a non-zero `dav1d_get_picture`.
                unsafe { (lib.picture_unref)(&raw mut pending) };
                return check_dav1d(drain);
            }
            if let Some(mut prev) = last_pic.replace(pending) {
                // SAFETY: `prev` was returned by `dav1d_get_picture` and is being discarded.
                unsafe { (lib.picture_unref)(&raw mut prev) };
            }
        }
    })();

    // SAFETY: `dav1d_data_unref` safely releases any buffer still owned by `data`.
    unsafe { (lib.data_unref)(&raw mut data) };
    if let Err(err) = send_res {
        if let Some(mut prev) = last_pic {
            // SAFETY: `prev` was returned by `dav1d_get_picture` and must be freed on error.
            unsafe { (lib.picture_unref)(&raw mut prev) };
        }
        return Err(err);
    }

    loop {
        let mut pic = Dav1dPicture::default();
        // SAFETY: `ctx` is open and `pic` is valid zero-initialized storage.
        let res = unsafe { (lib.get_picture)(ctx, &raw mut pic) };
        if res != 0 {
            // SAFETY: `pic` is valid to unref after a non-zero `dav1d_get_picture`.
            unsafe { (lib.picture_unref)(&raw mut pic) };
            if res == DAV1D_EAGAIN {
                return last_pic.ok_or_else(|| invalid("no frame decoded"));
            }
            if let Some(mut prev) = last_pic {
                // SAFETY: `prev` was returned by `dav1d_get_picture` and must be freed on error.
                unsafe { (lib.picture_unref)(&raw mut prev) };
            }
            check_dav1d(res)?;
            return Err(invalid("no frame decoded"));
        }
        if let Some(mut prev) = last_pic.replace(pic) {
            // SAFETY: `prev` was returned by `dav1d_get_picture` and is superseded by `pic`.
            unsafe { (lib.picture_unref)(&raw mut prev) };
        }
    }
}

fn check_dav1d(res: c_int) -> Result<(), ImageError> {
    if res == 0 {
        Ok(())
    } else if res == DAV1D_ERANGE {
        Err(too_large())
    } else {
        Err(avif_err(&format_args!(
            "dav1d error ({})",
            res.unsigned_abs()
        )))
    }
}
