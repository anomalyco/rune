//! Files dragged in from other apps, through Rune's own OLE drop target. winit's (its
//! `with_drag_and_drop`) initialises OLE and registers its target inside `CreateWindowExW`, which
//! costs a new window about 8,400 µs and six shell DLLs before its first frame; Rune creates
//! windows without it and registers this target once the window has shown (`install`), so a
//! drag can only start after a frame a person has seen anyway. The steps reach the host as
//! macOS's do (`platform::macos::drop`): with the pointer's place in window points, drained each
//! turn by `Host::flush_files`.
//!
//! Each OLE step forwards to the shell's `IDropTargetHelper` (`CLSID_DragDropHelper`), created
//! lazily on the first drag so window creation stays free, which keeps the drag image visible
//! over Rune windows (both drags from Explorer and `DragItem::within_app`). Apps may also
//! choose Copy/Move/Link/None and set a `CFSTR_DROPDESCRIPTION` label via `El::drop_feedback`
//! or `Tx::set_drop_operation` / `Tx::set_drop_description`, applied in `set_feedback`.

#![cfg_attr(target_os = "windows", allow(unsafe_code))]

#[cfg(target_os = "windows")]
mod promise;
#[cfg(target_os = "windows")]
mod session;
#[cfg(target_os = "windows")]
mod text;
#[cfg(all(test, not(target_os = "windows")))]
use crate::platform::win32_drop_target_session as session;

/// Per-registration COM STA (`OleInitialize` / `OleUninitialize`) balance state (per-thread, never global).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct OleApartment { initialized: bool }

impl OleApartment {
    pub(crate) const fn initialized() -> Self { Self { initialized: true } }
    pub(crate) fn take_uninitialize(&mut self) -> bool { std::mem::replace(&mut self.initialized, false) }
}

/// Runs an `IDropTarget` body inside `catch_unwind`, mapping panics to `(Some(EFFECT_NONE), Ok(()))`.
pub(crate) fn run_com_drop_guarded<E>(f: impl FnOnce() -> Result<(), E>) -> (Option<u32>, Result<(), E>) {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(res) => (None, res),
        Err(_) => { eprintln!("rune: OLE drop target callback panicked"); (Some(session::EFFECT_NONE), Ok(())) }
    }
}

#[cfg(target_os = "windows")]
#[cfg_attr(test, path = ".")]
mod imp {
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use windows::Win32::Foundation::{HGLOBAL, HWND, POINT, POINTL};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, CoCreateInstance, DVASPECT_CONTENT, FORMATETC, IDataObject, STGMEDIUM,
    STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    IDropTarget, IDropTarget_Impl, OleInitialize, OleUninitialize, RegisterDragDrop,
    ReleaseStgMedium, RevokeDragDrop,
};
use windows::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT, MODIFIERKEYS_FLAGS};
use windows::Win32::UI::Shell::{
    CFSTR_DROPDESCRIPTION, CLSID_DragDropHelper, DROPDESCRIPTION, DROPIMAGE_COPY,
    DROPIMAGE_INVALID, DROPIMAGE_LABEL, DROPIMAGE_LINK, DROPIMAGE_MOVE, DROPIMAGE_NONE,
    DROPIMAGE_WARNING, DROPIMAGETYPE, IDropTargetHelper,
};
use windows::core::{Ref, implement};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use rune_core::machine::Attempt;

use crate::drag_out::{DragOperation, DragOperations};
use crate::el::{DropDescription, DropDescriptionKind, DropFeedback};
use crate::window::FileStep;

use super::{OleApartment, run_com_drop_guarded, session};
use session::{
    DescriptionPost, EndedSession, EnterInput, HelperEnterPost, SessionMachine, resolve_effect_bits,
};
#[cfg(test)]
pub(super) use session::SessionState;

const _: () = {
    assert!(DROPEFFECT_NONE.0 == session::EFFECT_NONE);
    assert!(DROPEFFECT_COPY.0 == session::EFFECT_COPY);
    assert!(DROPEFFECT_MOVE.0 == session::EFFECT_MOVE);
    assert!(DROPEFFECT_LINK.0 == session::EFFECT_LINK);
};

