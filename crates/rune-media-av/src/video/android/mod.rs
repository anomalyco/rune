//! Android video and audio playback backend using `MediaExtractor` + `MediaCodec` + `ImageReader`
//! + `AudioTrack` via Rune's Android JNI host (`dev.rune.RuneMediaPlayer`).
//!
//! Pure-Rust frame conversion (`yuv`), state-machine and timing logic (`state`), and bridge
//! contracts (`bridge`) compile on every test target so Linux CI exercises YUV_420_888 conversion,
//! bounds checks, PTS sync/clamping, and lifecycle state transitions without an Android emulator.

mod audio_tracks;
#[cfg(test)]
mod audio_tracks_tests;
pub mod bridge;
mod focus;
#[cfg(test)]
mod focus_tests;
mod hls;
#[cfg(test)]
mod hls_tests;
mod paired;
#[cfg(test)]
mod paired_tests;
pub(crate) mod state;
#[cfg(test)]
mod tests;
pub(crate) mod yuv;

#[cfg(target_os = "android")]
use self::bridge::{AndroidAudioFocusState, AndroidOpenSpec, AndroidPlayerSession, AndroidSourceSpec};
#[cfg(target_os = "android")]
use self::state::{
    AndroidMediaHost, clamp_pts, decode_frame_to_byte_frame, decode_frame_to_pooled_frame,
    meta_from_status, next_due, resolve_source_for_open, run_android_turn, secs_to_us, us_to_secs,
    validate_source_syntax,
};
#[cfg(target_os = "android")]
use super::phases::Item;
#[cfg(target_os = "android")]
use super::{
    Kind, MediaInfo, MediaSource, Meta, Shared, VirtualFrameRequest, VirtualPicture,
    playback_enabled,
};
#[cfg(target_os = "android")]
use crate::frame::plane_pool::{PlaneBufferPool, PooledByteFrame};
#[cfg(target_os = "android")]
use crate::lock::lock;
#[cfg(target_os = "android")]
use crate::native_surface::{NativeSurface, Orient};
#[cfg(target_os = "android")]
use rune_core::time::Instant;
#[cfg(target_os = "android")]
use rune_image::ColorGamut;
#[cfg(target_os = "android")]
use std::sync::{Arc, Weak};

/// Per-player Android native state; deterministically closes its `RuneMediaPlayer` on drop so
/// hardware `MediaCodec`, `MediaExtractor`, `AudioTrack`, and `ImageReader` handles never leak.
#[cfg(target_os = "android")]
#[derive(Default)]
pub(crate) struct Native {
    pub(super) session: Option<Box<dyn AndroidPlayerSession>>,
    pub(super) plane_pool: Option<PlaneBufferPool>,
    pub(super) audio_tracks: audio_tracks::AndroidAudioTrackSync,
}

#[cfg(target_os = "android")]
impl Drop for Native {
    fn drop(&mut self) {
        if let Some(session) = self.session.take() {
            session.close();
        }
        if let Some(pool) = self.plane_pool.take() {
            pool.close();
        }
    }
}

/// Retired sessions and plane pools collected while holding `shared.native` and `shared.ctl`
/// so blocking JNI teardown and buffer deallocation run only after both locks are released.
#[cfg(target_os = "android")]
#[derive(Default)]
struct DeferredClose {
    sessions: Vec<Box<dyn AndroidPlayerSession>>,
    pools: Vec<PlaneBufferPool>,
}

#[cfg(target_os = "android")]
impl DeferredClose {
    fn close_all(self) {
        for session in self.sessions {
            session.close();
        }
        for pool in self.pools {
            pool.close();
        }
    }
}

#[cfg(target_os = "android")]
struct LiveAndroidHost<'a> {
    shared: &'a Arc<Shared>,
    native: &'a mut Native,
    kind: Kind,
    /// Deferred frame upload executed after releasing `shared.native` and `shared.ctl` locks.
    pending_push: Option<(PooledByteFrame, Orient, u64)>,
    deferred_close: &'a mut DeferredClose,
}

