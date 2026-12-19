//! Android GPU-to-CPU fallback policy and terminal render-error latch.
//!
//! Follows macOS `CpuFirst` rules: `Auto` and `Gpu` try Vulkan first and fall back to
//! `CpuPainter` on initialization, surface, or pipeline failure when `cpu-boot` is compiled in
//! and neither an explicit GPU, a pinned adapter (`WGPU_ADAPTER_NAME`), nor
//! `GpuLossPolicy::Terminal` forbids fallback; `Only` opens directly on CPU; and `Off` stays
//! GPU-only. When CPU fallback is unavailable or also fails, a terminal error is latched so
//! subsequent frames stop retrying and logging.

use crate::CpuFirst;

/// Maximum UTF-8 byte length kept for a latched render error reported to `RuneView`.
pub(crate) const MAX_RENDER_ERROR_BYTES: usize = 1024;

/// Fallback message when an upstream render error string is empty after trimming.
const DEFAULT_RENDER_ERROR: &str = "graphics rendering failed";

/// Effective Android rendering fallback policy resolved from `CpuFirst`, `RUNE_CPU_FIRST`,
/// `cpu-boot` availability, explicit `App::with_gpu`, adapter pinning, and `GpuLossPolicy`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AndroidRenderMode {
    /// Try Vulkan first; fall back to `CpuPainter` if Vulkan init, attach, or pipeline fails.
    VulkanThenCpu,
    /// Open directly on `CpuPainter` without initializing Vulkan (`CpuFirst::Only`).
    OpenOnCpu,
    /// Stay GPU-only; latch a terminal render error on Vulkan failure without CPU fallback.
    GpuOnly,
}

impl AndroidRenderMode {
    /// Returns the stricter of `self` and `other` (`GpuOnly > VulkanThenCpu > OpenOnCpu`).
    #[inline]
    pub(crate) const fn stricter(self, other: Self) -> Self {
        match (self, other) {
            (Self::GpuOnly, _) | (_, Self::GpuOnly) => Self::GpuOnly,
            (Self::VulkanThenCpu, _) | (_, Self::VulkanThenCpu) => Self::VulkanThenCpu,
            (Self::OpenOnCpu, Self::OpenOnCpu) => Self::OpenOnCpu,
        }
    }
}

impl Default for AndroidRenderMode {
    fn default() -> Self {
        if cfg!(feature = "cpu-boot") {
            Self::VulkanThenCpu
        } else {
            Self::GpuOnly
        }
    }
}

/// Resolves the effective [`AndroidRenderMode`] for Android.
pub(crate) fn resolve_android_render_mode(
    cpu_first: CpuFirst,
    env_cpu_first: Option<&str>,
    cpu_boot_enabled: bool,
    has_explicit_gpu: bool,
    adapter_pinned: bool,
    terminal_gpu_policy: bool,
) -> AndroidRenderMode {
    if !cpu_boot_enabled || has_explicit_gpu {
        return AndroidRenderMode::GpuOnly;
    }
    match cpu_first.resolve(env_cpu_first) {
        CpuFirst::Only => AndroidRenderMode::OpenOnCpu,
        CpuFirst::Off => AndroidRenderMode::GpuOnly,
        _ if adapter_pinned || terminal_gpu_policy => AndroidRenderMode::GpuOnly,
        _ => AndroidRenderMode::VulkanThenCpu,
    }
}

/// Resolves the effective [`AndroidRenderMode`] from a forwarded `AndroidRenderPolicy`.
pub(crate) fn resolve_android_render_policy(
    policy: crate::platform::target_hooks::AndroidRenderPolicy,
    env_cpu_first: Option<&str>,
    cpu_boot_enabled: bool,
    adapter_pinned: bool,
) -> AndroidRenderMode {
    resolve_android_render_mode(
        policy.cpu_first,
        env_cpu_first,
        cpu_boot_enabled,
        policy.has_explicit_gpu,
        adapter_pinned,
        policy.gpu_loss_policy == crate::GpuLossPolicy::Terminal,
    )
}

