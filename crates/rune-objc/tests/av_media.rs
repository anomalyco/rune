//! Apple-only integration tests for optional `CoreMedia` and `AVFoundation`
//! bindings in `rune-objc`.

#![cfg(all(target_vendor = "apple", not(target_family = "wasm")))]
#![allow(unsafe_code)]

#[cfg(any(feature = "core-media", feature = "av-foundation"))]
fn assert_ref_type<T: rune_objc::RefType>() {}

#[cfg(feature = "av-foundation")]
fn is_main_thread() -> bool {
    unsafe extern "C" {
        fn pthread_main_np() -> core::ffi::c_int;
    }
    // SAFETY: `pthread_main_np` is exported by Apple's `libSystem` and has no preconditions.
    unsafe { pthread_main_np() != 0 }
}

#[cfg(feature = "core-media")]
#[test]
fn core_media_abi_time_and_format_description() {
    use core::mem::{align_of, size_of};
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};

    use rune_objc::core_media::{
        CMBlockBuffer, CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime,
        CMTimeFlags, CMTimeRange, CMTimeRoundingMethod, CMVideoDimensions, kCMBlockBufferNoErr,
        kCMFormatDescriptionColorPrimaries_DCI_P3, kCMFormatDescriptionColorPrimaries_ITU_R_2020,
        kCMFormatDescriptionColorPrimaries_P3_D65, kCMFormatDescriptionExtension_ColorPrimaries,
        kCMFormatDescriptionExtension_TransferFunction, kCMFormatDescriptionExtension_YCbCrMatrix,
        kCMMediaType_Audio, kCMMediaType_Video, kCMTimeIndefinite, kCMTimeInvalid,
        kCMTimeNegativeInfinity, kCMTimePositiveInfinity, kCMTimeRangeInvalid, kCMTimeRangeZero,
        kCMTimeZero,
    };
    use rune_objc::{CFDictionary, CFString, CfRef, autoreleasepool};

    assert_ref_type::<CMFormatDescription>();
    assert_ref_type::<CMSampleBuffer>();
    assert_ref_type::<CMBlockBuffer>();

    assert_eq!(size_of::<CMTime>(), 24);
    assert_eq!(align_of::<CMTime>(), 4);
    assert_eq!(size_of::<CMTimeRange>(), 48);
    assert_eq!(align_of::<CMTimeRange>(), 4);
    assert_eq!(size_of::<CMSampleTimingInfo>(), 72);
    assert_eq!(align_of::<CMSampleTimingInfo>(), 4);
    assert_eq!(size_of::<CMVideoDimensions>(), 8);
    assert_eq!(kCMBlockBufferNoErr, 0);
    assert_eq!(kCMMediaType_Video, u32::from_be_bytes(*b"vide"));
    assert_eq!(kCMMediaType_Audio, u32::from_be_bytes(*b"soun"));

    assert!(CMTime::ZERO.is_valid());
    assert!(CMTime::ZERO.is_numeric());
    assert!(CMTime::INVALID.is_invalid());
    assert!(!CMTime::INVALID.is_numeric());
    assert!(CMTime::INDEFINITE.is_indefinite());
    assert!(!CMTime::INDEFINITE.is_numeric());
    assert!(CMTime::POSITIVE_INFINITY.is_positive_infinity());
    assert!(CMTime::NEGATIVE_INFINITY.is_negative_infinity());

    let implied = CMTimeFlags::Valid | CMTimeFlags::Indefinite;
    assert!(implied.contains(CMTimeFlags::Valid));
    assert!(implied.intersects(CMTimeFlags::ImpliedValueFlagsMask));
    assert!(!CMTimeFlags::Valid.intersects(CMTimeFlags::ImpliedValueFlagsMask));

    // SAFETY: CoreMedia `kCMTime*` and `kCMTimeRange*` are immutable static globals.
    let (z, inv, indef, pos_inf, neg_inf, rz, rinv) = unsafe {
        (
            kCMTimeZero,
            kCMTimeInvalid,
            kCMTimeIndefinite,
            kCMTimePositiveInfinity,
            kCMTimeNegativeInfinity,
            kCMTimeRangeZero,
            kCMTimeRangeInvalid,
        )
    };
    assert_eq!(CMTime::ZERO.compare(z), 0);
    assert!(inv.is_invalid());
    assert!(indef.is_indefinite());
    assert!(pos_inf.is_positive_infinity());
    assert!(neg_inf.is_negative_infinity());
    assert!(rz.is_valid());
    assert!(rinv.is_invalid());

    let half_a = CMTime::make(1, 2);
    let half_b = CMTime::make(30, 60);
    assert_eq!(half_a.compare(half_b), 0);
    assert!((half_a.seconds() - 0.5).abs() < 1e-12);
    let scaled = half_a.convert_scale(600, CMTimeRoundingMethod::Default);
    let scaled_val = scaled.value;
    let scaled_ts = scaled.timescale;
    assert_eq!(scaled_val, 300);
    assert_eq!(scaled_ts, 600);

    let ep = CMTime::with_epoch(10, 10, 2);
    let ep_num = ep.epoch;
    assert_eq!(ep_num, 2);
    let from_sec = CMTime::with_seconds(1.25, 600_000);
    assert!((from_sec.seconds() - 1.25).abs() < 1e-6);

    let mut h1 = DefaultHasher::new();
    let mut h2 = DefaultHasher::new();
    half_a.hash(&mut h1);
    CMTime::make(1, 2).hash(&mut h2);
    assert_eq!(h1.finish(), h2.finish());
    assert_eq!(half_a, CMTime::make(1, 2));
    assert_ne!(half_a, half_b);
    assert!(format!("{half_a:?}").contains("CMTime"));

    let range = CMTimeRange::new(CMTime::make(1, 1), CMTime::make(2, 1));
    assert!(range.is_valid());
    assert_eq!(range.end().compare(CMTime::make(3, 1)), 0);
    assert!(range.contains_time(CMTime::make(2, 1)));
    assert!(!range.contains_time(CMTime::make(3, 1)));
    let range2 = CMTimeRange::from_time_to_time(CMTime::make(1, 1), CMTime::make(3, 1));
    assert!(range.equal(range2));

    let fmt_id = CMFormatDescription::cf_type_id();
    let sample_id = CMSampleBuffer::cf_type_id();
    let block_id = CMBlockBuffer::cf_type_id();
    assert_ne!(fmt_id, 0);
    assert_ne!(sample_id, 0);
    assert_ne!(block_id, 0);
    assert_ne!(fmt_id, sample_id);
    assert_ne!(fmt_id, block_id);
    assert_ne!(sample_id, block_id);

    autoreleasepool(|| {
        // SAFETY: CoreMedia extension keys/values are immutable static `CFStringRef` globals.
        let (key_prim, p3_d65, dci_p3, bt2020, key_tf, key_mat) = unsafe {
            (
                kCMFormatDescriptionExtension_ColorPrimaries,
                kCMFormatDescriptionColorPrimaries_P3_D65,
                kCMFormatDescriptionColorPrimaries_DCI_P3,
                kCMFormatDescriptionColorPrimaries_ITU_R_2020,
                kCMFormatDescriptionExtension_TransferFunction,
                kCMFormatDescriptionExtension_YCbCrMatrix,
            )
        };
        assert!(!key_prim.is_null());
        assert!(!p3_d65.is_null());
        assert!(!dci_p3.is_null());
        assert!(!bt2020.is_null());
        assert!(!key_tf.is_null());
        assert!(!key_mat.is_null());

        // SAFETY: `key_prim` and `p3_d65` are live immutable `CFStringRef` constants.
        let exts = unsafe { CFDictionary::from_pairs(&[key_prim.cast()], &[p3_d65.cast()]) };
        let lpcm = u32::from_be_bytes(*b"lpcm");
        // SAFETY: `exts` contains a valid `CFString` key and property-list `CFString` value.
        let desc = unsafe { CMFormatDescription::create(kCMMediaType_Audio, lpcm, Some(&exts)) }
            .expect("CMFormatDescription::create");
        assert_eq!(desc.media_type(), kCMMediaType_Audio);
        assert_eq!(desc.media_sub_type(), lpcm);
        assert!(desc.video_dimensions().is_none());
        assert!(desc.extensions().is_some());

        // SAFETY: `key_prim` is a valid non-null `CFStringRef`.
        let key_cf = unsafe { CfRef::from_get_rule(key_prim) }.expect("retain key_prim");
        // SAFETY: `p3_d65` is a valid non-null `CFStringRef`.
        let p3_cf = unsafe { CfRef::from_get_rule(p3_d65) }.expect("retain p3_d65");
        let got = desc.extension(&key_cf).expect("ColorPrimaries extension");
        assert!(got.cf_equal(&p3_cf));

        // SAFETY: `desc` is a valid `CMFormatDescription` CF object.
        let retained = unsafe { CMFormatDescription::retain_if_type(desc.as_type_ref()) };
        assert!(retained.is_some());
        let not_desc = CFString::from_str("nope");
        // SAFETY: `not_desc` is a valid `CFString` CF object.
        assert!(unsafe { CMFormatDescription::retain_if_type(not_desc.as_type_ref()) }.is_none());
        // SAFETY: `not_desc` is a valid `CFString` CF object.
        assert!(unsafe { CMSampleBuffer::retain_if_type(not_desc.as_type_ref()) }.is_none());
        // SAFETY: `not_desc` is a valid `CFString` CF object.
        assert!(unsafe { CMBlockBuffer::retain_if_type(not_desc.as_type_ref()) }.is_none());
    });
}

