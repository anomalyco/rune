use super::linux;
use super::macos;
use super::pdf;
use super::web;
use super::windows;
use super::*;

fn solid_page(width: u32, height: u32, rgba: [u8; 4]) -> PrintPage {
    let mut buf = Vec::with_capacity((width * height * 4) as usize);
    for _ in 0..(width * height) {
        buf.extend_from_slice(&rgba);
    }
    PrintPage::from_rgba(width, height, buf).expect("valid solid page")
}

fn pixels_from_rgba(width: u32, height: u32, rgba: Vec<u8>) -> Pixels {
    let px = Pixels::new();
    px.set(width, height, rgba);
    px
}

/// Parses the `startxref` offset and verifies every indirect object entry in the `xref` table
/// points directly at `"<id> 0 obj\n"` in `pdf_bytes`.
fn assert_valid_pdf_xref(pdf_bytes: &[u8], expected_obj_count: usize) {
    assert!(pdf_bytes.starts_with(b"%PDF-1.4\n"), "PDF must start with %PDF-1.4");
    assert!(pdf_bytes.ends_with(b"%%EOF\n"), "PDF must end with %%EOF");

    let marker = b"startxref\n";
    let startxref_pos = pdf_bytes
        .windows(marker.len())
        .rposition(|w| w == marker)
        .expect("startxref marker");
    let after_startxref = std::str::from_utf8(&pdf_bytes[startxref_pos + marker.len()..])
        .expect("trailer after startxref must be ASCII");
    let xref_offset: usize = after_startxref
        .lines()
        .next()
        .expect("xref offset line")
        .trim()
        .parse()
        .expect("numeric xref offset");

    assert!(
        pdf_bytes[xref_offset..].starts_with(b"xref\n"),
        "startxref offset {xref_offset} must point to xref"
    );

    let trailer_marker = b"trailer\n";
    let trailer_pos = pdf_bytes[xref_offset..]
        .windows(trailer_marker.len())
        .position(|w| w == trailer_marker)
        .map(|rel| xref_offset + rel)
        .expect("trailer marker");

    let xref_section = std::str::from_utf8(&pdf_bytes[xref_offset..trailer_pos])
        .expect("xref section must be ASCII");
    let mut lines = xref_section.lines();
    assert_eq!(lines.next(), Some("xref"));
    assert_eq!(lines.next(), Some(format!("0 {}", expected_obj_count + 1).as_str()));
    assert_eq!(lines.next(), Some("0000000000 65535 f"));

    for obj_id in 1..=expected_obj_count {
        let entry = lines.next().expect("xref entry for object");
        assert_eq!(entry.len(), 18, "xref line without CRLF must be 18 chars (20 bytes with CRLF)");
        assert!(entry.ends_with(" 00000 n"));
        let offset: usize = entry[..10].parse().expect("10-digit xref offset");
        let expected_prefix = format!("{obj_id} 0 obj\n");
        assert!(
            pdf_bytes[offset..].starts_with(expected_prefix.as_bytes()),
            "object {obj_id} offset {offset} should start with {expected_prefix:?}"
        );
    }
}

