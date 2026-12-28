//! Gapless looping on `AVQueuePlayer` + `AVPlayerLooper`, with a dedicated
//! `AVPlayerItemVideoOutput` attached to each replica item so the next pass stays prerolled across
//! the loop seam.

use super::super::{LooperState, Objects, Player, asset, playback};
use super::player::{replace_end_observer, start_native_playback};
use rune_core::time::Instant;
use rune_objc::Retained;
use rune_objc::av_foundation::{
    AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemVideoOutput, AVPlayerLooper,
    AVPlayerLooperStatus,
};
use rune_objc::cf::{CFBoolean, CFDictionary, CFNumber};
use rune_objc::core_video::{
    kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_32BGRA,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use rune_objc::foundation::NSDictionary;
use std::sync::atomic::Ordering;

/// Selects the `AVPlayerItemVideoOutput` pixel format: `32BGRA` when the video track carries an
/// alpha channel (such as HEVC-with-Alpha `.mov`), otherwise the fast opaque NV12 format.
pub(in super::super) fn output_pixel_format(has_alpha: bool) -> u32 {
    if has_alpha {
        kCVPixelFormatType_32BGRA
    } else {
        kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
    }
}

/// Allocates an IOSurface-backed, Metal-compatible `AVPlayerItemVideoOutput` (`32BGRA` for alpha
/// tracks, NV12 for opaque tracks).
pub(super) fn make_video_output(
    suppress_rendering: bool,
    has_alpha: bool,
) -> Retained<AVPlayerItemVideoOutput> {
    // SAFETY: empty key/value slices contain no invalid CoreFoundation pointers.
    let empty = unsafe { CFDictionary::from_pairs(&[], &[]) };
    let format = CFNumber::from_i32(output_pixel_format(has_alpha) as i32);
    let metal = CFBoolean::from_bool(true);
    // SAFETY: the three `kCVPixelBuffer*` keys are immutable static `CFStringRef` constants and
    // values are live CF objects.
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
    // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference does not
    // outlive `attributes`.
    let attributes = unsafe { &*attributes.as_ptr().cast::<NSDictionary>() };
    // SAFETY: `attributes` maps valid `kCVPixelBuffer*` keys to matching CF values.
    let output = unsafe { AVPlayerItemVideoOutput::with_pixel_buffer_attributes(Some(attributes)) };
    output.set_suppresses_player_rendering(suppress_rendering);
    output
}

/// Switches attached `AVPlayerItemVideoOutput` instances between NV12 and `32BGRA` once the ready
/// asset's alpha characteristic is known. No-op when `objects.has_alpha` already matches (so
/// opaque videos keep their initial NV12 output untouched). Main thread only.
pub(super) fn set_output_alpha(objects: &mut Objects, has_alpha: bool) {
    if objects.has_alpha == has_alpha {
        return;
    }
    objects.has_alpha = has_alpha;
    let suppress = objects.pip.is_none();
    if let Some(old) = objects.output.take() {
        objects.item.remove_output(&old);
        let next = make_video_output(suppress, has_alpha);
        objects.item.add_output(&next);
        objects.output = Some(next);
    }
    if let Some(state) = objects.looper.as_mut() {
        for (replica, out) in &mut state.outputs {
            replica.remove_output(out);
            let next = make_video_output(suppress, has_alpha);
            replica.add_output(&next);
            *out = next;
        }
    }
}

/// Returns the currently playing `AVPlayerItem` (the active looper replica when a looper is
/// attached, otherwise the initial single item). Main thread only.
pub(super) fn active_item(objects: &Objects) -> Retained<AVPlayerItem> {
    if objects.looper.is_some() {
        // SAFETY: caller is on the main thread and `objects.player` is a live `AVPlayer`.
        if let Some(cur) = unsafe { objects.player.current_item() } {
            return cur;
        }
    }
    objects.item.clone()
}

/// Returns the `AVPlayerItemVideoOutput` attached to the currently playing item, if any.
/// Main thread only.
pub(super) fn active_output(objects: &Objects) -> Option<Retained<AVPlayerItemVideoOutput>> {
    let Some(state) = objects.looper.as_ref() else {
        return objects.output.clone();
    };
    // SAFETY: caller is on the main thread and `objects.player` is a live `AVPlayer`.
    let cur = unsafe { objects.player.current_item() }?;
    if let Some((_, out)) = state
        .outputs
        .iter()
        .find(|(replica, _)| std::ptr::eq(replica.as_ptr(), cur.as_ptr()))
    {
        return Some(out.clone());
    }
    if std::ptr::eq(objects.item.as_ptr(), cur.as_ptr()) {
        return objects.output.clone();
    }
    None
}

/// Ensures every replica in `looper.loopingPlayerItems` has its own `AVPlayerItemVideoOutput`.
/// AVFoundation does not copy outputs from the template item and forbids sharing one output across
/// multiple items; attaching one per replica ahead of time preserves gapless preroll.
fn sync_outputs(objects: &mut Objects, is_video: bool) {
    if !is_video {
        return;
    }
    let suppress = objects.pip.is_none();
    let has_alpha = objects.has_alpha;
    let Some(state) = objects.looper.as_mut() else { return };
    let Some(items) = state.looper.looping_player_items() else { return };
    let count = items.count();
    for i in 0..count {
        let Some(obj) = items.object_at_index(i) else { continue };
        // SAFETY: `AVPlayerLooper.loopingPlayerItems` is `NSArray<AVPlayerItem *> *`.
        let replica: Retained<AVPlayerItem> = unsafe { obj.cast() };
        let known = state
            .outputs
            .iter()
            .any(|(existing, _)| std::ptr::eq(existing.as_ptr(), replica.as_ptr()));
        if !known {
            let out = make_video_output(suppress, has_alpha);
            replica.add_output(&out);
            state.outputs.push((replica, out));
        }
    }
}

/// Disables a looper and detaches every per-replica video output before dropping it.
/// Main thread only.
pub(super) fn teardown_looper(state: LooperState) {
    state.looper.disable_looping();
    for (replica, out) in &state.outputs {
        replica.cancel_pending_seeks();
        replica.remove_output(out);
    }
    drop(state);
}

/// Restores `objects.item` as the sole item in `objects.queue` with `actionAtItemEnd = Pause`.
/// Main thread only; caller must have already disabled/dropped any active `AVPlayerLooper`.
fn restore_single_item(objects: &mut Objects) {
    // SAFETY: main thread; no active `AVPlayerLooper` owns `objects.queue`.
    unsafe {
        objects.queue.remove_all_items();
        if objects.queue.can_insert_item(&objects.item, None) {
            objects.queue.insert_item(&objects.item, None);
        }
        objects.player.set_action_at_item_end(AVPlayerActionAtItemEnd::Pause);
    }
    let item = objects.item.clone();
    replace_end_observer(objects, &item);
}

/// Attaches a fresh `AVPlayerLooper` to `objects.queue` starting at `t = 0`. Returns `false` if
/// the asset's duration is unsuitable for `AVPlayerLooper` or if looper creation failed (leaving
/// `objects.item` queued for the seek-to-zero fallback). Main thread only.
pub(super) fn enable_looper(objects: &mut Objects, is_video: bool) -> bool {
    let item_asset = objects.item.asset();
    let asset_dur = asset::asset_duration(&item_asset);
    let item_dur = asset::seconds(objects.item.duration());
    if !playback::can_use_native_looper(asset_dur, item_dur) {
        return false;
    }
    objects.player.pause();
    if let Some(old) = objects.looper.take() {
        teardown_looper(old);
    }
    // SAFETY: main thread; any prior looper was disabled and dropped above.
    unsafe { objects.queue.remove_all_items() };
    // SAFETY: `item_asset` is a live `AVAsset` and caller is on the main thread.
    let template = unsafe { AVPlayerItem::with_asset(&item_asset) };
    // SAFETY: main thread; `can_use_native_looper` verified `asset_dur > MIN_LOOPER_DURATION` so
    // the template asset does not have a 0 duration.
    let Some(looper) =
        (unsafe { AVPlayerLooper::with_player_template_item(&objects.queue, &template) })
    else {
        restore_single_item(objects);
        return false;
    };
    if looper.status() == AVPlayerLooperStatus::Failed {
        looper.disable_looping();
        drop(looper);
        restore_single_item(objects);
        return false;
    }
    // SAFETY: main thread; `objects.player` is a live `AVPlayer`.
    let active_item = unsafe { objects.player.current_item() }.map_or(0, |it| it.as_ptr().addr());
    let loop_count = looper.loop_count();
    objects.looper = Some(LooperState {
        looper,
        outputs: Vec::new(),
        loop_count,
        active_item,
        active: true,
    });
    objects.ended.store(false, Ordering::Release);
    sync_outputs(objects, is_video);
    true
}

/// Disables native looping while letting the currently playing replica finish smoothly and pause
/// at its end. Main thread only.
pub(super) fn disable_looper(objects: &mut Objects) {
    let Some(state) = objects.looper.as_mut() else { return };
    if !state.active {
        return;
    }
    state.active = false;
    state.looper.disable_looping();
    // SAFETY: `Pause` is valid on `AVQueuePlayer`; keeps the current replica paused at its end.
    unsafe { objects.player.set_action_at_item_end(AVPlayerActionAtItemEnd::Pause) };
    // SAFETY: main thread; `objects.player` is a live `AVPlayer`.
    if let Some(cur) = unsafe { objects.player.current_item() } {
        replace_end_observer(objects, &cur);
    }
}

/// Syncs replica video outputs, falls back to the single-item queue if the looper fails, and
/// resets per-pass playback tracking whenever `AVPlayerLooper` advances across a loop seam.
/// Main thread only.
pub(super) fn sync_looper(player: &mut Player, is_video: bool, now: Instant) {
    let Some(o) = player.objects.as_mut() else { return };
    let Some(status) = o.looper.as_ref().filter(|s| s.active).map(|s| s.looper.status()) else {
        return;
    };
    if status == AVPlayerLooperStatus::Failed || status == AVPlayerLooperStatus::Cancelled {
        if let Some(old) = o.looper.take() {
            teardown_looper(old);
        }
        restore_single_item(o);
        player.looper_failed = true;
        if player.desired_rate > 0.0 && player.pending_seek.is_none() {
            start_native_playback(&o.player, player.desired_rate, player.is_local);
        }
        return;
    }
    sync_outputs(o, is_video);
    // SAFETY: main thread; `o.player` is a live `AVPlayer`.
    let cur_item = unsafe { o.player.current_item() }.map_or(0, |it| it.as_ptr().addr());
    let wrapped = {
        let Some(state) = o.looper.as_mut() else { return };
        let cur_count = state.looper.loop_count();
        playback::advance_loop_cursor(
            &mut state.active_item,
            &mut state.loop_count,
            cur_item,
            cur_count,
        )
    };
    if wrapped {
        o.ended.store(false, Ordering::Release);
        player.playback_floor = None;
        player.shown_since_seek = None;
        player.last_raw_item_time = None;
        player.stalls.note_start(0.0, now);
        player.loop_wrapped = true;
    }
}