#[cfg(all(feature = "core-media", feature = "core-video"))]
#[test]
fn core_media_core_video_sample_buffer_roundtrip() {
    use rune_objc::core_media::{
        CMFormatDescription, CMSampleBuffer, CMSampleTimingInfo, CMTime, CMVideoDimensions,
        kCMMediaType_Video,
    };
    use rune_objc::core_video::{CVPixelBuffer, kCVPixelFormatType_32BGRA};
    use rune_objc::{CGSize, autoreleasepool};

    autoreleasepool(|| {
        let timing = CMSampleTimingInfo {
            duration: CMTime::make(1, 30),
            presentationTimeStamp: CMTime::make(2, 30),
            decodeTimeStamp: CMTime::INVALID,
        };

        // Sample 1: drop original `pb` and `fmt` before `sample`, then verify
        // `image_buffer()` survives independently as the sole remaining owner.
        // SAFETY: `attributes` is `None`.
        let pb1 = unsafe { CVPixelBuffer::create(4, 2, kCVPixelFormatType_32BGRA, None) }
            .expect("CVPixelBuffer::create");
        let fmt1 = CMFormatDescription::create_for_image_buffer(&pb1)
            .expect("CMFormatDescription::create_for_image_buffer");
        assert_eq!(fmt1.media_type(), kCMMediaType_Video);
        assert_eq!(fmt1.media_sub_type(), kCVPixelFormatType_32BGRA);
        assert_eq!(fmt1.video_dimensions(), Some(CMVideoDimensions::new(4, 2)));
        // SAFETY: `fmt1` was created directly from `pb1`.
        let sample1 =
            unsafe { CMSampleBuffer::create_ready_with_image_buffer(&pb1, &fmt1, &timing) }
                .expect("CMSampleBuffer::create_ready_with_image_buffer");
        drop(pb1);
        drop(fmt1);
        assert!(sample1.is_valid());
        assert!(sample1.data_is_ready());
        assert_eq!(sample1.num_samples(), 1);
        assert_eq!(
            sample1
                .presentation_time_stamp()
                .compare(CMTime::make(2, 30)),
            0
        );
        assert_eq!(sample1.duration().compare(CMTime::make(1, 30)), 0);
        assert!(sample1.decode_time_stamp().is_invalid());
        assert!(sample1.format_description().is_some());
        assert!(sample1.data_buffer().is_none());

        let img = sample1.image_buffer().expect("image_buffer");
        let img_dup = sample1.image_buffer().expect("image_buffer dup");
        assert!(img.cf_equal(&img_dup));
        drop(img_dup);
        drop(sample1);
        assert_eq!(img.type_id(), CVPixelBuffer::cf_type_id());
        assert_eq!(img.encoded_size(), CGSize::new(4.0, 2.0));
        drop(img);

        // Sample 2: verify `pixel_buffer()` survives independently after dropping
        // its original `pb`, `fmt`, and parent `sample` (no sibling `img` handle).
        // SAFETY: `attributes` is `None`.
        let pb2 = unsafe { CVPixelBuffer::create(4, 2, kCVPixelFormatType_32BGRA, None) }
            .expect("CVPixelBuffer::create");
        let fmt2 = CMFormatDescription::create_for_image_buffer(&pb2)
            .expect("CMFormatDescription::create_for_image_buffer");
        // SAFETY: `fmt2` was created directly from `pb2`.
        let sample2 =
            unsafe { CMSampleBuffer::create_ready_with_image_buffer(&pb2, &fmt2, &timing) }
                .expect("CMSampleBuffer::create_ready_with_image_buffer");
        drop(pb2);
        drop(fmt2);
        let pixel = sample2.pixel_buffer().expect("pixel_buffer");
        drop(sample2);
        assert_eq!(pixel.width(), 4);
        assert_eq!(pixel.height(), 2);
        assert_eq!(pixel.pixel_format_type(), kCVPixelFormatType_32BGRA);
        drop(pixel);
    });
}

