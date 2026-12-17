//! Trackpad scroll, pinch, and rotation bridge helpers on [`BoxedApp`].

use crate::Mods;
use crate::platform::ios::trackpad::{TrackpadOutput, apply_trackpad_output};

use super::BoxedApp;

impl BoxedApp {
    pub(super) fn trackpad_impl(&mut self, output: TrackpadOutput, mods: Mods) {
        if self.host.is_none() {
            return;
        }
        let dispatch = &mut self.trackpad_dispatch;
        let mut output = Some(output);
        self.state.with_scoped_driver(&mut |core, app| {
            if let Some(output) = output.take() {
                apply_trackpad_output(core, app, output, mods, dispatch);
            }
        });
    }
}
