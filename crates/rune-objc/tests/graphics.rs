//! Apple-only integration tests for optional `CoreGraphics`, `IOSurface`,
//! `QuartzCore`, and `Metal` bindings in `rune-objc`.

#![cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#![allow(unsafe_code)]

#[cfg(any(
    feature = "core-graphics",
    feature = "io-surface",
    feature = "quartz-core",
    feature = "metal",
))]
fn assert_ref_type<T: rune_objc::RefType>() {}

#[cfg(feature = "core-graphics")]
#[test]
fn core_graphics_color_space_bitmap_and_image() {
    use core::mem::size_of;
    use core::ptr;
    use rune_objc::CFData;
    use rune_objc::core_graphics::{
        BooleanT, CGBitmapInfo, CGColor, CGColorRenderingIntent, CGColorSpace, CGColorSpaceModel,
        CGContext, CGDataProvider, CGError, CGFloat, CGImage, CGImageAlphaInfo,
        CGImageByteOrderInfo, kCGFloatingWindowLevel, kCGNormalWindowLevel,
    };

    assert_ref_type::<CGColorSpace>();
    assert_ref_type::<CGColor>();
    assert_ref_type::<CGDataProvider>();
    assert_ref_type::<CGImage>();
    assert_ref_type::<CGContext>();

    assert_eq!(size_of::<BooleanT>(), 4);
    assert_eq!(CGError::Success.0, 0);
    assert_eq!(CGError::Failure.0, 1000);
    assert_eq!(CGImageAlphaInfo::PremultipliedFirst.0, 2);
    assert_eq!(CGImageByteOrderInfo::Order32Little.0, 0x2000);
    assert_eq!(kCGNormalWindowLevel, 0);
    assert_eq!(kCGFloatingWindowLevel, 3);

    let srgb = CGColorSpace::srgb().expect("sRGB CGColorSpace");
    assert_eq!(srgb.model(), CGColorSpaceModel::RGB);
    assert_eq!(srgb.number_of_components(), 3);
    assert_eq!(
        srgb.name().map(|n| n.to_string()),
        Some("kCGColorSpaceSRGB".to_owned())
    );
    assert!(!srgb.is_wide_gamut_rgb());

    let p3 = CGColorSpace::display_p3().expect("Display P3 CGColorSpace");
    assert!(p3.is_wide_gamut_rgb());

    let gray = CGColorSpace::new_device_gray().expect("DeviceGray");
    assert_eq!(gray.model(), CGColorSpaceModel::Monochrome);

    let comps: [CGFloat; 4] = [0.25, 0.5, 0.75, 1.0];
    // SAFETY: `comps` has 4 `CGFloat`s matching sRGB + alpha.
    let color = unsafe { CGColor::new(Some(&srgb), comps.as_ptr()) }.expect("CGColor");
    assert_eq!(color.number_of_components(), 4);
    assert!(color.equal_to_color(&color));

    let mut pixels = vec![0u8; 4 * 4 * 4];
    // SAFETY: `pixels` stays alive until `ctx` is dropped at the end of the block.
    let img_from_ctx = {
        let ctx = unsafe {
            CGContext::new_bitmap(
                pixels.as_mut_ptr().cast(),
                4,
                4,
                8,
                16,
                Some(&srgb),
                CGImageAlphaInfo::PremultipliedLast.0,
            )
        }
        .expect("CGBitmapContext");
        ctx.set_should_antialias(true);
        ctx.set_allows_font_smoothing(true);
        ctx.set_should_smooth_fonts(true);
        ctx.create_image().expect("CGBitmapContextCreateImage")
    };
    assert_eq!(img_from_ctx.width(), 4);
    assert_eq!(img_from_ctx.height(), 4);

    let cf_data = CFData::from_bytes(&pixels);
    let provider = CGDataProvider::with_cf_data(&cf_data).expect("CGDataProvider");
    let info = CGBitmapInfo(
        CGImageAlphaInfo::PremultipliedFirst.0 | CGImageByteOrderInfo::Order32Little.0,
    );
    // SAFETY: `cf_data` contains 4 * 16 bytes matching the image layout; `decode` is null.
    let img = unsafe {
        CGImage::new(
            4,
            4,
            8,
            32,
            16,
            Some(&srgb),
            info,
            Some(&provider),
            ptr::null(),
            false,
            CGColorRenderingIntent::RenderingIntentDefault,
        )
    }
    .expect("CGImageCreate");
    assert_eq!(img.width(), 4);
    assert_eq!(img.bytes_per_row(), 16);
}

