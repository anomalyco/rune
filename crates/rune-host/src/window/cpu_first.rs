//! CPU-first startup and handover policy ([`CpuFirst`]) for platforms with a live CPU renderer
//! (Windows, Linux, macOS, and web pages/islands).

/// Controls whether a window opens on Rune's live CPU renderer (`CpuPainter`) before handing over
/// to the GPU, stays on the CPU renderer, or skips CPU-first startup altogether.
///
/// Configure per window with [`App::cpu_first`](crate::App::cpu_first) or
/// [`WindowSpec::cpu_first`](crate::WindowSpec::cpu_first). Defaults to [`CpuFirst::Auto`].
///
/// # Feature requirement
///
/// Requires Rune's default-on `cpu-boot` Cargo feature. When `rune` is built with
/// `default-features = false` and without `cpu-boot`, windows open directly on the GPU. Default
/// [`CpuFirst::Auto`] (with `RUNE_CPU_FIRST` unset) and resolved [`CpuFirst::Off`] stay silent;
/// explicitly requesting CPU-first rendering via [`CpuFirst::Only`], [`CpuFirst::Gpu`], or a
/// recognized non-off `RUNE_CPU_FIRST` / `globalThis.RUNE_CPU_FIRST` value emits a once-per-process
/// degraded warning (stderr on native, `console.warn` on web, `SurfaceFeatureFallback` diagnostic,
/// and the `cpu_first.feature_missing` mark).
///
/// # Environment override
///
/// `RUNE_CPU_FIRST` (on Windows, Linux, and macOS) and `globalThis.RUNE_CPU_FIRST` (on web) override the
/// configured builder value without a rebuild, matching `RUNE_GPU_BACKEND`:
///
/// - `"0"` or `"off"` selects [`CpuFirst::Off`].
/// - `"only"` selects [`CpuFirst::Only`].
/// - `"auto"` selects [`CpuFirst::Auto`].
/// - `"gpu"` or `"prefer-gpu"` selects [`CpuFirst::Gpu`].
/// - Unset, empty, or unrecognized values leave the builder value in effect.
///
/// # Platform notes
///
/// - **Windows**: applies to visible opaque windows that do not already hold a GPU device. Under
///   [`CpuFirst::Auto`] with the automatic adapter policy (`WGPU_ADAPTER_NAME` unset), machines whose
///   only DXGI/wgpu adapters are software ones (WARP) stay on `CpuPainter` instead of handing over
///   at idle, and an opaque second window ignores any software GPU held in the shared pool by a
///   transparent window or overlay. On a confirmed software-only opaque window or explicit
///   [`CpuFirst::Only`], purely cosmetic modifiers (`El::blur`, non-90° `TurnedLayer`,
///   `ScrollFade::blur`, `LayerMotionBlur`, nested `El::backdrop_blur`) paint degraded live on
///   `CpuPainter` on both frame 1 and mid-session without escalating to WARP. Under
///   [`CpuFirst::Auto`] + `Policy::Automatic` once `SoftwareDeferred`, degradable
///   non-`NativeSurface` blockers (`LayerMask`, `ElementShader`, `Effect`, `LinearBlend`) also stay
///   on degraded `CpuPainter` to avoid WARP; [`CpuFirst::Only`] + `Policy::Automatic` never
///   escalates (painting degradable non-`NativeSurface` blockers degraded and returning
///   `GpuUnavailable` for hard blockers). Non-degradable blockers (`SlugText`, `OutlineGlyph`,
///   `UnknownKind`, `Target`), `NativeSurface`, [`CpuFirst::Gpu`], [`CpuFirst::Off`], and
///   pinned `WGPU_ADAPTER_NAME` adapters still allow WARP (with [`CpuFirst::Gpu`] deferring WARP
///   at idle under `Policy::Automatic`).
/// - **Linux**: applies to visible opaque windows that do not already hold a GPU device. Under
///   [`CpuFirst::Only`] with `Policy::Automatic`, background GPU handover does not start on idle
///   and `NeedsGpu` frames never escalate (degradable non-`NativeSurface` blockers paint degraded;
///   hard blockers return `GpuUnavailable`); `Policy::Pinned` still escalates on hard blockers.
///   Under [`CpuFirst::Auto`] with `WGPU_ADAPTER_NAME`
///   unset, the background GPU starts on idle, and when its adapter is a software one
///   (`wgpu::DeviceType::Cpu`: lavapipe, llvmpipe) the window stays on `CpuPainter` for plain and
///   cosmetic-only frames instead of handing over to it; a frame that requires hard GPU content
///   hands over to it while mid-session degradable frames paint live instead of freezing.
///   Under [`CpuFirst::Gpu`], opaque windows still open on `CpuPainter` and start background GPU
///   handover on idle, but never defer software adapters (`lavapipe`/`llvmpipe`), handing over once
///   ready and staying gracefully on `CpuPainter` if no GPU device can be created at all.
///   On Wayland, visible transparent windows also open on `CpuPainter` (with `wl_shm` ARGB8888
///   buffers) under [`CpuFirst::Auto`] or [`CpuFirst::Gpu`] with automatic adapter selection and
///   hand over to the GPU once ready. Other transparent windows open on the GPU whenever a GPU
///   surface can be made; under [`CpuFirst::Auto`], [`CpuFirst::Gpu`], or [`CpuFirst::Only`] with
///   automatic adapter selection
///   (`WGPU_ADAPTER_NAME` unset), if pre-swapchain GPU startup fails (for example, no Vulkan driver
///   is installed), or if an X11 display lacks `DRI3` and only a software Vulkan adapter
///   (`llvmpipe`/`lavapipe`) is available, a
///   visible transparent window falls back to `CpuPainter` with alpha buffers (`wl_shm` ARGB8888
///   on Wayland; a 32-bit ARGB TrueColor visual on X11, or a 24-bit opaque window with the theme
///   background if the X server has no 32-bit visual) and stays on the CPU without retrying
///   Vulkan, painting degradable `NeedsGpu` features without their GPU-only modifier. Under
///   [`CpuFirst::Off`] or a pinned `WGPU_ADAPTER_NAME`, a transparent window returns the GPU
///   startup error without falling back to the CPU renderer.
/// - **Web (`wasm32`)**: applies to full-window apps, and [`CpuFirst::Only`] (including
///   `globalThis.RUNE_CPU_FIRST = "only"`) also applies to inline `App::canvas_id` canvases and
///   web islands (`WebIsland`, `rune::web::mount_island`). On full-window pages under
///   [`CpuFirst::Auto`], software/fallback WebGPU and WebGL2 adapters (`DeviceType::Cpu` /
///   `isFallbackAdapter`, SwiftShader, `llvmpipe`) are rejected before creating a device so the
///   page stays on the 2D CPU canvas. Under [`CpuFirst::Gpu`], a full-window page starts on the 2D
///   CPU canvas for instant first paint, then hands over to WebGPU/WebGL2 once ready—accepting
///   software/fallback adapters—and stays on the 2D CPU canvas if no GPU backend is available.
///   Under [`CpuFirst::Only`], full-window pages, inline canvases, and web islands stay on the 2D
///   CPU canvas (inline canvases and islands paint directly onto their own `<canvas>` in document
///   flow) and never request WebGPU or WebGL2. Because HTML permanently locks a `<canvas>` to its
///   first context type (`2d` vs `webgpu`/`webgl2`) and `2d` `alpha` mode, remounting an inline
///   canvas with a different renderer or transparency setting requires a fresh `<canvas>` element.
///   `App::web_document` pages and inline canvases under `Auto`/`Gpu`/`Off` start on the GPU.
/// - **macOS**: Macs with a Metal device keep their current GPU path under [`CpuFirst::Auto`] and
///   [`CpuFirst::Gpu`]. When no Metal device exists (for example, macOS virtual machines without GPU passthrough),
///   or under [`CpuFirst::Auto`] on `macOS >= 13` with only Intel GPUs, and `WGPU_ADAPTER_NAME` is unset, or whenever [`CpuFirst::Only`] / `RUNE_CPU_FIRST=only` is
///   configured, windows open on `CpuPainter` (presenting BGRA frames through a `CALayer`
///   `CGImage` sublayer at the backing scale, with native `El::system_material` backdrop views on
///   transparent windows and zero Metal initialization) and stay there without GPU handover,
///   pacing animated frames by timer backoff and painting degradable `NeedsGpu` features without
///   their GPU-only modifier. [`CpuFirst::Gpu`] (`gpu` / `prefer-gpu`) and [`CpuFirst::Off`]
///   (`0` / `off`) keep Intel Metal on `macOS >= 13` (`macOS < 13` stays unchanged); [`CpuFirst::Off`] returns the startup error without Metal.
/// - **Headless**: honored when no hard GPU host feature is active (no custom `Compositor`, no
///   `GpuFrameSink`, no caller-provided `App::gpu`, no `--cpu-boot`, and non-HDR capture).
///   [`CpuFirst::Only`] (or `RUNE_CPU_FIRST=only`) selects `CpuPainter` directly without GPU
///   initialization. Under [`CpuFirst::Auto`] or [`CpuFirst::Gpu`] with automatic adapter selection
///   (`WGPU_ADAPTER_NAME` unset, `RUNE_GPU_BACKEND` not `gl`/`gles`, `WGPU_BACKEND` not `gl`),
///   hardware GPUs and primary software GPUs (`lavapipe` Vulkan, Windows WARP) stay on `wgpu`,
///   while Vulkan-less hosts whose only fallback would be software GL (`llvmpipe`/`softpipe`/`swrast`)
///   fall back to `CpuPainter` (painting degradable `NeedsGpu` modifiers with a one-time diagnostic
///   and lazily promoting to `wgpu` only if a non-degradable blocker such as `SlugText` appears).
///   [`CpuFirst::Off`] (`RUNE_CPU_FIRST=0`/`off`) keeps `wgpu` including software GL.
/// - **iOS**: ignored (windows open on the GPU as before).
///
/// # First-frame GPU waits and diagnostics
///
/// A CPU-first window paints its first frame on `CpuPainter` only when every primitive in the
/// frame is CPU-supported. Any `NeedsGpu` feature causes frame 1 to wait for the GPU instead of
/// showing a CPU frame: linear-light blending (`App::srgb_blend(false)` -> `LinearBlend`),
/// native surfaces (`NativeSurface`), `FontSmoothing::Slug` (`SlugText`), `El::blur`
/// (`LayerBlur`), `El::shader` (`ElementShader`), layers rotated by an angle other than a
/// multiple of 90° (`TurnedLayer`), `El::backdrop_blur` inside an enclosing layer
/// (`BackdropBlur`), compositor `El::effect` slots (`Effect`), Slug or missing outline glyphs
/// (`OutlineGlyph`), unknown instance kinds (`UnknownKind`), or a window larger than the CPU
/// target buffer cap (`Target`). On software-only machines (Mesa lavapipe/llvmpipe or Windows
/// WARP), waiting for the GPU on frame 1 blocks on the software GPU's full device and pipeline
/// build.
///
/// When that happens, `rune::marks::marks()` records `cpu_first.needs_gpu`,
/// `rune::marks::notes()` records `("cpu_first.needs_gpu", "<NeedsGpu>")` (plus
/// `("cpu_first.needs_gpu.element", "<keyed/path>")` when a keyed element caused it), and
/// running with `RUNE_GPU_LOG=1` or `RUNE_PERF_WARN=1` prints a diagnostic line on stderr naming
/// the reason and element.
///
/// ```no_run
/// use rune::{App, AppSpec, CpuFirst, el};
///
/// App::new(AppSpec::new("Plan", (960.0, 640.0), || (), |_, _| el()))
///     .cpu_first(CpuFirst::Only)
///     .run();
/// ```
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum CpuFirst {
    /// Default startup: open opaque windows on the CPU while no GPU exists yet and hand over to
    /// the GPU in the background once the first frame is shown (and on full-window web pages, paint
    /// first frames on the 2D canvas until WebGPU/WebGL2 takes over).
    ///
    /// On Windows machines whose only adapters are software ones (WARP), and on Linux when the GPU
    /// made in the background is a software one (lavapipe, llvmpipe), with `WGPU_ADAPTER_NAME`
    /// unset, stays on `CpuPainter` at idle and hands over lazily on the first frame that needs the
    /// GPU. Opt out with `App::cpu_first(CpuFirst::Off)`, `RUNE_CPU_FIRST=0`, or
    /// `WGPU_ADAPTER_NAME`.
    #[default]
    Auto,
    /// Open opaque windows on the CPU renderer while no GPU exists yet, then hand over to a
    /// hardware GPU in the background once it is ready (and on full-window web pages, accept
    /// browser WebGPU/WebGL2 once ready).
    ///
    /// On Windows and Linux under `Policy::Automatic` (`WGPU_ADAPTER_NAME` unset), software GPU
    /// adapters (`wgpu::DeviceType::Cpu`: Windows WARP, Linux Mesa `lavapipe`/`llvmpipe`) defer
    /// at idle just like [`CpuFirst::Auto`] so opaque windows stay on crisp `CpuPainter`, while
    /// `Policy::Pinned` (`WGPU_ADAPTER_NAME`), transparent windows without CPU alpha support, and
    /// hard `NeedsGpu` surfaces (`NativeSurface`, `ElementShader`, `LayerMask`, `Effect`,
    /// `SlugText`) still hand over cleanly.
    Gpu,
    /// Open opaque windows on the CPU renderer and do not start background GPU handover on idle.
    ///
    /// Under `Policy::Automatic` on Windows and Linux, stays on CPU for `NeedsGpu` frames (painting
    /// degradable blockers degraded, never escalating); `Policy::Pinned`, transparent windows (unless Linux pre-swapchain GPU startup fails
    /// with no pinned adapter) and windows that already have a GPU keep using the GPU. On web
    /// full-window pages, inline canvases (`App::canvas_id`), and web islands, stays on the 2D
    /// CPU canvas without requesting WebGPU or WebGL2.
    Only,
    /// Skip CPU-first startup and open directly on the GPU without falling back to the CPU
    /// renderer if no GPU surface can be made (on web, skip the 2D CPU canvas underlay and start
    /// directly on WebGPU/WebGL2).
    Off,
}

