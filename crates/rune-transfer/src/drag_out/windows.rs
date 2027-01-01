//! OLE drag source for [`super::begin`]: `DoDragDrop` with a shell data object and the shell's
//! drag image (`IDragSourceHelper`), so Explorer, browsers and chat apps take the drag as they
//! take one from Explorer.
//!
//! `DoDragDrop` runs its own modal loop until the drop. Started inside winit's handler for the
//! pointer move, the windows would stop drawing and their timers would wait until it ended, so
//! the session is posted to the window and runs from the message loop instead, as the window
//! menu does (`platform::win32::frame`): the app keeps drawing (the source's dragging style,
//! hovers) while the drag is out.
//!
//! The data: files as the shell's own list of items when they share a folder (what Explorer
//! itself puts on a drag, `CFSTR_SHELLIDLIST` and `CF_HDROP` among others), else a `CF_HDROP`;
//! PNG data under the registered `PNG` format; text as `CF_UNICODETEXT`; `text/html` under
//! `HTML Format` with `CF_HTML` framing; and `text/rtf` / `application/rtf` under
//! `Rich Text Format`. The picture is the
//! element's snapshot or the item's image, handed to the shell's drag image manager, which draws
//! it with the drop description every Windows drag shows; a file drag without a picture gets
//! the shell's own image of the files.

#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::ffi::c_void;
use std::ptr;
use std::sync::{
    Arc,
    atomic::{AtomicU8, AtomicU32, AtomicUsize, Ordering},
};

use rune_core::com::ole::IDataObject;
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, HGLOBAL, TRUE,
};
#[cfg(feature = "png")]
use rune_win32::Win32::Foundation::{POINT, SIZE};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use rune_win32::Win32::System::Ole::{
    CF_HDROP, CF_UNICODETEXT, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE,
    DROPEFFECT_NONE, DoDragDrop, OleInitialize, OleUninitialize,
};
use rune_win32::Win32::System::SystemServices::{MK_LBUTTON, MODIFIERKEYS_FLAGS};
use rune_win32::Win32::UI::Shell::Common::ITEMIDLIST;
use rune_win32::Win32::UI::Shell::{
    DSH_ALLOWDROPDESCRIPTIONTEXT, ILClone, ILCreateFromPathW, ILFindLastID, ILFree, ILIsParent,
    ILRemoveLastID, SHDRAGIMAGE,
};
use rune_win32::core::BOOL;

use super::ole_com::{
    CLSID_DRAG_DROP_HELPER, IDragSourceHelper, IDragSourceHelper2, IDropSource, IDropSourceVtbl,
    create_shell_data_object, ffi_guard_hr,
};
use super::{
    DragImage, DragItem, DragOperation, DragOutStart, DragOutcome, OnDragAction, path_text,
    report_action,
};

type Done = Box<dyn FnOnce(DragOutcome)>;

/// A session waiting for its posted message.
struct Pending {
    hwnd: usize,
    id: usize,
    start: DragOutStart,
    picture: Option<DragImage>,
    on_action: Option<OnDragAction>,
    done: Done,
    scale: f32,
    set_drop_target_muted: fn(bool),
}

static NEXT_DRAG: AtomicUsize = AtomicUsize::new(0x5255_4e47);

thread_local! {
    static PENDING: RefCell<Option<Pending>> = const { RefCell::new(None) };
    static DRAGGING: Cell<bool> = const { Cell::new(false) };
}

struct DragGuard;

impl Drop for DragGuard {
    fn drop(&mut self) {
        DRAGGING.with(|d| d.set(false));
    }
}

/// Scoped guard balancing a successful `OleInitialize` (`S_OK` or `S_FALSE`) with
/// `OleUninitialize` on drop, after all COM pointers created inside the scope are released.
struct OleGuard;

