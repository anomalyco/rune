//! `--inspect-socket` helpers for iOS [`BoxedApp`](super::BoxedApp).

use crate::ColorScheme;
use crate::runtime::{AppDriver, RuntimeCore};

use super::{BoxedApp, effective_dark};

impl BoxedApp {
    pub(super) fn inspect_rt_inner(&self) -> Option<&RuntimeCore> {
        self.state.core()
    }

    pub(super) fn inspect_with_driver_inner(
        &mut self,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) {
        let Some(host) = self.host.as_ref() else {
            return;
        };
        self.state.with_driver(f);
        if let Some(core) = self.state.core_mut() {
            host.flush_clipboard(core);
        }
    }

    pub(super) fn inspect_set_color_scheme_inner(&mut self, scheme: ColorScheme) {
        self.color_scheme = scheme;
        let dark = effective_dark(scheme, self.system_dark);
        if let Some(rt) = self.state.core_mut() {
            rt.host.set_color_scheme(scheme);
            rt.set_system_dark(dark);
        }
    }
}
