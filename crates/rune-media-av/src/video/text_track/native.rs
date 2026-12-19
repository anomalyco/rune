//! Native and headless WebVTT text-track state attached lazily to `video::Shared`.
//!
//! `TextTrackSlot` keeps its mutex strictly as a leaf lock (never acquiring `ctl`, `native`,
//! `wakes`, or `waker` while held) and gates playback-tick synchronization behind an `AtomicBool`
//! so clips without active captions pay a single acquire load per tick and zero heap allocation.

use super::registry::{TextTrackRegistry, join_active_cues};
use super::source::load_native_track_source;
use super::webvtt::{CueTable, parse_webvtt, sanitize_time};
use crate::lock::lock;
use crate::video::Shared;
use std::borrow::Cow;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

const INLINE_SOURCE_KEY: &str = "inline:webvtt";

struct ParsedTrack {
    id: u64,
    revision: u64,
    cues: CueTable,
}

struct TrackMeta<'a> {
    key: String,
    language: &'a str,
    label: Option<&'a str>,
}

#[derive(Default)]
struct NativeTextTracks {
    registry: TextTrackRegistry,
    parsed: Vec<ParsedTrack>,
    last_eval: Option<(u64, u64, u64)>,
}

impl NativeTextTracks {
    fn add_parsed(
        &mut self,
        meta: TrackMeta<'_>,
        cues: CueTable,
        time: f64,
    ) -> Option<(u64, bool)> {
        let (id, mut view_dirty) =
            self.registry.add_validated(meta.key, meta.language, meta.label)?;
        let revision = self.registry.revision_of(id)?;
        self.parsed.push(ParsedTrack { id, revision, cues });
        if self.registry.active() == Some(id) {
            self.last_eval = None;
            if self.sync_at(time) {
                view_dirty = true;
            }
        }
        Some((id, view_dirty))
    }

    fn replace_parsed(
        &mut self,
        id: u64,
        meta: TrackMeta<'_>,
        cues: CueTable,
        time: f64,
    ) -> Option<bool> {
        let cues_changed = self.parsed.iter().find(|p| p.id == id).is_none_or(|p| p.cues != cues);
        let outcome = self.registry.replace_validated(
            id,
            meta.key,
            meta.language,
            meta.label,
            cues_changed,
        )?;
        if outcome.dom_dirty {
            let revision = self.registry.revision_of(id).unwrap_or(0);
            if let Some(entry) = self.parsed.iter_mut().find(|p| p.id == id) {
                entry.revision = revision;
                entry.cues = cues;
            } else {
                self.parsed.push(ParsedTrack { id, revision, cues });
            }
            if self.registry.active() == Some(id) {
                self.last_eval = None;
            }
        }
        let mut view_dirty = outcome.view_dirty;
        if self.registry.active() == Some(id) && self.sync_at(time) {
            view_dirty = true;
        }
        Some(view_dirty)
    }

    fn remove(&mut self, id: u64) -> Option<bool> {
        let view_dirty = self.registry.remove(id)?;
        self.parsed.retain(|p| p.id != id);
        if self.last_eval.is_some_and(|(eid, _, _)| eid == id) {
            self.last_eval = None;
        }
        Some(view_dirty)
    }

    fn clear(&mut self) -> bool {
        let (_, view_dirty) = self.registry.clear();
        self.parsed.clear();
        self.last_eval = None;
        view_dirty
    }

    fn select(&mut self, id: Option<u64>, time: f64) -> Option<bool> {
        let changed = self.registry.select(id)?;
        if !changed {
            return Some(false);
        }
        self.last_eval = None;
        self.sync_at(time);
        Some(true)
    }

    fn sync_at(&mut self, time: f64) -> bool {
        let Some(id) = self.registry.active() else {
            self.last_eval = None;
            return self.registry.clear_active_cues();
        };
        let Some(track) = self.parsed.iter().find(|p| p.id == id) else {
            self.last_eval = None;
            return self.registry.clear_active_cues();
        };
        let t = sanitize_time(time);
        let key = (id, track.revision, t.to_bits());
        if self.last_eval == Some(key) {
            return false;
        }
        self.last_eval = Some(key);
        let cues = track.cues.active_at(t);
        self.registry.set_active_cues(cues)
    }

