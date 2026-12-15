//! Runtime feed-channel switching, stage finalization, and cross-channel verification helpers for
//! [`super::Linux`].

#![forbid(unsafe_code)]

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use crate::engine::UpdateEngine;
use crate::feed::{ChannelSwitch, Feed, FeedCandidate};

use super::{InstallKind, Linux, Staged, receipt};

impl Linux {
    pub(super) fn resolve_external_url(&self, cand: Option<&FeedCandidate>) -> Option<String> {
        let (slug, prefer_fallback) = match self.kind {
            InstallKind::UnpackedInPlace { .. } => (self.appimage_fallback_key.as_str(), true),
            InstallKind::AppImageInPlace { .. }
            | InstallKind::AppImageExternal
            | InstallKind::Deb
            | InstallKind::Rpm => (self.target_key.as_str(), false),
        };
        self.engine
            .external_download_url_for(cand, slug, prefer_fallback)
    }

    /// Resolves **strictly** the canonical external installer URL (AppImage / `.deb` / `.rpm`)
    /// without ever falling back to an in-app `.tar.zst` archive URL.
    pub(super) fn canonical_installer_url(&self) -> Option<String> {
        let (primary, legacy) = match self.kind {
            InstallKind::UnpackedInPlace { .. } | InstallKind::AppImageInPlace { .. } => (
                self.appimage_fallback_key.as_str(),
                self.legacy_appimage_fallback_key.as_str(),
            ),
            InstallKind::AppImageExternal | InstallKind::Deb | InstallKind::Rpm => {
                (self.target_key.as_str(), self.legacy_target_key.as_str())
            }
        };
        self.engine
            .external_installer_url_strict(primary)
            .or_else(|| self.engine.external_installer_url_strict(legacy))
    }
}

pub(super) fn finalize_stage_result(
    updates: &Path,
    staged_slot: &Mutex<Option<Staged>>,
    res: Result<Staged, String>,
    stage_root: &Path,
    persisted_ready_dir: Option<PathBuf>,
) -> Result<(), String> {
    let staged = res?;
    let keep_dir = staged.dir.clone();
    let prev = staged_slot.lock().ok().and_then(|mut s| s.replace(staged));
    if let Some(prev) = prev
        && prev.dir != keep_dir
    {
        fs::remove_dir_all(prev.dir).ok();
    }
    if let Some(old_dir) = persisted_ready_dir
        && old_dir != keep_dir
    {
        fs::remove_dir_all(old_dir).ok();
    }
    receipt::sweep_old_stages(updates, updates);
    if stage_root != updates {
        receipt::sweep_old_stages(stage_root, updates);
    }
    Ok(())
}

pub(super) fn verify_staged_channel(
    updates: &Path,
    staged: &Staged,
    staged_slot: &Mutex<Option<Staged>>,
    active_channel: &str,
) -> Result<(), String> {
    let in_mem_mismatch = staged
        .channel
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .is_some_and(|ch| ch != active_channel.trim());
    let disk_mismatch =
        receipt::read_staged_receipt(updates).is_some_and(|r| !r.matches_channel(active_channel));
    if in_mem_mismatch || disk_mismatch {
        receipt::clear_staged_receipt(updates);
        fs::remove_dir_all(&staged.dir).ok();
        if let Ok(mut slot) = staged_slot.lock() {
            *slot = None;
        }
        return Err(format!(
            "refusing to apply staged update from a different channel (active channel: '{active_channel}')"
        ));
    }
    Ok(())
}

pub(super) fn switch_feed_channel(
    engine: &UpdateEngine,
    updates: &Path,
    last_candidate: &Mutex<Option<FeedCandidate>>,
    staged_slot: &Mutex<Option<Staged>>,
    channel: &str,
    switch: ChannelSwitch,
    feed: Option<Arc<dyn Feed>>,
) -> Result<(), String> {
    let previous = engine.feed_channel();
    engine
        .set_feed_channel(channel, switch, feed)
        .map_err(|e| e.to_string())?;
    let next = engine.feed_channel();
    if let Ok(mut slot) = last_candidate.lock() {
        *slot = None;
    }
    let switched = previous.trim() != next.trim();
    let prev = staged_slot.lock().ok().and_then(|mut slot| {
        let drop_it = slot.as_ref().is_some_and(|st| {
            switched
                || st
                    .channel
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .is_some_and(|ch| ch != next.trim())
        });
        drop_it.then(|| slot.take()).flatten()
    });
    if let Some(st) = prev {
        fs::remove_dir_all(&st.dir).ok();
    }
    if let Some(r) = receipt::read_staged_receipt(updates)
        && (switched || !r.matches_channel(&next))
    {
        receipt::clear_staged_receipt(updates);
        if let Some(dir) = r.ready_dir(updates) {
            fs::remove_dir_all(&dir).ok();
        }
    }
    Ok(())
}
