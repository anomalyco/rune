//! Per-frame reconciliation of material views and the host view's layer order for
//! [`super::Materials`].

use super::views::{make_view, rect};
use super::{Materials, Slot, host_class};
use crate::system_material::{
    CONTENT_LAYER_Z_POSITION, MAX_NATIVE_MATERIALS_CAP, MaterialDraw, assign, visual_effect_config,
};
use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_app_kit::NSImage;
use objc2_core_foundation::CGRect;

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static AnyObject;
    static kCACornerCurveCircular: &'static AnyObject;
}

impl Materials {
    pub(super) fn sync(&mut self, draws: &[MaterialDraw], scale: f32) {
        let draws = &draws[..draws.len().min(MAX_NATIVE_MATERIALS_CAP)];
        if draws.is_empty() && self.slots.iter().all(|s| s.shown.is_none()) { return; }
        let Some(host) = self.host() else { return };
        let mode = self.mode;
        let wanted: Vec<_> = draws.iter().map(|d| (mode.resolve(d.material), d.id)).collect();
        let views: Vec<_> = self.slots.iter().map(|s| (s.material, s.owner)).collect();
        let mut taken = vec![false; self.slots.len()];
        for (draw, (at, &(material, id))) in draws.iter().zip(assign(&views, &wanted).into_iter().zip(&wanted)) {
            let k = match at {
                Some(k) => k,
                None => {
                    let Some(slot) = make_view(material, &host) else { continue };
                    self.slots.push(slot);
                    taken.push(false);
                    self.slots.len() - 1
                }
            };
            taken[k] = true;
            let (is_glass, cur_ve_config, cur_fade) = {
                let slot = &self.slots[k];
                (slot.glass, slot.ve_config, slot.fade)
            };
            let next_ve = (!is_glass).then(|| visual_effect_config(material, draw.params));
            let next_fade = (!is_glass).then(|| draw.params.fade_mask_key()).flatten();
            let ve_changed = !is_glass && cur_ve_config != next_ve;
            let fade_changed = !is_glass && cur_fade != next_fade;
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
            let view = &*slot.view;
            // SAFETY: NSView, NSVisualEffectView, and NSGlassEffectView setters and CALayer
            // properties on the main thread; `ve_changed` and `fade_changed` are always false
            // when `slot.glass` is true so NSGlassEffectView never receives visual-effect setters.
            unsafe {
                if slot.shown != Some(alpha) { let _: () = msg_send![view, setAlphaValue: alpha]; }
                let mut needs_redraw = false;
                if ve_changed && let Some((ve_material, blending, state)) = next_ve {
                    let _: () = msg_send![view, setMaterial: ve_material];
                    let _: () = msg_send![view, setBlendingMode: blending];
                    let _: () = msg_send![view, setState: state];
                    slot.ve_config = Some((ve_material, blending, state));
                    needs_redraw = true;
                }
                if fade_changed {
                    match next_fade {
                        Some(key) => {
                            if let Some(mask) = next_mask.as_deref() {
                                let mask_ptr: *const AnyObject = (mask as *const NSImage).cast();
                                let _: () = msg_send![view, setMaskImage: mask_ptr];
                                slot.fade = Some(key);
                                needs_redraw = true;
                            }
                        }
                        None => {
                            let _: () = msg_send![view, setMaskImage: std::ptr::null::<AnyObject>()];
                            slot.fade = None;
                            needs_redraw = true;
                        }
                    }
                }
                if shape_changed {
                    let _: () = msg_send![view, setFrame: rect(frame[0], frame[1], frame[2], frame[3])];
                    if slot.glass {
                        let _: () = msg_send![view, setCornerRadius: radius];
                    } else {
                        let layer: *mut AnyObject = msg_send![view, layer];
                        if let Some(layer) = layer.as_ref() {
                            let _: () = msg_send![layer, setCornerRadius: radius];
                            let curve: &AnyObject = if draw.continuous { kCACornerCurveContinuous } else { kCACornerCurveCircular };
                            let _: () = msg_send![layer, setCornerCurve: curve];
                        }
                    }
                    needs_redraw = true;
                }
                if needs_redraw {
                    let _: () = msg_send![view, layoutSubtreeIfNeeded];
                    let _: () = msg_send![view, displayIfNeeded];
                }
            }
            slot.shape = Some(shape);
            slot.shown = Some(alpha);
        }
        for (slot, _) in self.slots.iter_mut().zip(taken).filter(|(s, taken)| !taken && s.shown.is_some()) {
            // SAFETY: NSView / NSVisualEffectView setters on the main thread. Zero alpha rather
            // than hidden keeps the view's backdrop layers, as at creation; clearing `maskImage`
            // releases any mask on an unused visual-effect view before it rests in the spare pool.
            unsafe {
                let _: () = msg_send![&*slot.view, setAlphaValue: 0.0f64];
                if !slot.glass && slot.fade.is_some() {
                    let _: () = msg_send![&*slot.view, setMaskImage: std::ptr::null::<AnyObject>()];
                }
            }
            slot.shown = None;
            slot.owner = None;
            slot.fade = None;
        }
        // At most one spare view per material: unmounting a few elements needn't keep their views.
        let mut k = self.slots.len();
        while k > 0 {
            k -= 1;
            let spare = |s: &Slot| s.shown.is_none();
            if spare(&self.slots[k]) && self.slots[..k].iter().any(|s| spare(s) && s.material == self.slots[k].material) {
                // SAFETY: removes a view this struct added to the host.
                unsafe { let _: () = msg_send![&*self.slots.remove(k).view, removeFromSuperview]; }
            }
        }
    }