#[cfg(feature = "io-surface")]
#[test]
fn io_surface_create_lock_and_query() {
    use core::ptr;
    use rune_objc::io_surface::{
        IOSurface, IOSurfaceLockOptions, kIOSurfaceBytesPerElement, kIOSurfaceHeight,
        kIOSurfacePixelFormat, kIOSurfaceWidth,
    };
    use rune_objc::{CFDictionary, CFNumber};

    assert_ref_type::<IOSurface>();
    assert_ne!(IOSurface::cf_type_id(), 0);
    assert_eq!(IOSurfaceLockOptions::ReadOnly.bits(), 1);
    assert_eq!(IOSurfaceLockOptions::AvoidSync.bits(), 2);

    let w = CFNumber::from_i32(8);
    let h = CFNumber::from_i32(4);
    let bpe = CFNumber::from_i32(4);
    let fmt = CFNumber::from_i32(i32::from_be_bytes(*b"BGRA"));
    // SAFETY: `kIOSurface*` keys are immutable `CFStringRef` constants; values are `CFNumberRef`.
    let props = unsafe {
        CFDictionary::from_pairs(
            &[
                kIOSurfaceWidth.cast(),
                kIOSurfaceHeight.cast(),
                kIOSurfaceBytesPerElement.cast(),
                kIOSurfacePixelFormat.cast(),
            ],
            &[
                w.as_type_ref(),
                h.as_type_ref(),
                bpe.as_type_ref(),
                fmt.as_type_ref(),
            ],
        )
    };
    // SAFETY: `props` contains valid `kIOSurface*` keys and `CFNumber` values.
    if let Some(surface) = unsafe { IOSurface::create(&props) } {
        assert_eq!(surface.width(), 8);
        assert_eq!(surface.height(), 4);
        assert_eq!(surface.bytes_per_element(), 4);
        assert_eq!(surface.pixel_format(), u32::from_be_bytes(*b"BGRA"));
        // SAFETY: Paired lock/unlock with matching `ReadOnly` option.
        unsafe {
            assert_eq!(
                surface.lock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut()),
                0
            );
            assert!(!surface.base_address().is_null());
            assert_eq!(
                surface.unlock(IOSurfaceLockOptions::ReadOnly, ptr::null_mut()),
                0
            );
        }
    }
}

#[cfg(feature = "quartz-core")]
#[test]
fn quartz_core_layers_and_transaction() {
    use core::mem::size_of;
    use rune_objc::quartz_core::{
        CAAutoresizingMask, CACornerMask, CAEDRMetadata, CAFrameRateRange, CALayer,
        CAMetalDrawable, CAMetalLayer, CATransaction, current_media_time,
    };
    use rune_objc::{CGPoint, CGRect, CGSize};

    assert_ref_type::<CALayer>();
    assert_ref_type::<CAMetalLayer>();
    assert_ref_type::<CAMetalDrawable>();
    assert_ref_type::<CAEDRMetadata>();
    assert_eq!(size_of::<CAFrameRateRange>(), 12);
    assert_eq!(
        (CAAutoresizingMask::LayerWidthSizable | CAAutoresizingMask::LayerHeightSizable).bits(),
        18
    );
    assert_eq!(CACornerMask::LayerMaxXMaxYCorner.bits(), 8);
    assert!(current_media_time() > 0.0);

    CATransaction::begin();
    CATransaction::set_disable_actions(true);
    assert!(CATransaction::disable_actions());

    let root = CALayer::new();
    let metal = CAMetalLayer::new();
    let bounds = CGRect::new(CGPoint::new(0.0, 0.0), CGSize::new(120.0, 80.0));
    root.set_bounds(bounds);
    metal.set_frame(bounds);
    metal.set_contents_scale(2.0);
    metal.set_opaque(false);
    metal.set_framebuffer_only(true);
    metal.set_drawable_size(CGSize::new(240.0, 160.0));
    root.add_sublayer(&metal);

    assert_eq!(root.bounds(), bounds);
    assert_eq!(metal.contents_scale(), 2.0);
    assert!(!metal.is_opaque());
    assert!(metal.framebuffer_only());
    assert_eq!(metal.drawable_size(), CGSize::new(240.0, 160.0));
    assert!(metal.superlayer().is_some());
    metal.remove_from_superlayer();
    assert!(metal.superlayer().is_none());

    let _ = CAEDRMetadata::is_available();
    CATransaction::commit();
}

