#![allow(unsafe_code)]

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows::Win32::Foundation::{HGLOBAL, HWND, POINTL};
use windows::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, IBindCtx, IDataObject, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    CF_HDROP, DROPEFFECT_COPY, DROPEFFECT_MOVE, DROPEFFECT_NONE, IDropTarget, OleInitialize,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::UI::Shell::{
    BHID_DataObject, FD_ATTRIBUTES, FD_FILESIZE, FILEDESCRIPTORW, IShellItem, SHCreateDataObject,
    SHCreateItemFromParsingName,
};
use windows::core::{Interface, PCWSTR};
use windows_sys::Win32::Foundation::{GlobalFree, HWND as SysHwnd, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{
    GMEM_MOVEABLE, GMEM_ZEROINIT, GlobalAlloc, GlobalLock, GlobalUnlock,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, HWND_MESSAGE, RegisterClassW, WNDCLASSW,
};

use super::super::imp::{
    Target, install_hwnd, mute, set_feedback_hwnd, take_hwnd, uninstall_hwnd,
};
use super::*;
use crate::drag_out::{DragItem, DragOperation, PromisedFile};

/// Bridges `rune_transfer`'s `rune_core::com::ComPtr<IDataObject>` to `windows`'s `IDataObject`
/// until `drop_target` migrates off the `windows` crate.
///
/// # Safety
/// The caller must have initialized COM/OLE on the current thread.
unsafe fn populate_data_object(item: &DragItem) -> Option<IDataObject> {
    // SAFETY: Caller guarantees COM/OLE is initialized on the current thread.
    let raw = unsafe { crate::drag_out::populate_data_object(item) }?;
    // SAFETY: `raw.into_raw()` transfers one owned `IDataObject` COM reference matching
    // `windows::Win32::System::Com::IDataObject`'s ABI.
    Some(unsafe { <IDataObject as Interface>::from_raw(raw.into_raw()) })
}
use crate::el::DropFeedback;
use crate::window::FileStep;

unsafe extern "system" fn test_wndproc(
    hwnd: SysHwnd,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
) -> LRESULT {
    // SAFETY: default window procedure for a hidden test message-only window.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}

struct MessageWindow(SysHwnd);

impl MessageWindow {
    fn new() -> Self {
        let class: Vec<u16> = "RunePromiseDropTargetTest\0".encode_utf16().collect();
        // SAFETY: creates a hidden message-only window owned by this thread.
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
                0,
                class.as_ptr(),
                std::ptr::null(),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                std::ptr::null_mut(),
                instance,
                std::ptr::null(),
            );
            assert!(!hwnd.is_null(), "CreateWindowExW failed");
            Self(hwnd)
        }
    }

    fn hwnd(&self) -> HWND {
        HWND(self.0.cast())
    }

    fn key(&self) -> isize {
        self.0 as isize
    }
}

impl Drop for MessageWindow {
    fn drop(&mut self) {
        // SAFETY: destroys the message-only window created by `MessageWindow::new`.
        unsafe { DestroyWindow(self.0) };
    }
}

struct MuteGuard;

impl MuteGuard {
    fn on() -> Self {
        mute(true);
        Self
    }
}

impl Drop for MuteGuard {
    fn drop(&mut self) {
        mute(false);
    }
}

fn cleanup_staging_dir_of(path: &std::path::Path) {
    if let Some(dir) = path.parent()
        && dir.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str())
            == Some(DROP_STAGING_ROOT_NAME)
    {
        std::fs::remove_dir_all(dir).ok();
    }
}

fn cleanup_parent_dir(paths: &[PathBuf]) {
    if let Some(first) = paths.first() {
        cleanup_staging_dir_of(first);
    }
}