impl OleGuard {
    /// Initializes OLE STA on the current thread; returns `None` if initialization fails
    /// (for example `RPC_E_CHANGED_MODE` on an MTA thread).
    unsafe fn init() -> Option<Self> {
        // SAFETY: `OleInitialize(NULL)` initializes or increments the OLE STA refcount on the
        // calling thread; both `S_OK` and `S_FALSE` require a balancing `OleUninitialize`.
        let hr = HResult(unsafe { OleInitialize(ptr::null()) });
        (hr == HResult::S_OK || hr == HResult::S_FALSE).then_some(Self)
    }
}

impl Drop for OleGuard {
    fn drop(&mut self) {
        // SAFETY: Balances the successful `OleInitialize` call in `OleGuard::init`.
        unsafe { OleUninitialize() };
    }
}

#[doc(hidden)]
pub fn begin(
    hwnd: usize,
    scale: f32,
    start: DragOutStart,
    picture: Option<DragImage>,
    set_drop_target_muted: fn(bool),
    post_deferred: impl FnOnce(Box<dyn FnOnce(bool)>) -> bool,
    done: Done,
) {
    begin_with_action(hwnd, scale, start, picture, set_drop_target_muted, post_deferred, None, done);
}

#[allow(clippy::too_many_arguments)]
#[doc(hidden)]
pub fn begin_with_action(
    hwnd: usize,
    scale: f32,
    start: DragOutStart,
    picture: Option<DragImage>,
    set_drop_target_muted: fn(bool),
    post_deferred: impl FnOnce(Box<dyn FnOnce(bool)>) -> bool,
    on_action: Option<OnDragAction>,
    done: Done,
) {
    // Refuse re-entrant drag loops while `DoDragDrop` is already on the stack.
    if DRAGGING.with(Cell::get) { return done(DragOutcome::Cancelled); }
    let id = NEXT_DRAG.fetch_add(1, Ordering::Relaxed);
    let pending = Pending { hwnd, id, start, picture, on_action, done, scale, set_drop_target_muted };
    // One drag at a time: replace and cancel any earlier pending session.
    if let Some(old) = PENDING.with(|p| p.borrow_mut().replace(pending)) {
        (old.done)(DragOutcome::Cancelled);
    }
    let posted = post_deferred(Box::new(move |live| {
        if live {
            run(hwnd, id);
        } else if let Some(p) = PENDING.with(|p| {
            let mut slot = p.borrow_mut();
            slot.as_ref()
                .is_some_and(|cur| cur.hwnd == hwnd && cur.id == id)
                .then(|| slot.take())
                .flatten()
        }) {
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                (p.done)(DragOutcome::Cancelled)
            }))
            .ok();
        }
    }));
    if !posted
        && let Some(p) = PENDING.with(|p| {
            let mut slot = p.borrow_mut();
            slot.as_ref().is_some_and(|cur| cur.id == id).then(|| slot.take()).flatten()
        })
    {
        (p.done)(DragOutcome::Cancelled);
    }
}

/// Runs the pending session to its end and reports how it ended.
fn run(hwnd: usize, id: usize) {
    let Some(mut p) = PENDING.with(|p| {
        let mut slot = p.borrow_mut();
        slot.as_ref().is_some_and(|cur| cur.hwnd == hwnd && cur.id == id).then(|| slot.take()).flatten()
    }) else { return };
    if DRAGGING.with(|d| d.replace(true)) {
        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (p.done)(DragOutcome::Cancelled))).ok();
        return;
    }
    let _guard = DragGuard;
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| session(&mut p)))
        .ok()
        .flatten()
        .unwrap_or(DragOutcome::Cancelled);
    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (p.done)(outcome))).is_err() {
        eprintln!("rune: drag end callback panicked");
    }
}