impl CpuFirst {
    /// Parses a `RUNE_CPU_FIRST` environment or browser-global value.
    #[doc(hidden)] pub fn parse_env(raw: &str) -> Option<Self> {
        let trimmed = raw.trim();
        if trimmed == "0" || trimmed.eq_ignore_ascii_case("off") {
            Some(Self::Off)
        } else if trimmed.eq_ignore_ascii_case("only") {
            Some(Self::Only)
        } else if trimmed.eq_ignore_ascii_case("auto") {
            Some(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("gpu") || trimmed.eq_ignore_ascii_case("prefer-gpu") {
            Some(Self::Gpu)
        } else {
            None
        }
    }

    /// Resolves the effective mode from this builder value and an optional `RUNE_CPU_FIRST`
    /// override. A recognized override wins over `self`.
    #[doc(hidden)] pub fn resolve(self, env: Option<&str>) -> Self {
        env.and_then(Self::parse_env).unwrap_or(self)
    }

    /// Effective mode on desktop, resolving `RUNE_CPU_FIRST` over `self`.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn effective(self) -> Self {
        self.resolve(crate::env::var("RUNE_CPU_FIRST").as_deref())
    }

    /// Whether a desktop window opens on the CPU renderer given its transparency, whether this
    /// host already owns a GPU, and whether another window in the event loop holds a live GPU.
    ///
    /// - `Auto` / `Gpu`: opaque, no own GPU, and no live shared GPU.
    /// - `Only`: opaque and no own GPU, even if another window already holds a live GPU.
    /// - `Off`: never opens on the CPU.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn opens_on_cpu(self, transparent: bool, has_gpu: bool, live_pool_gpu: bool) -> bool {
        if transparent || has_gpu {
            return false;
        }
        match self {
            Self::Auto | Self::Gpu => !live_pool_gpu,
            Self::Only => true,
            Self::Off => false,
        }
    }

    /// Pure desktop rule for whether a window opens on the CPU renderer given its adapter policy
    /// and any live GPU currently held in the event loop's shared pool.
    ///
    /// Under `CpuFirst::Auto` or `CpuFirst::Gpu` with `Policy::Automatic`, a live software GPU
    /// (`DeviceType::Cpu`: WARP on Windows, lavapipe/llvmpipe on Linux) held in `gpu_pool`
    /// (created by a transparent window, overlay, or earlier `NeedsGpu` window) does not pull a
    /// second opaque window onto the software GPU. Hardware pool GPUs, pinned adapters,
    /// transparent windows, `CpuFirst::Off`, and `CpuFirst::Only` follow [`Self::opens_on_cpu`].
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn opens_on_cpu_with_pool(
        self,
        policy: crate::gpu::fallback::Policy,
        transparent: bool,
        has_gpu: bool,
        pool_gpu: Option<rune_gpu::DeviceType>,
    ) -> bool {
        let live_pool_gpu = match (self, policy, pool_gpu) {
            (
                Self::Auto | Self::Gpu,
                crate::gpu::fallback::Policy::Automatic,
                Some(rune_gpu::DeviceType::Cpu),
            ) => false,
            (_, _, Some(_)) => true,
            (_, _, None) => false,
        };
        self.opens_on_cpu(transparent, has_gpu, live_pool_gpu)
    }

    /// Like [`Self::opens_on_cpu_with_pool`], treating auto-deferred adapters (software and NVIDIA
    /// Kepler `NVK`) as non-reusable under `Auto`/`Gpu` + `Policy::Automatic`.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn opens_on_cpu_with_pool_info(self, policy: crate::gpu::fallback::Policy, transparent: bool, has_gpu: bool, pool_gpu: Option<&rune_gpu::AdapterInfo>) -> bool {
        let ty = pool_gpu.map(|info| if crate::gpu::pick::is_auto_deferred_info(info) { rune_gpu::DeviceType::Cpu } else { info.device_type });
        self.opens_on_cpu_with_pool(policy, transparent, has_gpu, ty)
    }

    /// Whether a CPU-opened desktop window should start background GPU handover on idle once its
    /// first frame is ready and any retry backoff has elapsed.
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn gpu_owed(self, ready_and_due: bool) -> bool {
        ready_and_due && !matches!(self, Self::Only)
    }

    /// Whether a Linux window may open on `CpuPainter` given its initial visibility and display
    /// server.
    ///
    /// Wayland defers `visible(false)` window creation until first `open()` / `show()`, so only
    /// visible Wayland windows open here. X11 (`!wayland`) creates hidden windows at startup and
    /// allows them to open on `CpuPainter` while staying `Life::Unopened` with zero redraws.
    #[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn linux_can_open_on_cpu(visible: bool, wayland: bool) -> bool {
        visible || !wayland
    }

    /// Whether a Linux transparent window eligible for CPU open (`can_open_cpu`, from
    /// [`Self::linux_can_open_on_cpu`]) whose pre-swapchain GPU startup failed may fall back to
    /// `CpuPainter` (starting with `GpuJob::Failed`, never retrying Vulkan).
    ///
    /// - Returns `false` for opaque windows, displays/states where CPU open is ineligible (such as
    ///   hidden Wayland), under `CpuFirst::Off` (explicit GPU-only opt-out), under `Policy::Pinned`
    ///   (`WGPU_ADAPTER_NAME` explicitly requested a GPU), or after a swapchain has been configured
    ///   / on transient device errors.
    /// - Returns `true` only under `CpuFirst::Auto`, `CpuFirst::Gpu`, or `CpuFirst::Only` with
    ///   `Policy::Automatic` on pre-swapchain failures (`SurfaceCreate`, `DeviceCreate`,
    ///   `SurfaceUnsupported`).
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn transparent_gpu_fallback(
        self,
        can_open_cpu: bool,
        transparent: bool,
        policy: crate::gpu::fallback::Policy,
        failure: crate::gpu::fallback::Failure,
    ) -> bool {
        use crate::gpu::fallback::{Failure, Policy};
        if !can_open_cpu || !transparent {
            return false;
        }
        if matches!(self, Self::Off) || matches!(policy, Policy::Pinned) {
            return false;
        }
        matches!(
            failure,
            Failure::SurfaceCreate | Failure::DeviceCreate | Failure::SurfaceUnsupported
        )
    }

    /// Shared desktop (Windows + Linux) policy for a CPU-opened window whose exact CPU paint
    /// reported `reason` (already promoted to a hard blocker if any non-cosmetic blocker exists in
    /// the same scene).
    ///
    /// - Confirmed software-only windows (`CpuGpuState::SoftwareDeferred`, `CpuGpuState::Failed`)
    ///   and explicit [`CpuFirst::Only`] windows paint cosmetic modifiers (`LayerBlur`,
    ///   `TurnedLayer`, `ScrollFadeBlur`, `LayerMotionBlur`, nested `BackdropBlur`) degraded on
    ///   both frame 1 and mid-session with zero GPU escalation.
    /// - After permanent GPU failure (`CpuGpuState::Failed`) or under [`CpuFirst::Only`] with
    ///   `Policy::Automatic`, hard blockers never escalate or silently degrade as cosmetic OK: they
    ///   return `GpuUnavailable` so hosts log the diagnostic once, and `NativeSurface` (or any
    ///   non-degradable blocker) returns `Unavailable` on frame 1 and `KeepPreviousFrame` mid-session.
    /// - On Windows, `CpuGpuState::SoftwareDeferred` under [`CpuFirst::Auto`] + `Policy::Automatic`
    ///   also keeps degradable non-`NativeSurface` blockers on CPU (`PaintDegraded` + `StayOnCpu`)
    ///   to avoid escalating to D3D12 WARP across multi-PSO sessions.
    /// - Pending probes (`Auto`/`Gpu` + `Policy::Automatic`, `Waiting`/`Building`) use
    ///   `ProbeHardwareOnly` on cosmetic modifiers. Non-degradable blockers, `NativeSurface`,
    ///   `Policy::Pinned`, [`CpuFirst::Gpu`], and [`CpuFirst::Off`] still escalate
    ///   (`EscalateAllowSoftware`), painting degradable mid-session frames live so the window never freezes.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn needs_gpu_policy(
        self,
        policy: crate::gpu::fallback::Policy,
        gpu_state: CpuGpuState,
        first_frame_ready: bool,
        reason: crate::render::cpu_boot::NeedsGpu,
    ) -> NeedsGpuPolicy {
        use crate::gpu::fallback::Policy;

        let cosmetic = reason.is_cosmetic_modifier();
        let degradable = reason.is_degradable();

        match (gpu_state, matches!(self, Self::Only) && matches!(policy, Policy::Automatic)) {
            #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
            (CpuGpuState::HandingOver, _) => NeedsGpuPolicy {
                paint: if first_frame_ready { NeedsGpuPaint::KeepPreviousFrame } else { NeedsGpuPaint::WaitForGpu },
                escalation: NeedsGpuEscalation::StayOnCpu,
            },
            (CpuGpuState::Failed, _) | (_, true) => {
                let paint = if degradable && !matches!(reason, crate::render::cpu_boot::NeedsGpu::NativeSurface) {
                    NeedsGpuPaint::PaintDegraded
                } else if first_frame_ready {
                    NeedsGpuPaint::KeepPreviousFrame
                } else {
                    NeedsGpuPaint::Unavailable
                };
                let escalation = if cosmetic { NeedsGpuEscalation::StayOnCpu } else { NeedsGpuEscalation::GpuUnavailable };
                NeedsGpuPolicy { paint, escalation }
            }
            (CpuGpuState::SoftwareDeferred, false) => {
                // Windows 11 `d3d10warp.dll` 10.0.26100.10248 overflows its 1,024-slot shader-JIT
                // alloca table inside `ExecuteCommandLists` across multi-PSO sessions; reserve WARP
                // for explicit `CpuFirst::Gpu`/`Off`, `Policy::Pinned`, or non-degradable blockers
                // like `NativeSurface`.
                let win_keep_degraded = cfg!(target_os = "windows")
                    && matches!(self, Self::Auto)
                    && matches!(policy, Policy::Automatic)
                    && degradable
                    && !matches!(reason, crate::render::cpu_boot::NeedsGpu::NativeSurface);
                if cosmetic || win_keep_degraded {
                    NeedsGpuPolicy { paint: NeedsGpuPaint::PaintDegraded, escalation: NeedsGpuEscalation::StayOnCpu }
                } else {
                    NeedsGpuPolicy {
                        paint: if !first_frame_ready { NeedsGpuPaint::WaitForGpu } else if degradable { NeedsGpuPaint::PaintDegraded } else { NeedsGpuPaint::KeepPreviousFrame },
                        escalation: NeedsGpuEscalation::EscalateAllowSoftware,
                    }
                }
            }
            (CpuGpuState::Waiting | CpuGpuState::Building, false) => {
                if matches!(self, Self::Only) && cosmetic {
                    return NeedsGpuPolicy {
                        paint: NeedsGpuPaint::PaintDegraded,
                        escalation: NeedsGpuEscalation::StayOnCpu,
                    };
                }
                let paint = if !first_frame_ready {
                    NeedsGpuPaint::WaitForGpu
                } else if degradable {
                    NeedsGpuPaint::PaintDegraded
                } else {
                    NeedsGpuPaint::KeepPreviousFrame
                };
                let escalation = if cosmetic
                    && matches!(self, Self::Auto | Self::Gpu)
                    && matches!(policy, Policy::Automatic)
                {
                    NeedsGpuEscalation::ProbeHardwareOnly
                } else {
                    NeedsGpuEscalation::EscalateAllowSoftware
                };
                NeedsGpuPolicy { paint, escalation }
            }
        }
    }

    /// Whether a macOS window opens on `CpuPainter` and stays there with no GPU handover.
    ///
    /// - Already owns a GPU (or an explicit `initial_gpu` was passed): `false`.
    /// - `CpuFirst::Off`: `false` (explicit GPU-only opt-out).
    /// - `CpuFirst::Only`: `true` (even on a Mac with a Metal device).
    /// - `CpuFirst::Auto` / `CpuFirst::Gpu`: `true` only when no Metal device exists
    ///   (`!has_metal_device`) and adapter selection is `Policy::Automatic` (`WGPU_ADAPTER_NAME`
    ///   unset). Macs with a Metal device keep their GPU path unchanged.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn macos_opens_on_cpu(
        self,
        policy: crate::gpu::fallback::Policy,
        has_gpu: bool,
        has_metal_device: bool,
    ) -> bool {
        if has_gpu {
            return false;
        }
        match self {
            Self::Auto | Self::Gpu => !has_metal_device && matches!(policy, crate::gpu::fallback::Policy::Automatic),
            Self::Only => true,
            Self::Off => false,
        }
    }

    /// Lazy variant of [`Self::macos_opens_on_cpu`] that avoids probing Metal (`MTLCopyAllDevices`)
    /// whenever the decision is already fixed (`CpuFirst::Only`, `CpuFirst::Off`, `has_gpu`, or
    /// `Policy::Pinned`), keeping `CpuFirst::Only` completely Metal-free.
    #[cfg(not(target_arch = "wasm32"))]
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub fn macos_opens_on_cpu_lazy(
        self,
        policy: crate::gpu::fallback::Policy,
        has_gpu: bool,
        has_metal_device: impl FnOnce() -> bool,
    ) -> bool {
        if has_gpu {
            return false;
        }
        match self {
            Self::Auto | Self::Gpu => {
                matches!(policy, crate::gpu::fallback::Policy::Automatic) && !has_metal_device()
            }
            Self::Only => true,
            Self::Off => false,
        }
    }

    /// Whether a macOS CPU-only window should paint a degradable `NeedsGpu` frame without its
    /// GPU-only modifier instead of aborting forever (there is no GPU handover on macOS).
    #[cfg_attr(not(any(target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn macos_degraded_paint(reason: crate::render::cpu_boot::NeedsGpu) -> bool {
        reason.is_degradable()
    }

    /// Whether `App::run` / `run_windows` on Android and iOS should automatically start
    /// `embed::prewarm()` before the native surface arrives.
    ///
    /// Returns `true` under `CpuFirst::Auto` (the default), `CpuFirst::Gpu`, and `CpuFirst::Off`
    /// when the app did not supply its own GPU (`App::with_gpu`), and `false` under
    /// `CpuFirst::Only` (or
    /// `RUNE_CPU_FIRST=only`) or when `has_gpu` is `true` so speculative GPU work is skipped.
    #[cfg_attr(not(any(target_os = "android", target_os = "ios", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn mobile_auto_prewarm(self, has_gpu: bool) -> bool {
        !has_gpu && !matches!(self, Self::Only)
    }

    /// Resolves how a web page's frames start from this effective mode and page layout flags.
    ///
    /// Document pages (`App::web_document`) always start on the GPU. Inline embedded canvases and
    /// islands honor `CpuFirst::Only` (`WebStart::CpuOnly`) and otherwise start on the GPU
    /// (`WebStart::GpuFirst`). Full-window apps follow `self`.
    #[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
    #[doc(hidden)] pub const fn web_start(self, document: bool, embedded: bool) -> WebStart {
        if document {
            return WebStart::GpuFirst;
        }
        if embedded {
            return match self {
                Self::Only => WebStart::CpuOnly,
                Self::Auto | Self::Gpu | Self::Off => WebStart::GpuFirst,
            };
        }
        match self {
            Self::Auto => WebStart::CpuFirst,
            Self::Gpu => WebStart::CpuFirstGpu,
            Self::Only => WebStart::CpuOnly,
            Self::Off => WebStart::GpuFirst,
        }
    }
}

