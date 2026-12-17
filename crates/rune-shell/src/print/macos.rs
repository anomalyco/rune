//! macOS native printing via AppKit `NSPrintInfo` + `NSPrintOperation` and lazily loaded
//! `PDFKit` (`PDFDocument`).
//!
//! Pure configuration and response-mapping helpers live outside `#[cfg(target_os = "macos")]`
//! so they compile and run in unit tests on every platform.

use super::{PageOrientation, PrintOptions, PrintOutcome};

/// `NSPaperOrientationPortrait` (`0` in AppKit's `NSPrintInfo.h`).
#[doc(hidden)] pub const NS_PAPER_ORIENTATION_PORTRAIT: isize = 0;
/// `NSPaperOrientationLandscape` (`1` in AppKit's `NSPrintInfo.h`).
#[doc(hidden)] pub const NS_PAPER_ORIENTATION_LANDSCAPE: isize = 1;

/// `kPDFPrintPageScaleToFit` (`1` in PDFKit's `PDFDocument.h`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[doc(hidden)] pub const PDF_PRINT_SCALE_TO_FIT: isize = 1;

/// Platform-neutral specification of an AppKit `NSPrintInfo` + `NSPrintOperation` run.
#[derive(Clone, Debug, PartialEq)]
#[doc(hidden)] pub struct MacPrintPlan {
    /// Portrait sheet dimensions `(short_pt, long_pt)` passed to `setPaperSize:` before
    /// `setOrientation:`.
    pub paper_size_pt: (f64, f64),
    /// Raw `NSPaperOrientation` value (0 = Portrait, 1 = Landscape).
    pub orientation_raw: isize,
    /// Margins `[top, right, bottom, left]` in PostScript points.
    pub margins_pt: [f64; 4],
    /// Copy count placed in `NSPrintInfo.dictionary[@"NSPrintCopies"]`.
    pub copies: u32,
    /// Job title passed to `NSPrintOperation::setJobTitle:`.
    pub job_title: String,
    /// Passed to `setShowsPrintPanel:` and `setShowsProgressPanel:`.
    pub shows_panel: bool,
}

impl MacPrintPlan {
    #[doc(hidden)] pub fn from_options(options: &PrintOptions) -> Self {
        let (short, long) = options.page_paper_size().portrait_points();
        let (eff_w, eff_h) = options.effective_page_points();
        let m = options.page_margins().clamped(eff_w, eff_h);
        let orientation_raw = match options.page_orientation() {
            PageOrientation::Portrait => NS_PAPER_ORIENTATION_PORTRAIT,
            PageOrientation::Landscape => NS_PAPER_ORIENTATION_LANDSCAPE,
        };
        Self {
            paper_size_pt: (f64::from(short), f64::from(long)),
            orientation_raw,
            margins_pt: [
                f64::from(m.top_pt()),
                f64::from(m.right_pt()),
                f64::from(m.bottom_pt()),
                f64::from(m.left_pt()),
            ],
            copies: options.copy_count(),
            job_title: options.job_name_str().to_owned(),
            shows_panel: options.shows_dialog(),
        }
    }
}