fn session(p: &mut Pending) -> Option<DragOutcome> {
    let item = &p.start.item;
    // SAFETY: `_ole` ensures the UI thread is an OLE STA apartment before any COM/OLE call and
    // drops last (after `source`, `data`, and `helper`) so `OleUninitialize` runs after every
    // `ComPtr` is released. Media handed to `SetData` with `fRelease = TRUE` belong to `data`.
    unsafe {
        let _ole = OleGuard::init()?;
        let data = populate_data_object(item)?;
        if let Ok(helper) =
            co_create::<IDragSourceHelper>(&CLSID_DRAG_DROP_HELPER, CLSCTX_INPROC_SERVER)
        {
            // Allow drop targets' CFSTR_DROPDESCRIPTION labels ("Copy to …", "Move to …") to
            // render beneath the drag image, including when initialized from a custom bitmap.
            if let Ok(helper2) = helper.cast::<IDragSourceHelper2>() {
                let _ = (helper2.vtbl().SetFlags)(
                    helper2.as_raw(),
                    DSH_ALLOWDROPDESCRIPTIONTEXT as u32,
                );
            }
            let picture = p.picture.as_ref().and_then(|pic| drag_image(pic, &p.start, p.scale));
            match picture {
                Some(shdi) => {
                    let hr = (helper.vtbl().InitializeFromBitmap)(
                        helper.as_raw(),
                        &shdi,
                        data.as_raw(),
                    );
                    if hr.is_err() {
                        rune_win32::Win32::Graphics::Gdi::DeleteObject(shdi.hbmpDragImage);
                    }
                }
                // The shell's own picture of the files, under the pointer.
                None if !clean_win_paths(item.paths()).is_empty() => {
                    let _ = (helper.vtbl().InitializeFromWindow)(
                        helper.as_raw(),
                        ptr::null_mut(),
                        ptr::null(),
                        data.as_raw(),
                    );
                }
                None => {}
            }
        }
        let within_app = item.drops_within_app();
        if !within_app { (p.set_drop_target_muted)(true); }
        let end = Arc::new(AtomicU8::new(SourceEnd::None as u8));
        let source = DropSourceCom::create_with_action(Arc::clone(&end), p.on_action.take());
        let mut effect = DROPEFFECT_NONE;
        let result = HResult(DoDragDrop(data.as_raw(), source.as_raw(), effects(item), &mut effect));
        if !within_app { (p.set_drop_target_muted)(false); }
        Some(outcome(result, effect, SourceEnd::from_raw(end.load(Ordering::Acquire))))
    }
}

#[cfg(test)]
use crate::clipboard::windows::formats::{FormatCache, MAX_CUSTOM_FORMATS};
use crate::clipboard::windows::formats::{
    custom_format, html_format, png_format, rtf_format, url_a_format, url_w_format,
};

/// Writes Windows `UniformResourceLocatorW` (UTF-16LE) and, when ASCII, `UniformResourceLocator`
/// onto `data`, returning `true` if at least one URL format was attached.
///
/// # Safety
/// The caller must have initialized COM/OLE on the current thread and pass a live `IDataObject`.
unsafe fn write_url_formats(data: &ComPtr<IDataObject>, url: &str) -> bool {
    use crate::clipboard::windows::{WinClipboardTarget, encode_drag_url};

    let mut wrote = false;
    for encoded in encode_drag_url(url) {
        let fmt = match encoded.target {
            WinClipboardTarget::UrlW => url_w_format(),
            WinClipboardTarget::UrlA => url_a_format(),
            _ => 0,
        };
        if fmt == 0 {
            continue;
        }
        let Some(medium) = hglobal(&encoded.bytes) else {
            continue;
        };
        // SAFETY: caller ensures COM/OLE is initialized and `medium` is a valid owned HGLOBAL.
        unsafe { set(data, fmt, medium) };
        wrote = true;
    }
    wrote
}

