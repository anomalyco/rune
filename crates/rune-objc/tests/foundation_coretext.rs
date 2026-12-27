//! Apple-only integration tests for optional `Foundation`, `CoreVideo`, and
//! `CoreText` bindings in `rune-objc`.

#![cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#![allow(unsafe_code)]

#[cfg(any(feature = "foundation", feature = "core-video", feature = "core-text",))]
fn assert_ref_type<T: rune_objc::RefType>() {}

#[test]
fn cf_extra_types_and_affine_transform() {
    use core::mem::size_of;
    use rune_objc::{
        CFAttributedString, CFDictionary, CFError, CFNumber, CFSet, CFString, CFURL,
        CFURLPathStyle, CGAffineTransform, CGFloat,
    };

    assert_eq!(size_of::<CGAffineTransform>(), 6 * size_of::<CGFloat>());
    assert_eq!(CGAffineTransform::IDENTITY.a, 1.0);
    assert_eq!(CGAffineTransform::IDENTITY.d, 1.0);
    assert_eq!(CGAffineTransform::IDENTITY.tx, 0.0);

    assert_ne!(CFURL::cf_type_id(), 0);
    assert_ne!(CFAttributedString::cf_type_id(), 0);
    assert_ne!(CFSet::cf_type_id(), 0);
    assert_ne!(CFError::cf_type_id(), 0);

    let path = CFString::from_str("/tmp/rune-objc-test");
    let url = CFURL::with_file_system_path(&path, CFURLPathStyle::CFURLPOSIXPathStyle, false)
        .expect("CFURL::with_file_system_path");
    assert_eq!(
        url.copy_file_system_path(CFURLPathStyle::CFURLPOSIXPathStyle)
            .map(|s| s.to_string_utf8())
            .as_deref(),
        Some("/tmp/rune-objc-test")
    );

    let key = CFString::from_str("k");
    let num = CFNumber::from_cgfloat(14.5);
    assert_eq!(num.to_cgfloat(), Some(14.5));
    let f32_num = CFNumber::from_f32(2.25);
    assert_eq!(f32_num.to_f32(), Some(2.25));

    // SAFETY: `key` and `num` are live CoreFoundation objects.
    let attrs = unsafe { CFDictionary::from_pairs(&[key.as_type_ref()], &[num.as_type_ref()]) };
    let text = CFString::from_str("hello");
    // SAFETY: `text` and `attrs` are valid CoreFoundation objects with a `CFString` key.
    let attr_str = unsafe { CFAttributedString::create(&text, Some(&attrs)) }
        .expect("CFAttributedString::create");
    assert_eq!(attr_str.len(), 5);
    assert_eq!(
        attr_str.string().map(|s| s.to_string_utf8()).as_deref(),
        Some("hello")
    );

    // SAFETY: `key` is a live `CFString` pointer.
    let set = unsafe { CFSet::from_ptrs(&[key.as_type_ref()]) };
    assert_eq!(set.len(), 1);
    // SAFETY: `key` matches `kCFTypeSetCallBacks`.
    assert!(unsafe { set.contains(key.as_type_ref()) });
}

