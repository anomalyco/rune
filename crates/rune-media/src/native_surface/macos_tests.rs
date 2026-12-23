#![allow(unsafe_code)]

use super::*;

fn set_matrix(buffer: &PixelBuffer, value: Option<&CFString>) {
    // SAFETY: `buffer.buffer` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferYCbCrMatrixKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.cv_pixel_buffer().set_attachment(
                kCVImageBufferYCbCrMatrixKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.cv_pixel_buffer().remove_attachment(kCVImageBufferYCbCrMatrixKey),
        }
    }
}

#[test]
fn ycbcr_matrix_5_and_6_map_to_bt601_and_other_codes_are_rejected() {
    let buffer = PixelBuffer::from_bytes(&synthetic(16, 16, 0)).unwrap();

    // Named CoreVideo constants map to BT.601, BT.709, and BT.2020 (non-constant luminance).
    // SAFETY: these `kCVImageBufferYCbCrMatrix_*` statics are immutable CoreVideo constants.
    unsafe {
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_ITU_R_601_4));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt601);
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt709);
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_ITU_R_2020));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt2020);
    }

    // Unnamed code-point strings for H.264 / H.273 matrix_coefficients 5 (BT.470BG), 6 (SMPTE 170M),
    // and 9 (BT.2020 non-constant luminance).
    for (code, expected) in [
        ("YCbCrMatrix#5", Matrix::Bt601),
        ("YCbCrMatrix#6", Matrix::Bt601),
        ("YCbCrMatrix#9", Matrix::Bt2020),
    ] {
        let tag = CFString::from_str(code);
        set_matrix(&buffer, Some(&tag));
        assert_eq!(buffer.info().unwrap().2.matrix, expected, "{code}");
    }

    // Pushing a buffer tagged with "YCbCrMatrix#5" succeeds and records Matrix::Bt601 on the frame.
    let tag5 = CFString::from_str("YCbCrMatrix#5");
    set_matrix(&buffer, Some(&tag5));
    let surface = NativeSurface::new();
    surface.push(buffer.clone(), 1).unwrap();
    assert_eq!(surface.latest().unwrap().color.matrix, Matrix::Bt601);

    // Absent matrix keeps the SD/HD height convention.
    set_matrix(&buffer, None);
    assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt601);
    let hd = PixelBuffer::from_bytes(&synthetic(16, 720, 0)).unwrap();
    set_matrix(&hd, None);
    assert_eq!(hd.info().unwrap().2.matrix, Matrix::Bt709);

    // Unsupported matrices (SMPTE 240M, FCC, BT.2020 constant luminance #10, unknown) stay rejected.
    // SAFETY: `kCVImageBufferYCbCrMatrix_SMPTE_240M_1995` is an immutable CoreVideo constant.
    unsafe {
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_SMPTE_240M_1995));
        let err = buffer.info().unwrap_err();
        assert!(err.contains("unsupported YCbCr matrix"), "unexpected error: {err}");
    }
    for code in ["YCbCrMatrix#4", "YCbCrMatrix#7", "YCbCrMatrix#10", "unknown"] {
        let tag = CFString::from_str(code);
        set_matrix(&buffer, Some(&tag));
        let err = buffer.info().unwrap_err();
        assert!(err.contains("unsupported YCbCr matrix"), "{code}: unexpected error: {err}");
    }
}

fn set_primaries(buffer: &PixelBuffer, value: Option<&CFString>) {
    // SAFETY: `buffer.buffer` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferColorPrimariesKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.cv_pixel_buffer().set_attachment(
                kCVImageBufferColorPrimariesKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.cv_pixel_buffer().remove_attachment(kCVImageBufferColorPrimariesKey),
        }
    }
}

#[test]
fn color_primaries_map_to_gamut_and_reject_unsupported_hdr() {
    // set_color() / info() round-trip Srgb, DisplayP3, and Bt2020 through PixelBuffer::from_bytes().
    for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3, ColorGamut::Bt2020] {
        let mut frame = synthetic(16, 16, 0);
        frame.color.gamut = gamut;
        let pb = PixelBuffer::from_bytes(&frame).unwrap();
        assert_eq!(pb.info().unwrap().2.gamut, gamut, "round-trip {gamut:?}");
    }

    let buffer = PixelBuffer::from_bytes(&synthetic(16, 16, 0)).unwrap();

    // Absent attachment defaults to Srgb.
    set_primaries(&buffer, None);
    assert_eq!(buffer.info().unwrap().2.gamut, ColorGamut::Srgb);

    // Display P3 (P3-D65) and BT.2020 map to their respective ColorGamut values and flow through push().
    let surface = NativeSurface::new();
    // SAFETY: `kCVImageBufferColorPrimaries_P3_D65` and `_ITU_R_2020` are immutable CoreVideo constants.
    unsafe {
        for (tag, expected) in [
            (kCVImageBufferColorPrimaries_P3_D65, ColorGamut::DisplayP3),
            (kCVImageBufferColorPrimaries_ITU_R_2020, ColorGamut::Bt2020),
        ] {
            set_primaries(&buffer, Some(tag));
            assert_eq!(buffer.info().unwrap().2.gamut, expected);
            surface.push(buffer.clone(), 1).unwrap();
            assert_eq!(surface.latest().unwrap().color.gamut, expected);
        }
    }

    // Standard SDR primaries map to ColorGamut::Srgb.
    // SAFETY: these `kCVImageBufferColorPrimaries_*` statics are immutable CoreVideo constants.
    unsafe {
        for value in [
            kCVImageBufferColorPrimaries_ITU_R_709_2,
            kCVImageBufferColorPrimaries_SMPTE_C,
            kCVImageBufferColorPrimaries_EBU_3213,
        ] {
            set_primaries(&buffer, Some(value));
            assert_eq!(buffer.info().unwrap().2.gamut, ColorGamut::Srgb);
        }
    }

    // Unsupported primaries (DCI-P3, P22, unknown) stay rejected.
    // SAFETY: these `kCVImageBufferColorPrimaries_*` statics are immutable CoreVideo constants.
    unsafe {
        for value in [
            kCVImageBufferColorPrimaries_DCI_P3,
            kCVImageBufferColorPrimaries_P22,
        ] {
            set_primaries(&buffer, Some(value));
            let err = buffer.info().unwrap_err();
            assert!(err.contains("unsupported color primaries"), "unexpected error: {err}");
        }
    }
    let unknown = CFString::from_str("unknown");
    set_primaries(&buffer, Some(&unknown));
    let err = buffer.info().unwrap_err();
    assert!(err.contains("unsupported color primaries"), "unknown: unexpected error: {err}");
}