/// Win32 OLE `MK_ALT` modifier flag (`oleidl.h`).
const MK_ALT: u32 = 0x0020;

/// What a registered window's target has seen since its host last looked.
pub(super) struct Dest {
    /// Identifies one registration so an older guard or COM object cannot touch a later window
    /// that reused the same HWND.
    pub(super) token: u64,
    steps: Vec<FileStep>,
    /// Lazily created shell drag-image helper (`CLSID_DragDropHelper`).
    helper: Option<IDropTargetHelper>,
    /// Explicit per-drag session state fenced by a monotonic `Attempt` against STA COM re-entrancy.
    session: SessionMachine<IDataObject>,
    ole: OleApartment,
}

impl Dest {
    fn new(token: u64) -> Self {
        Self { token, steps: Vec::new(), helper: None, session: SessionMachine::default(), ole: OleApartment::default() }
    }
}

thread_local! {
    /// By HWND: drop targets live on the UI thread that registered them, as OLE calls them there.
    pub(super) static DESTS: RefCell<HashMap<isize, Dest>> = RefCell::new(HashMap::new());
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
    /// A drag out of this app runs that its windows don't take (`DragItem::within_app` off).
    static MUTED: Cell<bool> = const { Cell::new(false) };
}

/// Revokes the window's OLE drop target and prunes its `DESTS` entry when dropped, before the
/// window's HWND is destroyed, so a later window that reuses the same handle registers cleanly
/// and inherits no stale drag state.
pub(crate) struct DropTarget {
    pub(super) hwnd: isize,
    pub(super) token: u64,
}

impl Drop for DropTarget {
    fn drop(&mut self) {
        uninstall_hwnd(self.hwnd, self.token);
    }
}

/// While a drag out of the app runs, its windows refuse it, as they refuse it on macOS, so a
/// drag let go over the app ends cancelled instead of handing the app its own files.
pub(crate) fn mute(on: bool) {
    MUTED.with(|m| m.set(on));
}

fn hwnd(window: &winit::window::Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(HWND(h.hwnd.get() as *mut _)),
        _ => None,
    }
}

fn claim(hwnd: isize) -> Option<u64> {
    let token = NEXT_TOKEN.with(|n| {
        let next = n.get();
        n.set(next.wrapping_add(1).max(1));
        next
    });
    DESTS.with(|d| {
        let mut d = d.borrow_mut();
        if d.contains_key(&hwnd) {
            return None;
        }
        d.insert(hwnd, Dest::new(token));
        Some(token)
    })
}

fn forget(hwnd: isize, token: u64) -> Option<Dest> {
    DESTS.try_with(|d| {
        let mut d = d.borrow_mut();
        if d.get(&hwnd).is_some_and(|dest| dest.token == token) {
            d.remove(&hwnd)
        } else {
            None
        }
    }).ok().flatten()
}

fn cleanup_ended_session(
    hwnd: isize,
    token: u64,
    ended: EndedSession<IDataObject>,
    helper: Option<&IDropTargetHelper>,
    emit_leave: bool,
) {
    if emit_leave && ended.files {
        push(hwnd, token, FileStep::Leave);
    }
    if ended.wrote_description && let Some(data) = ended.data.as_ref() {
        write_drop_description(data, None);
    }
    if ended.helper_active && let Some(helper) = helper {
        // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
        unsafe { helper.DragLeave().ok(); }
    }
    drop(ended.data);
}

pub(super) fn uninstall_hwnd(hwnd: isize, token: u64) {
    let Some(mut dest) = forget(hwnd, token) else { return };
    let uninit = dest.ole.take_uninitialize();
    if let Some(ended) = dest.session.end_session() {
        cleanup_ended_session(hwnd, token, ended, dest.helper.as_ref(), false);
    }
    dest.helper = None;
    drop(dest);
    // SAFETY: `hwnd` was registered on this UI thread; COM pointers in `dest` dropped before `OleUninitialize`.
    unsafe {
        RevokeDragDrop(HWND(hwnd as *mut _)).ok();
        if uninit { OleUninitialize(); }
    }
}

