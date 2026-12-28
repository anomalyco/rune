//! Structured runtime diagnostics for shipped apps where `stderr` is discarded or unavailable.
//!
//! Install a process-wide hook with [`on_diagnostic`] (re-exported at the root of `rune`) to
//! observe rendering, GPU, and subsystem degradations and failures without altering default
//! `stderr` / console output. Use [`tap_diagnostics`] for additive, RAII-scoped capture (for
//! example in fault-injected unit tests running in the same binary).
//!
//! # Delivery contract
//!
//! Hooks run **directly on the emitting thread**, outside Rune's internal locks, inside
//! [`std::panic::catch_unwind`]. Because emitters include background GPU prewarm threads and
//! `wgpu` device-lost / uncaptured-error callbacks, hooks **must be non-blocking and
//! non-reentrant**: forward diagnostics to a logger, ring buffer, or channel rather than locking
//! UI state, performing synchronous I/O, or calling back into Rune GPU/window creation.
//!
//! Each installed hook or scoped tap maintains its own bounded per-code deduplication table
//! ([`MAX_DISTINCT_PER_CODE`] distinct `(window, message)` pairs per [`DiagnosticCode`], each
//! truncated to [`MAX_DIAGNOSTIC_MESSAGE_BYTES`] UTF-8 bytes; discrete lifecycle events such as
//! [`DiagnosticCode::GpuDeviceLost`] are counted up to [`MAX_DISTINCT_PER_CODE`] rather than
//! deduplicated by message and reset on recovery) so broken render loops cannot flood callbacks
//! or grow memory without bound.

use std::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crate::sync::lock_unpoisoned;
use crate::time::{Instant, now};

/// Maximum UTF-8 byte length stored for a [`Diagnostic::message`] (matching Rune's GPU loss latch
/// reason cap) so unbounded driver or validation messages cannot grow memory.
pub const MAX_DIAGNOSTIC_MESSAGE_BYTES: usize = 512;

/// Maximum distinct `(window, message)` pairs delivered per [`DiagnosticCode`] on a single hook
/// or scoped tap before one [`DiagnosticCode::DiagnosticsMuted`] notice is emitted and further
/// diagnostics for that code are suppressed.
pub const MAX_DISTINCT_PER_CODE: usize = 16;

/// How severe a runtime [`Diagnostic`] is.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticSeverity {
    /// Rendering continues on a reduced path (for example a backend downgrade, fallback adapter,
    /// software rasterizer, or diagnostic mute notice).
    Degraded,
    /// A runtime failure occurred (for example no GPU adapter found, device loss, uncaptured GPU
    /// error, or a failed surface replacement that will be retried).
    Error,
    /// A window or host exhausted recovery and gave up its GPU surface until reopened or reset.
    Fatal,
}

impl DiagnosticSeverity {
    /// Stable lowercase identifier for structured logs and telemetry.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Degraded => "degraded",
            Self::Error => "error",
            Self::Fatal => "fatal",
        }
    }
}

impl std::fmt::Display for DiagnosticSeverity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Which Rune subsystem emitted a [`Diagnostic`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticSubsystem {
    /// GPU backend selection, adapter picking, device creation, device loss, and uncaptured errors.
    Gpu,
    /// Surface configuration, swapchain, handover, and embedded/mobile surfaces.
    Surface,
    /// Shader compilation, pipeline creation, and layer feature fallbacks.
    Shader,
    /// Overlay windows and Wayland layer-shell fallbacks/failures.
    Overlay,
    /// Internal image decoding workers, codec panics, and cursor/font asset failures.
    Image,
    /// UI-thread runtime stall watchdog events and over-budget commits.
    Runtime,
}

impl DiagnosticSubsystem {
    /// Stable lowercase identifier for structured logs and telemetry.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Gpu => "gpu",
            Self::Surface => "surface",
            Self::Shader => "shader",
            Self::Overlay => "overlay",
            Self::Image => "image",
            Self::Runtime => "runtime",
        }
    }
}