fn set_transfer(buffer: &PixelBuffer, value: Option<&CFString>) {
    // SAFETY: `buffer.buffer` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferTransferFunctionKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.cv_pixel_buffer().set_attachment(
                kCVImageBufferTransferFunctionKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.cv_pixel_buffer().remove_attachment(kCVImageBufferTransferFunctionKey),
        }
    }
}

fn create_raw_iosurface_pixel_buffer(
    width: usize,
    height: usize,
    pixel_format: u32,
    fill_f16: Option<[u16; 4]>,
) -> CFRetained<CVPixelBuffer> {
    let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
    // SAFETY: `kCVPixelBufferIOSurfacePropertiesKey` and `kCVPixelBufferMetalCompatibilityKey`
    // are immutable static `CFString` constants.
    let attrs = unsafe {
        CFDictionary::<CFString, CFType>::from_slices(
            &[kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
            &[AsRef::<CFType>::as_ref(&*empty), CFBoolean::new(true).as_ref()],
        )
    };
    let mut raw = null_mut();
    // SAFETY: `width`, `height`, and `attrs` are valid, and `raw` is a valid aligned out-pointer.
    let status = unsafe {
        CVPixelBufferCreate(None, width, height, pixel_format, Some(attrs.as_opaque()), NonNull::from(&mut raw))
    };
    assert_eq!(status, 0, "CVPixelBufferCreate({pixel_format:#x}) failed with {status}");
    // SAFETY: `CVPixelBufferCreate` returned 0 and transferred ownership of a retained `CVPixelBuffer`.
    let cv = unsafe { CFRetained::from_raw(NonNull::new(raw).expect("non-null CVPixelBuffer")) };
    if let Some(rgba) = fill_f16 {
        let mut px = [0u8; 8];
        for (i, ch) in rgba.into_iter().enumerate() {
            px[i * 2..i * 2 + 2].copy_from_slice(&ch.to_le_bytes());
        }
        // SAFETY: `cv` is uniquely owned and locked for CPU writes; `ptr` and `stride` are validated
        // before writing `width * 8` bytes per row.
        unsafe {
            assert_eq!(CVPixelBufferLockBaseAddress(&cv, CVPixelBufferLockFlags(0)), 0, "lock CVPixelBuffer");
            let ptr = CVPixelBufferGetBaseAddress(&cv).cast::<u8>();
            let stride = CVPixelBufferGetBytesPerRow(&cv);
            assert!(!ptr.is_null() && stride >= width * 8, "invalid 64RGBAHalf mapping: stride={stride}");
            for y in 0..height {
                let row = ptr.add(y * stride);
                for x in 0..width {
                    std::ptr::copy_nonoverlapping(px.as_ptr(), row.add(x * 8), 8);
                }
            }
            CVPixelBufferUnlockBaseAddress(&cv, CVPixelBufferLockFlags(0));
        }
    }
    cv
}

#[test]
fn rgba16float_64rgbahalf_info_and_transfer_defaults() {
    assert_eq!(kCVPixelFormatType_64RGBAHalf, 0x5247_6841);

    // Odd dimensions (5x3) succeed for single-plane 64RGBAHalf ('RGhA') via PixelBuffer::from_raw.
    let raw = create_raw_iosurface_pixel_buffer(5, 3, kCVPixelFormatType_64RGBAHalf, None);
    assert_eq!(CVPixelBufferGetPixelFormatType(&raw), kCVPixelFormatType_64RGBAHalf);
    // SAFETY: `raw` is a live, immutable `CVPixelBuffer` for the duration of this test.
    let pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()) }.unwrap();

    // Missing transfer on a float buffer defaults to linear extended sRGB.
    set_transfer(&pb, None);
    set_primaries(&pb, None);
    let (size, format, color) = pb.info().unwrap();
    assert_eq!(size, [5, 3]);
    assert_eq!(format, Format::Rgba16Float);
    assert_eq!(color.transfer, Transfer::Linear);
    assert_eq!(color.gamut, ColorGamut::Srgb);

    // Explicit Linear, sRGB, and BT.709 transfer attachments map accurately.
    // SAFETY: all `kCVImageBufferTransferFunction_*` statics are immutable CoreVideo constants.
    unsafe {
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_Linear));
        assert_eq!(pb.info().unwrap().2.transfer, Transfer::Linear);
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_sRGB));
        assert_eq!(pb.info().unwrap().2.transfer, Transfer::Srgb);
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_ITU_R_709_2));
        assert_eq!(pb.info().unwrap().2.transfer, Transfer::Bt709);

        // PQ and HLG (both named CoreVideo constants and H.273 #16/#18 code strings) map cleanly.
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ));
        assert_eq!(pb.info().unwrap().2.transfer, Transfer::Pq);
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_ITU_R_2100_HLG));
        assert_eq!(pb.info().unwrap().2.transfer, Transfer::Hlg);
        for (code, expected) in [("TransferFunction#16", Transfer::Pq), ("TransferFunction#18", Transfer::Hlg)] {
            let tag = CFString::from_str(code);
            set_transfer(&pb, Some(&tag));
            assert_eq!(pb.info().unwrap().2.transfer, expected, "{code}");
        }
        // Unsupported transfer functions stay rejected.
        for bad in [kCVImageBufferTransferFunction_SMPTE_240M_1995, kCVImageBufferTransferFunction_SMPTE_ST_428_1] {
            set_transfer(&pb, Some(bad));
            let err = pb.info().unwrap_err();
            assert!(err.contains("unsupported transfer function"), "unexpected error: {err}");
        }

        // Display P3 and BT.2020 primaries are accepted; DCI-P3 stays rejected.
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_Linear));
        set_primaries(&pb, Some(kCVImageBufferColorPrimaries_P3_D65));
        assert_eq!(pb.info().unwrap().2.gamut, ColorGamut::DisplayP3);
        set_primaries(&pb, Some(kCVImageBufferColorPrimaries_ITU_R_2020));
        assert_eq!(pb.info().unwrap().2.gamut, ColorGamut::Bt2020);
        set_primaries(&pb, Some(kCVImageBufferColorPrimaries_DCI_P3));
        assert!(pb.info().unwrap_err().contains("unsupported color primaries"));
        set_primaries(&pb, None);
    }

    // NativeSurface::push accepts 64RGBAHalf and records Format::Rgba16Float + Transfer::Linear.
    let surface = NativeSurface::new();
    surface.push(pb, 1).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!((latest.size, latest.format, latest.color.transfer), ([5, 3], Format::Rgba16Float, Transfer::Linear));

    // Existing BGRA and NV12 missing-transfer defaults stay unchanged.
    let bgra = PixelBuffer::from_bytes(&ByteFrame {
        width: 4,
        height: 4,
        format: Format::Bgra,
        color: ColorInfo::default(),
        planes: [vec![0u8; 4 * 4 * 4], Vec::new()],
    })
    .unwrap();
    set_transfer(&bgra, None);
    assert_eq!(bgra.info().unwrap().2.transfer, Transfer::Srgb);

    let nv12 = PixelBuffer::from_bytes(&synthetic(16, 16, 0)).unwrap();
    set_transfer(&nv12, None);
    assert_eq!(nv12.info().unwrap().2.transfer, Transfer::Bt709);

    // PixelBuffer::from_bytes round-trips Rgba16Float + Transfer::Linear and validates plane lengths.
    let f16_pb = PixelBuffer::from_bytes(&ByteFrame {
        width: 3,
        height: 3,
        format: Format::Rgba16Float,
        color: ColorInfo { matrix: Matrix::Bt709, transfer: Transfer::Linear, gamut: ColorGamut::DisplayP3 },
        planes: [vec![0u8; 3 * 3 * 8], Vec::new()],
    })
    .unwrap();
    let (f16_size, f16_fmt, f16_color) = f16_pb.info().unwrap();
    assert_eq!(f16_size, [3, 3]);
    assert_eq!(f16_fmt, Format::Rgba16Float);
    assert_eq!(f16_color.transfer, Transfer::Linear);
    assert_eq!(f16_color.gamut, ColorGamut::DisplayP3);

    assert!(
        PixelBuffer::from_bytes(&ByteFrame {
            width: 3,
            height: 3,
            format: Format::Rgba16Float,
            color: ColorInfo::default(),
            planes: [vec![0u8; 3 * 3 * 4], Vec::new()],
        })
        .is_err()
    );

    // Unsupported pixel formats stay rejected with a clear message.
    let raw_argb = create_raw_iosurface_pixel_buffer(4, 4, kCVPixelFormatType_32ARGB, None);
    // SAFETY: `raw_argb` is a live, immutable `CVPixelBuffer`.
    let argb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw_argb).as_ptr().cast()) }.unwrap();
    let err = argb.info().unwrap_err();
    assert!(err.contains("unsupported CVPixelBuffer format"), "unexpected error: {err}");
}

