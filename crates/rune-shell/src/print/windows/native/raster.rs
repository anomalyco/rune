//! Prints raster pages through a printer device context.

use std::ptr::null;

use rune_win32::Win32::Foundation::{GlobalFree, HGLOBAL};
use rune_win32::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, DEVMODEW, DIB_RGB_COLORS, DM_COPIES,
    DM_ORIENTATION, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DeleteDC, GetDeviceCaps, HALFTONE,
    HDC, HORZRES, LOGPIXELSX, LOGPIXELSY, PHYSICALHEIGHT, PHYSICALOFFSETX, PHYSICALOFFSETY,
    PHYSICALWIDTH, RGBQUAD, SRCCOPY, SetStretchBltMode, StretchDIBits, VERTRES,
};
use rune_win32::Win32::System::Memory::{GlobalLock, GlobalUnlock};
use rune_win32::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;

use super::super::{
    GdiPageCaps, compute_gdi_dest_rect, encode_wide, rgba_to_top_down_bgrx_on_white_into,
};
use super::{DocInfoW, PrintDlgWStruct, resolve_comdlg, resolve_gdi_print};
use crate::print::{PageOrientation, PrintError, PrintOptions, PrintOutcome, PrintPage, PrintResult};

const PD_NOSELECTION: u32 = 0x0000_0004;
const PD_NOPAGENUMS: u32 = 0x0000_0008;
const PD_RETURNDC: u32 = 0x0000_0100;
const PD_RETURNDEFAULT: u32 = 0x0000_0400;
const PD_USEDEVMODECOPIESANDCOLLATE: u32 = 0x0004_0000;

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

#[doc(hidden)] pub fn print_raster_pages(pages: &[PrintPage], options: &PrintOptions) -> PrintResult {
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

    // Reused across pages and dropped when the job finishes or aborts (zero retained RSS).
    let mut bgrx = Vec::new();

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
        rgba_to_top_down_bgrx_on_white_into(page.rgba(), &mut bgrx);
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

        // SAFETY: `bgrx` was just filled with `width * height * 4` bytes matching `bmi`, stays
        // unmodified across the synchronous `StretchDIBits` call, and `hdc.0` has an active page
        // from `StartPage`.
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
