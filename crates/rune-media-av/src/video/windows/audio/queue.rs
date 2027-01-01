//! Shared playback clock and decoded PCM queue bridging the Windows video decoder/UI threads
//! and the WASAPI audio output worker.

use super::super::super::playout::Feed;
use super::super::machine::Anchor;
use super::super::mf::Sound;
use super::stream::{samples, signal_event};
use crate::audio::wasapi::OwnedEvent;
use crate::lock::lock;
use crate::win_com::mf::IMFSample;
use std::sync::{Arc, Mutex};

/// The playback clock the UI sets and the sound leads while playing: none while paused, stalled
/// or ended.
#[derive(Default)]
pub(in super::super) struct Clock {
    anchor: Mutex<Option<Anchor>>,
    wake: Mutex<Option<Arc<OwnedEvent>>>,
}

impl Clock {
    pub(in super::super) fn set(&self, anchor: Option<Anchor>) {
        let changed = {
            let mut slot = lock(&self.anchor);
            if *slot == anchor {
                false
            } else {
                *slot = anchor;
                true
            }
        };
        if changed {
            let wake = lock(&self.wake).clone();
            if let Some(wake) = wake {
                signal_event(&wake);
            }
        }
    }

    pub(in super::super) fn get(&self) -> Option<Anchor> {
        *lock(&self.anchor)
    }

    /// Moves the clock `by` seconds to where the sound plays, unless the UI replaced it since
    /// `anchor` was read.
    pub(in super::super) fn nudge(&self, anchor: Anchor, by: f64) {
        let mut current = lock(&self.anchor);
        if *current == Some(anchor) {
            *current = Some(Anchor { pos: anchor.pos + by, ..anchor });
        }
    }

    pub(super) fn set_wake(&self, wake: Arc<OwnedEvent>) {
        let prev = lock(&self.wake).replace(wake);
        drop(prev);
    }

    pub(super) fn clear_wake(&self, wake: &Arc<OwnedEvent>) {
        let prev = {
            let mut slot = lock(&self.wake);
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, wake)) {
                slot.take()
            } else {
                None
            }
        };
        drop(prev);
    }
}

/// Decoded sound shared between the decoder and whichever WASAPI [`super::Output`] is open. Kept
/// across mute and unmute so muting closes the audio device without losing sound already decoded
/// ahead of the clock.
pub(in super::super) struct Queue {
    pub(super) feed: Arc<Mutex<Feed>>,
    pub(super) wake: Arc<Mutex<Option<Arc<OwnedEvent>>>>,
    pub(super) sound: Sound,
}

impl Queue {
    pub(in super::super) fn new(sound: Sound) -> Self {
        Self {
            feed: Arc::new(Mutex::new(Feed::new())),
            wake: Arc::new(Mutex::new(None)),
            sound,
        }
    }

    /// Queues a decoded float sample at `pts` seconds and returns its unwrapped end time; sound
    /// ending at or before `skip_before` (a seek's pre-roll, or behind the clock on unmute) is
    /// dropped.
    pub(in super::super) fn push(&self, sample: &IMFSample, pts: f64, skip_before: f64) -> Option<f64> {
        let samples = samples(sample)?;
        self.push_pcm(pts, samples, skip_before)
    }

    pub(in super::super) fn push_pcm(&self, pts: f64, samples: Vec<f32>, skip_before: f64) -> Option<f64> {
        lock(&self.feed).push_pcm(
            pts,
            samples,
            usize::from(self.sound.channels),
            f64::from(self.sound.rate),
            skip_before,
        )
    }

    /// Forgets queued sound (a seek) and wakes the sound thread immediately to flush WASAPI.
    pub(in super::super) fn flush(&self) {
        lock(&self.feed).flush();
        let wake = lock(&self.wake).clone();
        if let Some(wake) = wake {
            signal_event(&wake);
        }
    }

    /// Drops queued sound that playback has already passed while muted.
    pub(in super::super) fn discard_before(&self, pos: f64) {
        let mut feed = lock(&self.feed);
        if feed.chunks.is_empty() {
            return;
        }
        feed.discard_before(pos, usize::from(self.sound.channels), f64::from(self.sound.rate));
    }

    /// Drops pre-queued next-loop sound when looping is disabled before the wrap lands.
    pub(in super::super) fn discard_staged(&self, prev_end: Option<f64>, first_pts: f64) {
        lock(&self.feed).discard_staged(
            prev_end,
            first_pts,
            usize::from(self.sound.channels),
            f64::from(self.sound.rate),
        );
    }

    pub(in super::super) fn set_gain(&self, gain: f32) {
        lock(&self.feed).set_gain(gain);
    }

    /// Enough future sound is queued past the write cursor; the decoder may wait.
    pub(in super::super) fn full(&self) -> bool {
        lock(&self.feed).is_full(usize::from(self.sound.channels), f64::from(self.sound.rate))
    }

    pub(super) fn set_wake(&self, wake: Arc<OwnedEvent>) {
        let prev = lock(&self.wake).replace(wake);
        drop(prev);
    }

    pub(super) fn clear_wake(&self, wake: &Arc<OwnedEvent>) {
        let prev = {
            let mut slot = lock(&self.wake);
            if slot.as_ref().is_some_and(|cur| Arc::ptr_eq(cur, wake)) {
                slot.take()
            } else {
                None
            }
        };
        drop(prev);
    }
}