fn assert_64rgbahalf_metal_import_roundtrip(gpu: super::super::gpu_tests::Gpu) {
    // Exact IEEE 754 binary16 values: [4.0, 0.5, -0.25, 1.0] (HDR > 1.0 and extended negative < 0.0).
    let hdr_bits = [0x4400u16, 0x3800, 0xb400, 0x3c00];
    let raw_tagged = create_raw_iosurface_pixel_buffer(8, 8, kCVPixelFormatType_64RGBAHalf, Some(hdr_bits));
    // SAFETY: `raw_tagged` is uniquely owned before handoff and `kCVImageBufferTransferFunction_Linear`
    // is an immutable static `CFString` constant.
    unsafe {
        raw_tagged.set_attachment(
            kCVImageBufferTransferFunctionKey,
            kCVImageBufferTransferFunction_Linear.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
    }
    // SAFETY: `raw_tagged` writes are finished and the buffer stays immutable while imported.
    let buffer = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw_tagged).as_ptr().cast()) }.unwrap();

    let surface = NativeSurface::new();
    surface.push(buffer, 42).unwrap();

    let mut importer = SurfaceImporter::new(&gpu.device);
    let imported = importer.import(&gpu.queue, &surface).unwrap().expect("64RGBAHalf imported");
    assert_eq!(imported.format(), Format::Rgba16Float);
    assert_eq!(imported.color().transfer, Transfer::Linear);
    assert_eq!(imported.color().gamut, ColorGamut::Srgb);
    assert_eq!(imported.size(), [8, 8]);
    assert_eq!(imported.frame_id(), 42);
    assert_eq!(imported.planes().len(), 1);
    assert!(imported.chroma().is_none());
    assert_eq!(imported.texture().format(), wgpu::TextureFormat::Rgba16Float);
    assert_eq!(importer.live_planes(), 1);

    let sampled = super::super::importer_tests::sample_rgba16f(&gpu, imported.texture());
    let want_hdr = [4.0f32, 0.5, -0.25, 1.0];
    for c in 0..4 {
        assert!(
            (sampled[c] - want_hdr[c]).abs() < 1e-3,
            "64RGBAHalf HDR channel {c} mismatch: got {sampled:?}, want {want_hdr:?}"
        );
    }

    // Untagged float buffer also imports cleanly as Transfer::Linear.
    let raw_untagged = create_raw_iosurface_pixel_buffer(7, 5, kCVPixelFormatType_64RGBAHalf, Some(hdr_bits));
    // SAFETY: `raw_untagged` writes are finished and immutable for the rest of the test.
    let untagged = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw_untagged).as_ptr().cast()) }.unwrap();
    drop(imported);
    surface.push(untagged, 43).unwrap();
    let imported2 = importer.import(&gpu.queue, &surface).unwrap().expect("untagged 64RGBAHalf imported");
    assert_eq!(imported2.format(), Format::Rgba16Float);
    assert_eq!(imported2.color().transfer, Transfer::Linear);
    assert_eq!(imported2.size(), [7, 5]);
    let sampled2 = super::super::importer_tests::sample_rgba16f(&gpu, imported2.texture());
    for c in 0..4 {
        assert!((sampled2[c] - want_hdr[c]).abs() < 1e-3, "untagged channel {c}: got {sampled2:?}");
    }

    drop(imported2);
    surface.clear();
    assert!(importer.import(&gpu.queue, &surface).unwrap().is_none());
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
    assert_eq!(importer.live_planes(), 0, "CVMetalTexture ownership leaked");

    // Extended-range linear 64RGBAHalf [4.0, -0.5, 0.75, 1.0] renders unclamped through
    // SurfaceRenderer onto Rgba16Float without applying an SDR decode curve or clamping to [0, 1].
    let hdr_linear = [0x4400u16, 0xb800, 0x3a00, 0x3c00];
    let raw_render = create_raw_iosurface_pixel_buffer(8, 8, kCVPixelFormatType_64RGBAHalf, Some(hdr_linear));
    // SAFETY: `raw_render` writes are finished and immutable while drawn.
    let render_pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw_render).as_ptr().cast()) }.unwrap();
    surface.push(render_pb, 44).unwrap();
    let mut renderer = SurfaceRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba16Float);
    let draw = super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0]);
    let bytes = super::super::transfer_tests::render_into(&gpu, &mut renderer, &[draw], (8, 8), wgpu::TextureFormat::Rgba16Float);
    let rendered = super::super::transfer_tests::pixel_f16(&bytes, 8, 4, 4);
    let want_lin = [4.0f32, -0.5, 0.75, 1.0];
    for c in 0..4 {
        assert!(
            (rendered[c] - want_lin[c]).abs() < 2e-2,
            "SurfaceRenderer linear channel {c} mismatch: got {rendered:?}, want {want_lin:?}"
        );
    }
}

