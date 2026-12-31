//! Windows GPU post-present IME deferral and steady-disabled deduplication for `WindowFrame`.

use super::super::*;

/// Explicit state for Windows GPU post-present IME deferral within a single frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub enum DeferredIme {
    #[default]
    None,
    Pending,
}

thread_local! {
    static WIN32_IME_DISABLED_SYNCED: std::cell::RefCell<std::collections::VecDeque<u64>> =
        const { std::cell::RefCell::new(std::collections::VecDeque::new()) };
}

#[inline]
fn win32_ime_disabled_cached(window_id: u64) -> bool {
    window_id != 0 && WIN32_IME_DISABLED_SYNCED.with(|v| v.borrow().contains(&window_id))
}

fn set_win32_ime_disabled_cached(window_id: u64, synced: bool) {
    if window_id == 0 {
        return;
    }
    WIN32_IME_DISABLED_SYNCED.with(|v| {
        let mut v = v.borrow_mut();
        if synced {
            if !v.contains(&window_id) {
                if v.len() >= 64 {
                    v.pop_front();
                }
                v.push_back(window_id);
            }
        } else if let Some(pos) = v.iter().position(|&id| id == window_id) {
            v.swap_remove_back(pos);
        }
    });
}

impl WindowFrame<'_> {
    /// Flushes Win32 IME sync deferred out of `sync_after_step_inner` once presentation has
    /// released the DX12 `SurfaceTexture` and exited `FrameStage::Redraw`, discarding it on
    /// terminal or active GPU device loss. Skips redundant `has_focus()` and `sync_ime` calls
    /// when this window is already synced in the steady disabled (non-IME) state.
    #[doc(hidden)] pub fn flush_deferred_win32_ime(&mut self) {
        if self.state.win32_ime != DeferredIme::Pending {
            return;
        }
        self.state.win32_ime = DeferredIme::None;
        if self.host.poll_gpu_loss() || self.host.gpu.as_ref().is_none_or(|(gpu, _)| gpu.is_lost())
        {
            return;
        }
        let Some(l) = self.host.win.as_ref() else {
            return;
        };
        let rt = self.host.app.rt_mut();
        let window_id = rt.residency_window_id();
        let steady_disabled = !self.host.ime.is_os_associated()
            && rt.window_ime_area().is_none()
            && !rt.has_secure_focus()
            && rt.edit.ime_purpose == crate::ImePurpose::Normal;
        if steady_disabled && win32_ime_disabled_cached(window_id) {
            return;
        }
        crate::input::host_events::sync_ime(
            &l.window,
            rt,
            &mut self.host.ime,
            l.window.has_focus(),
        );
        let after_disabled = !self.host.ime.is_os_associated()
            && rt.window_ime_area().is_none()
            && !rt.has_secure_focus()
            && rt.edit.ime_purpose == crate::ImePurpose::Normal;
        set_win32_ime_disabled_cached(window_id, after_disabled);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        WIN32_IME_DISABLED_SYNCED, set_win32_ime_disabled_cached, win32_ime_disabled_cached,
    };

    #[test]
    fn win32_ime_disabled_cache_tracks_and_clears_windows() {
        assert!(!win32_ime_disabled_cached(0));
        set_win32_ime_disabled_cached(0, true);
        assert!(!win32_ime_disabled_cached(0));

        let id = 9_900_001u64;
        set_win32_ime_disabled_cached(id, false);
        assert!(!win32_ime_disabled_cached(id));
        set_win32_ime_disabled_cached(id, true);
        assert!(win32_ime_disabled_cached(id));
        set_win32_ime_disabled_cached(id, false);
        assert!(!win32_ime_disabled_cached(id));
    }

    #[test]
    fn win32_ime_disabled_cache_evicts_oldest_and_deduplicates() {
        WIN32_IME_DISABLED_SYNCED.with(|v| v.borrow_mut().clear());
        let base = 9_910_000u64;
        for i in 0..64u64 {
            set_win32_ime_disabled_cached(base + i, true);
        }
        set_win32_ime_disabled_cached(base + 10, true);
        assert!(win32_ime_disabled_cached(base));
        assert_eq!(WIN32_IME_DISABLED_SYNCED.with(|v| v.borrow().len()), 64);

        set_win32_ime_disabled_cached(base + 64, true);
        assert!(!win32_ime_disabled_cached(base));
        assert!(win32_ime_disabled_cached(base + 1));
        assert!(win32_ime_disabled_cached(base + 64));

        set_win32_ime_disabled_cached(base + 32, false);
        assert!(!win32_ime_disabled_cached(base + 32));
        assert!(win32_ime_disabled_cached(base + 64));
        assert_eq!(WIN32_IME_DISABLED_SYNCED.with(|v| v.borrow().len()), 63);

        WIN32_IME_DISABLED_SYNCED.with(|v| v.borrow_mut().clear());
    }
}