#[test]
fn print_options_defaults_and_clamping() {
    let opts = PrintOptions::new();
    assert_eq!(opts.job_name_str(), DEFAULT_JOB_NAME);
    assert_eq!(opts.page_orientation(), PageOrientation::Portrait);
    assert_eq!(opts.page_paper_size(), PaperSize::Letter);
    assert_eq!(opts.page_margins(), PrintMargins::uniform(DEFAULT_MARGIN_PT));
    assert_eq!(opts.copy_count(), 1);
    assert!(opts.shows_dialog());
    assert_eq!(opts.effective_page_points(), (612.0, 792.0));

    // Job name strips control characters and falls back when blank.
    assert_eq!(PrintOptions::new().job_name("  \n\t\0 ").job_name_str(), DEFAULT_JOB_NAME);
    assert_eq!(
        PrintOptions::new().job_name("Recovery\x00\n Codes").job_name_str(),
        "Recovery Codes"
    );

    // Copies clamp to 1..=MAX_COPIES.
    assert_eq!(PrintOptions::new().copies(0).copy_count(), 1);
    assert_eq!(PrintOptions::new().copies(5).copy_count(), 5);
    assert_eq!(PrintOptions::new().copies(50_000).copy_count(), MAX_COPIES);

    // Paper orientation swaps width/height cleanly.
    let land = PrintOptions::new()
        .paper_size(PaperSize::A4)
        .orientation(PageOrientation::Landscape);
    let (w, h) = land.effective_page_points();
    assert!((w - 841.89).abs() < 0.01);
    assert!((h - 595.28).abs() < 0.01);

    // Custom paper clamps non-finite, tiny, and huge dimensions.
    assert_eq!(
        PaperSize::Custom { width_pt: f32::NAN, height_pt: -10.0 }
            .points(PageOrientation::Portrait),
        (612.0, 792.0)
    );
    assert_eq!(
        PaperSize::Custom { width_pt: 10.0, height_pt: 20_000.0 }
            .points(PageOrientation::Portrait),
        (72.0, 14_400.0)
    );
    assert_eq!(
        PaperSize::Custom { width_pt: 500.0, height_pt: 300.0 }
            .points(PageOrientation::Portrait),
        (300.0, 500.0)
    );
    assert_eq!(
        PaperSize::Custom { width_pt: 500.0, height_pt: 300.0 }
            .points(PageOrientation::Landscape),
        (500.0, 300.0)
    );

    // Margins sanitize negative/NaN and clamp when exceeding page dimensions.
    let m = PrintMargins::new(-5.0, f32::NAN, f32::INFINITY, 20.0);
    assert_eq!(m.top_pt(), 0.0);
    assert_eq!(m.right_pt(), 0.0);
    assert_eq!(m.bottom_pt(), 0.0);
    assert_eq!(m.left_pt(), 20.0);

    let huge = PrintMargins::uniform(500.0);
    let (x, y, pw, ph) = PrintOptions::new().margins(huge).printable_rect_points();
    assert!(pw >= 1.0 && ph >= 1.0);
    assert!((x - 305.5).abs() < 0.05);
    assert!((y - 395.5).abs() < 0.05);
}

#[test]
fn pdf_encoder_single_page_portrait_and_landscape() {
    let page = solid_page(16, 8, [255, 255, 255, 255]);

    let portrait_opts = PrintOptions::new()
        .job_name("Recovery Codes (1)")
        .paper_size(PaperSize::Letter)
        .orientation(PageOrientation::Portrait)
        .margins(PrintMargins::uniform(36.0));
    let pdf_portrait =
        encode_pages_to_pdf(std::slice::from_ref(&page), &portrait_opts).expect("encode pdf");
    assert_valid_pdf_xref(&pdf_portrait, 6);
    let s = String::from_utf8_lossy(&pdf_portrait);
    assert!(s.contains("/Type /Catalog /Pages 2 0 R"));
    assert!(s.contains("/Type /Pages /Kids [4 0 R] /Count 1"));
    assert!(s.contains("/MediaBox [0 0 612 792]"));
    assert!(s.contains("/Title (Recovery Codes \\(1\\))"));
    assert!(s.contains("/Type /XObject /Subtype /Image /Width 16 /Height 8"));
    assert!(s.contains("/Filter /RunLengthDecode"));

    let landscape_opts = PrintOptions::new()
        .job_name("Unicode 日本語")
        .paper_size(PaperSize::A4)
        .orientation(PageOrientation::Landscape)
        .margins(PrintMargins::none());
    let pdf_land = encode_pages_to_pdf(&[page], &landscape_opts).expect("encode landscape pdf");
    assert_valid_pdf_xref(&pdf_land, 6);
    let sl = String::from_utf8_lossy(&pdf_land);
    assert!(sl.contains("/MediaBox [0 0 841.89 595.28]"));
    assert!(sl.contains("/Title <FEFF"));
}

