//! Script targeting for a headless run: which hosted window a keyed event or lookup goes to,
//! the order windows are probed in, and the live window the script drives.

use super::*;
use crate::tooling::{Ev, Kind, Pos, script_point};

impl WindowPool {
    /// Switches the active script window to the live window keyed `key`.
    pub(in crate::tooling::headless) fn select_window(&mut self, key: &str) -> Result<usize, String> {
        let idx = self
            .windows
            .iter()
            .rposition(|w| !w.finished() && w.key == key)
            .ok_or_else(|| format!("script: no open window with key {key:?}"))?;
        if self.windows[idx].visible() {
            self.bring_to_front(idx);
        }
        self.focus(Some(idx));
        Ok(idx)
    }

    /// Order to probe windows when resolving a keyed element or global shortcut/menu: active
    /// window first, then remaining windows front to back.
    pub(in crate::tooling::headless) fn probe_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.windows.len());
        if let Some(a) = self.active {
            order.push(a);
        }
        for &i in self.z.iter().rev() {
            if Some(i) != self.active {
                order.push(i);
            }
        }
        order
    }

    pub(in crate::tooling::headless) fn default_target(&self) -> usize {
        self.active.or(self.capture).unwrap_or(0)
    }

    /// Resolves which window and view point a script event targets.
    pub(in crate::tooling::headless) fn resolve_script_target(&mut self, e: &Ev) -> Result<(usize, (f32, f32)), String> {
        if e.kind.is_down() {
            self.pointer_captured = None;
        }
        let target_idx = match &e.pos {
            Pos::Key(key) => {
                self.probe_order()
                    .into_iter()
                    .find(|&i| self.windows[i].visible() && self.windows[i].app.rt().find_shown(key).is_ok())
                    .unwrap_or_else(|| self.default_target())
            }
            Pos::Toward(key, _) => {
                if let Some(cap) = self.pointer_captured && self.windows[cap].drag_target.is_some() {
                    cap
                } else {
                    self.probe_order()
                        .into_iter()
                        .find(|&i| self.windows[i].visible() && self.windows[i].app.rt().find_shown(key).is_ok())
                        .unwrap_or_else(|| self.default_target())
                }
            }
            _ if matches!(e.kind, Kind::Move) || e.kind.is_up() => {
                self.pointer_captured.unwrap_or_else(|| self.default_target())
            }
            _ => self.default_target(),
        };
        if e.kind.is_down() && self.active != Some(target_idx) && self.windows[target_idx].can_key() {
            self.bring_to_front(target_idx);
            self.focus(Some(target_idx));
        }
        let win = &mut self.windows[target_idx];
        if e.kind.is_down() {
            win.drag_target = None;
        }
        let pt = script_point(win.app.rt(), e, win.last_down, &mut win.drag_target)?;
        if e.kind.is_down() {
            win.last_down = pt;
            self.pointer_captured = Some(target_idx);
        }
        if e.kind.is_up() {
            win.drag_target = None;
            self.pointer_captured = None;
        }
        Ok((target_idx, pt))
    }

    pub(in crate::tooling::headless) fn any_has_key(&self, key: &str) -> bool {
        self.probe_order()
            .into_iter()
            .any(|i| self.windows[i].visible() && self.windows[i].app.rt().find(key).is_some())
    }
}