fn push_descriptor(
    out: &mut Vec<u8>,
    name: &str,
    attrs: u32,
    size_hint: Option<u64>,
) {
    let mut fd = FILEDESCRIPTORW::default();
    let mut flags = FD_ATTRIBUTES.0 as u32;
    fd.dwFileAttributes = attrs;
    if let Some(size) = size_hint {
        flags |= FD_FILESIZE.0 as u32;
        fd.nFileSizeHigh = (size >> 32) as u32;
        fd.nFileSizeLow = size as u32;
    }
    fd.dwFlags = flags;
    let mut fname = [0u16; 260];
    for (dst, unit) in fname.iter_mut().take(259).zip(name.encode_utf16()) {
        *dst = unit;
    }
    fd.cFileName = fname;
    // SAFETY: `FILEDESCRIPTORW` is a packed POD struct initialized via `Default`.
    let raw = unsafe {
        std::slice::from_raw_parts((&raw const fd).cast::<u8>(), size_of::<FILEDESCRIPTORW>())
    };
    out.extend_from_slice(raw);
}

fn attach_hglobal(data: &IDataObject, cf: u16, lindex: i32, bytes: &[u8]) {
    // SAFETY: allocates a movable HGLOBAL and transfers ownership to `data.SetData` on success.
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE | GMEM_ZEROINIT, bytes.len().max(1));
        assert!(!h.is_null(), "GlobalAlloc failed");
        let ptr = GlobalLock(h);
        assert!(!ptr.is_null(), "GlobalLock failed");
        if !bytes.is_empty() {
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast(), bytes.len());
        }
        GlobalUnlock(h);
        let format = FORMATETC {
            cfFormat: cf,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        let stg = STGMEDIUM {
            tymed: TYMED_HGLOBAL.0 as u32,
            u: STGMEDIUM_0 { hGlobal: HGLOBAL(h) },
            pUnkForRelease: std::mem::ManuallyDrop::new(None),
        };
        if data.SetData(&format, &stg, true).is_err() {
            GlobalFree(h);
            panic!("SetData failed for format {cf}");
        }
    }
}

#[test]
fn parse_descriptor_bytes_rejects_empty_truncated_and_oversized_buffers() {
    assert!(parse_descriptor_bytes(&[]).is_empty());
    assert!(parse_descriptor_bytes(&[1, 0, 0]).is_empty());
    assert!(parse_descriptor_bytes(&0u32.to_le_bytes()).is_empty());

    let mut truncated = 1u32.to_le_bytes().to_vec();
    truncated.extend_from_slice(&[0u8; 32]);
    assert!(parse_descriptor_bytes(&truncated).is_empty());

    let over_cap = (MAX_PROMISED_ITEMS as u32 + 1).to_le_bytes();
    assert!(parse_descriptor_bytes(&over_cap).is_empty());
    assert!(parse_descriptor_bytes(&u32::MAX.to_le_bytes()).is_empty());
}

#[test]
fn parse_descriptor_bytes_sanitizes_deduplicates_skips_directories_and_preserves_lindex() {
    let mut raw = 4u32.to_le_bytes().to_vec();
    push_descriptor(&mut raw, "subdir", FILE_ATTRIBUTE_DIRECTORY, None);
    push_descriptor(&mut raw, "../../report.pdf", FILE_ATTRIBUTE_NORMAL, Some(0x1_0000_002A));
    push_descriptor(&mut raw, "report.pdf", FILE_ATTRIBUTE_NORMAL, None);
    push_descriptor(&mut raw, "CON.txt", FILE_ATTRIBUTE_NORMAL, Some(0));
    // Trailing allocator padding beyond exact byte count must be tolerated.
    raw.extend_from_slice(&[0xAA; 16]);

    let parsed = parse_descriptor_bytes(&raw);
    assert_eq!(parsed.total_descriptors, 4);
    assert_eq!(
        parsed.entries,
        vec![
            PromisedEntry {
                lindex: 1,
                name: "report.pdf".to_owned(),
                size_hint: Some(0x1_0000_002A),
            },
            PromisedEntry {
                lindex: 2,
                name: "report (2).pdf".to_owned(),
                size_hint: None,
            },
            PromisedEntry {
                lindex: 3,
                name: "_CON.txt".to_owned(),
                size_hint: Some(0),
            },
        ]
    );
}

