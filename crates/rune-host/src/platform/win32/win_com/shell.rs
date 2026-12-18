//! First-party `#[repr(C)]` STA COM vtables for Win32 Shell, OLE drop target, taskbar, jump list,
//! file dialog, and input pane interfaces. None implement `FreeThreaded`.

#![allow(non_snake_case, dead_code)]

use core::ffi::c_void;
use core::mem::{offset_of, size_of};
use core::ptr;

use rune_core::com::ole::{IDataObject, IStream};
use rune_core::com::{ComInterface, ComPtr, ComResult, Guid, HResult, IUnknownVtbl};
use rune_win32::Win32::Foundation::{HWND, POINT, POINTL, PROPERTYKEY, RECT};
use rune_win32::Win32::System::Com::StructuredStorage::PROPVARIANT;
use rune_win32::Win32::System::Com::{FORMATETC, STGMEDIUM};
use rune_win32::Win32::System::Ole::DROPEFFECT;
use rune_win32::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use rune_win32::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
use rune_win32::Win32::UI::Shell::{FILEOPENDIALOGOPTIONS, SIGDN, TBPFLAG};
use rune_win32::Win32::UI::WindowsAndMessaging::HICON;
use rune_win32::core::{BOOL, PCWSTR, PWSTR};

use super::take_out_ptr;

#[doc(hidden)] pub type RawFn = *const c_void;

#[doc(hidden)] pub const CLSID_FILE_OPEN_DIALOG: Guid =
    Guid::from_u128(0xdc1c5a9c_e88a_4dde_a5a1_60f82a20aef7);
#[doc(hidden)] pub const CLSID_FILE_SAVE_DIALOG: Guid =
    Guid::from_u128(0xc0b4e2f3_ba21_4773_8dba_335ec946eb8b);
#[doc(hidden)] pub const CLSID_FILE_OPERATION: Guid =
    Guid::from_u128(0x3ad05575_8857_4850_9277_11b85bdb8e09);
#[doc(hidden)] pub const CLSID_DRAG_DROP_HELPER: Guid =
    Guid::from_u128(0x4657278a_411b_11d2_839a_00c04fd918d0);
#[doc(hidden)] pub const CLSID_TASKBAR_LIST: Guid =
    Guid::from_u128(0x56fdf344_fd6d_11d0_958a_006097c9a090);
#[doc(hidden)] pub const CLSID_DESTINATION_LIST: Guid =
    Guid::from_u128(0x77f10cf0_3db5_4966_b520_b7c54fd35ed6);
#[doc(hidden)] pub const CLSID_ENUMERABLE_OBJECT_COLLECTION: Guid =
    Guid::from_u128(0x2d3468c1_36a7_43b6_ac24_d3f02fd9607a);
#[doc(hidden)] pub const CLSID_SHELL_LINK: Guid =
    Guid::from_u128(0x00021401_0000_0000_c000_000000000046);
#[doc(hidden)] pub const CLSID_FRAMEWORK_INPUT_PANE: Guid =
    Guid::from_u128(0xd5120aa3_46ba_44c5_822d_ca8092c1fc72);

// ── OLE Drag & Drop ───────────────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct IDropTargetVtbl {
    pub base: IUnknownVtbl,
    /// Note: `pt: POINTL` (8 bytes) is passed by value in the COM ABI (`oleidl.h`).
    pub DragEnter: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        MODIFIERKEYS_FLAGS,
        POINTL,
        *mut DROPEFFECT,
    ) -> HResult,
    pub DragOver: unsafe extern "system" fn(
        *mut c_void,
        MODIFIERKEYS_FLAGS,
        POINTL,
        *mut DROPEFFECT,
    ) -> HResult,
    pub DragLeave: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub Drop: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        MODIFIERKEYS_FLAGS,
        POINTL,
        *mut DROPEFFECT,
    ) -> HResult,
}
#[doc(hidden)] pub struct IDropTarget;
unsafe impl ComInterface for IDropTarget {
    type Vtbl = IDropTargetVtbl;
    const IID: Guid = Guid::from_u128(0x00000122_0000_0000_c000_000000000046);
}

