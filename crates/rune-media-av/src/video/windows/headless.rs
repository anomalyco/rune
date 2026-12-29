//! DirectComposition layer bridge, headless still probe/decode, and read-only status queries for
//! Windows Media Foundation clips.

use super::machine::{Event, Phase};
use super::state::{LayerEvent, step_layer};
use super::{Native, Screen, clip_time, still, vsync};
use crate::lock::lock;
use crate::native_surface::{NativeSurface, Orient};
use crate::video::phases::sanitize_non_neg;
use crate::video::{Kind, MediaSource, Meta, Shared, VirtualFrameRequest, VirtualPicture, playback_enabled};
use rune_core::time::Instant;
use std::sync::Arc;

/// A clip's layer as the window shows it: the DirectComposition surface handle to wrap in a
/// visual, and the layer's id. A clip's layer is closed and made again at every pause, seek and
/// move, and Windows often gives the new surface handle the closed one's value, so the handle
/// alone can't tell the window that its visual shows a layer that is gone: the id can.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LayerSurface {
    /// Unique among the process's layers, never 0.
    pub id: u64,
    pub handle: usize,
}

/// The window's side of a clip's layer (`layer`): what the decoder has made of its ask.
#[doc(hidden)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LayerStatus {
    /// The layer's surface, once made.
    pub surface: Option<LayerSurface>,
    /// A picture of the current seek is on the layer at the asked size, and the clock runs.
    pub showing: bool,
    /// The clock runs: only then does the layer take the pictures.
    pub running: bool,
    /// The clip can't have a layer; the window draws it.
    pub refused: bool,
}

/// The window asks for the clip's layer at `ask` device pixels (None: it draws the pictures),
/// and hears what the decoder has done.
pub(crate) fn layer(shared: &Arc<Shared>, ask: Option<(u32, u32)>) -> LayerStatus {
    let mut native = lock(&shared.native);
    let running = matches!(native.phase, Phase::Playing { .. });
    let generation = native.seeks.current().0;
    let Some(pipe) = native.pipe.clone() else {
        let _ = native.leave_layer(None);
        return LayerStatus {
            running,
            ..LayerStatus::default()
        };
    };
    let mut s = pipe.lock();
    let changed = !step_layer(&mut s.layer, LayerEvent::Ask(ask)).is_empty();
    let query = s.layer.status(running, generation);
    let status = LayerStatus {
        surface: query.surface,
        showing: query.showing,
        running,
        refused: query.refused,
    };
    let presented = s.presented(generation);
    drop(s);
    if changed {
        pipe.poke();
    }
    if status.showing {
        native.screen = Screen::Layer;
    } else if native.leave_layer(presented)
        && let Some(shown) = native.shown
    {
        // No frame put the layer's pictures on the surface, which sets the handle's time.
        let mut c = lock(&shared.ctl);
        let at = clip_time(&c, shown);
        c.time = at;
        c.presented = Some(at);
    }
    status
}

/// Read-only check of whether the clip's layer is still running and showing at `size` for the
/// current seek generation, without mutating the decoder's ask or `native.screen`.
pub(crate) fn layer_showing(shared: &Arc<Shared>, size: (u32, u32)) -> bool {
    let native = lock(&shared.native);
    if !matches!(native.phase, Phase::Playing { .. }) {
        return false;
    }
    let generation = native.seeks.current().0;
    let Some(pipe) = native.pipe.as_ref() else {
        return false;
    };
    pipe.lock().layer.is_showing(size, generation)
}

/// The window takes the pictures back from the clip's layer: the picture for now goes on the
/// surface at once, so the frame that draws it isn't one from before the layer showed.
pub(crate) fn unlayer(shared: &Arc<Shared>, surface: &NativeSurface) {
    let mut native = lock(&shared.native);
    let mut c = lock(&shared.ctl);
    let presented = native.presented();
    let _ = native.leave_layer(presented);
    let lead = vsync::period().as_secs_f64() / 2.0;
    native.show(
        shared,
        &mut c,
        surface,
        vsync::snap(rune_core::time::now()),
        lead,
    );
    let changed = native.sync_buffering(&mut c);
    drop(c);
    drop(native);
    if changed {
        shared.settle(true);
    }
}

