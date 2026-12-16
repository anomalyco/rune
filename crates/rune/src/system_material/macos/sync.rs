//! Per-frame reconciliation of material views and the host view's layer order for
//! [`super::Materials`].

use super::views::{make_view_with_params, rect as objc_rect};
use super::{Materials, Slot, as_objc_obj, as_rune_obj, host_class};
#[cfg(feature = "macos-backdrop")]
use crate::system_material::{BackdropConfig, backdrop_mask_digest, compute_backdrop_mask};
use crate::system_material::{
    CONTENT_LAYER_Z_POSITION, MAX_NATIVE_MATERIALS_CAP, MaterialDraw, SystemMaterial, assign,
    visual_effect_config,
};
use rune_objc::quartz_core::{kCACornerCurveCircular, kCACornerCurveContinuous};
use rune_objc::{AnyObject, CGPoint, CGRect, CGSize, Retained, YES, msg_send};

#[inline]
fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    // TODO(rune-objc): construct `CGRect` directly once `views.rs` migrates off `objc2`.
    let r = objc_rect(x, y, w, h);
    CGRect::new(
        CGPoint::new(r.origin.x, r.origin.y),
        CGSize::new(r.size.width, r.size.height),
    )
}

impl Materials {
    pub(super) fn sync(&mut self, draws: &[MaterialDraw], scale: f32) {
        let draws = &draws[..draws.len().min(MAX_NATIVE_MATERIALS_CAP)];
        if draws.is_empty() && self.slots.iter().all(|s| s.shown.is_none()) { return; }
        let Some(host) = self.host() else { return };
        let mode = self.mode;
        let backdrop_failed = self.backdrop_failed;
        let wanted: Vec<_> = draws
            .iter()
            .map(|d| (mode.resolve_draw(d.material, d.params, backdrop_failed), d.id))
            .collect();
        let views: Vec<_> = self.slots.iter().map(|s| (s.material, s.owner)).collect();
        let mut taken = vec![false; self.slots.len()];
        for (draw_idx, (draw, (at, &(material, id)))) in draws
            .iter()
            .zip(assign(&views, &wanted).into_iter().zip(&wanted))
            .enumerate()
        {
            #[cfg(not(feature = "macos-backdrop"))]
            let _ = draw_idx;
            let k = match at {
                Some(k) => k,
                None => {
                    let objc_host = as_objc_obj(&host);
                    let slot = match make_view_with_params(material, draw.params, objc_host) {
                        Some(slot) => Some(slot),
                        None if material == SystemMaterial::Backdrop => {
                            self.backdrop_failed = true;
                            make_view_with_params(SystemMaterial::Popover, draw.params, objc_host)
                        }
                        None => None,
                    };
                    let Some(slot) = slot else { continue };
                    self.slots.push(slot);
                    taken.push(false);
                    self.slots.len() - 1
                }
            };
            #[allow(unused_mut)]
            let mut backdrop_filters_updated = false;
            #[cfg(feature = "macos-backdrop")]
            if self.slots[k].material == SystemMaterial::Backdrop {
                let next_backdrop = BackdropConfig::from_params(draw.params);
                if self.slots[k].backdrop != Some(next_backdrop) {
                    // SAFETY: live main-thread backdrop view owned by `self.slots[k]`.
                    let ok = unsafe {
                        super::backdrop::apply_filters(
                            as_rune_obj(&self.slots[k].view),
                            next_backdrop,
                        )
                    };
                    if ok {
                        self.slots[k].backdrop = Some(next_backdrop);
                        backdrop_filters_updated = true;
                    } else {
                        self.backdrop_failed = true;
                        // SAFETY: removes failed backdrop view before replacing it with Popover.
                        unsafe {
                            let (): () =
                                msg_send![as_rune_obj(&self.slots[k].view), removeFromSuperview];
                        }
                        let Some(replacement) = make_view_with_params(
                            SystemMaterial::Popover,
                            draw.params,
                            as_objc_obj(&host),
                        ) else {
                            self.slots[k].shown = None;
                            self.slots[k].owner = None;
                            self.slots[k].backdrop_cutout_digest = 0;
                            continue;
                        };
                        self.slots[k] = replacement;
                    }
                }
            }
            taken[k] = true;
            let (actual_material, is_glass, cur_ve_config, cur_fade) = {
                let slot = &self.slots[k];
                (slot.material, slot.glass, slot.ve_config, slot.fade)
            };
            let is_backdrop = actual_material == SystemMaterial::Backdrop;
            let is_ve = !is_glass && !is_backdrop;
            let next_ve = is_ve.then(|| visual_effect_config(actual_material, draw.params));
            let next_fade = is_ve.then(|| draw.params.fade_mask_key()).flatten();
            let ve_changed = is_ve && cur_ve_config != next_ve;
            let fade_changed = is_ve && cur_fade != next_fade;
            let next_mask = if fade_changed {
                next_fade.and_then(|key| self.masks.get(key))
            } else {
                None
            };
            let slot = &mut self.slots[k];
            slot.owner = Some(id);
            let (frame, radius) = draw.points(scale);
            let shape = (frame, radius, draw.continuous);
            let alpha = f64::from(draw.opacity.clamp(0.0, 1.0));
            let shape_changed = slot.shape != Some(shape);
            let view = as_rune_obj(&slot.view);
            // SAFETY: NSView, NSVisualEffectView, NSGlassEffectView, and opt-in backdrop view
            // setters and CALayer properties on the main thread; `ve_changed` and `fade_changed`
            // are always false when `!is_ve` so non-visual-effect views never receive
            // NSVisualEffectView selectors.
            unsafe {
                if slot.shown != Some(alpha) {
                    let (): () = msg_send![view, setAlphaValue: alpha];
                }
                let mut needs_redraw = backdrop_filters_updated;
                if ve_changed && let Some((ve_material, blending, state)) = next_ve {
                    let (): () = msg_send![view, setMaterial: ve_material];
                    let (): () = msg_send![view, setBlendingMode: blending];
                    let (): () = msg_send![view, setState: state];
                    slot.ve_config = Some((ve_material, blending, state));
                    needs_redraw = true;
                }
                if fade_changed {
                    match next_fade {
                        Some(key) => {
                            if let Some(mask) = next_mask.as_deref() {
                                let mask_ptr: *const AnyObject = mask.as_objc_ptr().cast_const();
                                let (): () = msg_send![view, setMaskImage: mask_ptr];
                                slot.fade = Some(key);
                                needs_redraw = true;
                            }
                        }
                        None => {
                            let (): () =
                                msg_send![view, setMaskImage: std::ptr::null::<AnyObject>()];
                            slot.fade = None;
                            needs_redraw = true;
                        }
                    }
                }
                if shape_changed {
                    let (): () =
                        msg_send![view, setFrame: rect(frame[0], frame[1], frame[2], frame[3])];
                    if slot.glass {
                        let (): () = msg_send![view, setCornerRadius: radius];
                    } else {
                        let layer: *mut AnyObject = msg_send![view, layer];
                        if let Some(layer) = layer.as_ref() {
                            let (): () = msg_send![layer, setCornerRadius: radius];
                            let curve: *const AnyObject = if draw.continuous {
                                kCACornerCurveContinuous
                            } else {
                                kCACornerCurveCircular
                            };
                            let (): () = msg_send![layer, setCornerCurve: curve];
                        }
                    }
                    needs_redraw = true;
                }
                #[cfg(feature = "macos-backdrop")]
                if is_backdrop {
                    if slot.shown != Some(alpha) {
                        super::backdrop::set_enabled(view, alpha > 0.0);
                    }
                    let upper: Vec<([f64; 4], f64, f64)> = draws[draw_idx + 1..]
                        .iter()
                        .zip(&wanted[draw_idx + 1..])
                        .filter(|(_, (m, _))| *m == SystemMaterial::Backdrop)
                        .map(|(upper_draw, _)| {
                            let (uf, ur) = upper_draw.points(scale);
                            let ua = f64::from(upper_draw.opacity.clamp(0.0, 1.0));
                            (uf, ur, ua)
                        })
                        .collect();
                    let mask = compute_backdrop_mask(frame, &upper);
                    let next_digest = backdrop_mask_digest(&mask);
                    if slot.backdrop_cutout_digest != next_digest
                        || (next_digest != 0 && shape_changed)
                    {
                        super::backdrop::apply_cutout_mask(view, frame[2], frame[3], &mask);
                        slot.backdrop_cutout_digest = next_digest;
                        needs_redraw = true;
                    }
                }
                if needs_redraw {
                    let (): () = msg_send![view, layoutSubtreeIfNeeded];
                    let (): () = msg_send![view, displayIfNeeded];
                }
            }
            slot.shape = Some(shape);
            slot.shown = Some(alpha);
        }
        for (slot, _) in
            self.slots.iter_mut().zip(taken).filter(|(s, taken)| !taken && s.shown.is_some())
        {
            let view = as_rune_obj(&slot.view);
            // SAFETY: NSView / NSVisualEffectView / backdrop setters on the main thread. Zero
            // alpha rather than hidden keeps the view's backdrop layers, as at creation; clearing
            // `maskImage` / cutout masks releases masks before the slot rests in the spare pool.
            unsafe {
                let (): () = msg_send![view, setAlphaValue: 0.0f64];
                if !slot.glass && slot.material != SystemMaterial::Backdrop && slot.fade.is_some() {
                    let (): () = msg_send![view, setMaskImage: std::ptr::null::<AnyObject>()];
                }
                #[cfg(feature = "macos-backdrop")]
                if slot.material == SystemMaterial::Backdrop {
                    super::backdrop::clear_cutout_mask(view);
                    super::backdrop::set_enabled(view, false);
                }
            }
            slot.shown = None;
            slot.owner = None;
            slot.fade = None;
            slot.backdrop_cutout_digest = 0;
        }
        // At most one spare view per material: unmounting a few elements needn't keep their views.
        let mut k = self.slots.len();
        while k > 0 {
            k -= 1;
            let spare = |s: &Slot| s.shown.is_none();
            if spare(&self.slots[k])
                && self.slots[..k]
                    .iter()
                    .any(|s| spare(s) && s.material == self.slots[k].material)
            {
                let removed = self.slots.remove(k);
                // SAFETY: removes a view this struct added to the host.
                unsafe {
                    let (): () = msg_send![as_rune_obj(&removed.view), removeFromSuperview];
                }
            }
        }
    }