    /// Evaluates active cues at `time` without updating `last_eval` or the cached snapshot so
    /// read-only getters never swallow a cue transition before the next `sync_at` tick.
    fn active_cues_at(&self, time: f64) -> Cow<'_, [String]> {
        let Some(id) = self.registry.active() else {
            return Cow::Borrowed(&[]);
        };
        let Some(track) = self.parsed.iter().find(|p| p.id == id) else {
            return Cow::Borrowed(&[]);
        };
        let t = sanitize_time(time);
        let key = (id, track.revision, t.to_bits());
        if self.last_eval == Some(key) {
            Cow::Borrowed(self.registry.active_cues())
        } else {
            Cow::Owned(track.cues.active_at(t))
        }
    }

    fn next_boundary_after(&self, time: f64) -> Option<f64> {
        let id = self.registry.active()?;
        let track = self.parsed.iter().find(|p| p.id == id)?;
        track.cues.next_boundary_after(time)
    }
}

/// Lazily allocated, thread-safe container for a native `Player`'s WebVTT tracks.
#[derive(Default)]
pub(in crate::video) struct TextTrackSlot {
    active: AtomicBool,
    inner: Mutex<Option<Box<NativeTextTracks>>>,
}

impl TextTrackSlot {
    #[inline]
    pub(in crate::video) fn has_active(&self) -> bool {
        self.active.load(Ordering::Acquire)
    }

    fn store_active(&self, state: &NativeTextTracks) {
        self.active.store(state.registry.active().is_some(), Ordering::Release);
    }

    fn contains(&self, id: u64) -> bool {
        lock(&self.inner).as_deref().is_some_and(|s| s.registry.contains(id))
    }

    /// Re-evaluates cached active cues at `time`, returning `true` when the active cue list
    /// changed.
    pub(in crate::video) fn sync_at(&self, time: f64) -> bool {
        if !self.has_active() {
            return false;
        }
        let mut guard = lock(&self.inner);
        guard.as_deref_mut().is_some_and(|state| state.sync_at(time))
    }

    /// Returns the earliest cue boundary strictly after `time` on the active track, if any.
    pub(in crate::video) fn next_boundary_after(&self, time: f64) -> Option<f64> {
        if !self.has_active() {
            return None;
        }
        lock(&self.inner).as_deref().and_then(|state| state.next_boundary_after(time))
    }
}

fn notify_view_change(shared: &Shared) {
    {
        let mut ctl = lock(&shared.ctl);
        ctl.generation = ctl.generation.wrapping_add(1);
    }
    shared.settle(true);
}

fn insert_parsed(shared: &Shared, meta: TrackMeta<'_>, cues: CueTable) -> Option<u64> {
    let time = shared.text_track_time();
    if lock(&shared.ctl).failed() {
        return None;
    }
    let (id, view_dirty) = {
        let mut guard = lock(&shared.text_tracks.inner);
        let state = guard.get_or_insert_with(Default::default);
        let (id, dirty) = state.add_parsed(meta, cues, time)?;
        shared.text_tracks.store_active(state);
        (id, dirty)
    };
    if view_dirty {
        notify_view_change(shared);
    }
    Some(id)
}