/// Builds and populates the shell `IDataObject` with built-in formats (files, web URL, PNG, text)
/// and any MIME entries from `DragItem::data` (mapping `text/html` -> `HTML Format` with `CF_HTML`
/// framing, `text/rtf` / `application/rtf` -> `Rich Text Format`, `text/plain` -> `CF_UNICODETEXT`
/// when not already provided via `DragItem::text`, `image/png` -> `PNG`, and non-file
/// `text/uri-list` URLs -> `UniformResourceLocatorW` / `UniformResourceLocator`, while registering
/// other custom MIME names verbatim).
///
/// # Safety
/// The caller must have initialized COM/OLE on the current thread (for example via
/// `OleInitialize`) before calling this function.
#[doc(hidden)]
pub unsafe fn populate_data_object(item: &DragItem) -> Option<ComPtr<IDataObject>> {
    use crate::clipboard::windows::{
        WinClipboardTarget, WinFormatKind, encode_drag_mime, encode_utf16_nul, mime_to_win_format,
    };

    // SAFETY: caller ensures COM/OLE is initialized on this thread; every HGLOBAL handed to
    // `set` is either owned by `data` on success or freed on error.
    unsafe {
        let data = data_object(item)?;
        let mut has_png = false;
        if let Some(png) = item.png_data() {
            let fmt = png_format();
            if fmt != 0 {
                set(&data, fmt, hglobal(png)?);
                has_png = true;
            }
        }
        let mut has_text = false;
        if let Some(text) = item.plain_text() {
            set(&data, CF_UNICODETEXT, hglobal(&encode_utf16_nul(text))?);
            has_text = true;
        }
        let paths = clean_win_paths(item.paths());
        let mut has_url = false;
        let mut fallback_url: Option<String> = None;
        if paths.is_empty()
            && let Some(url) = item.url_str()
            && write_url_formats(&data, url)
        {
            has_url = true;
            fallback_url = Some(url.to_owned());
        }
        let mut has_html = false;
        let mut has_rtf = false;
        let materialized = item.materialize_custom_data();
        for (mime, bytes) in materialized.iter().map(|(m, b)| (*m, b.as_ref())) {
            if !has_url
                && paths.is_empty()
                && mime_to_win_format(mime) == WinFormatKind::HDrop
                && let Some(url) = crate::clipboard::uri_list::parse_first_url(bytes)
                && write_url_formats(&data, &url)
            {
                has_url = true;
                fallback_url = Some(url);
            }
            let Some(encoded) = encode_drag_mime(mime, bytes, has_text, has_html, has_rtf, has_png) else {
                continue;
            };
            let fmt = match encoded.target {
                WinClipboardTarget::UnicodeText => CF_UNICODETEXT,
                WinClipboardTarget::HtmlFormat => {
                    let id = html_format();
                    if id == 0 { continue; }
                    id
                }
                WinClipboardTarget::Rtf => {
                    let id = rtf_format();
                    if id == 0 { continue; }
                    id
                }
                WinClipboardTarget::Png => {
                    let id = png_format();
                    if id == 0 { continue; }
                    id
                }
                WinClipboardTarget::UrlW => {
                    let id = url_w_format();
                    if id == 0 { continue; }
                    id
                }
                WinClipboardTarget::UrlA => {
                    let id = url_a_format();
                    if id == 0 { continue; }
                    id
                }
                WinClipboardTarget::Custom(name) => {
                    let Some(id) = custom_format(name) else { continue };
                    id
                }
            };
            let Some(medium) = hglobal(&encoded.bytes) else { continue };
            set(&data, fmt, medium);
            match encoded.target {
                WinClipboardTarget::UnicodeText => has_text = true,
                WinClipboardTarget::HtmlFormat => has_html = true,
                WinClipboardTarget::Rtf => has_rtf = true,
                WinClipboardTarget::Png => has_png = true,
                WinClipboardTarget::UrlW | WinClipboardTarget::UrlA => has_url = true,
                WinClipboardTarget::Custom(_) => {}
            }
        }
        if !has_text {
            if let Some(first) = paths.first() {
                if !item.is_files_only() {
                    set(&data, CF_UNICODETEXT, hglobal(&encode_utf16_nul(first))?);
                }
            } else if let Some(url) = &fallback_url {
                set(&data, CF_UNICODETEXT, hglobal(&encode_utf16_nul(url))?);
            }
        }
        if !item.promises().is_empty() {
            return Some(super::windows_promise::wrap_with_promises(data, item.promises().to_vec()));
        }
        Some(data)
    }
}

