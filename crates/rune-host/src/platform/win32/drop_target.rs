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

#[cfg_attr(not(target_os = "windows"), path = "drop_target/ole.rs")]
#[doc(hidden)] pub mod ole;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod promise;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod session;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub mod text;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
use crate::platform::win32_drop_target_session as session;

#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
#[doc(hidden)] pub use ole::{OleApartment, run_com_drop_guarded};

#[cfg(target_os = "windows")]
#[cfg_attr(any(test, feature = "test-hooks"), path = ".")]
#[doc(hidden)] pub mod imp {
use std::cell::{Cell, RefCell};
use std::collections::hash_map::Entry;
use std::ffi::c_void;
use std::path::PathBuf;
use std::ptr;
use std::rc::Rc;
use std::sync::atomic::AtomicU32;

use rune_core::com::ole::IDataObject;
use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create,
    iunknown_vtbl_for_slot,
};
use rune_core::fx::FxHashMap;
use rune_core::machine::Attempt;
use rune_win32::Win32::Foundation::{HWND, POINT, POINTL};
use rune_win32::Win32::System::Com::CLSCTX_INPROC_SERVER;
use rune_win32::Win32::System::Ole::{
    DROPEFFECT, DROPEFFECT_NONE, OleInitialize, OleUninitialize, RegisterDragDrop, RevokeDragDrop,
};
use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use winit::platform::windows::WindowExtWindows;

#[cfg(any(test, feature = "test-hooks"))]
use rune_transfer::drag_out::{DragOperation, DragOperations};
use crate::el::{DropDescription, DropFeedback};
use crate::platform::win32::win_com::shell::{
    CLSID_DRAG_DROP_HELPER, IDropTarget, IDropTargetHelper, IDropTargetVtbl,
};
use crate::window::FileStep;

#[cfg(any(test, feature = "test-hooks"))]
use super::ole::{MK_ALT, build_drop_description, drop_description_format, write_wide_fixed};
use super::ole::{
    OleApartment, guard_com, hdrop_paths, mods_from_key_state, operation_from_effect,
    operations_from_effect, read_allowed, resolve_effect, write_drop_description, write_effect,
};
use super::session::{DescriptionPost, EndedSession, EnterInput, HelperEnterPost, SessionMachine};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use super::session::SessionState;

/// Payload classes accepted by a registered OLE drop target.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct DropInterest {
    pub files: bool,
    pub text: bool,
}

impl DropInterest {
    #[doc(hidden)] pub const ALL: Self = Self { files: true, text: true };
}

impl Default for DropInterest {
    fn default() -> Self { Self::ALL }
}

/// Optional per-`HWND` hooks for standalone OLE drop targets (such as native popups) that have no
/// `winit::window::Window` and route steps into their own mailbox.
#[derive(Default)]
#[doc(hidden)] pub struct HwndDropOptions {
    /// Payload classes to inspect and accept on `DragEnter` and `Drop`.
    pub interest: DropInterest,
    /// Optional scale-factor provider used instead of `GetDpiForWindow` when converting client
    /// pixels to logical points. Invoked while `DESTS` is not borrowed.
    pub scale: Option<Rc<dyn Fn() -> f32>>,
    /// Optional step sink invoked (while `DESTS` is not borrowed) instead of buffering in
    /// `Dest::steps` and posting `WM_NULL`. Returning `false` rejects a `Drop` so staged promised
    /// files are cleaned up and `DROPEFFECT_NONE` is returned to the source.
    pub on_step: Option<Rc<dyn Fn(FileStep) -> bool>>,
}

/// What a registered window's target has seen since its host last looked.
#[doc(hidden)] pub struct Dest {
    /// Identifies one registration so an older guard or COM object cannot touch a later window
    /// that reused the same HWND.
    #[doc(hidden)] pub token: u64,
    #[doc(hidden)] pub steps: Vec<FileStep>,
    /// Lazily created shell drag-image helper (`CLSID_DragDropHelper`).
    #[doc(hidden)] pub helper: Option<ComPtr<IDropTargetHelper>>,
    /// Explicit per-drag session state fenced by a monotonic `Attempt` against STA COM re-entrancy.
    #[doc(hidden)] pub session: SessionMachine<ComPtr<IDataObject>>,
    #[doc(hidden)] pub ole: OleApartment,
    interest: DropInterest,
    scale: Option<Rc<dyn Fn() -> f32>>,
    on_step: Option<Rc<dyn Fn(FileStep) -> bool>>,
}