#[repr(C)]
#[doc(hidden)] pub struct IDropTargetHelperVtbl {
    pub base: IUnknownVtbl,
    pub DragEnter: unsafe extern "system" fn(
        *mut c_void,
        HWND,
        *mut c_void,
        *const POINT,
        DROPEFFECT,
    ) -> HResult,
    pub DragLeave: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub DragOver: unsafe extern "system" fn(*mut c_void, *const POINT, DROPEFFECT) -> HResult,
    pub Drop: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const POINT,
        DROPEFFECT,
    ) -> HResult,
    pub Show: unsafe extern "system" fn(*mut c_void, BOOL) -> HResult,
}
#[doc(hidden)] pub struct IDropTargetHelper;
unsafe impl ComInterface for IDropTargetHelper {
    type Vtbl = IDropTargetHelperVtbl;
    const IID: Guid = Guid::from_u128(0x4657278b_411b_11d2_839a_00c04fd918d0);
}

#[cfg(any(test, feature = "test-hooks"))]
#[repr(C)]
#[doc(hidden)] pub struct IDragSourceHelperVtbl {
    pub base: IUnknownVtbl,
    pub _rest: [RawFn; 2],
}
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct IDragSourceHelper;
#[cfg(any(test, feature = "test-hooks"))]
unsafe impl ComInterface for IDragSourceHelper {
    type Vtbl = IDragSourceHelperVtbl;
    const IID: Guid = Guid::from_u128(0xde5bf786_477a_11d2_839d_00c04fd918d0);
}

#[cfg(any(test, feature = "test-hooks"))]
#[repr(C)]
#[doc(hidden)] pub struct IDragSourceHelper2Vtbl {
    pub base: IDragSourceHelperVtbl,
    pub SetFlags: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
}
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub struct IDragSourceHelper2;
#[cfg(any(test, feature = "test-hooks"))]
unsafe impl ComInterface for IDragSourceHelper2 {
    type Vtbl = IDragSourceHelper2Vtbl;
    const IID: Guid = Guid::from_u128(0x83e07d0d_0c5f_4163_bf1a_60b274051e40);
}

// ── Taskbar ───────────────────────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct ITaskbarListVtbl {
    pub base: IUnknownVtbl,
    pub HrInit: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub AddTab: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    pub DeleteTab: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
    pub _activate_tab: RawFn,
    pub _set_active_alt: RawFn,
}
#[doc(hidden)] pub struct ITaskbarList;
unsafe impl ComInterface for ITaskbarList {
    type Vtbl = ITaskbarListVtbl;
    const IID: Guid = Guid::from_u128(0x56fdf342_fd6d_11d0_958a_006097c9a090);
}

#[repr(C)]
#[doc(hidden)] pub struct ITaskbarList2Vtbl {
    pub base: ITaskbarListVtbl,
    pub _mark_fullscreen_window: RawFn,
}
#[doc(hidden)] pub struct ITaskbarList2;
unsafe impl ComInterface for ITaskbarList2 {
    type Vtbl = ITaskbarList2Vtbl;
    const IID: Guid = Guid::from_u128(0x602d4995_b13a_429b_a66e_1935e44f4317);
}

#[repr(C)]
#[doc(hidden)] pub struct ITaskbarList3Vtbl {
    pub base: ITaskbarList2Vtbl,
    pub SetProgressValue: unsafe extern "system" fn(*mut c_void, HWND, u64, u64) -> HResult,
    pub SetProgressState: unsafe extern "system" fn(*mut c_void, HWND, TBPFLAG) -> HResult,
    pub _mid: [RawFn; 7],
    pub SetOverlayIcon: unsafe extern "system" fn(*mut c_void, HWND, HICON, PCWSTR) -> HResult,
    pub _tail: [RawFn; 2],
}
#[doc(hidden)] pub struct ITaskbarList3;
unsafe impl ComInterface for ITaskbarList3 {
    type Vtbl = ITaskbarList3Vtbl;
    const IID: Guid = Guid::from_u128(0xea1afb91_9e28_4b86_90e9_9e9f8a5eefaf);
}