/// The shell's data object for the files (their folder's items, when they share one), else an
/// empty one; the shell's takes any format `SetData` gives it, which the drag image needs.
unsafe fn data_object(item: &DragItem) -> Option<ComPtr<IDataObject>> {
    // SAFETY: each ID list made here is freed before returning; the data object copies them.
    unsafe {
        let paths = clean_win_paths(item.paths());
        let full: Vec<*mut ITEMIDLIST> =
            paths.iter().map(|f| ILCreateFromPathW(wide(f).as_ptr())).collect();
        let shell = if !full.is_empty() && full.iter().all(|p| !p.is_null()) {
            let parent = ILClone(full[0]);
            let ok = !parent.is_null()
                && ILRemoveLastID(parent) != 0
                && full.iter().all(|&f| ILIsParent(parent, f, TRUE) != 0);
            let children: Vec<*const ITEMIDLIST> =
                full.iter().map(|&f| ILFindLastID(f).cast_const()).collect();
            let data = ok.then(|| create_shell_data_object(parent, &children)).flatten();
            if !parent.is_null() { ILFree(parent); }
            data
        } else { None };
        for f in full.into_iter().filter(|p| !p.is_null()) { ILFree(f); }
        if let Some(data) = shell { return Some(data); }
        let data = create_shell_data_object(ptr::null(), &[])?;
        if !paths.is_empty() { set(&data, CF_HDROP, drop_files(item)?); }
        Some(data)
    }
}

/// A `CF_HDROP` medium: `DROPFILES` and the sanitized paths, each NUL-terminated, then one more
/// NUL. Returns `None` if no valid paths remain.
fn drop_files(item: &DragItem) -> Option<HGLOBAL> {
    let paths = clean_win_paths(item.paths());
    if paths.is_empty() {
        return None;
    }
    // DROPFILES: pFiles, pt, fNC, fWide.
    let header: [u32; 5] = [20, 0, 0, 0, 1];
    let mut bytes: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
    // Encode each path's UTF-16 units straight into the medium, with no per-path or whole-list
    // `u16` buffer in between.
    for f in &paths {
        bytes.extend(f.encode_utf16().chain([0]).flat_map(u16::to_le_bytes));
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    hglobal(&bytes)
}

pub(super) fn hglobal(bytes: &[u8]) -> Option<HGLOBAL> {
    use rune_win32::Win32::Foundation::GlobalFree;
    use rune_win32::Win32::System::Memory::{GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock};
    // SAFETY: a new zeroed movable block of at least 1 byte (Windows refuses to lock a 0-byte
    // GMEM_MOVEABLE handle), filled while locked and freed if locking fails.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        if h.is_null() { return None; }
        let p = GlobalLock(h);
        if p.is_null() {
            GlobalFree(h);
            return None;
        }
        if !bytes.is_empty() {
            ptr::copy_nonoverlapping(bytes.as_ptr(), p.cast(), bytes.len());
        }
        GlobalUnlock(h);
        Some(h)
    }
}