/// Simplified GPU handover state of a CPU-opened desktop window for `NeedsGpu` policy decisions.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CpuGpuState {
    /// No background GPU job is currently running (`GpuJob::Waiting`).
    Waiting,
    /// A background GPU probe or build is in flight (`GpuJob::Building`).
    Building,
    /// Windows `SurfaceMode::HandingOver`: the GPU is already built and drawing this frame into an
    /// uncommitted visual.
    #[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
    HandingOver,
    /// Automatic idle probing confirmed only software adapters (WARP / lavapipe) exist; the window
    /// stays on `CpuPainter` for plain and cosmetic-only frames (`GpuJob::SoftwareDeferred`).
    SoftwareDeferred,
    /// GPU startup permanently failed (`GpuJob::Failed`); the window stays on `CpuPainter`.
    Failed,
}

/// How `CpuPainter` handles the current frame when exact CPU painting reports `NeedsGpu`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NeedsGpuPaint {
    /// First frame (`!first_frame_ready`): keep waiting / cloaked until the GPU draws frame 1.
    WaitForGpu,
    /// First frame (`!first_frame_ready`) cannot be painted on CPU (e.g. `NativeSurface` or a
    /// non-degradable blocker) and GPU startup permanently failed (`CpuGpuState::Failed`).
    Unavailable,
    /// Paint live with `Scene::degraded(true)` (omitting the GPU-only modifier).
    PaintDegraded,
    /// Hold the previously presented CPU frame on screen.
    KeepPreviousFrame,
}