// ── File Dialog & Shell Items ─────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct IModalWindowVtbl {
    pub base: IUnknownVtbl,
    pub Show: unsafe extern "system" fn(*mut c_void, HWND) -> HResult,
}
#[doc(hidden)] pub struct IModalWindow;
unsafe impl ComInterface for IModalWindow {
    type Vtbl = IModalWindowVtbl;
    const IID: Guid = Guid::from_u128(0xb4db1657_70d7_485e_8e3e_6fcb5a5c1802);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileDialogVtbl {
    pub base: IModalWindowVtbl,
    pub SetFileTypes: unsafe extern "system" fn(*mut c_void, u32, *const COMDLG_FILTERSPEC) -> HResult,
    pub SetFileTypeIndex: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub GetFileTypeIndex: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub _advise: RawFn,
    pub _unadvise: RawFn,
    pub SetOptions: unsafe extern "system" fn(*mut c_void, FILEOPENDIALOGOPTIONS) -> HResult,
    pub GetOptions: unsafe extern "system" fn(*mut c_void, *mut FILEOPENDIALOGOPTIONS) -> HResult,
    pub _set_default_folder: RawFn,
    pub SetFolder: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _get_folder: RawFn,
    pub _get_current_selection: RawFn,
    pub SetFileName: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub _get_file_name: RawFn,
    pub SetTitle: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub SetOkButtonLabel: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub SetFileNameLabel: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub GetResult: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _add_place: RawFn,
    pub SetDefaultExtension: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub _tail: [RawFn; 4],
}
#[doc(hidden)] pub struct IFileDialog;
unsafe impl ComInterface for IFileDialog {
    type Vtbl = IFileDialogVtbl;
    const IID: Guid = Guid::from_u128(0x42f85136_db7e_439c_85f1_e4075d135fc8);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileOpenDialogVtbl {
    pub base: IFileDialogVtbl,
    pub GetResults: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HResult,
    pub _get_selected_items: RawFn,
}
#[doc(hidden)] pub struct IFileOpenDialog;
unsafe impl ComInterface for IFileOpenDialog {
    type Vtbl = IFileOpenDialogVtbl;
    const IID: Guid = Guid::from_u128(0xd57c7288_d4ad_4768_be02_9d969532d960);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileSaveDialogVtbl {
    pub base: IFileDialogVtbl,
    pub _rest: [RawFn; 5],
}
#[doc(hidden)] pub struct IFileSaveDialog;
unsafe impl ComInterface for IFileSaveDialog {
    type Vtbl = IFileSaveDialogVtbl;
    const IID: Guid = Guid::from_u128(0x84bccd23_5fde_4cdb_aea4_af64b83d78ab);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileDialogCustomizeVtbl {
    pub base: IUnknownVtbl,
    pub _before_add: [RawFn; 5],
    pub AddCheckButton: unsafe extern "system" fn(*mut c_void, u32, PCWSTR, BOOL) -> HResult,
    pub _mid: [RawFn; 8],
    pub GetCheckButtonState: unsafe extern "system" fn(*mut c_void, u32, *mut BOOL) -> HResult,
    pub _tail: [RawFn; 12],
}
#[doc(hidden)] pub struct IFileDialogCustomize;
unsafe impl ComInterface for IFileDialogCustomize {
    type Vtbl = IFileDialogCustomizeVtbl;
    const IID: Guid = Guid::from_u128(0xe6fdd21a_163f_4975_9c8c_a69f1ba37034);
}

#[repr(C)]
#[doc(hidden)] pub struct IShellItemVtbl {
    pub base: IUnknownVtbl,
    pub BindToHandler: unsafe extern "system" fn(
        *mut c_void,
        *mut c_void,
        *const Guid,
        *const Guid,
        *mut *mut c_void,
    ) -> HResult,
    pub _get_parent: RawFn,
    pub GetDisplayName: unsafe extern "system" fn(*mut c_void, SIGDN, *mut PWSTR) -> HResult,
    pub _tail: [RawFn; 2],
}
#[doc(hidden)] pub struct IShellItem;
unsafe impl ComInterface for IShellItem {
    type Vtbl = IShellItemVtbl;
    const IID: Guid = Guid::from_u128(0x43826d1e_e718_42ee_bc55_a1e261c37bfe);
}

#[repr(C)]
#[doc(hidden)] pub struct IShellItemArrayVtbl {
    pub base: IUnknownVtbl,
    pub _before: [RawFn; 4],
    pub GetCount: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub GetItemAt: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HResult,
    pub _enum_items: RawFn,
}
#[doc(hidden)] pub struct IShellItemArray;
unsafe impl ComInterface for IShellItemArray {
    type Vtbl = IShellItemArrayVtbl;
    const IID: Guid = Guid::from_u128(0xb63ea76d_1f85_456f_a19c_48159efa858b);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileOperationVtbl {
    pub base: IUnknownVtbl,
    pub _before_flags: [RawFn; 2],
    pub SetOperationFlags: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub _before_delete: [RawFn; 12],
    pub DeleteItem: unsafe extern "system" fn(*mut c_void, *mut c_void, *mut c_void) -> HResult,
    pub _before_perform: [RawFn; 2],
    pub PerformOperations: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub GetAnyOperationsAborted: unsafe extern "system" fn(*mut c_void, *mut BOOL) -> HResult,
}
#[doc(hidden)] pub struct IFileOperation;
unsafe impl ComInterface for IFileOperation {
    type Vtbl = IFileOperationVtbl;
    const IID: Guid = Guid::from_u128(0x947aab5f_0a5c_4c13_b4d6_4bf7836fc9f8);
}

#[repr(C)]
#[doc(hidden)] pub struct IFileOperationProgressSinkVtbl {
    pub base: IUnknownVtbl,
    pub StartOperations: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub FinishOperations: unsafe extern "system" fn(*mut c_void, HResult) -> HResult,
    pub PreRenameItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR) -> HResult,
    pub PostRenameItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR, HResult, *mut c_void) -> HResult,
    pub PreMoveItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR) -> HResult,
    pub PostMoveItem: unsafe extern "system" fn(
        *mut c_void, u32, *mut c_void, *mut c_void, PCWSTR, HResult, *mut c_void,
    ) -> HResult,
    pub PreCopyItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, *mut c_void, PCWSTR) -> HResult,
    pub PostCopyItem: unsafe extern "system" fn(
        *mut c_void, u32, *mut c_void, *mut c_void, PCWSTR, HResult, *mut c_void,
    ) -> HResult,
    pub PreDeleteItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void) -> HResult,
    pub PostDeleteItem:
        unsafe extern "system" fn(*mut c_void, u32, *mut c_void, HResult, *mut c_void) -> HResult,
    pub PreNewItem: unsafe extern "system" fn(*mut c_void, u32, *mut c_void, PCWSTR) -> HResult,
    pub PostNewItem: unsafe extern "system" fn(
        *mut c_void, u32, *mut c_void, PCWSTR, PCWSTR, u32, HResult, *mut c_void,
    ) -> HResult,
    pub UpdateProgress: unsafe extern "system" fn(*mut c_void, u32, u32) -> HResult,
    pub ResetTimer: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub PauseTimer: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub ResumeTimer: unsafe extern "system" fn(*mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IFileOperationProgressSink;
unsafe impl ComInterface for IFileOperationProgressSink {
    type Vtbl = IFileOperationProgressSinkVtbl;
    const IID: Guid = Guid::from_u128(0x04b0f1a7_9490_44bc_96e1_4296a31252e2);
}

// ── Jump List & Property Store ────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct ICustomDestinationListVtbl {
    pub base: IUnknownVtbl,
    pub _set_app_id: RawFn,
    pub BeginList:
        unsafe extern "system" fn(*mut c_void, *mut u32, *const Guid, *mut *mut c_void) -> HResult,
    pub AppendCategory: unsafe extern "system" fn(*mut c_void, PCWSTR, *mut c_void) -> HResult,
    pub _append_known_category: RawFn,
    pub AddUserTasks: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub CommitList: unsafe extern "system" fn(*mut c_void) -> HResult,
    pub _tail: [RawFn; 3],
}
#[doc(hidden)] pub struct ICustomDestinationList;
unsafe impl ComInterface for ICustomDestinationList {
    type Vtbl = ICustomDestinationListVtbl;
    const IID: Guid = Guid::from_u128(0x6332debf_87b5_4670_90c0_5e57b408a49e);
}

