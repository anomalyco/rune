//! macOS CoreGraphics (`CGPDFDocument` / `CGBitmapContext`) PDF page rasterizer.
//!
//! Uses CoreGraphics directly rather than AppKit `PDFDocument`, so opening and rasterizing pages
//! requires no main thread and runs safely on background worker threads.

#![allow(unsafe_code)]

use std::ffi::{c_char, c_void};
use std::ptr::NonNull;
use std::sync::{Arc, Mutex};

use super::{
    PageImage, PageRect, PdfPreviewError, ensure_straight_rgba, fit_page_dimensions, page_transform,
};

/// `kCGPDFCropBox` from `CoreGraphics/CGPDFPage.h`.
const K_CG_PDF_CROP_BOX: i32 = 1;
/// `kCGImageAlphaPremultipliedLast` (`1`) | `kCGBitmapByteOrder32Big` (`4 << 12`) -> `[R, G, B, A]`.
const BITMAP_INFO_RGBA8_PREMUL: u32 = 1 | (4 << 12);
/// `kCGInterpolationHigh` from `CoreGraphics/CGContext.h`.
const K_CG_INTERPOLATION_HIGH: i32 = 3;

#[repr(C)]
#[derive(Clone, Copy)]
struct CGPoint {
    x: f64,
    y: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGSize {
    width: f64,
    height: f64,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGRect {
    origin: CGPoint,
    size: CGSize,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct CGAffineTransform {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    tx: f64,
    ty: f64,
}

type CgDataProviderReleaseCallback = unsafe extern "C" fn(*mut c_void, *const c_void, usize);

// SAFETY: stable Apple macOS CoreGraphics C ABI declarations (`CGColorSpace.h`,
// `CGDataProvider.h`, `CGPDFDocument.h`, `CGPDFPage.h`, `CGBitmapContext.h`, `CGContext.h`).
#[link(name = "CoreGraphics", kind = "framework")]
unsafe extern "C" {
    static kCGColorSpaceSRGB: *const c_void;

    fn CGColorSpaceCreateWithName(name: *const c_void) -> *const c_void;
    fn CGColorSpaceCreateDeviceRGB() -> *const c_void;
    fn CGColorSpaceRelease(space: *const c_void);

    fn CGDataProviderCreateWithData(
        info: *mut c_void,
        data: *const c_void,
        size: usize,
        release_data: Option<CgDataProviderReleaseCallback>,
    ) -> *const c_void;
    fn CGDataProviderRelease(provider: *const c_void);

    fn CGPDFDocumentCreateWithProvider(provider: *const c_void) -> *const c_void;
    fn CGPDFDocumentRelease(document: *const c_void);
    fn CGPDFDocumentIsEncrypted(document: *const c_void) -> bool;
    fn CGPDFDocumentIsUnlocked(document: *const c_void) -> bool;
    fn CGPDFDocumentUnlockWithPassword(document: *const c_void, password: *const c_char) -> bool;
    fn CGPDFDocumentGetNumberOfPages(document: *const c_void) -> usize;
    fn CGPDFDocumentGetPage(document: *const c_void, page_number: usize) -> *const c_void;

    fn CGPDFPageGetBoxRect(page: *const c_void, box_: i32) -> CGRect;
    fn CGPDFPageGetRotationAngle(page: *const c_void) -> i32;

    fn CGBitmapContextCreate(
        data: *mut c_void,
        width: usize,
        height: usize,
        bits_per_component: usize,
        bytes_per_row: usize,
        space: *const c_void,
        bitmap_info: u32,
    ) -> *const c_void;
    fn CGContextRelease(c: *const c_void);
    fn CGContextSetRGBFillColor(c: *const c_void, red: f64, green: f64, blue: f64, alpha: f64);
    fn CGContextFillRect(c: *const c_void, rect: CGRect);
    fn CGContextSaveGState(c: *const c_void);
    fn CGContextRestoreGState(c: *const c_void);
    fn CGContextClipToRect(c: *const c_void, rect: CGRect);
    fn CGContextConcatCTM(c: *const c_void, transform: CGAffineTransform);
    fn CGContextSetInterpolationQuality(c: *const c_void, quality: i32);
    fn CGContextDrawPDFPage(c: *const c_void, page: *const c_void);
}

unsafe extern "C" fn release_arc_bytes(info: *mut c_void, _data: *const c_void, _size: usize) {
    if !info.is_null() {
        // SAFETY: `info` was produced by `Box::into_raw(Box::new(bytes))` in
        // `CgDataProvider::from_arc`, and CoreGraphics invokes this release callback once after
        // the data provider and every retaining `CGPDFDocument` have been released.
        unsafe { drop(Box::from_raw(info.cast::<Arc<[u8]>>())) };
    }
}

/// RAII owner for a `+1` retained `CGDataProviderRef`.
struct CgDataProvider(NonNull<c_void>);

impl CgDataProvider {
    fn from_arc(bytes: Arc<[u8]>) -> Option<Self> {
        let boxed = Box::new(bytes);
        let data_ptr = boxed.as_ptr().cast::<c_void>();
        let data_len = boxed.len();
        let info = Box::into_raw(boxed).cast::<c_void>();
        // SAFETY: `data_ptr..data_ptr + data_len` points into the heap allocation owned by the
        // `Arc<[u8]>` inside `info`, which stays live until `release_arc_bytes` runs.
        let raw = unsafe {
            CGDataProviderCreateWithData(info, data_ptr, data_len, Some(release_arc_bytes))
        };
        match NonNull::new(raw.cast_mut()) {
            Some(ptr) => Some(Self(ptr)),
            None => {
                // CoreGraphics does not invoke `release_data` when creation returns NULL.
                // SAFETY: `info` was just allocated by `Box::into_raw` above and was not retained.
                unsafe { drop(Box::from_raw(info.cast::<Arc<[u8]>>())) };
                None
            }
        }
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgDataProvider {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` owned `CGDataProviderRef` released once here.
        unsafe { CGDataProviderRelease(self.as_ptr()) };
    }
}

/// RAII owner for a `+1` retained `CGPDFDocumentRef`.
struct CgPdfDocument(NonNull<c_void>);

// SAFETY: `CGPDFDocumentRef` is an opaque CoreGraphics handle not bound to the main thread.
// `MacPdfDocument` guards all operations behind a `Mutex`, preventing concurrent access to the
// same document handle while allowing safe transfer and sharing across worker threads.
unsafe impl Send for CgPdfDocument {}

impl CgPdfDocument {
    fn from_provider(provider: &CgDataProvider) -> Option<Self> {
        // SAFETY: `provider` is a live `CGDataProviderRef`; CoreGraphics retains it internally
        // if creation succeeds and returns a `+1` owned `CGPDFDocumentRef` or NULL.
        let raw = unsafe { CGPDFDocumentCreateWithProvider(provider.as_ptr()) };
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgPdfDocument {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` owned `CGPDFDocumentRef` released once here.
        unsafe { CGPDFDocumentRelease(self.as_ptr()) };
    }
}

/// RAII owner for a `+1` retained `CGColorSpaceRef`.
struct CgColorSpace(NonNull<c_void>);

impl CgColorSpace {
    fn srgb() -> Option<Self> {
        // SAFETY: `kCGColorSpaceSRGB` is an immutable process-lifetime CoreGraphics `CFStringRef`
        // constant; `CGColorSpaceCreateWithName` and `CGColorSpaceCreateDeviceRGB` return NULL or
        // a `+1` owned `CGColorSpaceRef`.
        let raw = unsafe {
            let named = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
            if named.is_null() { CGColorSpaceCreateDeviceRGB() } else { named }
        };
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }
}

impl Drop for CgColorSpace {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` owned `CGColorSpaceRef` released once here.
        unsafe { CGColorSpaceRelease(self.as_ptr()) };
    }
}

/// RAII owner for a `+1` retained `CGContextRef` backed by caller-owned RGBA8 memory.
struct CgContext(NonNull<c_void>);

impl CgContext {
    /// Creates an 8-bpc, 32-bpp premultiplied RGBA8 bitmap context backed by `data`.
    ///
    /// # Safety
    /// `data` must point to at least `height * bytes_per_row` writable bytes that stay valid and
    /// unaliased until the returned `CgContext` is dropped.
    unsafe fn bitmap_rgba8(
        data: *mut c_void,
        width: usize,
        height: usize,
        bytes_per_row: usize,
        space: &CgColorSpace,
    ) -> Option<Self> {
        // SAFETY: caller guarantees `data` backs `height * bytes_per_row` writable bytes for the
        // lifetime of the returned context, and `space` is a live `CGColorSpaceRef`.
        let raw = unsafe {
            CGBitmapContextCreate(
                data,
                width,
                height,
                8,
                bytes_per_row,
                space.as_ptr(),
                BITMAP_INFO_RGBA8_PREMUL,
            )
        };
        NonNull::new(raw.cast_mut()).map(Self)
    }

    fn as_ptr(&self) -> *const c_void {
        self.0.as_ptr().cast_const()
    }

    /// Composites `page` onto an opaque white background inside `target_rect` using `crop_rect`
    /// and `transform`.
    ///
    /// # Safety
    /// `page` must be a live non-null `CGPDFPageRef` whose owning `CGPDFDocumentRef` remains alive
    /// for the duration of this call.
    unsafe fn draw_pdf_page(
        &self,
        page: *const c_void,
        target_rect: CGRect,
        crop_rect: CGRect,
        transform: CGAffineTransform,
    ) {
        let ctx = self.as_ptr();
        // SAFETY: `ctx` is a live `CGBitmapContext` and `page` is guaranteed live by the caller.
        unsafe {
            CGContextSetRGBFillColor(ctx, 1.0, 1.0, 1.0, 1.0);
            CGContextFillRect(ctx, target_rect);
            CGContextSaveGState(ctx);
            CGContextClipToRect(ctx, target_rect);
            CGContextConcatCTM(ctx, transform);
            CGContextClipToRect(ctx, crop_rect);
            CGContextSetInterpolationQuality(ctx, K_CG_INTERPOLATION_HIGH);
            CGContextDrawPDFPage(ctx, page);
            CGContextRestoreGState(ctx);
        }
    }
}

impl Drop for CgContext {
    fn drop(&mut self) {
        // SAFETY: `self.0` is a `+1` owned `CGContextRef` released once here.
        unsafe { CGContextRelease(self.as_ptr()) };
    }
}

pub(super) struct MacPdfDocument {
    doc: Mutex<CgPdfDocument>,
    page_count: usize,
}

impl MacPdfDocument {
    pub(super) fn open(bytes: Arc<[u8]>) -> Result<Self, PdfPreviewError> {
        let provider = CgDataProvider::from_arc(bytes).ok_or(PdfPreviewError::RenderFailed)?;
        let doc = CgPdfDocument::from_provider(&provider).ok_or(PdfPreviewError::InvalidPdf)?;
        // `CGPDFDocumentCreateWithProvider` retained `provider`; releasing our temporary handle
        // keeps ownership attached solely to `doc`.
        drop(provider);

        // SAFETY: `doc` is a live `CGPDFDocumentRef`.
        let unlocked = unsafe {
            if CGPDFDocumentIsEncrypted(doc.as_ptr()) && !CGPDFDocumentIsUnlocked(doc.as_ptr()) {
                CGPDFDocumentUnlockWithPassword(doc.as_ptr(), c"".as_ptr())
            } else {
                true
            }
        };
        if !unlocked {
            return Err(PdfPreviewError::InvalidPdf);
        }

        // SAFETY: `doc` is a live, unlocked `CGPDFDocumentRef`.
        let page_count = unsafe { CGPDFDocumentGetNumberOfPages(doc.as_ptr()) };
        if page_count == 0 {
            return Err(PdfPreviewError::InvalidPdf);
        }

        Ok(Self { doc: Mutex::new(doc), page_count })
    }

    pub(super) fn page_count(&self) -> usize {
        self.page_count
    }

    pub(super) fn rasterize(
        &self,
        index: usize,
        max_edge_px: u32,
    ) -> Result<PageImage, PdfPreviewError> {
        let doc = self.doc.lock().unwrap_or_else(|e| e.into_inner());
        let page_number = index.checked_add(1).ok_or(PdfPreviewError::PageOutOfRange)?;
        // SAFETY: `doc` is locked and live; `CGPDFDocumentGetPage` is 1-based and returns a
        // borrowed (`+0`) `CGPDFPageRef` valid while `doc` remains alive and locked.
        let page = unsafe { CGPDFDocumentGetPage(doc.as_ptr(), page_number) };
        if page.is_null() {
            return Err(PdfPreviewError::RenderFailed);
        }

        // SAFETY: `page` is a live non-null `CGPDFPageRef` borrowed from `doc`.
        let (cg_crop, rotation_deg) = unsafe {
            (
                CGPDFPageGetBoxRect(page, K_CG_PDF_CROP_BOX),
                CGPDFPageGetRotationAngle(page),
            )
        };
        let crop = PageRect {
            x: cg_crop.origin.x,
            y: cg_crop.origin.y,
            width: cg_crop.size.width,
            height: cg_crop.size.height,
        };
        let (out_w, out_h, byte_len) = fit_page_dimensions(crop, rotation_deg, max_edge_px)?;
        let transform = page_transform(crop, rotation_deg, out_w, out_h)?;

        let mut rgba = vec![0u8; byte_len];
        let target_rect = CGRect {
            origin: CGPoint { x: 0.0, y: 0.0 },
            size: CGSize { width: f64::from(out_w), height: f64::from(out_h) },
        };
        let cg_transform = CGAffineTransform {
            a: transform.a,
            b: transform.b,
            c: transform.c,
            d: transform.d,
            tx: transform.tx,
            ty: transform.ty,
        };
        {
            let color_space = CgColorSpace::srgb().ok_or(PdfPreviewError::RenderFailed)?;
            let bytes_per_row = (out_w as usize)
                .checked_mul(4)
                .ok_or(PdfPreviewError::TooLarge)?;
            // SAFETY: `rgba` has exact length `out_h * bytes_per_row`, stays exclusively owned
            // and unaccessed while `ctx` lives, and `ctx` drops at the end of this block.
            let ctx = unsafe {
                CgContext::bitmap_rgba8(
                    rgba.as_mut_ptr().cast(),
                    out_w as usize,
                    out_h as usize,
                    bytes_per_row,
                    &color_space,
                )
            }
            .ok_or(PdfPreviewError::RenderFailed)?;
            // SAFETY: `page` is borrowed from `doc`, which stays locked for the entire draw call.
            unsafe { ctx.draw_pdf_page(page, target_rect, cg_crop, cg_transform) };
        }
        drop(doc);

        ensure_straight_rgba(&mut rgba);
        Ok(PageImage { width: out_w, height: out_h, rgba })
    }
}