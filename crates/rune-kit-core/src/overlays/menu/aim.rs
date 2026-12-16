//! Per-runtime submenu safe-triangle (aim-cone) wrapper over [`rune_headless::MenuAimTracker`].
//!
//! Stores each runtime's [`MenuAimStore`] in a `rune::runtime_slot` so independent runtimes on
//! the same thread keep isolated aim-cone state while all geometry, stall caps, and grace timers
//! live in `rune_headless::menu_aim`.

use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::time::Duration;

use rune_headless::MenuAimTracker;

/// Minimum tracked-holder count before sweeping dead tokens on acquisition.
const MAX_TRACKED_HOLDERS: usize = 64;

/// Per-runtime menu geometry and safe-triangle aim-cone state.
///
/// Tracks mounted menus via weak tokens rather than commit generations so memoized or
/// relayout-only commits keep active submenu geometry intact until every menu unmounts.
pub(super) struct MenuAimStore {
    tracker: MenuAimTracker,
    live: Vec<Weak<()>>,
    prune_at: usize,
}

impl Default for MenuAimStore {
    fn default() -> Self {
        Self { tracker: MenuAimTracker::default(), live: Vec::new(), prune_at: MAX_TRACKED_HOLDERS }
    }
}

fn rest_aim_store(store: &mut MenuAimStore, _commit_gen: u64) {
    store.live.retain(|w| w.strong_count() > 0);
    store.prune_at = store.live.len().saturating_mul(2).max(MAX_TRACKED_HOLDERS);
    if store.live.is_empty() {
        store.tracker = MenuAimTracker::new();
        store.live.shrink_to_fit();
    } else {
        let cap = store.live.len().saturating_mul(2).max(8);
        if store.live.capacity() > cap {
            store.live.shrink_to(cap);
        }
    }
}

pub(super) fn aim_store() -> (Rc<RefCell<MenuAimStore>>, Rc<()>) {
    let slot = rune::runtime_slot(MenuAimStore::default, Some(rest_aim_store));
    let token = Rc::new(());
    {
        let mut store = slot.borrow_mut();
        if store.live.len() >= store.prune_at {
            store.live.retain(|w| w.strong_count() > 0);
            store.prune_at = store.live.len().saturating_mul(2).max(MAX_TRACKED_HOLDERS);
        }
        store.live.push(Rc::downgrade(&token));
    }
    (slot, token)
}

impl MenuAimStore {
    #[cfg(test)]
    pub(super) fn live_holders(&self) -> usize {
        self.live.iter().filter(|w| w.strong_count() > 0).count()
    }

    pub(super) fn record_layout(&mut self, menu_key: &str, rect: [f32; 4]) {
        self.tracker.record_layout(menu_key, rect);
    }

    pub(super) fn sync_open_sub(&mut self, menu_key: &str, open_sub_key: Option<&str>) {
        self.tracker.sync_open_submenu(menu_key, open_sub_key);
    }

    pub(super) fn record_pointer_move(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
    ) {
        self.tracker.record_pointer_move(menu_key, parent_menu_key, pos, now);
    }

    pub(super) fn remaining_grace(
        &mut self,
        menu_key: &str,
        open_sub_key: &str,
        now: f64,
    ) -> Option<Duration> {
        self.tracker.remaining_grace(menu_key, open_sub_key, now)
    }
}