#[cfg(feature = "foundation")]
#[test]
fn foundation_abi_and_core_objects() {
    use core::mem::size_of;
    use core::ptr::NonNull;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use rune_objc::foundation::{
        NSArray, NSAttributedString, NSBundle, NSCoder, NSData, NSDate, NSDecodingFailurePolicy,
        NSDictionary, NSEdgeInsets, NSError, NSItemProvider, NSItemProviderFileOptions,
        NSItemProviderRepresentationVisibility, NSJSONSerialization, NSJSONWritingOptions,
        NSKeyValueChangeNewKey, NSKeyValueObservingOptions, NSKeyedArchiver, NSKeyedUnarchiver,
        NSLocale, NSLocalizedDescriptionKey, NSMutableArray, NSMutableAttributedString,
        NSMutableDictionary, NSMutableSet, NSNotFound, NSNotification, NSNotificationCenter,
        NSNull, NSNumber, NSObject, NSOperatingSystemVersion, NSOperationQueue, NSProcessInfo,
        NSProcessInfoThermalState, NSRectEdge, NSSet, NSString, NSThread, NSURL, NSURLComponents,
        NSUTF8StringEncoding, NSUserDefaults, NSValue,
    };
    use rune_objc::{CGFloat, NSInteger, NSRange, RcBlock, Retained, autoreleasepool, class};

    assert_ref_type::<NSObject>();
    assert_ref_type::<NSNull>();
    assert_ref_type::<NSValue>();
    assert_ref_type::<NSNumber>();
    assert_ref_type::<NSData>();
    assert_ref_type::<NSDate>();
    assert_ref_type::<NSError>();
    assert_ref_type::<NSArray>();
    assert_ref_type::<NSMutableArray>();
    assert_ref_type::<NSDictionary>();
    assert_ref_type::<NSMutableDictionary>();
    assert_ref_type::<NSSet>();
    assert_ref_type::<NSMutableSet>();
    assert_ref_type::<NSAttributedString>();
    assert_ref_type::<NSMutableAttributedString>();
    assert_ref_type::<NSURL>();
    assert_ref_type::<NSURLComponents>();
    assert_ref_type::<NSNotification>();
    assert_ref_type::<NSNotificationCenter>();
    assert_ref_type::<NSOperationQueue>();
    assert_ref_type::<NSProcessInfo>();
    assert_ref_type::<NSUserDefaults>();
    assert_ref_type::<NSBundle>();
    assert_ref_type::<NSLocale>();
    assert_ref_type::<NSThread>();
    assert_ref_type::<NSCoder>();
    assert_ref_type::<NSKeyedArchiver>();
    assert_ref_type::<NSKeyedUnarchiver>();
    assert_ref_type::<NSItemProvider>();

    assert_eq!(NSNotFound, NSInteger::MAX);
    assert_eq!(NSUTF8StringEncoding, 4);
    assert_eq!(size_of::<NSEdgeInsets>(), 4 * size_of::<CGFloat>());
    assert_eq!(
        size_of::<NSOperatingSystemVersion>(),
        3 * size_of::<NSInteger>()
    );
    assert_eq!(NSRectEdge::MinY.0, 1);
    assert_eq!(NSKeyValueObservingOptions::New.bits(), 1);
    assert_eq!(NSKeyValueObservingOptions::Initial.bits(), 4);
    assert_eq!(NSProcessInfoThermalState::Critical.0, 3);
    assert_eq!(NSJSONWritingOptions::SortedKeys.bits(), 2);
    assert_eq!(NSDecodingFailurePolicy::SetErrorAndReturn.0, 1);
    assert_eq!(NSItemProviderRepresentationVisibility::All.0, 0);
    assert_eq!(NSItemProviderFileOptions::OpenInPlace.bits(), 1);

    autoreleasepool(|| {
        // SAFETY: Foundation exports non-null `NSString *` globals.
        unsafe {
            assert!(!NSKeyValueChangeNewKey.is_null());
            assert!(!NSLocalizedDescriptionKey.is_null());
        }

        let obj = NSObject::new();
        assert!(obj.is_kind_of_class(class!(NSObject)));
        assert!(obj.is_equal(Some(obj.as_any_object())));
        let _null = NSNull::null();

        let s = NSString::from_str("hello");
        assert_eq!(s.length(), 5);
        let appended = s.string_by_appending(&NSString::from_str(" world"));
        assert_eq!(appended.to_string_utf8(), "hello world");
        assert_eq!(
            appended
                .substring_to_index(5)
                .map(|p| p.to_string_utf8())
                .as_deref(),
            Some("hello")
        );
        assert!(appended.substring_to_index(99).is_none());

        let n = NSNumber::new_u64(42);
        assert_eq!(n.unsigned_long_long_value(), 42);
        assert!(NSNumber::new_bool(true).bool_value());
        assert_eq!(NSNumber::new_f64(3.5).cgfloat_value(), 3.5);

        let r = NSRange::new(2, 7);
        let rv = NSValue::with_range(r);
        assert_eq!(rv.get_range(), Some(r));
        assert!(rv.get_rect().is_none());

        #[cfg(target_os = "macos")]
        {
            use rune_objc::{NSPoint, NSRect, NSSize};
            let rect = NSRect::new(NSPoint::new(1.0, 2.0), NSSize::new(3.0, 4.0));
            let val = NSValue::with_rect(rect);
            assert_eq!(val.get_rect(), Some(rect));
        }

        let data = NSData::with_bytes(b"rune");
        assert_eq!(data.len(), 4);
        assert_eq!(data.to_vec(), b"rune");
        assert!(NSData::with_bytes(&[]).is_empty());

        let mut_arr = NSMutableArray::with_capacity(2);
        mut_arr.add_object(n.as_any_object());
        assert_eq!(mut_arr.count(), 1);
        assert!(mut_arr.object_at_index(0).is_some());
        assert!(mut_arr.object_at_index(1).is_none());

        let key = NSString::from_str("answer");
        // SAFETY: `key` and `n` are valid non-null objects and `NSString` is `NSCopying`.
        let dict = unsafe {
            NSDictionary::from_pairs(&[key.as_objc_ptr()], &[n.as_objc_ptr().cast_const()])
        };
        assert_eq!(dict.count(), 1);
        assert!(dict.object_for_str_key(&key).is_some());

        // SAFETY: `dict` holds only `NSString` keys and `NSNumber` values.
        assert!(unsafe { NSJSONSerialization::is_valid_json_object(dict.as_any_object()) });
        // SAFETY: Verified valid JSON object above.
        let json = unsafe {
            NSJSONSerialization::data_with_json_object(
                dict.as_any_object(),
                NSJSONWritingOptions::empty(),
            )
        }
        .expect("JSON serialization");
        assert_eq!(json.to_vec(), br#"{"answer":42}"#);

        let set = NSMutableSet::with_capacity(1);
        set.add_object(n.as_any_object());
        assert_eq!(set.count(), 1);
        assert!(set.contains_object(n.as_any_object()));

        let attr = NSAttributedString::from_nsstring(&s);
        assert_eq!(attr.length(), 5);
        assert_eq!(attr.string().to_string_utf8(), "hello");
        let mattr = NSMutableAttributedString::from_attributed_string(&attr);
        assert_eq!(mattr.length(), 5);

        // SAFETY: `NSLocalizedDescriptionKey` is a static `NSString *`; `s` is valid.
        let user_info =
            unsafe { NSDictionary::from_pairs(&[NSLocalizedDescriptionKey], &[s.as_objc_ptr()]) };
        // SAFETY: `user_info` uses a valid Foundation error user-info key and `NSString` value.
        let err = unsafe {
            NSError::with_domain_code_user_info(
                &NSString::from_str("RuneTest"),
                -7,
                Some(&user_info),
            )
        };
        assert_eq!(err.code(), -7);
        assert_eq!(err.domain().to_string_utf8(), "RuneTest");
        assert_eq!(err.localized_description().to_string_utf8(), "hello");

        let url = NSURL::with_string(&NSString::from_str("https://example.com:8443/a/b.txt"))
            .expect("NSURL");
        assert!(!url.is_file_url());
        assert_eq!(
            url.scheme().map(|v| v.to_string_utf8()).as_deref(),
            Some("https")
        );
        assert_eq!(
            url.host().map(|v| v.to_string_utf8()).as_deref(),
            Some("example.com")
        );
        assert_eq!(url.port().map(|p| p.int_value()), Some(8443));
        assert_eq!(
            url.path().map(|v| v.to_string_utf8()).as_deref(),
            Some("/a/b.txt")
        );
        assert_eq!(
            NSURLComponents::with_string(&NSString::from_str("https://example.com/"))
                .and_then(|c| c.url())
                .and_then(|u| u.host())
                .map(|h| h.to_string_utf8())
                .as_deref(),
            Some("example.com")
        );

        let _: fn(&NSString) -> Option<Retained<NSURL>> = NSURL::file_url_with_path;
        let _: fn(&NSString, bool) -> Option<Retained<NSURL>> =
            NSURL::file_url_with_path_is_directory;

        let empty = NSString::from_str("");
        assert!(NSURL::file_url_with_path(&empty).is_none());
        assert!(NSURL::file_url_with_path_is_directory(&empty, false).is_none());
        assert!(NSURL::file_url_with_path_is_directory(&empty, true).is_none());

        let file_url = NSURL::file_url_with_path(&NSString::from_str("/tmp"))
            .expect("NSURL::file_url_with_path");
        assert!(file_url.is_file_url());

        let dir_url = NSURL::file_url_with_path_is_directory(&NSString::from_str("/tmp"), true)
            .expect("NSURL::file_url_with_path_is_directory");
        assert!(dir_url.is_file_url());

        let center = NSNotificationCenter::new();
        let note_name = NSString::from_str("RuneObjcTestNote");
        let hits = Arc::new(AtomicUsize::new(0));
        let hits_clone = Arc::clone(&hits);
        let block = RcBlock::new(move |_note: NonNull<NSNotification>| {
            hits_clone.fetch_add(1, Ordering::SeqCst);
        });
        // SAFETY: `block` captures only `'static + Send + Sync` `Arc<AtomicUsize>`, and we
        // remove the token immediately after posting on the current thread.
        let token = unsafe { center.add_observer_for_name(Some(&note_name), None, None, &block) };
        // SAFETY: Posting on a private notification center with no `userInfo`.
        unsafe {
            center.post_notification_name(&note_name, None, None);
        }
        assert_eq!(hits.load(Ordering::SeqCst), 1);
        center.remove_observer(&token);

        let info = NSProcessInfo::process_info();
        assert!(!info.process_name().is_empty());
        assert!(info.system_uptime() >= 0.0);
        let _ = info.thermal_state();
        let _ = info.is_low_power_mode_enabled();
        let _ = info.operating_system_version();

        let _ = NSUserDefaults::standard_user_defaults();
        let _ = NSBundle::main_bundle().bundle_path();
        assert!(!NSLocale::preferred_languages().is_empty());
        assert!(NSDate::now().time_interval_since_1970() > 0.0);
        let _ = NSThread::is_main_thread();
        let _ = NSOperationQueue::main_queue();

        let archiver = NSKeyedArchiver::new_requiring_secure_coding(true);
        assert!(archiver.requires_secure_coding());
        archiver.finish_encoding();
        let archived = archiver.encoded_data();
        assert!(!archived.is_empty());
        let unarchiver =
            NSKeyedUnarchiver::for_reading_from_data(&archived).expect("NSKeyedUnarchiver");
        unarchiver.set_decoding_failure_policy(NSDecodingFailurePolicy::SetErrorAndReturn);
        assert_eq!(
            unarchiver.decoding_failure_policy(),
            NSDecodingFailurePolicy::SetErrorAndReturn
        );
        unarchiver.finish_decoding();

        let provider = NSItemProvider::new();
        provider.set_suggested_name(Some(&NSString::from_str("demo.txt")));
        assert_eq!(
            provider
                .suggested_name()
                .map(|n| n.to_string_utf8())
                .as_deref(),
            Some("demo.txt")
        );
    });
}

#[cfg(feature = "core-video")]
#[test]
fn core_video_abi_and_pixel_buffer() {
    use core::mem::size_of;

    use rune_objc::core_video::{
        CVAttachmentMode, CVBuffer, CVImageBuffer, CVPixelBuffer, CVPixelBufferLockFlags,
        CVSMPTETime, CVTime, CVTimeFlags, CVTimeStamp, CVTimeStampFlags, current_host_time,
        host_clock_frequency, kCVImageBufferColorPrimaries_ITU_R_709_2,
        kCVImageBufferColorPrimariesKey, kCVPixelFormatType_32BGRA,
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange, kCVReturnSuccess,
    };

    assert_ref_type::<CVBuffer>();
    assert_ref_type::<CVImageBuffer>();
    assert_ref_type::<CVPixelBuffer>();
    assert_eq!(size_of::<CVSMPTETime>(), 24);
    assert_eq!(size_of::<CVTime>(), 16);
    assert_eq!(size_of::<CVTimeStamp>(), 80);
    assert_eq!(CVTimeFlags::IsIndefinite.bits(), 1);
    assert_eq!(CVTimeStampFlags::HostTimeValid.bits(), 2);
    assert_eq!(CVAttachmentMode::ShouldPropagate.0, 1);
    assert_eq!(CVPixelBufferLockFlags::ReadOnly.bits(), 1);
    assert_eq!(kCVPixelFormatType_32BGRA, u32::from_be_bytes(*b"BGRA"));
    assert_eq!(
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
        u32::from_be_bytes(*b"420v")
    );
    assert_eq!(kCVReturnSuccess, 0);
    assert_ne!(CVPixelBuffer::cf_type_id(), 0);
    assert!(current_host_time() > 0);
    assert!(host_clock_frequency() > 0.0);

    // SAFETY: No attributes dictionary (`None`).
    let pb = unsafe { CVPixelBuffer::create(8, 4, kCVPixelFormatType_32BGRA, None) }
        .expect("CVPixelBuffer::create");
    assert_eq!(pb.width(), 8);
    assert_eq!(pb.height(), 4);
    assert_eq!(pb.pixel_format_type(), kCVPixelFormatType_32BGRA);
    assert!(!pb.is_planar());
    assert_eq!(pb.width_of_plane(0), None);
    assert_eq!(pb.height_of_plane(0), None);
    assert_eq!(pb.bytes_per_row_of_plane(0), None);
    let _: &CVImageBuffer = pb.as_image_buffer();
    let _: &CVBuffer = pb.as_buffer();

    // SAFETY: Paired lock/unlock with matching `ReadOnly` flag; `base_address` and
    // `base_address_of_plane` are only called while locked.
    unsafe {
        assert_eq!(
            pb.lock_base_address(CVPixelBufferLockFlags::ReadOnly),
            kCVReturnSuccess
        );
        assert!(!pb.base_address().is_null());
        assert!(pb.base_address_of_plane(0).is_null());
        assert_eq!(
            pb.unlock_base_address(CVPixelBufferLockFlags::ReadOnly),
            kCVReturnSuccess
        );
    }

    // SAFETY: Both `kCVImageBuffer*` globals are immutable static `CFStringRef` constants.
    unsafe {
        pb.set_attachment(
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2.cast(),
            CVAttachmentMode::ShouldPropagate,
        );
        let mut mode = CVAttachmentMode::ShouldNotPropagate;
        let attached = pb.copy_attachment(kCVImageBufferColorPrimariesKey, Some(&mut mode));
        assert!(attached.is_some());
        assert_eq!(mode, CVAttachmentMode::ShouldPropagate);
    }

    #[cfg(target_os = "macos")]
    {
        use rune_objc::core_video::CVDisplayLink;
        assert_ref_type::<CVDisplayLink>();
        assert_ne!(CVDisplayLink::cf_type_id(), 0);
        if let Ok(link) = CVDisplayLink::create_with_active_cg_displays() {
            assert!(!link.is_running());
            let _ = link.nominal_output_video_refresh_period();
        }
    }
}

#[cfg(all(feature = "core-video", feature = "io-surface"))]
#[test]
fn core_video_iosurface_bridge() {
    use rune_objc::CFDictionary;
    use rune_objc::core_video::{
        CVPixelBuffer, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelFormatType_32BGRA,
    };

    // SAFETY: Empty dictionary requires no element pointers.
    let empty = unsafe { CFDictionary::from_pairs(&[], &[]) };
    // SAFETY: `kCVPixelBufferIOSurfacePropertiesKey` expects a `CFDictionary`.
    let attrs = unsafe {
        CFDictionary::from_pairs(
            &[kCVPixelBufferIOSurfacePropertiesKey.cast()],
            &[empty.as_type_ref()],
        )
    };
    // SAFETY: `attrs` contains a valid `kCVPixelBufferIOSurfacePropertiesKey` dictionary.
    if let Ok(pb) = unsafe { CVPixelBuffer::create(8, 4, kCVPixelFormatType_32BGRA, Some(&attrs)) }
    {
        if let Some(surface) = pb.iosurface() {
            assert_eq!(surface.width(), 8);
            assert_eq!(surface.height(), 4);
        }
    }
}

#[cfg(feature = "core-text")]
#[test]
fn core_text_font_line_and_typesetter() {
    use rune_objc::core_text::{
        CTFont, CTFontCollection, CTFontDescriptor, CTFontManagerScope, CTFontOrientation,
        CTFontSymbolicTraits, CTFontUIFontType, CTLine, CTRun, CTRunStatus, CTTypesetter,
        kCTFontAttributeName,
    };
    use rune_objc::{CFAttributedString, CFDictionary, CFIndex, CFRange, CFString};

    assert_ref_type::<CTFont>();
    assert_ref_type::<CTFontDescriptor>();
    assert_ref_type::<CTFontCollection>();
    assert_ref_type::<CTLine>();
    assert_ref_type::<CTRun>();
    assert_ref_type::<CTTypesetter>();

    assert_eq!(CTFontUIFontType::System.0, 2);
    assert_eq!(CTFontOrientation::Default.0, 0);
    assert_eq!(CTFontSymbolicTraits::TraitItalic.bits(), 1);
    assert_eq!(CTFontSymbolicTraits::TraitBold.bits(), 2);
    assert_eq!(CTFontSymbolicTraits::TraitMonoSpace.bits(), 1 << 10);
    assert_eq!(CTFontManagerScope::Process.0, 1);
    assert_eq!(CTRunStatus::RightToLeft.bits(), 1);

    assert_ne!(CTFont::cf_type_id(), 0);
    assert_ne!(CTFontDescriptor::cf_type_id(), 0);
    assert_ne!(CTFontCollection::cf_type_id(), 0);
    assert_ne!(CTLine::cf_type_id(), 0);
    assert_ne!(CTRun::cf_type_id(), 0);
    assert_ne!(CTTypesetter::cf_type_id(), 0);

    let font = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 16.0, None)
        .expect("system UI font");
    assert_eq!(font.size(), 16.0);
    assert!(font.ascent() > 0.0);
    assert!(font.glyph_count() > 0);

    // SAFETY: Passing `None` skips language-array inspection.
    let _ = unsafe { font.copy_default_cascade_list_for_languages(None) };
    if let Some(desc) = font.copy_font_descriptor() {
        // SAFETY: Passing `None` skips mandatory-attribute-set inspection.
        let _ = unsafe { desc.matching_font_descriptor(None) };
    }

    let chars = [b'A' as u16];
    let mut glyphs = [0u16];
    assert!(font.glyphs_for_characters(&chars, &mut glyphs));
    let bounds = font.bounding_rects_for_glyphs(CTFontOrientation::Default, &glyphs, None);
    assert!(bounds.size.width > 0.0);

    // SAFETY: `kCTFontAttributeName` is a static `CFStringRef`; `font` is a valid `CTFont`.
    let attrs =
        unsafe { CFDictionary::from_pairs(&[kCTFontAttributeName.cast()], &[font.as_type_ref()]) };
    let text = CFString::from_str("Hello");
    // SAFETY: `text` and `attrs` are valid CoreFoundation objects.
    let attr_str =
        unsafe { CFAttributedString::create(&text, Some(&attrs)) }.expect("CFAttributedString");

    let typesetter = CTTypesetter::with_attributed_string(&attr_str).expect("CTTypesetter");
    // SAFETY: `0` is within `attr_str`'s UTF-16 length (5).
    let brk = unsafe { typesetter.suggest_line_break(0, 1000.0) };
    assert_eq!(brk, 5);
    // SAFETY: `0..brk` stays within `attr_str`'s UTF-16 length.
    let line = unsafe { typesetter.line(CFRange::new(0, brk)) }.expect("CTLine");
    assert_eq!(line.glyph_count(), 5);
    let mut ascent = 0.0;
    let width = line.typographic_bounds(Some(&mut ascent), None, None);
    assert!(width > 0.0 && ascent > 0.0);

    let runs = line.glyph_runs().expect("glyph_runs");
    assert!(!runs.is_empty());
    let run_ptr = runs.get_raw(0).expect("first run").cast::<CTRun>();
    // SAFETY: `CTLineGetGlyphRuns` returns `CTRun` elements alive while `runs` is held.
    let run = unsafe { &*run_ptr };
    let count = usize::try_from(run.glyph_count()).expect("non-negative glyph count");
    let mut run_glyphs = vec![0u16; count];
    let mut indices = vec![0 as CFIndex; count];
    run.glyphs(CFRange::new(0, 0), &mut run_glyphs);
    run.string_indices(CFRange::new(0, 0), &mut indices);
    assert!(run.attributes().is_some());
}