/// Maps the boolean returned by `-[NSPrintOperation runOperation]` to a [`PrintOutcome`].
#[doc(hidden)] pub fn map_run_operation_result(did_run: bool) -> PrintOutcome {
    if did_run { PrintOutcome::Submitted } else { PrintOutcome::Cancelled }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[doc(hidden)] pub mod live {
    use std::ffi::CStr;
    use std::sync::OnceLock;

    use rune_objc::app_kit::{
        NSApplication, NSBitmapImageRep, NSCalibratedRGBColorSpace, NSImage, NSImageScaling,
        NSImageView, NSPaperOrientation, NSPrintCopies, NSPrintInfo, NSPrintOperation, NSTextView,
    };
    use rune_objc::foundation::{NSAttributedString, NSData, NSNumber, NSThread};
    use rune_objc::{
        AnyObject, Class, NSPoint, NSRect, NSSize, NSString, Retained, YES, autoreleasepool,
        lookup_class, msg_send,
    };

    use super::{MacPrintPlan, PDF_PRINT_SCALE_TO_FIT, map_run_operation_result};
    use crate::print::{
        PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintPage, PrintResult, pdf,
    };

    const PDFKIT_PATH: &CStr = c"/System/Library/Frameworks/PDFKit.framework/PDFKit";

    struct PdfKit {
        pdf_document_cls: &'static Class,
    }

    fn load_pdfkit() -> Option<&'static PdfKit> {
        static KIT: OnceLock<Option<PdfKit>> = OnceLock::new();
        KIT.get_or_init(|| {
            // SAFETY: loading Apple's system PDFKit framework once; intentionally never
            // `dlclose`d because Objective-C classes remain registered for the process lifetime.
            let handle = unsafe {
                libc::dlopen(PDFKIT_PATH.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL)
            };
            if handle.is_null() {
                return None;
            }
            let pdf_document_cls = lookup_class(c"PDFDocument")?;
            Some(PdfKit { pdf_document_cls })
        })
        .as_ref()
    }

    #[doc(hidden)] pub fn is_supported() -> bool {
        NSThread::is_main_thread()
    }

    fn build_print_info(plan: &MacPrintPlan) -> Retained<NSPrintInfo> {
        let info = NSPrintInfo::shared_print_info().copy_info();
        info.set_paper_size(NSSize::new(plan.paper_size_pt.0, plan.paper_size_pt.1));
        info.set_orientation(NSPaperOrientation(plan.orientation_raw));
        info.set_top_margin(plan.margins_pt[0]);
        info.set_right_margin(plan.margins_pt[1]);
        info.set_bottom_margin(plan.margins_pt[2]);
        info.set_left_margin(plan.margins_pt[3]);
        info.set_horizontally_centered(true);
        info.set_vertically_centered(true);

        let copies = NSNumber::new_usize(plan.copies as usize);
        let dict = info.dictionary();
        // SAFETY: `NSPrintInfo.dictionary` maps `NSPrintInfoAttributeKey` (`NSString`) keys to
        // Objective-C values; `NSPrintCopies` is an immutable AppKit `NSString *` constant.
        unsafe { dict.set_object_for_key(copies.as_any_object(), NSPrintCopies) };
        info
    }

    /// Configures and executes an `NSPrintOperation` on the main thread.
    fn run_operation(op: &NSPrintOperation, plan: &MacPrintPlan) -> PrintResult {
        let title = NSString::from_str(&plan.job_title);
        op.set_job_title(Some(&title));
        op.set_shows_print_panel(plan.shows_panel);
        op.set_shows_progress_panel(plan.shows_panel);
        Ok(map_run_operation_result(op.run_operation()))
    }

    fn print_pdf_with_pdfkit(
        pdf_bytes: &[u8],
        info: &NSPrintInfo,
        plan: &MacPrintPlan,
    ) -> Result<PrintResult, ()> {
        let Some(kit) = load_pdfkit() else {
            return Err(());
        };
        let data = NSData::with_bytes(pdf_bytes);
        // SAFETY: `PDFDocument` is loaded from system PDFKit; `alloc`/`initWithData:` returns
        // a `+1` retained document (or nil, releasing the allocation), and
        // `printOperationForPrintInfo:scalingMode:autoRotate:` returns a `+0` autoreleased
        // `NSPrintOperation` or nil.
        let (doc, op): (Retained<AnyObject>, Option<Retained<NSPrintOperation>>) = unsafe {
            let alloc: *mut AnyObject = msg_send![kit.pdf_document_cls, alloc];
            let doc_raw: *mut AnyObject = msg_send![alloc, initWithData: data.as_ptr()];
            let Some(doc) = Retained::from_retained(doc_raw) else {
                return Ok(Err(PrintError::Invalid(
                    "PDFKit could not parse PDF document".into(),
                )));
            };
            let op_raw: *mut NSPrintOperation = msg_send![
                doc.as_ptr(),
                printOperationForPrintInfo: info.as_ptr(),
                scalingMode: PDF_PRINT_SCALE_TO_FIT,
                autoRotate: YES
            ];
            (doc, Retained::retain_raw(op_raw))
        };
        let Some(op) = op else {
            return Ok(Err(PrintError::Failed("NSPrintOperation creation returned nil".into())));
        };
        let result = run_operation(&op, plan);
        drop(doc);
        Ok(result)
    }

    fn print_single_page_image_view(
        page: &PrintPage,
        info: &NSPrintInfo,
        plan: &MacPrintPlan,
        options: &PrintOptions,
    ) -> PrintResult {
        let mut rgba = page.rgba().to_vec();
        let w = page.width() as isize;
        let h = page.height() as isize;
        let bytes_per_row = (page.width() as isize) * 4;
        let mut planes: [*mut u8; 1] = [rgba.as_mut_ptr()];

        let (_, _, avail_w, avail_h) = options.printable_rect_points();
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(avail_w), f64::from(avail_h)),
        );

        // SAFETY: `NSCalibratedRGBColorSpace` is a live immutable AppKit `NSString *` constant.
        let color_space = unsafe { NSString::retain_ptr(NSCalibratedRGBColorSpace) }
            .ok_or_else(|| PrintError::Failed("NSCalibratedRGBColorSpace unavailable".into()))?;
        // SAFETY: `planes` points into `rgba`, which stays alive through the synchronous
        // `run_operation(&op, plan)` call; the outer `autoreleasepool` in `print` drains any
        // remaining autoreleased AppKit references after return without reading pixel data.
        let rep = unsafe {
            NSBitmapImageRep::with_bitmap_data_planes(
                planes.as_mut_ptr(),
                w,
                h,
                8,
                4,
                true,
                false,
                &color_space,
                bytes_per_row,
                32,
            )
        }
        .ok_or_else(|| PrintError::Failed("NSBitmapImageRep init failed".into()))?;

        let img = NSImage::with_size(NSSize::new(
            f64::from(page.width()),
            f64::from(page.height()),
        ));
        img.add_representation(&rep);

        // SAFETY: `print` verified execution on the macOS main thread.
        let view = unsafe { NSImageView::with_frame(frame) };
        view.set_image(Some(&img));
        view.set_image_scaling(NSImageScaling::ScaleProportionallyUpOrDown);

        // SAFETY: `print` verified execution on the macOS main thread.
        let op = unsafe { NSPrintOperation::with_view_print_info(&view, info) };
        run_operation(&op, plan)
    }

    fn print_html(
        html: &str,
        info: &NSPrintInfo,
        plan: &MacPrintPlan,
        options: &PrintOptions,
    ) -> PrintResult {
        let data = NSData::with_bytes(html.as_bytes());
        let (_, _, avail_w, avail_h) = options.printable_rect_points();
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(avail_w), f64::from(avail_h)),
        );

        // SAFETY: `print` verified execution on the macOS main thread inside `autoreleasepool`.
        let attr = unsafe { NSAttributedString::with_html(&data) }
            .ok_or_else(|| PrintError::Failed("AppKit could not parse HTML for printing".into()))?;

        // SAFETY: `print` verified execution on the macOS main thread.
        let tv = unsafe { NSTextView::with_frame(frame) };
        if let Some(storage) = tv.text_storage() {
            storage.set_attributed_string(&attr);
        }
        tv.size_to_fit();

        // SAFETY: `print` verified execution on the macOS main thread.
        let op = unsafe { NSPrintOperation::with_view_print_info(&tv, info) };
        run_operation(&op, plan)
    }

    #[doc(hidden)] pub fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        if !NSThread::is_main_thread() {
            return Ok(PrintOutcome::Unsupported);
        }

        autoreleasepool(|| {
            // Ensure AppKit's shared application exists even if printing before a window opens.
            // SAFETY: Verified above that we are running on the macOS main thread.
            let _app = unsafe { NSApplication::shared_application() };

            let plan = MacPrintPlan::from_options(options);
            let info = build_print_info(&plan);

            match source {
                PreparedSource::Pdf(pdf_bytes) => {
                    match print_pdf_with_pdfkit(pdf_bytes, &info, &plan) {
                        Ok(res) => res,
                        Err(()) => Ok(PrintOutcome::Unsupported),
                    }
                }
                PreparedSource::Pages(pages) => {
                    let pdf_bytes = pdf::encode_pages(&pages, options)?;
                    match print_pdf_with_pdfkit(&pdf_bytes, &info, &plan) {
                        Ok(res) => res,
                        Err(()) => {
                            if let Some(first) = pages.first() {
                                print_single_page_image_view(first, &info, &plan, options)
                            } else {
                                Ok(PrintOutcome::Unsupported)
                            }
                        }
                    }
                }
                PreparedSource::Html(html) => print_html(html, &info, &plan, options),
            }
        })
    }
}
