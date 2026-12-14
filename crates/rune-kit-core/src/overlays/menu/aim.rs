//! Per-runtime submenu safe-triangle (aim-cone) wrapper over [`rune_headless::MenuAimTracker`].
//!
//! Stores each runtime's [`MenuAimStore`] in a `rune::runtime_slot` so independent runtimes on
//! the same thread keep isolated aim-cone state while all geometry, stall caps, and grace timers
//! live in `rune_headless::menu_aim`.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use rune_headless::MenuAimTracker;

/// Per-runtime menu geometry and safe-triangle aim-cone state.
#[derive(Default)]
pub(super) struct MenuAimStore(MenuAimTracker);

pub(super) fn aim_store() -> Rc<RefCell<MenuAimStore>> {
    rune::runtime_slot(MenuAimStore::default, None)
}

impl MenuAimStore {
    pub(super) fn record_layout(&mut self, menu_key: &str, rect: [f32; 4]) {
        self.0.record_layout(menu_key, rect);
    }

    pub(super) fn sync_open_sub(&mut self, menu_key: &str, open_sub_key: Option<&str>) {
        self.0.sync_open_submenu(menu_key, open_sub_key);
    }

    pub(super) fn record_pointer_move(
        &mut self,
        menu_key: &str,
        parent_menu_key: Option<&str>,
        pos: [f32; 2],
        now: f64,
    ) {
        self.0.record_pointer_move(menu_key, parent_menu_key, pos, now);
    }

    pub(super) fn remaining_grace(
        &mut self,
        menu_key: &str,
        open_sub_key: &str,
        now: f64,
    ) -> Option<Duration> {
        self.0.remaining_grace(menu_key, open_sub_key, now)
    }
}