#[cfg(feature = "av-foundation")]
#[test]
fn av_foundation_abi_and_live_objects() {
    #[cfg(not(target_os = "watchos"))]
    use rune_objc::av_foundation::{AVPlayerLayer, AVPlayerLooper};
    #[cfg(target_os = "macos")]
    use rune_objc::av_foundation::AVURLAssetShouldSupportAliasDataReferencesKey;
    use rune_objc::av_foundation::{
        AVAsset, AVAssetImageGenerator, AVAssetReader, AVAssetReaderOutput, AVAssetReaderStatus,
        AVAssetReaderTrackOutput, AVAssetReferenceRestrictions, AVAssetResourceLoader,
        AVAssetResourceLoadingContentInformationRequest, AVAssetResourceLoadingDataRequest,
        AVAssetResourceLoadingRequest, AVAssetTrack, AVAudioQuality, AVAudioSessionCategoryOptions,
        AVAudioSessionInterruptionOptions, AVAudioSessionInterruptionType,
        AVAudioSessionRouteChangeReason, AVAudioSessionSetActiveOptions, AVAuthorizationStatus,
        AVEncoderAudioQualityKey, AVFormatIDKey, AVLayerVideoGravityResize,
        AVLayerVideoGravityResizeAspect, AVLayerVideoGravityResizeAspectFill,
        AVLinearPCMBitDepthKey, AVLinearPCMIsBigEndianKey, AVLinearPCMIsFloatKey,
        AVLinearPCMIsNonInterleaved, AVMediaTypeAudio, AVMediaTypeMetadata, AVMediaTypeMuxed,
        AVMediaTypeSubtitle, AVMediaTypeText, AVMediaTypeVideo, AVNumberOfChannelsKey, AVPlayer,
        AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemDidPlayToEndTimeNotification,
        AVPlayerItemFailedToPlayToEndTimeErrorKey, AVPlayerItemFailedToPlayToEndTimeNotification,
        AVPlayerItemOutput, AVPlayerItemStatus, AVPlayerItemVideoOutput, AVPlayerLooperStatus,
        AVPlayerStatus, AVPlayerTimeControlStatus, AVQueuePlayer, AVSampleRateKey, AVURLAsset,
        AVURLAssetPreferPreciseDurationAndTimingKey, AVURLAssetReferenceRestrictionsKey,
    };
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    use rune_objc::av_foundation::{AVAudioRecorder, AVCaptureDevice};
    #[cfg(target_os = "ios")]
    use rune_objc::av_foundation::{
        AVAudioSession, AVAudioSessionCategoryPlayAndRecord, AVAudioSessionCategoryPlayback,
        AVAudioSessionInterruptionNotification, AVAudioSessionInterruptionOptionKey,
        AVAudioSessionInterruptionTypeKey, AVAudioSessionMediaServicesWereResetNotification,
        AVAudioSessionModeDefault, AVAudioSessionModeVoiceChat,
        AVAudioSessionRouteChangeNotification, AVAudioSessionRouteChangeReasonKey,
    };
    use rune_objc::{Retained, autoreleasepool};

    assert_ref_type::<AVAsset>();
    assert_ref_type::<AVURLAsset>();
    assert_ref_type::<AVAssetTrack>();
    assert_ref_type::<AVAssetImageGenerator>();
    assert_ref_type::<AVAssetReader>();
    assert_ref_type::<AVAssetReaderOutput>();
    assert_ref_type::<AVAssetReaderTrackOutput>();
    assert_ref_type::<AVAssetResourceLoader>();
    assert_ref_type::<AVAssetResourceLoadingRequest>();
    assert_ref_type::<AVAssetResourceLoadingContentInformationRequest>();
    assert_ref_type::<AVAssetResourceLoadingDataRequest>();
    assert_ref_type::<AVPlayer>();
    assert_ref_type::<AVQueuePlayer>();
    assert_ref_type::<AVPlayerItem>();
    assert_ref_type::<AVPlayerItemOutput>();
    assert_ref_type::<AVPlayerItemVideoOutput>();
    #[cfg(not(target_os = "watchos"))]
    {
        assert_ref_type::<AVPlayerLayer>();
        assert_ref_type::<AVPlayerLooper>();
    }
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        assert_ref_type::<AVCaptureDevice>();
        assert_ref_type::<AVAudioRecorder>();
    }
    #[cfg(target_os = "ios")]
    assert_ref_type::<AVAudioSession>();

    assert_eq!(AVAssetReferenceRestrictions::ForbidNone.bits(), 0);
    assert_eq!(AVAssetReferenceRestrictions::ForbidAll.bits(), 0xFFFF);
    assert!(
        AVAssetReferenceRestrictions::ForbidAll
            .intersects(AVAssetReferenceRestrictions::ForbidLocalReferenceToLocal)
    );
    assert_eq!(AVAssetReaderStatus::Failed.0, 3);
    assert_eq!(AVPlayerStatus::ReadyToPlay.0, 1);
    assert_eq!(AVPlayerTimeControlStatus::WaitingToPlayAtSpecifiedRate.0, 1);
    assert_eq!(AVPlayerTimeControlStatus::Playing.0, 2);
    assert_eq!(AVPlayerActionAtItemEnd::Pause.0, 1);
    assert_eq!(AVPlayerItemStatus::Failed.0, 2);
    assert_eq!(AVPlayerLooperStatus::Unknown.0, 0);
    assert_eq!(AVPlayerLooperStatus::Ready.0, 1);
    assert_eq!(AVPlayerLooperStatus::Failed.0, 2);
    assert_eq!(AVPlayerLooperStatus::Cancelled.0, 3);
    assert_eq!(AVAuthorizationStatus::Authorized.0, 3);
    assert_eq!(AVAudioQuality::High.0, 0x60);
    assert_eq!(
        AVAudioSessionSetActiveOptions::NotifyOthersOnDeactivation.bits(),
        1
    );
    assert_eq!(AVAudioSessionCategoryOptions::AllowBluetooth.bits(), 0x4);
    assert_eq!(AVAudioSessionCategoryOptions::DefaultToSpeaker.bits(), 0x8);
    assert_eq!(AVAudioSessionInterruptionType::Ended.0, 0);
    assert_eq!(AVAudioSessionInterruptionType::Began.0, 1);
    assert_eq!(AVAudioSessionInterruptionOptions::ShouldResume.bits(), 1);
    assert_eq!(
        AVAudioSessionRouteChangeReason::RouteConfigurationChange.0,
        8
    );

    // SAFETY: AVFoundation exports immutable `NSString *` globals.
    unsafe {
        for sym in [
            AVMediaTypeVideo,
            AVMediaTypeAudio,
            AVMediaTypeText,
            AVMediaTypeSubtitle,
            AVMediaTypeMetadata,
            AVMediaTypeMuxed,
            AVURLAssetPreferPreciseDurationAndTimingKey,
            AVURLAssetReferenceRestrictionsKey,
            AVPlayerItemDidPlayToEndTimeNotification,
            AVPlayerItemFailedToPlayToEndTimeNotification,
            AVPlayerItemFailedToPlayToEndTimeErrorKey,
            AVLayerVideoGravityResize,
            AVLayerVideoGravityResizeAspect,
            AVLayerVideoGravityResizeAspectFill,
            AVFormatIDKey,
            AVSampleRateKey,
            AVNumberOfChannelsKey,
            AVEncoderAudioQualityKey,
            AVLinearPCMBitDepthKey,
            AVLinearPCMIsFloatKey,
            AVLinearPCMIsBigEndianKey,
            AVLinearPCMIsNonInterleaved,
        ] {
            assert!(!sym.is_null());
        }
        #[cfg(target_os = "macos")]
        assert!(!AVURLAssetShouldSupportAliasDataReferencesKey.is_null());
        #[cfg(target_os = "ios")]
        for sym in [
            AVAudioSessionCategoryPlayback,
            AVAudioSessionCategoryPlayAndRecord,
            AVAudioSessionModeDefault,
            AVAudioSessionModeVoiceChat,
            AVAudioSessionInterruptionNotification,
            AVAudioSessionInterruptionTypeKey,
            AVAudioSessionInterruptionOptionKey,
            AVAudioSessionRouteChangeNotification,
            AVAudioSessionRouteChangeReasonKey,
            AVAudioSessionMediaServicesWereResetNotification,
        ] {
            assert!(!sym.is_null());
        }
    }

    // Compile-time `unsafe fn` signature checks for main-thread-only and
    // exception-throwing AVFoundation entry points (always verified even on
    // worker threads such as `cargo nextest`).
    let _: unsafe fn() -> Retained<AVPlayer> = AVPlayer::new;
    let _: unsafe fn(Option<&AVPlayerItem>) -> Retained<AVPlayer> = AVPlayer::with_player_item;
    let _: unsafe fn(&AVPlayer) -> Option<Retained<AVPlayerItem>> = AVPlayer::current_item;
    let _: unsafe fn(&AVAssetResourceLoadingRequest) =
        AVAssetResourceLoadingRequest::finish_loading;
    let _: unsafe fn() -> Option<Retained<AVQueuePlayer>> = AVQueuePlayer::new;
    let _: unsafe fn(&AVQueuePlayer, &AVPlayerItem, Option<&AVPlayerItem>) -> bool =
        AVQueuePlayer::can_insert_item;
    let _: unsafe fn(&AVQueuePlayer, &AVPlayerItem, Option<&AVPlayerItem>) =
        AVQueuePlayer::insert_item;
    let _: unsafe fn(&AVQueuePlayer) = AVQueuePlayer::remove_all_items;
    #[cfg(not(target_os = "watchos"))]
    {
        let _: unsafe fn(Option<&AVPlayer>) -> Retained<AVPlayerLayer> = AVPlayerLayer::with_player;
        let _: unsafe fn(&AVPlayerLayer) -> Option<Retained<AVPlayer>> = AVPlayerLayer::player;
        let _: unsafe fn(&AVQueuePlayer, &AVPlayerItem) -> Option<Retained<AVPlayerLooper>> =
            AVPlayerLooper::with_player_template_item;
    }

    autoreleasepool(|| {
        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            // SAFETY: `AVMediaTypeAudio` is a static `NSString *` constant.
            let audio = unsafe { rune_objc::NSString::retain_ptr(AVMediaTypeAudio) }
                .expect("AVMediaTypeAudio");
            // SAFETY: `audio` is `AVMediaTypeAudio`.
            let auth = unsafe { AVCaptureDevice::authorization_status(&audio) };
            assert!((0..=3).contains(&auth.0));
        }

        if is_main_thread() {
            // SAFETY: Verified we are on the main thread via `is_main_thread()`.
            let player = unsafe { AVPlayer::new() };
            assert_eq!(player.status(), AVPlayerStatus::Unknown);
            assert_eq!(
                player.time_control_status(),
                AVPlayerTimeControlStatus::Paused
            );
            // SAFETY: Verified we are on the main thread via `is_main_thread()`.
            assert!(unsafe { player.current_item() }.is_none());
            player.set_muted(true);
            assert!(player.is_muted());
            player.set_volume(0.5);
            assert!((player.volume() - 0.5).abs() < 1e-3);
            player.set_automatically_waits_to_minimize_stalling(false);
            assert!(!player.automatically_waits_to_minimize_stalling());
            // SAFETY: `Pause` is valid on a plain `AVPlayer`.
            unsafe { player.set_action_at_item_end(AVPlayerActionAtItemEnd::Pause) };
            assert_eq!(player.action_at_item_end(), AVPlayerActionAtItemEnd::Pause);
            player.pause();
            player.cancel_pending_prerolls();

            #[cfg(not(target_os = "watchos"))]
            {
                // SAFETY: Verified we are on the main thread via `is_main_thread()`.
                let layer = unsafe { AVPlayerLayer::with_player(Some(&player)) };
                // SAFETY: Verified we are on the main thread via `is_main_thread()`.
                assert!(unsafe { layer.player() }.is_some());
                assert!(!layer.video_gravity().to_string_utf8().is_empty());
                #[cfg(feature = "quartz-core")]
                {
                    let ca_layer: &rune_objc::quartz_core::CALayer = &layer;
                    assert!(!ca_layer.as_objc_ptr().is_null());
                }
                layer.set_player(None);
                // SAFETY: Verified we are on the main thread via `is_main_thread()`.
                assert!(unsafe { layer.player() }.is_none());
            }

            #[cfg(feature = "core-media")]
            {
                let _cur = player.current_time();
                let block = rune_objc::RcBlock::new(|_finished: rune_objc::BOOL| {});
                // SAFETY: Block captures nothing (`'static` + `Send` + `Sync`).
                unsafe {
                    player.seek_to_time_with_tolerance_completion_handler(
                        rune_objc::core_media::CMTime::ZERO,
                        rune_objc::core_media::CMTime::ZERO,
                        rune_objc::core_media::CMTime::ZERO,
                        &block,
                    );
                }
            }
        }
    });
}

