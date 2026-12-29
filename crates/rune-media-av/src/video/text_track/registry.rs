//! Platform-independent WebVTT text-track registry and active-cue snapshot shared by web and
//! native `Player` backends.

/// Format of a registered subtitle track.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(in crate::video) enum TextTrackKind {
    #[default]
    WebVtt,
    Ass,
}

/// Normalized description of a registered subtitle track (WebVTT or ASS/SSA).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::video) struct TextTrackSpec {
    pub(in crate::video) id: u64,
    pub(in crate::video) revision: u64,
    pub(in crate::video) kind: TextTrackKind,
    pub(in crate::video) url: String,
    pub(in crate::video) language: String,
    pub(in crate::video) label: Option<String>,
}

/// Outcome of replacing a registered track when the target track ID and source are valid.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(in crate::video) struct TrackReplaceOutcome {
    /// Whether the underlying DOM `<track>` element or parsed cue table must be updated.
    pub(in crate::video) dom_dirty: bool,
    /// Whether previously displayed active cue text was cleared and views must re-run.
    pub(in crate::video) view_dirty: bool,
}

fn normalize_label(label: Option<&str>) -> Option<String> {
    label.map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned)
}

/// Filters empty cue strings while preserving internal newlines and ordering.
pub(in crate::video) fn normalize_cue_texts(cues: impl IntoIterator<Item = String>) -> Vec<String> {
    cues.into_iter().filter(|s| !s.is_empty()).collect()
}

/// Joins active cue texts with newlines, returning `None` when no cues are active.
pub(in crate::video) fn join_active_cues(cues: &[String]) -> Option<String> {
    (!cues.is_empty()).then(|| cues.join("\n"))
}

/// Pure-Rust WebVTT text-track registry and active-cue cache shared across `Player` backends.
///
/// The first track added to an empty registry is selected automatically so single-track callers can
/// read active cues immediately. Adding additional tracks preserves the current selection,
/// including an explicit `None` disable. Track IDs are strictly monotonic and never reused after
/// removal or `clear`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(in crate::video) struct TextTrackRegistry {
    next_id: u64,
    next_revision: u64,
    tracks: Vec<TextTrackSpec>,
    active: Option<u64>,
    active_cues: Vec<String>,
}