/// How the GPU handover job responds when exact CPU painting reports `NeedsGpu`.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NeedsGpuEscalation {
    /// Do not start or escalate GPU handover (stay on `CpuPainter` cleanly for cosmetic frames).
    StayOnCpu,
    /// Hard GPU-only content encountered after permanent GPU failure (`CpuGpuState::Failed`): do
    /// not retry GPU startup, and surface the `cpu_first.needs_gpu` diagnostic instead of silently
    /// swallowing the blocker as cosmetic OK.
    GpuUnavailable,
    /// Probe for a hardware GPU only (`defer_software = true`): promotes if a hardware adapter
    /// exists, and defers into `GpuJob::SoftwareDeferred` without escalating if only software
    /// adapters exist. Leaves an in-flight hardware-only probe untouched.
    ProbeHardwareOnly,
    /// Start or urgently escalate GPU handover allowing software adapters (`defer_software = false`),
    /// bypassing `QUIET_WAIT`, because this frame contains hard GPU-only content or an explicit
    /// adapter override (`Policy::Pinned` / `CpuFirst::Off`).
    EscalateAllowSoftware,
}

/// Combined frame-paint and GPU-handover decision for a desktop CPU-first `NeedsGpu` frame.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub struct NeedsGpuPolicy {
    #[doc(hidden)] pub paint: NeedsGpuPaint,
    #[doc(hidden)] pub escalation: NeedsGpuEscalation,
}

