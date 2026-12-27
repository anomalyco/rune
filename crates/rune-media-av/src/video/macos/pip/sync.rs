//! Stop fallback recycling (#4477) and external PiP pause/play synchronization (#4478).

#![allow(unsafe_code)]

use super::{ControllerHandle, PipController, attach_to_objects, run_effects};
use crate::lock::lock;
use crate::video::Shared;
use crate::video::macos::pip_state::{
    PipEffect, PipEvent, PipPhase, PipPlaybackSnapshot, PipPlaybackSync, apply_pip_control_sync,
    classify_pip_playback_sync,
};
use crate::video::macos::{MainThreadMarker, asset, port};
use crate::video::phases::{Run, Stage};
use rune_core::machine::Effects;
use rune_objc::av_foundation::AVPlayerTimeControlStatus;
use rune_objc::{autoreleasepool, msg_send};
use rune_core::main_queue::{on_main, on_main_after};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

/// Grace window for AVKit to acknowledge `stopPictureInPicture` (`willStop` / `restoreUi` /
/// `didStop`) before recycling a stuck `PipController` while keeping `AVPlayer` alive.
const STOP_FALLBACK_DELAY: Duration = Duration::from_millis(200);

/// Calls `stopPictureInPicture` outside clip locks and arms a single epoch-fenced fallback timer
/// in case AVKit skips stopping (for example when no native source window exists).
pub(super) fn stop_controller(shared: &Arc<Shared>, handle: &ControllerHandle) {
    // SAFETY: main thread, no clip locks held; `controller` is retained.
    unsafe {
        let _: () = msg_send![&handle.controller, stopPictureInPicture];
    }
    if matches!(handle.slot.phase(), PipPhase::Stopping { acknowledged: false, .. })
        && handle.slot.stop_epoch() == handle.epoch
        && handle.slot.try_arm_stop_fallback(handle.epoch)
    {
        let clip = Arc::downgrade(shared);
        let alive = Arc::clone(&handle.alive);
        let epoch = handle.epoch;
        on_main_after(STOP_FALLBACK_DELAY, move || {
            if let Some(clip) = clip.upgrade()
                && let Some(mtm) = MainThreadMarker::new()
            {
                let slot = Arc::clone(&lock(&clip.native).pip);
                if slot.stop_epoch() != epoch {
                    return;
                }
                let recycle = slot
                    .step(PipEvent::StopTimedOut)
                    .into_iter()
                    .any(|e| e == PipEffect::RecycleController);
                if recycle {
                    recycle_controller(&clip, &alive, epoch, mtm);
                }
            }
        });
    }
}

/// Closes a floating PiP window when AVKit skipped `stopPictureInPicture` by recycling only
/// `PipController` while preserving the clip's live `AVPlayer` session and play/pause state.
fn recycle_controller(
    shared: &Arc<Shared>,
    expected_alive: &Arc<AtomicBool>,
    expected_epoch: u64,
    mtm: MainThreadMarker,
) {
    let early_stop = {
        let native = lock(&shared.native);
        if native.pip.stop_epoch() != expected_epoch
            || !matches!(native.pip.phase(), PipPhase::Stopping { acknowledged: false, .. })
        {
            return;
        }
        let Some(pip) =
            native.player.as_ref().and_then(|p| p.objects.as_ref()).and_then(|o| o.pip.as_ref())
        else {
            return;
        };
        if !pip.same_instance(expected_alive) {
            return;
        }
        (!pip.read_active())
            .then(|| native.pip.step(PipEvent::DidStop { possible: pip.read_possible() }))
    };
    if let Some(effects) = early_stop {
        run_effects(shared, None, effects, true);
        return;
    }
    // Record any pause/play made inside the floating PiP window before tearing down the controller.
    sync_pip_playback(shared, false);
    let (old_pip, resume) = {
        let mut native = lock(&shared.native);
        if native.pip.stop_epoch() != expected_epoch
            || !matches!(native.pip.phase(), PipPhase::Stopping { acknowledged: false, .. })
        {
            return;
        }
        let playing = lock(&shared.ctl).playing();
        let Some(p) = native.player.as_mut() else { return };
        let Some(o) = p.objects.as_mut() else { return };
        if !o.pip.as_ref().is_some_and(|pip| pip.same_instance(expected_alive)) {
            return;
        }
        let status = o.player.time_control_status();
        let resume = (playing && p.desired_rate > 0.0 && status != AVPlayerTimeControlStatus::Paused)
            .then_some((p.desired_rate, p.is_local));
        (o.pip.take(), resume)
    };
    if let Some(old_pip) = old_pip {
        autoreleasepool(|| old_pip.teardown());
    }
    let (handle, effects) = {
        let mut native = lock(&shared.native);
        let slot = Arc::clone(&native.pip);
        let (playing, failed, size) = {
            let c = lock(&shared.ctl);
            (c.playing(), c.failed(), c.size)
        };
        let mut effects = Effects::none();
        let mut handle = None;
        if let Some(p) = native.player.as_mut()
            && let Some(o) = p.objects.as_mut()
        {
            if let Some((want, is_local)) = resume
                && playing
                && p.desired_rate > 0.0
            {
                let (status, rate) = (o.player.time_control_status(), o.player.rate());
                if status == AVPlayerTimeControlStatus::Paused && rate == 0.0 {
                    port::start_native_playback(&o.player, want, is_local);
                }
            }
            if slot.is_interested() && !failed && o.pip.is_none() {
                for effect in attach_to_objects(shared, &slot, o, size, mtm) {
                    if effect != PipEffect::WakeViews {
                        effects.push(effect);
                    }
                }
            }
            handle = o.pip.as_ref().map(PipController::handle);
        }
        effects.push(PipEffect::ResetStall);
        effects.push(PipEffect::MaybePark);
        effects.push(PipEffect::WakeViews);
        (handle, effects)
    };
    run_effects(shared, handle.as_ref(), effects, true);
}

