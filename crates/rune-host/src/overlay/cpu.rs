//! Opt-in permanent CPU presentation path for transparent overlays on Windows
//! (`OverlaySpec::renderer(RendererKind::Cpu)`).
//!
//! Keeps the default `RendererKind::Gpu` overlay path untouched (`overlay/draw.rs` and
//! `overlay/surface.rs` take zero new branches for GPU overlays). On Windows, a CPU overlay creates
//! zero `wgpu::Instance`/`Adapter`/`Device`/`Surface`/`Renderer` objects, paints premultiplied
//! transparent BGRA frames (`clear = [0.0; 4]`, `Scene::lcd(false)`) through `CpuPainter`, and
//! presents them through documented Win32 `UpdateLayeredWindowIndirect` (`ULW_ALPHA`) via
//! `platform::win32::layered::LayeredPresenter`.

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
use crate::render::cpu_boot::{CpuPainter, NeedsGpu, Scene, Target};
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
use crate::runtime::RuntimeCore;
use crate::RendererKind;

#[cfg(target_os = "windows")]
use crate::platform::win32::layered::{LayeredPresenter, LayeredSeam};
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
use crate::platform::win32_layered::{LayeredPresenter, LayeredSeam};

#[cfg(target_os = "windows")]
#[path = "cpu/win32.rs"]
#[doc(hidden)] pub mod win32;
#[cfg(target_os = "windows")]
#[doc(hidden)] pub use win32::CpuOverlay;

/// Subscribes a newly created CPU layered overlay window to display tracking and live OS
/// accessibility text-scale updates (`UISettings.TextScaleFactorChanged` on Windows), matching
/// `OverlayCore::window` on the GPU path.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub fn subscribe_cpu_window<W>(
    window: &W,
    track_displays: impl FnOnce(&W),
    follow_text_scale: impl FnOnce(&W),
) {
    track_displays(window);
    follow_text_scale(window);
}

/// Target OS classification for the pure overlay backend selection policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OverlayTarget {
    Windows,
    MacOs,
    Linux,
    Other,
}

impl OverlayTarget {
    #[inline]
    #[doc(hidden)] pub const fn current() -> Self {
        if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

/// Pure backend selection decision for an overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum OverlayBackendChoice {
    /// Default GPU presentation through `wgpu`.
    Gpu,
    /// Opt-in Windows permanent CPU layered presentation (`UpdateLayeredWindowIndirect`).
    WindowsCpuLayered,
    /// `RendererKind::Cpu` was requested alongside `.compositor(...)`; stay on GPU and log once.
    GpuCompositorOverride,
    /// `RendererKind::Cpu` was requested, but Win32 layered setup failed once; stay on GPU.
    GpuAfterLayeredFailure,
    /// `RendererKind::Cpu` was requested on a platform that ignores it in Step 1 (stay on GPU).
    GpuPlatformUnsupported,
}

impl OverlayBackendChoice {
    #[inline]
    #[doc(hidden)] pub const fn is_cpu_layered(self) -> bool {
        matches!(self, Self::WindowsCpuLayered)
    }

    #[inline]
    #[doc(hidden)] pub const fn renderer_kind(self) -> RendererKind {
        if self.is_cpu_layered() {
            RendererKind::Cpu
        } else {
            RendererKind::Gpu
        }
    }
}

/// Pure selection policy deciding whether an overlay enters the Windows CPU layered path.
///
/// An overlay enters `WindowsCpuLayered` if and only if:
/// `target == Windows && requested == RendererKind::Cpu && !has_compositor && !cpu_layered_failed`.
#[inline]
#[doc(hidden)] pub const fn select_overlay_backend(
    target: OverlayTarget,
    requested: RendererKind,
    has_compositor: bool,
    cpu_layered_failed: bool,
) -> OverlayBackendChoice {
    match requested {
        RendererKind::Cpu => {
            if !matches!(target, OverlayTarget::Windows) {
                OverlayBackendChoice::GpuPlatformUnsupported
            } else if has_compositor {
                OverlayBackendChoice::GpuCompositorOverride
            } else if cpu_layered_failed {
                OverlayBackendChoice::GpuAfterLayeredFailure
            } else {
                OverlayBackendChoice::WindowsCpuLayered
            }
        }
        RendererKind::Gpu => OverlayBackendChoice::Gpu,
        _ => OverlayBackendChoice::Gpu,
    }
}