#[cfg(all(feature = "av-foundation", feature = "foundation"))]
#[test]
fn av_foundation_cross_feature_bridges() {
    use rune_objc::av_foundation::{
        AVAsset, AVAssetImageGenerator, AVAssetReader, AVAssetReferenceRestrictions, AVPlayer,
        AVPlayerItem, AVPlayerItemStatus, AVPlayerItemVideoOutput, AVURLAsset,
        AVURLAssetReferenceRestrictionsKey,
    };
    use rune_objc::foundation::{NSDictionary, NSNumber, NSURL};
    use rune_objc::{CGSize, NSString, Retained, autoreleasepool};

    let _: unsafe fn(&NSURL) -> Retained<AVPlayer> = AVPlayer::with_url;
    let _: unsafe fn(&AVAsset) -> Retained<AVPlayerItem> = AVPlayerItem::with_asset;
    let _: unsafe fn(&NSURL) -> Retained<AVPlayerItem> = AVPlayerItem::with_url;

    autoreleasepool(|| {
        let url = NSURL::file_url_with_path(&NSString::from_str(
            "/nonexistent/rune-objc-av-media-test.mp4",
        ))
        .expect("NSURL::file_url_with_path");
        let restrict = NSNumber::new_usize(AVAssetReferenceRestrictions::ForbidAll.bits());
        // SAFETY: `AVURLAssetReferenceRestrictionsKey` is a static `NSString *`; `restrict` is an `NSNumber`.
        let opts = unsafe {
            NSDictionary::from_pairs(
                &[AVURLAssetReferenceRestrictionsKey],
                &[restrict.as_objc_ptr().cast_const()],
            )
        };
        // SAFETY: `opts` maps `AVURLAssetReferenceRestrictionsKey` to `NSNumber`.
        let asset = unsafe { AVURLAsset::with_url_options(&url, Some(&opts)) };
        assert!(asset.url().is_file_url());
        assert_eq!(
            asset.reference_restrictions(),
            AVAssetReferenceRestrictions::ForbidAll
        );
        let loader = asset.resource_loader();
        assert!(loader.delegate().is_none());

        let generator = AVAssetImageGenerator::with_asset(&asset);
        generator.set_applies_preferred_track_transform(true);
        assert!(generator.applies_preferred_track_transform());
        generator.set_maximum_size(CGSize::new(320.0, 240.0));
        assert_eq!(generator.maximum_size(), CGSize::new(320.0, 240.0));
        generator.cancel_all_cg_image_generation();

        // SAFETY: `None` requests default pixel buffer attributes.
        let output = unsafe { AVPlayerItemVideoOutput::with_pixel_buffer_attributes(None) };
        output.set_suppresses_player_rendering(true);
        assert!(output.suppresses_player_rendering());
        if is_main_thread() {
            // SAFETY: Verified we are on the main thread via `is_main_thread()`.
            let item = unsafe { AVPlayerItem::with_asset(&asset) };
            assert_eq!(item.status(), AVPlayerItemStatus::Unknown);
            assert!(item.outputs().is_empty());
            item.add_output(&output);
            assert_eq!(item.outputs().count(), 1);
            item.remove_output(&output);
            assert!(item.outputs().is_empty());
        }

        match AVAssetReader::with_asset(&asset) {
            Ok(reader) => {
                let _status = reader.status();
                reader.cancel_reading();
            }
            Err(Some(err)) => assert!(!err.localized_description().to_string_utf8().is_empty()),
            Err(None) => panic!("AVAssetReader::with_asset returned Err(None)"),
        }

        #[cfg(feature = "core-media")]
        {
            use rune_objc::core_media::CMTime;
            generator.set_requested_time_tolerance_before(CMTime::ZERO);
            assert_eq!(
                generator
                    .requested_time_tolerance_before()
                    .compare(CMTime::ZERO),
                0
            );
            generator.set_requested_time_tolerance_after(CMTime::POSITIVE_INFINITY);
            assert!(
                generator
                    .requested_time_tolerance_after()
                    .is_positive_infinity()
            );
            let _t = output.item_time_for_host_time(0.0);
            assert!(!output.has_new_pixel_buffer_for_item_time(CMTime::ZERO));

            #[cfg(feature = "core-video")]
            {
                let mut display = CMTime::INVALID;
                assert!(
                    output
                        .copy_pixel_buffer_for_item_time(CMTime::ZERO, Some(&mut display))
                        .is_none()
                );
            }

            #[cfg(feature = "core-graphics")]
            {
                let mut actual = CMTime::INVALID;
                match generator.copy_cg_image_at_time(CMTime::ZERO, Some(&mut actual)) {
                    Ok(_) => panic!("nonexistent asset unexpectedly yielded a CGImage"),
                    Err(Some(err)) => {
                        assert!(!err.localized_description().to_string_utf8().is_empty());
                    }
                    Err(None) => {}
                }
            }
        }

        asset.cancel_loading();
    });
}
