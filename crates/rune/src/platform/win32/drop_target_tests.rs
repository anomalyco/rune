#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::Rc;

use std::ffi::c_void;
use std::ptr;

use rune_core::com::ole::IDataObject;
use rune_core::com::{ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create, iunknown_vtbl_for_slot};
use rune_win32::Win32::Foundation::{GlobalFree, HWND, LPARAM, LRESULT, POINT, POINTL, WPARAM};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use rune_win32::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
    OleInitialize, ReleaseStgMedium,
};
use rune_win32::Win32::System::SystemServices::{MK_CONTROL, MK_SHIFT};
use rune_win32::Win32::UI::Shell::{
    DROPDESCRIPTION, DROPIMAGE_COPY, DROPIMAGE_INVALID, DROPIMAGE_MOVE,
    DSH_ALLOWDROPDESCRIPTIONTEXT,
};

use crate::platform::win32::win_com::shell::{
    CLSID_DRAG_DROP_HELPER, DropTargetTestExt, IDragSourceHelper, IDragSourceHelper2, IDropTarget,
    IDropTargetHelper, IDropTargetHelperVtbl, create_empty_data_object, data_get_data, data_set_data,
};
use rune_win32::Win32::System::LibraryLoader::GetModuleHandleW;
use rune_win32::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WNDCLASSW,
};

use super::*;

unsafe extern "system" fn test_wndproc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // SAFETY: default window procedure for a hidden test message-only window.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

struct MessageWindow(HWND);

impl MessageWindow {
    fn new() -> Self {
        let class: Vec<u16> = "RuneDropTargetTest\0".encode_utf16().collect();
        // SAFETY: registers a simple message-only window class and creates one hidden window on
        // this thread; never shown on the desktop.
        unsafe {
            let instance = GetModuleHandleW(std::ptr::null());
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance,
                lpszClassName: class.as_ptr(),
                ..std::mem::zeroed()
            };
            RegisterClassW(&wc);
            let hwnd = CreateWindowExW(
                0, class.as_ptr(), std::ptr::null(), 0, 0, 0, 0, 0,
                HWND_MESSAGE, std::ptr::null_mut(), instance, std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            Self(hwnd)
        }
    }

    fn hwnd(&self) -> HWND {
        self.0
    }

    fn key(&self) -> isize {
        self.0 as isize
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: destroys the message-only window created in this test.
        unsafe { DestroyWindow(self.0); }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct RecordedDesc {
    kind: i32,
    message: String,
    insert: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum HelperCall {
    Enter { hwnd: isize, pt: (i32, i32), effect: u32, desc: Option<RecordedDesc> },
    Over { pt: (i32, i32), effect: u32, desc: Option<RecordedDesc> },
    Leave { desc: Option<RecordedDesc> },
    Drop { pt: (i32, i32), effect: u32, desc: Option<RecordedDesc> },
}

fn read_wide_nul(buf: &[u16]) -> String {
    let end = buf.iter().position(|&u| u == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..end])
}

fn read_drop_description(data: &ComPtr<IDataObject>) -> Option<RecordedDesc> {
    let fmt = drop_description_format();
    let format = FORMATETC {
        cfFormat: fmt,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT,
        lindex: -1,
        tymed: TYMED_HGLOBAL as u32,
    };
    // SAFETY: reads the packed `DROPDESCRIPTION` from the returned HGLOBAL and releases the medium.
    unsafe {
        let mut medium = data_get_data(data, &format).ok()?;
        let ptr = GlobalLock(medium.u.hGlobal);
        let desc = if ptr.is_null() {
            None
        } else {
            let raw = std::ptr::read_unaligned(ptr.cast::<DROPDESCRIPTION>());
            GlobalUnlock(medium.u.hGlobal);
            let msg = raw.szMessage;
            let ins = raw.szInsert;
            Some(RecordedDesc {
                kind: raw.r#type,
                message: read_wide_nul(&msg),
                insert: read_wide_nul(&ins),
            })
        };
        ReleaseStgMedium(&mut medium);
        desc
    }
}

#[repr(C)]
struct MockHelperCom {
    vtbl: *const IDropTargetHelperVtbl,
    refs: std::sync::atomic::AtomicU32,
    calls: Rc<RefCell<Vec<HelperCall>>>,
    data: RefCell<Option<ComPtr<IDataObject>>>,
}

unsafe impl ComServer for MockHelperCom {
    fn ref_count(&self) -> &std::sync::atomic::AtomicU32 { &self.refs }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        (*iid == IDropTargetHelper::IID).then(|| this.cast())
    }
}

struct MockHelper;

impl MockHelper {
    const VTBL: IDropTargetHelperVtbl = IDropTargetHelperVtbl {
        base: iunknown_vtbl_for_slot::<MockHelperCom, 0>(),
        DragEnter: Self::drag_enter,
        DragLeave: Self::drag_leave,
        DragOver: Self::drag_over,
        Drop: Self::drop_data,
        Show: Self::show,
    };

