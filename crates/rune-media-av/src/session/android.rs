//! Android media-session backend delegating to the JNI factory installed by `crates/rune`.

#![forbid(unsafe_code)]

use super::{
    ActionSet, CommandSink, MediaCommand, MediaPlayback, MediaSessionConfig, MediaSessionError,
    NowPlaying, SessionBackend, SkipIntervals,
};
use crate::lock::lock;
use std::sync::{Arc, Mutex, OnceLock};

/// Hidden bridge implemented by `crates/rune/src/platform/android/media_jni/session.rs`.
pub mod bridge {
    use super::*;

    /// Handle to a live `dev.rune.RuneMediaSession` instance.
    pub trait AndroidMediaSessionHandle: Send + Sync {
        /// Updates or clears `MediaMetadata`.
        fn update_metadata(&self, metadata: Option<&NowPlaying>);
        /// Updates `PlaybackState` and enabled action bitmask.
        fn update_playback(&self, playback: MediaPlayback, actions_mask: u16);
    }

    /// Factory creating `dev.rune.RuneMediaSession` instances via JNI.
    pub trait AndroidMediaSessionFactory: Send + Sync {
        /// Opens a new `MediaSession` tagged with `tag`.
        fn open(
            &self,
            tag: &str,
            on_command: Arc<dyn Fn(MediaCommand) + Send + Sync>,
        ) -> Result<Box<dyn AndroidMediaSessionHandle>, String>;
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    static FACTORY: OnceLock<Arc<dyn AndroidMediaSessionFactory>> = OnceLock::new();

    /// Installs the process-wide Android `MediaSession` JNI factory.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub fn install_android_media_session_factory(factory: Arc<dyn AndroidMediaSessionFactory>) {
        let _set = FACTORY.set(factory);
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(super) fn factory() -> Option<&'static Arc<dyn AndroidMediaSessionFactory>> {
        FACTORY.get()
    }
}

struct AndroidState {
    actions: ActionSet,
    playback: MediaPlayback,
}

struct AndroidBackend {
    handle: Box<dyn bridge::AndroidMediaSessionHandle>,
    state: Mutex<AndroidState>,
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn is_supported() -> bool {
    true
}

#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub(super) fn open(
    config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    let factory = bridge::factory().ok_or_else(|| {
        MediaSessionError::Unavailable("Android MediaSession JNI bridge is not installed".into())
    })?;
    open_with_factory(factory.as_ref(), config, sink)
}

pub(super) fn open_with_factory(
    factory: &dyn bridge::AndroidMediaSessionFactory,
    config: &MediaSessionConfig,
    sink: CommandSink,
) -> Result<Box<dyn SessionBackend>, MediaSessionError> {
    let tag = if config.app_id.is_empty() { "rune" } else { config.app_id.as_str() };
    let on_command = Arc::new(move |cmd: MediaCommand| sink.push_with_toggle_fallback(cmd));
    let handle = factory.open(tag, on_command).map_err(MediaSessionError::Unavailable)?;
    Ok(Box::new(AndroidBackend {
        handle,
        state: Mutex::new(AndroidState {
            actions: ActionSet::default(),
            playback: MediaPlayback::stopped(),
        }),
    }))
}

impl SessionBackend for AndroidBackend {
    fn set_actions(&self, actions: ActionSet, _intervals: SkipIntervals) {
        let playback = {
            let mut s = lock(&self.state);
            s.actions = actions;
            s.playback
        };
        self.handle.update_playback(playback, actions.bits());
    }

    fn set_now_playing(&self, metadata: Option<&NowPlaying>) {
        self.handle.update_metadata(metadata);
    }

    fn set_playback(&self, playback: MediaPlayback) {
        let mask = {
            let mut s = lock(&self.state);
            s.playback = playback;
            s.actions.bits()
        };
        self.handle.update_playback(playback, mask);
    }
}
