use super::*;
use crate::runtime::RuntimeCore;
pub(crate) use rune_el::runtime::cx::shader_status::{ShaderStatusCell, note_shader_read};

impl RuntimeCore {
    /// Current stored [`ShaderStatus`](crate::ShaderStatus) for `spec`
    /// ([`ShaderStatus::Pending`](crate::ShaderStatus::Pending) when unseen or compiling).
    #[inline]
    pub(crate) fn shader_status(&self, spec: &crate::ShaderSpec) -> crate::ShaderStatus {
        crate::runtime::hooks::register_shader();
        self.host.shader_statuses.get(spec.content_hash())
    }

    /// Shorthand for `self.shader_status(spec).is_ready()`.
    #[inline]
    pub(crate) fn is_shader_ready(&self, spec: &crate::ShaderSpec) -> bool {
        self.shader_status(spec).is_ready()
    }

    /// Updates `spec`'s stored [`ShaderStatus`](crate::ShaderStatus), marking the view dirty and
    /// notifying the live waker when the status changed for a shader queried by the last committed
    /// view (or a reused `memo` / `region`).
    pub fn set_shader_status(&mut self, spec: &crate::ShaderSpec, status: crate::ShaderStatus) {
        crate::runtime::hooks::register_shader();
        let hash = spec.content_hash();
        let changed = self.sync_shader_statuses_from(|_, report| report(hash, status));
        if changed {
            self.live_wake().notify();
        }
    }

    /// Applies one or more `(content_hash, status)` updates from a renderer without allocating,
    /// marking the view dirty when at least one shader watched by the last committed view changed
    /// status. Returns whether any watched shader changed.
    pub(crate) fn sync_shader_statuses_from(
        &mut self,
        sync: impl FnOnce(&[u64], &mut dyn FnMut(u64, crate::ShaderStatus)),
    ) -> bool {
        let reads = &self.host.shader_status_reads;
        let statuses = &self.host.shader_statuses;
        let mut watched_changed = false;
        sync(reads, &mut |hash, status| {
            if statuses.set(hash, status) && reads.contains(&hash) {
                watched_changed = true;
            }
        });
        if watched_changed {
            self.commit.dirty = true;
        }
        watched_changed
    }

    /// Clears all settled shader statuses (called when a window's GPU renderer is torn down or
    /// lost so subsequent frames report `Pending` until recompiled on the new device).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn clear_shader_statuses(&self) {
        self.host.shader_statuses.clear();
    }

    /// Clears all settled shader statuses and marks the view dirty when at least one shader
    /// watched by the last committed view transitioned back to `Pending` (used on overlay
    /// teardown and GPU-to-CPU fallback so views rebuild off stale `Ready` branches).
    pub(crate) fn reset_shader_statuses(&mut self) -> bool {
        let watched_changed =
            self.host.shader_statuses.clear_checking(&self.host.shader_status_reads);
        if watched_changed {
            self.commit.dirty = true;
        }
        watched_changed
    }
}

#[cfg(test)]
#[path = "shader_status_tests.rs"]
mod tests;
