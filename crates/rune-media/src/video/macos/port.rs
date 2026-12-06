//! `AVPlayer` + `AVPlayerItemVideoOutput` construction and the `turn::Port` adapter (`Av`).

#![allow(unsafe_code)]

use super::playback::{self, PlaybackCheck};
use super::{Decoded, Native, Objects, Player, asset, park};
use crate::lock::lock;
use crate::native_surface::macos::PixelBuffer;
use crate::native_surface::{ByteFrame, NativeSurface};
use crate::video::phases::Item;
use crate::video::turn::Port;
use crate::video::{Kind, MediaSource, Meta, Shared};
use block2::RcBlock;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{AnyThread, MainThreadMarker, msg_send};
use objc2_av_foundation::{
    AVPlayer, AVPlayerActionAtItemEnd, AVPlayerItem, AVPlayerItemDidPlayToEndTimeNotification,
    AVPlayerItemStatus, AVPlayerItemVideoOutput, AVPlayerTimeControlStatus,
};
use rune_core::main_queue::on_main;
use objc2_core_foundation::{CFBoolean, CFDictionary, CFNumber, CFRetained, CFString, CFType};
use objc2_core_video::{
    CVGetCurrentHostTime, CVGetHostClockFrequency, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey,
    kCVPixelBufferPixelFormatTypeKey, kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange,
};
use objc2_foundation::{NSDictionary, NSString};
use rune_core::machine::Attempt;
use rune_core::time::Instant;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

fn create_player(source: &MediaSource, headers: &[(String, String)], kind: Kind, decoded: &Decoded, mtm: MainThreadMarker) -> Result<Objects, String> {
    let asset = asset::player_asset(source, headers, decoded)?;
    // SAFETY: `asset` is a live `AVURLAsset` and `mtm` proves we are on the main thread.
    let item = unsafe { AVPlayerItem::playerItemWithAsset(&asset, mtm) };
    let output = (kind == Kind::Video).then(|| {
        let empty = CFDictionary::<CFString, CFType>::from_slices(&[], &[]);
        let format = CFNumber::new_i32(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange as i32);
        // SAFETY: the three `kCVPixelBuffer*` keys are immutable static `CFString` constants and values are live `CFType`s.
        let attributes = unsafe {
            CFDictionary::<CFString, CFType>::from_slices(
                &[kCVPixelBufferPixelFormatTypeKey, kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey],
                &[format.as_ref(), AsRef::<CFType>::as_ref(&*empty), CFBoolean::new(true).as_ref()],
            )
        };
        // SAFETY: `CFDictionary` and `NSDictionary` are toll-free bridged, and the reference does not outlive `attributes`.
        let attributes = unsafe { &*(CFRetained::as_ptr(&attributes).as_ptr() as *const NSDictionary<NSString, AnyObject>) };
        // SAFETY: `attributes` is a valid pixel-buffer dictionary, `output` is freshly allocated, and `item` is a live `AVPlayerItem` on the main thread.
        unsafe {
            let output = AVPlayerItemVideoOutput::initWithPixelBufferAttributes(AVPlayerItemVideoOutput::alloc(), Some(attributes));
            output.setSuppressesPlayerRendering(true);
            item.addOutput(&output);
            output
        }
    });
    // SAFETY: `item` is a live `AVPlayerItem` and `mtm` proves we are on the main thread.
    let player = unsafe { AVPlayer::playerWithPlayerItem(Some(&item), mtm) };
    // SAFETY: `player` is a live `AVPlayer` on the main thread; `Pause` is valid for `AVPlayer`.
    unsafe { player.setActionAtItemEnd(AVPlayerActionAtItemEnd::Pause) };
    let ended = Arc::new(AtomicBool::new(false));
    let end_observer = observe_end(&item, Arc::clone(&ended));
    Ok(Objects { player, item, output, end_observer, ended })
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

/// Pauses `AVPlayer`, unregisters its end-of-item observer, detaches its video output and current
/// item so AVFoundation immediately releases decoder/audio resources, and drops `objects`.
/// Main thread only.
pub(super) fn release_objects(objects: Objects) {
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
        if let Some(output) = &objects.output {
            objects.item.removeOutput(output);
        }
        objects.player.replaceCurrentItemWithPlayerItem(None);
    }
    drop(objects);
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
}