/// Hands `medium` to `data` as `format`; the data object owns it on success, otherwise it is
/// freed here so a refused format does not leak.
unsafe fn set(data: &ComPtr<IDataObject>, format: u16, medium: HGLOBAL) {
    let format = FORMATETC {
        cfFormat: format,
        ptd: ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    let stg = STGMEDIUM {
        tymed: TYMED_HGLOBAL as u32,
        u: STGMEDIUM_0 { hGlobal: medium },
        pUnkForRelease: ptr::null_mut(),
    };
    // SAFETY: a valid format and an HGLOBAL medium the call takes ownership of on success.
    if unsafe { (data.vtbl().SetData)(data.as_raw(), &format, &stg, TRUE) }.is_err() {
        // SAFETY: `SetData` failed, so ownership of `medium` remained with the caller.
        unsafe { rune_win32::Win32::Foundation::GlobalFree(medium); }
    }
}

/// Maximum byte size accepted for a 32-bit BGRA Win32 drag-image DIB section (64 MiB).
#[cfg(any(test, feature = "png"))]
const MAX_DRAG_IMAGE_DIB_BYTES: usize = 64 * 1024 * 1024;

/// Validates `width` x `height` for a top-down 32-bit BGRA DIB section and computes its clamped
/// pointer hotspot offset.
///
/// Returns `(bi_width, height, bi_height, byte_len, (offset_x, offset_y))`, where `bi_height` is
/// `-height` for a top-down DIB.
#[cfg(any(test, feature = "png"))]
fn drag_image_dib_layout(
    width: u32,
    height: u32,
    picture: &DragImage,
    bounds: [f32; 4],
    press: (f32, f32),
    scale: f32,
) -> Option<(i32, i32, i32, usize, (i32, i32))> {
    if width == 0 || height == 0 {
        return None;
    }
    let w = i32::try_from(width).ok()?;
    let h = i32::try_from(height).ok()?;
    let neg_h = h.checked_neg()?;
    let w_usize = usize::try_from(w).ok()?;
    let h_usize = usize::try_from(h).ok()?;
    let byte_len = w_usize.checked_mul(h_usize)?.checked_mul(4)?;
    if byte_len > MAX_DRAG_IMAGE_DIB_BYTES {
        return None;
    }
    let eff_scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
    let [fx, fy, fw, fh] = picture.frame(bounds, press, (w as f32 / eff_scale, h as f32 / eff_scale));
    let clamp_axis = |origin: f32, extent: f32, cursor: f32, limit: i32| -> i32 {
        if !origin.is_finite() || !extent.is_finite() || !cursor.is_finite() {
            return 0;
        }
        let scaled = ((cursor - origin) / extent.max(1.0)) * limit as f32;
        if scaled.is_finite() {
            (scaled.round().clamp(0.0, limit as f32) as i32).clamp(0, limit)
        } else {
            0
        }
    };
    let offset = (clamp_axis(fx, fw, press.0, w), clamp_axis(fy, fh, press.1, h));
    Some((w, h, neg_h, byte_len, offset))
}

/// The picture as the drag image manager takes it: a top-down 32-bit DIB of premultiplied BGRA,
/// with where the pointer sits in it.
#[cfg(feature = "png")]
fn drag_image(picture: &DragImage, start: &DragOutStart, scale: f32) -> Option<SHDRAGIMAGE> {
    let rgba = rune_image::png_rgba8(picture.png_data()).ok()?;
    let (w, h, neg_h, byte_len, (ox, oy)) =
        drag_image_dib_layout(rgba.width(), rgba.height(), picture, start.bounds, start.press, scale)?;
    if rgba.as_raw().len() != byte_len {
        return None;
    }
    let offset = POINT { x: ox, y: oy };
    use rune_win32::Win32::Graphics::Gdi::{BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateDIBSection, DIB_RGB_COLORS, DeleteObject};
    // SAFETY: a plain C struct, all zeroes valid.
    let mut info: BITMAPINFO = unsafe { std::mem::zeroed() };
    info.bmiHeader = BITMAPINFOHEADER { biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: neg_h, biPlanes: 1, biBitCount: 32, biCompression: BI_RGB, biSizeImage: 0, biXPelsPerMeter: 0, biYPelsPerMeter: 0, biClrUsed: 0, biClrImportant: 0 };
    let mut bits: *mut c_void = ptr::null_mut();
    // SAFETY: a DIB section of validated w x h 32-bit pixels (top-down via neg_h), which `bits` then points into.
    let bitmap = unsafe { CreateDIBSection(ptr::null_mut(), &info, DIB_RGB_COLORS, &mut bits, ptr::null_mut(), 0) };
    if bitmap.is_null() { return None; }
    if bits.is_null() {
        // SAFETY: `CreateDIBSection` returned a non-null `HBITMAP` without a backing pixel buffer.
        unsafe { DeleteObject(bitmap); }
        return None;
    }
    // SAFETY: `drag_image_dib_layout` validated `byte_len == w * h * 4 <= MAX_DRAG_IMAGE_DIB_BYTES`,
    // matching the backing buffer of the 32-bit `CreateDIBSection` returned above.
    let out = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), byte_len) };
    for (o, p) in out.as_chunks_mut::<4>().0.iter_mut().zip(rgba.pixels()) {
        let a = u32::from(p[3]);
        let pre = |c: u8| ((u32::from(c) * a + 127) / 255) as u8;
        o.copy_from_slice(&[pre(p[2]), pre(p[1]), pre(p[0]), p[3]]);
    }
    Some(SHDRAGIMAGE { sizeDragImage: SIZE { cx: w, cy: h }, ptOffset: offset, hbmpDragImage: bitmap, crColorKey: 0xFFFF_FFFF })
}

