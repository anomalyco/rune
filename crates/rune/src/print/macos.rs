//! macOS native printing via AppKit `NSPrintInfo` + `NSPrintOperation` and lazily loaded
//! `PDFKit` (`PDFDocument`).
//!
//! Pure configuration and response-mapping helpers live outside `#[cfg(target_os = "macos")]`
//! so they compile and run in unit tests on every platform.

use super::{PageOrientation, PrintOptions, PrintOutcome};

/// `NSPaperOrientationPortrait` (`0` in AppKit's `NSPrintInfo.h`).
pub(super) const NS_PAPER_ORIENTATION_PORTRAIT: isize = 0;
/// `NSPaperOrientationLandscape` (`1` in AppKit's `NSPrintInfo.h`).
pub(super) const NS_PAPER_ORIENTATION_LANDSCAPE: isize = 1;

/// `kPDFPrintPageScaleToFit` (`1` in PDFKit's `PDFDocument.h`).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub(super) const PDF_PRINT_SCALE_TO_FIT: isize = 1;

/// Platform-neutral specification of an AppKit `NSPrintInfo` + `NSPrintOperation` run.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct MacPrintPlan {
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
    pub(super) fn from_options(options: &PrintOptions) -> Self {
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
pub(super) fn map_run_operation_result(did_run: bool) -> PrintOutcome {
    if did_run { PrintOutcome::Submitted } else { PrintOutcome::Cancelled }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub(super) mod live {
    use std::ffi::CStr;
    use std::sync::OnceLock;

    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{AnyThread, MainThreadMarker, msg_send};
    use objc2_app_kit::{
        NSApplication, NSAttributedStringAppKitDocumentFormats, NSBitmapImageRep,
        NSCalibratedRGBColorSpace, NSImage, NSImageScaling, NSImageView, NSPaperOrientation,
        NSPrintCopies, NSPrintInfo, NSPrintOperation, NSTextView,
    };
    use objc2_foundation::{
        NSAttributedString, NSCopying, NSData, NSNumber, NSPoint, NSRect, NSSize, NSString,
    };

    use super::{MacPrintPlan, PDF_PRINT_SCALE_TO_FIT, map_run_operation_result};
    use crate::print::{
        PreparedSource, PrintError, PrintOptions, PrintOutcome, PrintPage, PrintResult, pdf,
    };

    const PDFKIT_PATH: &CStr = c"/System/Library/Frameworks/PDFKit.framework/PDFKit";

    struct PdfKit {
        pdf_document_cls: &'static AnyClass,
    }

    // SAFETY: Objective-C `AnyClass` pointers are immutable and live for the process lifetime.
    unsafe impl Send for PdfKit {}
    // SAFETY: Objective-C `AnyClass` pointers are immutable and live for the process lifetime.
    unsafe impl Sync for PdfKit {}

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
            let pdf_document_cls = AnyClass::get(c"PDFDocument")?;
            Some(PdfKit { pdf_document_cls })
        })
        .as_ref()
    }

    pub(in super::super) fn is_supported() -> bool {
        MainThreadMarker::new().is_some()
    }

    fn build_print_info(plan: &MacPrintPlan) -> Retained<NSPrintInfo> {
        let info = NSPrintInfo::sharedPrintInfo().copy();
        info.setPaperSize(NSSize::new(plan.paper_size_pt.0, plan.paper_size_pt.1));
        info.setOrientation(NSPaperOrientation(plan.orientation_raw));
        info.setTopMargin(plan.margins_pt[0]);
        info.setRightMargin(plan.margins_pt[1]);
        info.setBottomMargin(plan.margins_pt[2]);
        info.setLeftMargin(plan.margins_pt[3]);
        info.setHorizontallyCentered(true);
        info.setVerticallyCentered(true);

        let copies = NSNumber::new_usize(plan.copies as usize);
        let copies_obj: &AnyObject = &copies;
        // SAFETY: `NSPrintInfo.dictionary` maps `NSPrintInfoAttributeKey` (`NSString`) keys to
        // `AnyObject` values; `NSPrintCopies` is an immutable AppKit constant.
        let (dict, key) = unsafe { (info.dictionary(), NSPrintCopies) };
        dict.insert(key, copies_obj);
        info
    }

    /// Configures and executes an `NSPrintOperation` on the main thread.
    fn run_operation(op: &NSPrintOperation, plan: &MacPrintPlan) -> PrintResult {
        let title = NSString::from_str(&plan.job_title);
        op.setJobTitle(Some(&title));
        op.setShowsPrintPanel(plan.shows_panel);
        op.setShowsProgressPanel(plan.shows_panel);
        Ok(map_run_operation_result(op.runOperation()))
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
        // a +1 retained document managed by `Retained`, and `printOperationForPrintInfo:...`
        // returns an autoreleased `NSPrintOperation` (retained here) or `nil`.
        let (doc, op): (Retained<AnyObject>, Option<Retained<NSPrintOperation>>) = unsafe {
            let alloc: Allocated<AnyObject> = msg_send![kit.pdf_document_cls, alloc];
            let doc: Option<Retained<AnyObject>> = msg_send![alloc, initWithData: &*data];
            let Some(doc) = doc else {
                return Ok(Err(PrintError::Invalid(
                    "PDFKit could not parse PDF document".into(),
                )));
            };
            let op = msg_send![
                &*doc,
                printOperationForPrintInfo: info,
                scalingMode: PDF_PRINT_SCALE_TO_FIT,
                autoRotate: Bool::YES
            ];
            (doc, op)
        };
        let Some(op) = op else {
            return Ok(Err(PrintError::Failed("NSPrintOperation creation returned nil".into())));
        };
        let result = run_operation(&op, plan);
        drop(doc);
        Ok(result)
    }

    fn print_single_page_image_view(
        mtm: MainThreadMarker,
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

        // SAFETY: `planes` points into `rgba`, which stays alive through the synchronous
        // `run_operation(&op, plan)` call; the outer `autoreleasepool` in `print` drains any
        // remaining autoreleased AppKit references after return without reading pixel data.
        // `NSCalibratedRGBColorSpace` is an immutable AppKit constant.
        let rep = unsafe {
            NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
                NSBitmapImageRep::alloc(),
                planes.as_mut_ptr(),
                w,
                h,
                8,
                4,
                true,
                false,
                NSCalibratedRGBColorSpace,
                bytes_per_row,
                32,
            )
        }
        .ok_or_else(|| PrintError::Failed("NSBitmapImageRep init failed".into()))?;

        let img = NSImage::initWithSize(
            NSImage::alloc(),
            NSSize::new(f64::from(page.width()), f64::from(page.height())),
        );
        img.addRepresentation(&rep);

        let view = NSImageView::initWithFrame(mtm.alloc(), frame);
        view.setImage(Some(&img));
        view.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);

        let op = NSPrintOperation::printOperationWithView_printInfo(&view, info);
        run_operation(&op, plan)
    }

    fn print_html(
        mtm: MainThreadMarker,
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

        // SAFETY: called on the main thread inside `autoreleasepool`; `documentAttributes` is
        // `None`, so no untyped attribute dictionary is written back.
        let attr = unsafe {
            NSAttributedString::initWithHTML_documentAttributes(
                NSAttributedString::alloc(),
                &data,
                None,
            )
        }
        .ok_or_else(|| PrintError::Failed("AppKit could not parse HTML for printing".into()))?;

        let tv = NSTextView::initWithFrame(mtm.alloc(), frame);
        // SAFETY: `tv` is a freshly created, live `NSTextView` whose `NSTextStorage` stays
        // alive for this call and is retained on return.
        if let Some(storage) = unsafe { tv.textStorage() } {
            storage.setAttributedString(&attr);
        }
        tv.sizeToFit();

        let op = NSPrintOperation::printOperationWithView_printInfo(&tv, info);
        run_operation(&op, plan)
    }

    pub(in super::super) fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        let Some(mtm) = MainThreadMarker::new() else {
            return Ok(PrintOutcome::Unsupported);
        };

        autoreleasepool(|_| {
            // Ensure AppKit's shared application exists even if printing before a window opens.
            let _app = NSApplication::sharedApplication(mtm);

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
                                print_single_page_image_view(mtm, first, &info, &plan, options)
                            } else {
                                Ok(PrintOutcome::Unsupported)
                            }
                        }
                    }
                }
                PreparedSource::Html(html) => print_html(mtm, html, &info, &plan, options),
            }
        })
    }
}