impl Dest {
    #[doc(hidden)] pub fn new(token: u64) -> Self {
        Self {
            token, steps: Vec::new(), helper: None, session: SessionMachine::default(),
            ole: OleApartment::default(), interest: DropInterest::ALL, scale: None, on_step: None,
        }
    }
}

thread_local! {
    /// By HWND: drop targets live on the UI thread that registered them, as OLE calls them there.
    #[doc(hidden)] pub static DESTS: RefCell<FxHashMap<isize, Dest>> = RefCell::new(FxHashMap::default());
    static NEXT_TOKEN: Cell<u64> = const { Cell::new(1) };
    /// A drag out of this app runs that its windows don't take (`DragItem::within_app` off).
    static MUTED: Cell<bool> = const { Cell::new(false) };
}

fn with_dest_mut<R>(hwnd: isize, token: u64, f: impl FnOnce(&mut Dest) -> R) -> Option<R> {
    DESTS.with(|d| d.borrow_mut().get_mut(&hwnd).filter(|dest| dest.token == token).map(f))
}

/// Revokes the window's OLE drop target and prunes its `DESTS` entry when dropped, before the
/// window's HWND is destroyed, so a later window that reuses the same handle registers cleanly
/// and inherits no stale drag state.
#[doc(hidden)] pub struct DropTarget {
    #[doc(hidden)] pub hwnd: isize,
    #[doc(hidden)] pub token: u64,
}

impl Drop for DropTarget {
    fn drop(&mut self) { uninstall_hwnd(self.hwnd, self.token); }
}

/// While a drag out of the app runs, its windows refuse it, as they refuse it on macOS, so a
/// drag let go over the app ends cancelled instead of handing the app its own files.
#[doc(hidden)] pub fn mute(on: bool) { MUTED.with(|m| m.set(on)); }

fn unmuted_data(data: Option<&ComPtr<IDataObject>>) -> Option<&ComPtr<IDataObject>> {
    data.filter(|_| !MUTED.with(|m| m.get()))
}

#[doc(hidden)] pub fn hwnd(window: &winit::window::Window) -> Option<HWND> {
    window.win32_hwnd().map(|h| h as HWND)
}

#[doc(hidden)] pub fn claim(hwnd: isize) -> Option<u64> {
    let token = NEXT_TOKEN.with(|n| {
        let next = n.get();
        n.set(next.wrapping_add(1).max(1));
        next
    });
    DESTS.with(|d| {
        let mut d = d.borrow_mut();
        match d.entry(hwnd) {
            Entry::Occupied(_) => None,
            Entry::Vacant(slot) => {
                slot.insert(Dest::new(token));
                Some(token)
            }
        }
    })
}

fn forget(hwnd: isize, token: u64) -> Option<Dest> {
    DESTS.try_with(|d| {
        let mut d = d.borrow_mut();
        match d.entry(hwnd) {
            Entry::Occupied(entry) if entry.get().token == token => Some(entry.remove()),
            _ => None,
        }
    }).ok().flatten()
}

fn cleanup_ended_session(
    hwnd: isize, token: u64, ended: EndedSession<ComPtr<IDataObject>>,
    helper: Option<&ComPtr<IDropTargetHelper>>, emit_leave: bool,
) {
    if emit_leave && ended.files { push(hwnd, token, FileStep::Leave); }
    if ended.wrote_description && let Some(data) = ended.data.as_ref() {
        write_drop_description(data, None);
    }
    if ended.helper_active && let Some(helper) = helper {
        // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
        let _ = unsafe { (helper.vtbl().DragLeave)(helper.as_raw()) };
    }
    drop(ended.data);
}

#[doc(hidden)] pub fn uninstall_hwnd(hwnd: isize, token: u64) {
    let Some(mut dest) = forget(hwnd, token) else { return };
    let uninit = dest.ole.take_uninitialize();
    if let Some(ended) = dest.session.end_session() {
        cleanup_ended_session(hwnd, token, ended, dest.helper.as_ref(), false);
    }
    dest.helper = None;
    drop(dest);
    // SAFETY: `hwnd` was registered on this UI thread; COM pointers in `dest` dropped before `OleUninitialize`.
    unsafe {
        let _ = RevokeDragDrop(hwnd as HWND);
        if uninit { OleUninitialize(); }
    }
}

