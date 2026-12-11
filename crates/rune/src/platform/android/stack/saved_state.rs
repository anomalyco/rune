//! Saved-state serialization and restoration for Android's in-activity [`PageStack`].
//!
//! Captures both per-page app bytes (`App::on_save_state`) and the bottom-to-top `visible_stack`
//! window keys in a single `RNSS0001` envelope bounded by [`MAX_SAVED_STATE_BYTES`] (`256 KiB`),
//! and restores them before `AppSpec::setup` and the first `view` on cold restart.

use crate::app::saved_state::{
    BundleEncodeError, MAX_SAVED_STATE_BYTES, SaveOutcome, SavedBundle, encode_bundle,
};
use crate::windows::AnyWindowSpec;

use super::PageStack;

impl PageStack {
    fn find_slot_by_key(&self, key: &str) -> Option<usize> {
        self.slots
            .iter()
            .enumerate()
            .find_map(|(slot, page)| page.as_deref().filter(|p| p.key() == key).map(|_| slot))
    }

    /// Serializes live pages' `App::on_save_state` payloads and the current `visible_stack` keys
    /// into a single `RNSS0001` envelope capped at [`MAX_SAVED_STATE_BYTES`].
    ///
    /// Returns `None` without panicking when nothing needs to be persisted (no app bytes and only
    /// the single root page visible) or when any page or the combined bundle exceeds the 256 KiB
    /// Binder-safe limit.
    pub(crate) fn save_state(&mut self) -> Option<Vec<u8>> {
        let mut owned_entries: Vec<(String, Vec<u8>)> = Vec::new();
        for page in self.slots.iter_mut().flatten() {
            match page.save_state() {
                SaveOutcome::Empty => {}
                SaveOutcome::Bytes(bytes) => {
                    owned_entries.push((page.key().to_owned(), bytes));
                }
                SaveOutcome::Oversized(actual) => {
                    eprintln!(
                        "rune: skipping Android saved state for window {:?} ({actual} bytes exceeds {MAX_SAVED_STATE_BYTES}-byte limit)",
                        page.key(),
                    );
                    return None;
                }
            }
        }

        let visible_keys: Vec<&str> = self
            .visible_stack
            .iter()
            .filter_map(|&slot| self.slots.get(slot)?.as_deref().map(|p| p.key()))
            .collect();
        let entry_refs: Vec<(&str, &[u8])> = owned_entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_slice()))
            .collect();

        match encode_bundle(&visible_keys, &entry_refs) {
            Ok(bytes) => Some(bytes),
            Err(BundleEncodeError::Empty) => None,
            Err(BundleEncodeError::Oversized { actual, max }) => {
                eprintln!(
                    "rune: dropping oversized Android saved-state bundle ({actual} bytes exceeds {max}-byte limit)",
                );
                None
            }
            Err(BundleEncodeError::InvalidStructure) => {
                eprintln!("rune: dropping malformed Android saved-state bundle");
                None
            }
        }
    }

    /// Replaces the stack with `specs` and restores `bundle` (per-page bytes and visible page
    /// stack order) before `AppSpec::setup` and the first `view`.
    pub(crate) fn set_initial_with_saved_state(
        &mut self,
        specs: Vec<AnyWindowSpec>,
        mut bundle: Option<SavedBundle>,
    ) {
        self.shutdown();
        let flat = crate::windows::flatten(specs);
        let mut registered: Vec<(usize, bool)> = Vec::with_capacity(flat.len());
        for (index, spec) in flat.into_iter().enumerate() {
            if let Some(entry) = self.register_spec(spec, index == 0) {
                registered.push(entry);
            }
        }
        if registered.is_empty() {
            return;
        }

        let saved_visible_keys = if let Some(b) = bundle.as_mut() {
            for &(slot, _) in &registered {
                if let Some(Some(page)) = self.slots.get_mut(slot) {
                    page.clear_staged_initial_saved_state();
                }
            }
            if b.raw_root {
                if let Some(bytes) = b.take_root_bytes()
                    && let Some(Some(root)) = self.slots.get_mut(0)
                {
                    let applied = root.apply_saved_state(&bytes);
                    drop(applied);
                }
            } else {
                for &(slot, _) in &registered {
                    let key = self
                        .slots
                        .get(slot)
                        .and_then(Option::as_deref)
                        .map(|p| p.key().to_owned());
                    if let Some(key) = key
                        && let Some(bytes) = b.take_entry(&key)
                        && let Some(Some(page)) = self.slots.get_mut(slot)
                    {
                        let applied = page.apply_saved_state(&bytes);
                        drop(applied);
                    }
                }
                for (key, bytes) in std::mem::take(&mut b.entries) {
                    if !bytes.is_empty() && bytes.len() <= MAX_SAVED_STATE_BYTES {
                        self.pending_saved_states.insert(key, bytes);
                    }
                }
            }
            std::mem::take(&mut b.visible_stack)
        } else {
            Vec::new()
        };

        for &(slot, _) in &registered {
            if let Some(Some(page)) = self.slots.get_mut(slot) {
                let delivered = page.deliver_initial_saved_state();
                drop(delivered);
            }
        }

        self.push_visible(0);
        if !saved_visible_keys.is_empty() {
            let opened = self.drain_opened();
            drop(opened);
            for key in &saved_visible_keys {
                if let Some(slot) = self.find_slot_by_key(key)
                    && slot != 0
                {
                    self.push_visible(slot);
                }
            }
        } else {
            for &(slot, start_visible) in &registered {
                if slot != 0 && start_visible {
                    self.push_visible(slot);
                }
            }
        }

        let pumped = self.pump();
        drop(pumped);
    }

    /// Applies a saved-state bundle to an already-live stack (for example when an embedding host
    /// calls `RuneView.restoreSavedState(bytes)` after construction).
    pub(crate) fn apply_saved_bundle(&mut self, mut bundle: SavedBundle) -> bool {
        if bundle.is_empty() {
            return false;
        }
        let mut changed = false;
        if bundle.raw_root {
            if let Some(bytes) = bundle.take_root_bytes()
                && let Some(Some(root)) = self.slots.get_mut(0)
            {
                changed |= root.apply_saved_state(&bytes);
            }
        } else {
            let slot_count = self.slots.len();
            for slot in 0..slot_count {
                let key = self
                    .slots
                    .get(slot)
                    .and_then(Option::as_deref)
                    .map(|p| p.key().to_owned());
                if let Some(key) = key
                    && let Some(bytes) = bundle.take_entry(&key)
                    && let Some(Some(page)) = self.slots.get_mut(slot)
                {
                    changed |= page.apply_saved_state(&bytes);
                }
            }
            for (key, bytes) in std::mem::take(&mut bundle.entries) {
                if !bytes.is_empty() && bytes.len() <= MAX_SAVED_STATE_BYTES {
                    self.pending_saved_states.insert(key, bytes);
                }
            }
        }

        if !bundle.visible_stack.is_empty() {
            changed |= self.drain_opened();
            for key in &bundle.visible_stack {
                if let Some(slot) = self.find_slot_by_key(key)
                    && slot != 0
                {
                    if self.visible_stack.last().copied() != Some(slot) {
                        self.push_visible(slot);
                        changed = true;
                    }
                }
            }
        }

        changed |= self.pump();
        changed
    }
}