/// Per-window once-flags for `cpu_first.needs_gpu` diagnostics.
///
/// Tracks permanent [`NeedsGpuEscalation::GpuUnavailable`] separately from earlier handover/fallback
/// events so an earlier `NeedsGpu` log on the same window never suppresses `GpuUnavailable` after
/// GPU startup fails.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[doc(hidden)] pub struct NeedsGpuLogGate {
    #[doc(hidden)] pub fallback_logged: bool,
    #[doc(hidden)] pub gpu_unavailable_logged: bool,
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(not(any(target_os = "windows", target_os = "linux", test, feature = "test-hooks")), allow(dead_code))]
impl NeedsGpuLogGate {
    /// Claims the per-window once-flag for `escalation`, returning `true` once for
    /// [`NeedsGpuEscalation::GpuUnavailable`] and once for earlier handover/fallback events.
    #[inline]
    #[doc(hidden)] pub fn take(&mut self, escalation: NeedsGpuEscalation) -> bool {
        let slot = if matches!(escalation, NeedsGpuEscalation::GpuUnavailable) {
            &mut self.gpu_unavailable_logged
        } else {
            &mut self.fallback_logged
        };
        !std::mem::replace(slot, true)
    }
}

/// How a web page's frames start: on the CPU until WebGPU/WebGL2 takes over (a full-window app
/// under `CpuFirst::Auto`, rejecting software adapters, or `CpuFirst::Gpu`, accepting software
/// adapters), on the CPU only (`CpuFirst::Only` on a full-window app, inline canvas, or web
/// island), or on the GPU from the first frame (`CpuFirst::Off`, a document page, or an inline
/// canvas/island under `Auto`/`Gpu`).
#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum WebStart {
    GpuFirst,
    CpuFirst,
    CpuFirstGpu,
    CpuOnly,
}

