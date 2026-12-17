//! WinRT composition target, pooled visuals, and acrylic brushes for one material host.

#![allow(clippy::undocumented_unsafe_blocks)]

use std::ptr;

use rune_core::com::{ComInterface, ComPtr, ComResult};
use rune_core::fx::FxHashMap;
use rune_win32::Win32::Foundation::HWND;

use super::super::acrylic::{self, AcrylicBrushKey, AcrylicRecipe, BrushChoice};
use super::super::probe::{AcrylicBrushCache, HostAvailability};
use super::super::{ClipKind, TintMode, VisualSpec, WindowsMaterialSeam};
use super::{ensure_dispatcher_queue, probe_host, set_dwm_host_backdrop};
use crate::platform::win32::dcomp_handover::Handover;
use crate::platform::win32::win_com::composition::{
    ICompositionBackdropBrush, ICompositionBrush, ICompositionClip, ICompositionColorBrush,
    ICompositionEffectBrush, ICompositionGeometricClip, ICompositionGeometry,
    ICompositionRoundedRectangleGeometry, ICompositionTarget, ICompositor, ICompositor5,
    ICompositor6, ICompositor7, ICompositorDesktopInterop, IContainerVisual, IDesktopWindowTarget,
    IRectangleClip, ISpriteVisual, IVisual, IVisual2, IVisualCollection, Vector2, Vector3,
    close_closable, create_host_backdrop_brush, new_compositor, request_commit_async,
};
use crate::platform::win32::win_com::{WinColor, take_out_ptr};

/// Labels a failed WinRT call for the `String` errors of this module.
fn err_at<E: std::fmt::Display>(call: &'static str) -> impl FnOnce(E) -> String {
    move |e| failed(call, &e)
}

#[cold]
#[inline(never)]
fn failed(call: &str, e: &dyn std::fmt::Display) -> String {
    format!("{call}: {e}")
}

fn close_ok<I: ComInterface>(obj: &ComPtr<I>) {
    close_closable(obj).ok();
}

fn set_target_root(target: &ComPtr<IDesktopWindowTarget>, root: Option<&ComPtr<IContainerVisual>>) -> ComResult<()> {
    let ct: ComPtr<ICompositionTarget> = target.cast()?;
    let vis = root.map(|r| r.cast::<IVisual>()).transpose()?;
    let raw = vis.as_ref().map_or(ptr::null_mut(), ComPtr::as_raw);
    unsafe { (ct.vtbl().SetRoot)(ct.as_raw(), raw) }.ok()
}

fn set_sprite_brush<B: ComInterface>(visual: &ComPtr<ISpriteVisual>, brush: &ComPtr<B>) -> ComResult<()> {
    let base: ComPtr<ICompositionBrush> = brush.cast()?;
    unsafe { (visual.vtbl().SetBrush)(visual.as_raw(), base.as_raw()) }.ok()
}

fn container_children<C: ComInterface>(container: &ComPtr<C>) -> ComResult<ComPtr<IVisualCollection>> {
    let cv: ComPtr<IContainerVisual> = container.cast()?;
    let mut out = ptr::null_mut();
    unsafe { take_out_ptr((cv.vtbl().Children)(cv.as_raw(), &mut out), out) }
}

fn children_insert_top<V: ComInterface>(children: &ComPtr<IVisualCollection>, visual: &ComPtr<V>) -> ComResult<()> {
    let v: ComPtr<IVisual> = visual.cast()?;
    unsafe { (children.vtbl().InsertAtTop)(children.as_raw(), v.as_raw()) }.ok()
}

fn children_remove<V: ComInterface>(children: &ComPtr<IVisualCollection>, visual: &ComPtr<V>) -> ComResult<()> {
    let v: ComPtr<IVisual> = visual.cast()?;
    unsafe { (children.vtbl().Remove)(children.as_raw(), v.as_raw()) }.ok()
}

fn set_visual_visible(visual: &ComPtr<ISpriteVisual>, visible: bool) -> ComResult<()> {
    let v: ComPtr<IVisual> = visual.cast()?;
    unsafe { (v.vtbl().SetIsVisible)(v.as_raw(), u8::from(visible)) }.ok()
}