/// How a permanent CPU overlay reacts when `CpuPainter` reports `NeedsGpu`.
///
/// Unlike opaque-window `CpuFirst`, a CPU overlay never silently hands over to the GPU (which
/// would discard its 42-129 MiB memory saving).
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum NeedsGpuAction {
    /// Paint live via `Scene::degraded(true)`, log once, and note the reason in `surface_description`.
    DegradedPaint(NeedsGpu),
    /// Non-degradable reason after a frame was already presented: log once and hold previous pixels.
    HoldPreviousFrame(NeedsGpu),
    /// Non-degradable reason on frame 1 before anything presented: mark `Availability::Unavailable`.
    UnavailableFrameOne(NeedsGpu),
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[inline]
#[doc(hidden)] pub const fn classify_needs_gpu(reason: NeedsGpu, has_presented: bool) -> NeedsGpuAction {
    if reason.is_degradable() {
        NeedsGpuAction::DegradedPaint(reason)
    } else if has_presented {
        NeedsGpuAction::HoldPreviousFrame(reason)
    } else {
        NeedsGpuAction::UnavailableFrameOne(reason)
    }
}

/// Formats `OverlayHandle::surface_description()` for a Windows CPU layered overlay.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub fn format_surface_description(degraded: Option<NeedsGpu>) -> String {
    match degraded {
        None => "CpuPainter (Win32 layered, ULW_ALPHA)".to_owned(),
        Some(reason) => format!("CpuPainter (Win32 layered, degraded: {reason:?})"),
    }
}

/// Bit index for once-per-reason logging of `NeedsGpu` variants.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
const fn needs_gpu_bit(reason: NeedsGpu) -> u16 {
    match reason {
        NeedsGpu::LinearBlend => 1 << 0,
        NeedsGpu::NativeSurface => 1 << 1,
        NeedsGpu::SlugText => 1 << 2,
        NeedsGpu::LayerBlur => 1 << 3,
        NeedsGpu::ElementShader => 1 << 10,
        NeedsGpu::LayerMask => 1 << 11,
        NeedsGpu::LayerMotionBlur => 1 << 12,
        NeedsGpu::ScrollFadeBlur => 1 << 13,
        NeedsGpu::LayerDropShadow => 1 << 14,
        NeedsGpu::TurnedLayer => 1 << 4,
        NeedsGpu::BackdropBlur => 1 << 5,
        NeedsGpu::Effect => 1 << 6,
        NeedsGpu::OutlineGlyph => 1 << 7,
        NeedsGpu::UnknownKind => 1 << 8,
        NeedsGpu::Target => 1 << 9,
    }
}

#[cfg(target_os = "windows")]
use crate::platform::win32::backdrop::BackdropInputs as WinBackdropInputs;
#[cfg(all(any(test, feature = "test-hooks"), not(target_os = "windows")))]
use crate::platform::win32_backdrop::BackdropInputs as WinBackdropInputs;

/// Builds Windows DWM backdrop inputs for a CPU overlay (`cpu_painter: true`, `alpha_mode: None`,
/// `device_type: None`) so `surface_supports_dwm` is always `false` and zero DWM calls are issued.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub const fn cpu_backdrop_inputs(requested: crate::WindowBackdrop, build: Option<u32>) -> WinBackdropInputs {
    WinBackdropInputs {
        requested, build, transparent: true,
        swapchain: rune_gpu::Dx12SwapchainKind::DxgiFromVisual,
        alpha_mode: None, cpu_painter: true, device_type: None,
    }
}