    /// Ensures `host`'s backing layer stays at `zPosition = 0.0` and the active content layer
    /// (`CAMetalLayer` on Metal or `CoreAnimationSink`'s `CALayer` on CPU) stays attached above it
    /// at `CONTENT_LAYER_Z_POSITION` (`1.0`).
    pub(super) fn ensure_content_layer_order(&self) {
        let (Some(view), Some(host)) = (self.view.as_deref(), self.host.as_deref()) else {
            return;
        };
        // SAFETY: CALayer reads and sublayer/zPosition updates within the content view's own layer
        // on the AppKit main thread.
        unsafe {
            let root: *mut AnyObject = msg_send![view, layer];
            let host_layer: *mut AnyObject = msg_send![host, layer];
            if let Some(host_layer) = host_layer.as_ref() {
                let (): () = msg_send![host_layer, setZPosition: 0.0f64];
            }
            if let (Some(root), Some(layer)) = (root.as_ref(), self.content_layer.as_deref()) {
                let root_ptr: *const AnyObject = root;
                let superlayer: *const AnyObject = msg_send![layer, superlayer];
                if !std::ptr::eq(superlayer, root_ptr) {
                    // QuartzCore's `insertSublayer:above:` silently does nothing if the sibling
                    // layer is not yet in `root.sublayers` (for example before AppKit runs a
                    // layer-layout pass after `addSubview:`). Fall back to `addSublayer:` so
                    // the content layer always attaches and composites above via `zPosition`.
                    let host_in_root = host_layer.as_ref().filter(|&hl| {
                        let hl_super: *const AnyObject = msg_send![hl, superlayer];
                        std::ptr::eq(hl_super, root_ptr)
                    });
                    if let Some(hl) = host_in_root {
                        let (): () = msg_send![
                            root,
                            insertSublayer: std::ptr::from_ref(layer),
                            above: std::ptr::from_ref(hl)
                        ];
                    } else {
                        let (): () = msg_send![root, addSublayer: std::ptr::from_ref(layer)];
                    }
                }
                // AppKit re-sorts the sublayers to its subviews' order whenever it updates
                // the layer tree, such as when a hidden window is shown, which would leave
                // the drawn frame under the material until the next frame. Siblings
                // composite by zPosition first.
                let (): () = msg_send![layer, setZPosition: CONTENT_LAYER_Z_POSITION];
            }
        }
    }

    /// The host view, added under the content layer on first use and kept there.
    fn host(&mut self) -> Option<Retained<AnyObject>> {
        let view = self.view.clone()?;
        if self.host.is_none() {
            // SAFETY: AppKit calls on the main thread; `host` is retained here and added to
            // winit's content view below every other subview.
            unsafe {
                let (): () = msg_send![&view, setWantsLayer: YES];
                let bounds: CGRect = msg_send![&view, bounds];
                let alloc: *mut AnyObject = msg_send![host_class()?, alloc];
                let host: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
                let host = Retained::from_retained(host)?;
                // Width and height sizable.
                let (): () = msg_send![&host, setAutoresizingMask: 18usize];
                let (): () = msg_send![&host, setWantsLayer: YES];
                let (): () = msg_send![
                    &view,
                    addSubview: host.as_ptr(),
                    positioned: -1isize,
                    relativeTo: std::ptr::null::<AnyObject>()
                ];
                self.host = Some(host);
            }
        }
        self.ensure_content_layer_order();
        self.host.clone()
    }
}