impl std::fmt::Display for DiagnosticSubsystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Machine-readable classification of a runtime [`Diagnostic`].
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DiagnosticCode {
    /// `GpuBackend::Metal` was requested on Apple without Rune's `metal-backend` feature enabled;
    /// falling back to wgpu.
    GpuBackendFeatureMissing,
    /// Rune's native Metal backend failed to initialize on this host; falling back to wgpu.
    GpuBackendUnavailable,
    /// Rune's native Metal backend requires a newer macOS or iOS major version; falling back to
    /// wgpu.
    GpuBackendOsUnsupported,
    /// A compositor requested `wgpu::Features` that Rune's native Metal backend lacks; falling back
    /// to wgpu.
    GpuBackendFeatureFallback,
    /// GPU adapter selection found no matching or usable adapter.
    GpuNoAdapter,
    /// The primary GPU adapter failed device creation or surface setup, or an app-selected adapter
    /// was rejected as incompatible; fell back to another adapter.
    GpuAdapterFallback,
    /// Exclusive Linux direct Vulkan driver loading failed; retrying with all installed Vulkan
    /// drivers.
    GpuDirectVulkanFallback,
    /// A `wgpu::Device` reported unintentional device loss via `set_device_lost_callback`.
    GpuDeviceLost,
    /// An uncaptured `wgpu::Error` reached Rune's surface device error handler.
    GpuUncapturedError,
    /// Repeated GPU device losses caused a window to switch to a software adapter.
    GpuSoftwareFallback,
    /// Replacing a window's lost GPU surface failed and will be retried after backoff.
    GpuSurfaceReplaceRetry,
    /// A window exhausted GPU recovery retries (or had no software adapter) and gave up its GPU
    /// surface.
    GpuSurfaceGiveUp,
    /// A window, embedded, mobile, or web surface refused its configuration, resize, latency, or
    /// alpha-mode update.
    SurfaceConfigureFailed,
    /// Requested surface transparency was unavailable or could not be switched; drawing opaque.
    SurfaceTransparencyUnavailable,
    /// A surface feature (blend switch, Metal `COPY_SRC`, video clip layer, or click-through) was
    /// refused and fell back.
    SurfaceFeatureFallback,
    /// A CPU-first window stayed on the CPU renderer or its GPU handover/swap-chain rebind failed.
    SurfaceCpuFallback,
    /// No surface, frame buffer, or renderer could be attached or allocated for a host surface.
    SurfaceUnavailable,
    /// A surface's acquire or present loop spun above the safety threshold.
    SurfaceSpinDetected,
    /// A native Windows system material (Mica/Acrylic) was unavailable or failed and fell back to
    /// a flat fill or tint.
    SurfaceMaterialFallback,
    /// A display-link watchdog expired without receiving a native tick (on cold start or after
    /// foreground/reattach) and fell back to 60 Hz main-queue timer pacing.
    DisplayLinkWatchdogTripped,
    /// An optional GPU rendering pipeline (isolation, plus-lighter, or layer blur) was refused and
    /// fell back to a simpler path.
    ShaderPipelineFallback,
    /// A custom element shader failed to compile; the element is drawn unshaded.
    ShaderElementFailed,
    /// A text shader path fell back (outline/Windfoil glyphs to atlas/Classic, or LCD subpixel
    /// text to grayscale).
    ShaderTextFallback,
    /// An offscreen layer target exceeded `max_texture_dimension_2d` and was drawn inline without
    /// layer isolation.
    ShaderLayerInlineFallback,
    /// Precompiled shader bytecode or metallib was missing, stale, or refused (or Metal lowered
    /// its MSL version), falling back to runtime compilation.
    ShaderPrecompiledFallback,
    /// An overlay window or Wayland layer-shell surface could not show or lost its display
    /// connection.
    OverlayUnavailable,
    /// An overlay feature fell back (opaque transparency, CPU overlay GPU-only degradation,
    /// compositor GPU override, CPU layered fallback to GPU, or Metal `COPY_SRC` refusal).
    OverlayFeatureFallback,
    /// Presenting, fading, or committing an overlay surface failed.
    OverlayPresentFailed,
    /// The Wayland layer-shell keyboard watchdog released an exclusive keyboard grab after the
    /// overlay event loop stalled.
    OverlayKeyboardWatchdogReleased,
    /// An image codec or Lottie background loader panicked inside its worker and was caught.
    ImageDecodePanic,
    /// An image decode or Lottie background worker thread could not start or respawn.
    ImageWorkerUnavailable,
    /// A pixel mip-chain update failed and was dropped.
    ImagePixelUpdateDropped,
    /// A custom cursor image was rejected and fell back to the default arrow cursor.
    ImageCursorRejected,
    /// A font asset or fetched font payload failed to load or decode.
    ImageFontLoadFailed,
    /// A runtime commit exceeded the configured commit budget.
    CommitOverBudget,
    /// The UI thread stayed in one turn past the configured stall-watchdog threshold.
    UiStalled,
    /// The UI thread exited a turn that previously emitted [`Self::UiStalled`].
    UiResumed,
    /// Further diagnostics for a code (or per-device uncaptured GPU errors) were suppressed after
    /// reaching the bounded distinct-message limit.
    DiagnosticsMuted,
}

