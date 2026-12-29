//! `AVPlayer` + `AVPlayerItemVideoOutput` construction and the `turn::Port` adapter (`Av`).

#![allow(unsafe_code)]

mod looper;
mod player;
mod status;

use super::playback::{self, PendingSeek, PlaybackFloor};
use super::{MainThreadMarker, Native, Objects, Player, asset, park, pip};
use crate::lock::lock;
use crate::native_surface::macos::PixelBuffer;
use crate::native_surface::{ByteFrame, NativeSurface};
use crate::video::phases::Item;
use crate::video::turn::Port;
use crate::video::{Kind, Meta, Shared};
use player::{can_step, create_player};
pub(super) use player::{issue_seek, release_objects, start_native_playback};
#[cfg(test)]
pub(super) use looper::output_pixel_format;
pub(super) use status::buffer_empty;
use rune_core::machine::Attempt;
use rune_core::main_queue::on_main;
use rune_core::time::Instant;
use rune_objc::av_foundation::AVPlayerItemStatus;
use rune_objc::core_video::{current_host_time, host_clock_frequency};
#[cfg(target_os = "macos")]
use rune_objc::foundation::NSString;
use rune_objc::{BOOL, RcBlock, from_objc_bool};
use std::sync::Arc;
use std::sync::atomic::Ordering;