/// Registers the window's drop target, once; after its first frame has shown. The returned guard
/// revokes the target and prunes `DESTS` when the window goes.
pub(crate) fn install(window: &winit::window::Window) -> Option<DropTarget> {
    let hwnd = hwnd(window)?;
    install_hwnd(hwnd)
}

pub(super) fn install_hwnd(hwnd: HWND) -> Option<DropTarget> {
    let key = hwnd.0 as isize;
    let token = claim(key)?;
    // SAFETY: the UI thread enters OLE's STA; `OleUninitialize` balances every successful `OleInitialize`.
    unsafe {
        if OleInitialize(None).is_err() { forget(key, token); return None; }
        let mut ole = OleApartment::initialized();
        DESTS.with(|d| if let Some(dest) = d.borrow_mut().get_mut(&key).filter(|dest| dest.token == token) {
            dest.ole = std::mem::take(&mut ole);
        });
        if ole.take_uninitialize() { OleUninitialize(); return None; }
        let target: IDropTarget = Target { hwnd: key, token }.into();
        if RegisterDragDrop(hwnd, &target).is_err() {
            drop(target);
            if forget(key, token).is_some_and(|mut dest| dest.ole.take_uninitialize()) { OleUninitialize(); }
            return None;
        }
    }
    Some(DropTarget { hwnd: key, token })
}

/// What the window's target saw since the last call.
pub(crate) fn take(window: &winit::window::Window) -> Vec<FileStep> {
    let Some(hwnd) = hwnd(window) else { return Vec::new() };
    take_hwnd(hwnd.0 as isize)
}

pub(super) fn take_hwnd(hwnd: isize) -> Vec<FileStep> {
    DESTS.with(|d| d.borrow_mut().get_mut(&hwnd).map(|d| std::mem::take(&mut d.steps)).unwrap_or_default())
}

/// Applies the latest evaluated [`DropFeedback`] from the runtime frame to the window's active
/// OLE drag target, immediately updating `CFSTR_DROPDESCRIPTION` and `IDropTargetHelper` when
/// a drag is in flight over `window`.
pub(crate) fn set_feedback(window: &winit::window::Window, feedback: Option<&DropFeedback>) {
    let Some(hwnd) = hwnd(window) else { return };
    set_feedback_hwnd(hwnd.0 as isize, feedback);
}

pub(super) fn set_feedback_hwnd(hwnd: isize, feedback: Option<&DropFeedback>) {
    let update = DESTS.with(|d| {
        let mut d = d.borrow_mut();
        let dest = d.get_mut(&hwnd)?;
        let plan = dest.session.set_feedback(feedback.cloned())?;
        Some((dest.token, dest.helper.clone(), plan))
    });
    let Some((token, helper, plan)) = update else { return };
    if plan.desc_changed && let Some(data) = plan.data.as_ref() {
        apply_description(hwnd, token, plan.attempt, data, plan.desired.as_ref());
    }
    let helper_target = if plan.desc_changed {
        DESTS.with(|d| {
            let d = d.borrow();
            let dest = d.get(&hwnd).filter(|dest| dest.token == token)?;
            dest.session.helper_over_target(plan.attempt)
        })
    } else {
        Some((plan.last_pt, plan.new_effect))
    };
    if let (Some(helper), Some(((x, y), effect))) = (helper, helper_target) {
        let pt = POINT { x, y };
        // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
        unsafe { helper.DragOver(&pt, DROPEFFECT(effect)).ok(); }
    }
}

pub(super) fn push_step(hwnd: isize, token: u64, step: FileStep) -> bool {
    DESTS.with(|d| {
        let mut d = d.borrow_mut();
        let Some(dest) = d.get_mut(&hwnd).filter(|dest| dest.token == token) else { return false };
        if matches!(step, FileStep::Move(_) | FileStep::MoveWith { .. })
            && matches!(dest.steps.last(), Some(FileStep::Move(_) | FileStep::MoveWith { .. }))
        {
            dest.steps.pop();
        }
        dest.steps.push(step);
        true
    })
}