impl DiagnosticCode {
    /// Stable `snake_case` identifier for structured logs and telemetry.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GpuBackendFeatureMissing => "gpu_backend_feature_missing",
            Self::GpuBackendUnavailable => "gpu_backend_unavailable",
            Self::GpuBackendOsUnsupported => "gpu_backend_os_unsupported",
            Self::GpuBackendFeatureFallback => "gpu_backend_feature_fallback",
            Self::GpuNoAdapter => "gpu_no_adapter",
            Self::GpuAdapterFallback => "gpu_adapter_fallback",
            Self::GpuDirectVulkanFallback => "gpu_direct_vulkan_fallback",
            Self::GpuDeviceLost => "gpu_device_lost",
            Self::GpuUncapturedError => "gpu_uncaptured_error",
            Self::GpuSoftwareFallback => "gpu_software_fallback",
            Self::GpuSurfaceReplaceRetry => "gpu_surface_replace_retry",
            Self::GpuSurfaceGiveUp => "gpu_surface_give_up",
            Self::SurfaceConfigureFailed => "surface_configure_failed",
            Self::SurfaceTransparencyUnavailable => "surface_transparency_unavailable",
            Self::SurfaceFeatureFallback => "surface_feature_fallback",
            Self::SurfaceCpuFallback => "surface_cpu_fallback",
            Self::SurfaceUnavailable => "surface_unavailable",
            Self::SurfaceSpinDetected => "surface_spin_detected",
            Self::SurfaceMaterialFallback => "surface_material_fallback",
            Self::DisplayLinkWatchdogTripped => "display_link_watchdog_tripped",
            Self::ShaderPipelineFallback => "shader_pipeline_fallback",
            Self::ShaderElementFailed => "shader_element_failed",
            Self::ShaderTextFallback => "shader_text_fallback",
            Self::ShaderLayerInlineFallback => "shader_layer_inline_fallback",
            Self::ShaderPrecompiledFallback => "shader_precompiled_fallback",
            Self::OverlayUnavailable => "overlay_unavailable",
            Self::OverlayFeatureFallback => "overlay_feature_fallback",
            Self::OverlayPresentFailed => "overlay_present_failed",
            Self::OverlayKeyboardWatchdogReleased => "overlay_keyboard_watchdog_released",
            Self::ImageDecodePanic => "image_decode_panic",
            Self::ImageWorkerUnavailable => "image_worker_unavailable",
            Self::ImagePixelUpdateDropped => "image_pixel_update_dropped",
            Self::ImageCursorRejected => "image_cursor_rejected",
            Self::ImageFontLoadFailed => "image_font_load_failed",
            Self::CommitOverBudget => "commit_over_budget",
            Self::UiStalled => "ui_stalled",
            Self::UiResumed => "ui_resumed",
            Self::DiagnosticsMuted => "diagnostics_muted",
        }
    }

    /// The [`DiagnosticSubsystem`] that owns this code, or `None` for cross-subsystem notices
    /// such as [`Self::DiagnosticsMuted`].
    pub const fn subsystem(self) -> Option<DiagnosticSubsystem> {
        match self {
            Self::GpuBackendFeatureMissing
            | Self::GpuBackendUnavailable
            | Self::GpuBackendOsUnsupported
            | Self::GpuBackendFeatureFallback
            | Self::GpuNoAdapter
            | Self::GpuAdapterFallback
            | Self::GpuDirectVulkanFallback
            | Self::GpuDeviceLost
            | Self::GpuUncapturedError
            | Self::GpuSoftwareFallback
            | Self::GpuSurfaceReplaceRetry
            | Self::GpuSurfaceGiveUp => Some(DiagnosticSubsystem::Gpu),
            Self::SurfaceConfigureFailed
            | Self::SurfaceTransparencyUnavailable
            | Self::SurfaceFeatureFallback
            | Self::SurfaceCpuFallback
            | Self::SurfaceUnavailable
            | Self::SurfaceSpinDetected
            | Self::SurfaceMaterialFallback
            | Self::DisplayLinkWatchdogTripped => Some(DiagnosticSubsystem::Surface),
            Self::ShaderPipelineFallback
            | Self::ShaderElementFailed
            | Self::ShaderTextFallback
            | Self::ShaderLayerInlineFallback
            | Self::ShaderPrecompiledFallback => Some(DiagnosticSubsystem::Shader),
            Self::OverlayUnavailable
            | Self::OverlayFeatureFallback
            | Self::OverlayPresentFailed
            | Self::OverlayKeyboardWatchdogReleased => Some(DiagnosticSubsystem::Overlay),
            Self::ImageDecodePanic
            | Self::ImageWorkerUnavailable
            | Self::ImagePixelUpdateDropped
            | Self::ImageCursorRejected
            | Self::ImageFontLoadFailed => Some(DiagnosticSubsystem::Image),
            Self::CommitOverBudget | Self::UiStalled | Self::UiResumed => Some(DiagnosticSubsystem::Runtime),
            Self::DiagnosticsMuted => None,
        }
    }

    /// Whether each emission represents a discrete lifecycle event (such as a GPU device loss)
    /// rather than a repeatable per-frame error: repeated occurrences with identical text are
    /// still delivered up to [`MAX_DISTINCT_PER_CODE`] and reset on recovery.
    const fn is_discrete(self) -> bool {
        matches!(self, Self::GpuDeviceLost | Self::DisplayLinkWatchdogTripped | Self::UiStalled | Self::UiResumed)
    }
}