    fn new(calls: Rc<RefCell<Vec<HelperCall>>>) -> ComPtr<IDropTargetHelper> {
        let raw = Box::into_raw(Box::new(MockHelperCom {
            vtbl: &Self::VTBL,
            refs: std::sync::atomic::AtomicU32::new(1),
            calls,
            data: RefCell::new(None),
        }))
        .cast::<c_void>();
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn drag_enter(
        this: *mut c_void, hwndtarget: HWND, pdataobject: *mut c_void, ppt: *const POINT, dweffect: DROPEFFECT,
    ) -> HResult {
        let base = unsafe { &*base_from_slot::<MockHelperCom, 0>(this) };
        let pt = unsafe { *ppt };
        let data = unsafe { ComPtr::<IDataObject>::from_raw_borrowed(&pdataobject) };
        let desc = data.and_then(read_drop_description);
        *base.data.borrow_mut() = data.cloned();
        base.calls.borrow_mut().push(HelperCall::Enter { hwnd: hwndtarget as isize, pt: (pt.x, pt.y), effect: dweffect, desc });
        HResult::S_OK
    }

    unsafe extern "system" fn drag_leave(this: *mut c_void) -> HResult {
        let base = unsafe { &*base_from_slot::<MockHelperCom, 0>(this) };
        let desc = base.data.borrow_mut().take().as_ref().and_then(read_drop_description);
        base.calls.borrow_mut().push(HelperCall::Leave { desc });
        HResult::S_OK
    }

    unsafe extern "system" fn drag_over(this: *mut c_void, ppt: *const POINT, dweffect: DROPEFFECT) -> HResult {
        let base = unsafe { &*base_from_slot::<MockHelperCom, 0>(this) };
        let pt = unsafe { *ppt };
        let desc = base.data.borrow().as_ref().and_then(read_drop_description);
        base.calls.borrow_mut().push(HelperCall::Over { pt: (pt.x, pt.y), effect: dweffect, desc });
        HResult::S_OK
    }

    unsafe extern "system" fn drop_data(
        this: *mut c_void, pdataobject: *mut c_void, ppt: *const POINT, dweffect: DROPEFFECT,
    ) -> HResult {
        let base = unsafe { &*base_from_slot::<MockHelperCom, 0>(this) };
        let pt = unsafe { *ppt };
        let data = unsafe { ComPtr::<IDataObject>::from_raw_borrowed(&pdataobject) };
        let desc = data.and_then(read_drop_description);
        *base.data.borrow_mut() = None;
        base.calls.borrow_mut().push(HelperCall::Drop { pt: (pt.x, pt.y), effect: dweffect, desc });
        HResult::S_OK
    }

    unsafe extern "system" fn show(_this: *mut c_void, _fshow: rune_win32::core::BOOL) -> HResult {
        HResult::S_OK
    }
}

fn make_data_object(paths: &[&str]) -> ComPtr<IDataObject> {
    // SAFETY: creates an in-process shell IDataObject and optionally attaches a CF_HDROP medium.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let data = create_empty_data_object().expect("SHCreateDataObject");
        if !paths.is_empty() {
            let mut units: Vec<u16> = paths
                .iter()
                .flat_map(|p| p.encode_utf16().chain([0]))
                .collect();
            units.push(0);
            let header: [u32; 5] = [20, 0, 0, 0, 1];
            let mut bytes: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
            bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
            let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len());
            assert!(!h.is_null());
            let ptr = GlobalLock(h);
            assert!(!ptr.is_null());
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
            GlobalUnlock(h);
            let format = FORMATETC {
                cfFormat: CF_HDROP,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT,
                lindex: -1,
                tymed: TYMED_HGLOBAL as u32,
            };
            let stg = STGMEDIUM {
                tymed: TYMED_HGLOBAL as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: ptr::null_mut(),
            };
            if data_set_data(&data, &format, &stg, true).is_err() {
                GlobalFree(h);
                panic!("SetData(CF_HDROP) failed");
            }
        }
        data
    }
}