#[test]
fn pdf_encoder_multipage_structure_and_raw_fallback() {
    // Page 1: mostly white (triggers /RunLengthDecode).
    let p1 = solid_page(32, 32, [255, 255, 255, 255]);
    // Page 2: 2x2 high-entropy non-repeating RGB (RLE is larger -> raw fallback without /Filter).
    let p2 = PrintPage::from_rgba(
        2,
        2,
        vec![
            10, 20, 30, 255, 40, 50, 60, 255, 70, 80, 90, 255, 100, 110, 120, 255,
        ],
    )
    .expect("p2");
    // Page 3: semi-transparent red composited onto white.
    let p3 = solid_page(4, 4, [255, 0, 0, 128]);

    let opts = PrintOptions::new().paper_size(PaperSize::Legal);
    let bytes = encode_pages_to_pdf(&[p1, p2, p3], &opts).expect("encode 3 pages");
    // 3 base objects (Catalog, Pages, Info) + 3 * 3 page objects = 12 objects.
    assert_valid_pdf_xref(&bytes, 12);

    let text = String::from_utf8_lossy(&bytes);
    assert!(text.contains("/Type /Pages /Kids [4 0 R 7 0 R 10 0 R] /Count 3"));
    assert!(text.contains("/MediaBox [0 0 612 1008]"));
    assert!(text.contains("/Width 32 /Height 32 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /RunLengthDecode"));
    assert!(text.contains("/Width 2 /Height 2 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length 12"));
}

#[test]
fn pdf_rle_roundtrip_edge_cases() {
    let cases: Vec<Vec<u8>> = vec![
        vec![],
        vec![42],
        vec![1, 2],
        vec![7, 7, 7],
        vec![0xFF; 127],
        vec![0xFF; 128],
        vec![0xFF; 129],
        vec![0xFF; 300],
        (0u8..=255).collect(),
        [vec![1, 2, 3, 4], vec![9; 130], vec![5, 6, 7, 7, 8], vec![0; 64]].concat(),
    ];
    for case in cases {
        let encoded = pdf::rle_encode(&case);
        assert_eq!(*encoded.last().unwrap(), 128);
        let decoded = pdf::rle_decode(&encoded).expect("valid RLE");
        assert_eq!(decoded, case);
    }
}

#[test]
fn pdf_alpha_compositing_onto_white() {
    let rgba = vec![
        0, 0, 0, 0,       // fully transparent -> white (255, 255, 255)
        10, 20, 30, 255,  // fully opaque -> (10, 20, 30)
        0, 0, 0, 128,     // ~50% black on white -> (127, 127, 127)
    ];
    let rgb = pdf::rgba_to_rgb_on_white(&rgba);
    assert_eq!(rgb, vec![255, 255, 255, 10, 20, 30, 127, 127, 127]);
}

#[test]
fn print_job_validation_and_headless_noop() {
    // In tests/headless, print_supported is always false.
    assert!(!print_supported());

    // Empty / invalid inputs fail validation even in headless mode.
    assert!(matches!(PrintJob::pdf(vec![]).print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintJob::pdf(b"not a pdf".to_vec()).print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintJob::pages(vec![]).print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintJob::raster_pages(vec![]).print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintJob::pixels(Pixels::new()).print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintJob::html("   \n\t ").print(), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintPage::from_rgba(0, 4, vec![]), Err(PrintError::Invalid(_))));
    assert!(matches!(PrintPage::from_rgba(2, 2, vec![0; 12]), Err(PrintError::Invalid(_))));
    assert!(matches!(encode_pages_to_pdf(&[], &PrintOptions::new()), Err(PrintError::Invalid(_))));

    // Valid inputs succeed with Unsupported in headless/test runs without launching OS UI.
    let px = pixels_from_rgba(2, 2, vec![255; 16]);
    let pdf_bytes = PrintJob::pixels(px.clone()).to_pdf().expect("pixels -> pdf");
    assert_valid_pdf_xref(&pdf_bytes, 6);

    assert_eq!(print_pdf(pdf_bytes, PrintOptions::new()), Ok(PrintOutcome::Unsupported));
    assert_eq!(print_pixels(px.clone(), PrintOptions::new()), Ok(PrintOutcome::Unsupported));
    assert_eq!(print_pages(vec![px], PrintOptions::new()), Ok(PrintOutcome::Unsupported));
    assert_eq!(PrintJob::html("<p>Hello</p>").print(), Ok(PrintOutcome::Unsupported));
    assert_eq!(PrintJob::html("<p>Hello</p>").to_pdf(), Err(PrintError::Unsupported));

    assert!(PrintOutcome::Submitted.is_submitted());
    assert!(PrintOutcome::Cancelled.is_cancelled());
    assert!(PrintOutcome::Unsupported.is_unsupported());
}