#[test]
fn rgba16float_64rgbahalf_metal_import_roundtrip_wgpu() {
    let Some(gpu) = super::super::gpu_tests::Gpu::headless_wgpu() else { return };
    assert_64rgbahalf_metal_import_roundtrip(gpu);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn rgba16float_64rgbahalf_metal_import_roundtrip_native_metal() {
    let Some(gpu) = super::super::gpu_tests::Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_64rgbahalf_metal_import_roundtrip(gpu);
}

fn create_raw_p010_pixel_buffer(
    width: usize,
    height: usize,
    pixel_format: u32,
    y_code: u16,
    cb_code: u16,
    cr_code: u16,
) -> CFRetained<CVPixelBuffer> {
    let cv = create_raw_iosurface_pixel_buffer(width, height, pixel_format, None);
    let y_word = (y_code << 6).to_le_bytes();
    let cb_word = (cb_code << 6).to_le_bytes();
    let cr_word = (cr_code << 6).to_le_bytes();
    // SAFETY: `cv` is uniquely owned and locked for CPU writes; each plane's pointer and stride
    // are validated before writing `width * 2` bytes per row.
    unsafe {
        assert_eq!(CVPixelBufferLockBaseAddress(&cv, CVPixelBufferLockFlags(0)), 0, "lock P010 CVPixelBuffer");
        let y_ptr = CVPixelBufferGetBaseAddressOfPlane(&cv, 0).cast::<u8>();
        let y_stride = CVPixelBufferGetBytesPerRowOfPlane(&cv, 0);
        assert!(!y_ptr.is_null() && y_stride >= width * 2, "invalid P010 luma stride={y_stride}");
        for y in 0..height {
            let row = y_ptr.add(y * y_stride);
            for x in 0..width {
                std::ptr::copy_nonoverlapping(y_word.as_ptr(), row.add(x * 2), 2);
            }
        }
        let uv_ptr = CVPixelBufferGetBaseAddressOfPlane(&cv, 1).cast::<u8>();
        let uv_stride = CVPixelBufferGetBytesPerRowOfPlane(&cv, 1);
        assert!(!uv_ptr.is_null() && uv_stride >= width * 2, "invalid P010 chroma stride={uv_stride}");
        for y in 0..(height / 2) {
            let row = uv_ptr.add(y * uv_stride);
            for x in 0..(width / 2) {
                std::ptr::copy_nonoverlapping(cb_word.as_ptr(), row.add(x * 4), 2);
                std::ptr::copy_nonoverlapping(cr_word.as_ptr(), row.add(x * 4 + 2), 2);
            }
        }
        CVPixelBufferUnlockBaseAddress(&cv, CVPixelBufferLockFlags(0));
    }
    cv
}

#[test]
fn p010_x420_xf20_info_and_bt2020_metadata_roundtrip() {
    assert_eq!(kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, 0x7834_3230);
    assert_eq!(kCVPixelFormatType_420YpCbCr10BiPlanarFullRange, 0x7866_3230);

    for (fourcc, expected_fmt) in [
        (kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, Format::P010Video),
        (kCVPixelFormatType_420YpCbCr10BiPlanarFullRange, Format::P010Full),
    ] {
        let raw = create_raw_p010_pixel_buffer(8, 6, fourcc, 294, 387, 960);
        assert_eq!(CVPixelBufferGetPixelFormatType(&raw), fourcc);
        assert_eq!(CVPixelBufferGetPlaneCount(&raw), 2);
        // SAFETY: `raw` writes are finished and the buffer remains immutable.
        let pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()) }.unwrap();

        // Absent transfer defaults to BT.709; absent primaries default to sRGB.
        set_transfer(&pb, None);
        set_primaries(&pb, None);
        let (size, fmt, color) = pb.info().unwrap();
        assert_eq!((size, fmt, color.transfer, color.gamut), ([8, 6], expected_fmt, Transfer::Bt709, ColorGamut::Srgb));

        // BT.2020 matrix, BT.2020 primaries, and BT.2020 10-bit SDR transfer (H.273 code 14) map cleanly.
        // SAFETY: all `kCVImageBuffer*` statics are immutable CoreVideo constants.
        unsafe {
            set_matrix(&pb, Some(kCVImageBufferYCbCrMatrix_ITU_R_2020));
            set_primaries(&pb, Some(kCVImageBufferColorPrimaries_ITU_R_2020));
            set_transfer(&pb, Some(kCVImageBufferTransferFunction_ITU_R_2020));
            let (_, _, bt2020) = pb.info().unwrap();
            assert_eq!(
                bt2020,
                ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 }
            );

            // PQ and HLG map to Transfer::Pq and Transfer::Hlg on 10-bit P010 buffers.
            set_transfer(&pb, Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ));
            assert_eq!(pb.info().unwrap().2.transfer, Transfer::Pq);
            set_transfer(&pb, Some(kCVImageBufferTransferFunction_ITU_R_2100_HLG));
            assert_eq!(pb.info().unwrap().2.transfer, Transfer::Hlg);
            set_transfer(&pb, Some(kCVImageBufferTransferFunction_SMPTE_ST_428_1));
            assert!(pb.info().unwrap_err().contains("unsupported transfer function"));
            set_transfer(&pb, Some(kCVImageBufferTransferFunction_ITU_R_709_2));
        }

        let surface = NativeSurface::new();
        surface.push(pb, 1).unwrap();
        let latest = surface.latest().unwrap();
        assert_eq!(
            (latest.size, latest.format, latest.color),
            ([8, 6], expected_fmt, ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 })
        );

        // PixelBuffer::from_bytes round-trips P010 + BT.2020 and rejects odd dimensions / NV12 sizes.
        let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
        let pb_bytes = PixelBuffer::from_bytes(&ByteFrame {
            width: 8,
            height: 6,
            format: expected_fmt,
            color: bt2020,
            planes: [vec![0u8; 8 * 6 * 2], vec![0u8; 8 * 6]],
        })
        .unwrap();
        assert_eq!(pb_bytes.info().unwrap(), ([8, 6], expected_fmt, bt2020));
        assert!(
            PixelBuffer::from_bytes(&ByteFrame {
                width: 7,
                height: 6,
                format: expected_fmt,
                color: bt2020,
                planes: [vec![0u8; 7 * 6 * 2], vec![0u8; 7 * 6]],
            })
            .is_err()
        );
        assert!(
            PixelBuffer::from_bytes(&ByteFrame {
                width: 8,
                height: 6,
                format: expected_fmt,
                color: bt2020,
                planes: [vec![0u8; 8 * 6], vec![0u8; 8 * 6 / 2]],
            })
            .is_err()
        );
    }

    // 8-bit 420v tagged with BT.2020 matrix and primaries is also accepted.
    let mut nv12 = synthetic(8, 8, 0);
    nv12.color = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };
    let nv12_pb = PixelBuffer::from_bytes(&nv12).unwrap();
    assert_eq!(nv12_pb.info().unwrap(), ([8, 8], Format::Nv12Video, nv12.color));
}