#[test]
fn dropping_guard_revokes_and_prunes_so_recycled_hwnd_registers_fresh() {
    let win = MessageWindow::new();
    let key = win.key();

    let first = install_hwnd(win.hwnd()).expect("first install should register");
    assert!(install_hwnd(win.hwnd()).is_none(), "second install on a live window is a no-op");
    set_files_for(key, first.token, true);
    assert!(push_step(key, first.token, FileStep::Enter(vec!["stale.txt".into()], Some((1.0, 2.0)))));
    assert!(files_for(key, first.token));

    let stale_token = first.token;
    drop(first);

    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)), "dropping the guard must prune DESTS");
    assert!(!push_step(key, stale_token, FileStep::Move((3.0, 4.0))), "late callback after prune must not re-insert into DESTS");
    set_files_for(key, stale_token, true);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)), "set_files after prune must not re-insert into DESTS");

    // Re-installing on the same HWND proves both that DESTS was pruned and that RevokeDragDrop
    // released the previous OLE registration (otherwise RegisterDragDrop fails with
    // DRAGDROP_E_ALREADYREGISTERED).
    let second = install_hwnd(win.hwnd()).expect("recycled HWND must register again after drop");
    assert_ne!(second.token, stale_token);
    assert!(!files_for(key, second.token), "recycled HWND must not inherit stale files flag");
    assert!(take_hwnd(key).is_empty(), "recycled HWND must not inherit stale drag steps");

    // A stale token from the first window cannot touch the recycled window's entry.
    assert!(!push_step(key, stale_token, FileStep::Leave));
    set_files_for(key, stale_token, true);
    assert!(!files_for(key, second.token));
    assert!(take_hwnd(key).is_empty());

    // The recycled window receives its own drags normally.
    set_files_for(key, second.token, true);
    assert!(push_step(key, second.token, FileStep::Enter(vec!["fresh.txt".into()], Some((5.0, 6.0)))));
    assert!(files_for(key, second.token));
    assert_eq!(take_hwnd(key), [FileStep::Enter(vec!["fresh.txt".into()], Some((5.0, 6.0)))]);

    drop(second);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
}

#[test]
fn failed_register_does_not_leak_dests_entry() {
    let invalid = ptr::null_mut();
    assert!(install_hwnd(invalid).is_none());
    assert!(DESTS.with(|d| !d.borrow().contains_key(&0)));
}

