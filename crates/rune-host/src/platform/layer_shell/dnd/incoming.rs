//! Delivers incoming `FileStep`s to a layer-shell overlay and forwards drop feedback / `Ask`
//! completions to the display's shared Wayland data-device controller.

use crate::platform::layer_shell::{Input, LayerSurface, State};
use crate::platform::wayland::drop::wire::overlay as overlay_drop;
use crate::window::FileStep;

impl State {
    pub(super) fn push_file_step(&mut self, mut step: FileStep) {
        let live_mods = self
            .seat_xkb_mods(self.pointer_seat)
            .map_or_else(crate::Mods::default, |(mods, _)| mods);
        match &mut step {
            FileStep::EnterWith { mods, .. }
            | FileStep::EnterTextWith { mods, .. }
            | FileStep::EnterFilesAndTextWith { mods, .. }
            | FileStep::MoveWith { mods, .. }
            | FileStep::DropWith { mods, .. }
            | FileStep::DropTextWith { mods, .. }
            | FileStep::DropFilesAndTextWith { mods, .. }
            | FileStep::EnterOfferWith { mods, .. }
            | FileStep::DropOfferWith { mods, .. }
                if *mods == crate::Mods::default() =>
            {
                *mods = live_mods;
            }
            _ => {}
        }
        match (&step, self.input.last_mut()) {
            (FileStep::Move(pos), Some(Input::FileDrop(FileStep::Move(prev)))) => {
                *prev = *pos;
                return;
            }
            (
                FileStep::MoveWith { .. },
                Some(Input::FileDrop(prev @ FileStep::MoveWith { .. })),
            ) => {
                *prev = step;
                return;
            }
            _ => {}
        }
        self.input.push(Input::FileDrop(step));
    }
}

impl LayerSurface {
    /// Syncs this layer surface's hovered [`crate::DropFeedback`] to `wl_data_offer.accept` /
    /// `set_actions`.
    #[doc(hidden)]
    pub fn set_drop_feedback(&mut self, feedback: Option<&crate::DropFeedback>) {
        if let Some(reg) = &self.state.dnd.reg {
            overlay_drop::set_feedback(reg, feedback, self.globals.is_dead());
        }
    }

    /// True when this layer surface has a promised-file drag awaiting feedback for its latest move.
    #[doc(hidden)]
    pub fn has_pending_promised_drop_feedback(&self) -> bool {
        self.state
            .dnd
            .reg
            .as_ref()
            .is_some_and(|reg| overlay_drop::has_pending_promised_feedback(reg, self.globals.is_dead()))
    }

    /// Resolves or cancels a pending Wayland v3 `Ask` drop on this layer surface
    /// (`Tx::finish_drop`).
    #[doc(hidden)]
    pub fn finish_drop(&mut self, action: Option<rune_transfer::drag_out::DragOperation>) {
        if let Some(reg) = &self.state.dnd.reg {
            overlay_drop::finish_drop(reg, action, self.globals.is_dead());
        }
    }
}