    /// Ensures `host`'s backing layer stays at `zPosition = 0.0` and the active content layer
    /// (`CAMetalLayer` on Metal or `CoreAnimationSink`'s `CALayer` on CPU) stays attached above it
    /// at `CONTENT_LAYER_Z_POSITION` (`1.0`).
    pub(super) fn ensure_content_layer_order(&self) {
        let (Some(view), Some(host)) = (self.view.as_deref(), self.host.as_deref()) else { return };
        // SAFETY: CALayer reads and sublayer/zPosition updates within the content view's own layer
        // on the AppKit main thread.
        unsafe {
            let root: *mut AnyObject = msg_send![view, layer];
            let host_layer: *mut AnyObject = msg_send![host, layer];
            if let Some(host_layer) = host_layer.as_ref() {
                let _: () = msg_send![host_layer, setZPosition: 0.0f64];
            }
            if let (Some(root), Some(layer)) = (root.as_ref(), self.content_layer.as_deref()) {
                let layers: *mut AnyObject = msg_send![root, sublayers];
                let missing = layers.as_ref().is_none_or(|layers| {
                    let idx: usize = msg_send![layers, indexOfObjectIdenticalTo: layer];
                    idx == usize::MAX
                });
                if missing {
                    // QuartzCore's `insertSublayer:above:` silently does nothing if the sibling
                    // layer is not yet in `root.sublayers` (for example before AppKit runs a
                    // layer-layout pass after `addSubview:`). Fall back to `addSublayer:` so
                    // the content layer always attaches and composites above via `zPosition`.
                    let host_in_root = host_layer.as_ref().filter(|&hl| {
                        layers.as_ref().is_some_and(|layers| {
                            let idx: usize = msg_send![layers, indexOfObjectIdenticalTo: hl];
                            idx != usize::MAX
                        })
                    });
                    if let Some(hl) = host_in_root {
                        let _: () = msg_send![root, insertSublayer: layer, above: hl];
                    } else {
                        let _: () = msg_send![root, addSublayer: layer];
                    }
                }
                // AppKit re-sorts the sublayers to its subviews' order whenever it updates
                // the layer tree, such as when a hidden window is shown, which would leave
                // the drawn frame under the material until the next frame. Siblings
                // composite by zPosition first.
                let _: () = msg_send![layer, setZPosition: CONTENT_LAYER_Z_POSITION];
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
                let _: () = msg_send![&*view, setWantsLayer: true];
                let bounds: CGRect = msg_send![&*view, bounds];
                let alloc: *mut AnyObject = msg_send![host_class()?, alloc];
                let host: *mut AnyObject = msg_send![alloc, initWithFrame: bounds];
                let host = Retained::from_raw(host)?;
                // Width and height sizable.
                let _: () = msg_send![&*host, setAutoresizingMask: 18usize];
                let _: () = msg_send![&*host, setWantsLayer: true];
                let _: () = msg_send![&*view, addSubview: &*host, positioned: -1isize, relativeTo: std::ptr::null::<AnyObject>()];
                self.host = Some(host);
            }
        }
        self.ensure_content_layer_order();
        self.host.clone()
    }
}