#[test]
fn drop_target_forwards_to_helper_applies_descriptions_and_respects_effects() {
    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let calls = Rc::new(RefCell::new(Vec::new()));
    set_helper_for(key, guard.token, MockHelper::new(calls.clone()));

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();
    let data = make_data_object(&["photo.png"]);

    // 1. DragEnter forwards to IDropTargetHelper with copy default masked by allowed.
    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK;
    // SAFETY: in-process COM call on our own hidden HWND_MESSAGE target.
    unsafe {
        target.DragEnter(&data, 0, POINTL { x: 10, y: 20 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_COPY);
    let steps = take_hwnd(key);
    assert_eq!(steps.len(), 1);
    assert!(matches!(
        &steps[0],
        FileStep::EnterWith { paths, mods, allowed, .. }
            if paths == &[PathBuf::from("photo.png")]
                && *mods == crate::Mods::default()
                && *allowed == DragOperations::ALL
    ));
    assert_eq!(
        calls.borrow().as_slice(),
        &[HelperCall::Enter { hwnd: key, pt: (10, 20), effect: DROPEFFECT_COPY, desc: None }],
    );

    // 2. Runtime frame sets Move + "Move to Documents": writes CFSTR_DROPDESCRIPTION and notifies helper immediately.
    let fb = DropFeedback::move_files().description(DropDescription::move_to("Documents"));
    set_feedback_hwnd(key, Some(&fb));
    assert_eq!(
        calls.borrow().last(),
        Some(&HelperCall::Over {
            pt: (10, 20),
            effect: DROPEFFECT_MOVE,
            desc: Some(RecordedDesc {
                kind: DROPIMAGE_MOVE,
                message: "Move to %1".into(),
                insert: "Documents".into(),
            }),
        }),
    );

    // 3. DragOver with Shift returns DROPEFFECT_MOVE, forwards to helper, and emits MoveWith(shift).
    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragOver(MK_SHIFT, POINTL { x: 14, y: 24 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_MOVE);
    let steps = take_hwnd(key);
    assert_eq!(steps.len(), 1);
    assert!(matches!(
        &steps[0],
        FileStep::MoveWith { mods, allowed, .. }
            if mods.shift && !mods.ctrl && *allowed == (DragOperations::COPY | DragOperations::MOVE)
    ));

    // 4. Stationary identical DragOver does not push duplicate MoveWith steps.
    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragOver(MK_SHIFT, POINTL { x: 14, y: 24 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_MOVE);
    assert!(take_hwnd(key).is_empty());

    // 5. If source forbids Move, Move feedback is constrained to DROPEFFECT_NONE.
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragOver(MK_SHIFT, POINTL { x: 14, y: 24 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_NONE);
    let steps = take_hwnd(key);
    assert_eq!(steps.len(), 1, "allowed-set change must emit MoveWith even when pointer is stationary");

    // 6. Drop returns DROPEFFECT_MOVE, calls helper.Drop, clears CFSTR_DROPDESCRIPTION afterward,
    // and delivers DropWith carrying DragOperation::Move.
    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.Drop(&data, MK_SHIFT, POINTL { x: 14, y: 24 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_MOVE);
    assert!(matches!(
        calls.borrow().last(),
        Some(HelperCall::Drop { pt: (14, 24), effect, desc: Some(d) })
            if *effect == DROPEFFECT_MOVE && d.kind == DROPIMAGE_MOVE && d.insert == "Documents"
    ));
    let cleared = read_drop_description(&data).expect("cleared description present");
    assert_eq!(cleared, RecordedDesc { kind: DROPIMAGE_INVALID, message: String::new(), insert: String::new() });
    let steps = take_hwnd(key);
    assert_eq!(steps.len(), 1);
    assert!(matches!(
        &steps[0],
        FileStep::DropWith { paths, mods, operation, .. }
            if paths == &[PathBuf::from("photo.png")]
                && mods.shift
                && *operation == Some(DragOperation::Move)
    ));

    drop(guard);
}

#[test]
fn drag_leave_clears_description_before_notifying_helper_and_refused_drop_leaves() {
    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let calls = Rc::new(RefCell::new(Vec::new()));
    set_helper_for(key, guard.token, MockHelper::new(calls.clone()));

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();
    let data = make_data_object(&["doc.pdf"]);

    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&data, 0, POINTL { x: 5, y: 5 }, &mut eff).unwrap();
    }
    let _ = take_hwnd(key);
    let fb = DropFeedback::copy().description(DropDescription::copy_to("Inbox"));
    set_feedback_hwnd(key, Some(&fb));

    // DragLeave must clear CFSTR_DROPDESCRIPTION (DROPIMAGE_INVALID) before calling helper.DragLeave.
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe { target.DragLeave().unwrap(); }
    assert_eq!(
        calls.borrow().last(),
        Some(&HelperCall::Leave {
            desc: Some(RecordedDesc { kind: DROPIMAGE_INVALID, message: String::new(), insert: String::new() }),
        }),
    );
    assert_eq!(take_hwnd(key), [FileStep::Leave]);

    // Second drag: app refuses drop (DropFeedback::none()); Drop returns DROPEFFECT_NONE and pushes Leave.
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&data, 0, POINTL { x: 8, y: 9 }, &mut eff).unwrap();
    }
    let _ = take_hwnd(key);
    set_feedback_hwnd(key, Some(&DropFeedback::none()));
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.Drop(&data, 0, POINTL { x: 8, y: 9 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_NONE);
    assert_eq!(take_hwnd(key), [FileStep::Leave]);

    drop(guard);
}

#[test]
fn non_file_and_muted_drags_still_forward_none_to_helper_so_drag_image_persists() {
    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let calls = Rc::new(RefCell::new(Vec::new()));
    set_helper_for(key, guard.token, MockHelper::new(calls.clone()));

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();
    let empty = make_data_object(&[]);

    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&empty, 0, POINTL { x: 1, y: 2 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_NONE);
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        target.DragOver(0, POINTL { x: 3, y: 4 }, &mut eff).unwrap();
        target.DragLeave().unwrap();
    }
    assert_eq!(eff, DROPEFFECT_NONE);
    assert!(take_hwnd(key).is_empty(), "non-file drag must not enqueue FileSteps");
    assert_eq!(
        calls.borrow().as_slice(),
        &[
            HelperCall::Enter { hwnd: key, pt: (1, 2), effect: DROPEFFECT_NONE, desc: None },
            HelperCall::Over { pt: (3, 4), effect: DROPEFFECT_NONE, desc: None },
            HelperCall::Leave { desc: None },
        ],
    );

    // Muted drag (own app drag without within_app) behaves identically.
    calls.borrow_mut().clear();
    let files = make_data_object(&["self.png"]);
    mute(true);
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&files, 0, POINTL { x: 7, y: 8 }, &mut eff).unwrap();
        target.DragLeave().unwrap();
    }
    mute(false);
    assert_eq!(eff, DROPEFFECT_NONE);
    assert!(take_hwnd(key).is_empty());
    assert_eq!(calls.borrow().len(), 2);

    drop(guard);
}

