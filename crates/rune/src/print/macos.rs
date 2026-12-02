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
    use std::ptr::null_mut;
    use std::sync::OnceLock;

    use objc2::rc::{Allocated, Retained, autoreleasepool};
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::{MainThreadMarker, msg_send};
    use objc2_app_kit::NSApplication;
    use objc2_foundation::{NSData, NSNumber, NSPoint, NSRect, NSSize, NSString};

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

    fn build_print_info(plan: &MacPrintPlan) -> Result<Retained<AnyObject>, PrintError> {
        let Some(cls) = AnyClass::get(c"NSPrintInfo") else {
            return Err(PrintError::Failed("AppKit NSPrintInfo class is unavailable".into()));
        };
        // SAFETY: called on the main thread inside an `autoreleasepool`; `sharedPrintInfo`
        // returns an AppKit-owned singleton and `copy` returns a +1 retained mutable copy.
        unsafe {
            let shared: *mut AnyObject = msg_send![cls, sharedPrintInfo];
            if shared.is_null() {
                return Err(PrintError::Failed("NSPrintInfo.sharedPrintInfo returned nil".into()));
            }
            let info: Option<Retained<AnyObject>> = msg_send![shared, copy];
            let Some(info) = info else {
                return Err(PrintError::Failed("NSPrintInfo copy returned nil".into()));
            };
            let _: () = msg_send![
                &*info,
                setPaperSize: NSSize::new(plan.paper_size_pt.0, plan.paper_size_pt.1)
            ];
            let _: () = msg_send![&*info, setOrientation: plan.orientation_raw];
            let _: () = msg_send![&*info, setTopMargin: plan.margins_pt[0]];
            let _: () = msg_send![&*info, setRightMargin: plan.margins_pt[1]];
            let _: () = msg_send![&*info, setBottomMargin: plan.margins_pt[2]];
            let _: () = msg_send![&*info, setLeftMargin: plan.margins_pt[3]];
            let _: () = msg_send![&*info, setHorizontallyCentered: Bool::YES];
            let _: () = msg_send![&*info, setVerticallyCentered: Bool::YES];

            let dict: *mut AnyObject = msg_send![&*info, dictionary];
            if !dict.is_null() {
                let key = NSString::from_str("NSPrintCopies");
                let copies = NSNumber::new_usize(plan.copies as usize);
                let _: () = msg_send![dict, setObject: &*copies, forKey: &*key];
            }
            Ok(info)
        }
    }

    /// Configures and executes an autoreleased `NSPrintOperation` pointer on the main thread.
    ///
    /// SAFETY: `op` must be a non-null `NSPrintOperation` instance valid in the active
    /// autorelease pool on the main thread.
    unsafe fn run_operation(op: *mut AnyObject, plan: &MacPrintPlan) -> PrintResult {
        if op.is_null() {
            return Err(PrintError::Failed("NSPrintOperation creation returned nil".into()));
        }
        let title = NSString::from_str(&plan.job_title);
        // SAFETY: caller guarantees `op` is a valid `NSPrintOperation` on the main thread.
        let ran: Bool = unsafe {
            let _: () = msg_send![op, setJobTitle: &*title];
            let _: () = msg_send![op, setShowsPrintPanel: Bool::new(plan.shows_panel)];
            let _: () = msg_send![op, setShowsProgressPanel: Bool::new(plan.shows_panel)];
            msg_send![op, runOperation]
        };
        Ok(map_run_operation_result(ran.as_bool()))
    }

    fn print_pdf_with_pdfkit(
        pdf_bytes: &[u8],
        info: &AnyObject,
        plan: &MacPrintPlan,
    ) -> Result<PrintResult, ()> {
        let Some(kit) = load_pdfkit() else {
            return Err(());
        };
        let data = NSData::with_bytes(pdf_bytes);
        // SAFETY: `PDFDocument` is loaded from system PDFKit; `alloc`/`initWithData:` returns
        // a +1 retained document managed by `Retained`.
        unsafe {
            let alloc: Allocated<AnyObject> = msg_send![kit.pdf_document_cls, alloc];
            let doc: Option<Retained<AnyObject>> = msg_send![alloc, initWithData: &*data];
            let Some(doc) = doc else {
                return Ok(Err(PrintError::Invalid(
                    "PDFKit could not parse PDF document".into(),
                )));
            };
            let op: *mut AnyObject = msg_send![
                &*doc,
                printOperationForPrintInfo: info,
                scalingMode: PDF_PRINT_SCALE_TO_FIT,
                autoRotate: Bool::YES
            ];
            Ok(run_operation(op, plan))
        }
    }

    fn print_single_page_image_view(
        page: &PrintPage,
        info: &AnyObject,
        plan: &MacPrintPlan,
        options: &PrintOptions,
    ) -> PrintResult {
        let Some(rep_cls) = AnyClass::get(c"NSBitmapImageRep") else {
            return Err(PrintError::Failed("NSBitmapImageRep unavailable".into()));
        };
        let Some(image_cls) = AnyClass::get(c"NSImage") else {
            return Err(PrintError::Failed("NSImage unavailable".into()));
        };
        let Some(view_cls) = AnyClass::get(c"NSImageView") else {
            return Err(PrintError::Failed("NSImageView unavailable".into()));
        };
        let Some(op_cls) = AnyClass::get(c"NSPrintOperation") else {
            return Err(PrintError::Failed("NSPrintOperation unavailable".into()));
        };

        let mut rgba = page.rgba().to_vec();
        let w = page.width() as isize;
        let h = page.height() as isize;
        let bytes_per_row = (page.width() as isize) * 4;
        let mut planes: [*mut u8; 1] = [rgba.as_mut_ptr()];
        let color_space = NSString::from_str("NSCalibratedRGBColorSpace");

        let (_, _, avail_w, avail_h) = options.printable_rect_points();
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(avail_w), f64::from(avail_h)),
        );

        // SAFETY: called on the main thread inside `autoreleasepool`; `rgba` outlives the
        // `NSBitmapImageRep` and `run_operation` call.
        unsafe {
            let rep_alloc: Allocated<AnyObject> = msg_send![rep_cls, alloc];
            let rep: Option<Retained<AnyObject>> = msg_send![
                rep_alloc,
                initWithBitmapDataPlanes: planes.as_mut_ptr(),
                pixelsWide: w,
                pixelsHigh: h,
                bitsPerSample: 8isize,
                samplesPerPixel: 4isize,
                hasAlpha: Bool::YES,
                isPlanar: Bool::NO,
                colorSpaceName: &*color_space,
                bytesPerRow: bytes_per_row,
                bitsPerPixel: 32isize
            ];
            let Some(rep) = rep else {
                return Err(PrintError::Failed("NSBitmapImageRep init failed".into()));
            };

            let img_alloc: Allocated<AnyObject> = msg_send![image_cls, alloc];
            let img: Option<Retained<AnyObject>> =
                msg_send![img_alloc, initWithSize: NSSize::new(f64::from(page.width()), f64::from(page.height()))];
            let Some(img) = img else {
                return Err(PrintError::Failed("NSImage init failed".into()));
            };
            let _: () = msg_send![&*img, addRepresentation: &*rep];

            let view_alloc: Allocated<AnyObject> = msg_send![view_cls, alloc];
            let view: Option<Retained<AnyObject>> = msg_send![view_alloc, initWithFrame: frame];
            let Some(view) = view else {
                return Err(PrintError::Failed("NSImageView init failed".into()));
            };
            let _: () = msg_send![&*view, setImage: &*img];
            // NSImageScaleProportionallyUpOrDown = 3
            let _: () = msg_send![&*view, setImageScaling: 3usize];

            let op: *mut AnyObject = msg_send![
                op_cls,
                printOperationWithView: &*view,
                printInfo: info
            ];
            run_operation(op, plan)
        }
    }

    fn print_html(
        html: &str,
        info: &AnyObject,
        plan: &MacPrintPlan,
        options: &PrintOptions,
    ) -> PrintResult {
        let Some(attr_cls) = AnyClass::get(c"NSAttributedString") else {
            return Err(PrintError::Failed("NSAttributedString unavailable".into()));
        };
        let Some(text_view_cls) = AnyClass::get(c"NSTextView") else {
            return Err(PrintError::Failed("NSTextView unavailable".into()));
        };
        let Some(op_cls) = AnyClass::get(c"NSPrintOperation") else {
            return Err(PrintError::Failed("NSPrintOperation unavailable".into()));
        };

        let data = NSData::with_bytes(html.as_bytes());
        let (_, _, avail_w, avail_h) = options.printable_rect_points();
        let frame = NSRect::new(
            NSPoint::new(0.0, 0.0),
            NSSize::new(f64::from(avail_w), f64::from(avail_h)),
        );

        // SAFETY: called on the main thread inside `autoreleasepool`; AppKit's
        // `initWithHTML:documentAttributes:` parses UTF-8 HTML into an attributed string.
        unsafe {
            let alloc: Allocated<AnyObject> = msg_send![attr_cls, alloc];
            let attr: Option<Retained<AnyObject>> = msg_send![
                alloc,
                initWithHTML: &*data,
                documentAttributes: null_mut::<*mut AnyObject>()
            ];
            let Some(attr) = attr else {
                return Err(PrintError::Failed("AppKit could not parse HTML for printing".into()));
            };
            let tv_alloc: Allocated<AnyObject> = msg_send![text_view_cls, alloc];
            let tv: Option<Retained<AnyObject>> = msg_send![tv_alloc, initWithFrame: frame];
            let Some(tv) = tv else {
                return Err(PrintError::Failed("NSTextView init failed".into()));
            };
            let storage: *mut AnyObject = msg_send![&*tv, textStorage];
            if !storage.is_null() {
                let _: () = msg_send![storage, setAttributedString: &*attr];
            }
            let _: () = msg_send![&*tv, sizeToFit];

            let op: *mut AnyObject = msg_send![
                op_cls,
                printOperationWithView: &*tv,
                printInfo: info
            ];
            run_operation(op, plan)
        }
    }

    pub(in super::super) fn print(source: PreparedSource<'_>, options: &PrintOptions) -> PrintResult {
        let Some(mtm) = MainThreadMarker::new() else {
            return Ok(PrintOutcome::Unsupported);
        };

        autoreleasepool(|_| {
            // Ensure AppKit's shared application exists even if printing before a window opens.
            let _app = NSApplication::sharedApplication(mtm);

            let plan = MacPrintPlan::from_options(options);
            let info = build_print_info(&plan)?;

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
