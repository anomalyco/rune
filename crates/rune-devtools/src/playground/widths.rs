//! Resizable widths for the playground's story list and right-hand column: dragged by their
//! separator edges, reset by double-clicking, and remembered across launches.

use super::*;
#[cfg(feature = "json")]
use crate::prefs::Prefs;
use crate::{Cursor, Drag, Phase};

#[doc(hidden)] pub const SIDEBAR_MIN: f32 = 150.0;
#[doc(hidden)] pub const SIDEBAR_MAX: f32 = 520.0;
#[doc(hidden)] pub const SIDE_MIN: f32 = 180.0;
#[doc(hidden)] pub const SIDE_MAX: f32 = 560.0;
#[doc(hidden)] pub const STAGE_MIN: f32 = 200.0;

#[cfg(feature = "json")]
const PREF_SIDEBAR: &str = "playground_sidebar_w";
#[cfg(feature = "json")]
const PREF_SIDE: &str = "playground_side_w";

#[derive(Default)]
#[doc(hidden)] pub struct Widths {
    #[doc(hidden)] pub load: Option<Box<dyn FnOnce() -> (f32, f32)>>,
    #[doc(hidden)] pub save: Option<Rc<dyn Fn(f32, f32)>>,
}

impl Widths {
    #[doc(hidden)] pub fn attach_prefs(&mut self, windowed: bool, title: &'static str) {
        if windowed && !cfg!(any(test, feature = "test-hooks")) && self.load.is_none() && self.save.is_none() {
            *self = Self::prefs(crate::tooling::app_id().unwrap_or(title));
        }
    }

    #[cfg(feature = "json")]
    #[doc(hidden)] pub fn prefs(app_id: &str) -> Self {
        let load_id = app_id.to_owned();
        let save_id = app_id.to_owned();
        Self {
            load: Some(Box::new(move || {
                let p = Prefs::open(&load_id);
                (p.get(PREF_SIDEBAR).unwrap_or(SIDEBAR), p.get(PREF_SIDE).unwrap_or(SIDE))
            })),
            save: Some(Rc::new(move |sidebar, side| {
                let mut p = Prefs::open(&save_id);
                if (sidebar - SIDEBAR).abs() < 0.5 {
                    p.remove(PREF_SIDEBAR).ok();
                } else {
                    p.set(PREF_SIDEBAR, &sidebar).ok();
                }
                if (side - SIDE).abs() < 0.5 {
                    p.remove(PREF_SIDE).ok();
                } else {
                    p.set(PREF_SIDE, &side).ok();
                }
            })),
        }
    }

    #[cfg(not(feature = "json"))]
    #[doc(hidden)] pub fn prefs(_app_id: &str) -> Self {
        Self::default()
    }
}

impl<S: 'static> Playground<S> {
    /// Keeps the story list's and side column's widths from one run to the next. Windowed apps
    /// that don't set this store them in `rune::prefs::Prefs` automatically when the `json`
    /// feature is enabled (a no-op when `json` is disabled).
    pub fn widths(mut self, load: impl FnOnce() -> (f32, f32) + 'static, save: impl Fn(f32, f32) + 'static) -> Self {
        self.inner_mut().widths = Widths { load: Some(Box::new(load)), save: Some(Rc::new(save)) };
        self
    }
}

#[doc(hidden)] pub fn clamp_pair(sidebar: f32, side: f32, viewport_w: f32) -> (f32, f32) {
    let side = side.clamp(SIDE_MIN, SIDE_MAX.min((viewport_w - SIDEBAR_MIN - STAGE_MIN - 2.0).max(SIDE_MIN)));
    let sidebar = sidebar.clamp(SIDEBAR_MIN, SIDEBAR_MAX.min((viewport_w - side - STAGE_MIN - 2.0).max(SIDEBAR_MIN)));
    (sidebar, side)
}

/// Window width in points whose playground stage area (between the two 1 pt separators) is
/// `stage_w` wide for `(sidebar, side)`, inverting [`clamp_pair`]. Below [`STAGE_MIN`], both
/// columns clamp to `(SIDEBAR_MIN, SIDE_MIN)`.
#[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
#[doc(hidden)] pub fn window_width_for_stage(sidebar: f32, side: f32, stage_w: f32) -> f32 {
    if stage_w >= STAGE_MIN {
        let sidebar = sidebar.clamp(SIDEBAR_MIN, SIDEBAR_MAX);
        let side = side.clamp(SIDE_MIN, SIDE_MAX);
        sidebar + side + 2.0 + stage_w
    } else {
        SIDEBAR_MIN + SIDE_MIN + 2.0 + stage_w
    }
}