#[cfg(all(feature = "core-text", feature = "core-graphics"))]
#[test]
fn core_text_core_graphics_bridge() {
    use rune_objc::CGPoint;
    use rune_objc::core_graphics::{
        CGColorSpace, CGContext, CGFont, CGFontGetTypeID, CGImageAlphaInfo, CGPath, CGPathGetTypeID,
    };
    use rune_objc::core_text::{CTFont, CTFontUIFontType};

    assert_ref_type::<CGFont>();
    assert_ref_type::<CGPath>();
    // SAFETY: Always safe to call.
    unsafe {
        assert_ne!(CGFontGetTypeID(), 0);
        assert_ne!(CGPathGetTypeID(), 0);
    }

    let font = CTFont::new_ui_font_for_language(CTFontUIFontType::System, 16.0, None)
        .expect("system UI font");
    let (cg_font, _attrs) = font.copy_graphics_font();
    assert!(cg_font.is_some());

    let chars = [b'H' as u16];
    let mut glyphs = [0u16];
    assert!(font.glyphs_for_characters(&chars, &mut glyphs));
    let _path = font.create_path_for_glyph(glyphs[0], None);

    let space = CGColorSpace::new_device_gray().expect("DeviceGray");
    let mut pixels = vec![0u8; 32 * 32];
    // SAFETY: `pixels` is 32x32 8-bit grayscale and outlives `ctx`.
    let ctx = unsafe {
        CGContext::new_bitmap(
            pixels.as_mut_ptr().cast(),
            32,
            32,
            8,
            32,
            Some(&space),
            CGImageAlphaInfo::None.0,
        )
    }
    .expect("CGBitmapContext");
    font.draw_glyphs(&glyphs, &[CGPoint::new(4.0, 8.0)], &ctx);
}