/// Seconds on the host clock (`CACurrentMediaTime`'s) for an `Instant`.
fn host_seconds(at: Instant) -> f64 {
    let now = rune_core::time::now();
    let host = current_host_time() as f64 / host_clock_frequency();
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
            shared.audio.as_ref(),
            shared.kind,
            &self.native.decoded,
            mtm,
        )?;
        if shared.kind == Kind::Video && self.native.pip.is_interested() {
            #[cfg_attr(not(target_os = "macos"), allow(dropping_copy_types))]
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
        let o = self.objects();
        let item = &o.item;
        let status = item.status();
        if status == AVPlayerItemStatus::Failed {
            return Item::Failed(
                item.error()
                    .map_or_else(|| "playback failed".into(), |e| e.localized_description().to_string()),
            );
        }
        if o.looper.is_some() {
            // Surface replica failures without downgrading an already-ready player back to
            // `Item::Loading` (which would trip `LOAD_PATIENCE` on long-lived players).
            let active = looper::active_item(o);
            if active.status() == AVPlayerItemStatus::Failed {
                return Item::Failed(
                    active
                        .error()
                        .map_or_else(|| "playback failed".into(), |e| e.localized_description().to_string()),
                );
            }
        }
        if status == AVPlayerItemStatus::ReadyToPlay {
            Item::Ready
        } else {
            Item::Loading
        }
    }

    fn orient(&mut self) {
        let Some(p) = self.native.player.as_mut() else { return };
        let Some(o) = p.objects.as_mut() else { return };
        if o.output.is_some() {
            let asset = o.item.asset();
            let orient = asset::orient(&asset);
            let has_alpha = asset::has_alpha(&asset);
            let picture_ranges = if asset::is_hls_source(&self.shared.source) {
                Vec::new()
            } else {
                asset::picture_ranges(&asset)
            };
            looper::set_output_alpha(o, has_alpha);
            p.orient = orient;
            p.picture_ranges = picture_ranges;
        }
    }

    fn item_facts(&self) -> Meta {
        let item = &self.objects().item;
        let size = item.presentation_size();
        let asset = item.asset();
        let item_duration = asset::seconds(item.duration());
        let duration = if item_duration > 0.0 { item_duration } else { asset::asset_duration(&asset) };
        let size = (size.width >= 1.0 && size.height >= 1.0).then(|| (size.width.round() as u32, size.height.round() as u32));
        if let Some(pip) = self.objects().pip.as_ref() {
            pip.update_bounds(size);
        }
        let frame = (self.shared.kind == Kind::Video).then(|| asset::frame_duration(&asset)).flatten();
        let sound = self.shared.kind == Kind::Audio || asset::has_sound(&asset);
        Meta { duration, size, frame, sound }
    }

    fn alive(&self) -> bool {
        self.native.player.as_ref().is_some_and(|p| p.objects.is_some())
    }

    fn sync_audio_tracks(&mut self, c: &mut crate::video::Control) {
        let Some(p) = self.native.player.as_mut() else { return };
        let Some(o) = p.objects.as_ref() else { return };
        super::audio_tracks::sync(o, &mut p.audio_tracks_read, &mut p.applied_audio_track_gen, c);
    }

    fn set_muted(&mut self, muted: bool) {
        self.objects().player.set_muted(muted);
    }

    fn set_volume(&mut self, volume: f32) {
        self.objects().player.set_volume(volume);
    }

    fn set_output_device(&mut self, uid: Option<&str>) {
        #[cfg(target_os = "macos")]
        {
            let uid = uid.map(NSString::from_str);
            self.objects().player.set_audio_output_device_unique_id(uid.as_ref());
        }
        #[cfg(not(target_os = "macos"))]
        let _ = uid;
    }

    fn set_looping(&mut self, looping: bool) {
        let is_video = self.shared.kind == Kind::Video;
        let Some(p) = self.native.player.as_mut() else { return };
        p.want_looping = looping;
        let Some(o) = p.objects.as_mut() else { return };
        let already_active = o.looper.as_ref().is_some_and(|l| l.active);
        if !looping {
            if already_active {
                looper::disable_looper(o);
            }
            return;
        }
        let raw_cur = o.player.current_time();
        let current = if asset::is_numeric(raw_cur) { asset::seconds(raw_cur) } else { 0.0 };
        if playback::should_attach_looper_now(
            looping,
            already_active,
            p.looper_failed,
            p.desired_rate,
            p.pending_seek.is_some(),
            current,
        ) && !looper::enable_looper(o, is_video)
        {
            p.looper_failed = true;
        }
    }

    fn native_looping(&self) -> bool {
        self.native
            .player
            .as_ref()
            .and_then(|p| p.objects.as_ref())
            .and_then(|o| o.looper.as_ref())
            .is_some_and(|l| l.active)
    }

    fn take_loop_wrap(&mut self) -> bool {
        self.native
            .player
            .as_mut()
            .is_some_and(|p| std::mem::replace(&mut p.loop_wrapped, false))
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
        o.player.pause();
        issue_seek(self.shared, &o.player, seq, at, exact);
    }

    fn snap_for_step(&mut self, attempt: Attempt, frames: i32) -> bool {
        let Some(target) = self.native.player.as_ref().and_then(|p| p.shown_cm) else {
            return false;
        };
        if !can_step(&looper::active_item(self.objects()), frames) {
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
        let done = RcBlock::new(move |finished: BOOL| {
            let finished = from_objc_bool(finished);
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
        // are valid `CMTime` values, and `done` captures only `'static` `Send + Sync` state copied
        // by AVFoundation for `seekToTime:toleranceBefore:toleranceAfter:completionHandler:`.
        unsafe { player.seek_to_time_with_tolerance_completion_handler(target, zero, zero, &done) };
        true
    }

    fn step_by(&mut self, frames: i32) -> bool {
        if frames == 0 {
            return true;
        }
        let active = looper::active_item(self.objects());
        if !can_step(&active, frames) {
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
        self.objects().ended.store(false, Ordering::Release);
        active.step_by_count(frames as isize);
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
            self.objects().player.pause();
        }
    }

    fn restart(&mut self, rate: f32) {
        let now = rune_core::time::now();
        let clamped = rate.max(0.0);
        let is_video = self.shared.kind == Kind::Video;
        let promoted = {
            let p = self.player();
            let already_active =
                p.objects.as_ref().and_then(|o| o.looper.as_ref()).is_some_and(|l| l.active);
            if p.want_looping && !p.looper_failed && !already_active {
                if p.objects.as_mut().is_some_and(|o| looper::enable_looper(o, is_video)) {
                    p.desired_rate = clamped;
                    p.suppress_cm = None;
                    p.playback_floor = None;
                    p.shown_since_seek = None;
                    p.last_raw_item_time = None;
                    p.seek_seq = p.seek_seq.wrapping_add(1);
                    p.pending_seek = None;
                    p.last_seek_from_play = clamped > 0.0;
                    if clamped > 0.0 {
                        p.last_resume = Some(now);
                        p.stalls.note_start(0.0, now);
                    } else {
                        p.last_resume = None;
                        p.stalls.note_paused();
                    }
                    Some(p.is_local)
                } else {
                    p.looper_failed = true;
                    None
                }
            } else {
                None
            }
        };
        if let Some(is_local) = promoted {
            if clamped > 0.0 {
                start_native_playback(&self.objects().player, clamped, is_local);
            }
            return;
        }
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
        o.player.pause();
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
            looper::sync_looper(p, true, now);
            let o = p.objects.as_ref().unwrap();
            let Some(output) = looper::active_output(o) else {
                return (asset::seconds(o.player.current_time()), Ok(None));
            };
            let (raw_cm, cur_cm) = (
                output.item_time_for_host_time(host_seconds(target)),
                o.player.current_time(),
            );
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
            if output.has_new_pixel_buffer_for_item_time(query_time)
                && let Some(buffer) =
                    output.copy_pixel_buffer_for_item_time(query_time, Some(&mut shown))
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
                    let pushed = unsafe { PixelBuffer::from_raw(buffer.as_mut_ptr().cast()) }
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
        asset::seconds(self.objects().player.current_time())
    }

    fn stopped(&mut self) -> bool {
        self.playback_stopped()
    }

    fn hold_seek(&self) -> bool {
        self.should_hold_seek()
    }

    fn buffering(&self) -> bool {
        self.is_buffering()
    }

    fn in_picture_gap(&self, at: f64) -> bool {
        let Some(p) = self.native.player.as_ref() else { return false };
        p.pending_seek.is_none() && !asset::has_picture_at(&p.picture_ranges, at)
    }
}
