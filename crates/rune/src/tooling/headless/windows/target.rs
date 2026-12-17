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
    /// window first, then remaining live windows front to back.
    pub(in crate::tooling::headless) fn probe_order(&self) -> Vec<usize> {
        let mut order = Vec::with_capacity(self.windows.len());
        if let Some(a) = self.active
            && !self.windows[a].finished()
        {
            order.push(a);
        }
        for &i in self.z.iter().rev() {
            if Some(i) != self.active && !self.windows[i].finished() {
                order.push(i);
            }
        }
        order
    }

    pub(in crate::tooling::headless) fn default_target(&self) -> usize {
        self.active
            .filter(|&i| !self.windows[i].finished())
            .or_else(|| self.capture.filter(|&i| !self.windows[i].finished()))
            .or_else(|| self.z.iter().rev().copied().find(|&i| !self.windows[i].finished()))
            .unwrap_or(0)
    }

    /// Whether window `i` is the explicitly requested `--window KEY` target and still live.
    pub(super) fn is_selected_target(&self, i: usize) -> bool {
        self.target_key.is_some() && self.capture == Some(i) && !self.windows[i].finished()
    }

    /// Whether window `i` can hold script focus and pointer capture. An explicit `--window KEY`
    /// capture target stays scriptable even when registered `visible: false` or
    /// `click_through: true`, matching single-window headless runs where `--snap`, `--tree`, and
    /// `--script` always drive the captured window.
    pub(super) fn can_script_window(&self, i: usize) -> bool {
        self.windows[i].can_key() || self.is_selected_target(i)
    }

    /// Single window index that element key lookups are scoped to once `--window KEY` is live,
    /// so missing or clipped keys never fall through to another window (such as the primary one).
    fn scoped_key_window(&self) -> Option<usize> {
        if self.target_key.is_none() || !self.capture.is_some_and(|i| !self.windows[i].finished()) {
            return None;
        }
        let idx = self.default_target();
        self.windows.get(idx).filter(|w| !w.finished()).map(|_| idx)
    }

    fn find_key_window(&self, key: &str) -> usize {
        if let Some(idx) = self.scoped_key_window() {
            return idx;
        }
        self.probe_order()
            .into_iter()
            .find(|&i| self.windows[i].visible() && self.windows[i].app.rt().find_shown(key).is_ok())
            .unwrap_or_else(|| self.default_target())
    }

    /// Resolves which window and view point a script event targets.
    pub(in crate::tooling::headless) fn resolve_script_target(&mut self, e: &Ev) -> Result<(usize, (f32, f32)), String> {
        if e.kind.is_down() {
            self.pointer_captured = None;
        }
        let target_idx = match &e.pos {
            Pos::Key(key) => self.find_key_window(key),
            Pos::Toward(key, _) => {
                if let Some(cap) = self.pointer_captured && self.windows[cap].drag_target.is_some() {
                    cap
                } else {
                    self.find_key_window(key)
                }
            }
            _ if matches!(e.kind, Kind::Move) || e.kind.is_up() => {
                self.pointer_captured.unwrap_or_else(|| self.default_target())
            }
            _ => self.default_target(),
        };
        if e.kind.is_down() && self.active != Some(target_idx) && self.can_script_window(target_idx) {
            if self.windows[target_idx].visible() {
                self.bring_to_front(target_idx);
            }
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
        if let Some(idx) = self.scoped_key_window() {
            return self.windows[idx].app.rt().find(key).is_some();
        }
        self.probe_order()
            .into_iter()
            .any(|i| self.windows[i].visible() && self.windows[i].app.rt().find(key).is_some())
    }

    /// Applies mid-run host accessibility overrides to every live window and remembers them for
    /// windows opened later in the same run.
    pub(in crate::tooling::headless) fn apply_prefs(&mut self, patch: crate::tooling::LivePrefs) {
        self.script_prefs.merge_from(patch);
        for w in &mut self.windows {
            if !w.finished() {
                patch.apply_to(w.app.rt_mut());
            }
        }
    }
}
