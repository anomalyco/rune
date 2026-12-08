#![allow(unsafe_code)]

use super::*;

fn set_matrix(buffer: &PixelBuffer, value: Option<&CFString>) {
    // SAFETY: `buffer.0` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferYCbCrMatrixKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.0.set_attachment(
                kCVImageBufferYCbCrMatrixKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.0.remove_attachment(kCVImageBufferYCbCrMatrixKey),
        }
    }
}

#[test]
fn ycbcr_matrix_5_and_6_map_to_bt601_and_other_codes_are_rejected() {
    let buffer = PixelBuffer::from_bytes(&synthetic(16, 16, 0)).unwrap();

    // Named CoreVideo constants keep their existing mappings.
    // SAFETY: both `kCVImageBufferYCbCrMatrix_*` statics are immutable CoreVideo constants.
    unsafe {
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_ITU_R_601_4));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt601);
        set_matrix(&buffer, Some(kCVImageBufferYCbCrMatrix_ITU_R_709_2));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt709);
    }

    // Unnamed code-point strings for H.264 / H.273 matrix_coefficients 5 (BT.470BG) and 6 (SMPTE 170M).
    for code in ["YCbCrMatrix#5", "YCbCrMatrix#6"] {
        let tag = CFString::from_str(code);
        set_matrix(&buffer, Some(&tag));
        assert_eq!(buffer.info().unwrap().2.matrix, Matrix::Bt601, "{code}");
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

    // Unsupported matrices (BT.2020, SMPTE 240M, FCC, unknown) stay rejected.
    // SAFETY: both `kCVImageBufferYCbCrMatrix_*` statics are immutable CoreVideo constants.
    unsafe {
        for value in [kCVImageBufferYCbCrMatrix_ITU_R_2020, kCVImageBufferYCbCrMatrix_SMPTE_240M_1995] {
            set_matrix(&buffer, Some(value));
            let err = buffer.info().unwrap_err();
            assert!(err.contains("unsupported YCbCr matrix"), "unexpected error: {err}");
        }
    }
    for code in ["YCbCrMatrix#4", "YCbCrMatrix#7", "YCbCrMatrix#9", "unknown"] {
        let tag = CFString::from_str(code);
        set_matrix(&buffer, Some(&tag));
        let err = buffer.info().unwrap_err();
        assert!(err.contains("unsupported YCbCr matrix"), "{code}: unexpected error: {err}");
    }
}

fn set_primaries(buffer: &PixelBuffer, value: Option<&CFString>) {
    // SAFETY: `buffer.0` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferColorPrimariesKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.0.set_attachment(
                kCVImageBufferColorPrimariesKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.0.remove_attachment(kCVImageBufferColorPrimariesKey),
        }
    }
}

#[test]
fn color_primaries_map_to_gamut_and_reject_unsupported_hdr() {
    // set_color() / info() round-trip both Srgb and DisplayP3 through PixelBuffer::from_bytes().
    for gamut in [ColorGamut::Srgb, ColorGamut::DisplayP3] {
        let mut frame = synthetic(16, 16, 0);
        frame.color.gamut = gamut;
        let pb = PixelBuffer::from_bytes(&frame).unwrap();
        assert_eq!(pb.info().unwrap().2.gamut, gamut, "round-trip {gamut:?}");
    }

    let buffer = PixelBuffer::from_bytes(&synthetic(16, 16, 0)).unwrap();

    // Absent attachment defaults to Srgb.
    set_primaries(&buffer, None);
    assert_eq!(buffer.info().unwrap().2.gamut, ColorGamut::Srgb);

    // Display P3 (P3-D65) maps to ColorGamut::DisplayP3 and flows through NativeSurface::push().
    // SAFETY: `kCVImageBufferColorPrimaries_P3_D65` is an immutable static CoreVideo constant.
    unsafe { set_primaries(&buffer, Some(kCVImageBufferColorPrimaries_P3_D65)) };
    assert_eq!(buffer.info().unwrap().2.gamut, ColorGamut::DisplayP3);
    let surface = NativeSurface::new();
    surface.push(buffer.clone(), 1).unwrap();
    assert_eq!(surface.latest().unwrap().color.gamut, ColorGamut::DisplayP3);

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

    // Unsupported primaries (BT.2020/HDR, DCI-P3, P22, unknown) are rejected.
    // SAFETY: these `kCVImageBufferColorPrimaries_*` statics are immutable CoreVideo constants.
    unsafe {
        for value in [
            kCVImageBufferColorPrimaries_ITU_R_2020,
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
    // SAFETY: `buffer.0` is a uniquely owned `CVPixelBuffer` and `kCVImageBufferTransferFunctionKey`
    // is an immutable static `CFString` constant.
    unsafe {
        match value {
            Some(v) => buffer.0.set_attachment(
                kCVImageBufferTransferFunctionKey,
                v.as_ref(),
                CVAttachmentMode::ShouldPropagate,
            ),
            None => buffer.0.remove_attachment(kCVImageBufferTransferFunctionKey),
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

        // PQ and HLG remain rejected (tracked separately in #4627).
        for hdr in [kCVImageBufferTransferFunction_SMPTE_ST_2084_PQ, kCVImageBufferTransferFunction_ITU_R_2100_HLG] {
            set_transfer(&pb, Some(hdr));
            let err = pb.info().unwrap_err();
            assert!(err.contains("unsupported transfer function"), "unexpected error: {err}");
        }

        // Display P3 primaries are accepted; BT.2020 stays rejected.
        set_transfer(&pb, Some(kCVImageBufferTransferFunction_Linear));
        set_primaries(&pb, Some(kCVImageBufferColorPrimaries_P3_D65));
        assert_eq!(pb.info().unwrap().2.gamut, ColorGamut::DisplayP3);
        set_primaries(&pb, Some(kCVImageBufferColorPrimaries_ITU_R_2020));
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

    // In-range linear 64RGBAHalf [0.5, 0.25, 0.75, 1.0] renders through SurfaceRenderer without
    // applying an SDR decode curve (unclamped HDR shader support in video.wgsl is tracked in #4627).
    let sdr_linear = [0x3800u16, 0x3400, 0x3a00, 0x3c00];
    let raw_render = create_raw_iosurface_pixel_buffer(8, 8, kCVPixelFormatType_64RGBAHalf, Some(sdr_linear));
    // SAFETY: `raw_render` writes are finished and immutable while drawn.
    let render_pb = unsafe { PixelBuffer::from_raw(CFRetained::as_ptr(&raw_render).as_ptr().cast()) }.unwrap();
    surface.push(render_pb, 44).unwrap();
    let mut renderer = SurfaceRenderer::new(&gpu.device, wgpu::TextureFormat::Rgba16Float);
    let draw = super::super::gpu_tests::draw(&surface, [0.0, 0.0, 8.0, 8.0]);
    let bytes = super::super::transfer_tests::render_into(&gpu, &mut renderer, &[draw], (8, 8), wgpu::TextureFormat::Rgba16Float);
    let rendered = super::super::transfer_tests::pixel_f16(&bytes, 8, 4, 4);
    let want_lin = [0.5f32, 0.25, 0.75, 1.0];
    for c in 0..4 {
        assert!(
            (rendered[c] - want_lin[c]).abs() < 1e-2,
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
