//! Trackpad scroll, pinch, and rotation bridge helpers on [`BoxedApp`].

use crate::Mods;
use crate::platform::ios::trackpad::{TrackpadOutput, apply_trackpad_output};

use super::BoxedApp;

impl<S: 'static> BoxedApp<S> {
    pub(super) fn trackpad_impl(&mut self, output: TrackpadOutput, mods: Mods) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        let dispatch = &mut self.trackpad_dispatch;
        host.runtime_mut().with_scoped_driver(|core, app| {
            apply_trackpad_output(core, &*app, output, mods, dispatch);
        });
    }
}