pub(in crate::video) fn created(shared: &Arc<Shared>) {
    // Media Foundation's network source sends no headers of ours.
    if !shared.headers.is_empty()
        || shared.audio.as_ref().is_some_and(|a| !a.headers.is_empty())
    {
        lock(&shared.ctl).fail("request headers aren't supported for clips on Windows yet".into());
        return;
    }
    if matches!(&shared.source, MediaSource::Url(url) if super::target::is_remote_hls_url(url))
        || shared.audio.as_ref().is_some_and(|a| matches!(&a.source, MediaSource::Url(url) if super::target::is_remote_hls_url(url)))
    {
        lock(&shared.ctl).fail(super::target::HLS_UNSUPPORTED_ERROR.to_owned());
        return;
    }
    if let MediaSource::Stream(stream) = &shared.source {
        if stream.is_live_segments() {
            lock(&shared.ctl).fail(super::target::LIVE_SEGMENTS_UNSUPPORTED_ERROR.to_owned());
        } else if stream.is_live()
            && let Some(err) = super::target::unsupported_live_container(stream.ext())
        {
            lock(&shared.ctl).fail(err);
        }
    }
}

pub(in crate::video) fn enable() {}

pub(in crate::video) fn probe(
    native: &mut Native,
    source: &MediaSource,
    _: &[(String, String)],
    kind: Kind,
) -> Result<Meta, String> {
    let (still, meta) = still::open(source, kind)?;
    native.still = still;
    Ok(meta)
}

pub(in crate::video) fn decode(
    native: &mut Native,
    source: &MediaSource,
    headers: &[(String, String)],
    req: VirtualFrameRequest,
) -> Result<(VirtualPicture, f64), String> {
    if native.still.is_none() {
        probe(native, source, headers, Kind::Video)?;
    }
    let (frame, pts) = native.still.as_mut().ok_or("no video track")?.frame(req.at)?;
    Ok((VirtualPicture::Bytes { frame, orient: Orient::UP }, pts))
}

pub(in crate::video) fn preload(shared: &Arc<Shared>) {
    let mut native = lock(&shared.native);
    let mut c = lock(&shared.ctl);
    let changed = if !c.failed() && native.pipe.is_none() {
        let play = c.playing();
        native.event(shared, &c, Event::Open { play });
        native.sync_buffering(&mut c)
    } else {
        false
    };
    drop(c);
    drop(native);
    if changed {
        shared.settle(true);
    }
}

/// Whether a seek or step is still waiting for its picture to land.
pub(in crate::video) fn is_seeking(shared: &Shared) -> bool {
    let native = lock(&shared.native);
    let c = lock(&shared.ctl);
    if c.failed() {
        return false;
    }
    if !playback_enabled() && native.pipe.is_none() {
        return false;
    }
    c.pending.is_some() || native.phase.is_seeking()
}

/// Whether active playback is waiting for the source to open or for buffered media to arrive.
pub(in crate::video) fn is_buffering(shared: &Shared) -> bool {
    let native = lock(&shared.native);
    let c = lock(&shared.ctl);
    if !c.playing() || c.failed() || c.ended() {
        return false;
    }
    if !playback_enabled() && native.pipe.is_none() {
        return false;
    }
    native.phase.is_buffering()
}

/// Media presentation timestamp of the picture currently on screen (surface or layer).
pub(in crate::video) fn presented_time(shared: &Shared) -> Option<f64> {
    if shared.kind == Kind::Audio {
        return None;
    }
    let native = lock(&shared.native);
    let c = lock(&shared.ctl);
    if c.failed() {
        return None;
    }
    if !playback_enabled() && native.pipe.is_none() {
        return c.presented;
    }
    native.presented_clip_time(&c)
}

/// Audio, and video on its layer: where the clock has it now. The clock runs only while the sound
/// does (or the layer shows the pictures), so it's always the one to read.
pub(in crate::video) fn live_time(shared: &Shared, _: bool) -> Option<f64> {
    let native = shared.native.try_lock().ok()?;
    if shared.kind != Kind::Audio && native.screen != Screen::Layer {
        return None;
    }
    let clock = native.clock.get()?;
    let pos = sanitize_non_neg(clock.position(rune_core::time::now()));
    Some(match native.facts.and_then(|f| f.meta.known_duration()) {
        Some(duration) => pos.rem_euclid(duration).min(duration),
        None => pos,
    })
}

/// When the frame that draws the clip next should come; None while nothing is due.
pub(in crate::video) fn due(shared: &Shared) -> Option<Instant> {
    shared.native.try_lock().ok()?.due
}
