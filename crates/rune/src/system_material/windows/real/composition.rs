//! WinRT composition target, pooled visuals, and acrylic brushes for one material host.

use rune_core::fx::FxHashMap;

use windows::Foundation::Numerics::Plane;
use windows::UI::Color as WinColor;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionColorBrush, CompositionEffectBrush,
    CompositionGeometricClip, CompositionRoundedRectangleGeometry, Compositor, ContainerVisual,
    RectangleClip, SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::WinRT::Composition::ICompositorDesktopInterop;
use windows::core::Interface;

use super::super::acrylic::{self, AcrylicBrushKey, AcrylicRecipe, BrushChoice};
use super::super::probe::{AcrylicBrushCache, HostAvailability};
use super::super::{ClipKind, TintMode, VisualSpec, WindowsMaterialSeam};
use super::{ensure_dispatcher_queue, probe_host, set_dwm_host_backdrop};
use crate::platform::win32::dcomp_handover::Handover;

/// Constructs a zeroed `Vector2` without adding a direct `windows-numerics` crate dependency.
#[inline]
fn vec2_zero<T: Default>(_: fn(&SpriteVisual) -> windows::core::Result<T>) -> T {
    T::default()
}

/// Labels a failed WinRT call for the `String` errors of this module.
fn err_at<E: std::fmt::Display>(call: &'static str) -> impl FnOnce(E) -> String {
    move |e| failed(call, &e)
}

#[cold]
#[inline(never)]
fn failed(call: &str, e: &dyn std::fmt::Display) -> String {
    format!("{call}: {e}")
}

enum RealClip {
    None,
    Rect(RectangleClip),
    Geo(CompositionGeometricClip, CompositionRoundedRectangleGeometry),
}

impl RealClip {
    fn close(self) {
        match self {
            Self::None => {}
            Self::Rect(rc) => {
                // Best-effort COM close during teardown or clip replacement.
                rc.Close().ok();
            }
            Self::Geo(gc, geo) => {
                // Best-effort COM close during teardown or clip replacement.
                gc.Close().ok();
                geo.Close().ok();
            }
        }
    }
}

struct RealTint {
    visual: SpriteVisual,
    brush: CompositionColorBrush,
    color: [u8; 4],
}

struct RealSlot {
    visual: SpriteVisual,
    clip: RealClip,
    tint: Option<RealTint>,
    /// Last applied [`BrushChoice`] so springing frames skip `SetBrush`.
    applied_brush: Option<BrushChoice>,
}

pub(super) struct TargetState {
    compositor: Compositor,
    target: DesktopWindowTarget,
    root: ContainerVisual,
    brush: CompositionBackdropBrush,
    /// Bounded LRU cache of lazily created Acrylic effect brushes keyed by [`AcrylicBrushKey`];
    /// closes cached brushes and latches flat-tint fallback on failure.
    acrylic_cache: AcrylicBrushCache<CompositionEffectBrush>,
    visuals: FxHashMap<usize, RealSlot>,
}

impl TargetState {
    pub(super) fn close(mut self) {
        // Best-effort teardown of WinRT composition objects (may already be closed on device loss).
        for slot in self.visuals.into_values() {
            slot.clip.close();
            if let Some(tint) = slot.tint {
                tint.visual.Close().ok();
                tint.brush.Close().ok();
            }
            slot.visual.Close().ok();
        }
        self.acrylic_cache.clear_with(|brush| {
            brush.Close().ok();
        });
        self.target.SetRoot(None).ok();
        self.target.Close().ok();
        self.root.Close().ok();
        self.brush.Close().ok();
        self.compositor.Close().ok();
    }

    fn ensure_acrylic_brush(&mut self, key: AcrylicBrushKey) -> Option<&CompositionEffectBrush> {
        let compositor = &self.compositor;
        let backdrop = &self.brush;
        let visuals = &mut self.visuals;
        let mut detached = false;
        match self.acrylic_cache.get_or_create(
            key,
            |k| acrylic::winrt_graph::create_acrylic_brush(compositor, backdrop, AcrylicRecipe::from_key(k)),
            |brush| {
                if !detached {
                    for slot in visuals.values_mut() {
                        if matches!(slot.applied_brush, Some(BrushChoice::Acrylic { .. })) {
                            slot.visual.SetBrush(backdrop).ok();
                            slot.applied_brush = None;
                        }
                    }
                    detached = true;
                }
                brush.Close().ok();
            },
        ) {
            Ok(brush) => brush,
            Err(err) => {
                let msg = format!("Windows Acrylic effect factory unavailable; falling back to flat tint: {err}");
                eprintln!("rune: {msg}");
                rune_core::diagnostic::emit(
                    rune_core::diagnostic::DiagnosticSubsystem::Surface,
                    rune_core::diagnostic::DiagnosticSeverity::Degraded,
                    rune_core::diagnostic::DiagnosticCode::SurfaceMaterialFallback,
                    None,
                    &msg,
                );
                None
            }
        }
    }