impl TextTrackRegistry {
    #[cfg_attr(
        not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)),
        allow(dead_code)
    )]
    pub(in crate::video) fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    #[cfg_attr(
        not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)),
        allow(dead_code)
    )]
    pub(in crate::video) fn tracks(&self) -> &[TextTrackSpec] {
        &self.tracks
    }

    pub(in crate::video) fn active(&self) -> Option<u64> {
        self.active
    }

    #[cfg_attr(
        not(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video")),
        allow(dead_code)
    )]
    pub(in crate::video) fn active_kind(&self) -> Option<TextTrackKind> {
        let id = self.active?;
        self.tracks.iter().find(|t| t.id == id).map(|t| t.kind)
    }

    pub(in crate::video) fn active_cues(&self) -> &[String] {
        &self.active_cues
    }

    pub(in crate::video) fn contains(&self, id: u64) -> bool {
        self.tracks.iter().any(|t| t.id == id)
    }

    pub(in crate::video) fn revision_of(&self, id: u64) -> Option<u64> {
        self.tracks.iter().find(|t| t.id == id).map(|t| t.revision)
    }

    #[cfg_attr(
        not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)),
        allow(dead_code)
    )]
    pub(in crate::video) fn has_revision(&self, id: u64, revision: u64) -> bool {
        self.revision_of(id) == Some(revision)
    }

    /// Registers a WebVTT track whose normalized `url`/source key has already been validated.
    /// Returns `Some((id, view_dirty))`, or `None` if IDs overflow.
    #[cfg_attr(
        not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)),
        allow(dead_code)
    )]
    pub(in crate::video) fn add_validated(
        &mut self,
        url: String,
        language: &str,
        label: Option<&str>,
    ) -> Option<(u64, bool)> {
        self.add_validated_kind(TextTrackKind::WebVtt, url, language, label)
    }

    /// Registers a track of `kind` whose normalized `url`/source key has already been validated.
    /// Returns `Some((id, view_dirty))`, or `None` if IDs overflow.
    pub(in crate::video) fn add_validated_kind(
        &mut self,
        kind: TextTrackKind,
        url: String,
        language: &str,
        label: Option<&str>,
    ) -> Option<(u64, bool)> {
        let id = self.next_id.checked_add(1)?;
        self.next_id = id;
        self.next_revision = self.next_revision.wrapping_add(1);
        let was_empty = self.tracks.is_empty();
        self.tracks.push(TextTrackSpec {
            id,
            revision: self.next_revision,
            kind,
            url,
            language: language.trim().to_owned(),
            label: normalize_label(label),
        });
        if was_empty {
            self.active = Some(id);
            self.active_cues.clear();
            Some((id, true))
        } else {
            Some((id, false))
        }
    }

    /// Replaces track `id` in place as a WebVTT track using an already-validated `url`/source key.
    #[cfg_attr(
        not(any(all(target_arch = "wasm32", target_os = "unknown", feature = "web-video"), test)),
        allow(dead_code)
    )]
    pub(in crate::video) fn replace_validated(
        &mut self,
        id: u64,
        url: String,
        language: &str,
        label: Option<&str>,
        force_dirty: bool,
    ) -> Option<TrackReplaceOutcome> {
        self.replace_validated_kind(id, TextTrackKind::WebVtt, url, language, label, force_dirty)
    }

    /// Replaces track `id` in place using an already-validated `kind` and `url`/source key,
    /// keeping its ID and whether it is active. Set `force_dirty` when underlying parsed cues
    /// changed even though the normalized metadata matches. Returns `None` if `id` does not exist.
    pub(in crate::video) fn replace_validated_kind(
        &mut self,
        id: u64,
        kind: TextTrackKind,
        url: String,
        language: &str,
        label: Option<&str>,
        force_dirty: bool,
    ) -> Option<TrackReplaceOutcome> {
        let language = language.trim().to_owned();
        let label = normalize_label(label);
        let track = self.tracks.iter_mut().find(|t| t.id == id)?;
        if !force_dirty
            && track.kind == kind
            && track.url == url
            && track.language == language
            && track.label == label
        {
            return Some(TrackReplaceOutcome { dom_dirty: false, view_dirty: false });
        }
        self.next_revision = self.next_revision.wrapping_add(1);
        track.revision = self.next_revision;
        track.kind = kind;
        track.url = url;
        track.language = language;
        track.label = label;
        let view_dirty = if self.active == Some(id) {
            let had_cues = !self.active_cues.is_empty();
            self.active_cues.clear();
            had_cues
        } else {
            false
        };
        Some(TrackReplaceOutcome { dom_dirty: true, view_dirty })
    }

    /// Removes track `id`. Returns `Some(view_dirty)` if removed, or `None` if unknown.
    pub(in crate::video) fn remove(&mut self, id: u64) -> Option<bool> {
        let pos = self.tracks.iter().position(|t| t.id == id)?;
        self.tracks.remove(pos);
        if self.active == Some(id) {
            self.active = None;
            self.active_cues.clear();
            Some(true)
        } else {
            Some(false)
        }
    }

    /// Removes all tracks and clears active state. Returns `(dom_dirty, view_dirty)`.
    pub(in crate::video) fn clear(&mut self) -> (bool, bool) {
        let dom_dirty = !self.tracks.is_empty();
        let view_dirty = self.active.is_some() || !self.active_cues.is_empty();
        self.tracks.clear();
        self.active = None;
        self.active_cues.clear();
        (dom_dirty, view_dirty)
    }

    /// Selects track `id` (or disables all tracks when `None`).
    /// Returns `Some(changed)` if valid, or `None` when `Some(id)` does not match a track.
    pub(in crate::video) fn select(&mut self, id: Option<u64>) -> Option<bool> {
        if let Some(target) = id
            && !self.contains(target)
        {
            return None;
        }
        if self.active == id {
            return Some(false);
        }
        self.active = id;
        self.active_cues.clear();
        Some(true)
    }

    /// Replaces the cached active cues after normalization, returning `true` if they changed.
    pub(in crate::video) fn set_active_cues(&mut self, cues: Vec<String>) -> bool {
        let normalized = normalize_cue_texts(cues);
        if self.active_cues == normalized {
            return false;
        }
        self.active_cues = normalized;
        true
    }

    /// Clears cached active cues, returning `true` if any were present.
    pub(in crate::video) fn clear_active_cues(&mut self) -> bool {
        if self.active_cues.is_empty() {
            return false;
        }
        self.active_cues.clear();
        true
    }
}