fn push(hwnd: isize, token: u64, step: FileStep) -> bool {
    if !push_step(hwnd, token, step) {
        return false;
    }
    // Turns the loop, whose `about_to_wait` drains the step (`Host::flush_files`).
    // SAFETY: a message with no meaning to a window we own.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW(
            hwnd as _,
            windows_sys::Win32::UI::WindowsAndMessaging::WM_NULL,
            0,
            0,
        );
    }
    true
}

#[cfg(test)]
pub(super) fn set_files_for(hwnd: isize, token: u64, files: bool) {
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&hwnd).filter(|dest| dest.token == token) {
            dest.session.set_files_for_test(files);
        }
    });
}

#[cfg(test)]
pub(super) fn files_for(hwnd: isize, token: u64) -> bool {
    DESTS.with(|d| {
        d.borrow().get(&hwnd).is_some_and(|d| {
            d.token == token && matches!(d.session.state(), SessionState::Active(s) if s.files)
        })
    })
}

#[cfg(test)]
pub(super) fn set_helper_for(hwnd: isize, token: u64, helper: IDropTargetHelper) {
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&hwnd).filter(|dest| dest.token == token) {
            dest.helper = Some(helper);
        }
    });
}

fn ensure_helper(hwnd: isize, token: u64) -> Option<IDropTargetHelper> {
    let existing = DESTS.with(|d| {
        let d = d.borrow();
        let dest = d.get(&hwnd).filter(|dest| dest.token == token)?;
        Some(dest.helper.clone())
    })?;
    if let Some(helper) = existing {
        return Some(helper);
    }
    // SAFETY: OLE/COM is initialized on this UI thread (by `install_hwnd`); `DESTS` is not borrowed.
    let created = unsafe {
        CoCreateInstance::<_, IDropTargetHelper>(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok()
    }?;
    DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&hwnd).filter(|dest| dest.token == token) {
            if dest.helper.is_none() {
                dest.helper = Some(created.clone());
            }
            dest.helper.clone()
        } else {
            None
        }
    })
}

fn apply_description(
    hwnd: isize,
    token: u64,
    attempt: Attempt,
    data: &IDataObject,
    desired: Option<&DropDescription>,
) {
    let ok = write_drop_description(data, desired);
    let post = DESTS.with(|d| {
        if let Some(dest) = d.borrow_mut().get_mut(&hwnd).filter(|dest| dest.token == token) {
            dest.session.finish_description(attempt, desired, ok)
        } else if ok && desired.is_some() {
            DescriptionPost::StaleUndo
        } else {
            DescriptionPost::StaleIgnored
        }
    });
    if post == DescriptionPost::StaleUndo {
        write_drop_description(data, None);
    }
}

/// Converts OLE `grfKeyState` (`MK_SHIFT`, `MK_CONTROL`, `MK_ALT`) into Rune's `Mods`.
/// On Windows `cmd` mirrors `ctrl` per `Mods`'s cross-platform convention.
fn mods_from_key_state(keys: MODIFIERKEYS_FLAGS) -> crate::Mods {
    let ctrl = keys.0 & MK_CONTROL.0 != 0;
    crate::Mods {
        shift: keys.0 & MK_SHIFT.0 != 0,
        cmd: ctrl,
        alt: keys.0 & MK_ALT != 0,
        ctrl,
        logo: false,
    }
}

fn operations_from_effect(effect: DROPEFFECT) -> DragOperations {
    let mut ops = DragOperations::NONE;
    if effect.0 & DROPEFFECT_COPY.0 != 0 { ops = ops.with(DragOperation::Copy); }
    if effect.0 & DROPEFFECT_MOVE.0 != 0 { ops = ops.with(DragOperation::Move); }
    if effect.0 & DROPEFFECT_LINK.0 != 0 { ops = ops.with(DragOperation::Link); }
    ops
}

fn operation_from_effect(effect: DROPEFFECT) -> Option<DragOperation> {
    if effect.0 & DROPEFFECT_COPY.0 != 0 { Some(DragOperation::Copy) }
    else if effect.0 & DROPEFFECT_MOVE.0 != 0 { Some(DragOperation::Move) }
    else if effect.0 & DROPEFFECT_LINK.0 != 0 { Some(DragOperation::Link) }
    else { None }
}

