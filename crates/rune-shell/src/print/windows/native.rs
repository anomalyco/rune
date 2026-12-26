//! Win32 print entry points and shell dispatch.

#[doc(hidden)] pub mod raster;

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::OnceLock;

use rune_win32::Win32::Foundation::{FreeLibrary, HGLOBAL, HINSTANCE, HWND, LPARAM};
use rune_win32::Win32::Graphics::Gdi::HDC;
use rune_win32::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use rune_win32::Win32::UI::Shell::ShellExecuteW;
use rune_win32::Win32::UI::WindowsAndMessaging::SW_HIDE;
use rune_win32::core::{BOOL, PCWSTR};

use super::{
    SPOOL_MAX_AGE, encode_wide, ensure_spool_dir, sanitize_temp_stem, sweep_stale_spool_files,
    write_unique_spool_file_in,
};
use crate::print::{PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintResult};
use raster::print_raster_pages;

/// Win32 `PRINTDLGW` structure (`commdlg.h`: 1-byte packed on 32-bit, natural alignment
/// on 64-bit).
#[cfg_attr(target_pointer_width = "32", repr(C, packed(1)))]
#[cfg_attr(target_pointer_width = "64", repr(C))]
#[doc(hidden)] pub struct PrintDlgWStruct {
    pub l_struct_size: u32,
    pub hwnd_owner: HWND,
    pub h_dev_mode: HGLOBAL,
    pub h_dev_names: HGLOBAL,
    pub h_dc: HDC,
    pub flags: u32,
    pub n_from_page: u16,
    pub n_to_page: u16,
    pub n_min_page: u16,
    pub n_max_page: u16,
    pub n_copies: u16,
    pub h_instance: HINSTANCE,
    pub l_cust_data: LPARAM,
    pub lpfn_print_hook: *mut c_void,
    pub lpfn_setup_hook: *mut c_void,
    pub lp_print_template_name: PCWSTR,
    pub lp_setup_template_name: PCWSTR,
    pub h_print_template: HGLOBAL,
    pub h_setup_template: HGLOBAL,
}

impl Default for PrintDlgWStruct {
    fn default() -> Self {
        Self {
            l_struct_size: std::mem::size_of::<Self>() as u32,
            hwnd_owner: null_mut(),
            h_dev_mode: null_mut(),
            h_dev_names: null_mut(),
            h_dc: null_mut(),
            flags: 0,
            n_from_page: 1,
            n_to_page: 1,
            n_min_page: 1,
            n_max_page: 1,
            n_copies: 1,
            h_instance: null_mut(),
            l_cust_data: 0,
            lpfn_print_hook: null_mut(),
            lpfn_setup_hook: null_mut(),
            lp_print_template_name: null(),
            lp_setup_template_name: null(),
            h_print_template: null_mut(),
            h_setup_template: null_mut(),
        }
    }
}

/// Win32 `DOCINFOW` structure (`wingdi.h`).
#[repr(C)]
#[doc(hidden)] pub struct DocInfoW {
    pub cb_size: i32,
    pub lpsz_doc_name: PCWSTR,
    pub lpsz_output: PCWSTR,
    pub lpsz_datatype: PCWSTR,
    pub fw_type: u32,
}

type PrintDlgWFn = unsafe extern "system" fn(*mut PrintDlgWStruct) -> BOOL;
type CommDlgExtendedErrorFn = unsafe extern "system" fn() -> u32;
type StartDocWFn = unsafe extern "system" fn(HDC, *const DocInfoW) -> i32;
type PageOpFn = unsafe extern "system" fn(HDC) -> i32;

struct ComDlgApi {
    print_dlg_w: PrintDlgWFn,
    comm_dlg_extended_error: CommDlgExtendedErrorFn,
}

struct GdiPrintApi {
    start_doc_w: StartDocWFn,
    start_page: PageOpFn,
    end_page: PageOpFn,
    end_doc: PageOpFn,
    abort_doc: PageOpFn,
}

fn resolve_comdlg() -> Option<&'static ComDlgApi> {
    static API: OnceLock<Option<ComDlgApi>> = OnceLock::new();
    API.get_or_init(|| {
        let dll = encode_wide("comdlg32.dll");
        // SAFETY: `dll` is a NUL-terminated UTF-16 system DLL name;
        // `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts loading to System32.
        let module = unsafe {
            LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a valid HMODULE; symbol names are NUL-terminated ASCII.
        let p_dlg = unsafe { GetProcAddress(module, c"PrintDlgW".as_ptr().cast()) };
        // SAFETY: `module` is a valid HMODULE; symbol name is NUL-terminated ASCII.
        let p_err = unsafe { GetProcAddress(module, c"CommDlgExtendedError".as_ptr().cast()) };
        match (p_dlg, p_err) {
            (Some(p_dlg), Some(p_err)) => {
                // SAFETY: function pointers from `comdlg32.dll` match the documented Win32
                // `PrintDlgW` and `CommDlgExtendedError` signatures; module stays loaded.
                let api = unsafe {
                    ComDlgApi {
                        print_dlg_w: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            PrintDlgWFn,
                        >(p_dlg),
                        comm_dlg_extended_error: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            CommDlgExtendedErrorFn,
                        >(p_err),
                    }
                };
                Some(api)
            }
            _ => {
                // SAFETY: `module` was loaded above and no pointers are retained.
                unsafe { FreeLibrary(module) };
                None
            }
        }
    })
    .as_ref()
}

