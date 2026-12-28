//! Window-scoped blur gating policy (`App::blur_policy`, `WindowOptions::blur_policy`,
//! `Runtime::blur_policy`, `Runtime::set_blur_policy`, `Runtime::blur_allowed`, and the cached
//! `Cx::blur_allowed` cell updated on policy, renderer, tier, adapter, and Reduce Transparency
//! transitions).

use crate::{BackdropBlurBatching, BlurPolicy};
use crate::runtime::window_requests::HostState;
use crate::runtime::{Runtime, RuntimeCore, hooks};

impl HostState {
    /// Configured [`BlurPolicy`] for this window (defaults to [`BlurPolicy::Always`]).
    #[inline]
    #[doc(hidden)]
    pub fn blur_policy(&self) -> BlurPolicy {
        self.blur_policy
    }

    /// Configured [`BackdropBlurBatching`] policy for this window (defaults to
    /// [`BackdropBlurBatching::Exact`]).
    #[inline]
    #[doc(hidden)]
    pub fn backdrop_blur_batching(&self) -> BackdropBlurBatching {
        self.backdrop_blur_batching
    }

    /// Cached resolved boolean indicating whether blur passes are allowed for this window.
    #[inline]
    #[doc(hidden)]
    pub fn blur_allowed(&self) -> bool {
        self.blur_allowed.get()
    }

    /// Whether `El::backdrop_blur` is allowed for this window (respecting both the resolved
    /// [`BlurPolicy`] and OS Reduce Transparency).
    #[inline]
    #[doc(hidden)]
    pub fn backdrop_blur_allowed(&self) -> bool {
        self.blur_allowed.get() && !self.system_reduced_transparency
    }

    /// Computes whether blur passes are allowed from the current policy, backend, settled tier,
    /// adapter backend, and OS Reduce Transparency flag.
    #[inline]
    #[doc(hidden)]
    pub fn resolve_blur_allowed(&self) -> bool {
        self.blur_policy.allows(
            self.renderer_kind,
            self.render_tier,
            self.gpu_adapter_info.as_deref().map(|info| info.backend),
            self.system_reduced_transparency,
        )
    }