/// Resolves one shared [`AndroidRenderMode`] across an already-flattened `specs` slice.
/// `GpuOnly` dominates `VulkanThenCpu`, which dominates `OpenOnCpu`, matching
/// `should_auto_prewarm_specs`.
fn resolve_android_render_mode_for_specs(
    specs: &[crate::windows::AnyWindowSpec],
    env_cpu_first: Option<&str>,
    cpu_boot_enabled: bool,
    adapter_pinned: bool,
) -> AndroidRenderMode {
    if specs.is_empty() {
        return resolve_android_render_policy(
            crate::platform::target_hooks::AndroidRenderPolicy::default(),
            env_cpu_first,
            cpu_boot_enabled,
            adapter_pinned,
        );
    }
    let mut mode = AndroidRenderMode::OpenOnCpu;
    for spec in specs {
        mode = mode.stricter(resolve_android_render_policy(
            spec.android_render_policy(),
            env_cpu_first,
            cpu_boot_enabled,
            adapter_pinned,
        ));
        if mode == AndroidRenderMode::GpuOnly {
            return AndroidRenderMode::GpuOnly;
        }
    }
    mode
}

/// Flattens `specs` with the same depth-first `App::window` traversal as
/// `PageStack::set_initial_with_saved_state` and resolves one shared [`AndroidRenderMode`] across
/// the complete initial window tree plus any optional forwarded `render_policy`, keeping
/// `GpuOnly > VulkanThenCpu > OpenOnCpu`.
pub(crate) fn flatten_and_resolve_android_render_mode(
    specs: Vec<crate::windows::AnyWindowSpec>,
    render_policy: Option<crate::platform::target_hooks::AndroidRenderPolicy>,
    env_cpu_first: Option<&str>,
    cpu_boot_enabled: bool,
    adapter_pinned: bool,
) -> (Vec<crate::windows::AnyWindowSpec>, AndroidRenderMode) {
    let flat = crate::windows::flatten(specs);
    let mode = match (flat.is_empty(), render_policy) {
        (true, Some(policy)) => {
            resolve_android_render_policy(policy, env_cpu_first, cpu_boot_enabled, adapter_pinned)
        }
        (_, Some(policy)) => {
            resolve_android_render_policy(policy, env_cpu_first, cpu_boot_enabled, adapter_pinned)
                .stricter(resolve_android_render_mode_for_specs(
                    &flat,
                    env_cpu_first,
                    cpu_boot_enabled,
                    adapter_pinned,
                ))
        }
        (_, None) => resolve_android_render_mode_for_specs(
            &flat,
            env_cpu_first,
            cpu_boot_enabled,
            adapter_pinned,
        ),
    };
    (flat, mode)
}

/// Backend selected when attaching an incoming `ANativeWindow`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AttachBackend {
    Gpu,
    Cpu,
    SkipFailed,
}

/// Outcome of recording a terminal GPU initialization, surface attach, or pipeline failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum GpuFailureAction {
    /// Detach Vulkan and switch to `CpuPainter`, carrying the GPU failure reason for diagnostics.
    FallbackToCpu(String),
    /// CPU fallback is unavailable or already failed; terminal error is latched.
    Latched {
        newly_latched: bool,
        message: String,
    },
}

/// Outcome of recording a terminal CPU render failure.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LatchOutcome {
    pub(crate) newly_latched: bool,
    pub(crate) message: String,
}

/// Truncates a render error to a bounded valid UTF-8 message and substitutes a fallback when empty.
pub(crate) fn format_terminal_error(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return DEFAULT_RENDER_ERROR.to_owned();
    }
    if trimmed.len() <= MAX_RENDER_ERROR_BYTES {
        return trimmed.to_owned();
    }
    let mut end = MAX_RENDER_ERROR_BYTES.saturating_sub(3);
    while end > 0 && !trimmed.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = trimmed[..end].trim_end().to_owned();
    out.push_str("...");
    out
}