#[cfg(feature = "metal")]
#[test]
fn metal_abi_and_descriptors() {
    use core::mem::size_of;
    use rune_objc::metal::{
        MTLClearColor, MTLColorWriteMask, MTLCommandBufferStatus, MTLCompareFunction,
        MTLCounterDontSample, MTLCounterResultTimestamp, MTLCounterSampleBuffer,
        MTLCounterSampleBufferDescriptor, MTLDepthStencilDescriptor, MTLDevice, MTLGPUFamily,
        MTLLanguageVersion, MTLOrigin, MTLPipelineOption, MTLPixelFormat, MTLRegion,
        MTLRenderCommandEncoder, MTLRenderPassDescriptor, MTLRenderPipelineDescriptor,
        MTLResourceOptions, MTLSamplerDescriptor, MTLScissorRect, MTLSize, MTLTextureDescriptor,
        MTLTextureUsage, MTLVertexDescriptor, MTLVertexFormat, MTLViewport,
        MTLVisibilityResultMode,
    };
    use rune_objc::{NSString, NSUInteger};

    assert_ref_type::<MTLDevice>();
    let _: fn(&MTLCounterSampleBuffer) -> Option<NSString> = MTLCounterSampleBuffer::label;
    let _: fn(&MTLCounterSampleBufferDescriptor) -> Option<NSString> =
        MTLCounterSampleBufferDescriptor::label;
    assert_eq!(size_of::<MTLOrigin>(), 3 * size_of::<NSUInteger>());
    assert_eq!(size_of::<MTLSize>(), 3 * size_of::<NSUInteger>());
    assert_eq!(size_of::<MTLRegion>(), 6 * size_of::<NSUInteger>());
    assert_eq!(size_of::<MTLClearColor>(), 32);
    assert_eq!(size_of::<MTLViewport>(), 48);
    assert_eq!(size_of::<MTLScissorRect>(), 4 * size_of::<NSUInteger>());
    assert_eq!(size_of::<MTLCounterResultTimestamp>(), 8);
    assert_eq!(MTLCounterDontSample, NSUInteger::MAX);

    assert_eq!(MTLPixelFormat::RGBA8Unorm.0, 70);
    assert_eq!(MTLPixelFormat::BGRA8Unorm.0, 80);
    assert_eq!(MTLPixelFormat::BGR10_XR.0, 554);
    assert_eq!(MTLPixelFormat::BGR10_XR_sRGB.0, 555);
    assert_eq!(MTLPixelFormat::Depth32Float_Stencil8.0, 260);
    assert_eq!(MTLPixelFormat::X32_Stencil8.0, 261);
    assert_eq!(MTLVertexFormat::Float4.0, 31);
    assert_eq!(MTLVertexFormat::UChar4Normalized_BGRA.0, 42);
    assert_eq!(MTLVertexFormat::Half.0, 53);
    assert_eq!(MTLGPUFamily::Apple1.0, 1001);
    assert_eq!(MTLGPUFamily::Mac2.0, 2002);
    assert_eq!(MTLGPUFamily::Metal3.0, 5001);
    assert_eq!(MTLLanguageVersion::Version3_0.0, 3 << 16);
    assert_eq!(MTLCommandBufferStatus::Completed.0, 4);
    assert_eq!(MTLColorWriteMask::Red.bits(), 8);
    assert_eq!(MTLColorWriteMask::Alpha.bits(), 1);
    assert_eq!(MTLColorWriteMask::All.bits(), 0xf);
    assert_eq!(MTLResourceOptions::StorageModeShared.bits(), 0);
    assert_eq!(MTLResourceOptions::StorageModePrivate.bits(), 0x20);
    assert_eq!(MTLPipelineOption::FailOnBinaryArchiveMiss.bits(), 4);
    assert_eq!(
        (MTLTextureUsage::ShaderRead | MTLTextureUsage::RenderTarget).bits(),
        5
    );

    let tex = MTLTextureDescriptor::new();
    tex.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
    assert_eq!(tex.pixel_format(), MTLPixelFormat::RGBA8Unorm);
    tex.set_pixel_format(MTLPixelFormat::Invalid);
    assert_eq!(tex.pixel_format(), MTLPixelFormat::Invalid);

    // Compile-time safety contract checks for buffer/texture device constructors.
    let _: fn(
        &MTLDevice,
        NSUInteger,
        MTLResourceOptions,
    ) -> Option<rune_objc::Retained<rune_objc::metal::MTLBuffer>> =
        MTLDevice::new_buffer_with_length;
    let _: unsafe fn(
        &MTLDevice,
        &MTLTextureDescriptor,
    ) -> Option<rune_objc::Retained<rune_objc::metal::MTLTexture>> =
        MTLDevice::new_texture_with_descriptor;

    let _rp = MTLRenderPassDescriptor::new();
    let _pipe = MTLRenderPipelineDescriptor::new();
    let ds = MTLDepthStencilDescriptor::new();
    ds.set_depth_compare_function(MTLCompareFunction::Less);
    ds.set_depth_write_enabled(true);
    let _samp = MTLSamplerDescriptor::new();
    let _vtx = MTLVertexDescriptor::new();

    #[deny(unused_unsafe)]
    let _require_unsafe_visibility_mode =
        |enc: &MTLRenderCommandEncoder, mode: MTLVisibilityResultMode, offset: NSUInteger| {
            // SAFETY: Never invoked; compile-time check that `set_visibility_result_mode` is `unsafe`.
            unsafe { enc.set_visibility_result_mode(mode, offset) };
        };
}