#[test]
fn windows_gdi_scaling_and_bgrx_math() {
    // 600 DPI US Letter (8.5 x 11 in = 5100 x 6600 px) with 0.25 in (150 px) hardware margin.
    let caps = windows::GdiPageCaps {
        physical_w: 5100,
        physical_h: 6600,
        offset_x: 150,
        offset_y: 150,
        printable_w: 4800,
        printable_h: 6300,
        dpi_x: 600,
        dpi_y: 600,
    };

    // 0.5 in (36 pt = 300 px) requested margin -> inner box starts at 300 - 150 = 150 in GDI
    // coords, width = 5100 - 600 = 4500, height = 6600 - 600 = 6000.
    // Square 1000x1000 image fits width=4500, height=4500, centered vertically.
    let rect = windows::compute_gdi_dest_rect(caps, 1000, 1000, PrintMargins::uniform(36.0));
    assert_eq!(rect.width, 4500);
    assert_eq!(rect.height, 4500);
    assert_eq!(rect.x, 150);
    assert_eq!(rect.y, 150 + (6000 - 4500) / 2);

    // Asymmetric DPI (600 x 300): a square 100x100 image should be 2x as many device pixels
    // horizontally as vertically so it prints physically square!
    let asym_caps = windows::GdiPageCaps {
        physical_w: 4800,
        physical_h: 2400,
        offset_x: 0,
        offset_y: 0,
        printable_w: 4800,
        printable_h: 2400,
        dpi_x: 600,
        dpi_y: 300,
    };
    let asym = windows::compute_gdi_dest_rect(asym_caps, 100, 100, PrintMargins::none());
    assert_eq!(asym.width, 4800);
    assert_eq!(asym.height, 2400);

    // Oversized margins fall back cleanly to the full printable area.
    let fallback = windows::compute_gdi_dest_rect(caps, 4800, 6300, PrintMargins::uniform(1000.0));
    assert_eq!(fallback, windows::GdiDestRect { x: 0, y: 0, width: 4800, height: 6300 });

    // Top-down BGRX white compositing.
    let bgrx = windows::rgba_to_top_down_bgrx_on_white(&[
        10, 20, 30, 255,
        0, 0, 0, 0,
    ]);
    assert_eq!(bgrx, vec![30, 20, 10, 255, 255, 255, 255, 255]);

    // UTF-16 encoding strips interior NULs and appends terminator.
    assert_eq!(windows::encode_wide("A\0B"), vec![b'A' as u16, b'B' as u16, 0]);
    assert_eq!(windows::sanitize_temp_stem("My Report: 2026!"), "My_Report__2026");
    assert_eq!(windows::sanitize_temp_stem("///"), "document");
}

#[cfg(target_os = "windows")]
#[test]
fn windows_print_abi_struct_sizes() {
    let expected_pd = if cfg!(target_pointer_width = "64") { 120 } else { 66 };
    assert_eq!(std::mem::size_of::<windows::native::PrintDlgWStruct>(), expected_pd);
    let expected_doc = if cfg!(target_pointer_width = "64") { 40 } else { 20 };
    assert_eq!(std::mem::size_of::<windows::native::DocInfoW>(), expected_doc);
}

