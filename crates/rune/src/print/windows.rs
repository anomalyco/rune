//! Windows native printing via Win32 `PrintDlgW` (dynamically loaded from `comdlg32.dll`) +
//! GDI `StartDocW` / `StartPage` / `StretchDIBits` / `EndPage` / `EndDoc` for raster
//! pages, and `ShellExecuteW` with the `"print"` verb for raw PDF and HTML documents.
//!
//! Pure DPI scaling, margin math, top-down BGRX conversion, UTF-16 encoding, and filename helpers
//! live outside `#[cfg(target_os = "windows")]` so they run in unit tests on every platform.

use super::PrintMargins;

/// Device capabilities queried from a Win32 printer `HDC` via `GetDeviceCaps`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GdiPageCaps {
    /// Total physical page width in device pixels (`PHYSICALWIDTH`).
    pub physical_w: i32,
    /// Total physical page height in device pixels (`PHYSICALHEIGHT`).
    pub physical_h: i32,
    /// Left unprintable hardware offset in device pixels (`PHYSICALOFFSETX`).
    pub offset_x: i32,
    /// Top unprintable hardware offset in device pixels (`PHYSICALOFFSETY`).
    pub offset_y: i32,
    /// Printable width in device pixels (`HORZRES`).
    pub printable_w: i32,
    /// Printable height in device pixels (`VERTRES`).
    pub printable_h: i32,
    /// Horizontal printer resolution in DPI (`LOGPIXELSX`).
    pub dpi_x: i32,
    /// Vertical printer resolution in DPI (`LOGPIXELSY`).
    pub dpi_y: i32,
}

/// Destination rectangle in Win32 GDI printable-area coordinates (pixels).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct GdiDestRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

/// Computes the centered, aspect-ratio-preserving destination rectangle in printer device pixels
/// for a raster page of `(src_w, src_h)` on a GDI printer with `caps` and requested
/// `margins`.
///
/// Accounts for hardware unprintable margins (`PHYSICALOFFSETX/Y`) and asymmetric horizontal vs
/// vertical printer DPI (`LOGPIXELSX` vs `LOGPIXELSY`).
pub(super) fn compute_gdi_dest_rect(
    caps: GdiPageCaps,
    src_w: u32,
    src_h: u32,
    margins: PrintMargins,
) -> GdiDestRect {
    let printable_w = caps.printable_w.max(1);
    let printable_h = caps.printable_h.max(1);
    let dpi_x = caps.dpi_x.max(1) as f64;
    let dpi_y = caps.dpi_y.max(1) as f64;
    let phys_w = caps.physical_w.max(printable_w + caps.offset_x.max(0));
    let phys_h = caps.physical_h.max(printable_h + caps.offset_y.max(0));
    let off_x = caps.offset_x.max(0);
    let off_y = caps.offset_y.max(0);

    let m_left = (f64::from(margins.left_pt()) * dpi_x / 72.0).round() as i32;
    let m_right = (f64::from(margins.right_pt()) * dpi_x / 72.0).round() as i32;
    let m_top = (f64::from(margins.top_pt()) * dpi_y / 72.0).round() as i32;
    let m_bottom = (f64::from(margins.bottom_pt()) * dpi_y / 72.0).round() as i32;

    let mut x0 = (m_left - off_x).clamp(0, printable_w);
    let mut y0 = (m_top - off_y).clamp(0, printable_h);
    let mut x1 = (phys_w - m_right - off_x).clamp(0, printable_w);
    let mut y1 = (phys_h - m_bottom - off_y).clamp(0, printable_h);

    if x1 <= x0 {
        x0 = 0;
        x1 = printable_w;
    }
    if y1 <= y0 {
        y0 = 0;
        y1 = printable_h;
    }

    let avail_w = (x1 - x0).max(1) as f64;
    let avail_h = (y1 - y0).max(1) as f64;
    let sw = f64::from(src_w.max(1));
    let sh = f64::from(src_h.max(1));

    // Fit in physical inches so asymmetric X/Y printer DPI preserves visual aspect ratio.
    let avail_in_w = avail_w / dpi_x;
    let avail_in_h = avail_h / dpi_y;
    let scale_in_per_px = (avail_in_w / sw).min(avail_in_h / sh);

    let dest_w = ((sw * scale_in_per_px * dpi_x).round() as i32).clamp(1, x1 - x0);
    let dest_h = ((sh * scale_in_per_px * dpi_y).round() as i32).clamp(1, y1 - y0);
    let dest_x = x0 + ((x1 - x0) - dest_w) / 2;
    let dest_y = y0 + ((y1 - y0) - dest_h) / 2;

    GdiDestRect { x: dest_x, y: dest_y, width: dest_w, height: dest_h }
}