/// Registers the window's drop target, once; after its first frame has shown. The returned guard
/// revokes the target and prunes `DESTS` when the window goes.
#[doc(hidden)] pub fn install(window: &winit::window::Window) -> Option<DropTarget> {
    install_hwnd(hwnd(window)?)
}

#[doc(hidden)] pub fn install_hwnd(hwnd: HWND) -> Option<DropTarget> {
    install_hwnd_with(hwnd, HwndDropOptions::default())
}

/// Registers a standalone `HWND`'s OLE drop target with custom payload interest, scale lookup,
/// and step sink. Options are stored before `RegisterDragDrop` so callbacks never observe defaults.
#[doc(hidden)] pub fn install_hwnd_with(hwnd: HWND, options: HwndDropOptions) -> Option<DropTarget> {
    if hwnd.is_null() { return None; }
    let key = hwnd as isize;
    let token = claim(key)?;
    with_dest_mut(key, token, |dest| {
        dest.interest = options.interest;
        dest.scale = options.scale;
        dest.on_step = options.on_step;
    });
    // SAFETY: the UI thread enters OLE's STA; `OleUninitialize` balances every successful `OleInitialize`.
    unsafe {
        if HResult(OleInitialize(ptr::null())).is_err() { forget(key, token); return None; }
        let mut ole = OleApartment::initialized();
        with_dest_mut(key, token, |dest| dest.ole = std::mem::take(&mut ole));
        if ole.take_uninitialize() { OleUninitialize(); return None; }
        let target = Target { hwnd: key, token }.into_com();
        if HResult(RegisterDragDrop(hwnd, target.as_raw())).is_err() {
            drop(target);
            if forget(key, token).is_some_and(|mut dest| dest.ole.take_uninitialize()) { OleUninitialize(); }
            return None;
        }
    }
    Some(DropTarget { hwnd: key, token })
}

/// What the window's target saw since the last call.
#[doc(hidden)] pub fn take(window: &winit::window::Window) -> Vec<FileStep> {
    hwnd(window).map_or_else(Vec::new, |h| take_hwnd(h as isize))
}

#[doc(hidden)] pub fn take_hwnd(hwnd: isize) -> Vec<FileStep> {
    DESTS.with(|d| d.borrow_mut().get_mut(&hwnd).map(|d| std::mem::take(&mut d.steps)).unwrap_or_default())
}

/// Applies the latest evaluated [`DropFeedback`] from the runtime frame to the window's active
/// OLE drag target, immediately updating `CFSTR_DROPDESCRIPTION` and `IDropTargetHelper` when
/// a drag is in flight over `window`.
#[doc(hidden)] pub fn set_feedback(window: &winit::window::Window, feedback: Option<&DropFeedback>) {
    if let Some(hwnd) = hwnd(window) { set_feedback_hwnd(hwnd as isize, feedback); }
}

#[allow(clippy::too_many_arguments)]
fn sync_description_and_helper_over(
    hwnd: isize, token: u64, attempt: Attempt, desc_changed: bool, data: Option<&ComPtr<IDataObject>>,
    desired: Option<&DropDescription>, helper: Option<ComPtr<IDropTargetHelper>>, unchanged_target: Option<((i32, i32), u32)>,
) {
    if desc_changed && let Some(data) = data {
        apply_description(hwnd, token, attempt, data, desired);
    }
    let helper_target = if desc_changed {
        DESTS.with(|d| d.borrow().get(&hwnd).filter(|dest| dest.token == token)?.session.helper_over_target(attempt))
    } else {
        unchanged_target
    };
    if let (Some(helper), Some(((x, y), effect))) = (helper, helper_target) {
        let pt = POINT { x, y };
        // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
        let _ = unsafe { (helper.vtbl().DragOver)(helper.as_raw(), &pt, effect) };
    }
}