fn swap_parsed(shared: &Shared, id: u64, meta: TrackMeta<'_>, cues: CueTable) -> bool {
    let time = shared.text_track_time();
    if lock(&shared.ctl).failed() {
        return false;
    }
    let view_dirty = {
        let mut guard = lock(&shared.text_tracks.inner);
        let Some(state) = guard.as_deref_mut() else {
            return false;
        };
        let Some(dirty) = state.replace_parsed(id, meta, cues, time) else {
            return false;
        };
        shared.text_tracks.store_active(state);
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(super) fn add_text_track(
    shared: &Shared,
    url: &str,
    language: &str,
    label: Option<&str>,
) -> Option<u64> {
    if lock(&shared.ctl).failed() {
        return None;
    }
    let (key, vtt) = load_native_track_source(url)?;
    let cues = parse_webvtt(&vtt).ok()?;
    insert_parsed(shared, TrackMeta { key, language, label }, cues)
}

pub(super) fn add_text_track_webvtt(
    shared: &Shared,
    vtt: &str,
    language: &str,
    label: Option<&str>,
) -> Option<u64> {
    if lock(&shared.ctl).failed() {
        return None;
    }
    let cues = parse_webvtt(vtt).ok()?;
    insert_parsed(shared, TrackMeta { key: INLINE_SOURCE_KEY.to_owned(), language, label }, cues)
}

pub(super) fn replace_text_track(
    shared: &Shared,
    id: u64,
    url: &str,
    language: &str,
    label: Option<&str>,
) -> bool {
    if lock(&shared.ctl).failed() || !shared.text_tracks.contains(id) {
        return false;
    }
    let Some((key, vtt)) = load_native_track_source(url) else {
        return false;
    };
    let Ok(cues) = parse_webvtt(&vtt) else {
        return false;
    };
    swap_parsed(shared, id, TrackMeta { key, language, label }, cues)
}

pub(super) fn replace_text_track_webvtt(
    shared: &Shared,
    id: u64,
    vtt: &str,
    language: &str,
    label: Option<&str>,
) -> bool {
    if lock(&shared.ctl).failed() || !shared.text_tracks.contains(id) {
        return false;
    }
    let Ok(cues) = parse_webvtt(vtt) else {
        return false;
    };
    swap_parsed(shared, id, TrackMeta { key: INLINE_SOURCE_KEY.to_owned(), language, label }, cues)
}

pub(super) fn remove_text_track(shared: &Shared, id: u64) -> bool {
    let view_dirty = {
        let mut guard = lock(&shared.text_tracks.inner);
        let Some(state) = guard.as_deref_mut() else {
            return false;
        };
        let Some(dirty) = state.remove(id) else {
            return false;
        };
        shared.text_tracks.store_active(state);
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(super) fn clear_text_tracks(shared: &Shared) {
    let view_dirty = {
        let mut guard = lock(&shared.text_tracks.inner);
        let Some(state) = guard.as_deref_mut() else {
            return;
        };
        let dirty = state.clear();
        shared.text_tracks.store_active(state);
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
}

pub(super) fn select_text_track(shared: &Shared, id: Option<u64>) -> bool {
    let time = if id.is_some() { shared.text_track_time() } else { 0.0 };
    let view_dirty = {
        let mut guard = lock(&shared.text_tracks.inner);
        let Some(state) = guard.as_deref_mut() else {
            return id.is_none();
        };
        let Some(dirty) = state.select(id, time) else {
            return false;
        };
        shared.text_tracks.store_active(state);
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(super) fn active_text_track(shared: &Shared) -> Option<u64> {
    if !shared.text_tracks.has_active() {
        return None;
    }
    lock(&shared.text_tracks.inner).as_deref().and_then(|s| s.registry.active())
}

pub(super) fn active_text_cues(shared: &Shared) -> Vec<String> {
    if !shared.text_tracks.has_active() {
        return Vec::new();
    }
    let time = shared.text_track_time();
    let guard = lock(&shared.text_tracks.inner);
    guard.as_deref().map_or_else(Vec::new, |state| state.active_cues_at(time).into_owned())
}

pub(super) fn active_text_cue(shared: &Shared) -> Option<String> {
    if !shared.text_tracks.has_active() {
        return None;
    }
    let time = shared.text_track_time();
    let guard = lock(&shared.text_tracks.inner);
    guard.as_deref().and_then(|state| join_active_cues(&state.active_cues_at(time)))
}
