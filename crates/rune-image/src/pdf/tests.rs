use std::sync::Arc;

use super::{
    MAX_EDGE_PX, PageImage, PageRect, PdfPreview, PdfPreviewError, ensure_straight_rgba,
    fit_page_dimensions, has_pdf_header, normalize_rotation, page_transform, validate_max_edge,
    validate_pdf_input, validate_pdf_input_with_limit,
};

#[test]
fn pdf_header_and_input_bounds_validation() {
    assert_eq!(validate_pdf_input(b""), Err(PdfPreviewError::InvalidPdf));
    assert_eq!(validate_pdf_input(b"not a pdf"), Err(PdfPreviewError::InvalidPdf));
    assert!(has_pdf_header(b"%PDF-1.7\n"));
    // Leading preamble within 1024 bytes is valid per PDF 1.7 §7.5.2.
    let mut with_preamble = vec![b' '; 512];
    with_preamble.extend_from_slice(b"%PDF-1.4\n");
    assert!(validate_pdf_input(&with_preamble).is_ok());
    // Header after the first 1024 bytes is rejected.
    let mut late_header = vec![b' '; 1025];
    late_header.extend_from_slice(b"%PDF-1.4\n");
    assert_eq!(validate_pdf_input(&late_header), Err(PdfPreviewError::InvalidPdf));
    // Exact boundary passes; one byte past the cap is rejected without huge test allocations.
    assert_eq!(validate_pdf_input_with_limit(b"%PDF-1.4
", 9), Ok(()));
    assert_eq!(
        validate_pdf_input_with_limit(b"%PDF-1.4
 ", 9),
        Err(PdfPreviewError::TooLarge),
    );
    assert_eq!(PdfPreview::MAX_INPUT_BYTES, 64 * 1024 * 1024);
}

#[test]
fn max_edge_bounds_validation() {
    assert_eq!(validate_max_edge(0), Err(PdfPreviewError::InvalidDimensions));
    assert_eq!(validate_max_edge(1), Ok(()));
    assert_eq!(validate_max_edge(MAX_EDGE_PX), Ok(()));
    assert_eq!(validate_max_edge(MAX_EDGE_PX + 1), Err(PdfPreviewError::TooLarge));
    assert_eq!(validate_max_edge(u32::MAX), Err(PdfPreviewError::TooLarge));
}

#[test]
fn fit_page_dimensions_aspect_and_rotation() {
    let letter = PageRect { x: 0.0, y: 0.0, width: 612.0, height: 792.0 };
    assert_eq!(fit_page_dimensions(letter, 0, 792), Ok((612, 792, 612 * 792 * 4)));
    assert_eq!(fit_page_dimensions(letter, 180, 792), Ok((612, 792, 612 * 792 * 4)));
    assert_eq!(fit_page_dimensions(letter, 90, 792), Ok((792, 612, 792 * 612 * 4)));
    assert_eq!(fit_page_dimensions(letter, 270, 792), Ok((792, 612, 792 * 612 * 4)));
    assert_eq!(fit_page_dimensions(letter, -90, 792), Ok((792, 612, 792 * 612 * 4)));
    assert_eq!(fit_page_dimensions(letter, 450, 792), Ok((792, 612, 792 * 612 * 4)));

    // Exact 2:1 landscape page scaled down and scaled up.
    let wide = PageRect { x: 10.0, y: 20.0, width: 100.0, height: 50.0 };
    assert_eq!(fit_page_dimensions(wide, 0, 64), Ok((64, 32, 64 * 32 * 4)));
    assert_eq!(fit_page_dimensions(wide, 0, 200), Ok((200, 100, 200 * 100 * 4)));
    assert_eq!(fit_page_dimensions(wide, 90, 64), Ok((32, 64, 32 * 64 * 4)));

    // Extreme aspect ratio clamps the short side to at least 1 px.
    let ribbon = PageRect { x: 0.0, y: 0.0, width: 10_000.0, height: 1.0 };
    assert_eq!(fit_page_dimensions(ribbon, 0, 64), Ok((64, 1, 64 * 4)));
    assert_eq!(fit_page_dimensions(ribbon, 90, 64), Ok((1, 64, 64 * 4)));

    // Huge finite boxes stay overflow-free because ratios are normalized.
    let huge = PageRect { x: 0.0, y: 0.0, width: f64::MAX / 2.0, height: f64::MAX / 2.0 };
    assert_eq!(fit_page_dimensions(huge, 0, 128), Ok((128, 128, 128 * 128 * 4)));
}

#[test]
fn fit_page_dimensions_rejects_degenerate_boxes_and_bad_edges() {
    let valid = PageRect { x: 0.0, y: 0.0, width: 100.0, height: 100.0 };
    assert_eq!(fit_page_dimensions(valid, 0, 0), Err(PdfPreviewError::InvalidDimensions));
    assert_eq!(fit_page_dimensions(valid, 0, MAX_EDGE_PX + 1), Err(PdfPreviewError::TooLarge));

    for bad in [
        PageRect { x: 0.0, y: 0.0, width: 0.0, height: 100.0 },
        PageRect { x: 0.0, y: 0.0, width: 100.0, height: 0.0 },
        PageRect { x: 0.0, y: 0.0, width: -10.0, height: 100.0 },
        PageRect { x: 0.0, y: 0.0, width: f64::NAN, height: 100.0 },
        PageRect { x: 0.0, y: 0.0, width: 100.0, height: f64::INFINITY },
        PageRect { x: f64::NAN, y: 0.0, width: 100.0, height: 100.0 },
        PageRect { x: f64::MAX, y: 0.0, width: f64::MAX, height: 100.0 },
    ] {
        assert_eq!(fit_page_dimensions(bad, 0, 64), Err(PdfPreviewError::InvalidDimensions));
    }

    // Subnormal crop box overflows scale into infinity and must be rejected by `page_transform`.
    let subnormal = PageRect { x: 0.0, y: 0.0, width: 1e-320, height: 1e-320 };
    assert_eq!(page_transform(subnormal, 0, 64, 64), Err(PdfPreviewError::InvalidDimensions));
}

#[test]
fn normalize_rotation_handles_full_i32_range() {
    assert_eq!(normalize_rotation(0), 0);
    assert_eq!(normalize_rotation(90), 90);
    assert_eq!(normalize_rotation(180), 180);
    assert_eq!(normalize_rotation(270), 270);
    assert_eq!(normalize_rotation(360), 0);
    assert_eq!(normalize_rotation(-90), 270);
    assert_eq!(normalize_rotation(-180), 180);
    assert_eq!(normalize_rotation(-270), 90);
    // Must never panic on extreme signed values.
    let min_rot = normalize_rotation(i32::MIN);
    let max_rot = normalize_rotation(i32::MAX);
    assert!(matches!(min_rot, 0 | 90 | 180 | 270));
    assert!(matches!(max_rot, 0 | 90 | 180 | 270));
}

#[test]
fn page_transform_maps_crop_corners_for_all_rotations() {
    let crop = PageRect { x: 50.0, y: 10.0, width: 100.0, height: 80.0 };
    let approx = |(ax, ay): (f64, f64), (bx, by): (f64, f64)| {
        assert!((ax - bx).abs() < 1e-9 && (ay - by).abs() < 1e-9, "got ({ax}, {ay}), expected ({bx}, {by})");
    };

    // 0 deg: 100x80 -> 200x160 (2x upscale).
    let t0 = page_transform(crop, 0, 200, 160).unwrap();
    approx(t0.apply(50.0, 10.0), (0.0, 0.0));
    approx(t0.apply(150.0, 90.0), (200.0, 160.0));

    // 90 deg CW: 100x80 -> 80x100 upright.
    // Old bottom-left (50, 10) -> top-left (0, 100); old top-left (50, 90) -> top-right (80, 100);
    // old bottom-right (150, 10) -> bottom-left (0, 0); old top-right (150, 90) -> bottom-right (80, 0).
    let t90 = page_transform(crop, 90, 80, 100).unwrap();
    approx(t90.apply(50.0, 10.0), (0.0, 100.0));
    approx(t90.apply(50.0, 90.0), (80.0, 100.0));
    approx(t90.apply(150.0, 10.0), (0.0, 0.0));
    approx(t90.apply(150.0, 90.0), (80.0, 0.0));

    // 180 deg: 100x80 -> 100x80.
    let t180 = page_transform(crop, 180, 100, 80).unwrap();
    approx(t180.apply(50.0, 10.0), (100.0, 80.0));
    approx(t180.apply(150.0, 90.0), (0.0, 0.0));

    // 270 deg CW (90 CCW): 100x80 -> 80x100 upright.
    // Old bottom-left (50, 10) -> bottom-right (80, 0); old top-left (50, 90) -> bottom-left (0, 0);
    // old bottom-right (150, 10) -> top-right (80, 100); old top-right (150, 90) -> top-left (0, 100).
    let t270 = page_transform(crop, 270, 80, 100).unwrap();
    approx(t270.apply(50.0, 10.0), (80.0, 0.0));
    approx(t270.apply(50.0, 90.0), (0.0, 0.0));
    approx(t270.apply(150.0, 10.0), (80.0, 100.0));
    approx(t270.apply(150.0, 90.0), (0.0, 100.0));
}

#[test]
fn ensure_straight_rgba_preserves_opaque_and_unpremultiplies_translucent() {
    let mut pixels = vec![
        12, 34, 56, 255, // opaque: untouched
        64, 0, 32, 128, // premultiplied 50% alpha -> straight ~(128, 0, 64, 128)
        99, 88, 77, 0, // zero alpha -> zeroed RGB
    ];
    ensure_straight_rgba(&mut pixels);
    assert_eq!(&pixels[0..4], &[12, 34, 56, 255]);
    assert_eq!(&pixels[4..8], &[128, 0, 64, 128]);
    assert_eq!(&pixels[8..12], &[0, 0, 0, 0]);
}

#[test]
fn open_rejects_empty_and_non_pdf_on_all_targets() {
    assert_eq!(PdfPreview::open(Arc::from(&[][..])).unwrap_err(), PdfPreviewError::InvalidPdf);
    assert_eq!(
        PdfPreview::open(Arc::from(&b"hello world"[..])).unwrap_err(),
        PdfPreviewError::InvalidPdf,
    );
}

#[cfg(not(all(target_os = "macos", feature = "pdf-preview")))]
#[test]
fn unsupported_target_reports_unsupported_for_pdf_header() {
    assert!(!PdfPreview::is_supported());
    let res = PdfPreview::open(Arc::from(&b"%PDF-1.4\n%%EOF\n"[..]));
    assert_eq!(res.unwrap_err(), PdfPreviewError::Unsupported);
    // Keep `PageImage` referenced in non-macOS test builds as well.
    let img = PageImage { width: 1, height: 1, rgba: vec![255, 255, 255, 255] };
    assert_eq!(img.rgba.len(), 4);
}

#[cfg(all(target_os = "macos", feature = "pdf-preview"))]
mod macos_live {
    use std::sync::Arc;

    use super::{PageImage, PdfPreview, PdfPreviewError};
    use crate::ImageCache;

    /// Builds a valid single-page PDF 1.4 document in memory with exact xref byte offsets.
    fn build_test_pdf(
        media_box: [i32; 4],
        crop_box: Option<[i32; 4]>,
        rotate: Option<i32>,
        stream: &str,
    ) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let mut offsets = Vec::new();

        offsets.push(out.len());
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");

        offsets.push(out.len());
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");

        offsets.push(out.len());
        let mut page = format!(
            "3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [{} {} {} {}]",
            media_box[0], media_box[1], media_box[2], media_box[3],
        );
        if let Some([x0, y0, x1, y1]) = crop_box {
            page.push_str(&format!(" /CropBox [{x0} {y0} {x1} {y1}]"));
        }
        if let Some(rot) = rotate {
            page.push_str(&format!(" /Rotate {rot}"));
        }
        page.push_str(" /Contents 4 0 R /Resources << >> >>\nendobj\n");
        out.extend_from_slice(page.as_bytes());

        offsets.push(out.len());
        let obj4 = format!(
            "4 0 obj\n<< /Length {} >>\nstream\n{}\nendstream\nendobj\n",
            stream.len(),
            stream,
        );
        out.extend_from_slice(obj4.as_bytes());

        let xref_offset = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n", offsets.len() + 1).as_bytes());
        out.extend_from_slice(b"0000000000 65535 f \n");
        for off in &offsets {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(
            format!(
                "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref_offset}\n%%EOF\n",
                offsets.len() + 1,
            )
            .as_bytes(),
        );
        out
    }

    fn pixel_at(img: &PageImage, x: u32, y: u32) -> [u8; 4] {
        let off = ((y as usize) * (img.width as usize) + (x as usize)) * 4;
        [img.rgba[off], img.rgba[off + 1], img.rgba[off + 2], img.rgba[off + 3]]
    }

    #[test]
    fn rasterizes_synthesized_red_rectangle_and_enforces_bounds() {
        assert!(PdfPreview::is_supported());
        // 100x50 pt page with a centered red rectangle inset by 10 pt.
        let pdf = build_test_pdf([0, 0, 100, 50], None, None, "1 0 0 rg 10 10 80 30 re f");
        let preview = PdfPreview::open(Arc::from(pdf)).expect("open valid PDF");
        assert_eq!(preview.page_count(), 1);

        let page = preview.rasterize(0, 64).expect("rasterize page 0");
        assert_eq!((page.width, page.height), (64, 32));
        assert_eq!(page.rgba.len(), 64 * 32 * 4);

        let center = pixel_at(&page, 32, 16);
        assert!(center[0] > 200 && center[1] < 40 && center[2] < 40 && center[3] == 255, "center={center:?}");
        let corner = pixel_at(&page, 0, 0);
        assert!(corner[0] > 240 && corner[1] > 240 && corner[2] > 240 && corner[3] == 255, "corner={corner:?}");

        // Upscaling above the page's point size still fills the requested target dimensions.
        let upscaled = preview.rasterize(0, 200).expect("upscale page 0");
        assert_eq!((upscaled.width, upscaled.height), (200, 100));
        let up_center = pixel_at(&upscaled, 100, 50);
        assert!(up_center[0] > 200 && up_center[1] < 40 && up_center[2] < 40 && up_center[3] == 255, "up_center={up_center:?}");

        // Odd-width output stride works cleanly.
        let odd = preview.rasterize(0, 65).expect("odd-width page 0");
        assert_eq!((odd.width, odd.height), (65, 33));
        assert_eq!(odd.rgba.len(), 65 * 33 * 4);

        // Bounds and error cases.
        assert_eq!(preview.rasterize(1, 64), Err(PdfPreviewError::PageOutOfRange));
        assert_eq!(preview.rasterize(0, 0), Err(PdfPreviewError::InvalidDimensions));
        assert_eq!(
            preview.rasterize(0, PdfPreview::MAX_EDGE_PX + 1),
            Err(PdfPreviewError::TooLarge),
        );

        // Feeds directly into `ImageCache::rgba`.
        let cache = ImageCache::new(Arc::new(|| {}));
        let image = cache.rgba(page.width, page.height, page.rgba);
        assert_eq!(image.wait(), Ok([64, 32]));
    }

    #[test]
    fn applies_crop_box_and_page_rotation_off_main_thread() {
        // MediaBox 200x100, CropBox [50, 10, 150, 90] (100x80), Rotate 90 CW -> upright 80x100.
        // Red fills unrotated bottom half (y in [10, 50]) -> left half after 90 deg CW.
        // Blue fills unrotated top half (y in [50, 90]) -> right half after 90 deg CW.
        let stream = "1 0 0 rg 50 10 100 40 re f\n0 0 1 rg 50 50 100 40 re f";
        let pdf = build_test_pdf([0, 0, 200, 100], Some([50, 10, 150, 90]), Some(90), stream);
        let preview = Arc::new(PdfPreview::open(Arc::from(pdf)).expect("open cropped/rotated PDF"));

        // Rasterize concurrently from two worker threads to verify `Send + Sync` safety.
        let p1 = Arc::clone(&preview);
        let p2 = Arc::clone(&preview);
        let t1 = std::thread::spawn(move || p1.rasterize(0, 100));
        let t2 = std::thread::spawn(move || p2.rasterize(0, 100));
        let img1 = t1.join().expect("worker 1 joined").expect("worker 1 rasterized");
        let img2 = t2.join().expect("worker 2 joined").expect("worker 2 rasterized");
        assert_eq!(img1, img2);
        assert_eq!((img1.width, img1.height), (80, 100));

        let left = pixel_at(&img1, 20, 50);
        assert!(left[0] > 200 && left[1] < 40 && left[2] < 40 && left[3] == 255, "left={left:?}");
        let right = pixel_at(&img1, 60, 50);
        assert!(right[2] > 200 && right[0] < 40 && right[1] < 40 && right[3] == 255, "right={right:?}");
    }

    #[test]
    fn rejects_malformed_pdf_bytes_with_header() {
        let res = PdfPreview::open(Arc::from(&b"%PDF-1.4\nnot valid xref or catalog\n"[..]));
        assert_eq!(res.unwrap_err(), PdfPreviewError::InvalidPdf);
    }
}