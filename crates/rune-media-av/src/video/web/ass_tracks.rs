//! Pure-Rust ASS/SSA text-track storage and clock synchronization for `video::web` (`wasm32`,
//! `web-video`).
//!
//! Browser `<track>` elements only parse WebVTT, so in-memory ASS/SSA tracks are parsed in Rust,
//! share IDs and selection with `TextTrackRegistry`, and are evaluated against the media element's
//! playback clock without creating DOM `<track>` nodes.

use super::super::text_track::{
    AssCueTable, SubtitleCue, TextTrackKind, parse_ass, sanitize_time,
};
use super::super::{Control, Shared, WAKE_MIN};
use super::tracks::{notify_view_change, sync_if_attached};
use crate::lock::lock;
use rune_core::time::Instant;
use std::sync::Arc;
use std::time::Duration;

const INLINE_ASS_KEY: &str = "inline:ass";

struct WebAssEntry {
    id: u64,
    revision: u64,
    cues: AssCueTable,
}

/// Parsed ASS/SSA tracks owned by `video::web::Native`.
#[derive(Default)]
pub(super) struct WebAssTracks {
    entries: Vec<WebAssEntry>,
    last_eval: Option<(u64, u64, u64)>,
    active_indices: Vec<usize>,
}

impl WebAssTracks {
    pub(super) fn has_same_cues(&self, id: u64, cues: &AssCueTable) -> bool {
        self.entries.iter().find(|e| e.id == id).is_some_and(|e| &e.cues == cues)
    }

    pub(super) fn upsert(&mut self, id: u64, revision: u64, cues: AssCueTable) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.id == id) {
            entry.revision = revision;
            entry.cues = cues;
        } else {
            self.entries.push(WebAssEntry { id, revision, cues });
        }
    }

    pub(super) fn remove(&mut self, id: u64) {
        self.entries.retain(|e| e.id != id);
        if self.last_eval.is_some_and(|(eid, _, _)| eid == id) {
            self.reset_active();
        }
    }

    pub(super) fn clear(&mut self) {
        self.entries.clear();
        self.reset_active();
    }

    pub(super) fn reset_active(&mut self) {
        self.last_eval = None;
        self.active_indices.clear();
    }

    fn get(&self, id: u64) -> Option<&WebAssEntry> {
        self.entries.iter().find(|e| e.id == id)
    }

    /// Evaluates active ASS cues for `id` at `time`, returning `Some(plain_texts)` when the active
    /// cue index list changed.
    fn sync_for(&mut self, id: u64, time: f64) -> Option<Vec<String>> {
        let entry = self.entries.iter().find(|e| e.id == id)?;
        let t = sanitize_time(time);
        let key = (id, entry.revision, t.to_bits());
        if self.last_eval == Some(key) {
            return None;
        }
        self.last_eval = Some(key);
        let indices = entry.cues.active_indices_at(t);
        if self.active_indices == indices {
            return None;
        }
        let texts = entry.cues.texts_for_indices(&indices);
        self.active_indices = indices;
        Some(texts)
    }

    pub(super) fn active_texts_at(&self, id: u64, time: f64) -> Vec<String> {
        self.get(id).map_or_else(Vec::new, |e| e.cues.active_texts_at(time))
    }

    fn active_styled_at(&self, id: u64, time: f64) -> Vec<SubtitleCue> {
        self.get(id).map_or_else(Vec::new, |e| e.cues.active_styled_at(time))
    }

    fn next_boundary_after(&self, id: u64, time: f64) -> Option<f64> {
        self.get(id)?.cues.next_boundary_after(time)
    }
}

pub(super) fn current_time(native: &super::Native, ctl: &Control) -> f64 {
    if ctl.live()
        && let Some(el) = &native.element
    {
        ctl.clamp_time(sanitize_time(el.media.current_time()))
    } else {
        sanitize_time(ctl.time)
    }
}

/// Synchronizes cached active cues if the currently selected track is ASS/SSA.
/// Returns `true` when the active cue set changed.
pub(super) fn sync_active(native: &mut super::Native, time: f64) -> bool {
    if native.tracks.active_kind() != Some(TextTrackKind::Ass) {
        return false;
    }
    let Some(id) = native.tracks.active() else {
        return false;
    };
    let Some(texts) = native.ass_tracks.sync_for(id, time) else {
        return false;
    };
    let _ = native.tracks.set_active_cues(texts);
    true
}