impl std::fmt::Display for DiagnosticCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An opaque structured runtime diagnostic delivered to [`on_diagnostic`] and [`tap_diagnostics`].
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    subsystem: DiagnosticSubsystem,
    severity: DiagnosticSeverity,
    code: DiagnosticCode,
    message: String,
    window: Option<String>,
    at: Instant,
}

impl Diagnostic {
    /// Subsystem that emitted this diagnostic.
    pub const fn subsystem(&self) -> DiagnosticSubsystem {
        self.subsystem
    }

    /// Severity of this diagnostic.
    pub const fn severity(&self) -> DiagnosticSeverity {
        self.severity
    }

    /// Machine-readable diagnostic code.
    pub const fn code(&self) -> DiagnosticCode {
        self.code
    }

    /// Human-readable description, trimmed and truncated to at most
    /// [`MAX_DIAGNOSTIC_MESSAGE_BYTES`] UTF-8 bytes.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// Window key when emitted on behalf of a specific window host, or `None` for process-,
    /// device-, pool-, or crate-level emitters.
    pub fn window(&self) -> Option<&str> {
        self.window.as_deref()
    }

    /// Monotonic timestamp when this diagnostic was recorded (`rune_core::time::Instant`).
    pub const fn at(&self) -> Instant {
        self.at
    }
}