/// Composites straight-alpha RGBA8 pixels onto opaque white paper and converts to top-down 32-bit
/// BGRX (`[B, G, R, 0xFF]`) for Win32 `StretchDIBits`.
pub(super) fn rgba_to_top_down_bgrx_on_white(rgba: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rgba.len());
    for px in rgba.as_chunks::<4>().0 {
        let a = px[3];
        let (r, g, b) = if a == 255 {
            (px[0], px[1], px[2])
        } else if a == 0 {
            (255, 255, 255)
        } else {
            let alpha = u16::from(a);
            let inv = 255 - alpha;
            (
                ((u16::from(px[0]) * alpha + 255 * inv + 127) / 255) as u8,
                ((u16::from(px[1]) * alpha + 255 * inv + 127) / 255) as u8,
                ((u16::from(px[2]) * alpha + 255 * inv + 127) / 255) as u8,
            )
        };
        out.extend_from_slice(&[b, g, r, 0xFF]);
    }
    out
}

/// Encodes `text` as a NUL-terminated UTF-16 buffer, stripping interior NULs.
pub(super) fn encode_wide(text: &str) -> Vec<u16> {
    let mut wide: Vec<u16> = text
        .chars()
        .filter(|&c| c != '\0')
        .flat_map(|c| {
            let mut buf = [0u16; 2];
            c.encode_utf16(&mut buf).to_vec()
        })
        .collect();
    wide.push(0);
    wide
}