/// Called during `web::pull` while both `native` and `ctl` are locked.
pub(super) fn sync_in_turn(native: &mut super::Native, ctl: &mut Control) {
    if native.tracks.active_kind() != Some(TextTrackKind::Ass) {
        return;
    }
    let time = current_time(native, ctl);
    if sync_active(native, time) {
        ctl.generation = ctl.generation.wrapping_add(1);
    }
}

/// Tightens `due` to the next ASS/SSA cue boundary while playing an active ASS/SSA track.
pub(super) fn clamp_due(
    native: &super::Native,
    ctl: &Control,
    due: Option<Instant>,
    now: Instant,
) -> Option<Instant> {
    if native.tracks.active_kind() != Some(TextTrackKind::Ass)
        || !ctl.playing()
        || !ctl.rate.is_finite()
        || ctl.rate <= 0.0
    {
        return due;
    }
    let Some(id) = native.tracks.active() else {
        return due;
    };
    let pos = sanitize_time(current_time(native, ctl));
    let Some(next) = native.ass_tracks.next_boundary_after(id, pos) else {
        return due;
    };
    let delta_secs = ((next - pos) / f64::from(ctl.rate)).clamp(WAKE_MIN, 3600.0);
    let Some(cue_due) = Duration::try_from_secs_f64(delta_secs).ok().and_then(|d| now.checked_add(d))
    else {
        return due;
    };
    Some(due.map_or(cue_due, |d| d.min(cue_due)))
}

pub(in super::super) fn add_text_track_ass(
    shared: &Arc<Shared>,
    ass: &str,
    language: &str,
    label: Option<&str>,
) -> Option<u64> {
    let cues = parse_ass(ass).ok()?;
    let (id, view_dirty) = {
        let mut native = lock(&shared.native);
        let time = {
            let ctl = lock(&shared.ctl);
            if ctl.failed() {
                return None;
            }
            current_time(&native, &ctl)
        };
        let (id, mut dirty) = native.tracks.add_validated_kind(
            TextTrackKind::Ass,
            INLINE_ASS_KEY.to_owned(),
            language,
            label,
        )?;
        let revision = native.tracks.revision_of(id)?;
        native.ass_tracks.upsert(id, revision, cues);
        if native.tracks.active() == Some(id) {
            native.ass_tracks.reset_active();
            if sync_active(&mut native, time) {
                dirty = true;
            }
        }
        (id, dirty)
    };
    if view_dirty {
        notify_view_change(shared);
    }
    Some(id)
}

pub(in super::super) fn replace_text_track_ass(
    shared: &Arc<Shared>,
    id: u64,
    ass: &str,
    language: &str,
    label: Option<&str>,
) -> bool {
    let Ok(cues) = parse_ass(ass) else {
        return false;
    };
    let view_dirty = {
        let mut native = lock(&shared.native);
        let time = {
            let ctl = lock(&shared.ctl);
            if ctl.failed() || !native.tracks.contains(id) {
                return false;
            }
            current_time(&native, &ctl)
        };
        let cues_changed = !native.ass_tracks.has_same_cues(id, &cues);
        let Some(outcome) = native.tracks.replace_validated_kind(
            id,
            TextTrackKind::Ass,
            INLINE_ASS_KEY.to_owned(),
            language,
            label,
            cues_changed,
        ) else {
            return false;
        };
        let mut dirty = outcome.view_dirty;
        if outcome.dom_dirty {
            native.owned_track_urls.remove(id);
            let revision = native.tracks.revision_of(id).unwrap_or(0);
            native.ass_tracks.upsert(id, revision, cues);
            if sync_if_attached(&mut native, shared) {
                dirty = true;
            }
            if native.tracks.active() == Some(id) {
                native.ass_tracks.reset_active();
            }
        }
        if native.tracks.active() == Some(id) && sync_active(&mut native, time) {
            dirty = true;
        }
        dirty
    };
    if view_dirty {
        notify_view_change(shared);
    }
    true
}

pub(in super::super) fn active_styled_cues(shared: &Shared) -> Vec<SubtitleCue> {
    let native = lock(&shared.native);
    match (native.tracks.active(), native.tracks.active_kind()) {
        (Some(id), Some(TextTrackKind::Ass)) => {
            let time = current_time(&native, &lock(&shared.ctl));
            native.ass_tracks.active_styled_at(id, time)
        }
        (Some(_), Some(TextTrackKind::WebVtt)) => native
            .tracks
            .active_cues()
            .iter()
            .enumerate()
            .map(|(i, text)| {
                SubtitleCue::plain(text.clone(), 0.0, 0.0, u32::try_from(i).unwrap_or(u32::MAX))
            })
            .collect(),
        _ => Vec::new(),
    }
}