fn set_visual_opacity(visual: &ComPtr<ISpriteVisual>, opacity: f32) -> ComResult<()> {
    let v: ComPtr<IVisual> = visual.cast()?;
    unsafe { (v.vtbl().SetOpacity)(v.as_raw(), opacity) }.ok()
}

fn set_visual_clip<C: ComInterface>(visual: &ComPtr<IVisual>, clip: Option<&ComPtr<C>>) -> ComResult<()> {
    let c = clip.map(|cl| cl.cast::<ICompositionClip>()).transpose()?;
    let raw = c.as_ref().map_or(ptr::null_mut(), ComPtr::as_raw);
    unsafe { (visual.vtbl().SetClip)(visual.as_raw(), raw) }.ok()
}

fn create_sprite(compositor: &ComPtr<ICompositor>) -> ComResult<ComPtr<ISpriteVisual>> {
    let mut out = ptr::null_mut();
    unsafe { take_out_ptr((compositor.vtbl().CreateSpriteVisual)(compositor.as_raw(), &mut out), out) }
}

fn create_color_brush(compositor: &ComPtr<ICompositor>, color: WinColor) -> ComResult<ComPtr<ICompositionColorBrush>> {
    let mut out = ptr::null_mut();
    unsafe {
        take_out_ptr(
            (compositor.vtbl().CreateColorBrushWithColor)(compositor.as_raw(), color, &mut out),
            out,
        )
    }
}

enum RealClip {
    None,
    Rect(ComPtr<IRectangleClip>),
    Geo(ComPtr<ICompositionGeometricClip>, ComPtr<ICompositionRoundedRectangleGeometry>),
}

impl RealClip {
    fn close(self) {
        match self {
            Self::None => {}
            Self::Rect(rc) => close_ok(&rc),
            Self::Geo(gc, geo) => {
                close_ok(&gc);
                close_ok(&geo);
            }
        }
    }
}

struct RealTint {
    visual: ComPtr<ISpriteVisual>,
    brush: ComPtr<ICompositionColorBrush>,
    color: [u8; 4],
}

struct RealSlot {
    visual: ComPtr<ISpriteVisual>,
    clip: RealClip,
    tint: Option<RealTint>,
    /// Last applied [`BrushChoice`] so springing frames skip `SetBrush`.
    applied_brush: Option<BrushChoice>,
}

#[doc(hidden)] pub struct TargetState {
    compositor: ComPtr<ICompositor>,
    target: ComPtr<IDesktopWindowTarget>,
    root: ComPtr<IContainerVisual>,
    brush: ComPtr<ICompositionBackdropBrush>,
    acrylic_cache: AcrylicBrushCache<ComPtr<ICompositionEffectBrush>>,
    visuals: FxHashMap<usize, RealSlot>,
}

impl TargetState {
    #[doc(hidden)] pub fn close(mut self) {
        for slot in self.visuals.into_values() {
            slot.clip.close();
            if let Some(tint) = slot.tint {
                close_ok(&tint.visual);
                close_ok(&tint.brush);
            }
            close_ok(&slot.visual);
        }
        self.acrylic_cache.clear_with(|brush| close_ok(&brush));
        set_target_root(&self.target, None).ok();
        close_ok(&self.target);
        close_ok(&self.root);
        close_ok(&self.brush);
        close_ok(&self.compositor);
    }

    fn ensure_acrylic_brush(&mut self, key: AcrylicBrushKey) -> Option<&ComPtr<ICompositionEffectBrush>> {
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
                            set_sprite_brush(&slot.visual, backdrop).ok();
                            slot.applied_brush = None;
                        }
                    }
                    detached = true;
                }
                close_ok(&brush);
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
            |brush| close_ok(&brush),
        );
    }
}