/// Updates the accepted payload classes for the registration identified by `(hwnd, token)`.
#[doc(hidden)] pub fn set_interest_for(hwnd: isize, token: u64, interest: DropInterest) {
    with_dest_mut(hwnd, token, |dest| dest.interest = interest);
}

fn set_feedback_inner(hwnd: isize, token: Option<u64>, feedback: Option<&DropFeedback>) {
    let update = DESTS.with(|d| {
        let mut d = d.borrow_mut();
        let dest = d.get_mut(&hwnd).filter(|dest| token.is_none_or(|t| dest.token == t))?;
        Some((dest.token, dest.helper.clone(), dest.session.set_feedback(feedback.cloned())?))
    });
    let Some((token, helper, plan)) = update else { return };
    sync_description_and_helper_over(
        hwnd, token, plan.attempt, plan.desc_changed, plan.data.as_ref(),
        plan.desired.as_ref(), helper, Some((plan.last_pt, plan.new_effect)),
    );
}

#[doc(hidden)] pub fn set_feedback_hwnd(hwnd: isize, feedback: Option<&DropFeedback>) {
    set_feedback_inner(hwnd, None, feedback);
}

/// Token-fenced [`set_feedback_hwnd`] so a stale caller cannot touch a recycled `HWND`.
#[doc(hidden)] pub fn set_feedback_for(hwnd: isize, token: u64, feedback: Option<&DropFeedback>) {
    set_feedback_inner(hwnd, Some(token), feedback);
}

fn push_into_steps(steps: &mut Vec<FileStep>, step: FileStep) {
    if matches!(step, FileStep::Move(_) | FileStep::MoveWith { .. })
        && matches!(steps.last(), Some(FileStep::Move(_) | FileStep::MoveWith { .. }))
    {
        steps.pop();
    }
    steps.push(step);
}

#[doc(hidden)] pub fn push_step(hwnd: isize, token: u64, step: FileStep) -> bool {
    with_dest_mut(hwnd, token, |dest| push_into_steps(&mut dest.steps, step)).is_some()
}

#[doc(hidden)] pub fn push(hwnd: isize, token: u64, step: FileStep) -> bool {
    let mut pending = Some(step);
    let outcome = with_dest_mut(hwnd, token, |dest| {
        if let Some(sink) = dest.on_step.clone() {
            Some(sink)
        } else {
            if let Some(step) = pending.take() { push_into_steps(&mut dest.steps, step); }
            None
        }
    });
    match outcome {
        None => false,
        Some(Some(sink)) => pending.is_some_and(|step| sink(step)),
        Some(None) => {
            // Turns the loop, whose `about_to_wait` drains the step (`Host::flush_files`).
            // SAFETY: a message with no meaning to a window we own.
            unsafe {
                rune_win32::Win32::UI::WindowsAndMessaging::PostMessageW(
                    hwnd as _, rune_win32::Win32::UI::WindowsAndMessaging::WM_NULL, 0, 0,
                );
            }
            true
        }
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn set_files_for(hwnd: isize, token: u64, files: bool) {
    with_dest_mut(hwnd, token, |dest| dest.session.set_files_for_test(files));
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn files_for(hwnd: isize, token: u64) -> bool {
    DESTS.with(|d| d.borrow().get(&hwnd).is_some_and(|d| {
        d.token == token && matches!(d.session.state(), SessionState::Active(s) if s.files)
    }))
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn set_helper_for(hwnd: isize, token: u64, helper: ComPtr<IDropTargetHelper>) {
    with_dest_mut(hwnd, token, |dest| dest.helper = Some(helper));
}

#[doc(hidden)] pub fn ensure_helper(hwnd: isize, token: u64) -> Option<ComPtr<IDropTargetHelper>> {
    let existing = DESTS.with(|d| Some(d.borrow().get(&hwnd).filter(|dest| dest.token == token)?.helper.clone()))?;
    if let Some(helper) = existing { return Some(helper); }
    // SAFETY: OLE/COM is initialized on this UI thread (by `install_hwnd`); `DESTS` is not borrowed.
    let created = unsafe { co_create::<IDropTargetHelper>(&CLSID_DRAG_DROP_HELPER, CLSCTX_INPROC_SERVER).ok() }?;
    with_dest_mut(hwnd, token, |dest| dest.helper.get_or_insert(created).clone())
}

fn apply_description(
    hwnd: isize, token: u64, attempt: Attempt, data: &ComPtr<IDataObject>, desired: Option<&DropDescription>,
) {
    let ok = write_drop_description(data, desired);
    let post = with_dest_mut(hwnd, token, |dest| dest.session.finish_description(attempt, desired, ok))
        .unwrap_or(if ok && desired.is_some() { DescriptionPost::StaleUndo } else { DescriptionPost::StaleIgnored });
    if post == DescriptionPost::StaleUndo { write_drop_description(data, None); }
}

/// The paths `data` carries as a shell file list (`CF_HDROP`); none for any other drag, or
/// while the app's own drag is muted.
#[doc(hidden)] pub fn paths(data: Option<&ComPtr<IDataObject>>) -> Vec<PathBuf> {
    data.filter(|_| !MUTED.with(|m| m.get())).map_or_else(Vec::new, hdrop_paths)
}

#[doc(hidden)] pub struct Target {
    #[doc(hidden)] pub hwnd: isize,
    #[doc(hidden)] pub token: u64,
}

