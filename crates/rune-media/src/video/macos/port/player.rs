use super::super::{Decoded, Objects, asset, seek_done};
use crate::video::{Kind, MediaSource, Shared};
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_av_foundation::{
    AVPlayer, AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemDidPlayToEndTimeNotification,
    AVPlayerItemVideoOutput,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSString};
use rune_core::main_queue::on_main;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn create_player(
    source: &MediaSource,
    headers: &[(String, String)],
    kind: Kind,
    decoded: &Decoded,
    mtm: MainThreadMarker,
) -> Result<(Objects, bool), String> {
    let is_local = asset::is_local(source, decoded);
    let mut asset = asset::player_asset(source, headers, decoded)?;
    // SAFETY: `asset` is a live `AVURLAsset` and `mtm` proves we are on the main thread.
    let item = unsafe { AVPlayerItem::playerItemWithAsset(&asset, mtm) };
    // The item retains the asset, but the loader it resolves through holds its delegate weakly.
    let stream = asset.take_handle();
    let output = (kind == Kind::Video).then(|| {
        let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let format = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
        // SAFETY: the three `kCVPixelBuffer*` keys are immutable static `CFString` constants and values are live `CFType`s.
        let attributes = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[
                    kCVPixelBufferPixelFormatTypeKey,
                    kCVPixelBufferIOSurfacePropertiesKey,
                    kCVPixelBufferMetalCompatibilityKey,
                ],
                &[format.as_ref(), AsRef::<CFType>::as_ref(&*empty), CFBoolean::new(true).as_ref()],
            )
        };
        // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference does not outlive `attributes`.
        let attributes = unsafe { &*(CFRetained::as_ptr(&attributes).as_ptr() as *const NSDictionary<NSString, AnyObject>) };
        // SAFETY: `attributes` is a valid pixel-buffer dictionary, `output` is freshly allocated, and `item` is a live `AVPlayerItem` on the main thread.
        unsafe {
            let output = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(
                AVPlayerItemVideoOutput::alloc(),
                Some(attributes),
            );
            output.setSuppressesPlayerRendering(true);
            item.addOutput(&output);
            output
        }
    });
    // SAFETY: `item` is a live `AVPlayerItem` and `mtm` proves we are on the main thread.
    let player = unsafe { AVPlayer::playerWithPlayerItem(Some(&item), mtm) };
    // SAFETY: `player` is a live `AVPlayer` on the main thread; `Pause` is valid for `AVPlayer`.
    unsafe { player.setActionAtItemEnd(AVPlayerActionAtItemEnd::Pause) };
    if is_local {
        // Local files have no network stream to buffer; disabling AVFoundation's buffering-rate
        // stall heuristic stops newly started players (especially with `AVPlayerItemVideoOutput`
        // and no `AVPlayerLayer`) from sitting in `WaitingToPlayAtSpecifiedRate` at frame 0.
        // SAFETY: `player` is a live `AVPlayer` on the main thread (supported macOS 10.12+).
        unsafe { player.setAutomaticallyWaitsToMinimizeStalling(false) };
    }
    let ended = Arc::new(AtomicBool::new(false));
    let end_observer = observe_end(&item, Arc::clone(&ended));
    Ok((Objects { player, item, output, end_observer, ended, _stream: stream, pip: None }, is_local))
}

fn observe_end(item: &AVPlayerItem, ended: Arc<AtomicBool>) -> Option<Retained<AnyObject>> {
    let center_cls = AnyClass::get(c"NSNotificationCenter")?;
    let block = RcBlock::new(move |_: *mut AnyObject| {
        ended.store(true, Ordering::Release);
    });
    // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton,
    // `AVPlayerItemDidPlayToEndTimeNotification` is an immutable static `NSString` constant,
    // `item` is a live `AVPlayerItem`, and `block` is copied by Foundation until `release_objects`
    // removes the returned token via `removeObserver:`.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center_cls, defaultCenter];
        let name: &NSString = AVPlayerItemDidPlayToEndTimeNotification;
        let object: *const AnyObject = (item as *const AVPlayerItem).cast();
        msg_send![
            &*center,
            addObserverForName: name,
            object: object,
            queue: std::ptr::null::<AnyObject>(),
            usingBlock: &*block
        ]
    }
}