impl<'a> Av<'a> {
    pub(super) fn new(
        shared: &'a Arc<Shared>,
        native: &'a mut Native,
        mtm: Option<MainThreadMarker>,
        target: Option<(&'a NativeSurface, Instant)>,
    ) -> Self {
        Self { shared, native, mtm, target, poster: None, asked: None }
    }

    fn player(&mut self) -> &mut Player {
        self.native.player.as_mut().unwrap()
    }

    fn objects(&self) -> &Objects {
        self.native.player.as_ref().unwrap().objects.as_ref().unwrap()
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
        let objects = create_player(&shared.source, &shared.headers, shared.kind, &self.native.decoded, self.mtm.unwrap())?;
        self.native.player = Some(Player::new(objects));
        Ok(rune_core::time::now())
    }

    fn drop_player(&mut self) {
        self.native.player = None;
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
        let duration = asset::seconds(unsafe { item.duration() });
        let size = (size.width >= 1.0 && size.height >= 1.0).then(|| (size.width.round() as u32, size.height.round() as u32));
        // SAFETY: `item` is a live `AVPlayerItem` accessed on the main thread.
        let asset = unsafe { item.asset() };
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
        self.player().suppress_cm = None;
        let o = self.objects();
        o.ended.store(false, Ordering::Release);
        let tolerance = if exact { asset::zero() } else { asset::positive_infinity() };
        // SAFETY: `o.player` is a live `AVPlayer` accessed on the main thread with valid `CMTime` values.
        unsafe { o.player.seekToTime_toleranceBefore_toleranceAfter(asset::cm(at), tolerance, tolerance) };
    }

    fn snap_for_step(&mut self, attempt: Attempt, frames: i32) -> bool {
        let Some(target) = self.native.player.as_ref().and_then(|p| p.shown_cm) else {
            return false;
        };
        if !can_step(&self.objects().item, frames) {
            return false;
        }
        self.player().suppress_cm = Some(target);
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
        let o = self.objects();
        if !can_step(&o.item, frames) {
            return false;
        }
        o.ended.store(false, Ordering::Release);
        // SAFETY: `o.item` is a live `AVPlayerItem` accessed on the main thread and `canStep*` returned true.
        unsafe { o.item.stepByCount(frames as isize) };
        true
    }

    fn set_rate(&mut self, rate: f32) {
        let p = self.player();
        p.desired_rate = rate.max(0.0);
        p.last_resume = (rate > 0.0).then(rune_core::time::now);
        if rate > 0.0 {
            p.suppress_cm = None;
        }
        let o = self.objects();
        if rate > 0.0 {
            o.ended.store(false, Ordering::Release);
        }
        // SAFETY: `o.player` is a live `AVPlayer` accessed on the main thread.
        unsafe { if rate > 0.0 { o.player.setRate(rate) } else { o.player.pause() } };
    }

    fn restart(&mut self, rate: f32) {
        let p = self.player();
        p.desired_rate = rate.max(0.0);
        p.last_resume = (rate > 0.0).then(rune_core::time::now);
        p.suppress_cm = None;
        let o = self.objects();
        o.ended.store(false, Ordering::Release);
        // SAFETY: `o.player` is a live `AVPlayer` accessed on the main thread with valid `CMTime` values.
        unsafe {
            o.player.seekToTime_toleranceBefore_toleranceAfter(asset::zero(), asset::zero(), asset::zero());
            o.player.setRate(rate);
        }
    }

    fn frame(&mut self, next_id: &mut dyn FnMut() -> u64) -> (f64, Result<Option<f64>, String>) {
        let (surface, target) = self.target.unwrap();
        let p = self.native.player.as_mut().unwrap();
        let output = p.objects.as_ref().unwrap().output.as_ref().unwrap();
        // SAFETY: `output` is a live `AVPlayerItemVideoOutput` attached to this player's item.
        let item_time = unsafe { output.itemTimeForHostTime(host_seconds(target)) };
        let mut shown = item_time;
        let mut landed = Ok(None);
        // SAFETY: `output` is a live `AVPlayerItemVideoOutput` and `item_time` came from `itemTimeForHostTime`.
        if unsafe { output.hasNewPixelBufferForItemTime(item_time) }
            && let Some(buffer) =
                // SAFETY: `output` is live and `&mut shown` is a valid writable `CMTime` out-pointer.
                unsafe { output.copyPixelBufferForItemTime_itemTimeForDisplay(item_time, &mut shown) }
        {
            // Discard any duplicate buffer AVFoundation re-emits at the exact `CMTime` snapped to
            // before stepping so it neither flashes nor ends `Settle::Seeking` before the step lands.
            let suppressed = p.suppress_cm.is_some_and(|prev| asset::same_cm(shown, prev));
            if !suppressed {
                p.suppress_cm = None;
                p.shown_cm = Some(shown);
                let id = next_id();
                // SAFETY: AVPlayerItemVideoOutput hands out finished buffers it no longer writes.
                let pushed = unsafe { PixelBuffer::from_raw(Retained::as_ptr(&buffer) as *mut _) }
                    .and_then(|b| surface.push_oriented(b, id, p.orient));
                landed = pushed.map(|_| Some(asset::seconds(shown)));
            }
        }
        (asset::seconds(item_time), landed)
    }

    fn current(&self) -> f64 {
        // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
        asset::seconds(unsafe { self.objects().player.currentTime() })
    }

    fn stopped(&mut self) -> bool {
        let now = rune_core::time::now();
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
        match playback::classify_playback(waiting, paused, rate, ended, current, duration) {
            PlaybackCheck::Running => {
                if ended && !waiting && !paused && rate > 0.0 {
                    self.objects().ended.store(false, Ordering::Release);
                }
                false
            }
            PlaybackCheck::Ended => true,
            PlaybackCheck::Resume => {
                if ended {
                    self.objects().ended.store(false, Ordering::Release);
                }
                let retry_rate = {
                    let p = self.player();
                    if p.desired_rate > 0.0 && playback::resume_due(p.last_resume, now) {
                        p.last_resume = Some(now);
                        Some(p.desired_rate)
                    } else {
                        None
                    }
                };
                if let Some(want) = retry_rate {
                    // SAFETY: `player` is a live `AVPlayer` accessed on the main thread.
                    unsafe { self.objects().player.setRate(want) };
                }
                false
            }
        }
    }
}