#[test]
fn write_wide_fixed_truncates_without_splitting_surrogates_and_strips_nuls() {
    // 5-slot buffer holds at most 4 UTF-16 code units + NUL.
    let mut buf = [0u16; 5];
    // "abc" (3 units) + emoji (2 units) would overflow 4 units; emoji must not be split.
    write_wide_fixed("abc😀z", &mut buf);
    assert_eq!(buf, [b'a' as u16, b'b' as u16, b'c' as u16, 0, 0]);

    // Interior NULs are stripped instead of prematurely terminating the string.
    let mut buf2 = [0u16; 8];
    write_wide_fixed("a\0b\0c", &mut buf2);
    assert_eq!(read_wide_nul(&buf2), "abc");

    // Full DROPDESCRIPTION round-trip.
    let raw = build_drop_description(Some(&DropDescription::copy_to("Docs")));
    let kind = raw.r#type;
    let msg = raw.szMessage;
    let ins = raw.szInsert;
    assert_eq!(kind, DROPIMAGE_COPY);
    assert_eq!(read_wide_nul(&msg), "Copy to %1");
    assert_eq!(read_wide_nul(&ins), "Docs");
}

#[test]
fn mods_from_key_state_maps_shift_ctrl_and_alt() {
    let m = mods_from_key_state(MK_SHIFT | MK_CONTROL | MK_ALT);
    assert!(m.shift);
    assert!(m.ctrl);
    assert!(m.cmd, "cmd mirrors ctrl on Windows");
    assert!(m.alt);
    assert!(!m.logo);

    let none = mods_from_key_state(0);
    assert_eq!(none, crate::Mods::default());
}

#[test]
fn consecutive_drag_enter_without_leave_cleans_up_prior_description_and_helper() {
    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let calls = Rc::new(RefCell::new(Vec::new()));
    set_helper_for(key, guard.token, MockHelper::new(calls.clone()));

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();
    let data1 = make_data_object(&["first.txt"]);
    let data2 = make_data_object(&["second.txt"]);

    let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&data1, 0, POINTL { x: 1, y: 2 }, &mut eff).unwrap();
    }
    let _ = take_hwnd(key);
    let fb = DropFeedback::move_files().description(DropDescription::move_to("Folder"));
    set_feedback_hwnd(key, Some(&fb));

    // Second DragEnter without DragLeave must clear data1's description, notify helper.DragLeave,
    // emit Leave for first.txt, and then enter cleanly with second.txt.
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&data2, 0, POINTL { x: 8, y: 9 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_COPY);
    let cleared = read_drop_description(&data1).expect("cleared prior description");
    assert_eq!(cleared, RecordedDesc { kind: DROPIMAGE_INVALID, message: String::new(), insert: String::new() });
    {
        let recorded = calls.borrow();
        assert!(matches!(recorded.get(recorded.len() - 2), Some(HelperCall::Leave { .. })));
        assert!(matches!(recorded.last(), Some(HelperCall::Enter { pt: (8, 9), effect, .. }) if *effect == DROPEFFECT_COPY));
    }
    let steps = take_hwnd(key);
    assert_eq!(steps.len(), 2);
    assert_eq!(steps[0], FileStep::Leave);
    assert!(matches!(&steps[1], FileStep::EnterWith { paths, .. } if paths == &[PathBuf::from("second.txt")]));

    drop(guard);
}