type HookFn = Arc<dyn Fn(&Diagnostic) + Send + Sync>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DedupDecision {
    Emit,
    Mute,
    Suppress,
}

#[derive(Default)]
struct CodeBucket {
    seen: Vec<(Option<String>, String)>,
    delivered: usize,
    silenced: bool,
}

/// Bounded per-code deduplication table matching `rune_gpu::health::ErrorLog` and
/// `gpu_loss::Printed`.
#[derive(Default)]
struct DiagnosticDedup {
    buckets: Vec<(DiagnosticCode, CodeBucket)>,
}

impl DiagnosticDedup {
    fn check(&mut self, code: DiagnosticCode, window: Option<&str>, message: &str) -> DedupDecision {
        let bucket = match self.buckets.iter_mut().find(|(c, _)| *c == code) {
            Some((_, bucket)) => bucket,
            None => {
                self.buckets.push((code, CodeBucket::default()));
                // The push above guarantees the last element exists.
                match self.buckets.last_mut() {
                    Some((_, bucket)) => bucket,
                    None => return DedupDecision::Suppress,
                }
            }
        };
        if bucket.silenced {
            return DedupDecision::Suppress;
        }
        if code.is_discrete() {
            if bucket.delivered < MAX_DISTINCT_PER_CODE {
                bucket.delivered += 1;
                return DedupDecision::Emit;
            }
            bucket.silenced = true;
            return DedupDecision::Mute;
        }
        if bucket.seen.iter().any(|(w, m)| w.as_deref() == window && m == message) {
            return DedupDecision::Suppress;
        }
        if bucket.seen.len() < MAX_DISTINCT_PER_CODE {
            bucket.seen.push((window.map(str::to_owned), message.to_owned()));
            DedupDecision::Emit
        } else {
            bucket.silenced = true;
            DedupDecision::Mute
        }
    }

    fn clear_code(&mut self, code: DiagnosticCode) {
        self.buckets.retain(|(c, _)| *c != code);
    }

    fn clear_window_code(&mut self, code: DiagnosticCode, window: Option<&str>) {
        if code.is_discrete() {
            self.clear_code(code);
            return;
        }
        if let Some((_, bucket)) = self.buckets.iter_mut().find(|(c, _)| *c == code) {
            let before = bucket.seen.len();
            bucket.seen.retain(|(w, _)| w.as_deref() != window);
            if bucket.seen.len() < before && bucket.seen.len() < MAX_DISTINCT_PER_CODE {
                bucket.silenced = false;
            }
        }
        self.buckets.retain(|(_, b)| b.silenced || b.delivered > 0 || !b.seen.is_empty());
    }
}

struct Sink {
    hook: HookFn,
    dedup: DiagnosticDedup,
}

impl Sink {
    fn new(hook: HookFn) -> Self {
        Self {
            hook,
            dedup: DiagnosticDedup::default(),
        }
    }

