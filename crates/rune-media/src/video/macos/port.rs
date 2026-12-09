//! `AVPlayer` + `AVPlayerItemVideoOutput` construction and the `turn::Port` adapter (`Av`).

#![allow(unsafe_code)]

use super::playback::{self, PendingSeek, PlaybackCheck, PlaybackFloor, StallAction, StallSample};
use super::{Decoded, Native, Objects, Player, asset, park, pip};
use crate::lock::lock;
use crate::native_surface::macos::PixelBuffer;
use crate::native_surface::{ByteFrame, NativeSurface};
use crate::video::phases::Item;
use crate::video::turn::Port;
use crate::video::{Kind, MediaSource, Meta, Shared};
use block2::RcBlock;
use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_av_foundation::{
    AVPlayer, AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemDidPlayToEndTimeNotification,
    AVPlayerItemStatus, AVPlayerItemVideoOutput, AVPlayerTimeControlStatus,
};
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVGetCurrentHostTime, CVGetHostClockFrequency, kCVPixelBufferIOSurfacePropertiesKey,
    kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey,
    kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSString};
use rune_core::machine::Attempt;
use rune_core::main_queue::on_main;
use rune_core::time::Instant;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn create_player(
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
pub(super) fn start_native_playback(player: &AVPlayer, rate: f32, is_local: bool) {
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
pub(super) fn issue_seek(shared: &Arc<Shared>, player: &AVPlayer, seq: u64, at: f64, exact: bool) {
    let clip = Arc::downgrade(shared);
    let done = RcBlock::new(move |finished: Bool| {
        let finished = finished.as_bool();
        let clip = clip.clone();
        on_main(move || {
            if let Some(clip) = clip.upgrade() {
                super::seek_done(&clip, seq, finished);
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
pub(super) fn release_objects(mut objects: Objects) {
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

fn can_step(item: &AVPlayerItem, frames: i32) -> bool {
    if frames == 0 {
        return true;
    }
    // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread under `shared.native`.
    unsafe { if frames > 0 { item.canStepForward() } else { item.canStepBackward() } }
}

/// Seconds on the host clock (`CACurrentMediaTime`'s) for an `Instant`.
fn host_seconds(at: Instant) -> f64 {
    let now = rune_core::time::now();
    let host = CVGetCurrentHostTime() as f64 / CVGetHostClockFrequency();
    if at >= now { host + (at - now).as_secs_f64() } else { host - (now - at).as_secs_f64() }
}

/// A clip's native side for one turn, with its locks held. Reads and does what it's asked.
pub(super) struct Av<'a> {
    shared: &'a Arc<Shared>,
    native: &'a mut Native,
    /// Filled by the caller that already checked, or by the turn when it first needs to know.
    mtm: Option<MainThreadMarker>,
    /// Video, during a pull: the surface and the presentation time its frame is for.
    target: Option<(&'a NativeSurface, Instant)>,
    /// A finished poster load's frame and its actual presentation timestamp.
    poster: Option<(ByteFrame, f64)>,
    /// A poster the turn asked for, started once the control lock is released.
    pub(super) asked: Option<(f64, Attempt)>,
    /// Set when a local video `AVPlayer` stayed frozen past `STALL_RECREATE_DELAY` so `pull()`
    /// drops the wedged player cleanly outside clip locks and rebuilds it on the next frame.
    pub(super) recreate: bool,
    /// Authoritative minimum resume position preserved when `recreate` rebuilds the `AVPlayer`.
    pub(super) resume_at: Option<f64>,
}

impl<'a> Av<'a> {
    pub(super) fn new(
        shared: &'a Arc<Shared>,
        native: &'a mut Native,
        mtm: Option<MainThreadMarker>,
        target: Option<(&'a NativeSurface, Instant)>,
    ) -> Self {
        Self { shared, native, mtm, target, poster: None, asked: None, recreate: false, resume_at: None }
    }

    fn player(&mut self) -> &mut Player {
        self.native.player.as_mut().unwrap()
    }

    fn objects(&self) -> &Objects {
        self.native.player.as_ref().unwrap().objects.as_ref().unwrap()
    }

    /// Expires a `pending_seek` that has outlived `SEEK_SETTLE_TIMEOUT` and launches any deferred
    /// playback rate so a dropped completion handler cannot leave the player paused forever.
    fn expire_seek_if_due(&mut self, now: Instant) {
        let Some(expired) = playback::expire_pending_seek(&mut self.player().pending_seek, now) else {
            return;
        };
        let current = self.current();
        let floor = if expired.exact { expired.floor } else { current.max(0.0) };
        let resume = {
            let p = self.player();
            p.playback_floor = PlaybackFloor::new(floor, true);
            p.last_raw_item_time = None;
            (expired.play_after.is_some() && p.desired_rate > 0.0).then(|| {
                p.last_resume = Some(now);
                p.stalls.note_start(floor.max(current), now);
                (p.desired_rate, p.is_local)
            })
        };
        if let Some((rate, is_local)) = resume {
            start_native_playback(&self.objects().player, rate, is_local);
        }
    }
}

impl Port for Av<'_> {
    fn on_main(&mut self) -> bool {
        self.mtm = self.mtm.or_else(MainThreadMarker::new);
        self.mtm.is_some()
    }

    fn take_poster(&mut self) -> Option<(Attempt, Result<Meta, String>)> {
        let (attempt, done) = lock(&self.native.posters).done.take()?;
        Some((attempt, done.map(|(bytes, meta)| {
            self.poster = bytes;
            meta
        })))
    }

    fn show_poster(&mut self, next_id: &mut dyn FnMut() -> u64) -> Result<Option<f64>, String> {
        let (Some((bytes, pts)), Some((surface, _))) = (self.poster.take(), self.target) else { return Ok(None) };
        surface.push_bytes(bytes, next_id()).map(|()| Some(pts))
    }

    fn ask_poster(&mut self, at: f64, attempt: Attempt) {
        self.asked = Some((at, attempt));
    }

    fn make_player(&mut self) -> Result<Instant, String> {
        let shared = self.shared;
        let mtm = self.mtm.unwrap();
        let (mut objects, is_local) = create_player(
            &shared.source,
            &shared.headers,
            shared.kind,
            &self.native.decoded,
            mtm,
        )?;
        if shared.kind == Kind::Video && self.native.pip.is_interested() {
            drop(pip::attach_to_objects(shared, &self.native.pip, &mut objects, None, mtm));
        }
        let mut player = Player::new(objects, is_local);
        player.stalls.set_recreates(self.native.pending_recreates);
        self.native.player = Some(player);
        Ok(rune_core::time::now())
    }

    fn drop_player(&mut self) {
        self.native.player = None;
        self.native.pending_recreates = 0;
    }

    fn unpark(&mut self) {
        park::unpark(self.shared);
    }

    fn item(&self) -> Item {
        let item = &self.objects().item;
        // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread under `shared.native`.
        let status = unsafe { item.status() };
        if status == AVPlayerItemStatus::Failed {
            // SAFETY: `item` is a live `AVPlayerItem` in `Failed` status accessed on the main thread.
            let error = unsafe { item.error() };
            Item::Failed(error.map_or_else(|| "playback failed".into(), |e| e.localizedDescription().to_string()))
        } else if status == AVPlayerItemStatus::ReadyToPlay {
            Item::Ready
        } else {
            Item::Loading
        }
    }

    fn orient(&mut self) {
        let o = self.objects();
        if o.output.is_some() {
            // SAFETY: `o.item` is a live `AVPlayerItem` accessed on the main thread.
            let asset = unsafe { o.item.asset() };
            let orient = asset::orient(&asset);
            self.player().orient = orient;
        }
    }

    fn item_facts(&self) -> Meta {
        let item = &self.objects().item;
        // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread.
        let size = unsafe { item.presentationSize() };
        // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread.
        let asset = unsafe { item.asset() };
        // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread.
        let item_duration = asset::seconds(unsafe { item.duration() });
        let duration = if item_duration > 0.0 { item_duration } else { asset::asset_duration(&asset) };
        let size = (size.width >= 1.0 && size.height >= 1.0).then(|| (size.width.round() as u32, size.height.round() as u32));
        if let Some(pip) = self.objects().pip.as_ref() {
            pip.update_bounds(size);
        }
        let frame = (self.shared.kind == Kind::Video).then(|| asset::frame_duration(&asset)).flatten();
        Meta { duration, size, frame, sound: asset::has_sound(&asset) }
    }

    fn alive(&self) -> bool {
        self.native.player.as_ref().is_some_and(|p| p.objects.is_some())
    }

    fn set_muted(&mut self, muted: bool) {
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
        unsafe { self.objects().player.setMuted(muted) };
    }

    fn set_volume(&mut self, volume: f32) {
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
        unsafe { self.objects().player.setVolume(volume) };
    }

    fn set_output_device(&mut self, uid: Option<&str>) {
        let uid = uid.map(NSString::from_str);
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread, and `uid` (when `Some`) is a live `NSString` copied by `AVPlayer`.
        unsafe { self.objects().player.setAudioOutputDeviceUniqueID(uid.as_deref()) };
    }

    fn seek_to(&mut self, at: f64, exact: bool) {
        let now = rune_core::time::now();
        let seq = {
            let p = self.player();
            p.suppress_cm = None;
            p.playback_floor = None;
            p.shown_since_seek = None;
            p.last_raw_item_time = None;
            p.seek_seq = p.seek_seq.wrapping_add(1);
            let seq = p.seek_seq;
            let play_after = (p.desired_rate > 0.0).then_some(p.desired_rate);
            p.last_seek_from_play = play_after.is_some();
            p.pending_seek = Some(PendingSeek {
                seq,
                target: at,
                exact,
                started: now,
                play_after,
                retries: 0,
            });
            p.stalls.note_seek_started();
            seq
        };
        let o = self.objects();
        o.ended.store(false, Ordering::Release);
        // Keep AVPlayer paused while seeking so `setRate:` cannot race or preempt an exact seek.
        // SAFETY: `o.player` is a live `AVPlayer` accessed on the main thread.
        unsafe { o.player.pause() };
        issue_seek(self.shared, &o.player, seq, at, exact);
    }

    fn snap_for_step(&mut self, attempt: Attempt, frames: i32) -> bool {
        let Some(target) = self.native.player.as_ref().and_then(|p| p.shown_cm) else {
            return false;
        };
        if !can_step(&self.objects().item, frames) {
            return false;
        }
        {
            let p = self.player();
            p.seek_seq = p.seek_seq.wrapping_add(1);
            p.pending_seek = None;
            p.playback_floor = None;
            p.shown_since_seek = None;
            p.last_raw_item_time = None;
            p.last_seek_from_play = false;
            p.suppress_cm = Some(target);
        }
        self.objects().ended.store(false, Ordering::Release);
        let clip = Arc::downgrade(self.shared);
        let done = RcBlock::new(move |finished: Bool| {
            let finished = finished.as_bool();
            let clip = clip.clone();
            on_main(move || {
                if let Some(clip) = clip.upgrade() {
                    super::snap_done(&clip, attempt, finished);
                }
            });
        });
        let player = &self.objects().player;
        let zero = asset::zero();
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread, `target` and `zero`
        // are valid `CMTime` values, and `&*done` is a live `RcBlock` copied by AVFoundation for
        // `seekToTime:toleranceBefore:toleranceAfter:completionHandler:`.
        unsafe {
            let _: () = msg_send![
                player,
                seekToTime: target,
                toleranceBefore: zero,
                toleranceAfter: zero,
                completionHandler: &*done
            ];
        }
        true
    }

    fn step_by(&mut self, frames: i32) -> bool {
        if frames == 0 {
            return true;
        }
        if !can_step(&self.objects().item, frames) {
            return false;
        }
        {
            let p = self.player();
            p.seek_seq = p.seek_seq.wrapping_add(1);
            p.pending_seek = None;
            p.playback_floor = None;
            p.shown_since_seek = None;
            p.last_raw_item_time = None;
            p.last_seek_from_play = false;
        }
        let o = self.objects();
        o.ended.store(false, Ordering::Release);
        // SAFETY: `o.item` is a live `AVPlayerItem` accessed on the main thread and `canStep*` returned true.
        unsafe { o.item.stepByCount(frames as isize) };
        true
    }

    fn set_rate(&mut self, rate: f32) {
        let now = rune_core::time::now();
        let clamped = rate.max(0.0);
        if clamped > 0.0 {
            let deferred = {
                let p = self.player();
                p.desired_rate = clamped;
                p.suppress_cm = None;
                if let Some(pending) = p.pending_seek.as_mut() {
                    pending.play_after = Some(clamped);
                    p.last_seek_from_play = true;
                    true
                } else {
                    false
                }
            };
            self.objects().ended.store(false, Ordering::Release);
            if deferred {
                return;
            }
            let current = self.current();
            let is_local = {
                let p = self.player();
                let floor = p.playback_floor.map_or(current, |f| f.target().max(current));
                if p.playback_floor.is_none_or(|f| current > f.target()) {
                    p.playback_floor = PlaybackFloor::new(floor, false);
                }
                p.last_raw_item_time = None;
                p.last_resume = Some(now);
                p.stalls.note_start(floor, now);
                p.is_local
            };
            start_native_playback(&self.objects().player, clamped, is_local);
        } else {
            {
                let p = self.player();
                p.desired_rate = 0.0;
                p.last_resume = None;
                p.last_raw_item_time = None;
                if let Some(pending) = p.pending_seek.as_mut() {
                    pending.play_after = None;
                }
                p.stalls.note_paused();
            }
            self.native.pending_recreates = 0;
            // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
            unsafe { self.objects().player.pause() };
        }
    }

    fn restart(&mut self, rate: f32) {
        let now = rune_core::time::now();
        let clamped = rate.max(0.0);
        let seq = {
            let p = self.player();
            p.desired_rate = clamped;
            p.last_resume = None;
            p.suppress_cm = None;
            p.playback_floor = None;
            p.shown_since_seek = None;
            p.last_raw_item_time = None;
            p.seek_seq = p.seek_seq.wrapping_add(1);
            let seq = p.seek_seq;
            p.last_seek_from_play = clamped > 0.0;
            p.pending_seek = Some(PendingSeek {
                seq,
                target: 0.0,
                exact: true,
                started: now,
                play_after: (clamped > 0.0).then_some(clamped),
                retries: 0,
            });
            p.stalls.note_seek_started();
            seq
        };
        let o = self.objects();
        o.ended.store(false, Ordering::Release);
        // SAFETY: `o.player` is a live `AVPlayer` accessed on the main thread.
        unsafe { o.player.pause() };
        issue_seek(self.shared, &o.player, seq, 0.0, true);
    }

    fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        let now = rune_core::time::now();
        self.expire_seek_if_due(now);
        if let Some(pending) = self.native.player.as_ref().and_then(|p| p.pending_seek) {
            // Leave `AVPlayerItemVideoOutput` untouched while an async seek commits so stale
            // pre-seek frames (notably frame 0 on a freshly opened `AVPlayer`) cannot clear
            // `Settle::Seeking` or overwrite `Control::time` before the target lands.
            return (pending.target, Ok(None));
        }
        let (surface, target) = self.target.unwrap();
        let mut clear_recreates = false;
        let (item_secs, landed) = {
            let p = self.native.player.as_mut().unwrap();
            let o = p.objects.as_ref().unwrap();
            let output = o.output.as_ref().unwrap();
            // SAFETY: `output` and `o.player` are live AVFoundation objects on the main thread.
            let (raw_cm, cur_cm) = unsafe {
                (output.itemTimeForHostTime(host_seconds(target)), o.player.currentTime())
            };
            let raw_secs = asset::is_numeric(raw_cm).then(|| asset::seconds(raw_cm));
            let cur_secs = asset::is_numeric(cur_cm).then(|| asset::seconds(cur_cm));
            let playing = p.desired_rate > 0.0;
            p.last_raw_item_time = raw_secs;
            let query_time = if playback::should_use_current_for_query(raw_secs, cur_secs, playing) {
                cur_cm
            } else {
                raw_cm
            };
            let mut shown = query_time;
            let mut landed = Ok(None);
            // SAFETY: `output` is a live `AVPlayerItemVideoOutput` and `query_time` is a valid `CMTime`.
            if unsafe { output.hasNewPixelBufferForItemTime(query_time) }
                && let Some(buffer) =
                    // SAFETY: `output` is live and `&mut shown` is a valid writable `CMTime` out-pointer.
                    unsafe { output.copyPixelBufferForItemTime_itemTimeForDisplay(query_time, &mut shown) }
            {
                // Discard any duplicate buffer AVFoundation re-emits at the exact `CMTime` snapped to
                // before stepping so it neither flashes nor ends `Settle::Seeking` before the step lands.
                let suppressed = p.suppress_cm.is_some_and(|prev| asset::same_cm(shown, prev));
                if !suppressed {
                    p.suppress_cm = None;
                    p.last_seek_from_play = false;
                    p.shown_cm = Some(shown);
                    let shown_secs = asset::seconds(shown);
                    p.shown_since_seek = Some(shown_secs);
                    if playing && p.playback_floor.as_mut().is_some_and(|f| f.note_frame(shown_secs)) {
                        p.playback_floor = None;
                    }
                    p.stalls.note_frame(shown_secs, now);
                    clear_recreates = p.stalls.recreates() == 0;
                    let id = next_id();
                    // SAFETY: AVPlayerItemVideoOutput hands out finished buffers it no longer writes.
                    let pushed = unsafe { PixelBuffer::from_raw(Retained::as_ptr(&buffer) as *mut _) }
                        .and_then(|b| surface.push_oriented(b, id, p.orient));
                    landed = pushed.map(|_| Some(shown_secs));
                }
            }
            if playing && p.playback_floor.is_some_and(|f| f.clocks_caught_up(raw_secs, cur_secs)) {
                p.playback_floor = None;
            }
            let floor_secs = p.playback_floor.map(PlaybackFloor::target);
            (playback::resolve_frame_time(raw_secs, cur_secs, playing, floor_secs), landed)
        };
        if clear_recreates {
            self.native.pending_recreates = 0;
        }
        (item_secs, landed)
    }

    fn current(&self) -> f64 {
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
        asset::seconds(unsafe { self.objects().player.currentTime() })
    }

    fn stopped(&mut self) -> bool {
        let now = rune_core::time::now();
        self.expire_seek_if_due(now);
        if self.native.player.as_ref().is_some_and(|p| p.pending_seek.is_some()) {
            return false;
        }
        let (waiting, paused, rate, ended, current, duration) = {
            let o = self.objects();
            // SAFETY: `o.player` and `o.item` are live AVFoundation objects accessed on the main thread.
            let (status, rate, current, duration) = unsafe {
                (
                    o.player.timeControlStatus(),
                    o.player.rate(),
                    asset::seconds(o.player.currentTime()),
                    asset::seconds(o.item.duration()),
                )
            };
            (
                status == AVPlayerTimeControlStatus::WaitingToPlayAtSpecifiedRate,
                status == AVPlayerTimeControlStatus::Paused,
                rate,
                o.ended.load(Ordering::Acquire),
                current,
                duration,
            )
        };
        let is_video = self.shared.kind == Kind::Video;
        let pip_active = self.native.pip.suppresses_stall_recovery();
        match playback::classify_playback(waiting, paused, rate, ended, current, duration) {
            PlaybackCheck::Running => {
                if ended && !waiting && !paused && rate > 0.0 {
                    self.objects().ended.store(false, Ordering::Release);
                }
                let ended_now = ended && (waiting || paused || rate == 0.0);
                let (action, want, clear_recreates, resume_at) = {
                    let p = self.player();
                    let action = p.stalls.observe(StallSample {
                        is_local_video: is_video && p.is_local,
                        desired_rate: p.desired_rate,
                        current,
                        raw_item_time: p.last_raw_item_time,
                        duration,
                        did_play_to_end: ended_now,
                        pip_active,
                        now,
                    });
                    if action == StallAction::Nudge {
                        p.last_resume = Some(now);
                    }
                    let resume_at = (action == StallAction::Recreate).then(|| {
                        playback::recreate_resume_time(0.0, current, p.playback_floor.map(PlaybackFloor::target), p.shown_since_seek)
                    });
                    (action, p.desired_rate, p.stalls.recreates() == 0, resume_at)
                };
                if clear_recreates {
                    self.native.pending_recreates = 0;
                }
                match action {
                    StallAction::None => {}
                    StallAction::Nudge if want > 0.0 => {
                        start_native_playback(&self.objects().player, want, true);
                    }
                    StallAction::Nudge => {}
                    StallAction::Recreate => {
                        self.recreate = true;
                        self.resume_at = resume_at;
                    }
                }
                false
            }
            PlaybackCheck::Ended => true,
            PlaybackCheck::Resume => {
                if ended {
                    self.objects().ended.store(false, Ordering::Release);
                }
                let (action, retry, resume_at) = {
                    let p = self.player();
                    let action = p.stalls.observe(StallSample {
                        is_local_video: is_video && p.is_local,
                        desired_rate: p.desired_rate,
                        current,
                        raw_item_time: p.last_raw_item_time,
                        duration,
                        did_play_to_end: false,
                        pip_active,
                        now,
                    });
                    let retry = if !pip_active
                        && action != StallAction::Recreate
                        && p.desired_rate > 0.0
                        && playback::resume_due(p.last_resume, now)
                    {
                        p.last_resume = Some(now);
                        Some((p.desired_rate, p.is_local))
                    } else {
                        None
                    };
                    let resume_at = (action == StallAction::Recreate).then(|| {
                        playback::recreate_resume_time(0.0, current, p.playback_floor.map(PlaybackFloor::target), p.shown_since_seek)
                    });
                    (action, retry, resume_at)
                };
                if action == StallAction::Recreate {
                    self.recreate = true;
                    self.resume_at = resume_at;
                } else if let Some((want, is_local)) = retry {
                    start_native_playback(&self.objects().player, want, is_local);
                }
                false
            }
        }
    }
}