#[cfg(feature = "metal")]
#[test]
fn metal_command_lifecycle_safety_signatures() {
    use rune_objc::metal::{
        MTLBlitCommandEncoder, MTLBlitPassDescriptor, MTLCommandBuffer, MTLCommandBufferStatus,
        MTLCommandEncoder, MTLComputeCommandEncoder, MTLComputePassDescriptor, MTLDrawable,
        MTLEvent, MTLRenderCommandEncoder, MTLRenderPassDescriptor,
    };

    // Each call sits in its own `unsafe` block under `#[deny(unused_unsafe)]`, so
    // reverting any lifecycle method back to safe `pub fn` fails compilation.
    #[deny(unused_unsafe)]
    #[allow(
        dead_code,
        clippy::too_many_arguments,
        clippy::undocumented_unsafe_blocks
    )]
    fn assert_lifecycle_methods_are_unsafe(
        cb: &MTLCommandBuffer,
        enc: &MTLCommandEncoder,
        blit: &MTLBlitCommandEncoder,
        compute: &MTLComputeCommandEncoder,
        render: &MTLRenderCommandEncoder,
        render_desc: &MTLRenderPassDescriptor,
        compute_desc: &MTLComputePassDescriptor,
        blit_desc: &MTLBlitPassDescriptor,
        event: &MTLEvent,
        drawable: &MTLDrawable,
    ) {
        let _ = unsafe { cb.render_command_encoder(render_desc) };
        let _ = unsafe { cb.compute_command_encoder() };
        let _ = unsafe { cb.compute_command_encoder_with_descriptor(compute_desc) };
        let _ = unsafe { cb.blit_command_encoder() };
        let _ = unsafe { cb.blit_command_encoder_with_descriptor(blit_desc) };
        unsafe { cb.encode_wait_for_event(event, 0) };
        unsafe { cb.encode_signal_event(event, 0) };
        unsafe { cb.present_drawable(drawable) };
        unsafe { cb.commit() };
        unsafe { cb.wait_until_scheduled() };
        unsafe { cb.wait_until_completed() };
        unsafe { enc.end_encoding() };
        unsafe { blit.end_encoding() };
        unsafe { compute.end_encoding() };
        unsafe { render.end_encoding() };
    }

    // Read-only inspection methods remain safe.
    let _: fn(&MTLCommandBuffer) -> MTLCommandBufferStatus = MTLCommandBuffer::status;
    let _: fn(&MTLCommandBuffer) -> Option<rune_objc::Retained<rune_objc::AnyObject>> =
        MTLCommandBuffer::error;
    let _ = assert_lifecycle_methods_are_unsafe;
}

#[cfg(all(feature = "metal", feature = "core-graphics"))]
#[test]
fn metal_device_enumeration() {
    use rune_objc::metal::{
        MTLCommandBufferStatus, copy_all_devices, create_system_default_device,
    };

    let all = copy_all_devices();
    if let Some(dev) = create_system_default_device() {
        assert!(!dev.name().to_string_utf8().is_empty());
        assert!(all.len() >= 1);

        if let Some(queue) = dev.new_command_queue()
            && let Some(cb) = queue.command_buffer()
        {
            assert_eq!(cb.status(), MTLCommandBufferStatus::NotEnqueued);
            assert!(cb.error().is_none());
            // SAFETY: `cb` is freshly created, uncommitted, and has no active encoder.
            if let Some(blit) = unsafe { cb.blit_command_encoder() } {
                // SAFETY: `blit` is active and ended once before committing `cb`.
                unsafe { blit.end_encoding() };
            }
            // SAFETY: `cb` is uncommitted and has no active encoders.
            unsafe { cb.commit() };
            // SAFETY: `cb` was committed above.
            unsafe { cb.wait_until_completed() };
            assert_eq!(cb.status(), MTLCommandBufferStatus::Completed);
            assert!(cb.error().is_none());
        }
    }
}