#[repr(C)]
#[doc(hidden)] pub struct IObjectArrayVtbl {
    pub base: IUnknownVtbl,
    pub GetCount: unsafe extern "system" fn(*mut c_void, *mut u32) -> HResult,
    pub GetAt: unsafe extern "system" fn(*mut c_void, u32, *const Guid, *mut *mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IObjectArray;
unsafe impl ComInterface for IObjectArray {
    type Vtbl = IObjectArrayVtbl;
    const IID: Guid = Guid::from_u128(0x92ca9dcd_5622_4bba_a805_5e9f541bd8c9);
}

#[repr(C)]
#[doc(hidden)] pub struct IObjectCollectionVtbl {
    pub base: IObjectArrayVtbl,
    pub AddObject: unsafe extern "system" fn(*mut c_void, *mut c_void) -> HResult,
    pub _tail: [RawFn; 3],
}
#[doc(hidden)] pub struct IObjectCollection;
unsafe impl ComInterface for IObjectCollection {
    type Vtbl = IObjectCollectionVtbl;
    const IID: Guid = Guid::from_u128(0x5632b1a4_e38a_400a_928a_d4cd63230295);
}

#[repr(C)]
#[doc(hidden)] pub struct IShellLinkWVtbl {
    pub base: IUnknownVtbl,
    pub _before_desc: [RawFn; 4],
    pub SetDescription: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub _before_args: [RawFn; 2],
    pub GetArguments: unsafe extern "system" fn(*mut c_void, PWSTR, i32) -> HResult,
    pub SetArguments: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
    pub _before_icon: [RawFn; 5],
    pub SetIconLocation: unsafe extern "system" fn(*mut c_void, PCWSTR, i32) -> HResult,
    pub _before_path: [RawFn; 2],
    pub SetPath: unsafe extern "system" fn(*mut c_void, PCWSTR) -> HResult,
}
#[doc(hidden)] pub struct IShellLinkW;
unsafe impl ComInterface for IShellLinkW {
    type Vtbl = IShellLinkWVtbl;
    const IID: Guid = Guid::from_u128(0x000214f9_0000_0000_c000_000000000046);
}