#[cfg(target_os = "android")]
impl AndroidMediaHost for LiveAndroidHost<'_> {
    type Frame = PooledByteFrame;

    fn has_session(&self) -> bool {
        self.native.session.is_some()
    }

    fn start_session(
        &mut self,
        source: &AndroidSourceSpec,
        headers: &[(String, String)],
        kind: Kind,
        muted: bool,
        volume: f32,
    ) -> Result<(), String> {
        let (audio_source, audio_headers) = match &self.shared.audio {
            Some(audio) => (
                Some(paired::resolve_paired_audio(
                    &self.shared.source,
                    &audio.source,
                    &audio.headers,
                )?),
                audio.headers.clone(),
            ),
            None => (None, Vec::new()),
        };
        let factory = bridge::factory()?;
        let weak: Weak<Shared> = Arc::downgrade(self.shared);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            if let Some(shared) = weak.upgrade() {
                if shared.kind == Kind::Audio {
                    drive(&shared);
                } else {
                    shared.wake_windows();
                }
            }
        });
        let session = factory.open(AndroidOpenSpec {
            source: source.clone(),
            headers: headers.to_vec(),
            audio_source,
            audio_headers,
            video_enabled: kind == Kind::Video,
            muted,
            volume,
            wake,
        })?;
        self.native.audio_tracks = audio_tracks::AndroidAudioTrackSync::default();
        if let Some(old_session) = self.native.session.replace(session) {
            self.deferred_close.sessions.push(old_session);
        }
        if let Some(pool) = self.native.plane_pool.take() {
            self.deferred_close.pools.push(pool);
        }
        Ok(())
    }

    fn stop_session(&mut self) {
        self.native.audio_tracks = audio_tracks::AndroidAudioTrackSync::default();
        if let Some(session) = self.native.session.take() {
            self.deferred_close.sessions.push(session);
        }
        if let Some(pool) = self.native.plane_pool.take() {
            self.deferred_close.pools.push(pool);
        }
    }

    fn item(&self) -> Item {
        let Some(session) = self.native.session.as_ref() else {
            return Item::Loading;
        };
        let status = session.status();
        if let Some(err) = status.error {
            Item::Failed(err)
        } else if status.ready {
            Item::Ready
        } else {
            Item::Loading
        }
    }

    fn meta(&self) -> Option<Meta> {
        let status = self.native.session.as_ref()?.status();
        if !status.ready || status.error.is_some() {
            return None;
        }
        meta_from_status(&status, self.kind).ok()
    }

    fn set_muted(&mut self, muted: bool) {
        if let Some(session) = self.native.session.as_ref() {
            session.set_muted(muted);
        }
    }

    fn set_volume(&mut self, volume: f32) {
        if let Some(session) = self.native.session.as_ref() {
            session.set_volume(volume);
        }
    }

    fn seek_to(&mut self, at: f64, exact: bool, _rate: f32) {
        if let Some(session) = self.native.session.as_ref() {
            session.seek_to(secs_to_us(at), exact);
        }
    }

    fn set_rate(&mut self, rate: f32) {
        if let Some(session) = self.native.session.as_ref() {
            session.set_rate(rate);
        }
    }

    fn restart(&mut self, rate: f32) {
        if let Some(session) = self.native.session.as_ref() {
            session.restart(rate);
        }
    }

    fn current_time(&self) -> f64 {
        let Some(session) = self.native.session.as_ref() else {
            return 0.0;
        };
        us_to_secs(session.status().position_us).unwrap_or(0.0)
    }

    fn seeking(&self) -> bool {
        self.native.session.as_ref().is_some_and(|s| s.status().seeking)
    }

    fn ended(&self) -> bool {
        self.native.session.as_ref().is_some_and(|s| s.status().ended)
    }

    fn buffering(&self) -> bool {
        self.native.session.as_ref().is_some_and(|s| s.status().buffering)
    }

    fn audio_focus(&self) -> AndroidAudioFocusState {
        self.native
            .session
            .as_ref()
            .map_or(AndroidAudioFocusState::Active, |s| s.status().audio_focus)
    }

    fn sync_audio_tracks(&mut self, c: &mut super::Control) {
        if let Some(session) = self.native.session.as_deref() {
            audio_tracks::sync(c, &mut self.native.audio_tracks, session, self.shared.audio.is_some());
        }
    }

    fn take_frame(&mut self) -> Option<Result<(PooledByteFrame, Orient, f64), String>> {
        let frame = self.native.session.as_ref()?.take_frame()?;
        let pool = self.native.plane_pool.get_or_insert_with(PlaneBufferPool::new);
        Some(decode_frame_to_pooled_frame(frame, pool))
    }

    fn push_frame(
        &mut self,
        frame: PooledByteFrame,
        orient: Orient,
        frame_id: u64,
    ) -> Result<(), String> {
        self.pending_push = Some((frame, orient, frame_id));
        Ok(())
    }
}

#[cfg(target_os = "android")]
pub(super) fn created(shared: &Arc<Shared>) {
    let check = match &shared.audio {
        Some(audio) => paired::validate_paired_syntax(
            &shared.source,
            &shared.headers,
            &audio.source,
            &audio.headers,
        ),
        None => validate_source_syntax(&shared.source, &shared.headers),
    };
    if let Err(err) = check {
        lock(&shared.ctl).fail(err);
        return;
    }
    bridge::register_player(shared);
}

#[cfg(target_os = "android")]
pub(super) fn enable() {}

#[cfg(target_os = "android")]
pub(super) fn probe(
    _native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    kind: Kind,
) -> Result<Meta, String> {
    let resolved = resolve_source_for_open(source, headers)?;
    let status = bridge::factory()?.probe_metadata(&resolved, headers, kind == Kind::Video)?;
    if let Some(err) = status.error {
        return Err(err);
    }
    meta_from_status(&status, kind)
}