    /// Recomputes and stores the cached `blur_allowed` flag, returning `true` when it flipped.
    #[inline]
    #[doc(hidden)]
    pub fn sync_blur_allowed(&mut self) -> bool {
        let next = self.resolve_blur_allowed();
        if self.blur_allowed.get() == next {
            return false;
        }
        self.blur_allowed.set(next);
        true
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_renderer_kind(&mut self, value: crate::RendererKind) -> bool {
        if self.renderer_kind == value {
            return false;
        }
        self.renderer_kind = value;
        self.sync_blur_allowed();
        true
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_render_tier(&mut self, value: Option<crate::RenderTier>) -> bool {
        if self.render_tier == value {
            return false;
        }
        self.render_tier = value;
        self.languages_gen = self.languages_gen.wrapping_add(1);
        self.sync_blur_allowed();
        true
    }

    #[inline]
    #[doc(hidden)]
    pub fn set_system_reduced_transparency(&mut self, value: bool) -> bool {
        if self.system_reduced_transparency == value {
            return false;
        }
        self.system_reduced_transparency = value;
        self.sync_blur_allowed();
        true
    }
}

impl RuntimeCore {
    /// Configured [`BlurPolicy`] for this runtime (defaults to [`BlurPolicy::Always`]).
    #[inline]
    pub fn blur_policy(&self) -> BlurPolicy {
        self.host.blur_policy()
    }

    /// Configured [`BackdropBlurBatching`] policy for this runtime (defaults to
    /// [`BackdropBlurBatching::Exact`]).
    #[inline]
    pub fn backdrop_blur_batching(&self) -> BackdropBlurBatching {
        self.host.backdrop_blur_batching()
    }

    /// Updates the window-scoped [`BackdropBlurBatching`] policy, returning `true` when the stored
    /// policy changed.
    #[inline]
    pub fn set_backdrop_blur_batching(&mut self, policy: BackdropBlurBatching) -> bool {
        if self.host.backdrop_blur_batching == policy {
            return false;
        }
        self.host.backdrop_blur_batching = policy;
        self.paint.repaint_pending = true;
        if self.commit.commits > 0 {
            self.live_wake().notify();
        }
        true
    }

    /// Whether multi-pass blur effects are currently allowed for this runtime, matching
    /// [`Cx::blur_allowed`](crate::Cx::blur_allowed).
    #[inline]
    pub fn blur_allowed(&self) -> bool {
        self.host.blur_allowed()
    }

    /// Whether the last committed view, a reused `memo` / `region`, or a mounted retained region
    /// read [`Cx::blur_allowed`](crate::Cx::blur_allowed).
    #[inline]
    #[doc(hidden)]
    pub fn blur_allowed_read(&self) -> bool {
        self.host.blur_allowed_read || self.commit.retained.blur_allowed_read()
    }

    /// Updates the window-scoped [`BlurPolicy`], returning `true` when the stored policy changed.
    ///
    /// When the resolved [`Self::blur_allowed`] value flips, retained paint and idle-build caches
    /// are invalidated, any armed `PoseOnly` presentation is disarmed, the runtime is marked stale,
    /// and a redraw wake is requested (once a first frame has committed) so the next frame repaints
    /// cleanly even when no view read [`Cx::blur_allowed`](crate::Cx::blur_allowed). The view is
    /// only marked dirty for rebuild when the last committed view (or a reused `memo` / `region`
    /// or mounted retained region) read [`Cx::blur_allowed`](crate::Cx::blur_allowed).
    #[inline]
    pub fn set_blur_policy(&mut self, policy: BlurPolicy) -> bool {
        if self.host.blur_policy == policy {
            return false;
        }
        self.host.blur_policy = policy;
        if self.host.sync_blur_allowed() {
            hooks::paint::invalidate_keep_and_idle(&mut self.paint, true);
            self.paint.repaint_pending = true;
            if self.blur_allowed_read() {
                self.commit.dirty = true;
            }
            if self.commit.commits > 0 {
                self.live_wake().notify();
            }
        }
        true
    }
}

impl<S: 'static> Runtime<S> {
    /// Configured [`BlurPolicy`] for this window (defaults to [`BlurPolicy::Always`]).
    #[inline(always)]
    pub fn blur_policy(&self) -> BlurPolicy {
        self.core().blur_policy()
    }

    /// Whether multi-pass blur effects are currently allowed for this window, matching
    /// [`Cx::blur_allowed`](crate::Cx::blur_allowed).
    #[inline(always)]
    pub fn blur_allowed(&self) -> bool {
        self.core().blur_allowed()
    }

    /// Sets this window's [`BlurPolicy`] (as [`App::blur_policy`](crate::App::blur_policy) or
    /// [`WindowOptions::blur_policy`](crate::WindowOptions::blur_policy) does at startup),
    /// returning `true` when the stored policy changed.
    #[inline(always)]
    pub fn set_blur_policy(&mut self, policy: BlurPolicy) -> bool {
        self.core_mut().set_blur_policy(policy)
    }

    /// Configured [`BackdropBlurBatching`] policy for this window (defaults to
    /// [`BackdropBlurBatching::Exact`]).
    #[inline(always)]
    pub fn backdrop_blur_batching(&self) -> BackdropBlurBatching {
        self.core().backdrop_blur_batching()
    }

    /// Sets this window's [`BackdropBlurBatching`] policy (as
    /// [`App::backdrop_blur_batching`](crate::App::backdrop_blur_batching) or
    /// [`WindowOptions::backdrop_blur_batching`](crate::WindowOptions::backdrop_blur_batching)
    /// does at startup), returning `true` when the stored policy changed.
    #[inline(always)]
    pub fn set_backdrop_blur_batching(&mut self, policy: BackdropBlurBatching) -> bool {
        self.core_mut().set_backdrop_blur_batching(policy)
    }
}