fn assert_p010_metal_import_roundtrip(device: &wgpu::Device, queue: &wgpu::Queue) {
    let mut importer = SurfaceImporter::new(device);
    let surface = NativeSurface::new();
    let bt2020 = ColorInfo { matrix: Matrix::Bt2020, transfer: Transfer::Bt709, gamut: ColorGamut::Bt2020 };

    for (id, fourcc, expected_fmt, codes) in [
        (60u64, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, Format::P010Video, [294u16, 387, 960]),
        (61u64, kCVPixelFormatType_420YpCbCr10BiPlanarFullRange, Format::P010Full, [269u16, 369, 1023]),
    ] {
        let raw = create_raw_p010_pixel_buffer(8, 8, fourcc, codes[0], codes[1], codes[2]);
        // SAFETY: `raw` is uniquely owned before handoff and CoreVideo attachment keys/values are static constants.
        unsafe {
            raw.set_attachment(
                kCVImageBufferYCbCrMatrixKey,
                kCVImageBufferYCbCrMatrix_ITU_R_2020.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
            raw.set_attachment(
                kCVImageBufferColorPrimariesKey,
                kCVImageBufferColorPrimaries_ITU_R_2020.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
            raw.set_attachment(
                kCVImageBufferTransferFunctionKey,
                kCVImageBufferTransferFunction_ITU_R_709_2.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            );
        }
        // SAFETY: `raw` writes are finished and the buffer stays immutable while imported.
        let buffer = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()) }.unwrap();
        surface.push(buffer, id).unwrap();

        let imported = importer.import(queue, &surface).unwrap().expect("P010 CVPixelBuffer imported");
        assert_eq!(imported.format(), expected_fmt);
        assert_eq!(imported.color(), bt2020);
        assert_eq!(imported.size(), [8, 8]);
        assert_eq!(imported.frame_id(), id);
        assert_eq!(imported.planes().len(), 2);
        assert_eq!(imported.texture().format(), wgpu::TextureFormat::R16Unorm);
        assert_eq!((imported.texture().width(), imported.texture().height()), (8, 8));
        let chroma = imported.chroma().expect("P010 chroma plane");
        assert_eq!(chroma.format(), wgpu::TextureFormat::Rg16Unorm);
        assert_eq!((chroma.width(), chroma.height()), (4, 4));
        assert_eq!(importer.live_planes(), 2);

        let y_sample = super::super::importer_tests::sample_rgba16f_on(device, queue, imported.texture())[0];
        let uv_sample = super::super::importer_tests::sample_rgba16f_on(device, queue, chroma);
        let want_y = (codes[0] << 6) as f32 / 65_535.0;
        let want_cb = (codes[1] << 6) as f32 / 65_535.0;
        let want_cr = (codes[2] << 6) as f32 / 65_535.0;
        assert!((y_sample - want_y).abs() < 5e-4, "{expected_fmt:?} Y: got {y_sample}, want {want_y}");
        assert!((uv_sample[0] - want_cb).abs() < 5e-4, "{expected_fmt:?} Cb: got {}, want {want_cb}", uv_sample[0]);
        assert!((uv_sample[1] - want_cr).abs() < 5e-4, "{expected_fmt:?} Cr: got {}, want {want_cr}", uv_sample[1]);

        drop(imported);
        surface.clear();
        assert!(importer.import(queue, &surface).unwrap().is_none());
        device.poll(wgpu::PollType::wait_indefinitely()).expect("poll");
        assert_eq!(importer.live_planes(), 0, "{expected_fmt:?} CVMetalTexture ownership leaked");
    }
}

#[test]
fn p010_x420_xf20_metal_import_roundtrip_wgpu() {
    // A default wgpu Metal device without TEXTURE_FORMAT_16BIT_NORM returns a clear Err (no panic).
    if let Some(plain) = super::super::gpu_tests::Gpu::headless_wgpu()
        && !plain.device.features().contains(wgpu::Features::TEXTURE_FORMAT_16BIT_NORM)
    {
        let raw = create_raw_p010_pixel_buffer(4, 4, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, 64, 512, 512);
        // SAFETY: `raw` writes are finished and the buffer stays immutable.
        let pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()) }.unwrap();
        let surface = NativeSurface::new();
        surface.push(pb, 1).unwrap();
        let mut importer = SurfaceImporter::new(&plain.device);
        let err = importer.import(&plain.queue, &surface).unwrap_err();
        assert!(err.contains("TEXTURE_FORMAT_16BIT_NORM"), "unexpected error: {err}");
    }

    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm() else { return };
    assert_p010_metal_import_roundtrip(&device, &queue);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn p010_x420_xf20_metal_import_roundtrip_native_metal() {
    let Some(gpu) = super::super::gpu_tests::Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_p010_metal_import_roundtrip(&gpu.device, &gpu.queue);
}