/// Sanitizes a job name into a safe ASCII filename stem for temporary spool files.
pub(super) fn sanitize_temp_stem(job_name: &str) -> String {
    let stem: String = job_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
        .take(40)
        .collect();
    let trimmed = stem.trim_matches('_');
    if trimmed.is_empty() {
        "document".to_owned()
    } else {
        trimmed.to_owned()
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(super) mod native {
    use std::ffi::c_void;
    use std::ptr::{null, null_mut};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicU64, Ordering};

    use windows_sys::Win32::Foundation::{FreeLibrary, GlobalFree, HGLOBAL, HINSTANCE, HWND, LPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEVMODEW, DIB_RGB_COLORS, DM_COPIES,
        DM_ORIENTATION, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DeleteDC, GetDeviceCaps, HALFTONE,
        HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY,
        PHYSICALWIDTH, RGBQUAD, SRCCOPY, SetStretchBltMode, StretchDIBits, VERTRES,
    };
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;
    use windows_sys::core::{BOOL, PCWSTR};

    use super::{
        GdiPageCaps, compute_gdi_dest_rect, encode_wide, rgba_to_top_down_bgrx_on_white,
        sanitize_temp_stem,
    };
    use crate::print::{
        PageOrientation, PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintPage,
        PrintResult,
    };

    const PD_NOSELECTION: u32 = 0x0000_0004;
    const PD_NOPAGENUMS: u32 = 0x0000_0008;
    const PD_RETURNDC: u32 = 0x0000_0100;
    const PD_RETURNDEFAULT: u32 = 0x0000_0400;
    const PD_USEDEVMODECOPIESANDCOLLATE: u32 = 0x0004_0000;

    /// Win32 `PRINTDLGW` structure (`commdlg.h`: 1-byte packed on 32-bit, natural alignment
    /// on 64-bit).
    #[cfg_attr(target_pointer_width = "32", repr(C, packed(1)))]
    #[cfg_attr(target_pointer_width = "64", repr(C))]
    pub(crate) struct PrintDlgWStruct {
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
    pub(crate) struct DocInfoW {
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

    struct GlobalGuard(HGLOBAL);
    impl Drop for GlobalGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: handle was allocated by Win32 `PrintDlgW` and is not locked.
                unsafe {
                    GlobalFree(self.0);
                }
            }
        }
    }

    struct DcGuard(HDC);
    impl Drop for DcGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `HDC` was returned by `PrintDlgW` with `PD_RETURNDC`.
                unsafe {
                    DeleteDC(self.0);
                }
            }
        }
    }

    fn apply_devmode_options(h_dev_mode: HGLOBAL, options: &PrintOptions) {
        if h_dev_mode.is_null() {
            return;
        }
        // SAFETY: `h_dev_mode` is a valid `HGLOBAL` returned by `PrintDlgW` holding a
        // `DEVMODEW`; we unlock it before returning.
        unsafe {
            let ptr = GlobalLock(h_dev_mode).cast::<DEVMODEW>();
            if !ptr.is_null() {
                let dm = &mut *ptr;
                dm.dmFields |= DM_ORIENTATION | DM_COPIES;
                dm.Anonymous1.Anonymous1.dmOrientation = match options.page_orientation() {
                    PageOrientation::Portrait => DMORIENT_PORTRAIT as i16,
                    PageOrientation::Landscape => DMORIENT_LANDSCAPE as i16,
                };
                dm.Anonymous1.Anonymous1.dmCopies = options.copy_count().min(i16::MAX as u32) as i16;
                GlobalUnlock(h_dev_mode);
            }
        }
    }

    fn print_raster_pages(pages: &[PrintPage], options: &PrintOptions) -> PrintResult {
        let Some(comdlg) = resolve_comdlg() else {
            return Err(PrintError::Failed("comdlg32.dll PrintDlgW is unavailable".into()));
        };
        let Some(gdi) = resolve_gdi_print() else {
            return Err(PrintError::Failed("gdi32.dll print entry points are unavailable".into()));
        };

        // SAFETY: `GetActiveWindow` is safe on any thread and returns null when no window is
        // active on the calling thread.
        let hwnd = unsafe { GetActiveWindow() };
        let page_count_u16 = pages.len().clamp(1, u16::MAX as usize) as u16;
        let copies_u16 = options.copy_count().min(u16::MAX as u32) as u16;

        let mut pd = PrintDlgWStruct {
            hwnd_owner: hwnd,
            n_from_page: 1,
            n_to_page: page_count_u16,
            n_min_page: 1,
            n_max_page: page_count_u16,
            n_copies: copies_u16,
            ..Default::default()
        };

        // Prime default printer DEVMODE so orientation & copies pre-populate the print dialog.
        pd.flags = PD_RETURNDEFAULT;
        // SAFETY: `pd` is properly initialized with `l_struct_size`.
        let got_default = unsafe { (comdlg.print_dlg_w)(&mut pd) } != 0;
        if got_default {
            apply_devmode_options(pd.h_dev_mode, options);
        }

        if options.shows_dialog() {
            pd.flags = PD_RETURNDC
                | PD_USEDEVMODECOPIESANDCOLLATE
                | PD_NOSELECTION
                | PD_NOPAGENUMS;
        } else {
            pd.flags = PD_RETURNDEFAULT | PD_RETURNDC | PD_USEDEVMODECOPIESANDCOLLATE;
        }

        // SAFETY: `pd` has valid `l_struct_size` and Win32-owned handles.
        let ok = unsafe { (comdlg.print_dlg_w)(&mut pd) } != 0;
        let _dev_mode = GlobalGuard(pd.h_dev_mode);
        let _dev_names = GlobalGuard(pd.h_dev_names);
        let hdc = DcGuard(pd.h_dc);

        if !ok {
            // SAFETY: `CommDlgExtendedError` takes no arguments and reads thread-local state.
            let err = unsafe { (comdlg.comm_dlg_extended_error)() };
            if err == 0 {
                return Ok(PrintOutcome::Cancelled);
            }
            return Err(PrintError::Failed(format!("PrintDlgW failed with error 0x{err:04X}")));
        }

        if hdc.0.is_null() {
            return Err(PrintError::Failed("PrintDlgW returned a null printer DC".into()));
        }

        // SAFETY: `hdc.0` is a valid printer `HDC` returned by `PrintDlgW`.
        let caps = unsafe {
            GdiPageCaps {
                physical_w: GetDeviceCaps(hdc.0, PHYSICALWIDTH as i32),
                physical_h: GetDeviceCaps(hdc.0, PHYSICALHEIGHT as i32),
                offset_x: GetDeviceCaps(hdc.0, PHYSICALOFFSETX as i32),
                offset_y: GetDeviceCaps(hdc.0, PHYSICALOFFSETY as i32),
                printable_w: GetDeviceCaps(hdc.0, HORZRES as i32),
                printable_h: GetDeviceCaps(hdc.0, VERTRES as i32),
                dpi_x: GetDeviceCaps(hdc.0, LOGPIXELSX as i32),
                dpi_y: GetDeviceCaps(hdc.0, LOGPIXELSY as i32),
            }
        };

        let doc_name = encode_wide(options.job_name_str());
        let doc_info = DocInfoW {
            cb_size: std::mem::size_of::<DocInfoW>() as i32,
            lpsz_doc_name: doc_name.as_ptr(),
            lpsz_output: null(),
            lpsz_datatype: null(),
            fw_type: 0,
        };

        // SAFETY: `hdc.0` is a valid printer DC and `doc_name` outlives `StartDocW`.
        let job_id = unsafe { (gdi.start_doc_w)(hdc.0, &doc_info) };
        if job_id <= 0 {
            return Err(PrintError::Failed(format!("StartDocW failed (code {job_id})")));
        }

        // SAFETY: `hdc.0` is a valid printer DC.
        unsafe {
            SetStretchBltMode(hdc.0, HALFTONE as i32);
        }

        for (index, page) in pages.iter().enumerate() {
            // SAFETY: `hdc.0` has an active print document from `StartDocW`.
            if unsafe { (gdi.start_page)(hdc.0) } <= 0 {
                // SAFETY: aborting active print document on error.
                unsafe {
                    (gdi.abort_doc)(hdc.0);
                }
                return Err(PrintError::Failed(format!(
                    "StartPage failed on page {}",
                    index + 1
                )));
            }

            let dest = compute_gdi_dest_rect(caps, page.width(), page.height(), options.page_margins());
            let bgrx = rgba_to_top_down_bgrx_on_white(page.rgba());
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: page.width() as i32,
                    biHeight: -(page.height() as i32), // top-down DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB,
                    biSizeImage: bgrx.len() as u32,
                    biXPelsPerMeter: 0,
                    biYPelsPerMeter: 0,
                    biClrUsed: 0,
                    biClrImportant: 0,
                },
                bmiColors: [RGBQUAD { rgbBlue: 0, rgbGreen: 0, rgbRed: 0, rgbReserved: 0 }],
            };

            // SAFETY: `bgrx` holds `width * height * 4` bytes matching `bmi`; `hdc.0` has an
            // active page from `StartPage`.
            let lines = unsafe {
                StretchDIBits(
                    hdc.0,
                    dest.x,
                    dest.y,
                    dest.width,
                    dest.height,
                    0,
                    0,
                    page.width() as i32,
                    page.height() as i32,
                    bgrx.as_ptr().cast(),
                    &bmi,
                    DIB_RGB_COLORS,
                    SRCCOPY,
                )
            };

            if lines == 0 {
                // SAFETY: aborting active print document on `StretchDIBits` failure.
                unsafe {
                    (gdi.abort_doc)(hdc.0);
                }
                return Err(PrintError::Failed(format!(
                    "StretchDIBits failed on page {}",
                    index + 1
                )));
            }

            // SAFETY: `hdc.0` has an active page from `StartPage`.
            if unsafe { (gdi.end_page)(hdc.0) } <= 0 {
                // SAFETY: aborting active print document on `EndPage` failure.
                unsafe {
                    (gdi.abort_doc)(hdc.0);
                }
                return Err(PrintError::Failed(format!(
                    "EndPage failed on page {}",
                    index + 1
                )));
            }
        }

        // SAFETY: all pages finished; finalize the spooler document.
        if unsafe { (gdi.end_doc)(hdc.0) } <= 0 {
            return Err(PrintError::Failed("EndDoc failed".into()));
        }

        Ok(PrintOutcome::Submitted)
    }

    fn print_via_shell_verb(bytes: &[u8], ext: &str, options: &PrintOptions) -> PrintResult {
        static SEQ: AtomicU64 = AtomicU64::new(1);
        let pid = std::process::id();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let stem = sanitize_temp_stem(options.job_name_str());
        let path = std::env::temp_dir().join(format!("rune-print-{pid}-{seq}-{stem}.{ext}"));

        std::fs::write(&path, bytes)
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

    pub(in super::super) fn show_native(
        source: PreparedSource<'_>,
        options: &PrintOptions,
    ) -> PrintResult {
        match source {
            PreparedSource::Pages(pages) => print_raster_pages(&pages, options),
            PreparedSource::Pdf(bytes) => print_via_shell_verb(bytes, "pdf", options),
            PreparedSource::Html(html) => print_via_shell_verb(html.as_bytes(), "html", options),
        }
    }
}

#[cfg(target_os = "windows")]
pub(super) mod live {
    use super::native;
    use crate::print::{PreparedSource, PrintOptions, PrintResult};

    pub(in super::super) fn is_supported() -> bool {
        true
    }

    pub(in super::super) fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        native::show_native(source, options)
    }
}
