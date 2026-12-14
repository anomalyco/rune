//! Element shader compilation readiness queries ([`Cx::shader_status`], [`Cx::is_shader_ready`],
//! [`Runtime::shader_status`](crate::Runtime::shader_status),
//! [`Runtime::is_shader_ready`](crate::Runtime::is_shader_ready), and
//! [`Runtime::set_shader_status`](crate::Runtime::set_shader_status)).
//!
//! Unseen specs, specs queued for prewarming, and specs currently compiling asynchronously all
//! report [`ShaderStatus::Pending`](crate::ShaderStatus::Pending). Views, `memo`, and `region`
//! scopes that query a spec's status record a lazy dependency on that spec's content hash so the
//! renderer wakes and rebuilds them automatically when compilation settles to
//! [`ShaderStatus::Ready`](crate::ShaderStatus::Ready) or
//! [`ShaderStatus::Failed`](crate::ShaderStatus::Failed), while views that never query shader
//! status incur zero wakes and zero allocations.

use std::cell::RefCell;

use super::*;

#[derive(Default)]
struct ShaderStatusStore {
    entries: Vec<(u64, crate::ShaderStatus)>,
}

impl ShaderStatusStore {
    #[inline]
    fn get(&self, hash: u64) -> crate::ShaderStatus {
        self.entries
            .iter()
            .find_map(|&(h, status)| (h == hash).then_some(status))
            .unwrap_or(crate::ShaderStatus::Pending)
    }

    fn set(&mut self, hash: u64, status: crate::ShaderStatus) -> bool {
        if let Some(pos) = self.entries.iter().position(|&(h, _)| h == hash) {
            if self.entries[pos].1 == status {
                return false;
            }
            if status == crate::ShaderStatus::Pending {
                self.entries.swap_remove(pos);
            } else {
                self.entries[pos].1 = status;
            }
            true
        } else if status == crate::ShaderStatus::Pending {
            false
        } else {
            self.entries.push((hash, status));
            true
        }
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    fn clear(&mut self) {
        self.entries.clear();
    }

    fn clear_checking(&mut self, watched: &[u64]) -> bool {
        let watched_changed = self.entries.iter().any(|&(h, _)| watched.contains(&h));
        self.entries.clear();
        watched_changed
    }
}

/// Shared per-runtime table of settled element shader statuses, cloned cheaply into `CxCore` and
/// `memo` read records.
#[derive(Clone, Default)]
pub(crate) struct ShaderStatusCell(Rc<RefCell<ShaderStatusStore>>);

impl ShaderStatusCell {
    #[inline]
    pub(crate) fn get(&self, hash: u64) -> crate::ShaderStatus {
        self.0.borrow().get(hash)
    }

    #[inline]
    pub(crate) fn set(&self, hash: u64, status: crate::ShaderStatus) -> bool {
        self.0.borrow_mut().set(hash, status)
    }

    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    #[inline]
    pub(crate) fn clear(&self) {
        self.0.borrow_mut().clear();
    }

    #[inline]
    pub(crate) fn clear_checking(&self, watched: &[u64]) -> bool {
        self.0.borrow_mut().clear_checking(watched)
    }

    #[inline]
    pub(crate) fn ptr_eq(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.0, &other.0)
    }
}

/// Records `hash` into a deduplicated list of queried shader content hashes.
#[inline]
pub(crate) fn note_shader_read(reads: &mut Vec<u64>, hash: u64) {
    if !reads.contains(&hash) {
        reads.push(hash);
    }
}

impl CxCore {
    /// Current compilation readiness status for `spec`, recording a lazy read for the view and
    /// any enclosing `memo` / `region` scope.
    #[inline]
    pub(crate) fn shader_status(&self, spec: &crate::ShaderSpec) -> crate::ShaderStatus {
        crate::runtime::hooks::register_shader();
        let hash = spec.content_hash();
        let status = self.shader_statuses.get(hash);
        note_shader_read(&mut self.shader_status_reads.borrow_mut(), hash);
        crate::memo::read_shader_status(&self.shader_statuses, hash, status);
        status
    }
}

impl<S> Cx<S> {
    /// Non-blocking compilation readiness status of custom element shader `spec` on this window's
    /// or overlay's GPU renderer ([`ShaderStatus::Pending`](crate::ShaderStatus::Pending),
    /// [`ShaderStatus::Ready`](crate::ShaderStatus::Ready), or
    /// [`ShaderStatus::Failed`](crate::ShaderStatus::Failed)).
    ///
    /// Lazy read-tracked: views, `memo`, and `region` scopes that read a spec's status rebuild
    /// automatically when that spec settles (including shaders started via
    /// [`App::prewarm_shaders`](crate::App::prewarm_shaders) or
    /// [`Tx::prewarm_shader`](crate::Tx::prewarm_shader)), while unrelated memos and views that
    /// never query shader readiness stay cached and incur no wakes.
    ///
    /// Returns [`ShaderStatus::Pending`](crate::ShaderStatus::Pending) cleanly for unknown or
    /// unregistered specs and in headless runs until updated via
    /// [`Runtime::set_shader_status`](crate::Runtime::set_shader_status).
    ///
    /// ```
    /// # use rune::{Cx, El, Env, Runtime, ShaderSpec, ShaderStatus, el};
    /// fn view(spec: &ShaderSpec, cx: &mut Cx<ShaderSpec>) -> El {
    ///     let key = match cx.shader_status(spec) {
    ///         ShaderStatus::Pending => "pending",
    ///         ShaderStatus::Ready => "ready",
    ///         ShaderStatus::Failed => "failed",
    ///     };
    ///     el().key(key).size(10.0, 10.0)
    /// }
    /// let spec = ShaderSpec::new("@fragment fn fs_main() -> @location(0) vec4<f32> { return vec4(1.0); }");
    /// let mut rt = Runtime::new(spec.clone(), view, (200.0, 100.0), Env::default());
    /// rt.frame(0.0);
    /// assert!(rt.find("pending").is_some());
    /// rt.set_shader_status(&spec, ShaderStatus::Ready);
    /// rt.frame(1.0 / 60.0);
    /// assert!(rt.find("ready").is_some());
    /// ```
    #[inline(always)]
    pub fn shader_status(&self, spec: &crate::ShaderSpec) -> crate::ShaderStatus {
        self.core.shader_status(spec)
    }

    /// Shorthand for `self.shader_status(spec).is_ready()`.
    ///
    /// Records the same lazy read dependency and wake-on-settle behavior as
    /// [`Self::shader_status`].
    #[inline(always)]
    pub fn is_shader_ready(&self, spec: &crate::ShaderSpec) -> bool {
        self.core.shader_status(spec).is_ready()
    }
}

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