#[test]
fn macos_print_plan_and_response_mapping() {
    let opts = PrintOptions::new()
        .job_name("Invoice #7")
        .paper_size(PaperSize::A4)
        .orientation(PageOrientation::Landscape)
        .margins(PrintMargins::new(18.0, 24.0, 30.0, 36.0))
        .copies(3)
        .show_dialog(false);

    let plan = macos::MacPrintPlan::from_options(&opts);
    assert!((plan.paper_size_pt.0 - 595.28).abs() < 0.01);
    assert!((plan.paper_size_pt.1 - 841.89).abs() < 0.01);
    assert_eq!(plan.orientation_raw, macos::NS_PAPER_ORIENTATION_LANDSCAPE);
    assert_eq!(plan.margins_pt, [18.0, 24.0, 30.0, 36.0]);
    assert_eq!(plan.copies, 3);
    assert_eq!(plan.job_title, "Invoice #7");
    assert!(!plan.shows_panel);

    assert_eq!(macos::map_run_operation_result(true), PrintOutcome::Submitted);
    assert_eq!(macos::map_run_operation_result(false), PrintOutcome::Cancelled);
}

#[test]
fn linux_portal_and_cli_builders() {
    assert!(!linux::has_display_env(None, None));
    assert!(!linux::has_display_env(Some(""), Some("")));
    assert!(linux::has_display_env(Some(":0"), None));
    assert!(linux::has_display_env(None, Some("wayland-0")));

    let opts = PrintOptions::new()
        .job_name("Recovery Codes")
        .paper_size(PaperSize::A4)
        .orientation(PageOrientation::Landscape)
        .copies(2);

    let settings = linux::portal_print_settings(&opts);
    assert_eq!(
        settings,
        vec![("orientation", "landscape".to_owned()), ("n-copies", "2".to_owned())]
    );

    let setup = linux::PortalPageSetup::from_options(&opts);
    assert_eq!(setup.ppd_name, "A4");
    assert_eq!(setup.orientation, "landscape");
    assert!((setup.width_mm - 210.0).abs() < 0.1);
    assert!((setup.height_mm - 297.0).abs() < 0.1);

    assert_eq!(linux::classify_portal_response(0), Ok(PrintOutcome::Submitted));
    assert_eq!(linux::classify_portal_response(1), Ok(PrintOutcome::Cancelled));
    assert!(matches!(linux::classify_portal_response(2), Err(PrintError::Failed(_))));

    let lp = linux::build_lp_args(&opts, "/tmp/job.pdf");
    assert_eq!(
        lp,
        vec!["-t", "Recovery Codes", "-n", "2", "-o", "media=A4", "-o", "landscape", "--", "/tmp/job.pdf"]
    );
    let lpr = linux::build_lpr_args(&opts, "/tmp/job.pdf");
    assert_eq!(
        lpr,
        vec!["-T", "Recovery Codes", "-#", "2", "-o", "landscape", "--", "/tmp/job.pdf"]
    );
}

#[test]
fn web_page_css_and_html_wrapping() {
    let opts = PrintOptions::new()
        .job_name("Codes <A & B>")
        .paper_size(PaperSize::Letter)
        .orientation(PageOrientation::Landscape)
        .margins(PrintMargins::uniform(18.0));

    let css = web::build_page_css(&opts);
    assert!(css.contains("@page { size: 792.00pt 612.00pt; margin: 18.00pt 18.00pt 18.00pt 18.00pt; }"));

    let wrapped_fragment = web::build_html_document("<p>Hi</p>", &opts);
    assert!(wrapped_fragment.contains("<title>Codes &lt;A &amp; B&gt;</title>"));
    assert!(wrapped_fragment.contains("<style data-rune-print>"));
    assert!(wrapped_fragment.contains("<body><p>Hi</p></body>"));

    let wrapped_doc = web::build_html_document("<html><head><title>X</title></head><body>Y</body></html>", &opts);
    assert!(wrapped_doc.contains("<style data-rune-print>"));
    assert!(wrapped_doc.contains("</head><body>Y</body>"));
}