#[cfg_attr(not(any(target_arch = "wasm32", test, feature = "test-hooks")), allow(dead_code))]
impl WebStart {
    /// Whether this page opens on the 2D CPU canvas and hands over to WebGPU/WebGL2 once ready
    /// (`CpuFirst::Auto` or `CpuFirst::Gpu`).
    #[doc(hidden)] pub const fn is_cpu_first(self) -> bool {
        matches!(self, Self::CpuFirst | Self::CpuFirstGpu)
    }
}

/// Threads the CPU renderer paints on: the UI thread and up to eleven workers that park between
/// frames.
#[cfg(not(target_arch = "wasm32"))]
#[doc(hidden)] pub fn painter_threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 12)
}

/// Whether a desktop window opens on the CPU: an opaque window without its own GPU, following
/// [`Host::effective_cpu_first`] (`RUNE_CPU_FIRST` overrides `App::cpu_first` /
/// `WindowSpec::cpu_first`).
#[cfg(any(target_os = "windows", target_os = "linux"))]
#[doc(hidden)] pub fn opens_on_cpu(host: &crate::window::host::Host) -> bool {
    let mode = host.effective_cpu_first();
    if host.first_present.bypasses_cpu_first(mode, !cfg!(target_os = "windows") || cfg!(feature = "dx12-backend")) {
        return false;
    }
    let pool_gpu = host.gpu_pool.borrow().upgrade().filter(|gpu| !gpu.is_lost()).map(|gpu| gpu.adapter.get_info());
    mode.opens_on_cpu_with_pool_info(
        crate::gpu::pick::env_policy(), host.options.transparent,
        host.gpu.is_some() || host.has_parked_gpu() || host.initial_gpu.is_some(), pool_gpu.as_ref(),
    )
}