#[test]
fn pq_hlg_and_hdr10_metadata_roundtrip_on_cvpixelbuffer() {
    let raw = create_raw_p010_pixel_buffer(8, 8, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, 573, 512, 512);
    // SAFETY: `raw` writes are finished and the buffer stays immutable during read.
    let pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()) }.unwrap();
    assert_eq!(pb.hdr_peak_nits(), None);

    // PixelBuffer::from_bytes round-trips Transfer::Pq and Transfer::Hlg.
    for transfer in [Transfer::Pq, Transfer::Hlg] {
        let color = ColorInfo { matrix: Matrix::Bt2020, transfer, gamut: ColorGamut::Bt2020 };
        let round = PixelBuffer::from_bytes(&ByteFrame {
            width: 8,
            height: 6,
            format: Format::P010Video,
            color,
            planes: [vec![0u8; 8 * 6 * 2], vec![0u8; 8 * 6]],
        })
        .unwrap();
        assert_eq!(round.info().unwrap().2, color);
    }

    // Mastering display luminance (4000 cd/m² in 0.0001 cd/m² units) is read when MaxCLL is absent/zero.
    let mut mdcv = [0u8; 24];
    mdcv[16..20].copy_from_slice(&(4000u32 * 10_000).to_be_bytes());
    let mdcv_data = CFData::from_bytes(&mdcv);
    let zero_clli = CFData::from_bytes(&[0, 0, 2, 0]);
    let clli_2500 = CFData::from_bytes(&[0x09, 0xc4, 0x01, 0x90]); // MaxCLL = 2500, MaxFALL = 400
    // SAFETY: `pb.buffer` is uniquely owned in this test and CoreVideo attachment keys are static constants.
    unsafe {
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ));
        pb.cv_pixel_buffer().set_attachment(
            kCVImageBufferMasteringDisplayColorVolumeKey,
            mdcv_data.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
        assert_eq!(pb.hdr_peak_nits(), Some(4000.0));
        pb.cv_pixel_buffer().set_attachment(
            kCVImageBufferContentLightLevelInfoKey,
            zero_clli.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
        assert_eq!(pb.hdr_peak_nits(), Some(4000.0));
        pb.cv_pixel_buffer().set_attachment(
            kCVImageBufferContentLightLevelInfoKey,
            clli_2500.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
        assert_eq!(pb.hdr_peak_nits(), Some(2500.0));
    }

    let surface = NativeSurface::new();
    surface.push(pb, 99).unwrap();
    let latest = surface.latest().unwrap();
    assert_eq!(latest.color.transfer, Transfer::Pq);
    assert_eq!(latest.hdr_peak_nits, Some(2500.0));
}

fn assert_macos_p010_pq_hlg_render_roundtrip(device: &wgpu::Device, queue: &wgpu::Queue) {
    let mut f16 = SurfaceRenderer::new(device, wgpu::TextureFormat::Rgba16Float);
    let surface = NativeSurface::new();
    let mut id = 200u64;

    // 4000-nit mastering display metadata attached to live x420 CVPixelBuffers.
    let mut mdcv = [0u8; 24];
    mdcv[16..20].copy_from_slice(&(4000u32 * 10_000).to_be_bytes());
    let mdcv_data = CFData::from_bytes(&mdcv);

    let make_pq_pb = |nits: f32| {
        let code10 = (64.0 + pq_inv_eotf(nits / PQ_PEAK_NITS) * 876.0).round() as u16;
        let raw = create_raw_p010_pixel_buffer(
            8,
            8,
            kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
            code10,
            512,
            512,
        );
        // SAFETY: `raw` is uniquely owned before handoff and CoreVideo attachment keys/values are static constants.
        unsafe {
            raw.set_attachment(kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020.as_ref(), CVAttachmentMode::ShouldPropagate);
            raw.set_attachment(kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020.as_ref(), CVAttachmentMode::ShouldPropagate);
            raw.set_attachment(kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ.as_ref(), CVAttachmentMode::ShouldPropagate);
            raw.set_attachment(kCVImageBufferMasteringDisplayColorVolumeKey, mdcv_data.as_ref(), CVAttachmentMode::ShouldPropagate);
            PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()).unwrap()
        }
    };

    // Headroom 16.0: 100 -> ~0.49, 203 -> ~1.0, 1000 -> ~4.93, 4000 -> <= 16.0, strictly monotonic.
    f16.set_edr_headroom(16.0);
    let mut vals16 = Vec::new();
    for nits in [100.0f32, 203.0, 1000.0, 4000.0] {
        surface.push(make_pq_pb(nits), id).unwrap();
        id += 1;
        let px = super::super::transfer_tests::render_into_on(
            device,
            queue,
            &mut f16,
            &[super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0])],
            (8, 8),
            wgpu::TextureFormat::Rgba16Float,
        );
        vals16.push(super::super::transfer_tests::pixel_f16(&px, 8, 4, 4)[0]);
    }
    assert!((vals16[0] - 0.492).abs() < 0.02, "100 nit @ 16x: {vals16:?}");
    assert!((vals16[1] - 1.0).abs() < 0.02, "203 nit @ 16x: {vals16:?}");
    assert!((vals16[2] - 4.93).abs() < 0.06, "1000 nit @ 16x: {vals16:?}");
    assert!(vals16[3] > vals16[2] && vals16[3] <= 16.05, "4000 nit @ 16x: {vals16:?}");

    // Headroom 1.0: all PQ patches <= 1.0 and strictly monotonic.
    f16.set_edr_headroom(1.0);
    let mut vals1 = Vec::new();
    for nits in [100.0f32, 203.0, 1000.0, 4000.0] {
        surface.push(make_pq_pb(nits), id).unwrap();
        id += 1;
        let px = super::super::transfer_tests::render_into_on(
            device,
            queue,
            &mut f16,
            &[super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0])],
            (8, 8),
            wgpu::TextureFormat::Rgba16Float,
        );
        let v = super::super::transfer_tests::pixel_f16(&px, 8, 4, 4)[0];
        assert!(v <= 1.01, "{nits} nit @ 1x exceeded 1.0: {v}");
        vals1.push(v);
    }
    assert!(vals1.windows(2).all(|w| w[1] > w[0]), "not monotonic @ 1x: {vals1:?}");

    // HLG 75% (code10 = 64 + 0.75 * 876 = 721) renders at ~1.0; 100% (940) renders > 4.9 at headroom 16.0.
    f16.set_edr_headroom(16.0);
    for (code10, want) in [(721u16, 1.0f32), (940, super::super::hdr::HLG_PEAK_SCALE)] {
        let raw = create_raw_p010_pixel_buffer(8, 8, kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange, code10, 512, 512);
        // SAFETY: `raw` is uniquely owned before handoff and CoreVideo attachment keys/values are static constants.
        let pb = unsafe {
            raw.set_attachment(kCVImageBufferYCbCrMatrixKey, kCVImageBufferYCbCrMatrix_ITU_R_2020.as_ref(), CVAttachmentMode::ShouldPropagate);
            raw.set_attachment(kCVImageBufferColorPrimariesKey, kCVImageBufferColorPrimaries_ITU_R_2020.as_ref(), CVAttachmentMode::ShouldPropagate);
            raw.set_attachment(kCVImageBufferTransferFunctionKey, kCVImageBufferTransferFunction_ITU_R_2100_HLG.as_ref(), CVAttachmentMode::ShouldPropagate);
            PixelBuffer::from_raw(CFRetained::as_ptr(&raw).as_ptr().cast()).unwrap()
        };
        surface.push(pb, id).unwrap();
        id += 1;
        let px = super::super::transfer_tests::render_into_on(
            device,
            queue,
            &mut f16,
            &[super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0])],
            (8, 8),
            wgpu::TextureFormat::Rgba16Float,
        );
        let got = super::super::transfer_tests::pixel_f16(&px, 8, 4, 4)[0];
        assert!((got - want).abs() < 0.04, "HLG code={code10}: got {got}, want {want}");
    }
}