/// Stateful GPU-to-CPU fallback and terminal render-error latch for one Android host.
///
/// Once Vulkan fails, `vulkan_failed` remains set for the host's lifetime so a broken Vulkan
/// driver is never retried in a storm across subsequent frames or `Surface` recreations. If CPU
/// rendering is permitted and failed on a previous `Surface` (for example, because a failed
/// Vulkan swapchain left that `ANativeWindow` locked), a brand-new `Surface` arriving after a
/// real `SurfaceDestroyed` / detach resets the CPU error latch and attaches directly on CPU.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RenderFallbackState {
    mode: AndroidRenderMode,
    vulkan_failed: bool,
    vulkan_error: Option<String>,
    cpu_failed: bool,
    terminal_error: Option<String>,
    surface_destroyed_since_error: bool,
    view_notified: bool,
    cpu_fallback_reported: bool,
}

impl RenderFallbackState {
    #[cfg(test)]
    pub(crate) const fn new(mode: AndroidRenderMode) -> Self {
        Self {
            mode,
            vulkan_failed: false,
            vulkan_error: None,
            cpu_failed: false,
            terminal_error: None,
            surface_destroyed_since_error: false,
            view_notified: false,
            cpu_fallback_reported: false,
        }
    }

    /// Updates the configured fallback policy (typically during app startup before surface attach).
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn set_mode(&mut self, mode: AndroidRenderMode) {
        self.mode = mode;
    }

    /// Whether CPU rendering is allowed under the resolved policy.
    #[inline]
    pub(crate) const fn cpu_allowed(&self) -> bool {
        !matches!(self.mode, AndroidRenderMode::GpuOnly)
    }

    /// Whether rendering is currently halted by a latched terminal error.
    #[inline]
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) const fn is_failed(&self) -> bool {
        self.terminal_error.is_some()
    }

    #[cfg(test)]
    #[inline]
    pub(crate) const fn is_vulkan_failed(&self) -> bool {
        self.vulkan_failed
    }

    #[cfg(test)]
    #[inline]
    pub(crate) fn terminal_error(&self) -> Option<&str> {
        self.terminal_error.as_deref()
    }

    /// Selects which backend `AttachSurface` should attempt for the incoming `ANativeWindow`.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) const fn attach_backend(&self) -> AttachBackend {
        if self.terminal_error.is_some() {
            return AttachBackend::SkipFailed;
        }
        match self.mode {
            AndroidRenderMode::OpenOnCpu => AttachBackend::Cpu,
            AndroidRenderMode::VulkanThenCpu => {
                if self.vulkan_failed {
                    AttachBackend::Cpu
                } else {
                    AttachBackend::Gpu
                }
            }
            AndroidRenderMode::GpuOnly => {
                if self.vulkan_failed {
                    AttachBackend::SkipFailed
                } else {
                    AttachBackend::Gpu
                }
            }
        }
    }

    /// Records a terminal GPU failure (device init, surface attach, or pipeline creation).
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn on_gpu_failure(&mut self, error: String) -> GpuFailureAction {
        self.vulkan_failed = true;
        if self.vulkan_error.is_none() {
            self.vulkan_error = Some(error.clone());
        }
        if let Some(existing) = &self.terminal_error {
            return GpuFailureAction::Latched {
                newly_latched: false,
                message: existing.clone(),
            };
        }
        if self.cpu_allowed() && !self.cpu_failed {
            return GpuFailureAction::FallbackToCpu(error);
        }
        let message = format_terminal_error(&error);
        self.terminal_error = Some(message.clone());
        self.surface_destroyed_since_error = false;
        self.view_notified = false;
        GpuFailureAction::Latched {
            newly_latched: true,
            message,
        }
    }

    /// Records a terminal CPU rendering or presentation failure, latching the combined message.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn on_cpu_failure(&mut self, error: String) -> LatchOutcome {
        self.cpu_failed = true;
        if let Some(existing) = &self.terminal_error {
            return LatchOutcome {
                newly_latched: false,
                message: existing.clone(),
            };
        }
        let combined = match &self.vulkan_error {
            Some(gpu_err) => format!("{gpu_err}; CPU fallback failed: {error}"),
            None => error,
        };
        let message = format_terminal_error(&combined);
        self.terminal_error = Some(message.clone());
        self.surface_destroyed_since_error = false;
        self.view_notified = false;
        LatchOutcome {
            newly_latched: true,
            message,
        }
    }

    /// Returns `true` strictly once so `DiagnosticCode::SurfaceCpuFallback` is emitted once.
    #[cfg_attr(
        not(any(all(target_os = "android", feature = "cpu-boot"), test)),
        allow(dead_code)
    )]
    pub(crate) fn take_cpu_fallback_report(&mut self) -> bool {
        if self.cpu_fallback_reported {
            false
        } else {
            self.cpu_fallback_reported = true;
            true
        }
    }

    /// Whether a latched terminal error has not yet been delivered to the currently bound `RuneView`.
    #[inline]
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) const fn has_pending_view_notification(&self) -> bool {
        self.terminal_error.is_some() && !self.view_notified
    }

    /// Consumes the pending notification for the currently bound `RuneView`.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn take_view_notification(&mut self) -> Option<&str> {
        if self.view_notified {
            return None;
        }
        let msg = self.terminal_error.as_deref()?;
        self.view_notified = true;
        Some(msg)
    }

    /// Re-arms view notification on `DetachForConfigChange` / `nativeReattach` so a recreated
    /// `RuneView` receives any still-latched terminal render error.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn reset_view_notification(&mut self) {
        self.view_notified = false;
    }

    /// Records a real Android `surfaceDestroyed` or surface replacement (never a synthetic
    /// rollback inside `AttachGuard::drop`) so duplicate retries on the same failed `Surface`
    /// cannot reset the latch.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn on_surface_destroyed(&mut self) {
        if self.terminal_error.is_some() || self.cpu_failed {
            self.surface_destroyed_since_error = true;
        }
    }

    /// Clears a prior CPU-only failure when a brand-new `Surface` arrives after destruction.
    ///
    /// Preserves `vulkan_failed` unconditionally so a broken Vulkan device is never retried in a
    /// storm, and keeps `GpuOnly` failures latched across `Surface` recreation.
    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn on_surface_created(&mut self) {
        if self.surface_destroyed_since_error && self.cpu_allowed() && self.cpu_failed {
            self.cpu_failed = false;
            self.terminal_error = None;
            self.view_notified = false;
            self.surface_destroyed_since_error = false;
        }
    }
}