impl Target {
    #[doc(hidden)] pub fn into_com(self) -> ComPtr<IDropTarget> {
        let raw = Box::into_raw(Box::new(TargetCom {
            vtbl: &TargetCom::VTBL,
            refs: AtomicU32::new(1),
            inner: self,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null allocation starting with `IDropTargetVtbl`, refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    /// `pt` (screen pixels) in the window's points.
    #[doc(hidden)] pub fn at(&self, pt: POINTL) -> (f32, f32) {
        let hwnd = self.hwnd as HWND;
        let mut p = POINT { x: pt.x, y: pt.y };
        // SAFETY: our own window, on its thread.
        unsafe { rune_win32::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut p); }
        let scale_fn = DESTS.with(|d| {
            d.borrow().get(&self.hwnd).filter(|dest| dest.token == self.token)?.scale.clone()
        });
        let scale = scale_fn
            .map(|f| f())
            .filter(|s| s.is_finite() && *s > 0.0)
            .unwrap_or_else(|| {
                // SAFETY: our own window, on its thread.
                unsafe { rune_win32::Win32::UI::HiDpi::GetDpiForWindow(hwnd) as f32 / 96.0 }
            });
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        (p.x as f32 / scale, p.y as f32 / scale)
    }
}

#[repr(C)]
#[doc(hidden)] pub struct TargetCom {
    #[doc(hidden)] pub vtbl: *const IDropTargetVtbl,
    #[doc(hidden)] pub refs: AtomicU32,
    #[doc(hidden)] pub inner: Target,
}

// SAFETY: `#[repr(C)]` with slot-0 vtable pointer, heap-allocated with refcount 1 (STA-only).
unsafe impl ComServer for TargetCom {
    fn ref_count(&self) -> &AtomicU32 { &self.refs }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IDropTarget::IID).then(|| this.cast())
    }
}