#[cfg(not(feature = "png"))]
fn drag_image(_picture: &DragImage, _start: &DragOutStart, _scale: f32) -> Option<SHDRAGIMAGE> {
    None
}

/// Maps offered operations to OLE `DROPEFFECT` flags; `DragOperation::Ask` has no Win32
/// equivalent and is ignored.
fn effects(item: &DragItem) -> DROPEFFECT {
    [(DragOperation::Copy, DROPEFFECT_COPY), (DragOperation::Move, DROPEFFECT_MOVE), (DragOperation::Link, DROPEFFECT_LINK)]
        .into_iter().filter(|&(op, _)| item.offers(op)).fold(DROPEFFECT_NONE, |m, (_, e)| m | e)
}

/// How [`DropSourceCom::query_continue_drag`] told OLE to end the drag loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
enum SourceEnd {
    /// OLE ended the loop without `QueryContinueDrag` asking to drop or cancel
    /// (for example capture loss, `WM_CANCELMODE`, or an OLE error).
    None = 0,
    /// `QueryContinueDrag` saw Escape and returned `DRAGDROP_S_CANCEL`.
    Escaped = 1,
    /// `QueryContinueDrag` saw left-button release and returned `DRAGDROP_S_DROP`.
    Released = 2,
}

impl SourceEnd {
    fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Escaped,
            2 => Self::Released,
            _ => Self::None,
        }
    }
}

fn outcome(result: HResult, effect: DROPEFFECT, end: SourceEnd) -> DragOutcome {
    if result == HResult(DRAGDROP_S_DROP) {
        if effect & DROPEFFECT_COPY != 0 { DragOutcome::Copied }
        else if effect & DROPEFFECT_MOVE != 0 { DragOutcome::Moved }
        else if effect & DROPEFFECT_LINK != 0 { DragOutcome::Linked }
        else { DragOutcome::NotAccepted }
    } else if result == HResult(DRAGDROP_S_CANCEL) {
        match end {
            SourceEnd::Escaped => DragOutcome::Escaped,
            SourceEnd::Released => DragOutcome::NotAccepted,
            SourceEnd::None => DragOutcome::Cancelled,
        }
    } else {
        DragOutcome::Cancelled
    }
}

pub(super) fn wide(s: &str) -> Vec<u16> { rune_core::text::encode_wide_nul(s) }

/// A path as the shell parses it: backslashes.
fn native(path: &std::path::Path) -> String { path_text(path).replace('/', "\\") }

