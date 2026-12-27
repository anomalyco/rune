//! Android `AudioManager` focus synchronization for [`Control`].

use super::super::Control;
use super::super::phases::{Event, Run, Stage, step};
use super::bridge::AndroidAudioFocusState;
use super::state::AndroidMediaHost;

/// Synchronizes [`Control`] with external Android `AudioManager` focus pauses (including refused
/// focus requests on `play()` / unmute) and transient focus-gain resumes reported by
/// `RuneMediaPlayer` / `RuneHlsEngine`.
///
/// Follows the reconciled-rate guard from `macos::pip_state::classify_pip_playback_sync`:
/// - An explicit `Event::Play` (`c.play_pending_focus_sync`) overrides an earlier unconsumed
///   native focus change (for example on video before the next frame pull) by clearing
///   `Stage::Ready.rate` so `Reconcile` emits `SetRate(c.rate)`.
/// - Otherwise, an external focus pause only transitions `Control` to `Run::Paused` when `Control`
///   is already reconciled to playing (`c.playing() && c.stage.running()`).
/// - A transient focus-gain resume only transitions `Control` back to `Run::Playing` when
///   `Control` is paused solely because of a transient focus loss (`c.focus_interrupted`).
///   Leaving `Stage::Ready.rate == 0.0` causes `reconcile` to immediately send `SetRate(c.rate)`,
///   acknowledging `Resumed -> Active` on the native session and applying any rate change made
///   while interrupted.
/// - If the app explicitly called `pause()` while transiently interrupted (`!c.focus_interrupted`),
///   sends `set_rate(0.0)` so the native session cancels auto-resume and abandons focus.
pub(super) fn sync_audio_focus(c: &mut Control, host: &mut impl AndroidMediaHost) {
    if !c.stage.ready() {
        if c.failed() {
            c.play_pending_focus_sync = false;
        }
        return;
    }
    if c.failed() || host.ended() {
        c.play_pending_focus_sync = false;
        return;
    }
    let explicit_play = std::mem::take(&mut c.play_pending_focus_sync);
    match host.audio_focus() {
        AndroidAudioFocusState::Active => {}
        AndroidAudioFocusState::PausedPermanent
        | AndroidAudioFocusState::PausedTransient
        | AndroidAudioFocusState::Resumed
            if explicit_play && c.playing() =>
        {
            if let Stage::Ready { rate, .. } = &mut c.stage {
                *rate = 0.0;
            }
            c.focus_interrupted = false;
        }
        AndroidAudioFocusState::PausedPermanent => {
            if c.playing() && c.stage.running() {
                if !host.seeking() {
                    c.time = c.clamp_time(host.current_time());
                }
                let eff = step(c, Event::Pause);
                debug_assert!(eff.is_empty());
                if let Stage::Ready { rate, .. } = &mut c.stage {
                    *rate = 0.0;
                }
                c.focus_interrupted = false;
                c.generation = c.generation.wrapping_add(1);
            }
        }
        AndroidAudioFocusState::PausedTransient => {
            if c.playing() && c.stage.running() {
                if !host.seeking() {
                    c.time = c.clamp_time(host.current_time());
                }
                let eff = step(c, Event::Pause);
                debug_assert!(eff.is_empty());
                if let Stage::Ready { rate, .. } = &mut c.stage {
                    *rate = 0.0;
                }
                c.focus_interrupted = true;
                c.generation = c.generation.wrapping_add(1);
            } else if matches!(c.run, Run::Paused) && !c.stage.running() && !c.focus_interrupted {
                host.set_rate(0.0);
            }
        }
        AndroidAudioFocusState::Resumed => {
            if matches!(c.run, Run::Paused) && !c.stage.running() {
                if c.focus_interrupted {
                    if !host.seeking() {
                        c.time = c.clamp_time(host.current_time());
                    }
                    let eff = step(c, Event::Play);
                    debug_assert!(eff.is_empty());
                    c.play_pending_focus_sync = false;
                    c.focus_interrupted = false;
                    c.generation = c.generation.wrapping_add(1);
                } else {
                    host.set_rate(0.0);
                }
            }
        }
    }
}