    fn evict_unused_acrylic_brushes(&mut self) {
        let visuals = &self.visuals;
        self.acrylic_cache.evict_unused(
            |k| visuals.values().any(|s| s.applied_brush == Some(BrushChoice::Acrylic { key: *k })),
            |brush| {
                brush.Close().ok();
            },
        );
    }
}

pub(super) struct RealSeam<'a> {
    pub(super) target: &'a mut Option<TargetState>,
    pub(super) handover: Option<&'a mut Handover>,
}

impl WindowsMaterialSeam for RealSeam<'_> {
    fn probe_host(&mut self) -> HostAvailability {
        probe_host()
    }

    fn set_handover_topmost(&mut self, hwnd: isize, topmost: bool) -> Result<(), String> {
        match self.handover.as_deref_mut() {
            Some(handover) => handover.set_topmost(hwnd, topmost),
            None => Err("no live DirectComposition Handover".into()),
        }
    }

    fn set_host_backdrop_brush(&mut self, hwnd: isize, enabled: bool) -> Result<(), String> {
        set_dwm_host_backdrop(hwnd, enabled)
    }

    fn create_target(&mut self, hwnd: isize) -> Result<(), String> {
        ensure_dispatcher_queue()?;
        let compositor = Compositor::new().map_err(err_at("Compositor::new"))?;
        let interop: ICompositorDesktopInterop = match compositor.cast() {
            Ok(i) => i,
            Err(e) => {
                compositor.Close().ok();
                return Err(format!("cast ICompositorDesktopInterop: {e}"));
            }
        };
        // SAFETY: `hwnd` is a live window of this process whose non-topmost composition target
        // slot was freed by moving `Handover` to `topmost = true`.
        let target = match unsafe { interop.CreateDesktopWindowTarget(HWND(hwnd as *mut _), false) }
        {
            Ok(t) => t,
            Err(e) => {
                compositor.Close().ok();
                return Err(format!("CreateDesktopWindowTarget: {e}"));
            }
        };
        let root = match compositor.CreateContainerVisual() {
            Ok(r) => r,
            Err(e) => {
                target.Close().ok();
                compositor.Close().ok();
                return Err(format!("CreateContainerVisual: {e}"));
            }
        };
        if let Err(e) = target.SetRoot(&root) {
            root.Close().ok();
            target.Close().ok();
            compositor.Close().ok();
            return Err(format!("DesktopWindowTarget::SetRoot: {e}"));
        }
        let brush = match compositor.CreateHostBackdropBrush() {
            Ok(b) => b,
            Err(e) => {
                target.SetRoot(None).ok();
                root.Close().ok();
                target.Close().ok();
                compositor.Close().ok();
                return Err(format!("CreateHostBackdropBrush: {e}"));
            }
        };
        *self.target = Some(TargetState {
            compositor,
            target,
            root,
            brush,
            acrylic_cache: AcrylicBrushCache::new(),
            visuals: FxHashMap::default(),
        });
        Ok(())
    }

    fn destroy_target(&mut self) {
        if let Some(ts) = self.target.take() {
            ts.close();
        }
    }

    fn create_visual(&mut self, slot_id: usize) -> Result<(), String> {
        let Some(ts) = self.target.as_mut() else {
            return Err("no active DesktopWindowTarget".into());
        };
        let visual = ts
            .compositor
            .CreateSpriteVisual()
            .map_err(err_at("CreateSpriteVisual"))?;
        visual.SetBrush(&ts.brush).map_err(err_at("SetBrush"))?;
        visual.SetIsVisible(false).map_err(err_at("SetIsVisible"))?;
        visual.SetOpacity(0.0).map_err(err_at("SetOpacity"))?;
        ts.root
            .Children()
            .map_err(err_at("root.Children"))?
            .InsertAtTop(&visual)
            .map_err(err_at("InsertAtTop"))?;
        ts.visuals.insert(
            slot_id,
            RealSlot { visual, clip: RealClip::None, tint: None, applied_brush: None },
        );
        Ok(())
    }

    fn update_visual(&mut self, slot_id: usize, spec: VisualSpec) -> Result<(), String> {
        let Some(ts) = self.target.as_mut() else {
            return Err("no active DesktopWindowTarget".into());
        };
        // Resolve Acrylic brush before mutably borrowing `slot`.
        let recipe_key = AcrylicRecipe::resolve(spec.material, spec.dark, spec.params).cache_key();
        let acrylic_brush = if spec.tint_mode == TintMode::Acrylic {
            ts.ensure_acrylic_brush(recipe_key).cloned()
        } else {
            None
        };
        let choice = acrylic::resolve_brush_choice(
            spec.tint_mode,
            spec.material,
            spec.params,
            spec.dark,
            acrylic_brush.is_some(),
        );
        let flat_tint = match choice {
            BrushChoice::FlatTint { argb } => Some(argb),
            BrushChoice::Acrylic { .. } | BrushChoice::RawHostBackdrop => None,
        };
        let Some(slot) = ts.visuals.get_mut(&slot_id) else {
            return Err(format!("missing material slot {slot_id}"));
        };
        if slot.applied_brush != Some(choice) {
            if let Some(effect_brush) = acrylic_brush.as_ref() {
                slot.visual.SetBrush(effect_brush).map_err(err_at("SetBrush(Acrylic)"))?;
            } else {
                slot.visual.SetBrush(&ts.brush).map_err(err_at("SetBrush(HostBackdrop)"))?;
            }
            slot.applied_brush = Some(choice);
        }
        let mut offset = Plane::default().Normal;
        offset.X = spec.offset[0];
        offset.Y = spec.offset[1];
        offset.Z = 0.0;
        slot.visual.SetOffset(offset).map_err(err_at("SetOffset"))?;

        let mut size = vec2_zero(SpriteVisual::Size);
        size.X = spec.size[0];
        size.Y = spec.size[1];
        slot.visual.SetSize(size).map_err(err_at("SetSize"))?;
        slot.visual.SetOpacity(spec.opacity).map_err(err_at("SetOpacity"))?;

        if spec.radius <= 0.0 {
            if !matches!(slot.clip, RealClip::None) {
                slot.visual.SetClip(None).map_err(err_at("SetClip(None)"))?;
                std::mem::replace(&mut slot.clip, RealClip::None).close();
            }
        } else {
            let mut radius = vec2_zero(SpriteVisual::Size);
            radius.X = spec.radius;
            radius.Y = spec.radius;
            match spec.clip {
                ClipKind::Rectangle => match &slot.clip {
                    RealClip::Rect(rc) => {
                        rc.SetLeft(0.0).map_err(err_at("RectangleClip::SetLeft"))?;
                        rc.SetTop(0.0).map_err(err_at("RectangleClip::SetTop"))?;
                        rc.SetRight(spec.size[0]).map_err(err_at("RectangleClip::SetRight"))?;
                        rc.SetBottom(spec.size[1]).map_err(err_at("RectangleClip::SetBottom"))?;
                        rc.SetTopLeftRadius(radius).map_err(err_at("SetTopLeftRadius"))?;
                        rc.SetTopRightRadius(radius).map_err(err_at("SetTopRightRadius"))?;
                        rc.SetBottomRightRadius(radius).map_err(err_at("SetBottomRightRadius"))?;
                        rc.SetBottomLeftRadius(radius).map_err(err_at("SetBottomLeftRadius"))?;
                    }
                    _ => {
                        let rc = ts
                            .compositor
                            .CreateRectangleClipWithSidesAndRadius(
                                0.0, 0.0, spec.size[0], spec.size[1],
                                radius, radius, radius, radius,
                            )
                            .map_err(err_at("CreateRectangleClipWithSidesAndRadius"))?;
                        slot.visual.SetClip(&rc).map_err(err_at("SetClip(RectangleClip)"))?;
                        slot.clip = RealClip::Rect(rc);
                    }
                },
                ClipKind::Geometric => {
                    let origin = vec2_zero(SpriteVisual::Size);
                    match &slot.clip {
                        RealClip::Geo(_, geo) => {
                            geo.SetOffset(origin).map_err(err_at("Geometry::SetOffset"))?;
                            geo.SetSize(size).map_err(err_at("Geometry::SetSize"))?;
                            geo.SetCornerRadius(radius).map_err(err_at("Geometry::SetCornerRadius"))?;
                        }
                        _ => {
                            let geo = ts
                                .compositor
                                .CreateRoundedRectangleGeometry()
                                .map_err(err_at("CreateRoundedRectangleGeometry"))?;
                            geo.SetOffset(origin).map_err(err_at("Geometry::SetOffset"))?;
                            geo.SetSize(size).map_err(err_at("Geometry::SetSize"))?;
                            geo.SetCornerRadius(radius).map_err(err_at("Geometry::SetCornerRadius"))?;
                            let gc = ts
                                .compositor
                                .CreateGeometricClipWithGeometry(&geo)
                                .map_err(err_at("CreateGeometricClipWithGeometry"))?;
                            slot.visual.SetClip(&gc).map_err(err_at("SetClip(GeometricClip)"))?;
                            slot.clip = RealClip::Geo(gc, geo);
                        }
                    }
                }
            }
        }

        // Flat-tint child visual when `TintMode::Flat` is requested or Acrylic factory fell back.
        match flat_tint {
            Some(argb) => {
                let win_color = WinColor { A: argb[0], R: argb[1], G: argb[2], B: argb[3] };
                if let Some(tint) = slot.tint.as_mut() {
                    if tint.color != argb {
                        tint.brush.SetColor(win_color).map_err(err_at("tint SetColor"))?;
                        tint.color = argb;
                    }
                } else {
                    let tint_vis = ts
                        .compositor
                        .CreateSpriteVisual()
                        .map_err(err_at("tint CreateSpriteVisual"))?;
                    let brush = ts
                        .compositor
                        .CreateColorBrushWithColor(win_color)
                        .map_err(err_at("tint CreateColorBrushWithColor"))?;
                    tint_vis.SetBrush(&brush).map_err(err_at("tint SetBrush"))?;
                    let mut rel = vec2_zero(SpriteVisual::Size);
                    rel.X = 1.0;
                    rel.Y = 1.0;
                    tint_vis
                        .SetRelativeSizeAdjustment(rel)
                        .map_err(err_at("tint SetRelativeSizeAdjustment"))?;
                    slot.visual
                        .Children()
                        .map_err(err_at("slot.Children"))?
                        .InsertAtTop(&tint_vis)
                        .map_err(err_at("tint InsertAtTop"))?;
                    slot.tint = Some(RealTint { visual: tint_vis, brush, color: argb });
                }
            }
            None => {
                if let Some(tint) = slot.tint.take() {
                    // Best-effort removal and close of the optional diagnostic tint child visual.
                    slot.visual.Children().and_then(|c| c.Remove(&tint.visual)).ok();
                    tint.visual.Close().ok();
                    tint.brush.Close().ok();
                }
            }
        }

        slot.visual.SetIsVisible(true).map_err(err_at("SetIsVisible(true)"))?;
        ts.evict_unused_acrylic_brushes();
        Ok(())
    }

    fn hide_visual(&mut self, slot_id: usize) -> Result<(), String> {
        let Some(ts) = self.target.as_mut() else {
            return Ok(());
        };
        if let Some(slot) = ts.visuals.get(&slot_id) {
            slot.visual.SetIsVisible(false).map_err(err_at("SetIsVisible(false)"))?;
            slot.visual.SetOpacity(0.0).map_err(err_at("SetOpacity(0)"))?;
        }
        Ok(())
    }

    fn remove_visual(&mut self, slot_id: usize) {
        let Some(ts) = self.target.as_mut() else {
            return;
        };
        if let Some(slot) = ts.visuals.remove(&slot_id) {
            // Best-effort removal and close of a pruned spare pooled visual.
            ts.root.Children().and_then(|c| c.Remove(&slot.visual)).ok();
            slot.clip.close();
            if let Some(tint) = slot.tint {
                tint.visual.Close().ok();
                tint.brush.Close().ok();
            }
            slot.visual.Close().ok();
        }
    }

    fn commit(&mut self) -> Result<(), String> {
        let Some(ts) = self.target.as_ref() else {
            return Ok(());
        };
        // Fire-and-forget commit trigger; DWM processes the batch without blocking the UI thread.
        let action = ts
            .compositor
            .RequestCommitAsync()
            .map_err(err_at("RequestCommitAsync"))?;
        drop(action);
        Ok(())
    }
}