/// Starts or resumes `AVPlayer` at a positive `rate`. Local files use `playImmediatelyAtRate:`
/// so CoreMedia switches straight to `Playing` instead of waiting on buffering-rate evaluation;
/// remote URLs use `setRate:` so streaming still buffers smoothly. Main thread only.
pub(in super::super) fn start_native_playback(player: &AVPlayer, rate: f32, is_local: bool) {
    // SAFETY: `player` is a live `AVPlayer` accessed on the main thread and `rate > 0.0`.
    unsafe {
        if is_local {
            player.playImmediatelyAtRate(rate);
        } else {
            player.setRate(rate);
        }
    }
}

/// Issues an asynchronous `AVPlayer` seek with a completion handler routed back to the main queue
/// (even when AVFoundation invokes the block synchronously, avoiding recursive mutex locks).
pub(in super::super) fn issue_seek(shared: &Arc<Shared>, player: &AVPlayer, seq: u64, at: f64, exact: bool) {
    let clip = Arc::downgrade(shared);
    let done = RcBlock::new(move |finished: Bool| {
        let finished = finished.as_bool();
        let clip = clip.clone();
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                seek_done(&clip, seq, finished);
            }
        });
    });
    let target = asset::cm(at);
    let tolerance = if exact { asset::zero() } else { asset::positive_infinity() };
    // SAFETY: `player` is a live `AVPlayer` accessed on the main thread, `target` and
    // `tolerance` are valid `CMTime` values, and `&*done` is a live sendable `RcBlock` copied by
    // AVFoundation for `seekToTime:toleranceBefore:toleranceAfter:completionHandler:`.
    unsafe {
        let _: () = msg_send![
            player,
            seekToTime: target,
            toleranceBefore: tolerance,
            toleranceAfter: tolerance,
            completionHandler: &*done
        ];
    }
}

/// Pauses `AVPlayer`, cancels pending prerolls/seeks/asset loading, unregisters its end-of-item
/// observer, detaches its video output and current item inside an autorelease pool so
/// AVFoundation releases hardware decoder and audio resources immediately, and drops `objects`.
/// Main thread only.
pub(in super::super) fn release_objects(mut objects: Objects) {
    autoreleasepool(|_| {
        if let Some(pip) = objects.pip.take() {
            pip.teardown();
        }
        if let Some(token) = &objects.end_observer
            && let Some(center_cls) = AnyClass::get(c"NSNotificationCenter")
        {
            // SAFETY: `NSNotificationCenter.defaultCenter` is a process-lifetime singleton and `token`
            // came from `observe_end`'s `addObserverForName:object:queue:usingBlock:`.
            unsafe {
                let center: Retained<AnyObject> = msg_send![center_cls, defaultCenter];
                let _: () = msg_send![&*center, removeObserver: &**token];
            }
        }
        // SAFETY: called on the main thread; `player`, `item`, and `output` are live AVFoundation objects.
        unsafe {
            objects.player.pause();
            objects.player.cancelPendingPrerolls();
            objects.item.cancelPendingSeeks();
            if let Some(output) = &objects.output {
                objects.item.removeOutput(output);
            }
            let item_asset = objects.item.asset();
            objects.player.replaceCurrentItemWithPlayerItem(None);
            item_asset.cancelLoading();
        }
        drop(objects);
    });
}

pub(super) fn can_step(item: &AVPlayerItem, frames: i32) -> bool {
    if frames == 0 {
        return true;
    }
    // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread under `shared.native`.
    unsafe { if frames > 0 { item.canStepForward() } else { item.canStepBackward() } }
}