/// Strips or replaces characters that would break unescaped JSON/line consumers of
/// `rune::marks::notes()` (such as `launch-floor`), leaving normal element paths untouched.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test, feature = "test-hooks")),
    allow(dead_code)
)]
fn sanitize_note_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '"' => out.push('\''),
            '\\' => out.push('/'),
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// Records the `cpu_first.needs_gpu` launch mark and its paired note (`why.name()`, plus
/// `cpu_first.needs_gpu.element` when a keyed element path is known).
///
/// Keeps the existing `cpu_first.needs_gpu` mark name verbatim and allocates nothing unless an
/// element path is attached on the very first `NeedsGpu` event of the process (or test scope).
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn record_needs_gpu_marks(
    why: crate::render::cpu_boot::NeedsGpu,
    element: Option<&str>,
) {
    crate::marks::mark("cpu_first.needs_gpu");
    if !crate::marks::noted("cpu_first.needs_gpu") {
        crate::marks::note("cpu_first.needs_gpu", why.name());
        if let Some(element) = element.filter(|s| !s.is_empty()) {
            let sanitized = sanitize_note_value(element);
            if !sanitized.is_empty() {
                crate::marks::note(
                    "cpu_first.needs_gpu.element",
                    Box::leak(sanitized.into_boxed_str()),
                );
            }
        }
    }
}

