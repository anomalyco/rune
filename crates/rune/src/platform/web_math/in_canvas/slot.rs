//! Live slot wrapper unifying in-canvas windows and overlays inside [`super::host::InCanvasManager`].

use crate::runtime::{AppDriver, RuntimeCore};
use crate::KeyPolicy;

use super::overlay::InCanvasOverlay;
use super::window::InCanvasWindow;
use super::{FrameMetrics, HitRegion, ZBand};

/// One live entry inside [`super::host::InCanvasManager`].
pub(super) enum Slot {
    Window(Box<dyn InCanvasWindow>),
    Overlay(Box<dyn InCanvasOverlay>),
}

impl Slot {
    pub(super) fn z_band(&self) -> ZBand {
        match self {
            Self::Window(w) => ZBand::for_window(w.always_on_top()),
            Self::Overlay(o) => o.z_band(),
        }
    }

    pub(super) fn visible(&self) -> bool {
        match self {
            Self::Window(w) => w.visible(),
            Self::Overlay(o) => o.visible(),
        }
    }

    pub(super) fn key(&self) -> Option<&str> {
        match self {
            Self::Window(w) => Some(w.key()),
            Self::Overlay(_) => None,
        }
    }

    pub(super) fn outer(&self) -> [f32; 4] {
        match self {
            Self::Window(w) => w.outer(),
            Self::Overlay(o) => o.rect(),
        }
    }

    pub(super) fn content(&self) -> [f32; 4] {
        match self {
            Self::Window(w) => w.metrics().content_from_outer(w.outer()),
            Self::Overlay(o) => o.rect(),
        }
    }

    pub(super) fn metrics(&self) -> FrameMetrics {
        match self {
            Self::Window(w) => w.metrics(),
            Self::Overlay(_) => FrameMetrics::borderless(),
        }
    }

    pub(super) fn accepts_focus(&self) -> bool {
        match self {
            Self::Window(w) => w.visible(),
            Self::Overlay(o) => o.visible() && o.keys() != KeyPolicy::None,
        }
    }

    pub(super) fn rt(&self) -> Option<&RuntimeCore> {
        match self {
            Self::Window(w) => w.rt(),
            Self::Overlay(o) => Some(o.rt()),
        }
    }

    pub(super) fn rt_mut(&mut self) -> Option<&mut RuntimeCore> {
        match self {
            Self::Window(w) => w.rt_mut(),
            Self::Overlay(o) => Some(o.rt_mut()),
        }
    }

    pub(super) fn with_driver(&mut self, f: &mut dyn FnMut(&mut RuntimeCore, &mut dyn AppDriver)) {
        match self {
            Self::Window(w) => w.with_driver(f),
            Self::Overlay(o) => o.with_driver(f),
        }
    }

    pub(super) fn set_window_focus(&mut self, focused: bool) -> bool {
        let mut changed = false;
        self.with_driver(&mut |rt, app| {
            changed = rt.window_focus(app, focused);
        });
        changed
    }

    pub(super) fn hit_test(&self, pos: (f32, f32)) -> Option<HitRegion> {
        match self {
            Self::Window(w) => {
                if !w.visible() || w.click_through() {
                    return None;
                }
                w.metrics().hit_test(w.outer(), pos)
            }
            Self::Overlay(o) => o.accepts_pointer(pos).then_some(HitRegion::Content),
        }
    }

    pub(super) fn collect_click_through(&self, out: &mut Vec<f32>) -> bool {
        match self {
            Self::Window(w) => {
                if !w.visible() || w.click_through() {
                    return false;
                }
                let [x, y, ww, wh] = w.outer();
                if ww > 0.0 && wh > 0.0 {
                    out.extend_from_slice(&[x, y, x + ww, y + wh]);
                }
                w.rt().is_some_and(|rt| {
                    rt.pressing() || rt.pointer_captured() || rt.touching() || rt.popup_menu().is_some() || rt.has_window_modal()
                })
            }
            Self::Overlay(o) => o.collect_click_through(out),
        }
    }
}