    fn plan(&mut self, base: &Diagnostic) -> Option<(HookFn, Diagnostic)> {
        match self.dedup.check(base.code, base.window.as_deref(), &base.message) {
            DedupDecision::Emit => Some((Arc::clone(&self.hook), base.clone())),
            DedupDecision::Mute => {
                let message = if base.code.is_discrete() {
                    format!(
                        "{MAX_DISTINCT_PER_CODE} `{}` diagnostics emitted; further diagnostics for this code are muted",
                        base.code.as_str(),
                    )
                } else {
                    format!(
                        "{MAX_DISTINCT_PER_CODE} distinct `{}` diagnostics emitted; further diagnostics for this code are muted",
                        base.code.as_str(),
                    )
                };
                let muted = Diagnostic {
                    subsystem: base.subsystem,
                    severity: DiagnosticSeverity::Degraded,
                    code: DiagnosticCode::DiagnosticsMuted,
                    message: truncate_to_bytes(&message, MAX_DIAGNOSTIC_MESSAGE_BYTES),
                    // Muting applies to the code across every window, not just the overflowing one.
                    window: None,
                    at: base.at,
                };
                Some((Arc::clone(&self.hook), muted))
            }
            DedupDecision::Suppress => None,
        }
    }
}

struct Registry {
    hook: Option<Sink>,
    taps: Vec<(u64, Sink)>,
    next_id: u64,
}

impl Registry {
    const fn new() -> Self {
        Self {
            hook: None,
            taps: Vec::new(),
            next_id: 0,
        }
    }

    fn bump_epoch(&self) {
        LISTENER_EPOCH.fetch_add(1, Ordering::Release);
    }

    fn sync_count(&self) {
        let count = usize::from(self.hook.is_some()) + self.taps.len();
        ACTIVE_LISTENERS.store(count, Ordering::Release);
    }
}

static ACTIVE_LISTENERS: AtomicUsize = AtomicUsize::new(0);
static LISTENER_EPOCH: AtomicU64 = AtomicU64::new(0);
static REGISTRY: Mutex<Registry> = Mutex::new(Registry::new());

crate::tls::thread_local! {
    static IN_DISPATCH: Cell<bool> = const { Cell::new(false) };
}

struct DispatchGuard;

impl Drop for DispatchGuard {
    fn drop(&mut self) {
        IN_DISPATCH.with(|flag| flag.set(false));
    }
}

/// RAII guard returned by [`tap_diagnostics`]. Dropping it unregisters the scoped tap without
/// affecting the process-wide hook installed via [`on_diagnostic`] or any sibling taps.
#[must_use = "dropping a DiagnosticGuard unregisters the diagnostic tap"]
pub struct DiagnosticGuard {
    id: u64,
}

impl Drop for DiagnosticGuard {
    fn drop(&mut self) {
        if self.id == 0 {
            return;
        }
        let removed = {
            let mut reg = lock_unpoisoned(&REGISTRY);
            let out = reg
                .taps
                .iter()
                .position(|(id, _)| *id == self.id)
                .map(|idx| reg.taps.swap_remove(idx));
            reg.sync_count();
            out
        };
        // Drop the removed closure outside `REGISTRY` so a hook's `Drop` cannot deadlock.
        drop(removed);
    }
}

/// Installs or replaces the process-wide runtime diagnostic hook.
///
/// Unlike `rune::on_gpu`, calling `on_diagnostic` again replaces the previous hook and resets the
/// process hook's deduplication table. Call [`clear_diagnostic_hook`] to remove it.
///
/// `f` is invoked directly on the emitting thread outside Rune's internal locks, wrapped in
/// [`std::panic::catch_unwind`]. It must be **non-blocking and non-reentrant**: do not acquire UI
/// locks, perform synchronous I/O, or call back into Rune GPU/window creation. Re-entrant
/// diagnostic emissions on the same thread while `f` executes are dropped.
pub fn on_diagnostic(f: impl Fn(&Diagnostic) + Send + Sync + 'static) {
    install_hook(Arc::new(f));
}

/// Non-generic body of [`on_diagnostic`], so each hook closure type only instantiates the thin
/// shell above.
fn install_hook(hook: HookFn) {
    let sink = Sink::new(hook);
    let previous = {
        let mut reg = lock_unpoisoned(&REGISTRY);
        let prev = reg.hook.replace(sink);
        reg.bump_epoch();
        reg.sync_count();
        prev
    };
    drop(previous);
}