#[cfg(all(target_os = "android", feature = "cpu-boot"))]
impl super::PageStack {
    /// Draws the top visible page onto the shared [`CpuSurface`] fallback, then pumps queued
    /// window/close requests.
    pub(crate) fn draw_top_cpu(
        &mut self,
        surface: &mut crate::platform::android::surface::cpu::CpuSurface,
        target: crate::platform::android::surface::ChoreographerTarget,
    ) -> super::DrawTopOutcome {
        if self.render_fallback.is_failed() {
            return super::DrawTopOutcome::None;
        }
        let Some(&top_slot) = self.visible_stack.last() else {
            return super::DrawTopOutcome::None;
        };
        surface.note_active_page(top_slot);
        let env = self.env.clone();
        let wake = self.waker.clone();
        let refresh_hz = self.refresh_hz;
        let Some(page) = self.slots.get_mut(top_slot).and_then(Option::as_mut) else {
            return super::DrawTopOutcome::None;
        };
        let frame = match page.draw_cpu(surface, env, &wake, target, refresh_hz) {
            Ok(frame) => frame,
            Err(message) => {
                return super::DrawTopOutcome::Error {
                    window_key: Some(page.key().to_owned()),
                    message,
                };
            }
        };
        let (haptics, pick_step, presence_step, share_step) = (
            page.take_haptics(),
            page.take_file_pick(),
            page.take_user_presence(),
            page.take_share(&wake),
        );
        self.finish_draw_top(top_slot, frame, haptics, pick_step, presence_step, share_step)
    }
}

#[cfg(test)]
#[path = "render_error_tests.rs"]
mod tests;
