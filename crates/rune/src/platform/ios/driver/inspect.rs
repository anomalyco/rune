//! `--inspect-socket` helpers for iOS [`BoxedApp`](super::BoxedApp).

use crate::ColorScheme;
use crate::runtime::{AppDriver, RuntimeCore};

use super::{BoxedApp, effective_dark};

impl<S: 'static> BoxedApp<S> {
    pub(super) fn inspect_rt_inner(&self) -> Option<&RuntimeCore> {
        self.host.as_ref().map(|h| h.runtime().core())
    }

    pub(super) fn inspect_with_driver_inner(
        &mut self,
        f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver),
    ) {
        let Some(host) = self.host.as_mut() else {
            return;
        };
        {
            let (core, mut app) = host.runtime_mut().split_mut();
            f(core, &mut app);
        }
        host.flush_clipboard();
    }

    pub(super) fn inspect_set_color_scheme_inner(&mut self, scheme: ColorScheme) {
        self.color_scheme = scheme;
        let dark = effective_dark(scheme, self.system_dark);
        if let Some(host) = &mut self.host {
            let rt = host.runtime_mut();
            rt.core_mut().host.set_color_scheme(scheme);
            rt.set_system_dark(dark);
        }
    }
}