impl TargetCom {
    #[doc(hidden)] pub const VTBL: IDropTargetVtbl = IDropTargetVtbl {
        base: iunknown_vtbl_for_slot::<Self, 0>(),
        DragEnter: Self::drag_enter,
        DragOver: Self::drag_over,
        DragLeave: Self::drag_leave,
        Drop: Self::drop_data,
    };

    #[doc(hidden)] pub unsafe extern "system" fn drag_enter(
        this: *mut c_void, data_raw: *mut c_void, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT,
    ) -> HResult {
        if this.is_null() { write_effect(out, DROPEFFECT_NONE); return HResult::E_POINTER; }
        guard_com(out, || {
            // SAFETY: `this` is slot 0 of a live `TargetCom`.
            let target = &unsafe { &*base_from_slot::<Self, 0>(this) }.inner;
            // SAFETY: `data_raw` is a borrowed `IDataObject` for the duration of this callback.
            let data = unsafe { ComPtr::<IDataObject>::from_raw_borrowed(&data_raw) };
            let allowed = read_allowed(out);
            let mods = mods_from_key_state(keys);
            let allowed_ops = operations_from_effect(allowed);

            let started = with_dest_mut(target.hwnd, target.token, |dest| {
                let (attempt, prior) = dest.session.begin_enter();
                let prior_helper = prior.as_ref().filter(|p| p.helper_active).and_then(|_| dest.helper.clone());
                (attempt, prior, prior_helper, dest.interest)
            });
            let Some((attempt, prior, prior_helper, interest)) = started else {
                write_effect(out, DROPEFFECT_NONE);
                return Ok(());
            };
            if let Some(prior) = prior {
                cleanup_ended_session(target.hwnd, target.token, prior, prior_helper.as_ref(), true);
            }

            let unmuted = unmuted_data(data);
            let mut files = if interest.files { paths(unmuted) } else { Vec::new() };
            if interest.files && let Some(d) = unmuted && (files.is_empty() || super::promise::is_rune_promise_object(d)) {
                files.extend(super::promise::read_descriptors(d).hover_paths());
            }
            let has_files = !files.is_empty();
            let text_offered = interest.text && unmuted.is_some_and(super::text::has_text);
            let has_payload = has_files || text_offered;
            let chosen = resolve_effect(has_payload, allowed, None);
            let point = POINT { x: pt.x, y: pt.y };
            let helper = ensure_helper(target.hwnd, target.token);
            let at = has_payload.then(|| target.at(pt));

            let committed = with_dest_mut(target.hwnd, target.token, |dest| {
                dest.session.commit_enter(EnterInput {
                    attempt, data: data.cloned(), files: has_payload, pt: (point.x, point.y),
                    allowed, chosen, pushed: at.map(|p| (p, mods, allowed_ops)),
                })
            }).unwrap_or(false);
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
                push(target.hwnd, target.token, step);
            }

            let still_live = DESTS.with(|d| {
                d.borrow().get(&target.hwnd).is_some_and(|dest| dest.token == target.token)
            });
            if still_live && let (Some(helper), Some(data)) = (helper, data) {
                // SAFETY: STA COM call on the UI thread with live HWND and IDataObject; `DESTS` is not borrowed.
                let ok = unsafe {
                    (helper.vtbl().DragEnter)(helper.as_raw(), target.hwnd as HWND, data.as_raw(), &point, chosen)
                }.is_ok();
                let post = with_dest_mut(target.hwnd, target.token, |dest| dest.session.finish_helper_enter(attempt, ok))
                    .unwrap_or(if ok { HelperEnterPost::OrphanedLeaveHelper } else { HelperEnterPost::Failed });
                if post == HelperEnterPost::OrphanedLeaveHelper {
                    // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
                    let _ = unsafe { (helper.vtbl().DragLeave)(helper.as_raw()) };
                }
            }
            Ok(())
        })
    }

    #[doc(hidden)] pub unsafe extern "system" fn drag_over(
        this: *mut c_void, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT,
    ) -> HResult {
        if this.is_null() { write_effect(out, DROPEFFECT_NONE); return HResult::E_POINTER; }
        guard_com(out, || {
            // SAFETY: `this` is slot 0 of a live `TargetCom`.
            let target = &unsafe { &*base_from_slot::<Self, 0>(this) }.inner;
            let allowed = read_allowed(out);
            let (mods, allowed_ops) = (mods_from_key_state(keys), operations_from_effect(allowed));
            let point = POINT { x: pt.x, y: pt.y };

            let state = with_dest_mut(target.hwnd, target.token, |dest| {
                let plan = dest.session.begin_over((point.x, point.y), allowed)?;
                Some((plan.helper_active.then(|| dest.helper.clone()).flatten(), plan))
            }).flatten();
            let Some((helper, plan)) = state else {
                write_effect(out, DROPEFFECT_NONE);
                return Ok(());
            };
            write_effect(out, plan.chosen);

            sync_description_and_helper_over(
                target.hwnd, target.token, plan.attempt, plan.desc_changed, plan.data.as_ref(),
                plan.desired.as_ref(), helper, plan.helper_active.then_some(((point.x, point.y), plan.chosen)),
            );

            if plan.files {
                let at = target.at(pt);
                let changed = with_dest_mut(target.hwnd, target.token, |dest| {
                    dest.session.commit_over_move(plan.attempt, (at, mods, allowed_ops))
                }).unwrap_or(false);
                if changed {
                    push(target.hwnd, target.token, FileStep::MoveWith { at, mods, allowed: allowed_ops, operation: None });
                }
            }
            Ok(())
        })
    }

    #[doc(hidden)] pub unsafe extern "system" fn drag_leave(this: *mut c_void) -> HResult {
        if this.is_null() { return HResult::E_POINTER; }
        guard_com(ptr::null_mut(), || {
            // SAFETY: `this` is slot 0 of a live `TargetCom`.
            let target = &unsafe { &*base_from_slot::<Self, 0>(this) }.inner;
            let state = with_dest_mut(target.hwnd, target.token, |dest| {
                let ended = dest.session.end_session()?;
                Some((ended.helper_active.then(|| dest.helper.clone()).flatten(), ended))
            }).flatten();
            if let Some((helper, ended)) = state {
                cleanup_ended_session(target.hwnd, target.token, ended, helper.as_ref(), true);
            }
            Ok(())
        })
    }

    #[doc(hidden)] pub unsafe extern "system" fn drop_data(
        this: *mut c_void, data_raw: *mut c_void, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT,
    ) -> HResult {
        if this.is_null() { write_effect(out, DROPEFFECT_NONE); return HResult::E_POINTER; }
        guard_com(out, || {
            // SAFETY: `this` is slot 0 of a live `TargetCom`.
            let target = &unsafe { &*base_from_slot::<Self, 0>(this) }.inner;
            // SAFETY: `data_raw` is a borrowed `IDataObject` for the duration of this callback.
            let data = unsafe { ComPtr::<IDataObject>::from_raw_borrowed(&data_raw) };
            let allowed = read_allowed(out);
            let (mods, allowed_ops) = (mods_from_key_state(keys), operations_from_effect(allowed));
            let point = POINT { x: pt.x, y: pt.y };

            let state = with_dest_mut(target.hwnd, target.token, |dest| {
                let ended = dest.session.end_session();
                let helper = ended.as_ref().filter(|e| e.helper_active).and_then(|_| dest.helper.clone());
                (ended, helper, dest.interest)
            });
            let Some((ended, helper, interest)) = state else {
                write_effect(out, DROPEFFECT_NONE);
                return Ok(());
            };
            let (was_files, feedback, saved_data, wrote) = match ended {
                Some(e) => (e.files, e.feedback, e.data, e.wrote_description),
                None => (false, None, None, false),
            };

            let unmuted = unmuted_data(data);
            let mut files = if interest.files { paths(unmuted) } else { Vec::new() };
            let promised = if interest.files {
                unmuted
                    .filter(|&d| files.is_empty() || super::promise::is_rune_promise_object(d))
                    .map(super::promise::read_descriptors)
                    .unwrap_or_default()
            } else {
                Default::default()
            };
            let text = if interest.text { unmuted.and_then(super::text::read_text) } else { None };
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
                let (at, operation) = (target.at(pt), operation_from_effect(chosen));
                let step = match (!files.is_empty(), text) {
                    (true, Some(text)) => FileStep::DropFilesAndTextWith { paths: files, text, at, mods, allowed: allowed_ops, operation },
                    (true, None) => FileStep::DropWith { paths: files, at, mods, allowed: allowed_ops, operation },
                    (false, Some(text)) => FileStep::DropTextWith { text, at, mods, allowed: allowed_ops, operation },
                    (false, None) => unreachable!(),
                };
                if !push(target.hwnd, target.token, step) { staged.cleanup(); chosen = DROPEFFECT_NONE; }
            } else {
                staged.cleanup();
                if was_files { push(target.hwnd, target.token, FileStep::Leave); }
            }
            write_effect(out, chosen);

            if let (Some(helper), Some(data)) = (helper, data) {
                // SAFETY: STA COM call on the UI thread; `DESTS` is not borrowed.
                let _ = unsafe { (helper.vtbl().Drop)(helper.as_raw(), data.as_raw(), &point, chosen) };
            }
            if wrote && let Some(target_data) = data.or(saved_data.as_ref()) {
                write_drop_description(target_data, None);
            }
            drop(saved_data);
            Ok(())
        })
    }
}

}

#[cfg(target_os = "windows")]
#[doc(hidden)] pub use imp::{
    DropInterest, DropTarget, HwndDropOptions, install, install_hwnd_with, mute, set_feedback,
    set_feedback_for, set_interest_for, take,
};