#[test]
fn p010_pq_hlg_cvpixelbuffer_render_roundtrip_wgpu() {
    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm() else { return };
    assert_macos_p010_pq_hlg_render_roundtrip(&device, &queue);
}

#[cfg(all(target_vendor = "apple", feature = "metal-backend"))]
#[test]
fn p010_pq_hlg_cvpixelbuffer_render_roundtrip_native_metal() {
    let Some(gpu) = super::super::gpu_tests::Gpu::try_new(rune_gpu::metal::instance()) else { return };
    assert_macos_p010_pq_hlg_render_roundtrip(&gpu.device, &gpu.queue);
}

#[test]
fn safe_pixel_buffer_new_and_from_io_surface_nv12_p010_and_color_override() {
    // 1. Safe PixelBuffer::new succeeds on IOSurface-backed NV12 and P010 buffers and reads
    //    CoreVideo attachments without unsafe in the caller.
    let nv12_cv = create_raw_iosurface_pixel_buffer(
        16,
        8,
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        None,
    );
    let nv12 = PixelBuffer::new(nv12_cv).unwrap();
    assert_eq!(nv12.size().unwrap(), [16, 8]);
    assert_eq!(nv12.format().unwrap(), Format::Nv12Video);

    let p010_cv = create_raw_p010_pixel_buffer(
        16,
        8,
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
        512,
        512,
        512,
    );
    let hdr_bt2020 = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    // Attach an unsupported CoreVideo matrix tag to prove `new` rejects it while
    // `new_with_color` accepts it without mutating the underlying CVPixelBuffer.
    let bad_tag = CFString::from_str("YCbCrMatrix#10");
    // SAFETY: `p010_cv` is uniquely owned here and `kCVImageBufferYCbCrMatrixKey` is a static constant.
    unsafe {
        p010_cv.set_attachment(
            kCVImageBufferYCbCrMatrixKey,
            bad_tag.as_ref(),
            CVAttachmentMode::ShouldPropagate,
        );
    }
    assert!(
        PixelBuffer::new(p010_cv.clone())
            .err()
            .is_some_and(|e| e.contains("unsupported YCbCr matrix"))
    );
    let p010 = PixelBuffer::new_with_color(p010_cv.clone(), hdr_bt2020)
        .unwrap()
        .with_hdr_peak_nits(2000.0);
    assert_eq!(p010.size().unwrap(), [16, 8]);
    assert_eq!(p010.format().unwrap(), Format::P010Video);
    assert_eq!(p010.color().unwrap(), hdr_bt2020);
    assert_eq!(p010.hdr_peak_nits(), Some(2000.0));
    // Verify `new_with_color` / `with_hdr_peak_nits` did not mutate the original CVPixelBuffer.
    assert!(PixelBuffer::new(p010_cv.clone()).is_err());

    let surface = NativeSurface::new();
    surface.push(p010, 42).unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.format, Format::P010Video);
    assert_eq!(frame.color, hdr_bt2020);
    assert_eq!(frame.hdr_peak_nits, Some(2000.0));

    // 2. Safe PixelBuffer::from_io_surface wraps a typed &IOSurfaceRef without copying.
    let io_surface = CVPixelBufferGetIOSurface(Some(&p010_cv)).expect("IOSurface backing");
    let from_io = PixelBuffer::from_io_surface(&io_surface, hdr_bt2020).unwrap();
    assert_eq!(from_io.size().unwrap(), [16, 8]);
    assert_eq!(from_io.format().unwrap(), Format::P010Video);
    assert_eq!(from_io.color().unwrap(), hdr_bt2020);
    let gf = GpuFrame::from_io_surface(&io_surface, hdr_bt2020)
        .unwrap()
        .with_hdr_peak_nits(1500.0);
    surface.push_gpu_frame(gf, 43).unwrap();
    let frame = surface.latest().unwrap();
    assert_eq!(frame.format, Format::P010Video);
    assert_eq!(frame.color, hdr_bt2020);
    assert_eq!(frame.hdr_peak_nits, Some(1500.0));

    // 3. Safe PixelBuffer::new rejects CPU-only (non-IOSurface-backed) CVPixelBuffers up front.
    let mut cpu_raw = null_mut();
    // SAFETY: valid dimensions, BGRA format, no IOSurface properties, and valid out-pointer.
    let status = unsafe {
        CVPixelBufferCreate(
            None,
            16,
            8,
            kCVPixelFormatType_32BGRA,
            None,
            NonNull::from(&mut cpu_raw),
        )
    };
    assert_eq!(status, 0);
    // SAFETY: `CVPixelBufferCreate` succeeded and transferred ownership of `cpu_raw`.
    let cpu_cv = unsafe { CFRetained::from_raw(NonNull::new(cpu_raw).expect("non-null")) };
    assert!(
        PixelBuffer::new(cpu_cv)
            .err()
            .is_some_and(|e| e.contains("IOSurface-backed")),
        "CPU-only CVPixelBuffer must be rejected by PixelBuffer::new"
    );
}

