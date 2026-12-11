use super::super::asset;
use super::super::playback::{self, PlaybackCheck, PlaybackFloor, StallAction, StallSample};
use super::{Av, start_native_playback};
use crate::video::Kind;
use crate::video::turn::Port;
use objc2_av_foundation::AVPlayerTimeControlStatus;
use rune_core::time::Instant;
use std::sync::atomic::Ordering;

impl Av<'_> {
    /// Expires a `pending_seek` that has outlived `SEEK_SETTLE_TIMEOUT` and launches any deferred
    /// playback rate so a dropped completion handler cannot leave the player paused forever.
    pub(super) fn expire_seek_if_due(&mut self, now: Instant) {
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

    pub(super) fn playback_stopped(&mut self) -> bool {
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
