//! Shared process-wide reference count and lock for iOS `AVAudioSession` playback leases.
//!
//! Used by both `rune-media-av` and `rune-speech` so neither crate deactivates the shared
//! `AVAudioSession` while the other still holds an active playback or speech lease.

use std::sync::{Mutex, MutexGuard, PoisonError};

static ACTIVE_PLAYBACK_SESSIONS: Mutex<usize> = Mutex::new(0);

/// Locks the shared iOS playback-session activation counter, serializing `AVAudioSession`
/// category, activation, and deactivation transitions across `rune-media-av` and `rune-speech`.
pub fn lock() -> MutexGuard<'static, usize> {
    ACTIVE_PLAYBACK_SESSIONS
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
}