fn resolve_effect(has_files: bool, allowed: DROPEFFECT, feedback: Option<&DropFeedback>) -> DROPEFFECT {
    DROPEFFECT(resolve_effect_bits(has_files, allowed.0, feedback))
}

fn read_allowed(out: *mut DROPEFFECT) -> DROPEFFECT {
    if out.is_null() {
        DROPEFFECT_NONE
    } else {
        // SAFETY: OLE passes the allowed drop-effect bitmask in `*pdwEffect` on entry.
        unsafe { *out }
    }
}

fn write_effect(out: *mut DROPEFFECT, effect: DROPEFFECT) {
    if !out.is_null() {
        // SAFETY: OLE's out parameter for the effect the target offers.
        unsafe { *out = effect; }
    }
}

fn drop_image_type(kind: DropDescriptionKind) -> DROPIMAGETYPE {
    match kind {
        DropDescriptionKind::None => DROPIMAGE_NONE,
        DropDescriptionKind::Copy => DROPIMAGE_COPY,
        DropDescriptionKind::Move => DROPIMAGE_MOVE,
        DropDescriptionKind::Link => DROPIMAGE_LINK,
        DropDescriptionKind::Label => DROPIMAGE_LABEL,
        DropDescriptionKind::Warning => DROPIMAGE_WARNING,
    }
}

/// Copies `text` into a NUL-terminated fixed UTF-16 buffer, stripping interior NULs and truncating
/// without splitting surrogate pairs.
fn write_wide_fixed<const N: usize>(text: &str, out: &mut [u16; N]) {
    out.fill(0);
    let cap = N.saturating_sub(1);
    if cap == 0 { return; }
    let mut len = 0usize;
    for ch in text.chars() {
        if ch == '\0' { continue; }
        let mut units = [0u16; 2];
        let encoded = ch.encode_utf16(&mut units);
        if len + encoded.len() > cap { break; }
        out[len..len + encoded.len()].copy_from_slice(encoded);
        len += encoded.len();
    }
}

pub(super) fn drop_description_format() -> u16 {
    static FORMAT: OnceLock<u16> = OnceLock::new();
    // SAFETY: `CFSTR_DROPDESCRIPTION` is a static NUL-terminated UTF-16 string ("DropDescription").
    *FORMAT.get_or_init(|| unsafe {
        windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW(CFSTR_DROPDESCRIPTION.as_ptr()) as u16
    })
}

fn build_drop_description(desc: Option<&DropDescription>) -> DROPDESCRIPTION {
    let mut raw = DROPDESCRIPTION::default();
    match desc {
        Some(d) => {
            let mut message = [0u16; 260];
            let mut insert = [0u16; 260];
            write_wide_fixed(d.message(), &mut message);
            write_wide_fixed(d.insert_text(), &mut insert);
            raw.r#type = drop_image_type(d.kind());
            raw.szMessage = message;
            raw.szInsert = insert;
        }
        None => {
            raw.r#type = DROPIMAGE_INVALID;
        }
    }
    raw
}

/// Writes (or clears with `DROPIMAGE_INVALID`) `CFSTR_DROPDESCRIPTION` on `data`. Returns `true`
/// if `data.SetData` accepted it; frees the HGLOBAL on failure.
fn write_drop_description(data: &IDataObject, desc: Option<&DropDescription>) -> bool {
    let fmt = drop_description_format();
    if fmt == 0 { return false; }
    let raw = build_drop_description(desc);
    let size = std::mem::size_of::<DROPDESCRIPTION>();
    use windows_sys::Win32::Foundation::GlobalFree;
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
    };
    // SAFETY: allocates a movable HGLOBAL holding `DROPDESCRIPTION`, populates it while locked,
    // and transfers ownership to `data.SetData` with `fRelease = true` (freeing on error).
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, size);
        if h.is_null() { return false; }
        let ptr = GlobalLock(h);
        if ptr.is_null() {
            GlobalFree(h);
            return false;
        }
        std::ptr::write(ptr.cast::<DROPDESCRIPTION>(), raw);
        GlobalUnlock(h);
        let format = FORMATETC {
            cfFormat: fmt,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let stg = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: HGLOBAL(h) },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        if data.SetData(&format, &stg, true).is_err() {
            GlobalFree(h);
            return false;
        }
        true
    }
}