#[test]
fn promise_only_within_app_drag_stays_lazy_on_hover_and_drops_into_second_window() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let payload = b"%PDF-1.7 promised within app".to_vec();
    let payload_c = payload.clone();
    let item = DragItem::new()
        .promise_bytes("report.pdf", move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(payload_c)
        })
        .within_app();
    assert!(item.drops_within_app());

    let win_src = MessageWindow::new();
    let win_dst = MessageWindow::new();
    let guard_src = install_hwnd(win_src.hwnd()).expect("install src");
    let guard_dst = install_hwnd(win_dst.hwnd()).expect("install dst");
    let target_src: IDropTarget = Target { hwnd: win_src.key(), token: guard_src.token }.into();
    let target_dst: IDropTarget = Target { hwnd: win_dst.key(), token: guard_dst.token }.into();

    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget` instances.
    let dropped_paths = unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&item).expect("populate_data_object");

        // Hover source window, move, and leave (cancelled on source): must stay lazy.
        let mut eff = DROPEFFECT_COPY;
        target_src
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 10, y: 12 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win_src.key()).as_slice(),
            [FileStep::EnterWith { paths, .. }] if paths == &[PathBuf::from("report.pdf")]
        ));

        let mut eff = DROPEFFECT_COPY;
        target_src
            .DragOver(MODIFIERKEYS_FLAGS(0), POINTL { x: 14, y: 18 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        target_src.DragLeave().unwrap();
        assert!(matches!(take_hwnd(win_src.key()).last(), Some(FileStep::Leave)));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "hover/leave must not invoke writer");

        // Hover second window: still lazy.
        let mut eff = DROPEFFECT_COPY;
        target_dst
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 20, y: 24 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win_dst.key()).as_slice(),
            [FileStep::EnterWith { paths, .. }] if paths == &[PathBuf::from("report.pdf")]
        ));
        assert_eq!(calls.load(Ordering::SeqCst), 0, "enter on second window must stay lazy");

        // Drop onto second window.
        let mut eff = DROPEFFECT_COPY;
        target_dst
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 20, y: 24 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);

        // Drop the producer data object right away (as `DoDragDrop` returning does before the
        // host drains `take()` on the next event-loop turn).
        drop(data);

        let steps = take_hwnd(win_dst.key());
        match steps.as_slice() {
            [FileStep::DropWith { paths, operation: Some(DragOperation::Copy), .. }] => {
                paths.clone()
            }
            other => panic!("expected DropWith on second window, got {other:?}"),
        }
    };

    assert_eq!(calls.load(Ordering::SeqCst), 1, "writer must run exactly once on drop");
    assert_eq!(dropped_paths.len(), 1);
    assert_eq!(dropped_paths[0].file_name().and_then(|n| n.to_str()), Some("report.pdf"));
    assert_eq!(std::fs::read(&dropped_paths[0]).expect("read delivered file"), payload);

    cleanup_parent_dir(&dropped_paths);
    drop(guard_dst);
    drop(guard_src);
}

#[test]
fn same_window_self_drop_handles_empty_and_duplicate_names_and_respects_mute() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_muted = Arc::clone(&calls);
    let muted_item = DragItem::new().promise_bytes("blocked.txt", move || {
        calls_muted.fetch_add(1, Ordering::SeqCst);
        Ok(b"nope".to_vec())
    });

    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    // Muted drag (non-within_app) must be rejected without touching the writer.
    {
        let _muted = MuteGuard::on();
        // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
        unsafe {
            OleInitialize(None).ok();
            let data = populate_data_object(&muted_item).expect("data");
            let mut eff = DROPEFFECT_COPY;
            target
                .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 4, y: 4 }, &mut eff)
                .unwrap();
            assert_eq!(eff, DROPEFFECT_NONE);
            let mut eff = DROPEFFECT_COPY;
            target
                .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 4, y: 4 }, &mut eff)
                .unwrap();
            assert_eq!(eff, DROPEFFECT_NONE);
        }
    }
    assert!(take_hwnd(win.key()).is_empty());
    assert_eq!(calls.load(Ordering::SeqCst), 0);

    // Unmuted same-window drop with empty file + duplicate filenames.
    let item = DragItem::new()
        .promise_bytes("dup.txt", || Ok(Vec::new()))
        .promise_bytes("dup.txt", || Ok(b"second-bytes".to_vec()))
        .within_app();
    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    let dropped = unsafe {
        let data = populate_data_object(&item).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 8, y: 8 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::EnterWith { paths, .. }]
                if paths == &[PathBuf::from("dup.txt"), PathBuf::from("dup (2).txt")]
        ));
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 8, y: 8 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        drop(data);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. }] => paths.clone(),
            other => panic!("expected DropWith, got {other:?}"),
        }
    };

    assert_eq!(dropped.len(), 2);
    assert_eq!(dropped[0].file_name().and_then(|n| n.to_str()), Some("dup.txt"));
    assert_eq!(dropped[1].file_name().and_then(|n| n.to_str()), Some("dup (2).txt"));
    assert_eq!(std::fs::read(&dropped[0]).expect("read empty"), b"");
    assert_eq!(std::fs::read(&dropped[1]).expect("read second"), b"second-bytes");

    cleanup_parent_dir(&dropped);
    drop(guard);
}

#[test]
fn rejected_feedback_and_disallowed_operation_never_invoke_promise_writer() {
    let calls = Arc::new(AtomicUsize::new(0));
    let calls_c = Arc::clone(&calls);
    let item = DragItem::new()
        .promise_bytes("secret.bin", move || {
            calls_c.fetch_add(1, Ordering::SeqCst);
            Ok(b"secret".to_vec())
        })
        .within_app();

    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&item).expect("data");

        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 5, y: 5 }, &mut eff)
            .unwrap();
        assert!(!take_hwnd(win.key()).is_empty());

        set_feedback_hwnd(win.key(), Some(&DropFeedback::none()));
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 5, y: 5 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
        assert!(matches!(take_hwnd(win.key()).as_slice(), [FileStep::Leave]));

        // Move-only allowed mask with default (copy-only) feedback also declines without writing.
        let mut eff = DROPEFFECT_MOVE;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 5, y: 5 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
    }

    assert_eq!(calls.load(Ordering::SeqCst), 0, "declined drops must stay lazy");
    drop(guard);
}

#[test]
fn failing_promise_returns_none_and_partial_failure_keeps_only_succeeded_files() {
    let errors = Arc::new(AtomicUsize::new(0));
    let errors_c = Arc::clone(&errors);
    let fail_only = DragItem::new()
        .promised_file(
            PromisedFile::new("missing.bin", |_| {
                Err(io::Error::new(io::ErrorKind::NotFound, "missing"))
            })
            .on_error(move |_| {
                errors_c.fetch_add(1, Ordering::SeqCst);
            }),
        )
        .within_app();

    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&fail_only).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 1, y: 1 }, &mut eff)
            .unwrap();
        assert!(!take_hwnd(win.key()).is_empty());
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 1, y: 1 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
        assert!(matches!(take_hwnd(win.key()).as_slice(), [FileStep::Leave]));
    }
    assert_eq!(errors.load(Ordering::SeqCst), 1);

    let partial = DragItem::new()
        .promise_bytes("good.txt", || Ok(b"ok-data".to_vec()))
        .promised_file(PromisedFile::new("bad.txt", |dest| {
            std::fs::write(dest, b"partial")?;
            Err(io::Error::other("write failed"))
        }))
        .within_app();
    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    let dropped = unsafe {
        let data = populate_data_object(&partial).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 2, y: 2 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        drop(data);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. }] => paths.clone(),
            other => panic!("expected partial DropWith, got {other:?}"),
        }
    };
    assert_eq!(dropped.len(), 1);
    assert_eq!(dropped[0].file_name().and_then(|n| n.to_str()), Some("good.txt"));
    assert_eq!(std::fs::read(&dropped[0]).expect("read good"), b"ok-data");
    let staging_dir = dropped[0].parent().expect("parent dir");
    assert!(!staging_dir.join("bad.txt").exists(), "failed file must not linger");

    cleanup_parent_dir(&dropped);
    drop(guard);
}

#[test]
fn dual_promise_and_text_and_fallback_when_promise_fails() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    let dual = DragItem::new()
        .promise_bytes("note.md", || Ok(b"# title".to_vec()))
        .text("plain note")
        .within_app();
    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    let dropped = unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&dual).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 6, y: 6 }, &mut eff)
            .unwrap();
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::EnterFilesAndTextWith { paths, .. }] if paths == &[PathBuf::from("note.md")]
        ));
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 6, y: 6 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        drop(data);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropFilesAndTextWith { paths, text, .. }] => {
                assert_eq!(text, "plain note");
                paths.clone()
            }
            other => panic!("expected DropFilesAndTextWith, got {other:?}"),
        }
    };
    assert_eq!(std::fs::read(&dropped[0]).expect("read note"), b"# title");
    cleanup_parent_dir(&dropped);

    // If promise fails when text is also attached, fall back cleanly to DropTextWith.
    let fallback = DragItem::new()
        .promised_file(PromisedFile::new("broken.md", |_| Err(io::Error::other("boom"))))
        .text("fallback text")
        .within_app();
    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        let data = populate_data_object(&fallback).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 7, y: 7 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(matches!(
            take_hwnd(win.key()).as_slice(),
            [FileStep::DropTextWith { text, .. }] if text == "fallback text"
        ));
    }

    drop(guard);
}

#[test]
fn hglobal_single_item_lindex_minus_one_trims_size_hint_and_descriptor_without_contents_is_ignored()
{
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    let mut desc = 1u32.to_le_bytes().to_vec();
    push_descriptor(&mut desc, "clip.txt", FILE_ATTRIBUTE_NORMAL, Some(5));

    // SAFETY: in-process COM calls on shell `IDataObject` and live `IDropTarget`.
    let dropped = unsafe {
        OleInitialize(None).ok();
        // Descriptor without FileContents must be refused.
        let desc_only: IDataObject = SHCreateDataObject(None, None, None).expect("data object");
        attach_hglobal(&desc_only, file_descriptor_format(), -1, &desc);
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&desc_only, MODIFIERKEYS_FLAGS(0), POINTL { x: 3, y: 3 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_NONE);
        assert!(take_hwnd(win.key()).is_empty());

        // Single-item TYMED_HGLOBAL stored at lindex = -1 with trailing padding bytes trimmed by FD_FILESIZE.
        attach_hglobal(&desc_only, file_contents_format(), -1, b"helloPADDING");
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&desc_only, MODIFIERKEYS_FLAGS(0), POINTL { x: 3, y: 3 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        assert!(!take_hwnd(win.key()).is_empty());

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&desc_only, MODIFIERKEYS_FLAGS(0), POINTL { x: 3, y: 3 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. }] => paths.clone(),
            other => panic!("expected DropWith for HGLOBAL contents, got {other:?}"),
        }
    };

    assert_eq!(std::fs::read(&dropped[0]).expect("read trimmed hglobal"), b"hello");
    cleanup_parent_dir(&dropped);
    drop(guard);
}

#[test]
fn reentrant_uninstall_during_promise_materialization_does_not_panic_or_enqueue() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let key = win.key();
    let token = guard.token;
    let target: IDropTarget = Target { hwnd: key, token }.into();

    let item = DragItem::new()
        .promise_bytes("reenter.txt", move || {
            uninstall_hwnd(key, token);
            Ok(b"should-be-cleaned-up".to_vec())
        })
        .within_app();

    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&item).expect("data");
        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 9, y: 9 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_NONE, "uninstalled window must report DROPEFFECT_NONE");
    }
    assert!(take_hwnd(key).is_empty());
    drop(guard);
}

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(tag: &str) -> Self {
        static SEQ: AtomicUsize = AtomicUsize::new(0);
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!(
            "rune-win32-drop-{tag}-{}-{seq}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        Self(dir)
    }

    fn write_file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, bytes).expect("write temp test file");
        path
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

fn same_existing_path(a: &std::path::Path, b: &std::path::Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => a == b,
    }
}

fn is_under_rune_drops(path: &std::path::Path) -> bool {
    path.components().any(|c| c.as_os_str() == DROP_STAGING_ROOT_NAME)
}

fn rune_drops_has_file_named(name: &str) -> bool {
    let root = std::env::temp_dir().join(DROP_STAGING_ROOT_NAME);
    let Ok(entries) = std::fs::read_dir(root) else {
        return false;
    };
    entries.flatten().any(|entry| entry.path().join(name).exists())
}

fn build_hdrop_bytes(path: &std::path::Path) -> Vec<u8> {
    let units: Vec<u16> = path.to_string_lossy().encode_utf16().chain([0, 0]).collect();
    // DROPFILES: pFiles (20), pt (0, 0), fNC (0), fWide (1).
    let header: [u32; 5] = [20, 0, 0, 0, 1];
    let mut bytes: Vec<u8> = header.iter().flat_map(|v| v.to_le_bytes()).collect();
    bytes.extend(units.iter().flat_map(|u| u.to_le_bytes()));
    bytes
}

#[test]
fn shell_file_data_object_does_not_duplicate_hdrop_from_file_contents() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    let tmp = TempTestDir::new("shell-nodup");
    let file_name = format!("explorer-real-{}.txt", std::process::id());
    let real_file = tmp.write_file(&file_name, b"real explorer bytes");
    let wide_path: Vec<u16> = real_file.to_string_lossy().encode_utf16().chain([0]).collect();

    // SAFETY: in-process COM calls on live Shell `IDataObject`s and `IDropTarget`.
    unsafe {
        OleInitialize(None).ok();

        // 1. Real Explorer shell data object (`SHCreateItemFromParsingName` -> `BHID_DataObject`).
        let shell_item: IShellItem =
            SHCreateItemFromParsingName(PCWSTR(wide_path.as_ptr()), None::<&IBindCtx>)
                .expect("SHCreateItemFromParsingName");
        let shell_data: IDataObject = shell_item
            .BindToHandler(None::<&IBindCtx>, &BHID_DataObject)
            .expect("BindToHandler(BHID_DataObject)");
        assert!(!is_rune_promise_object(&shell_data));

        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&shell_data, MODIFIERKEYS_FLAGS(0), POINTL { x: 10, y: 10 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::EnterWith { paths, .. } | FileStep::EnterFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 1, "Shell DragEnter must not duplicate CF_HDROP: {paths:?}");
                assert!(same_existing_path(&paths[0], &real_file));
            }
            other => panic!("expected Enter step for shell drag, got {other:?}"),
        }

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&shell_data, MODIFIERKEYS_FLAGS(0), POINTL { x: 10, y: 10 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. } | FileStep::DropFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 1, "Shell Drop must not duplicate CF_HDROP: {paths:?}");
                assert!(same_existing_path(&paths[0], &real_file));
                assert!(!is_under_rune_drops(&paths[0]));
            }
            other => panic!("expected Drop step for shell drag, got {other:?}"),
        }
        assert!(
            !rune_drops_has_file_named(&file_name),
            "Shell drop must not materialize copies under rune-drops/"
        );

        // 2. Rune-internal real-file-only drag (`SHCreateDataObject` with real ITEMIDLIST, no promises).
        let file_only_item = DragItem::new().file(real_file.clone()).within_app();
        let file_only_data = populate_data_object(&file_only_item).expect("file-only data");
        assert!(!is_rune_promise_object(&file_only_data));

        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&file_only_data, MODIFIERKEYS_FLAGS(0), POINTL { x: 12, y: 12 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::EnterWith { paths, .. } | FileStep::EnterFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 1);
                assert!(same_existing_path(&paths[0], &real_file));
            }
            other => panic!("expected Enter step for file-only drag, got {other:?}"),
        }

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&file_only_data, MODIFIERKEYS_FLAGS(0), POINTL { x: 12, y: 12 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. } | FileStep::DropFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 1);
                assert!(same_existing_path(&paths[0], &real_file));
                assert!(!is_under_rune_drops(&paths[0]));
            }
            other => panic!("expected Drop step for file-only drag, got {other:?}"),
        }
        assert!(!rune_drops_has_file_named(&file_name));

        // 3. Explicit external object advertising BOTH CF_HDROP and FileGroupDescriptorW/FileContents
        //    without Rune's private marker (guaranteed coverage across all Windows builds).
        let dup_name = format!("shell-dup-{}.txt", std::process::id());
        let mut desc = 1u32.to_le_bytes().to_vec();
        push_descriptor(&mut desc, &dup_name, FILE_ATTRIBUTE_NORMAL, Some(19));
        let dual_external: IDataObject = SHCreateDataObject(None, None, None).expect("dual data");
        attach_hglobal(&dual_external, CF_HDROP.0, -1, &build_hdrop_bytes(&real_file));
        attach_hglobal(&dual_external, file_descriptor_format(), -1, &desc);
        attach_hglobal(&dual_external, file_contents_format(), -1, b"real explorer bytes");
        assert!(!is_rune_promise_object(&dual_external));
        assert!(!read_descriptors(&dual_external).is_empty());

        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&dual_external, MODIFIERKEYS_FLAGS(0), POINTL { x: 14, y: 14 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::EnterWith { paths, .. }] => {
                assert_eq!(paths.len(), 1);
                assert!(same_existing_path(&paths[0], &real_file));
            }
            other => panic!("expected EnterWith for external CF_HDROP+FileContents, got {other:?}"),
        }

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&dual_external, MODIFIERKEYS_FLAGS(0), POINTL { x: 14, y: 14 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropWith { paths, .. }] => {
                assert_eq!(paths.len(), 1);
                assert!(same_existing_path(&paths[0], &real_file));
                assert!(!is_under_rune_drops(&paths[0]));
            }
            other => panic!("expected DropWith for external CF_HDROP+FileContents, got {other:?}"),
        }
        assert!(
            !rune_drops_has_file_named(&dup_name),
            "External CF_HDROP drop must not materialize FileContents under rune-drops/"
        );
    }

    drop(guard);
}

#[test]
fn mixed_hdrop_and_promise_drag_preserves_existing_path_and_materializes_promise() {
    let win = MessageWindow::new();
    let guard = install_hwnd(win.hwnd()).expect("install");
    let target: IDropTarget = Target { hwnd: win.key(), token: guard.token }.into();

    let tmp = TempTestDir::new("mixed-real");
    let existing_name = format!("existing-real-{}.txt", std::process::id());
    let existing = tmp.write_file(&existing_name, b"real-file-bytes");
    let item = DragItem::new()
        .file(existing.clone())
        .promise_bytes("virtual.txt", || Ok(b"virt-bytes".to_vec()))
        .within_app();

    // SAFETY: in-process COM calls on live `IDataObject` and `IDropTarget`.
    let dropped = unsafe {
        OleInitialize(None).ok();
        let data = populate_data_object(&item).expect("data");
        assert!(is_rune_promise_object(&data));
        let mut eff = DROPEFFECT_COPY;
        target
            .DragEnter(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 11, y: 13 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::EnterFilesAndTextWith { paths, .. }] => {
                assert_eq!(paths.len(), 2);
                assert!(same_existing_path(&paths[0], &existing));
                assert_eq!(paths[1], PathBuf::from("virtual.txt"));
            }
            other => panic!("expected EnterFilesAndTextWith, got {other:?}"),
        }

        let mut eff = DROPEFFECT_COPY;
        target
            .Drop(&data, MODIFIERKEYS_FLAGS(0), POINTL { x: 11, y: 13 }, &mut eff)
            .unwrap();
        assert_eq!(eff, DROPEFFECT_COPY);
        drop(data);
        match take_hwnd(win.key()).as_slice() {
            [FileStep::DropFilesAndTextWith { paths, .. }] => paths.clone(),
            other => panic!("expected DropFilesAndTextWith, got {other:?}"),
        }
    };

    assert_eq!(dropped.len(), 2);
    assert!(same_existing_path(&dropped[0], &existing));
    assert!(!is_under_rune_drops(&dropped[0]));
    assert!(!rune_drops_has_file_named(&existing_name));
    assert_eq!(dropped[1].file_name().and_then(|n| n.to_str()), Some("virtual.txt"));
    assert_eq!(std::fs::read(&dropped[1]).expect("read virtual file"), b"virt-bytes");

    cleanup_staging_dir_of(&dropped[1]);
    drop(guard);
}