/// Converts `paths` via [`native`] and drops empty entries or entries containing an interior NUL
/// (which would split into extra items inside a double-NUL-terminated `CF_HDROP` list or truncate
/// `ILCreateFromPathW`).
fn clean_win_paths(paths: &[std::path::PathBuf]) -> Vec<String> {
    paths
        .iter()
        .filter_map(|f| {
            let s = native(f);
            (!s.is_empty() && !s.contains('\0')).then_some(s)
        })
        .collect()
}

fn effect_to_operation(effect: DROPEFFECT) -> Option<DragOperation> {
    if effect & DROPEFFECT_COPY != 0 { Some(DragOperation::Copy) }
    else if effect & DROPEFFECT_MOVE != 0 { Some(DragOperation::Move) }
    else if effect & DROPEFFECT_LINK != 0 { Some(DragOperation::Link) }
    else { None }
}

/// Ends the drag when the left button comes up, cancels it on Escape; the system's cursors.
#[repr(C)]
struct DropSourceCom {
    vtbl: *const IDropSourceVtbl,
    refs: AtomicU32,
    end: Arc<AtomicU8>,
    last_action: Cell<Option<DragOperation>>,
    on_action: Option<OnDragAction>,
}

const _: () = {
    assert!(std::mem::offset_of!(DropSourceCom, vtbl) == 0);
};

// SAFETY: `DropSourceCom` is `#[repr(C)]` with its single `IDropSourceVtbl` pointer at slot 0,
// allocated via `Box::into_raw` with initial refcount 1.
unsafe impl ComServer for DropSourceCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }

    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IDropSource::IID { Some(this.cast::<c_void>()) } else { None }
    }
}

impl DropSourceCom {
    const VTBL: IDropSourceVtbl = IDropSourceVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        QueryContinueDrag: Self::query_continue_drag,
        GiveFeedback: Self::give_feedback,
    };

    #[cfg(test)]
    fn create(end: Arc<AtomicU8>) -> ComPtr<IDropSource> {
        Self::create_with_action(end, None)
    }

    fn create_with_action(
        end: Arc<AtomicU8>,
        on_action: Option<OnDragAction>,
    ) -> ComPtr<IDropSource> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl: &Self::VTBL,
            refs: AtomicU32::new(1),
            end,
            last_action: Cell::new(None),
            on_action,
        }))
        .cast::<c_void>();
        // SAFETY: `raw` is a non-null `DropSourceCom` with `IDropSourceVtbl` at offset 0 and refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn query_continue_drag(
        this: *mut c_void,
        escape: BOOL,
        keys: MODIFIERKEYS_FLAGS,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult::E_UNEXPECTED, || {
            // SAFETY: `this` is slot 0 of a live `DropSourceCom`.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            if escape != 0 {
                base.end.store(SourceEnd::Escaped as u8, Ordering::Release);
                return HResult(DRAGDROP_S_CANCEL);
            }
            if keys & MK_LBUTTON == 0 {
                base.end.store(SourceEnd::Released as u8, Ordering::Release);
                return HResult(DRAGDROP_S_DROP);
            }
            HResult::S_OK
        })
    }

    unsafe extern "system" fn give_feedback(this: *mut c_void, effect: DROPEFFECT) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard_hr(HResult(DRAGDROP_S_USEDEFAULTCURSORS), || {
            // SAFETY: `this` is slot 0 of a live `DropSourceCom` called on the OLE STA UI thread.
            let base = unsafe { &*base_from_slot::<Self, 0>(this) };
            let next = effect_to_operation(effect);
            if base.last_action.replace(next) != next
                && let Some(cb) = &base.on_action
            {
                report_action(cb.as_ref(), next);
            }
            HResult(DRAGDROP_S_USEDEFAULTCURSORS)
        })
    }
}

#[cfg(test)]
#[path = "windows_tests.rs"]
mod tests;