#[implement(IDropTarget)]
pub(super) struct Target {
    pub(super) hwnd: isize,
    pub(super) token: u64,
}

impl Target {
    /// `pt` (screen pixels) in the window's points.
    fn at(&self, pt: &POINTL) -> (f32, f32) {
        let hwnd = self.hwnd as windows_sys::Win32::Foundation::HWND;
        let mut p = windows_sys::Win32::Foundation::POINT { x: pt.x, y: pt.y };
        // SAFETY: our own window, on its thread.
        let scale = unsafe {
            windows_sys::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p);
            windows_sys::Win32::UI::HiDpi::GetDpiForWindow(hwnd) as f32 / 96.0
        };
        let scale = if scale > 0.0 { scale } else { 1.0 };
        (p.x as f32 / scale, p.y as f32 / scale)
    }
}

/// The paths `data` carries as a shell file list (`CF_HDROP`); none for any other drag, or
/// while the app's own drag is muted.
fn paths(data: Option<&IDataObject>) -> Vec<PathBuf> {
    let Some(data) = data.filter(|_| !MUTED.with(|m| m.get())) else { return Vec::new() };
    let format = FORMATETC { cfFormat: CF_HDROP.0, ptd: std::ptr::null_mut(), dwAspect: DVASPECT_CONTENT.0, lindex: -1, tymed: TYMED_HGLOBAL.0 as u32 };
    // SAFETY: a `CF_HDROP` medium holds an HDROP in its HGLOBAL, read and released here.
    unsafe {
        let Ok(mut medium) = data.GetData(&format) else { return Vec::new() };
        use windows_sys::Win32::UI::Shell::DragQueryFileW;
        let drop = medium.u.hGlobal.0 as windows_sys::Win32::UI::Shell::HDROP;
        let count = DragQueryFileW(drop, u32::MAX, std::ptr::null_mut(), 0);
        let out = (0..count).filter_map(|i| {
            let len = DragQueryFileW(drop, i, std::ptr::null_mut(), 0) as usize;
            let mut buf = vec![0u16; len + 1];
            (DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32) as usize == len).then(|| PathBuf::from(String::from_utf16_lossy(&buf[..len])))
        }).collect();
        ReleaseStgMedium(&mut medium);
        out
    }
}

fn guard_com(out: *mut DROPEFFECT, f: impl FnOnce() -> windows::core::Result<()>) -> windows::core::Result<()> {
    let (fallback, res) = run_com_drop_guarded(f);
    if let Some(bits) = fallback { write_effect(out, DROPEFFECT(bits)); }
    res
}

