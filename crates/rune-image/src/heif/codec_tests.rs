use std::ffi::{c_int, c_void};
use std::mem::MaybeUninit;
use std::ptr;
use std::sync::Mutex;
use std::sync::atomic::{AtomicIsize, AtomicUsize, Ordering};

use super::abi::{
    HEIF_COLOR_PROFILE_TYPE_NCLX, HEIF_COLOR_PROFILE_TYPE_PROF, HEIF_ERROR_OK,
    HeifColorProfileNclx, HeifContext, HeifImage, HeifImageHandle, LibHeif, RawHeifError,
};
use super::{ThumbFns, copy_strided_plane_ptr, decode_heif_with_lib};
use crate::heif::HeifError;
use crate::heif::thumb::ThumbnailTarget;
use crate::mips::ResizeTarget;
use crate::place::SurfaceFit;
use crate::{ColorGamut, ImageLimits};

/// Builds a strided backing buffer where only each row's active bytes are initialized and all
/// inter-row and trailing stride padding bytes remain `MaybeUninit::uninit()`.
fn strided_uninit_plane(rows: &[&[u8]], stride: usize) -> Vec<MaybeUninit<u8>> {
    let mut buf = vec![MaybeUninit::<u8>::uninit(); rows.len() * stride];
    for (y, row) in rows.iter().enumerate() {
        assert!(row.len() <= stride);
        let start = y * stride;
        for (x, &byte) in row.iter().enumerate() {
            buf[start + x].write(byte);
        }
    }
    buf
}

#[test]
fn copy_strided_plane_ptr_skips_uninitialized_inter_row_padding() {
    let limits = ImageLimits::new();

    // 3x2 RGB8 (row_bytes = 9) with 16-byte aligned stride -> 7 uninit bytes between rows.
    let rgb_buf = strided_uninit_plane(
        &[
            &[1, 2, 3, 4, 5, 6, 7, 8, 9],
            &[10, 11, 12, 13, 14, 15, 16, 17, 18],
        ],
        16,
    );
    // SAFETY: Each row `0..2` has 9 initialized bytes at `stride = 16`.
    let rgb = unsafe {
        copy_strided_plane_ptr(rgb_buf.as_ptr().cast::<u8>(), 3, 2, 16, false, false, limits)
    }
    .unwrap();
    assert_eq!(
        rgb,
        vec![
            1, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255,
            10, 11, 12, 255, 13, 14, 15, 255, 16, 17, 18, 255,
        ]
    );

    // 2x2 RGBA8 (row_bytes = 8) with 16-byte stride -> 8 uninit bytes between rows.
    let rgba_buf = strided_uninit_plane(
        &[
            &[10, 20, 30, 255, 40, 50, 60, 128],
            &[70, 80, 90, 64, 100, 110, 120, 0],
        ],
        16,
    );
    // SAFETY: Each row `0..2` has 8 initialized bytes at `stride = 16`.
    let rgba = unsafe {
        copy_strided_plane_ptr(rgba_buf.as_ptr().cast::<u8>(), 2, 2, 16, true, false, limits)
    }
    .unwrap();
    assert_eq!(
        rgba,
        vec![
            10, 20, 30, 255, 40, 50, 60, 128,
            70, 80, 90, 64, 100, 110, 120, 0,
        ]
    );

    // Premultiplied 2x2 RGBA8 with uninit inter-row padding unpremultiplies cleanly.
    let premul_buf = strided_uninit_plane(
        &[
            &[64, 32, 0, 128, 99, 88, 77, 0],
            &[200, 150, 100, 255, 255, 255, 255, 128],
        ],
        12,
    );
    // SAFETY: Each row `0..2` has 8 initialized bytes at `stride = 12`.
    let straight = unsafe {
        copy_strided_plane_ptr(premul_buf.as_ptr().cast::<u8>(), 2, 2, 12, true, true, limits)
    }
    .unwrap();
    assert_eq!(&straight[0..4], &[128, 64, 0, 128]);
    assert_eq!(&straight[4..8], &[0, 0, 0, 0]);
    assert_eq!(&straight[8..12], &[200, 150, 100, 255]);
    assert_eq!(&straight[12..16], &[255, 255, 255, 128]);

    // Single-row RGB8 with trailing uninit padding.
    let one_row = strided_uninit_plane(&[&[21, 22, 23]], 16);
    // SAFETY: Row 0 has 3 initialized bytes at `stride = 16`.
    let single = unsafe {
        copy_strided_plane_ptr(one_row.as_ptr().cast::<u8>(), 1, 1, 16, false, false, limits)
    }
    .unwrap();
    assert_eq!(single, vec![21, 22, 23, 255]);
}

