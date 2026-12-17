use super::super::{Decoded, MainThreadMarker, Objects, asset, seek_done};
use crate::video::{Kind, MediaSource, Shared};
use rune_core::main_queue::on_main;
use rune_objc::av_foundation::{
    AVPlayer, AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemDidPlayToEndTimeNotification,
    AVPlayerItemVideoOutput,
};
use rune_objc::cf::{CFBoolean, CFDictionary, CFNumber};
use rune_objc::core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use rune_objc::foundation::{NSDictionary, NSNotification, NSNotificationCenter, NSString};
use rune_objc::{AnyObject, BOOL, RcBlock, Retained, autoreleasepool, from_objc_bool, lookup_class};
use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) fn create_player(
    source: &MediaSource,
    headers: &[(String, String)],
    kind: Kind,
    decoded: &Decoded,
    mtm: MainThreadMarker,
) -> Result<(Objects, bool), String> {
    let _ = mtm;
    let is_local = asset::is_local(source, decoded);
    let mut asset = asset::player_asset(source, headers, decoded)?;
    // SAFETY: `asset` is a live `AVURLAsset` and `mtm` proves we are on the main thread.
    let item = unsafe { AVPlayerItem::with_asset(&asset) };
    // The item retains the asset, but the loader it resolves through holds its delegate weakly.
    let stream = asset.take_handle();
    let output = (kind == Kind::Video).then(|| {
        // SAFETY: empty key/value slices contain no invalid CoreFoundation pointers.
        let empty = unsafe { CFDictionary::from_pairs(&[], &[]) };
        let format = CFNumber::from_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
        let metal = CFBoolean::from_bool(true);
        // SAFETY: the three `kCVPixelBuffer*` keys are immutable static `CFStringRef` constants and values are live CF objects.
        let attributes = unsafe {
            CFDictionary::from_pairs(
                &[
                    kCVPixelBufferPixelFormatTypeKey.cast(),
                    kCVPixelBufferIOSurfacePropertiesKey.cast(),
                    kCVPixelBufferMetalCompatibilityKey.cast(),
                ],
                &[format.as_type_ref(), empty.as_type_ref(), metal.as_type_ref()],
            )
        };
        // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference does not outlive `attributes`.
        let attributes = unsafe { &*attributes.as_ptr().cast::<NSDictionary>() };
        // SAFETY: `attributes` maps valid `kCVPixelBuffer*` keys to matching CF values.
        let output = unsafe { AVPlayerItemVideoOutput::with_pixel_buffer_attributes(Some(attributes)) };
        output.set_suppresses_player_rendering(true);
        item.add_output(&output);
        output
    });
    // SAFETY: `item` is a fresh unattached `AVPlayerItem` and `mtm` proves we are on the main thread.
    let player = unsafe { AVPlayer::with_player_item(Some(&item)) };
    // SAFETY: `Pause` is valid for a plain `AVPlayer` (unlike `Advance`).
    unsafe { player.set_action_at_item_end(AVPlayerActionAtItemEnd::Pause) };
    if is_local {
        // Local files have no network stream to buffer; disabling AVFoundation's buffering-rate
        // stall heuristic stops newly started players (especially with `AVPlayerItemVideoOutput`
        // and no `AVPlayerLayer`) from sitting in `WaitingToPlayAtSpecifiedRate` at frame 0.
        player.set_automatically_waits_to_minimize_stalling(false);
    }
    let ended = Arc::new(AtomicBool::new(false));
    let end_observer = observe_end(&item, Arc::clone(&ended));
    Ok((Objects { player, item, output, end_observer, ended, _stream: stream, pip: None }, is_local))
}

fn observe_end(item: &AVPlayerItem, ended: Arc<AtomicBool>) -> Option<Retained<AnyObject>> {
    lookup_class(c"NSNotificationCenter")?;
    // SAFETY: `AVPlayerItemDidPlayToEndTimeNotification` is an immutable static `NSString *` constant.
    let name = unsafe { NSString::retain_ptr(AVPlayerItemDidPlayToEndTimeNotification) }?;
    let block = RcBlock::new(move |_: NonNull<NSNotification>| {
        ended.store(true, Ordering::Release);
    });
    let center = NSNotificationCenter::default_center();
    // SAFETY: `name` is valid, `item` is a live `AVPlayerItem`, and `block` captures only
    // `Arc<AtomicBool>` (`'static + Send + Sync`) and is copied by Foundation until
    // `release_objects` removes the returned token via `remove_observer`.
    Some(unsafe { center.add_observer_for_name(Some(&name), Some(item.as_any_object()), None, &block) })
}

/// Starts or resumes `AVPlayer` at a positive `rate`. Local files use `playImmediatelyAtRate:`
/// so CoreMedia switches straight to `Playing` instead of waiting on buffering-rate evaluation;
/// remote URLs use `setRate:` so streaming still buffers smoothly. Main thread only.
pub(in super::super) fn start_native_playback(player: &AVPlayer, rate: f32, is_local: bool) {
    if is_local {
        player.play_immediately_at_rate(rate);
    } else {
        player.set_rate(rate);
    }
}

/// Issues an asynchronous `AVPlayer` seek with a completion handler routed back to the main queue
/// (even when AVFoundation invokes the block synchronously, avoiding recursive mutex locks).
pub(in super::super) fn issue_seek(shared: &Arc<Shared>, player: &AVPlayer, seq: u64, at: f64, exact: bool) {
    let clip = Arc::downgrade(shared);
    let done = RcBlock::new(move |finished: BOOL| {
        let finished = from_objc_bool(finished);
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
    // `tolerance` are valid `CMTime` values, and `done` captures only `'static` `Send + Sync`
    // state copied by AVFoundation for `seekToTime:toleranceBefore:toleranceAfter:completionHandler:`.
    unsafe {
        player.seek_to_time_with_tolerance_completion_handler(target, tolerance, tolerance, &done);
    }
}

/// Pauses `AVPlayer`, cancels pending prerolls/seeks/asset loading, unregisters its end-of-item
/// observer, detaches its video output and current item inside an autorelease pool so
/// AVFoundation releases hardware decoder and audio resources immediately, and drops `objects`.
/// Main thread only.
pub(in super::super) fn release_objects(mut objects: Objects) {
    autoreleasepool(|| {
        if let Some(pip) = objects.pip.take() {
            pip.teardown();
        }
        if let Some(token) = &objects.end_observer
            && lookup_class(c"NSNotificationCenter").is_some()
        {
            NSNotificationCenter::default_center().remove_observer(token);
        }
        objects.player.pause();
        objects.player.cancel_pending_prerolls();
        objects.item.cancel_pending_seeks();
        if let Some(output) = &objects.output {
            objects.item.remove_output(output);
        }
        let item_asset = objects.item.asset();
        // SAFETY: called on the main thread; clearing the current item accepts `None`.
        unsafe { objects.player.replace_current_item(None) };
        item_asset.cancel_loading();
        drop(objects);
    });
}

pub(super) fn can_step(item: &AVPlayerItem, frames: i32) -> bool {
    if frames == 0 {
        return true;
    }
    if frames > 0 { item.can_step_forward() } else { item.can_step_backward() }
}