#[test]
fn real_shell_drag_drop_helper_creates_and_enables_drop_description_text() {
    // SAFETY: in-process COM instantiation of the OS shell drag-drop helper; no window shown.
    unsafe {
        let _ = OleInitialize(ptr::null());
        let target_helper: ComPtr<IDropTargetHelper> =
            co_create(&CLSID_DRAG_DROP_HELPER, CLSCTX_INPROC_SERVER)
                .expect("CLSID_DragDropHelper must provide IDropTargetHelper");
        drop(target_helper);

        let source_helper: ComPtr<IDragSourceHelper> =
            co_create(&CLSID_DRAG_DROP_HELPER, CLSCTX_INPROC_SERVER)
                .expect("CLSID_DragDropHelper must provide IDragSourceHelper");
        let source_helper2: ComPtr<IDragSourceHelper2> = source_helper
            .cast()
            .expect("CLSID_DragDropHelper must support IDragSourceHelper2");
        (source_helper2.vtbl().SetFlags)(source_helper2.as_raw(), DSH_ALLOWDROPDESCRIPTIONTEXT as u32)
            .ok()
            .expect("SetFlags(DSH_ALLOWDROPDESCRIPTIONTEXT) must succeed");
    }
}

#[test]
fn drop_target_com_methods_contain_panics_and_write_dropeffect_none() {
    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    set_files_for(key, guard.token, true);

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();
    let data = make_data_object(&["panic.txt"]);

    // Hold a live RefCell borrow on DESTS so each IDropTarget_Impl method panics in pure Rust
    // inside guard_com (before returning across IDropTarget's extern "system" vtable shim),
    // rather than panicking across a nested mock COM extern "system" thunk.
    DESTS.with(|d| {
        let _active_borrow = d.borrow_mut();

        let mut eff = DROPEFFECT_COPY | DROPEFFECT_MOVE;
        // SAFETY: in-process COM calls through the generated extern "system" vtable shims.
        unsafe {
            assert!(target.DragEnter(&data, 0, POINTL { x: 4, y: 5 }, &mut eff).is_ok());
        }
        assert_eq!(eff, DROPEFFECT_NONE, "panicking DragEnter must overwrite effect with DROPEFFECT_NONE");

        let mut eff = DROPEFFECT_COPY;
        // SAFETY: in-process COM call through the generated extern "system" vtable shim.
        unsafe {
            assert!(target.DragOver(0, POINTL { x: 6, y: 7 }, &mut eff).is_ok());
        }
        assert_eq!(eff, DROPEFFECT_NONE, "panicking DragOver must overwrite effect with DROPEFFECT_NONE");

        // SAFETY: in-process COM call through the generated extern "system" vtable shim.
        unsafe {
            assert!(target.DragLeave().is_ok());
        }

        let mut eff = DROPEFFECT_COPY;
        // SAFETY: in-process COM call through the generated extern "system" vtable shim.
        unsafe {
            assert!(target.Drop(&data, 0, POINTL { x: 6, y: 7 }, &mut eff).is_ok());
        }
        assert_eq!(eff, DROPEFFECT_NONE, "panicking Drop must overwrite effect with DROPEFFECT_NONE");
    });

    // All four calls panicked on DESTS.borrow_mut() inside guard_com before touching the session
    // or enqueuing steps, leaving the active session intact and DESTS unpoisoned.
    assert!(files_for(key, guard.token));
    assert!(take_hwnd(key).is_empty());

    drop(guard);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
}