impl Controls {
    #[doc(hidden)] pub fn set_widths(&mut self, sidebar: f32, side: f32) {
        if sidebar.is_finite() && sidebar > 0.0 {
            self.sidebar_w = sidebar.clamp(SIDEBAR_MIN, SIDEBAR_MAX).round();
        }
        if side.is_finite() && side > 0.0 {
            self.side_w = side.clamp(SIDE_MIN, SIDE_MAX).round();
        }
    }

    #[doc(hidden)] pub fn save_widths(&self) {
        if let Some(save) = &self.save_widths {
            save(self.sidebar_w, self.side_w);
        }
    }
}

impl LiveCore {
    #[doc(hidden)] pub fn load_widths(&mut self) {
        if let Some(load) = self.widths.load.take() {
            let (sidebar, side) = load();
            self.controls.set_widths(sidebar, side);
        }
    }

    #[doc(hidden)] pub fn widths(&self, viewport_w: f32) -> (f32, f32) {
        clamp_pair(self.controls.sidebar_w, self.controls.side_w, viewport_w)
    }

    #[cfg_attr(any(target_arch = "wasm32", not(any(feature = "tooling", all(debug_assertions, feature = "json")))), allow(dead_code))]
    #[doc(hidden)] pub fn window_size_for_stage(&self, stage: (f32, f32)) -> (f32, f32) {
        (window_width_for_stage(self.controls.sidebar_w, self.controls.side_w, stage.0), stage.1)
    }

    #[doc(hidden)] pub fn sidebar_edge(&self, sidebar_w: f32, viewport: (f32, f32)) -> El {
        let vw = viewport.0;
        el().key("playground-sidebar-edge")
            .absolute(sidebar_w - 3.0, 0.0)
            .w(7.0)
            .h(viewport.1)
            .cursor(Cursor::ResizeColumn)
            .help("Drag to resize; double-click for the default width")
            .on_drag(move |c: &mut Controls, d: &mut Drag, tx: &mut Tx| {
                tx.instant();
                match d.phase {
                    Phase::Down => d.data = clamp_pair(c.sidebar_w, c.side_w, vw).0,
                    Phase::Move => {
                        let (_, side_w) = clamp_pair(c.sidebar_w, c.side_w, vw);
                        let max = SIDEBAR_MAX.min((vw - side_w - STAGE_MIN - 2.0).max(SIDEBAR_MIN));
                        c.sidebar_w = (d.data + d.dx).clamp(SIDEBAR_MIN, max).round();
                    }
                    Phase::Up if d.cancelled() => c.sidebar_w = d.data,
                    Phase::Up => c.save_widths(),
                }
            })
            .on_double_press(|c: &mut Controls, tx: &mut Tx| {
                tx.instant();
                c.sidebar_w = SIDEBAR;
                c.save_widths();
            })
    }

    #[doc(hidden)] pub fn side_edge(&self, side_w: f32, viewport: (f32, f32)) -> El {
        let vw = viewport.0;
        el().key("playground-side-edge")
            .absolute(vw - side_w - 4.0, 0.0)
            .w(7.0)
            .h(viewport.1)
            .cursor(Cursor::ResizeColumn)
            .help("Drag to resize; double-click for the default width")
            .on_drag(move |c: &mut Controls, d: &mut Drag, tx: &mut Tx| {
                tx.instant();
                match d.phase {
                    Phase::Down => d.data = clamp_pair(c.sidebar_w, c.side_w, vw).1,
                    Phase::Move => {
                        let (sidebar_w, _) = clamp_pair(c.sidebar_w, c.side_w, vw);
                        let max = SIDE_MAX.min((vw - sidebar_w - STAGE_MIN - 2.0).max(SIDE_MIN));
                        c.side_w = (d.data - d.dx).clamp(SIDE_MIN, max).round();
                    }
                    Phase::Up if d.cancelled() => c.side_w = d.data,
                    Phase::Up => c.save_widths(),
                }
            })
            .on_double_press(|c: &mut Controls, tx: &mut Tx| {
                tx.instant();
                c.side_w = SIDE;
                c.save_widths();
            })
    }
}