/// Reconciles pause/play actions initiated inside the floating PiP window with `Control` and
/// `Player::desired_rate` so closing PiP preserves paused playback (#4478).
pub(super) fn sync_pip_playback(shared: &Arc<Shared>, only_if_active: bool) {
    if MainThreadMarker::new().is_none() {
        return;
    }
    let Ok(mut native) = shared.native.try_lock() else {
        defer_sync(shared, only_if_active);
        return;
    };
    if only_if_active && !native.pip.is_active() {
        return;
    }
    let Ok(mut c) = shared.ctl.try_lock() else {
        drop(native);
        defer_sync(shared, only_if_active);
        return;
    };
    let mut clear_recreates = false;
    let changed = if let Some(p) = native.player.as_mut() {
        let sample = p.objects.as_ref().map(|o| {
            let (status, av_rate, current, duration, av_buffering) = (
                o.player.time_control_status(),
                o.player.rate(),
                asset::seconds(o.player.current_time()),
                asset::seconds(o.item.duration()),
                port::objects_buffering(o),
            );
            (status, av_rate, current, duration, o.ended.load(Ordering::Acquire), av_buffering)
        });
        if let Some((status, av_rate, current, duration, did_play_to_end, av_buffering)) = sample {
            let applied_rate = match c.stage {
                Stage::Ready { rate, .. } => Some(rate),
                _ => None,
            };
            let sync = classify_pip_playback_sync(PipPlaybackSnapshot {
                control_playing: c.playing(),
                control_paused: matches!(c.run, Run::Paused),
                has_pending_control: c.pending.is_some(),
                applied_rate,
                desired_rate: p.desired_rate,
                has_pending_seek: p.pending_seek.is_some(),
                av_waiting: status == AVPlayerTimeControlStatus::WaitingToPlayAtSpecifiedRate,
                av_paused: status == AVPlayerTimeControlStatus::Paused,
                av_playing: status == AVPlayerTimeControlStatus::Playing,
                av_rate,
                did_play_to_end,
                current,
                duration: c.duration.filter(|d| *d > 0.0).unwrap_or(duration),
            });
            let mut changed = apply_pip_control_sync(&mut c, sync, current);
            if changed {
                match sync {
                    PipPlaybackSync::None => {}
                    PipPlaybackSync::Pause => {
                        p.desired_rate = 0.0;
                        p.last_resume = None;
                        p.last_raw_item_time = None;
                        p.playback_floor = None;
                        p.stalls.note_paused();
                        clear_recreates = true;
                    }
                    PipPlaybackSync::Play { rate } => {
                        let now = rune_core::time::now();
                        let pos = if current.is_finite() && current >= 0.0 { current } else { 0.0 };
                        p.desired_rate = rate;
                        p.last_resume = Some(now);
                        p.last_raw_item_time = None;
                        p.playback_floor = None;
                        p.stalls.note_start(pos, now);
                        if let Some(o) = p.objects.as_ref() {
                            o.ended.store(false, Ordering::Release);
                        }
                    }
                }
            }
            let next_buffering = c.playing() && !c.failed() && !c.ended() && av_buffering;
            if c.buffering != next_buffering {
                c.buffering = next_buffering;
                c.generation = c.generation.wrapping_add(1);
                changed = true;
            }
            changed
        } else {
            false
        }
    } else {
        false
    };
    if clear_recreates {
        native.pending_recreates = 0;
    }
    drop(c);
    drop(native);
    if changed {
        shared.settle(true);
    }
}

fn defer_sync(shared: &Arc<Shared>, only_if_active: bool) {
    let clip = Arc::downgrade(shared);
    on_main(move || {
        if let Some(clip) = clip.upgrade() {
            sync_pip_playback(&clip, only_if_active);
        }
    });
}
