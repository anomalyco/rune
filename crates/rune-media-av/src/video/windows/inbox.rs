//! What the UI thread and a clip's decoder thread tell each other, under one lock: the UI's asks
//! (a seek, sound, the layer, a stop) and the decoder's answers (its news, the pictures it
//! decoded, the end). The picture queue's steps are methods here, apart from Media Foundation
//! and D3D, so they can be driven with plain data.

use super::LayerSurface;
use super::decoder::Facts;
use super::state::{EosEvent, EosPhase, LayerChannel, LayerEvent, step_eos, step_layer};
use crate::lock::lock;
use crate::native_surface::ByteFrame;
use crate::native_surface::windows::DecodedPlanes;
use rune_core::time::Instant;
use std::collections::VecDeque;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::Duration;

/// A seek the UI asked the decoder to land: clip seconds, the generation its pictures carry,
/// and whether to decode forward to `to` (`exact == true`) or keep the first keyframe.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct SeekAsk {
    pub to: f64,
    pub generation: u32,
    pub exact: bool,
}

/// What the UI asks of the decoder and what the decoder hands back, under one lock.
#[derive(Default)]
pub(super) struct Inbox {
    /// A seek to land.
    pub seek: Option<SeekAsk>,
    pub looping: bool,
    /// Play sound, at this gain (unmuted, and the clip has some).
    pub sound: Option<f32>,
    /// Requested WASAPI render endpoint ID, or `None` to follow the system default output.
    pub output_device: Option<String>,
    /// Pending audio stream index requested via `Player::select_audio_track`.
    pub audio_track: Option<u64>,
    pub stop: bool,
    /// When a frame last drew the clip.
    pub touched: Option<Instant>,
    pub news: Vec<News>,
    pub frames: VecDeque<Decoded>,
    /// End-of-stream status for the current seek generation (open, video-only EOS, or clip EOS
    /// with optional trailing audio drain time).
    pub eos: EosPhase,
    /// Pictures dropped before they reached the surface (an earlier seek's, late ones, ones the
    /// layer showed): Rune never draws them, so no draw releases their textures. The decoder
    /// frees those itself (`Decoder::reclaim`).
    pub unread: Vec<Decoded>,
    /// DirectComposition layer negotiation, surface handle, presentation status, and refusal
    /// state shared between the UI thread and the decoder thread.
    pub layer: LayerChannel<LayerSurface>,
}

pub(super) enum News {
    Opened(Facts),
    /// Updated video color/HDR metadata reported by a decoder `CURRENTMEDIATYPECHANGED` notice.
    Picture(super::mf::Picture),
    /// Embedded container chapters parsed on the decoder thread.
    Chapters(Vec<crate::video::Chapter>),
    /// Video stream metadata discovered on the opened `IMFSourceReader` and container headers.
    VideoStreams(Vec<crate::video::VideoStreamInfo>),
    /// Selectable audio streams discovered on the opened `IMFSourceReader`.
    AudioTracks {
        tracks: Vec<crate::video::AudioTrackInfo>,
        active: Option<u64>,
    },
    /// Confirmed (or rolled-back) active audio stream after a switch request.
    AudioTrackSelected(Option<u64>),
    /// Audio stream failed mid-playback on a video clip; video continues silently.
    AudioLost,
    Failed(String),
    /// Let go after `PARK` undrawn.
    Parked,
}

/// Pushes `News::Opened`, discovered audio tracks, and any embedded chapters on the decoder thread.
pub(super) fn push_opened(
    pipe: &Pipe,
    facts: Facts,
    source: &crate::video::MediaSource,
    reader: &super::mf::Reader,
) {
    let chapters = crate::video::chapters::read_source_chapters(source);
    let container = crate::video::stream_info::read_source_streams(source);
    let (mut tracks, active) = super::mf::list_audio_tracks(reader);
    crate::video::stream_info::merge_audio_tracks(&mut tracks, &container.audio);
    let mut video_streams = super::mf::list_video_streams(reader);
    crate::video::stream_info::merge_video_streams(&mut video_streams, &container.video);
    let mut inbox = pipe.lock();
    inbox.news.push(News::Opened(facts));
    if !video_streams.is_empty() {
        inbox.news.push(News::VideoStreams(video_streams));
    }
    if !tracks.is_empty() {
        inbox.news.push(News::AudioTracks { tracks, active });
    }
    if !chapters.is_empty() {
        inbox.news.push(News::Chapters(chapters));
    }
}

pub(super) struct Decoded {
    pub generation: u32,
    /// Seconds from the clip's start, counting on through loops.
    pub pts: f64,
    pub picture: Pic,
}