/// Removes the process-wide diagnostic hook installed by [`on_diagnostic`], if any.
///
/// Active scoped taps created by [`tap_diagnostics`] are unaffected.
pub fn clear_diagnostic_hook() {
    let previous = {
        let mut reg = lock_unpoisoned(&REGISTRY);
        let prev = reg.hook.take();
        reg.sync_count();
        prev
    };
    drop(previous);
}

/// Registers an additive, RAII-scoped diagnostic tap active until the returned [`DiagnosticGuard`]
/// is dropped.
///
/// Each tap receives diagnostics emitted on any thread with its own independent bounded
/// deduplication table, without overwriting the process-wide [`on_diagnostic`] hook or colliding
/// with other concurrent taps dropped in any order. Useful for fault-injected unit tests and
/// scoped diagnostic capture around a specific operation.
///
/// The same **non-blocking, non-reentrant** contract as [`on_diagnostic`] applies; panics inside
/// `f` are caught with [`std::panic::catch_unwind`].
pub fn tap_diagnostics(f: impl Fn(&Diagnostic) + Send + Sync + 'static) -> DiagnosticGuard {
    push_tap(Arc::new(f))
}

/// Non-generic body of [`tap_diagnostics`], so each tap closure type only instantiates the thin
/// shell above.
fn push_tap(hook: HookFn) -> DiagnosticGuard {
    let sink = Sink::new(hook);
    let id = {
        let mut reg = lock_unpoisoned(&REGISTRY);
        let mut id = reg.next_id.wrapping_add(1);
        if id == 0 {
            id = 1;
        }
        reg.next_id = id;
        reg.taps.push((id, sink));
        reg.bump_epoch();
        reg.sync_count();
        id
    };
    DiagnosticGuard { id }
}

/// Trims `message` and truncates it to at most [`MAX_DIAGNOSTIC_MESSAGE_BYTES`] bytes on a valid
/// UTF-8 character boundary (appending `"..."` when shortened). Returns `fallback` when `message`
/// is empty after trimming.
#[doc(hidden)]
pub fn truncate_message(message: &str, fallback: &str) -> String {
    let trimmed = message.trim();
    if trimmed.is_empty() {
        return truncate_to_bytes(fallback.trim(), MAX_DIAGNOSTIC_MESSAGE_BYTES);
    }
    truncate_to_bytes(trimmed, MAX_DIAGNOSTIC_MESSAGE_BYTES)
}

fn truncate_to_bytes(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let suffix = "...";
    if max_bytes <= suffix.len() {
        let mut end = max_bytes;
        while end > 0 && !text.is_char_boundary(end) {
            end -= 1;
        }
        return text[..end].to_owned();
    }
    let mut end = max_bytes - suffix.len();
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    let mut out = String::with_capacity(end + suffix.len());
    out.push_str(&text[..end]);
    out.push_str(suffix);
    out
}

/// Returns `true` when the process-wide diagnostic hook or at least one scoped tap is active.
#[doc(hidden)]
pub fn has_listeners() -> bool {
    ACTIVE_LISTENERS.load(Ordering::Acquire) != 0
}

/// Returns a non-zero generation counter while at least one diagnostic listener is active, or `0`
/// when none are installed. Increments when a hook or tap installs or deduplication resets so hot
/// paths can skip formatting once emitted for the current listener set.
#[doc(hidden)]
pub fn listener_epoch() -> u64 {
    if ACTIVE_LISTENERS.load(Ordering::Acquire) == 0 {
        return 0;
    }
    LISTENER_EPOCH.load(Ordering::Acquire)
}

fn normalize_window(window: Option<&str>) -> Option<String> {
    window
        .map(str::trim)
        .filter(|w| !w.is_empty())
        .map(|w| truncate_to_bytes(w, MAX_DIAGNOSTIC_MESSAGE_BYTES))
}