/// Whether `RUNE_GPU_LOG` or `RUNE_PERF_WARN` requests `NeedsGpu` stderr diagnostics.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn needs_gpu_log_enabled_for(
    gpu_log: Option<&std::ffi::OsStr>,
    perf_warn: Option<&std::ffi::OsStr>,
) -> bool {
    let is_on = |v: &std::ffi::OsStr| !v.is_empty() && v != "0";
    gpu_log.is_some_and(is_on) || perf_warn.is_some_and(is_on)
}

#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test, feature = "test-hooks")),
    allow(dead_code)
)]
fn needs_gpu_log_enabled() -> bool {
    needs_gpu_log_enabled_for(
        crate::env::var_os("RUNE_GPU_LOG").as_deref(),
        crate::env::var_os("RUNE_PERF_WARN").as_deref(),
    )
}

/// Formats the diagnostic line emitted to stderr under `RUNE_GPU_LOG=1` or `RUNE_PERF_WARN=1`
/// when `CpuPainter` refuses a frame with `why`.
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn format_needs_gpu_log(
    why: crate::render::cpu_boot::NeedsGpu,
    element: Option<&str>,
    first_frame: bool,
    waits_for_gpu: bool,
) -> String {
    let reason = why.name();
    let detail = match element.filter(|s| !s.is_empty()) {
        Some(path) => format!("{reason}, element {path:?}"),
        None => reason.to_owned(),
    };
    match (first_frame, waits_for_gpu) {
        (true, true) => format!(
            "rune: the first frame needs the GPU ({detail}); it waits for the GPU instead of showing a CPU frame"
        ),
        (false, true) => format!(
            "rune: a frame needs the GPU ({detail}); starting GPU handover"
        ),
        (true, false) => format!(
            "rune: the first frame needs the GPU ({detail}); no GPU handover is available on this CPU-only window"
        ),
        (false, false) => format!(
            "rune: a frame needs the GPU ({detail}); holding the previous CPU frame (no GPU handover)"
        ),
    }
}

/// Records the `cpu_first.needs_gpu` mark/notes and prints the stderr diagnostic line once when
/// `RUNE_GPU_LOG=1` or `RUNE_PERF_WARN=1` is set.
#[cfg(not(target_arch = "wasm32"))]
#[cfg_attr(
    not(any(target_os = "windows", target_os = "linux", target_os = "macos", test, feature = "test-hooks")),
    allow(dead_code)
)]
#[doc(hidden)] pub fn record_needs_gpu(
    why: crate::render::cpu_boot::NeedsGpu,
    element: Option<&str>,
    first_frame: bool,
    waits_for_gpu: bool,
) {
    record_needs_gpu_marks(why, element);
    if needs_gpu_log_enabled() {
        eprintln!("{}", format_needs_gpu_log(why, element, first_frame, waits_for_gpu));
    }
}

/// Timer backoff interval for unpaced CPU frames from the monitor's refresh rate in millihertz
/// (defaulting to 60 Hz and clamped to 24..=480 Hz).
#[cfg_attr(not(any(target_os = "linux", target_os = "macos", test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub fn monitor_frame_interval(refresh_mhz: Option<u32>) -> std::time::Duration {
    let hz = refresh_mhz.map_or(60.0, |mhz| f64::from(mhz) / 1000.0);
    std::time::Duration::from_secs_f64(1.0 / hz.clamp(24.0, 480.0))
}

mod feature_warn;
#[doc(hidden)]
pub use feature_warn::{
    format_missing_cpu_boot_warning, warn_missing_cpu_boot, warn_missing_cpu_boot_with,
};

#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub mod frame_host;
#[cfg(any(target_os = "windows", target_os = "linux", target_os = "macos"))]
#[doc(hidden)] pub mod gate;