/// Result of painting and presenting one CPU overlay frame through [`CpuPaintEngine`].
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[derive(Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum CpuPaintOutcome {
    /// Painted and presented to the layered window (optionally degraded).
    Presented {
        degraded: Option<NeedsGpu>,
        newly_logged: Option<NeedsGpu>,
    },
    /// Steady frame with zero dirty pixels; skipped `UpdateLayeredWindowIndirect`.
    Unchanged {
        degraded: Option<NeedsGpu>,
    },
    /// Non-degradable `NeedsGpu` mid-session: held the previously presented pixels untouched.
    HeldPreviousFrame {
        reason: NeedsGpu,
        newly_logged: bool,
    },
    /// Non-degradable `NeedsGpu` on frame 1: overlay must report `Availability::Unavailable`.
    FrameOneUnavailable {
        reason: NeedsGpu,
        message: String,
    },
    /// Win32 DIB creation or `UpdateLayeredWindowIndirect` failed.
    SeamFailed {
        error: String,
        initial: bool,
    },
}

/// Paint + layered-present state machine generic over [`LayeredSeam`], tested directly off screen
/// on every platform and instantiated with `RealLayeredSeam` on Windows.
#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
#[doc(hidden)] pub struct CpuPaintEngine<S: LayeredSeam> {
    #[doc(hidden)] pub painter: CpuPainter,
    #[doc(hidden)] pub presenter: LayeredPresenter<S>,
    #[doc(hidden)] pub logged_needs_gpu: u16,
    #[doc(hidden)] pub active_degraded: Option<NeedsGpu>,
}

#[cfg(any(target_os = "windows", test, feature = "test-hooks"))]
impl<S: LayeredSeam> CpuPaintEngine<S> {
    #[doc(hidden)] pub fn new(seam: S, threads: usize) -> Self {
        Self {
            painter: CpuPainter::new(threads),
            presenter: LayeredPresenter::new(seam),
            logged_needs_gpu: 0,
            active_degraded: None,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn presenter(&self) -> &LayeredPresenter<S> {
        &self.presenter
    }

    #[doc(hidden)] pub fn active_degraded(&self) -> Option<NeedsGpu> {
        self.active_degraded
    }

    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn invalidate_full(&mut self) {
        self.presenter.invalidate_full();
    }

    /// Frees the retained DIB buffer and forgets painter tile hashes when the overlay hides.
    #[doc(hidden)] pub fn on_hide(&mut self) {
        self.presenter.release_surface();
        self.painter.forget();
    }

    /// Re-presents the already-painted DIB at `alpha` during `Presence::FadingOut` (or restores
    /// `255` on cancel) without repainting `CpuPainter`.
    #[doc(hidden)] pub fn present_fade(
        &mut self,
        hwnd: isize,
        origin: (i32, i32),
        alpha: u8,
    ) -> Result<bool, String> {
        self.presenter.present_fade(hwnd, origin, alpha)
    }

    fn note_logged_bit(mask: &mut u16, reason: NeedsGpu) -> bool {
        let bit = needs_gpu_bit(reason);
        let first = (*mask & bit) == 0;
        *mask |= bit;
        first
    }

    /// Paints `rt` into the retained premultiplied BGRA surface (`clear = [0.0; 4]`, `lcd = false`)
    /// and presents through `LayeredPresenter`. Never hands over to the GPU on `NeedsGpu`.
    #[allow(clippy::too_many_arguments)]
    #[doc(hidden)] pub fn paint_and_present(
        &mut self,
        name: &str,
        hwnd: isize,
        origin: (i32, i32),
        size: (u32, u32),
        alpha: u8,
        rt: &mut RuntimeCore,
    ) -> CpuPaintOutcome {
        let has_presented = self.presenter.has_presented();
        let initial = !has_presented;
        self.painter.fill_masks(&mut rt.text.atlas);
        let mut scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, [0.0; 4])
            .lcd(false)
            .srgb_blend(rt.srgb_blend())
            .dither(rt.dither())
            .fade_stops(rt.fade_stops())
            .backdrop_filters(rt.backdrop_filters())
            .layer_render_effects(rt.layer_render_effects())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(false)
            .font_smoothing(rt.font_smoothing());
        let spatial_nodes = rt.spatial_nodes();
        if !spatial_nodes.is_empty() { scene = scene.spatial_nodes(spatial_nodes); }
        let paint_step = {
            let (pixels, stride, reallocated) = match self.presenter.ensure_surface(size) {
                Ok(surf) => surf,
                Err(error) => return CpuPaintOutcome::SeamFailed { error, initial },
            };
            if reallocated {
                self.painter.forget();
            }
            let mut target = Target::with_stride(pixels, size.0, size.1, stride);
            let res = match self.painter.paint(&scene, &mut target) {
                Ok(painted) => Ok((painted, None, None)),
                Err(why) => match classify_needs_gpu(why, has_presented) {
                    NeedsGpuAction::DegradedPaint(reason) => {
                        let first = Self::note_logged_bit(&mut self.logged_needs_gpu, reason);
                        if first {
                            let msg = format!(
                                "overlay {name} on CPU renderer degraded GPU-only feature {reason:?}; \
                                 check Cx::renderer_kind() to adapt or use RendererKind::Gpu"
                            );
                            eprintln!("rune: {msg}");
                            rune_core::diagnostic::emit(
                                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                                Some(name),
                                &msg,
                            );
                        }
                        let degraded_scene = scene.degraded(true);
                        match self.painter.paint(&degraded_scene, &mut target) {
                            Ok(painted) => Ok((painted, Some(reason), first.then_some(reason))),
                            Err(why2) => Err(why2),
                        }
                    }
                    NeedsGpuAction::HoldPreviousFrame(reason)
                    | NeedsGpuAction::UnavailableFrameOne(reason) => Err(reason),
                },
            };
            if res.is_ok() {
                self.painter.sync_resident_caches(&mut rt.text.atlas.resident_caches);
                let captures = rt.take_frame_captures();
                if !captures.is_empty() {
                    crate::frame::capture::capture_cpu_buffer(
                        pixels,
                        size,
                        stride,
                        rt.env.scale,
                        captures,
                        &mut |id, r| rt.answer_frame_capture(id, r),
                    );
                }
            }
            res
        };
        let (painted, degraded, newly_logged) = match paint_step {
            Ok(ok) => ok,
            Err(reason) => return self.handle_non_degradable(name, reason),
        };
        self.active_degraded = degraded;
        if rt.has_pending_after_presented() {
            self.presenter.invalidate_full();
        }
        match self.presenter.present_frame(hwnd, origin, size, alpha, &painted.rects) {
            Ok(true) => CpuPaintOutcome::Presented { degraded, newly_logged },
            Ok(false) => CpuPaintOutcome::Unchanged { degraded },
            Err(error) => CpuPaintOutcome::SeamFailed { error, initial },
        }
    }

    fn handle_non_degradable(&mut self, name: &str, reason: NeedsGpu) -> CpuPaintOutcome {
        let first = Self::note_logged_bit(&mut self.logged_needs_gpu, reason);
        if first {
            let msg = format!(
                "overlay {name} on CPU renderer hit non-degradable GPU-only feature {reason:?}; \
                 switch to RendererKind::Gpu or avoid {reason:?} on CPU overlays"
            );
            eprintln!("rune: {msg}");
            rune_core::diagnostic::emit(
                rune_core::diagnostic::DiagnosticSubsystem::Overlay,
                rune_core::diagnostic::DiagnosticSeverity::Degraded,
                rune_core::diagnostic::DiagnosticCode::OverlayFeatureFallback,
                Some(name),
                &msg,
            );
        }
        if self.presenter.has_presented() {
            CpuPaintOutcome::HeldPreviousFrame { reason, newly_logged: first }
        } else {
            CpuPaintOutcome::FrameOneUnavailable {
                reason,
                message: format!(
                    "CPU overlay cannot render frame 1: {reason:?} requires RendererKind::Gpu"
                ),
            }
        }
    }
}