#[repr(C)]
#[doc(hidden)] pub struct IPropertyStoreVtbl {
    pub base: IUnknownVtbl,
    pub _before: [RawFn; 3],
    pub SetValue:
        unsafe extern "system" fn(*mut c_void, *const PROPERTYKEY, *const PROPVARIANT) -> HResult,
    pub Commit: unsafe extern "system" fn(*mut c_void) -> HResult,
}
#[doc(hidden)] pub struct IPropertyStore;
unsafe impl ComInterface for IPropertyStore {
    type Vtbl = IPropertyStoreVtbl;
    const IID: Guid = Guid::from_u128(0x886d8eeb_8cf2_4446_8d02_cdba1dbdcf99);
}

// ── Framework Input Pane ──────────────────────────────────────────────────────────────────────────

#[repr(C)]
#[doc(hidden)] pub struct IFrameworkInputPaneVtbl {
    pub base: IUnknownVtbl,
    pub _advise: RawFn,
    pub AdviseWithHWND:
        unsafe extern "system" fn(*mut c_void, HWND, *mut c_void, *mut u32) -> HResult,
    pub Unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HResult,
    pub Location: unsafe extern "system" fn(*mut c_void, *mut RECT) -> HResult,
}
#[doc(hidden)] pub struct IFrameworkInputPane;
unsafe impl ComInterface for IFrameworkInputPane {
    type Vtbl = IFrameworkInputPaneVtbl;
    const IID: Guid = Guid::from_u128(0x5752238b_24f0_495a_82f1_2fd593056796);
}