fn resolve_gdi_print() -> Option<&'static GdiPrintApi> {
    static API: OnceLock<Option<GdiPrintApi>> = OnceLock::new();
    API.get_or_init(|| {
        let dll = encode_wide("gdi32.dll");
        // SAFETY: `dll` is a NUL-terminated UTF-16 system DLL name;
        // `LOAD_LIBRARY_SEARCH_SYSTEM32` restricts loading to System32.
        let module = unsafe {
            LoadLibraryExW(dll.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32)
        };
        if module.is_null() {
            return None;
        }
        // SAFETY: `module` is a valid HMODULE; symbol names are NUL-terminated ASCII.
        let s_doc = unsafe { GetProcAddress(module, c"StartDocW".as_ptr().cast()) };
        // SAFETY: `module` is a valid HMODULE; symbol name is NUL-terminated ASCII.
        let s_page = unsafe { GetProcAddress(module, c"StartPage".as_ptr().cast()) };
        // SAFETY: `module` is a valid HMODULE; symbol name is NUL-terminated ASCII.
        let e_page = unsafe { GetProcAddress(module, c"EndPage".as_ptr().cast()) };
        // SAFETY: `module` is a valid HMODULE; symbol name is NUL-terminated ASCII.
        let e_doc = unsafe { GetProcAddress(module, c"EndDoc".as_ptr().cast()) };
        // SAFETY: `module` is a valid HMODULE; symbol name is NUL-terminated ASCII.
        let a_doc = unsafe { GetProcAddress(module, c"AbortDoc".as_ptr().cast()) };
        match (s_doc, s_page, e_page, e_doc, a_doc) {
            (Some(s_doc), Some(s_page), Some(e_page), Some(e_doc), Some(a_doc)) => {
                // SAFETY: function pointers from `gdi32.dll` match the documented Win32
                // GDI printing signatures; module stays loaded for the process lifetime.
                let api = unsafe {
                    GdiPrintApi {
                        start_doc_w: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            StartDocWFn,
                        >(s_doc),
                        start_page: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            PageOpFn,
                        >(s_page),
                        end_page: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            PageOpFn,
                        >(e_page),
                        end_doc: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            PageOpFn,
                        >(e_doc),
                        abort_doc: std::mem::transmute::<
                            unsafe extern "system" fn() -> isize,
                            PageOpFn,
                        >(a_doc),
                    }
                };
                Some(api)
            }
            _ => {
                // SAFETY: `module` was loaded above and no pointers are retained.
                unsafe { FreeLibrary(module) };
                None
            }
        }
    })
    .as_ref()
}

fn print_via_shell_verb(bytes: &[u8], ext: &str, options: &PrintOptions) -> PrintResult {
    let spool_dir = ensure_spool_dir(&std::env::temp_dir()).map_err(|e| {
        PrintError::Failed(format!("failed to prepare temporary print spool directory: {e}"))
    })?;
    sweep_stale_spool_files(&spool_dir, rune_core::time::system_now(), SPOOL_MAX_AGE);

    let stem = sanitize_temp_stem(options.job_name_str());
    let path = write_unique_spool_file_in(&spool_dir, &stem, ext, bytes)
        .map_err(|e| PrintError::Failed(format!("failed to write temporary {ext} file: {e}")))?;

    let verb = encode_wide("print");
    let path_str = path.to_string_lossy();
    let file_wide = encode_wide(&path_str);
    // SAFETY: `GetActiveWindow` is safe on any thread.
    let hwnd = unsafe { GetActiveWindow() };

    // SAFETY: `verb` and `file_wide` are NUL-terminated UTF-16 strings alive for the call.
    let result = unsafe {
        ShellExecuteW(hwnd, verb.as_ptr(), file_wide.as_ptr(), null(), null(), SW_HIDE)
    };
    let code = result as usize;
    if code > 32 {
        Ok(PrintOutcome::Submitted)
    } else {
        std::fs::remove_file(&path).ok();
        Err(PrintError::Failed(format!(
            "ShellExecuteW(\"print\") failed for .{ext} document (code {code})"
        )))
    }
}

#[doc(hidden)] pub fn show_native(
    source: PreparedSource<'_>,
    options: &PrintOptions,
) -> PrintResult {
    match source {
        PreparedSource::Pages(pages) => print_raster_pages(&pages, options),
        PreparedSource::Pdf(bytes) => print_via_shell_verb(bytes, "pdf", options),
        PreparedSource::Html(html) => print_via_shell_verb(html.as_bytes(), "html", options),
    }
}