/// Clears per-sink deduplication and mute state for `code` across the installed process hook and
/// all active scoped taps (for example, resetting [`DiagnosticCode::GpuDeviceLost`] after
/// successful GPU recovery so future device losses continue to be delivered).
#[doc(hidden)]
pub fn reset_code(code: DiagnosticCode) {
    if !has_listeners() {
        return;
    }
    let mut reg = lock_unpoisoned(&REGISTRY);
    if let Some(sink) = reg.hook.as_mut() {
        sink.dedup.clear_code(code);
    }
    for (_, sink) in &mut reg.taps {
        sink.dedup.clear_code(code);
    }
    reg.bump_epoch();
}

/// Clears per-sink deduplication entries matching `window` for `code` (and un-mutes the code if
/// entries were freed below [`MAX_DISTINCT_PER_CODE`]) so recovering a window's surface after
/// resize-configure failures lets future failures on that window surface again without discarding
/// other windows' deduplication state.
#[doc(hidden)]
pub fn reset_code_for_window(code: DiagnosticCode, window: Option<&str>) {
    if !has_listeners() {
        return;
    }
    let normalized = normalize_window(window);
    let mut reg = lock_unpoisoned(&REGISTRY);
    if let Some(sink) = reg.hook.as_mut() {
        sink.dedup.clear_window_code(code, normalized.as_deref());
    }
    for (_, sink) in &mut reg.taps {
        sink.dedup.clear_window_code(code, normalized.as_deref());
    }
    reg.bump_epoch();
}

/// Emits a structured runtime diagnostic to the installed [`on_diagnostic`] hook and any active
/// [`tap_diagnostics`] guards.
///
/// Fast-paths immediately with a single atomic load when no listener is installed, drops
/// re-entrant emissions on the same thread, releases internal locks before invoking hooks, and
/// catches panics from user callbacks via [`std::panic::catch_unwind`].
#[doc(hidden)]
pub fn emit(
    subsystem: DiagnosticSubsystem,
    severity: DiagnosticSeverity,
    code: DiagnosticCode,
    window: Option<&str>,
    message: impl AsRef<str>,
) {
    if ACTIVE_LISTENERS.load(Ordering::Acquire) == 0 {
        return;
    }
    emit_at(subsystem, severity, code, window, message.as_ref(), now());
}

fn emit_at(
    subsystem: DiagnosticSubsystem,
    severity: DiagnosticSeverity,
    code: DiagnosticCode,
    window: Option<&str>,
    message: &str,
    at: Instant,
) {
    debug_assert!(
        code.subsystem().is_none_or(|expected| expected == subsystem),
        "diagnostic code {:?} belongs to {:?}, emitted under {:?}",
        code,
        code.subsystem(),
        subsystem,
    );
    if IN_DISPATCH.with(Cell::get) {
        return;
    }
    let base = Diagnostic {
        subsystem,
        severity,
        code,
        message: truncate_message(message, code.as_str()),
        window: normalize_window(window),
        at,
    };

    let deliveries = {
        let mut reg = lock_unpoisoned(&REGISTRY);
        if reg.hook.is_none() && reg.taps.is_empty() {
            return;
        }
        let mut list = Vec::with_capacity(usize::from(reg.hook.is_some()) + reg.taps.len());
        if let Some(sink) = reg.hook.as_mut()
            && let Some(item) = sink.plan(&base)
        {
            list.push(item);
        }
        for (_, sink) in &mut reg.taps {
            if let Some(item) = sink.plan(&base) {
                list.push(item);
            }
        }
        list
    };

    if deliveries.is_empty() {
        return;
    }

    IN_DISPATCH.with(|flag| flag.set(true));
    let _guard = DispatchGuard;
    for (hook, diag) in deliveries {
        if catch_unwind(AssertUnwindSafe(|| hook(&diag))).is_err() {
            // Swallow user hook panics so they never unwind across wgpu callbacks or drop paths.
        }
    }
}

#[cfg(test)]
#[path = "diagnostic_tests.rs"]
mod tests;