impl IDropTarget_Impl for Target_Impl {
    fn DragEnter(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, out: *mut DROPEFFECT) -> windows::core::Result<()> {
        guard_com(out, || {
        let allowed = read_allowed(out);
        let mods = mods_from_key_state(keys);
        let allowed_ops = operations_from_effect(allowed);

        let started = DESTS.with(|d| {
            let mut d = d.borrow_mut();
            let dest = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token)?;
            let (attempt, prior) = dest.session.begin_enter();
            let prior_helper = prior
                .as_ref()
                .filter(|p| p.helper_active)
                .and_then(|_| dest.helper.clone());
            Some((attempt, prior, prior_helper))
        });
        let Some((attempt, prior, prior_helper)) = started else {
            write_effect(out, DROPEFFECT_NONE);
            return Ok(());
        };
        if let Some(prior) = prior {
            cleanup_ended_session(self.hwnd, self.token, prior, prior_helper.as_ref(), true);
        }

        let unmuted = data.as_ref().filter(|_| !MUTED.with(|m| m.get()));
        let mut files = paths(unmuted);
        if let Some(d) = unmuted && (files.is_empty() || super::promise::is_rune_promise_object(d)) {
            files.extend(super::promise::read_descriptors(d).hover_paths());
        }
        let has_files = !files.is_empty();
        let text_offered = unmuted.is_some_and(super::text::has_text);
        let has_payload = has_files || text_offered;
        let chosen = resolve_effect(has_payload, allowed, None);
        let point = POINT { x: pt.x, y: pt.y };
        let helper = ensure_helper(self.hwnd, self.token);
        let at = has_payload.then(|| self.at(pt));

        let committed = DESTS.with(|d| {
            let mut d = d.borrow_mut();
            let Some(dest) = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token) else { return false };
            dest.session.commit_enter(EnterInput {
                attempt,
                data: data.as_ref().cloned(),
                files: has_payload,
                pt: (point.x, point.y),
                allowed: allowed.0,
                chosen: chosen.0,
                pushed: at.map(|p| (p, mods, allowed_ops)),
            })
        });
        if !committed {
            write_effect(out, DROPEFFECT_NONE);
            return Ok(());
        }
        write_effect(out, chosen);

        if let Some(at) = at {
            let step = match (has_files, text_offered) {
                (true, true) => FileStep::EnterFilesAndTextWith { paths: files, at, mods, allowed: allowed_ops, operation: None },
                (true, false) => FileStep::EnterWith { paths: files, at, mods, allowed: allowed_ops, operation: None },
                (false, true) => FileStep::EnterTextWith { at, mods, allowed: allowed_ops, operation: None },
                (false, false) => unreachable!(),
            };
            push(self.hwnd, self.token, step);
        }

        if let (Some(helper), Some(data)) = (helper, data.as_ref()) {
            // SAFETY: STA COM call on the UI thread with live HWND and IDataObject; `DESTS` is not borrowed.
            let ok = unsafe { helper.DragEnter(HWND(self.hwnd as *mut _), data, &point, chosen) }.is_ok();
            let post = DESTS.with(|d| {
                if let Some(dest) = d.borrow_mut().get_mut(&self.hwnd).filter(|dest| dest.token == self.token) {
                    dest.session.finish_helper_enter(attempt, ok)
                } else if ok {
                    HelperEnterPost::OrphanedLeaveHelper
                } else {
                    HelperEnterPost::Failed
                }
            });
            if post == HelperEnterPost::OrphanedLeaveHelper {
                // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
                unsafe { helper.DragLeave().ok(); }
            }
        }
        Ok(())
        })
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, out: *mut DROPEFFECT) -> windows::core::Result<()> {
        guard_com(out, || {
        let allowed = read_allowed(out);
        let mods = mods_from_key_state(keys);
        let allowed_ops = operations_from_effect(allowed);
        let point = POINT { x: pt.x, y: pt.y };

        let state = DESTS.with(|d| {
            let mut d = d.borrow_mut();
            let dest = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token)?;
            let plan = dest.session.begin_over((point.x, point.y), allowed.0)?;
            let helper = plan.helper_active.then(|| dest.helper.clone()).flatten();
            Some((plan, helper))
        });

        let Some((plan, helper)) = state else {
            write_effect(out, DROPEFFECT_NONE);
            return Ok(());
        };
        write_effect(out, DROPEFFECT(plan.chosen));

        if plan.desc_changed && let Some(data) = plan.data.as_ref() {
            apply_description(self.hwnd, self.token, plan.attempt, data, plan.desired.as_ref());
        }
        let helper_target = if plan.desc_changed {
            DESTS.with(|d| {
                let d = d.borrow();
                let dest = d.get(&self.hwnd).filter(|dest| dest.token == self.token)?;
                dest.session.helper_over_target(plan.attempt)
            })
        } else {
            plan.helper_active.then_some(((point.x, point.y), plan.chosen))
        };
        if let (Some(helper), Some(((x, y), effect))) = (helper, helper_target) {
            let pt = POINT { x, y };
            // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
            unsafe { helper.DragOver(&pt, DROPEFFECT(effect)).ok(); }
        }

        if plan.files {
            let at = self.at(pt);
            let next_key = (at, mods, allowed_ops);
            let changed = DESTS.with(|d| {
                let mut d = d.borrow_mut();
                let Some(dest) = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token) else { return false };
                dest.session.commit_over_move(plan.attempt, next_key)
            });
            if changed {
                push(self.hwnd, self.token, FileStep::MoveWith { at, mods, allowed: allowed_ops, operation: None });
            }
        }
        Ok(())
        })
    }

    fn DragLeave(&self) -> windows::core::Result<()> {
        guard_com(std::ptr::null_mut(), || {
        let state = DESTS.with(|d| {
            let mut d = d.borrow_mut();
            let dest = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token)?;
            let ended = dest.session.end_session()?;
            let helper = ended.helper_active.then(|| dest.helper.clone()).flatten();
            Some((ended, helper))
        });
        if let Some((ended, helper)) = state {
            cleanup_ended_session(self.hwnd, self.token, ended, helper.as_ref(), true);
        }
        Ok(())
        })
    }

    fn Drop(&self, data: Ref<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, out: *mut DROPEFFECT) -> windows::core::Result<()> {
        guard_com(out, || {
        let allowed = read_allowed(out);
        let mods = mods_from_key_state(keys);
        let allowed_ops = operations_from_effect(allowed);
        let point = POINT { x: pt.x, y: pt.y };

        let state = DESTS.with(|d| {
            let mut d = d.borrow_mut();
            let dest = d.get_mut(&self.hwnd).filter(|dest| dest.token == self.token)?;
            let ended = dest.session.end_session();
            let helper = ended
                .as_ref()
                .filter(|e| e.helper_active)
                .and_then(|_| dest.helper.clone());
            Some((ended, helper))
        });

        let Some((ended, helper)) = state else {
            write_effect(out, DROPEFFECT_NONE);
            return Ok(());
        };
        let (was_files, feedback, saved_data, wrote) = match ended {
            Some(e) => (e.files, e.feedback, e.data, e.wrote_description),
            None => (false, None, None, false),
        };

        let unmuted = data.as_ref().filter(|_| !MUTED.with(|m| m.get()));
        let mut files = paths(unmuted);
        let promised = unmuted
            .filter(|&d| files.is_empty() || super::promise::is_rune_promise_object(d))
            .map(super::promise::read_descriptors)
            .unwrap_or_default();
        let text = unmuted.and_then(super::text::read_text);
        let has_offer = !files.is_empty() || !promised.is_empty() || text.is_some();
        let would_choose = resolve_effect(has_offer, allowed, feedback.as_ref());
        let mut staged = match unmuted {
            Some(d) if would_choose != DROPEFFECT_NONE && !promised.is_empty() => {
                super::promise::materialize_contents(d, &promised)
            }
            _ => super::promise::StagedPromises::default(),
        };
        files.extend(std::mem::take(&mut staged.paths));
        let has_payload = !files.is_empty() || text.is_some();
        let mut chosen = resolve_effect(has_payload, allowed, feedback.as_ref());
        if has_payload && chosen != DROPEFFECT_NONE {
            let at = self.at(pt);
            let operation = operation_from_effect(chosen);
            let step = match (!files.is_empty(), text) {
                (true, Some(text)) => FileStep::DropFilesAndTextWith { paths: files, text, at, mods, allowed: allowed_ops, operation },
                (true, None) => FileStep::DropWith { paths: files, at, mods, allowed: allowed_ops, operation },
                (false, Some(text)) => FileStep::DropTextWith { text, at, mods, allowed: allowed_ops, operation },
                (false, None) => unreachable!(),
            };
            if !push(self.hwnd, self.token, step) { staged.cleanup(); chosen = DROPEFFECT_NONE; }
        } else {
            staged.cleanup();
            if was_files { push(self.hwnd, self.token, FileStep::Leave); }
        }
        write_effect(out, chosen);

        if let (Some(helper), Some(data)) = (helper, data.as_ref()) {
            // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
            unsafe { helper.Drop(data, &point, chosen).ok(); }
        }
        if wrote && let Some(target_data) = data.as_ref().or(saved_data.as_ref()) {
            write_drop_description(target_data, None);
        }
        drop(saved_data);
        Ok(())
        })
    }
}

#[cfg(test)]
#[path = "drop_target_tests.rs"]
mod tests;
}

#[cfg(target_os = "windows")]
pub(crate) use imp::{DropTarget, install, mute, set_feedback, take};