#[cfg(all(feature = "metal", feature = "core-graphics"))]
#[test]
fn metal_counter_sample_buffer_label_allows_default_nil() {
    use rune_objc::NSString;
    use rune_objc::metal::{
        MTLCounterSampleBufferDescriptor, MTLCounterSet, MTLStorageMode,
        create_system_default_device,
    };

    let Some(dev) = create_system_default_device() else {
        return;
    };
    let Some(sets) = dev.counter_sets() else {
        return;
    };
    let Some(first_raw) = sets.get_raw(0) else {
        return;
    };
    if first_raw.is_null() {
        return;
    }
    // SAFETY: `MTLDevice.counterSets` holds live `id<MTLCounterSet>` entries for the lifetime of `sets`.
    let first_set: &MTLCounterSet = unsafe { &*first_raw.cast::<MTLCounterSet>() };

    let desc = MTLCounterSampleBufferDescriptor::new();
    assert!(desc.label().is_none());
    desc.set_counter_set(Some(first_set));
    desc.set_storage_mode(MTLStorageMode::Shared);
    // SAFETY: 4 samples is within Metal counter sample buffer limits.
    unsafe { desc.set_sample_count(4) };

    if let Ok(buf) = dev.new_counter_sample_buffer(&desc) {
        assert!(buf.label().is_none());
    }

    let expected = NSString::from_str("rune-objc-counter-label");
    desc.set_label(Some(&expected));
    if let Ok(buf) = dev.new_counter_sample_buffer(&desc) {
        assert_eq!(
            buf.label().map(|s| s.to_string_utf8()),
            Some("rune-objc-counter-label".to_owned()),
        );
    }
}

#[cfg(all(feature = "metal", feature = "core-graphics"))]
#[test]
#[deny(unused_unsafe)]
fn metal_device_rejects_invalid_buffer_and_texture_inputs() {
    use rune_objc::metal::{
        MTLPixelFormat, MTLResourceOptions, MTLResourceStorageModeShift, MTLTextureDescriptor,
        create_system_default_device,
    };

    let Some(dev) = create_system_default_device() else {
        return;
    };

    assert!(
        dev.new_buffer_with_length(64, MTLResourceOptions::StorageModeMemoryless)
            .is_none()
    );
    assert!(
        dev.new_buffer_with_length(
            64,
            MTLResourceOptions::StorageModeMemoryless
                | MTLResourceOptions::CPUCacheModeWriteCombined,
        )
        .is_none()
    );
    assert!(
        dev.new_buffer_with_length(
            64,
            MTLResourceOptions::from_bits_retain(4 << MTLResourceStorageModeShift),
        )
        .is_none()
    );
    assert!(
        dev.new_buffer_with_length(0, MTLResourceOptions::StorageModeShared)
            .is_none()
    );
    assert!(
        dev.new_buffer_with_length(64, MTLResourceOptions::StorageModeShared)
            .is_some()
    );
    #[cfg(any(target_os = "macos", target_abi = "macabi"))]
    assert!(
        dev.new_buffer_with_length(64, MTLResourceOptions::StorageModeManaged)
            .is_some()
    );
    #[cfg(not(any(target_os = "macos", target_abi = "macabi")))]
    assert!(
        dev.new_buffer_with_length(64, MTLResourceOptions::StorageModeManaged)
            .is_none()
    );

    let td = MTLTextureDescriptor::new();
    td.set_pixel_format(MTLPixelFormat::Invalid);
    // SAFETY: `new_texture_with_descriptor` rejects `MTLPixelFormat::Invalid` before calling Metal.
    assert!(unsafe { dev.new_texture_with_descriptor(&td) }.is_none());

    td.set_pixel_format(MTLPixelFormat::RGBA8Unorm);
    // SAFETY: Default 1x1 RGBA8Unorm 2D texture descriptor is valid on every Metal device.
    assert!(unsafe { dev.new_texture_with_descriptor(&td) }.is_some());
}