#[cfg(target_os = "android")]
pub(super) fn probe_info(
    source: &MediaSource,
    headers: &[(String, String)],
) -> Result<MediaInfo, String> {
    let resolved = resolve_source_for_open(source, headers)?;
    let status = bridge::factory()?.probe_metadata(&resolved, headers, true)?;
    if let Some(err) = status.error {
        return Err(err);
    }
    let kind = if status.width > 0 && status.height > 0 { Kind::Video } else { Kind::Audio };
    let meta = meta_from_status(&status, kind)?;
    Ok(MediaInfo::from_meta(meta, ColorGamut::Srgb))
}

#[cfg(target_os = "android")]
pub(super) fn decode(
    _native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    req: VirtualFrameRequest,
) -> Result<(VirtualPicture, f64), String> {
    let resolved = resolve_source_for_open(source, headers)?;
    let decoded = bridge::factory()?.decode_still(&resolved, headers, secs_to_us(req.at))?;
    let (frame, orient, pts) = decode_frame_to_byte_frame(decoded)?;
    Ok((VirtualPicture::Bytes { frame, orient }, pts))
}

#[cfg(target_os = "android")]
pub(super) fn apply(shared: &Arc<Shared>) {
    if !playback_enabled() {
        return;
    }
    let has_session = lock(&shared.native).session.is_some();
    let should_drive = has_session || {
        let ctl = lock(&shared.ctl);
        ctl.playing() || (shared.kind == Kind::Audio && ctl.pending.is_some())
    };
    if should_drive {
        drive(shared);
    }
}

#[cfg(target_os = "android")]
pub(super) fn drive(shared: &Arc<Shared>) {
    let mut deferred_close = DeferredClose::default();
    {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = LiveAndroidHost {
            shared,
            native: &mut native,
            kind: shared.kind,
            pending_push: None,
            deferred_close: &mut deferred_close,
        };
        let _active = run_android_turn(
            &mut ctl,
            &shared.source,
            &shared.headers,
            &mut host,
            rune_core::time::now(),
            false,
        );
    }
    deferred_close.close_all();
    super::chapters::spawn_if_needed(shared);
    super::stream_info::spawn_if_needed(shared);
    shared.settle(true);
}

#[cfg(target_os = "android")]
pub(super) fn preload(shared: &Arc<Shared>) {
    if shared.kind == Kind::Video {
        drive(shared);
    }
}

#[cfg(target_os = "android")]
pub(super) fn is_seeking(shared: &Shared) -> bool {
    let session_seeking = lock(&shared.native)
        .session
        .as_ref()
        .is_some_and(|s| s.status().seeking);
    let ctl = lock(&shared.ctl);
    if ctl.failed() {
        return false;
    }
    if !playback_enabled() && !session_seeking {
        return false;
    }
    ctl.is_seeking() || session_seeking
}

#[cfg(target_os = "android")]
pub(super) fn is_buffering(shared: &Shared) -> bool {
    let session_buffering = lock(&shared.native)
        .session
        .as_ref()
        .is_some_and(|s| s.status().buffering);
    let ctl = lock(&shared.ctl);
    if !ctl.playing() || ctl.failed() || ctl.ended() {
        return false;
    }
    session_buffering
}

#[cfg(target_os = "android")]
pub(super) fn presented_time(shared: &Shared) -> Option<f64> {
    lock(&shared.ctl).presented
}

#[cfg(target_os = "android")]
pub(super) fn live_time(shared: &Shared, live: bool) -> Option<f64> {
    if !live {
        return None;
    }
    let pos_us = lock(&shared.native).session.as_ref()?.status().position_us;
    let current = us_to_secs(pos_us)?;
    let ctl = lock(&shared.ctl);
    Some(clamp_pts(current, ctl.duration))
}

#[cfg(target_os = "android")]
pub(super) fn pull(shared: &Arc<Shared>, surface: &NativeSurface, _target: Instant) -> bool {
    let mut deferred_close = DeferredClose::default();
    let (active, pending_push) = {
        let mut native = lock(&shared.native);
        let mut ctl = lock(&shared.ctl);
        let mut host = LiveAndroidHost {
            shared,
            native: &mut native,
            kind: shared.kind,
            pending_push: None,
            deferred_close: &mut deferred_close,
        };
        let active = run_android_turn(
            &mut ctl,
            &shared.source,
            &shared.headers,
            &mut host,
            rune_core::time::now(),
            true,
        );
        (active, host.pending_push)
    };
    deferred_close.close_all();
    super::chapters::spawn_if_needed(shared);
    super::stream_info::spawn_if_needed(shared);
    if let Some((frame, orient, frame_id)) = pending_push
        && let Err(err) = frame.push_oriented_to(surface, frame_id, orient)
    {
        let (session, pool) = {
            let mut native = lock(&shared.native);
            let mut ctl = lock(&shared.ctl);
            ctl.fail(err);
            (native.session.take(), native.plane_pool.take())
        };
        if let Some(session) = session {
            session.close();
        }
        if let Some(pool) = pool {
            pool.close();
        }
        return false;
    }
    active
}

#[cfg(target_os = "android")]
pub(super) fn due(shared: &Shared) -> Option<Instant> {
    next_due(&lock(&shared.ctl), rune_core::time::now())
}