pub(super) enum Pic {
    Gpu(Arc<DecodedPlanes>, u64, crate::video::DecodePath),
    Cpu(ByteFrame),
}

/// Which picture a frame takes off the queue.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Pick {
    /// The first of the current seek: nothing of it shows yet.
    First,
    /// The newest whose time has come at this clock position; the ones before it are late.
    Due(f64),
    /// None: the picture on screen holds.
    Hold,
}

impl Inbox {
    /// Drops the pictures of seeks before `generation`, then takes the one `pick` asks for.
    /// What it drops goes to `unread`.
    pub(super) fn take(&mut self, generation: u32, pick: Pick) -> Option<Decoded> {
        while self.frames.front().is_some_and(|f| f.generation != generation) {
            self.unread.extend(self.frames.pop_front());
        }
        match pick {
            Pick::First => self.frames.pop_front(),
            Pick::Due(pos) => {
                let mut newest = None;
                while self.frames.front().is_some_and(|f| f.pts <= pos) {
                    self.unread.extend(newest.replace(self.frames.pop_front()?));
                }
                newest
            }
            Pick::Hold => None,
        }
    }

    /// A seek lands: its pictures replace the queue's, which go to `unread`, and EOS and
    /// stale layer presentation state reset atomically.
    pub(super) fn flush(&mut self) {
        self.unread.extend(self.frames.drain(..));
        step_eos(&mut self.eos, EosEvent::Reset);
        step_layer(&mut self.layer, LayerEvent::Flush);
    }

    /// Queues a decoded picture; true when the queue was empty.
    pub(super) fn push(&mut self, decoded: Decoded) -> bool {
        let was_empty = self.frames.is_empty();
        self.frames.push_back(decoded);
        was_empty
    }

    /// Keeps only the newest picture; the others go to `unread`: the layer showed them, so the
    /// window never takes them.
    pub(super) fn keep_newest(&mut self) {
        let older = self.frames.len().saturating_sub(1);
        self.unread.extend(self.frames.drain(..older));
    }

    /// Queues the picture the decoder is about to present on the layer, as the only one in the
    /// queue (for when the window draws the clip itself again), and notes it as the one the
    /// layer shows. Presenting counts as being drawn, so the decoder doesn't park.
    pub(super) fn push_presented(&mut self, decoded: Decoded, now: Instant) {
        step_layer(
            &mut self.layer,
            LayerEvent::NotePresented { pts: decoded.pts, generation: decoded.generation },
        );
        self.push(decoded);
        self.keep_newest();
        self.touched = Some(now);
    }

    /// The newest picture of `generation` the layer showed: its time.
    pub(super) fn presented(&self, generation: u32) -> Option<f64> {
        self.layer.presented(generation)
    }
}

pub(super) struct Pipe {
    inbox: Mutex<Inbox>,
    wake: Condvar,
    /// Cancels in-flight blocking reads on live [`MediaStream`](crate::video::MediaStream) sources
    /// when the player drops.
    pub(super) cancel: crate::video::ReadCancel,
}

impl Pipe {
    pub(super) fn new(inbox: Inbox) -> Arc<Pipe> {
        Arc::new(Pipe { inbox: Mutex::new(inbox), wake: Condvar::new(), cancel: crate::video::ReadCancel::new() })
    }
    pub(super) fn lock(&self) -> MutexGuard<'_, Inbox> {
        lock(&self.inbox)
    }
    /// Tell the decoder something changed (a seek, a picture taken, a stop).
    pub(super) fn poke(&self) {
        self.wake.notify_all();
    }
    /// Lands the UI's seeks: takes the newest ask, drops the queue for it and runs `seek` (the
    /// source's own seek, which can take as long as a network round trip) with the inbox
    /// unlocked, since the UI thread locks it in every frame that draws the clip and for every
    /// seek it asks for. A seek asked for meanwhile is landed next, before the caller reads
    /// anything for the one before it, so only the newest is decoded.
    pub(super) fn land_seeks<'a, E>(&'a self, mut inbox: MutexGuard<'a, Inbox>, mut seek: impl FnMut(SeekAsk) -> Result<(), E>) -> Result<MutexGuard<'a, Inbox>, E> {
        while let Some(ask) = inbox.seek.take() {
            inbox.flush();
            drop(inbox);
            seek(ask)?;
            inbox = self.lock();
        }
        Ok(inbox)
    }
    /// The decoder sleeps until it's poked or `patience` passes.
    pub(super) fn wait<'a>(&self, inbox: MutexGuard<'a, Inbox>, patience: Duration) -> MutexGuard<'a, Inbox> {
        self.wake.wait_timeout(inbox, patience).unwrap_or_else(|e| e.into_inner()).0
    }
}

#[cfg(test)]
mod tests;