#[repr(C)]
#[doc(hidden)] pub struct IFrameworkInputPaneHandlerVtbl {
    pub base: IUnknownVtbl,
    pub Showing: unsafe extern "system" fn(*mut c_void, *const RECT, BOOL) -> HResult,
    pub Hiding: unsafe extern "system" fn(*mut c_void, BOOL) -> HResult,
}
#[doc(hidden)] pub struct IFrameworkInputPaneHandler;
unsafe impl ComInterface for IFrameworkInputPaneHandler {
    type Vtbl = IFrameworkInputPaneHandlerVtbl;
    const IID: Guid = Guid::from_u128(0x226c537b_1e76_4d9e_a760_33db29922f18);
}

// ── OLE DataObject / Stream / Shell helpers ───────────────────────────────────────────────────────

#[doc(hidden)] pub unsafe fn data_query_get_data(data: &ComPtr<IDataObject>, fmt: &FORMATETC) -> HResult {
    unsafe { (data.vtbl().QueryGetData)(data.as_raw(), fmt) }
}

#[doc(hidden)] pub unsafe fn data_get_data(
    data: &ComPtr<IDataObject>,
    fmt: &FORMATETC,
) -> ComResult<STGMEDIUM> {
    let mut med = STGMEDIUM::default();
    unsafe { (data.vtbl().GetData)(data.as_raw(), fmt, &mut med) }.ok()?;
    Ok(med)
}

#[doc(hidden)] pub unsafe fn data_set_data(
    data: &ComPtr<IDataObject>,
    fmt: &FORMATETC,
    med: &STGMEDIUM,
    release: bool,
) -> ComResult<()> {
    unsafe { (data.vtbl().SetData)(data.as_raw(), fmt, med, BOOL::from(release)) }.ok()
}

#[doc(hidden)] pub unsafe fn stream_read(stream: &ComPtr<IStream>, buf: &mut [u8]) -> (HResult, u32) {
    let mut read = 0u32;
    let hr = unsafe {
        (stream.vtbl().base.Read)(stream.as_raw(), buf.as_mut_ptr().cast(), buf.len() as u32, &mut read)
    };
    (hr, read)
}

#[doc(hidden)] pub unsafe fn create_shell_item_from_path(wide_nul: &[u16]) -> ComResult<ComPtr<IShellItem>> {
    let iid = IShellItem::IID.to_sys();
    let mut out = ptr::null_mut();
    let hr = HResult(unsafe {
        rune_win32::Win32::UI::Shell::SHCreateItemFromParsingName(
            wide_nul.as_ptr(),
            ptr::null_mut(),
            &iid,
            &mut out,
        )
    });
    unsafe { take_out_ptr(hr, out) }
}