#[test]
fn safe_pixel_buffer_new_p010_pq_renders_zero_copy_on_metal() {
    let Some((device, queue)) = super::super::importer_tests::headless_wgpu_with_16bit_norm()
    else {
        return;
    };
    let pq = hdr::pq_inv_eotf(203.0 / hdr::PQ_PEAK_NITS);
    let code10 = (64.0 + pq * 876.0).round() as u16;
    let raw = create_raw_p010_pixel_buffer(
        8,
        8,
        kCVPixelFormatType_420YpCbCr10BiPlanarVideoRange,
        code10,
        512,
        512,
    );
    let color = ColorInfo {
        matrix: Matrix::Bt2020,
        transfer: Transfer::Pq,
        gamut: ColorGamut::Bt2020,
    };
    let pb = PixelBuffer::new_with_color(raw, color)
        .unwrap()
        .with_hdr_peak_nits(1000.0);
    let surface = NativeSurface::new();
    surface.push_gpu_frame(GpuFrame::from(pb), 1).unwrap();

    let mut f16 = SurfaceRenderer::new(&device, wgpu::TextureFormat::Rgba16Float);
    f16.set_edr_headroom(16.0);
    let px = super::super::transfer_tests::render_into_on(
        &device,
        &queue,
        &mut f16,
        &[super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0])],
        (8, 8),
        wgpu::TextureFormat::Rgba16Float,
    );
    let got = super::super::transfer_tests::pixel_f16(&px, 8, 4, 4)[0];
    assert!((got - 1.0).abs() < 0.03, "safe P010 PQ 203-nit white: got {got}");
}
#[test]
fn direct_rgba_iosurface_imports_zero_copy_and_releases_after_gpu_completion() {
    use super::super::gpu_tests::{Gpu, OFFSCREEN_FORMAT, draw, pixel, render};
    use objc2_io_surface::{
        kIOSurfaceBytesPerElement, kIOSurfaceBytesPerRow, kIOSurfaceHeight,
        kIOSurfacePixelFormat, kIOSurfaceWidth,
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    let make_rgba_iosurface = || {
        let (w, h) = (8usize, 8usize);
        let bpr = IOSurfaceRef::align_property(unsafe { kIOSurfaceBytesPerRow }, w * 4);
        let nums = [
            objc2_core_foundation::CFNumber::new_i32(w as i32),
            objc2_core_foundation::CFNumber::new_i32(h as i32),
            objc2_core_foundation::CFNumber::new_i32(4),
            objc2_core_foundation::CFNumber::new_i64(bpr as i64),
            objc2_core_foundation::CFNumber::new_i32(IOSURFACE_FORMAT_RGBA as i32),
        ];
        let keys = unsafe {
            [
                kIOSurfaceWidth,
                kIOSurfaceHeight,
                kIOSurfaceBytesPerElement,
                kIOSurfaceBytesPerRow,
                kIOSurfacePixelFormat,
            ]
        };
        let vals: Vec<&objc2_core_foundation::CFNumber> = nums.iter().map(|n| &**n).collect();
        let props =
            CFDictionary::<CFString, objc2_core_foundation::CFNumber>::from_slices(&keys, &vals);
        let surf = unsafe { IOSurfaceRef::new(props.as_opaque()) }.expect("RGBA IOSurface");
        #[link(name = "IOSurface", kind = "framework")]
        unsafe extern "C" {
            fn IOSurfaceLock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
            fn IOSurfaceUnlock(buffer: &IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
        }
        // SAFETY: uniquely owned fresh IOSurface locked for CPU write before handoff.
        unsafe {
            assert_eq!(IOSurfaceLock(&surf, 0, null_mut()), 0);
            let base = surf.base_address().as_ptr().cast::<u8>();
            for y in 0..h {
                let row = base.add(y * bpr);
                for x in 0..w {
                    *row.add(x * 4) = 224;
                    *row.add(x * 4 + 1) = 90;
                    *row.add(x * 4 + 2) = 71;
                    *row.add(x * 4 + 3) = 255;
                }
            }
            assert_eq!(IOSurfaceUnlock(&surf, 0, null_mut()), 0);
        }
        surf
    };

    let check_on = |gpu: Gpu, label: &str| {
        let surf = make_rgba_iosurface();
        let released = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&released);
        let pb = PixelBuffer::from_io_surface(&surf, ColorInfo::default())
            .expect("RGBA IOSurface accepted")
            .on_release(move || flag.store(true, Ordering::SeqCst));
        assert_eq!(pb.size().unwrap(), [8, 8], "{label}");
        assert!(pb.io_surface().is_some(), "{label}");

        let surface = NativeSurface::new();
        surface.push(pb, 1).expect("push RGBA IOSurface");

        let mut renderer = SurfaceRenderer::new(&gpu.device, OFFSCREEN_FORMAT);
        let pixels = render(&gpu, &mut renderer, &[draw(&surface, [0.0, 0.0, 8.0, 8.0])], (8, 8));
        assert!(!released.load(Ordering::SeqCst), "{label}: IOSurface must stay leased while shown");

        // `render` reads back RGBA pixels via Offscreen::read; confirm exact (224, 90, 71, 255).
        let got = pixel(&pixels, 8, 4, 4);
        assert_eq!(
            got,
            [224, 90, 71, 255],
            "{label}: RGBA IOSurface channels must match without R/B swap"
        );

        // Clear surface + re-prepare + drop renderer: release callback must fire once GPU finishes.
        surface.clear();
        renderer.prepare(&gpu.device, &gpu.queue, &[], (8, 8));
        drop(renderer);
        let _ = gpu.device.poll(wgpu::PollType::wait_indefinitely());
        assert!(
            released.load(Ordering::SeqCst),
            "{label}: IOSurface release callback must fire after eviction and GPU completion"
        );
    };

    if let Some(gpu) = Gpu::headless_wgpu() {
        check_on(gpu, "wgpu-hal");
    }
    #[cfg(feature = "metal-backend")]
    if let Some(gpu) = Gpu::try_new(rune_gpu::metal::instance()) {
        check_on(gpu, "native-metal");
    }
}