#[test]
fn copy_strided_plane_ptr_rejects_null_invalid_stride_address_wrap_and_over_budget() {
    let limits = ImageLimits::new();
    let dummy = [0u8; 32];

    // SAFETY: All calls below fail pre-slice validation before reading through the pointer.
    unsafe {
        assert!(matches!(
            copy_strided_plane_ptr(ptr::null(), 2, 2, 8, true, false, limits),
            Err(HeifError::DecodeFailed(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(dummy.as_ptr(), 2, 2, 7, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(dummy.as_ptr(), 1, 2, isize::MAX as usize, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        assert!(matches!(
            copy_strided_plane_ptr(
                dummy.as_ptr(),
                1,
                1,
                (isize::MAX as usize) + 1,
                true,
                false,
                limits,
            ),
            Err(HeifError::InvalidInput(_))
        ));
        let wrapping_ptr = ptr::without_provenance::<u8>(usize::MAX - 4);
        assert!(matches!(
            copy_strided_plane_ptr(wrapping_ptr, 2, 2, 8, true, false, limits),
            Err(HeifError::InvalidInput(_))
        ));
        let tiny = ImageLimits::new().with_max_side(1);
        assert_eq!(
            copy_strided_plane_ptr(dummy.as_ptr(), 2, 2, 8, true, false, tiny),
            Err(HeifError::OverBudget { width: 2, height: 2 })
        );
    }
}

#[derive(Clone)]
enum MockColor {
    NotPresent,
    OversizedIcc,
    Nclx(c_int, c_int),
}

#[derive(Clone)]
struct MockItem {
    ispe_w: c_int,
    ispe_h: c_int,
    width: c_int,
    height: c_int,
    decoded_w: Option<c_int>,
    decoded_h: Option<c_int>,
    has_alpha: bool,
    premultiplied: bool,
    color: MockColor,
    pixel: [u8; 4],
    fail_decode: bool,
}

impl MockItem {
    fn opaque(w: c_int, h: c_int, pixel: [u8; 3]) -> Self {
        Self {
            ispe_w: w,
            ispe_h: h,
            width: w,
            height: h,
            decoded_w: None,
            decoded_h: None,
            has_alpha: false,
            premultiplied: false,
            color: MockColor::NotPresent,
            pixel: [pixel[0], pixel[1], pixel[2], 255],
            fail_decode: false,
        }
    }
}

struct MockState {
    primary: MockItem,
    thumbs: Vec<(u32, MockItem)>,
    primary_decodes: AtomicUsize,
    thumb_decodes: Mutex<Vec<u32>>,
    live_ctxs: AtomicIsize,
    live_handles: AtomicIsize,
    live_images: AtomicIsize,
    live_nclx: AtomicIsize,
    saw_non_null_decode_opts: AtomicUsize,
}

impl MockState {
    fn new(primary: MockItem, thumbs: Vec<(u32, MockItem)>) -> Self {
        Self {
            primary,
            thumbs,
            primary_decodes: AtomicUsize::new(0),
            thumb_decodes: Mutex::new(Vec::new()),
            live_ctxs: AtomicIsize::new(0),
            live_handles: AtomicIsize::new(0),
            live_images: AtomicIsize::new(0),
            live_nclx: AtomicIsize::new(0),
            saw_non_null_decode_opts: AtomicUsize::new(0),
        }
    }

    fn assert_no_leaks(&self) {
        assert_eq!(self.live_ctxs.load(Ordering::Relaxed), 0, "heif_context leaked");
        assert_eq!(self.live_handles.load(Ordering::Relaxed), 0, "heif_image_handle leaked");
        assert_eq!(self.live_images.load(Ordering::Relaxed), 0, "heif_image leaked");
        assert_eq!(self.live_nclx.load(Ordering::Relaxed), 0, "heif_color_profile_nclx leaked");
        assert_eq!(
            self.saw_non_null_decode_opts.load(Ordering::Relaxed),
            0,
            "decode_image must pass NULL options so container transforms apply"
        );
    }
}

struct MockCtxObj {
    state: *const MockState,
}

struct MockHandleObj {
    state: *const MockState,
    thumb_id: Option<u32>,
    item: MockItem,
}

struct MockImageObj {
    state: *const MockState,
    width: c_int,
    height: c_int,
    stride: c_int,
    bytes: Vec<u8>,
}

#[repr(C)]
struct MockNclxBox {
    #[allow(dead_code)]
    nclx: HeifColorProfileNclx,
    state: *const MockState,
}

std::thread_local! {
    static CURRENT_MOCK: std::cell::Cell<*const MockState> = const { std::cell::Cell::new(ptr::null()) };
}

fn ok_err() -> RawHeifError {
    RawHeifError { code: HEIF_ERROR_OK, subcode: 0, message: ptr::null() }
}

fn fail_err() -> RawHeifError {
    RawHeifError { code: 7, subcode: 1, message: c"mock decode error".as_ptr() }
}

unsafe extern "C" fn mock_have_decoder(_: c_int) -> c_int { 1 }

unsafe extern "C" fn mock_context_alloc() -> *mut HeifContext {
    let state = CURRENT_MOCK.with(|c| c.get());
    assert!(!state.is_null());
    // SAFETY: `state` points to the live stack-pinned `MockState` installed by `run_mock`.
    unsafe { (*state).live_ctxs.fetch_add(1, Ordering::Relaxed) };
    Box::into_raw(Box::new(MockCtxObj { state })).cast::<HeifContext>()
}

unsafe extern "C" fn mock_context_free(ctx: *mut HeifContext) {
    // SAFETY: `ctx` was allocated by `mock_context_alloc` and `state` outlives `decode_heif_with_lib`.
    unsafe {
        let obj = Box::from_raw(ctx.cast::<MockCtxObj>());
        (*obj.state).live_ctxs.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn mock_read(_: *mut HeifContext, _: *const c_void, _: usize, _: *const c_void) -> RawHeifError {
    ok_err()
}

unsafe extern "C" fn mock_set_threads(_: *mut HeifContext, _: c_int) {}
unsafe extern "C" fn mock_set_max_size(_: *mut HeifContext, _: c_int) {}

unsafe extern "C" fn mock_get_primary(
    ctx: *mut HeifContext,
    out: *mut *mut HeifImageHandle,
) -> RawHeifError {
    // SAFETY: `ctx` is a live `MockCtxObj` and `out` is valid writable storage from `codec.rs`.
    unsafe {
        let state = (*ctx.cast::<MockCtxObj>()).state;
        let item = (*state).primary.clone();
        (*state).live_handles.fetch_add(1, Ordering::Relaxed);
        let handle = Box::into_raw(Box::new(MockHandleObj { state, thumb_id: None, item }));
        out.write(handle.cast::<HeifImageHandle>());
    }
    ok_err()
}

unsafe extern "C" fn mock_release_handle(handle: *const HeifImageHandle) {
    // SAFETY: `handle` was allocated by `mock_get_primary` or `mock_get_thumb` and released once.
    unsafe {
        let obj = Box::from_raw(handle.cast_mut().cast::<MockHandleObj>());
        (*obj.state).live_handles.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn mock_get_width(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    unsafe { (*h.cast::<MockHandleObj>()).item.width }
}

unsafe extern "C" fn mock_get_height(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    unsafe { (*h.cast::<MockHandleObj>()).item.height }
}

unsafe extern "C" fn mock_get_ispe_width(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    unsafe { (*h.cast::<MockHandleObj>()).item.ispe_w }
}

unsafe extern "C" fn mock_get_ispe_height(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    unsafe { (*h.cast::<MockHandleObj>()).item.ispe_h }
}

unsafe extern "C" fn mock_has_alpha(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    c_int::from(unsafe { (*h.cast::<MockHandleObj>()).item.has_alpha })
}

unsafe extern "C" fn mock_is_premul(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj`.
    c_int::from(unsafe { (*h.cast::<MockHandleObj>()).item.premultiplied })
}

unsafe extern "C" fn mock_color_type(h: *const HeifImageHandle) -> u32 {
    // SAFETY: `h` is a live `MockHandleObj`.
    match unsafe { &(*h.cast::<MockHandleObj>()).item.color } {
        MockColor::NotPresent => 0,
        MockColor::OversizedIcc => HEIF_COLOR_PROFILE_TYPE_PROF,
        MockColor::Nclx(_, _) => HEIF_COLOR_PROFILE_TYPE_NCLX,
    }
}

unsafe extern "C" fn mock_raw_profile_size(h: *const HeifImageHandle) -> usize {
    // SAFETY: `h` is a live `MockHandleObj`.
    match unsafe { &(*h.cast::<MockHandleObj>()).item.color } {
        MockColor::OversizedIcc => crate::icc::MAX_PROFILE_BYTES + 1,
        _ => 0,
    }
}

unsafe extern "C" fn mock_raw_profile(_: *const HeifImageHandle, _: *mut c_void) -> RawHeifError {
    fail_err()
}

unsafe extern "C" fn mock_get_nclx(
    h: *const HeifImageHandle,
    out: *mut *mut HeifColorProfileNclx,
) -> RawHeifError {
    // SAFETY: `h` is a live `MockHandleObj`, `obj.state` outlives the call, and `out` is writable.
    unsafe {
        let obj = &*h.cast::<MockHandleObj>();
        let MockColor::Nclx(primaries, transfer) = obj.item.color else {
            return fail_err();
        };
        (*obj.state).live_nclx.fetch_add(1, Ordering::Relaxed);
        let boxed = Box::new(MockNclxBox {
            nclx: HeifColorProfileNclx {
                version: 1,
                color_primaries: primaries,
                transfer_characteristics: transfer,
                matrix_coefficients: 0,
                full_range_flag: 1,
                color_primary_red_x: 0.0,
                color_primary_red_y: 0.0,
                color_primary_green_x: 0.0,
                color_primary_green_y: 0.0,
                color_primary_blue_x: 0.0,
                color_primary_blue_y: 0.0,
                color_primary_white_x: 0.0,
                color_primary_white_y: 0.0,
            },
            state: obj.state,
        });
        out.write(Box::into_raw(boxed).cast::<HeifColorProfileNclx>());
    }
    ok_err()
}

unsafe extern "C" fn mock_free_nclx(ptr: *mut HeifColorProfileNclx) {
    // SAFETY: `ptr` was returned by `mock_get_nclx` from a `#[repr(C)]` `MockNclxBox`.
    unsafe {
        let boxed = Box::from_raw(ptr.cast::<MockNclxBox>());
        (*boxed.state).live_nclx.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn mock_num_thumbs(h: *const HeifImageHandle) -> c_int {
    // SAFETY: `h` is a live `MockHandleObj` whose `state` is alive for the test call.
    unsafe {
        let obj = &*h.cast::<MockHandleObj>();
        if obj.thumb_id.is_some() {
            return 0;
        }
        (*obj.state).thumbs.len() as c_int
    }
}

unsafe extern "C" fn mock_list_thumbs(
    h: *const HeifImageHandle,
    ids: *mut u32,
    count: c_int,
) -> c_int {
    // SAFETY: `h` is live and caller provides `ids` writable for `count` `u32` entries.
    unsafe {
        let obj = &*h.cast::<MockHandleObj>();
        let thumbs = &(*obj.state).thumbs;
        let n = (count.max(0) as usize).min(thumbs.len());
        for (i, (id, _)) in thumbs.iter().take(n).enumerate() {
            ids.add(i).write(*id);
        }
        n as c_int
    }
}

unsafe extern "C" fn mock_get_thumb(
    h: *const HeifImageHandle,
    id: u32,
    out: *mut *mut HeifImageHandle,
) -> RawHeifError {
    // SAFETY: `h` is a live `MockHandleObj` and `out` is valid writable storage.
    unsafe {
        let obj = &*h.cast::<MockHandleObj>();
        let thumbs = &(*obj.state).thumbs;
        let Some((_, item)) = thumbs.iter().find(|(tid, _)| *tid == id) else {
            return fail_err();
        };
        (*obj.state).live_handles.fetch_add(1, Ordering::Relaxed);
        let handle = Box::into_raw(Box::new(MockHandleObj {
            state: obj.state,
            thumb_id: Some(id),
            item: item.clone(),
        }));
        out.write(handle.cast::<HeifImageHandle>());
    }
    ok_err()
}

unsafe extern "C" fn mock_decode_image(
    h: *const HeifImageHandle,
    out: *mut *mut HeifImage,
    _colorspace: c_int,
    _chroma: c_int,
    options: *const c_void,
) -> RawHeifError {
    // SAFETY: `h` is a live `MockHandleObj`, `obj.state` is alive, and `out` is writable.
    unsafe {
        let obj = &*h.cast::<MockHandleObj>();
        let state = &*obj.state;
        if !options.is_null() {
            state.saw_non_null_decode_opts.fetch_add(1, Ordering::Relaxed);
        }
        match obj.thumb_id {
            None => {
                state.primary_decodes.fetch_add(1, Ordering::Relaxed);
            }
            Some(id) => {
                state.thumb_decodes.lock().unwrap().push(id);
            }
        }
        if obj.item.fail_decode {
            return fail_err();
        }
        let w = obj.item.decoded_w.unwrap_or(obj.item.width);
        let h_px = obj.item.decoded_h.unwrap_or(obj.item.height);
        let bpp = if obj.item.has_alpha { 4usize } else { 3usize };
        let stride = (w as usize) * bpp;
        let mut bytes = Vec::with_capacity(stride * (h_px as usize));
        for _ in 0..(w as usize) * (h_px as usize) {
            bytes.extend_from_slice(&obj.item.pixel[..bpp]);
        }
        state.live_images.fetch_add(1, Ordering::Relaxed);
        let img = Box::into_raw(Box::new(MockImageObj {
            state: obj.state,
            width: w,
            height: h_px,
            stride: stride as c_int,
            bytes,
        }));
        out.write(img.cast::<HeifImage>());
    }
    ok_err()
}

unsafe extern "C" fn mock_release_image(img: *const HeifImage) {
    // SAFETY: `img` was allocated by `mock_decode_image` and is released once here.
    unsafe {
        let obj = Box::from_raw(img.cast_mut().cast::<MockImageObj>());
        (*obj.state).live_images.fetch_sub(1, Ordering::Relaxed);
    }
}

unsafe extern "C" fn mock_img_width(img: *const HeifImage, _: c_int) -> c_int {
    // SAFETY: `img` is a live `MockImageObj`.
    unsafe { (*img.cast::<MockImageObj>()).width }
}

unsafe extern "C" fn mock_img_height(img: *const HeifImage, _: c_int) -> c_int {
    // SAFETY: `img` is a live `MockImageObj`.
    unsafe { (*img.cast::<MockImageObj>()).height }
}

unsafe extern "C" fn mock_img_plane(
    img: *const HeifImage,
    _: c_int,
    out_stride: *mut c_int,
) -> *const u8 {
    // SAFETY: `img` is a live `MockImageObj` and `out_stride` is valid writable storage.
    unsafe {
        let obj = &*img.cast::<MockImageObj>();
        out_stride.write(obj.stride);
        obj.bytes.as_ptr()
    }
}

fn mock_lib() -> (LibHeif, ThumbFns) {
    let lib = LibHeif::new_for_test(
        mock_have_decoder,
        mock_context_alloc,
        mock_context_free,
        Some(mock_read),
        Some(mock_set_threads),
        Some(mock_set_max_size),
        mock_get_primary,
        mock_release_handle,
        mock_get_width,
        mock_get_height,
        Some(mock_get_ispe_width),
        Some(mock_get_ispe_height),
        mock_has_alpha,
        Some(mock_is_premul),
        Some(mock_color_type),
        Some(mock_raw_profile_size),
        Some(mock_raw_profile),
        Some(mock_get_nclx),
        Some(mock_free_nclx),
        mock_decode_image,
        mock_release_image,
        mock_img_width,
        mock_img_height,
        mock_img_plane,
    );
    let thumbs = ThumbFns {
        get_number_of_thumbnails: mock_num_thumbs,
        get_list_of_thumbnail_ids: mock_list_thumbs,
        get_thumbnail: mock_get_thumb,
    };
    (lib, thumbs)
}

fn run_mock(
    state: &MockState,
    target: Option<ThumbnailTarget>,
    limits: ImageLimits,
) -> Result<crate::heif::DecodedHeif, HeifError> {
    let (lib, thumbs) = mock_lib();
    CURRENT_MOCK.with(|c| c.set(ptr::from_ref(state)));
    let res = decode_heif_with_lib(&lib, Some(thumbs), b"mock", target, limits);
    CURRENT_MOCK.with(|c| c.set(ptr::null()));
    state.assert_no_leaks();
    res
}

#[test]
fn thumbnail_fast_path_skips_primary_decode_and_preserves_primary_size() {
    let primary = MockItem::opaque(4032, 3024, [200, 10, 10]);
    let thumb_320 = MockItem::opaque(320, 240, [10, 200, 10]);
    let thumb_640 = MockItem::opaque(640, 480, [10, 10, 200]);

    // 256 px scaled decode picks the smaller 320x240 thumbnail and never decodes primary.
    let state = MockState::new(primary.clone(), vec![(20, thumb_640.clone()), (10, thumb_320.clone())]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (320, 240));
    assert_eq!(decoded.primary_size, (4032, 3024));
    assert_eq!(&decoded.rgba[..4], &[10, 200, 10, 255]);
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);
    assert_eq!(*state.thumb_decodes.lock().unwrap(), vec![10]);

    // 512 px scaled decode skips 320x240 and picks 640x480 without decoding primary.
    let state = MockState::new(primary.clone(), vec![(10, thumb_320.clone()), (20, thumb_640.clone())]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(512))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (640, 480));
    assert_eq!(decoded.primary_size, (4032, 3024));
    assert_eq!(&decoded.rgba[..4], &[10, 10, 200, 255]);
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);
    assert_eq!(*state.thumb_decodes.lock().unwrap(), vec![20]);

    // 1024 px scaled decode (larger than all thumbnails) and full-res (None) decode primary.
    let small_primary = MockItem::opaque(800, 600, [200, 10, 10]);
    for target in [Some(ThumbnailTarget::Resize(ResizeTarget::max_square(512))), None] {
        let state = MockState::new(small_primary.clone(), vec![(10, thumb_320.clone())]);
        let decoded = run_mock(&state, target, ImageLimits::new()).unwrap();
        assert_eq!((decoded.width, decoded.height), (800, 600));
        assert_eq!(decoded.primary_size, (800, 600));
        assert_eq!(&decoded.rgba[..4], &[200, 10, 10, 255]);
        assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);
        assert!(state.thumb_decodes.lock().unwrap().is_empty());
    }

    // Cover target uses 320x240 for 200 px (short side 240 >= 200), falls back for 256 px.
    let state = MockState::new(small_primary.clone(), vec![(10, thumb_320.clone())]);
    let cover_fast = run_mock(&state, Some(ThumbnailTarget::Cover(200)), ImageLimits::new()).unwrap();
    assert_eq!((cover_fast.width, cover_fast.height), (320, 240));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);

    let state = MockState::new(small_primary, vec![(10, thumb_320)]);
    let cover_full = run_mock(&state, Some(ThumbnailTarget::Cover(256)), ImageLimits::new()).unwrap();
    assert_eq!((cover_full.width, cover_full.height), (800, 600));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);
}

#[test]
fn thumbnail_enforces_color_alpha_aspect_limits_and_fallback_constraints() {
    let mut p3_primary = MockItem::opaque(800, 600, [200, 10, 10]);
    p3_primary.color = MockColor::Nclx(12, 13); // Display P3

    // 1. Untagged thumbnail and unspecified nclx(2, 2) inherit primary's Display P3 gamut.
    for thumb_color in [MockColor::NotPresent, MockColor::Nclx(2, 2)] {
        let mut thumb = MockItem::opaque(320, 240, [10, 200, 10]);
        thumb.color = thumb_color;
        let state = MockState::new(p3_primary.clone(), vec![(1, thumb)]);
        let decoded = run_mock(
            &state,
            Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
            ImageLimits::new(),
        )
        .unwrap();
        assert_eq!(decoded.gamut, ColorGamut::DisplayP3);
        assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);
    }

    // 2. Thumbnail with explicit sRGB nclx uses its own sRGB gamut.
    let mut srgb_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    srgb_thumb.color = MockColor::Nclx(1, 13);
    let state = MockState::new(p3_primary.clone(), vec![(1, srgb_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!(decoded.gamut, ColorGamut::Srgb);
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);

    // 3. Thumbnail with unreadable/oversized ICC is rejected and falls back to primary.
    let mut bad_icc_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    bad_icc_thumb.color = MockColor::OversizedIcc;
    let state = MockState::new(p3_primary.clone(), vec![(1, bad_icc_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (800, 600));
    assert_eq!(decoded.gamut, ColorGamut::DisplayP3);
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);

    // 4. Premultiplied alpha thumbnail with matching alpha presence unpremultiplies cleanly;
    //    alpha-mismatched thumbnail falls back to primary.
    let mut alpha_primary = MockItem::opaque(800, 600, [200, 10, 10]);
    alpha_primary.has_alpha = true;
    alpha_primary.pixel = [100, 50, 25, 255];
    let mut premul_thumb = MockItem::opaque(320, 240, [0, 0, 0]);
    premul_thumb.has_alpha = true;
    premul_thumb.premultiplied = true;
    premul_thumb.pixel = [64, 32, 0, 128];
    let state = MockState::new(alpha_primary.clone(), vec![(1, premul_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (320, 240));
    assert_eq!(&decoded.rgba[..4], &[128, 64, 0, 128]);
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);

    let opaque_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    let state = MockState::new(alpha_primary, vec![(1, opaque_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (800, 600));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);

    // 5. Hostile thumbnail whose coded `ispe` exceeds ImageLimits is rejected before decode.
    let primary = MockItem::opaque(800, 600, [200, 10, 10]);
    let mut huge_ispe_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    huge_ispe_thumb.ispe_w = 10_000;
    huge_ispe_thumb.ispe_h = 10_000;
    let state = MockState::new(primary.clone(), vec![(1, huge_ispe_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new().with_max_side(1024),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (800, 600));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);
    assert!(state.thumb_decodes.lock().unwrap().is_empty());

    // 6. Corrupt thumbnail falls through to next eligible thumbnail, or to primary if none work.
    let mut corrupt_320 = MockItem::opaque(320, 240, [10, 200, 10]);
    corrupt_320.fail_decode = true;
    let valid_480 = MockItem::opaque(480, 360, [10, 10, 200]);
    let state = MockState::new(primary.clone(), vec![(10, corrupt_320.clone()), (20, valid_480)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (480, 360));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);
    assert_eq!(*state.thumb_decodes.lock().unwrap(), vec![10, 20]);

    let state = MockState::new(primary.clone(), vec![(10, corrupt_320)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (800, 600));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);

    // 7. Lying thumbnail bitstream whose decoded plane is smaller than target falls back to primary.
    let mut lying_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    lying_thumb.decoded_w = Some(160);
    lying_thumb.decoded_h = Some(120);
    let state = MockState::new(primary.clone(), vec![(10, lying_thumb)]);
    let decoded = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((decoded.width, decoded.height), (800, 600));
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 1);

    // 8. Over-budget primary cannot be bypassed by a small embedded thumbnail.
    let big_primary = MockItem::opaque(4032, 3024, [200, 10, 10]);
    let ok_thumb = MockItem::opaque(320, 240, [10, 200, 10]);
    let state = MockState::new(big_primary, vec![(10, ok_thumb)]);
    let err = run_mock(
        &state,
        Some(ThumbnailTarget::Resize(ResizeTarget::max_square(256))),
        ImageLimits::new().with_max_side(1024),
    )
    .unwrap_err();
    assert_eq!(err, HeifError::OverBudget { width: 4032, height: 3024 });
    assert_eq!(state.primary_decodes.load(Ordering::Relaxed), 0);
    assert!(state.thumb_decodes.lock().unwrap().is_empty());
}

#[test]
fn preserve_intrinsic_and_contain_dimensions_use_primary_size_for_thumbnail_pixels() {
    // 320x242 thumbnail (within 2% aspect tolerance of 4032x3024) decoded for 256 px resized load:
    // output dimensions must be 256x192 (from primary 4032x3024, NOT 256x194 from thumb) and
    // `intrinsic` must report [4032.0, 3024.0] when `preserve_intrinsic` is true.
    let thumb_rgba = vec![42u8; 320 * 242 * 4];
    let decoded = crate::decode::finish_rgba_decoded_alive(
        320,
        242,
        thumb_rgba.clone(),
        ColorGamut::DisplayP3,
        (4032, 3024),
        Some(ResizeTarget::exact(256, 256, SurfaceFit::Fit)),
        ImageLimits::new().with_mips(false),
        &|| true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(decoded.size(), Some([256, 192]));
    assert_eq!(decoded.intrinsic, Some([4032.0, 3024.0]));
    assert_eq!(decoded.gamut, ColorGamut::DisplayP3);

    // Same thumbnail for `file_scaled` (`preserve_intrinsic = false`) keeps `intrinsic: None`.
    let scaled = crate::decode::finish_rgba_decoded_alive(
        320,
        242,
        thumb_rgba.clone(),
        ColorGamut::Srgb,
        (4032, 3024),
        Some(ResizeTarget::max_square(256)),
        ImageLimits::new().with_mips(false),
        &|| true,
    )
    .unwrap()
    .unwrap();
    assert_eq!(scaled.size(), Some([256, 192]));
    assert_eq!(scaled.intrinsic, None);

    // Same thumbnail through `contain::finish_contain_with_source` produces primary-ratio 256x192.
    let (cw, ch, crgba) = crate::contain::finish_contain_with_source(
        320,
        242,
        thumb_rgba,
        ColorGamut::Srgb,
        (4032, 3024),
        256,
        256,
        ImageLimits::new(),
    )
    .unwrap();
    assert_eq!((cw, ch), (256, 192));
    assert_eq!(crgba.len(), 256 * 192 * 4);
}