#[cfg(any(test, feature = "test-hooks"))]
#[allow(non_snake_case)]
#[doc(hidden)] pub trait DropTargetTestExt {
    unsafe fn DragEnter(&self, data: &ComPtr<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()>;
    unsafe fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()>;
    unsafe fn DragLeave(&self) -> ComResult<()>;
    unsafe fn Drop(&self, data: &ComPtr<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()>;
}

#[cfg(any(test, feature = "test-hooks"))]
impl DropTargetTestExt for ComPtr<IDropTarget> {
    unsafe fn DragEnter(&self, data: &ComPtr<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()> {
        unsafe { (self.vtbl().DragEnter)(self.as_raw(), data.as_raw(), keys, pt, out) }.ok()
    }
    unsafe fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()> {
        unsafe { (self.vtbl().DragOver)(self.as_raw(), keys, pt, out) }.ok()
    }
    unsafe fn DragLeave(&self) -> ComResult<()> {
        unsafe { (self.vtbl().DragLeave)(self.as_raw()) }.ok()
    }
    unsafe fn Drop(&self, data: &ComPtr<IDataObject>, keys: MODIFIERKEYS_FLAGS, pt: POINTL, out: *mut DROPEFFECT) -> ComResult<()> {
        unsafe { (self.vtbl().Drop)(self.as_raw(), data.as_raw(), keys, pt, out) }.ok()
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub unsafe fn create_empty_data_object() -> ComResult<ComPtr<IDataObject>> {
    let iid = IDataObject::IID.to_sys();
    let mut out = ptr::null_mut();
    let hr = HResult(unsafe {
        rune_win32::Win32::UI::Shell::SHCreateDataObject(
            ptr::null(),
            0,
            ptr::null(),
            ptr::null_mut(),
            &iid,
            &mut out,
        )
    });
    unsafe { take_out_ptr(hr, out) }
}

const _: () = {
    const P: usize = size_of::<usize>();
    assert!(size_of::<IDropTargetVtbl>() == 7 * P);
    assert!(offset_of!(IDropTargetVtbl, Drop) == 6 * P);
    assert!(size_of::<IDropTargetHelperVtbl>() == 8 * P);
    assert!(offset_of!(IDropTargetHelperVtbl, DragLeave) == 4 * P);
    assert!(offset_of!(IDropTargetHelperVtbl, DragOver) == 5 * P);
    assert!(offset_of!(IDropTargetHelperVtbl, Show) == 7 * P);
    assert!(size_of::<ITaskbarListVtbl>() == 8 * P);
    assert!(offset_of!(ITaskbarListVtbl, HrInit) == 3 * P);
    assert!(offset_of!(ITaskbarListVtbl, DeleteTab) == 5 * P);
    assert!(size_of::<ITaskbarList2Vtbl>() == 9 * P);
    assert!(size_of::<ITaskbarList3Vtbl>() == 21 * P);
    assert!(offset_of!(ITaskbarList3Vtbl, SetProgressValue) == 9 * P);
    assert!(offset_of!(ITaskbarList3Vtbl, SetProgressState) == 10 * P);
    assert!(offset_of!(ITaskbarList3Vtbl, SetOverlayIcon) == 18 * P);
    assert!(size_of::<IModalWindowVtbl>() == 4 * P);
    assert!(size_of::<IFileDialogVtbl>() == 27 * P);
    assert!(offset_of!(IFileDialogVtbl, SetFileTypes) == 4 * P);
    assert!(offset_of!(IFileDialogVtbl, SetOptions) == 9 * P);
    assert!(offset_of!(IFileDialogVtbl, GetOptions) == 10 * P);
    assert!(offset_of!(IFileDialogVtbl, SetFolder) == 12 * P);
    assert!(offset_of!(IFileDialogVtbl, SetFileName) == 15 * P);
    assert!(offset_of!(IFileDialogVtbl, SetTitle) == 17 * P);
    assert!(offset_of!(IFileDialogVtbl, GetResult) == 20 * P);
    assert!(offset_of!(IFileDialogVtbl, SetDefaultExtension) == 22 * P);
    assert!(size_of::<IFileOpenDialogVtbl>() == 29 * P);
    assert!(offset_of!(IFileOpenDialogVtbl, GetResults) == 27 * P);
    assert!(size_of::<IFileSaveDialogVtbl>() == 32 * P);
    assert!(size_of::<IFileDialogCustomizeVtbl>() == 30 * P);
    assert!(offset_of!(IFileDialogCustomizeVtbl, AddCheckButton) == 8 * P);
    assert!(offset_of!(IFileDialogCustomizeVtbl, GetCheckButtonState) == 17 * P);
    assert!(size_of::<IShellItemVtbl>() == 8 * P);
    assert!(offset_of!(IShellItemVtbl, GetDisplayName) == 5 * P);
    assert!(size_of::<IShellItemArrayVtbl>() == 10 * P);
    assert!(offset_of!(IShellItemArrayVtbl, GetCount) == 7 * P);
    assert!(offset_of!(IShellItemArrayVtbl, GetItemAt) == 8 * P);
    assert!(size_of::<IFileOperationVtbl>() == 23 * P);
    assert!(offset_of!(IFileOperationVtbl, SetOperationFlags) == 5 * P);
    assert!(offset_of!(IFileOperationVtbl, DeleteItem) == 18 * P);
    assert!(offset_of!(IFileOperationVtbl, PerformOperations) == 21 * P);
    assert!(offset_of!(IFileOperationVtbl, GetAnyOperationsAborted) == 22 * P);
    assert!(size_of::<IFileOperationProgressSinkVtbl>() == 19 * P);
    assert!(offset_of!(IFileOperationProgressSinkVtbl, PreDeleteItem) == 11 * P);
    assert!(offset_of!(IFileOperationProgressSinkVtbl, PostDeleteItem) == 12 * P);
    assert!(size_of::<ICustomDestinationListVtbl>() == 12 * P);
    assert!(offset_of!(ICustomDestinationListVtbl, BeginList) == 4 * P);
    assert!(offset_of!(ICustomDestinationListVtbl, AppendCategory) == 5 * P);
    assert!(offset_of!(ICustomDestinationListVtbl, AddUserTasks) == 7 * P);
    assert!(offset_of!(ICustomDestinationListVtbl, CommitList) == 8 * P);
    assert!(size_of::<IObjectArrayVtbl>() == 5 * P);
    assert!(size_of::<IObjectCollectionVtbl>() == 9 * P);
    assert!(offset_of!(IObjectCollectionVtbl, AddObject) == 5 * P);
    assert!(size_of::<IShellLinkWVtbl>() == 21 * P);
    assert!(offset_of!(IShellLinkWVtbl, SetDescription) == 7 * P);
    assert!(offset_of!(IShellLinkWVtbl, GetArguments) == 10 * P);
    assert!(offset_of!(IShellLinkWVtbl, SetArguments) == 11 * P);
    assert!(offset_of!(IShellLinkWVtbl, SetIconLocation) == 17 * P);
    assert!(offset_of!(IShellLinkWVtbl, SetPath) == 20 * P);
    assert!(size_of::<IPropertyStoreVtbl>() == 8 * P);
    assert!(offset_of!(IPropertyStoreVtbl, SetValue) == 6 * P);
    assert!(offset_of!(IPropertyStoreVtbl, Commit) == 7 * P);
    assert!(size_of::<IFrameworkInputPaneVtbl>() == 7 * P);
    assert!(offset_of!(IFrameworkInputPaneVtbl, AdviseWithHWND) == 4 * P);
    assert!(offset_of!(IFrameworkInputPaneVtbl, Location) == 6 * P);
    assert!(size_of::<IFrameworkInputPaneHandlerVtbl>() == 5 * P);
    assert!(offset_of!(IFrameworkInputPaneHandlerVtbl, Showing) == 3 * P);
    assert!(offset_of!(IFrameworkInputPaneHandlerVtbl, Hiding) == 4 * P);
};
