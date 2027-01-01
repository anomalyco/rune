//! Shared safe CPU rasterization and presentation helper for native OS popup surfaces
//! (`Wayland`, `X11`, `macOS`, `Win32`) when no live shared GPU device is attached (for example,
//! while the parent window stays on `CpuPainter` under `CpuFirst::Auto` / `CpuFirst::Gpu` on a
//! software-only GPU, under `CpuFirst::Only`, or before background GPU handover completes).
//!
//! Reuses Rune's existing [`CpuPainter`] (single-threaded, avoiding a worker pool per popup) and
//! delegates OS buffer ownership to each platform's existing presenter (`platform::cpu_frames` on
//! Linux/macOS and `platform::win32::layered::LayeredPresenter` on Windows).

#![forbid(unsafe_code)]

use crate::popup::PopupFallbackReason;
#[cfg(any(target_os = "linux", target_os = "macos"))]
use crate::popup::PresentOutcome;
use crate::render::cpu_boot::{CpuPainter, Painted, Scene, Target, attach_text};
use crate::runtime::RuntimeCore;

/// Which renderer backs a newly opened native popup surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum PopupSurfaceKind {
    /// Share the parent window's live `wgpu` GPU device and queue.
    Gpu,
    /// Rasterize on the CPU with [`CpuPainter`] and present through the platform's CPU surface.
    Cpu,
}

/// Whether this build and target provide a native CPU popup surface presenter.
#[inline]
#[doc(hidden)] pub const fn has_cpu_renderer() -> bool {
    cfg!(any(
        target_os = "windows",
        target_os = "linux",
        target_os = "macos"
    )) && crate::render::cpu_boot::AVAILABLE
}

/// Pure readiness predicate combining live GPU and CPU popup renderer availability.
#[inline]
#[doc(hidden)] pub const fn has_surface_renderer_with(has_live_gpu: bool, has_cpu: bool) -> bool {
    has_live_gpu || has_cpu
}

/// Pure renderer selection preferring a live shared GPU and falling back to [`CpuPainter`] when
/// no GPU device is currently attached.
#[inline]
#[doc(hidden)] pub const fn select_surface_kind(
    has_live_gpu: bool,
    has_cpu: bool,
) -> Result<PopupSurfaceKind, PopupFallbackReason> {
    if has_live_gpu {
        Ok(PopupSurfaceKind::Gpu)
    } else if has_cpu {
        Ok(PopupSurfaceKind::Cpu)
    } else {
        Err(PopupFallbackReason::NoSurfaceRenderer)
    }
}

/// Non-blocking check that either a live shared GPU or a native CPU popup renderer is available.
#[inline]
#[doc(hidden)] pub fn has_surface_renderer() -> bool {
    has_surface_renderer_with(super::gpu_surface::has_live_gpu(), has_cpu_renderer())
}

/// Selects the renderer for a newly opened native popup surface right now.
#[inline]
#[doc(hidden)] pub fn current_surface_kind() -> Result<PopupSurfaceKind, PopupFallbackReason> {
    select_surface_kind(super::gpu_surface::has_live_gpu(), has_cpu_renderer())
}

/// Retained single-threaded [`CpuPainter`] wrapper for one native popup surface.
#[doc(hidden)] pub struct PopupCpuPainter {
    painter: CpuPainter,
    attached: bool,
    last_size: (u32, u32),
}

impl Default for PopupCpuPainter {
    fn default() -> Self {
        Self::new()
    }
}