fn attach_text(data: &ComPtr<IDataObject>, text: &str) {
    use rune_win32::Win32::System::Ole::CF_UNICODETEXT;
    let mut bytes = Vec::with_capacity((text.len() + 1) * 2);
    for u in text.encode_utf16() {
        bytes.extend_from_slice(&u.to_le_bytes());
    }
    bytes.extend_from_slice(&0u16.to_le_bytes());
    // SAFETY: allocates a movable HGLOBAL holding NUL-terminated UTF-16LE bytes and transfers
    // ownership to `data.SetData` with `fRelease = true`.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len());
        assert!(!h.is_null());
        let ptr = GlobalLock(h);
        assert!(!ptr.is_null());
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
        GlobalUnlock(h);
        let format = FORMATETC {
            cfFormat: CF_UNICODETEXT,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        };
        let stg = STGMEDIUM {
            tymed: TYMED_HGLOBAL as u32,
            u: STGMEDIUM_0 { hGlobal: h },
            pUnkForRelease: ptr::null_mut(),
        };
        if data_set_data(data, &format, &stg, true).is_err() {
            GlobalFree(h);
            panic!("SetData(CF_UNICODETEXT) failed");
        }
    }
}

#[test]
fn unicode_text_and_dual_file_text_ole_drags_enqueue_expected_steps() {

    let win = MessageWindow::new();
    let key = win.key();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();

    // 1. Pure text drag emits EnterTextWith then DropTextWith.
    let text_only = make_data_object(&[]);
    attach_text(&text_only, "hello win32");
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&text_only, 0, POINTL { x: 10, y: 20 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_COPY);
    assert!(matches!(take_hwnd(key).as_slice(), [FileStep::EnterTextWith { .. }]));

    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.Drop(&text_only, 0, POINTL { x: 10, y: 20 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_COPY);
    assert!(matches!(
        take_hwnd(key).as_slice(),
        [FileStep::DropTextWith { text, .. }] if text == "hello win32"
    ));

    // 2. Dual CF_HDROP + CF_UNICODETEXT drag emits EnterFilesAndTextWith and DropFilesAndTextWith.
    let dual = make_data_object(&["a.txt"]);
    attach_text(&dual, "a.txt");
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&dual, 0, POINTL { x: 12, y: 22 }, &mut eff).unwrap();
    }
    assert!(matches!(
        take_hwnd(key).as_slice(),
        [FileStep::EnterFilesAndTextWith { paths, .. }] if paths == &[std::path::PathBuf::from("a.txt")]
    ));
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        target.Drop(&dual, 0, POINTL { x: 12, y: 22 }, &mut eff).unwrap();
    }
    assert!(matches!(
        take_hwnd(key).as_slice(),
        [FileStep::DropFilesAndTextWith { paths, text, .. }]
            if paths == &[std::path::PathBuf::from("a.txt")] && text == "a.txt"
    ));

    drop(guard);
}