#[doc(hidden)] pub struct RealSeam<'a> {
    #[doc(hidden)] pub target: &'a mut Option<TargetState>,
    #[doc(hidden)] pub handover: Option<&'a mut Handover>,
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
        let compositor = new_compositor().map_err(err_at("Compositor::new"))?;
        let interop: ComPtr<ICompositorDesktopInterop> = match compositor.cast() {
            Ok(i) => i,
            Err(e) => {
                close_ok(&compositor);
                return Err(format!("cast ICompositorDesktopInterop: {e}"));
            }
        };
        let mut target_raw = ptr::null_mut();
        // SAFETY: `hwnd` is a live window of this process whose non-topmost composition target
        // slot was freed by moving `Handover` to `topmost = true`.
        let target: ComPtr<IDesktopWindowTarget> = match unsafe {
            take_out_ptr(
                (interop.vtbl().CreateDesktopWindowTarget)(interop.as_raw(), hwnd as HWND, 0, &mut target_raw),
                target_raw,
            )
        } {
            Ok(t) => t,
            Err(e) => {
                close_ok(&compositor);
                return Err(format!("CreateDesktopWindowTarget: {e}"));
            }
        };
        let mut root_raw = ptr::null_mut();
        let root: ComPtr<IContainerVisual> = match unsafe {
            take_out_ptr((compositor.vtbl().CreateContainerVisual)(compositor.as_raw(), &mut root_raw), root_raw)
        } {
            Ok(r) => r,
            Err(e) => {
                close_ok(&target);
                close_ok(&compositor);
                return Err(format!("CreateContainerVisual: {e}"));
            }
        };
        if let Err(e) = set_target_root(&target, Some(&root)) {
            close_ok(&root);
            close_ok(&target);
            close_ok(&compositor);
            return Err(format!("DesktopWindowTarget::SetRoot: {e}"));
        }
        let brush = match create_host_backdrop_brush(&compositor) {
            Ok(b) => b,
            Err(e) => {
                set_target_root(&target, None).ok();
                close_ok(&root);
                close_ok(&target);
                close_ok(&compositor);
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
        let visual = create_sprite(&ts.compositor).map_err(err_at("CreateSpriteVisual"))?;
        set_sprite_brush(&visual, &ts.brush).map_err(err_at("SetBrush"))?;
        set_visual_visible(&visual, false).map_err(err_at("SetIsVisible"))?;
        set_visual_opacity(&visual, 0.0).map_err(err_at("SetOpacity"))?;
        let children = container_children(&ts.root).map_err(err_at("root.Children"))?;
        children_insert_top(&children, &visual).map_err(err_at("InsertAtTop"))?;
        ts.visuals.insert(slot_id, RealSlot { visual, clip: RealClip::None, tint: None, applied_brush: None });
        Ok(())
    }

    fn update_visual(&mut self, slot_id: usize, spec: VisualSpec) -> Result<(), String> {
        let Some(ts) = self.target.as_mut() else {
            return Err("no active DesktopWindowTarget".into());
        };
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
                set_sprite_brush(&slot.visual, effect_brush).map_err(err_at("SetBrush(Acrylic)"))?;
            } else {
                set_sprite_brush(&slot.visual, &ts.brush).map_err(err_at("SetBrush(HostBackdrop)"))?;
            }
            slot.applied_brush = Some(choice);
        }
        let vis: ComPtr<IVisual> = slot.visual.cast().map_err(err_at("cast IVisual"))?;
        let offset = Vector3 { x: spec.offset[0], y: spec.offset[1], z: 0.0 };
        let size = Vector2 { x: spec.size[0], y: spec.size[1] };
        unsafe {
            (vis.vtbl().SetOffset)(vis.as_raw(), offset).ok().map_err(err_at("SetOffset"))?;
            (vis.vtbl().SetSize)(vis.as_raw(), size).ok().map_err(err_at("SetSize"))?;
            (vis.vtbl().SetOpacity)(vis.as_raw(), spec.opacity).ok().map_err(err_at("SetOpacity"))?;
        }

        if spec.radius <= 0.0 {
            if !matches!(slot.clip, RealClip::None) {
                set_visual_clip::<ICompositionClip>(&vis, None).map_err(err_at("SetClip(None)"))?;
                std::mem::replace(&mut slot.clip, RealClip::None).close();
            }
        } else {
            let radius = Vector2 { x: spec.radius, y: spec.radius };
            match spec.clip {
                ClipKind::Rectangle => match &slot.clip {
                    RealClip::Rect(rc) => unsafe {
                        (rc.vtbl().SetLeft)(rc.as_raw(), 0.0).ok().map_err(err_at("RectangleClip::SetLeft"))?;
                        (rc.vtbl().SetTop)(rc.as_raw(), 0.0).ok().map_err(err_at("RectangleClip::SetTop"))?;
                        (rc.vtbl().SetRight)(rc.as_raw(), spec.size[0]).ok().map_err(err_at("RectangleClip::SetRight"))?;
                        (rc.vtbl().SetBottom)(rc.as_raw(), spec.size[1]).ok().map_err(err_at("RectangleClip::SetBottom"))?;
                        (rc.vtbl().SetTopLeftRadius)(rc.as_raw(), radius).ok().map_err(err_at("SetTopLeftRadius"))?;
                        (rc.vtbl().SetTopRightRadius)(rc.as_raw(), radius).ok().map_err(err_at("SetTopRightRadius"))?;
                        (rc.vtbl().SetBottomRightRadius)(rc.as_raw(), radius).ok().map_err(err_at("SetBottomRightRadius"))?;
                        (rc.vtbl().SetBottomLeftRadius)(rc.as_raw(), radius).ok().map_err(err_at("SetBottomLeftRadius"))?;
                    },
                    _ => {
                        let c7: ComPtr<ICompositor7> = ts.compositor.cast().map_err(err_at("cast ICompositor7"))?;
                        let mut rc_raw = ptr::null_mut();
                        let rc: ComPtr<IRectangleClip> = unsafe {
                            take_out_ptr(
                                (c7.vtbl().CreateRectangleClipWithSidesAndRadius)(
                                    c7.as_raw(), 0.0, 0.0, spec.size[0], spec.size[1],
                                    radius, radius, radius, radius, &mut rc_raw,
                                ),
                                rc_raw,
                            )
                        }
                        .map_err(err_at("CreateRectangleClipWithSidesAndRadius"))?;
                        set_visual_clip(&vis, Some(&rc)).map_err(err_at("SetClip(RectangleClip)"))?;
                        std::mem::replace(&mut slot.clip, RealClip::Rect(rc)).close();
                    }
                },
                ClipKind::Geometric => {
                    let origin = Vector2 { x: 0.0, y: 0.0 };
                    match &slot.clip {
                        RealClip::Geo(_, geo) => unsafe {
                            (geo.vtbl().SetOffset)(geo.as_raw(), origin).ok().map_err(err_at("Geometry::SetOffset"))?;
                            (geo.vtbl().SetSize)(geo.as_raw(), size).ok().map_err(err_at("Geometry::SetSize"))?;
                            (geo.vtbl().SetCornerRadius)(geo.as_raw(), radius).ok().map_err(err_at("Geometry::SetCornerRadius"))?;
                        },
                        _ => {
                            let c5: ComPtr<ICompositor5> = ts.compositor.cast().map_err(err_at("cast ICompositor5"))?;
                            let mut geo_raw = ptr::null_mut();
                            let geo: ComPtr<ICompositionRoundedRectangleGeometry> = unsafe {
                                take_out_ptr((c5.vtbl().CreateRoundedRectangleGeometry)(c5.as_raw(), &mut geo_raw), geo_raw)
                            }
                            .map_err(err_at("CreateRoundedRectangleGeometry"))?;
                            unsafe {
                                (geo.vtbl().SetOffset)(geo.as_raw(), origin).ok().map_err(err_at("Geometry::SetOffset"))?;
                                (geo.vtbl().SetSize)(geo.as_raw(), size).ok().map_err(err_at("Geometry::SetSize"))?;
                                (geo.vtbl().SetCornerRadius)(geo.as_raw(), radius).ok().map_err(err_at("Geometry::SetCornerRadius"))?;
                            }
                            let c6: ComPtr<ICompositor6> = ts.compositor.cast().map_err(err_at("cast ICompositor6"))?;
                            let base_geo: ComPtr<ICompositionGeometry> = geo.cast().map_err(err_at("cast ICompositionGeometry"))?;
                            let mut gc_raw = ptr::null_mut();
                            let gc: ComPtr<ICompositionGeometricClip> = unsafe {
                                take_out_ptr((c6.vtbl().CreateGeometricClipWithGeometry)(c6.as_raw(), base_geo.as_raw(), &mut gc_raw), gc_raw)
                            }
                            .map_err(err_at("CreateGeometricClipWithGeometry"))?;
                            set_visual_clip(&vis, Some(&gc)).map_err(err_at("SetClip(GeometricClip)"))?;
                            std::mem::replace(&mut slot.clip, RealClip::Geo(gc, geo)).close();
                        }
                    }
                }
            }
        }

        match flat_tint {
            Some(argb) => {
                let win_color = WinColor { a: argb[0], r: argb[1], g: argb[2], b: argb[3] };
                if let Some(tint) = slot.tint.as_mut() {
                    if tint.color != argb {
                        unsafe { (tint.brush.vtbl().SetColor)(tint.brush.as_raw(), win_color) }
                            .ok()
                            .map_err(err_at("tint SetColor"))?;
                        tint.color = argb;
                    }
                } else {
                    let tint_vis = create_sprite(&ts.compositor).map_err(err_at("tint CreateSpriteVisual"))?;
                    let brush = create_color_brush(&ts.compositor, win_color).map_err(err_at("tint CreateColorBrushWithColor"))?;
                    set_sprite_brush(&tint_vis, &brush).map_err(err_at("tint SetBrush"))?;
                    let tv2: ComPtr<IVisual2> = tint_vis.cast().map_err(err_at("cast IVisual2"))?;
                    let rel = Vector2 { x: 1.0, y: 1.0 };
                    unsafe { (tv2.vtbl().SetRelativeSizeAdjustment)(tv2.as_raw(), rel) }
                        .ok()
                        .map_err(err_at("tint SetRelativeSizeAdjustment"))?;
                    let children = container_children(&slot.visual).map_err(err_at("slot.Children"))?;
                    children_insert_top(&children, &tint_vis).map_err(err_at("tint InsertAtTop"))?;
                    slot.tint = Some(RealTint { visual: tint_vis, brush, color: argb });
                }
            }
            None => {
                if let Some(tint) = slot.tint.take() {
                    if let Ok(children) = container_children(&slot.visual) {
                        children_remove(&children, &tint.visual).ok();
                    }
                    close_ok(&tint.visual);
                    close_ok(&tint.brush);
                }
            }
        }

        unsafe { (vis.vtbl().SetIsVisible)(vis.as_raw(), 1) }.ok().map_err(err_at("SetIsVisible(true)"))?;
        ts.evict_unused_acrylic_brushes();
        Ok(())
    }

    fn hide_visual(&mut self, slot_id: usize) -> Result<(), String> {
        let Some(ts) = self.target.as_mut() else { return Ok(()) };
        if let Some(slot) = ts.visuals.get(&slot_id) {
            set_visual_visible(&slot.visual, false).map_err(err_at("SetIsVisible(false)"))?;
            set_visual_opacity(&slot.visual, 0.0).map_err(err_at("SetOpacity(0)"))?;
        }
        Ok(())
    }

    fn remove_visual(&mut self, slot_id: usize) {
        let Some(ts) = self.target.as_mut() else { return };
        if let Some(slot) = ts.visuals.remove(&slot_id) {
            if let Ok(children) = container_children(&ts.root) {
                children_remove(&children, &slot.visual).ok();
            }
            slot.clip.close();
            if let Some(tint) = slot.tint {
                close_ok(&tint.visual);
                close_ok(&tint.brush);
            }
            close_ok(&slot.visual);
        }
    }

    fn commit(&mut self) -> Result<(), String> {
        let Some(ts) = self.target.as_ref() else { return Ok(()) };
        request_commit_async(&ts.compositor).map_err(err_at("RequestCommitAsync"))
    }
}