impl PopupCpuPainter {
    /// Creates a new single-threaded CPU painter for a popup surface.
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            painter: CpuPainter::new(1),
            attached: false,
            last_size: (0, 0),
        }
    }

    /// Maximum 2D surface side supported by CPU-rendered popups on this platform.
    #[inline]
    #[doc(hidden)] pub fn max_texture_dim() -> u32 {
        crate::window::max_surface_dim(None)
    }

    /// Paints `rt`'s current scene into a strided 32-bpp BGRA8 buffer of `size` physical pixels.
    ///
    /// Retries in degraded mode when `CpuPainter` encounters a degradable `NeedsGpu` modifier so
    /// menus and dialogs still appear on CPU-only hosts.
    #[doc(hidden)] pub fn paint_into(
        &mut self,
        rt: &mut RuntimeCore,
        size: (u32, u32),
        clear_color: [f32; 4],
        pixels: &mut [u8],
        stride: usize,
        kept: bool,
    ) -> Result<Painted, PopupFallbackReason> {
        let max_dim = Self::max_texture_dim();
        if size.0 == 0 || size.1 == 0 || size.0 > max_dim || size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }
        if !self.attached {
            attach_text(&mut rt.text.atlas);
            rt.set_renderer_kind(crate::RendererKind::Cpu);
            self.attached = true;
        }
        if !kept || self.last_size != size {
            self.painter.forget();
        }
        if rt.text.atlas.has_pending_fills() {
            self.painter.fill_masks(&mut rt.text.atlas);
        }
        let mut scene = Scene::new(&rt.instances, &rt.text.atlas, &rt.images, size, clear_color)
            .lcd(!rt.transparent && clear_color[3] >= 1.0 && rt.text.atlas.lcd)
            .srgb_blend(rt.srgb_blend())
            .dither(rt.dither())
            .fade_stops(rt.fade_stops())
            .backdrop_filters(rt.backdrop_filters())
            .layer_render_effects(rt.layer_render_effects())
            .effect_backdrops(rt.effect_backdrops())
            .native_surfaces(!rt.surfaces.is_empty())
            .compositor(false)
            .font_smoothing(rt.font_smoothing());
        let spatial_nodes = rt.spatial_nodes();
        if !spatial_nodes.is_empty() {
            scene = scene.spatial_nodes(spatial_nodes);
        }
        let mut target = Target::with_stride(pixels, size.0, size.1, stride);
        let painted = match self.painter.paint(&scene, &mut target) {
            Ok(painted) => painted,
            Err(why) if why.is_degradable() => {
                let degraded = scene.degraded(true);
                self.painter
                    .paint(&degraded, &mut target)
                    .map_err(|_| PopupFallbackReason::SurfaceCreationFailed)?
            }
            Err(_) => return Err(PopupFallbackReason::SurfaceCreationFailed),
        };
        self.painter
            .sync_resident_caches(&mut rt.text.atlas.resident_caches);
        self.last_size = size;
        Ok(painted)
    }

    /// Conservative dirty rectangles covering both moved scroll regions and repainted tiles.
    #[cfg(target_os = "windows")]
    #[doc(hidden)] pub fn upload_rects<'a>(
        &'a self,
        painted: &'a Painted,
        size: (u32, u32),
        stride: usize,
    ) -> &'a [[u32; 4]] {
        self.painter.upload_plan_for(painted, size, stride).present_rects
    }

    /// Acquires a canvas from `frames`, paints `rt`, runs `before_present`, and commits the
    /// resulting damage to the display.
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[doc(hidden)] pub fn present_frames(
        &mut self,
        frames: &mut crate::platform::cpu_frames::Frames,
        size: (u32, u32),
        clear_color: [f32; 4],
        rt: &mut RuntimeCore,
        force_full: bool,
        before_present: &mut dyn FnMut(),
    ) -> Result<PresentOutcome, PopupFallbackReason> {
        let max_dim = Self::max_texture_dim();
        if size.0 == 0 || size.1 == 0 || size.0 > max_dim || size.1 > max_dim {
            return Err(PopupFallbackReason::InvalidPlacement);
        }
        let Some(canvas) = frames.begin(size) else {
            return Ok(PresentOutcome::Deferred);
        };
        let kept = canvas.kept;
        let stride = canvas.stride;
        let painted = self.paint_into(rt, size, clear_color, canvas.bytes, stride, kept)?;
        let plan = self.painter.upload_plan_for(&painted, size, stride);
        let put = crate::platform::cpu_frames::Put::from_plan(plan, force_full || !kept);
        let empty = put.is_empty();
        before_present();
        let sent = frames.present(put);
        if empty || sent {
            Ok(PresentOutcome::Presented)
        } else {
            Err(PopupFallbackReason::SurfaceCreationFailed)
        }
    }
}