#[test]
fn install_hwnd_with_filters_interest_overrides_scale_and_routes_to_sink() {
    use std::cell::Cell;

    let win = MessageWindow::new();
    let key = win.key();
    let seen = Rc::new(RefCell::new(Vec::<FileStep>::new()));
    let accept = Rc::new(Cell::new(true));
    let scale_val = Rc::new(Cell::new(2.0_f32));

    let seen_cb = Rc::clone(&seen);
    let accept_cb = Rc::clone(&accept);
    let scale_cb = Rc::clone(&scale_val);
    let guard = install_hwnd_with(
        win.hwnd(),
        HwndDropOptions {
            interest: DropInterest { files: true, text: false },
            scale: Some(Rc::new(move || scale_cb.get())),
            on_step: Some(Rc::new(move |step| {
                if !accept_cb.get() {
                    return false;
                }
                seen_cb.borrow_mut().push(step);
                true
            })),
        },
    )
    .expect("install_hwnd_with");
    let target: ComPtr<IDropTarget> = Target { hwnd: key, token: guard.token }.into_com();

    // Text-only drag is refused when interest is files-only.
    let text_only = make_data_object(&[]);
    attach_text(&text_only, "only text");
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        target.DragEnter(&text_only, 0, POINTL { x: 40, y: 60 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
        eff = DROPEFFECT_COPY;
        target.Drop(&text_only, 0, POINTL { x: 40, y: 60 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
    }
    assert!(seen.borrow().is_empty());

    // Dual drag strips text when interest is files-only, uses scale override, and bypasses `steps`.
    let dual = make_data_object(&["report.txt"]);
    attach_text(&dual, "report.txt");
    let mut client = POINT { x: 40, y: 60 };
    // SAFETY: `win` is our own live window on this thread.
    unsafe { rune_win32::Win32::Graphics::Gdi::ScreenToClient(win.hwnd(), &mut client); }
    let expected_at = (client.x as f32 / 2.0, client.y as f32 / 2.0);
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        eff = DROPEFFECT_COPY;
        target.DragEnter(&dual, 0, POINTL { x: 40, y: 60 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        eff = DROPEFFECT_COPY;
        target.Drop(&dual, 0, POINTL { x: 40, y: 60 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
    }
    assert!(take_hwnd(key).is_empty(), "sink-backed target must not buffer into Dest::steps");
    {
        let steps = seen.borrow();
        assert!(matches!(
            steps.as_slice(),
            [FileStep::EnterWith { at: a1, .. }, FileStep::DropWith { at: a2, .. }]
                if *a1 == expected_at && *a2 == expected_at
        ));
    }
    seen.borrow_mut().clear();

    // Rejecting inside `on_step` forces `Drop` to return `DROPEFFECT_NONE`.
    accept.set(false);
    // SAFETY: in-process COM call on our live `IDropTarget` implementation.
    unsafe {
        eff = DROPEFFECT_COPY;
        target.Drop(&dual, 0, POINTL { x: 40, y: 60 }, &mut eff).unwrap();
    }
    assert_eq!(eff, DROPEFFECT_NONE);
    accept.set(true);

    // Stale token cannot mutate interest; live token switches to text-only.
    let stale_token = guard.token.wrapping_add(99);
    set_interest_for(key, stale_token, DropInterest { files: false, text: true });
    let files_only = make_data_object(&["a.txt"]);
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        eff = DROPEFFECT_COPY;
        target.DragEnter(&files_only, 0, POINTL { x: 10, y: 10 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY, "stale token must not alter interest");
        target.DragLeave().unwrap();
    }
    seen.borrow_mut().clear();

    set_interest_for(key, guard.token, DropInterest { files: false, text: true });
    // SAFETY: in-process COM calls on our live `IDropTarget` implementation.
    unsafe {
        eff = DROPEFFECT_COPY;
        target.DragEnter(&files_only, 0, POINTL { x: 10, y: 10 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_NONE, "text-only target must refuse file-only drag");
        target.DragLeave().unwrap();
        eff = DROPEFFECT_COPY;
        target.DragEnter(&text_only, 0, POINTL { x: 10, y: 10 }, &mut eff).unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        target.DragLeave().unwrap();
    }
    assert!(matches!(
        seen.borrow().as_slice(),
        [FileStep::EnterTextWith { .. }, FileStep::Leave]
    ));

    // Stale token cannot mutate feedback.
    set_feedback_for(key, stale_token, Some(&DropFeedback::none()));
    drop(guard);
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
}

#[test]
fn sink_uninstalling_during_drag_enter_does_not_reenter_dests() {
    let win = MessageWindow::new();
    let key = win.key();
    let slot: Rc<RefCell<Option<DropTarget>>> = Rc::new(RefCell::new(None));
    let slot_cb = Rc::clone(&slot);
    let guard = install_hwnd_with(
        win.hwnd(),
        HwndDropOptions {
            interest: DropInterest::ALL,
            scale: None,
            on_step: Some(Rc::new(move |_| {
                let prev = slot_cb.borrow_mut().take();
                drop(prev);
                true
            })),
        },
    )
    .expect("install_hwnd_with");
    let token = guard.token;
    *slot.borrow_mut() = Some(guard);

    let target: ComPtr<IDropTarget> = Target { hwnd: key, token }.into_com();
    let data = make_data_object(&["close.txt"]);
    let mut eff = DROPEFFECT_COPY;
    // SAFETY: in-process COM call; `target` holds its own strong ref across `uninstall_hwnd`.
    unsafe {
        target.DragEnter(&data, 0, POINTL { x: 5, y: 5 }, &mut eff).unwrap();
    }
    assert!(slot.borrow().is_none());
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
}