#[cfg(all(feature = "core-video", feature = "core-graphics"))]
#[test]
fn core_video_core_graphics_bridge() {
    use rune_objc::core_video::{
        CVAttachmentMode, CVImageBuffer, CVPixelBuffer, kCVImageBufferColorPrimaries_ITU_R_709_2,
        kCVImageBufferColorPrimariesKey, kCVPixelFormatType_32BGRA,
    };

    // SAFETY: No attributes dictionary (`None`).
    let pb = unsafe { CVPixelBuffer::create(4, 4, kCVPixelFormatType_32BGRA, None) }
        .expect("CVPixelBuffer::create");
    // SAFETY: Static CoreVideo color-primary key and value.
    unsafe {
        pb.set_attachment(
            kCVImageBufferColorPrimariesKey,
            kCVImageBufferColorPrimaries_ITU_R_709_2.cast(),
            CVAttachmentMode::ShouldPropagate,
        );
    }
    let _ = pb.color_space();
    if let Some(atts) = pb.copy_attachments(CVAttachmentMode::ShouldPropagate) {
        // SAFETY: `atts` was returned directly by `CVBufferCopyAttachments`.
        let _ = unsafe { CVImageBuffer::create_color_space_from_attachments(&atts) };
    }
}

#[cfg(all(feature = "core-video", feature = "metal"))]
#[test]
fn core_video_metal_bridge() {
    use rune_objc::core_video::{
        CVMetalTexture, CVMetalTextureCache, OwnedCVMetalTexture, metal_texture_type_id,
    };

    assert_ref_type::<CVMetalTexture>();
    assert_ref_type::<CVMetalTextureCache>();
    assert_ne!(CVMetalTexture::cf_type_id(), 0);
    assert_ne!(CVMetalTextureCache::cf_type_id(), 0);
    assert_eq!(CVMetalTexture::cf_type_id(), metal_texture_type_id());
    let _ = core::mem::size_of::<OwnedCVMetalTexture>();
}
