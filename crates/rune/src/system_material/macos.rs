//! Native material views behind a window's content layer (`CAMetalLayer` on Metal, or
//! `CoreAnimationSink`'s `CALayer` under `CpuFirst::Only` / no-Metal CPU rendering), moved in
//! the frame's Core Animation transaction.
//!
//! winit's content view is layer-backed and Rune draws into a sublayer of the view's layer at
//! `zPosition = CONTENT_LAYER_Z_POSITION` (`1.0`). Material views live in a flipped host view
//! added under that layer (`zPosition = 0.0`), which never takes clicks or accessibility focus,
//! so winit's view still receives every event. On Metal, `presentsWithTransaction` lets wgpu
//! present the drawable into the current `CATransaction`; on CPU, `CALayer.setContents:` commits
//! inside that same `CATransaction` with zero Metal or `wgpu` initialization, so WindowServer
//! composites the material, Rune's shadow, and the content on top from the same commit.

#![allow(unsafe_code)]

use super::{
    assign, cpu_material_update, material_sync_flag, materials_require_sync, slots_match_draws_by,
    visual_effect_config, CONTENT_LAYER_Z_POSITION, CpuMaterialUpdate, MaterialDraw,
    MaterialSlotState, Mode, PresentFlag, SystemMaterial, MAX_NATIVE_MATERIALS_CAP,
};
use rune_motion::NodeId;
use objc2_core_foundation::{CGPoint, CGRect, CGSize};
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool, ClassBuilder, Sel};
use objc2::{msg_send, sel};
use std::{cell::Cell, rc::Rc};

/// The host view: flipped, so frames come straight from Rune's top-left points, never hit by
/// pointer events, and hidden from AppKit accessibility so backdrop effect views neither appear
/// in VoiceOver nor capture accessibility hit tests.
pub(super) fn host_class() -> Option<&'static AnyClass> {
    const NAME: &std::ffi::CStr = c"RuneMaterialHost";
    if let Some(class) = AnyClass::get(NAME) { return Some(class); }
    let mut builder = ClassBuilder::new(NAME, AnyClass::get(c"NSView")?)?;
    unsafe extern "C-unwind" fn flipped(_: &AnyObject, _: Sel) -> Bool { Bool::YES }
    unsafe extern "C-unwind" fn hit_test(_: &AnyObject, _: Sel, _: CGPoint) -> *mut AnyObject { std::ptr::null_mut() }
    unsafe extern "C-unwind" fn is_a11y_element(_: &AnyObject, _: Sel) -> Bool { Bool::NO }
    unsafe extern "C-unwind" fn is_a11y_ignored(_: &AnyObject, _: Sel) -> Bool { Bool::YES }
    unsafe extern "C-unwind" fn a11y_children(_: &AnyObject, _: Sel) -> *mut AnyObject {
        let Some(array) = AnyClass::get(c"NSArray") else { return std::ptr::null_mut() };
        // SAFETY: `+[NSArray array]` returns an autoreleased empty NSArray.
        unsafe { msg_send![array, array] }
    }
    // SAFETY: the signatures match NSView's `isFlipped`, `hitTest:`, and NSAccessibility's
    // `isAccessibilityElement`, `accessibilityIsIgnored`, `accessibilityChildren`,
    // `accessibilityChildrenInNavigationOrder`, and `accessibilityHitTest:`.
    unsafe {
        builder.add_method(sel!(isFlipped), flipped as unsafe extern "C-unwind" fn(_, _) -> _);
        builder.add_method(sel!(hitTest:), hit_test as unsafe extern "C-unwind" fn(_, _, _) -> _);
        builder.add_method(sel!(isAccessibilityElement), is_a11y_element as unsafe extern "C-unwind" fn(_, _) -> _);
        builder.add_method(sel!(accessibilityIsIgnored), is_a11y_ignored as unsafe extern "C-unwind" fn(_, _) -> _);
        builder.add_method(sel!(accessibilityChildren), a11y_children as unsafe extern "C-unwind" fn(_, _) -> _);
        builder.add_method(sel!(accessibilityChildrenInNavigationOrder), a11y_children as unsafe extern "C-unwind" fn(_, _) -> _);
        builder.add_method(sel!(accessibilityHitTest:), hit_test as unsafe extern "C-unwind" fn(_, _, _) -> _);
    }
    Some(builder.register())
}

fn rect(x: f64, y: f64, w: f64, h: f64) -> CGRect {
    CGRect { origin: CGPoint { x, y }, size: CGSize { width: w, height: h } }
}

pub(super) struct Slot {
    pub(super) view: Retained<AnyObject>,
    pub(super) material: SystemMaterial,
    /// `NSGlassEffectView`, which rounds itself; the effect views round their layer.
    pub(super) glass: bool,
    /// The element it showed last, which keeps it while it stays mounted.
    owner: Option<NodeId>,
    /// Frame, corner radius and curve last set, and the alpha (`None` once hidden).
    shape: Option<([f64; 4], f64, bool)>,
    shown: Option<f64>,
}

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCACornerCurveContinuous: &'static AnyObject;
    static kCACornerCurveCircular: &'static AnyObject;
}

/// One window's material views.
pub(crate) struct Materials {
    mode: Mode,
    /// Native views are on: elements skip their fill, and in synced GPU modes the Metal layer
    /// presents with transactions.
    active: bool,
    view: Option<Retained<AnyObject>>,
    host: Option<Retained<AnyObject>>,
    /// The drawn UI `CALayer` (`CAMetalLayer` on Metal or `CoreAnimationSink`'s `CALayer` on
    /// CPU) kept composited above `host` at `CONTENT_LAYER_Z_POSITION`.
    content_layer: Option<Retained<AnyObject>>,
    /// The `CAMetalLayer` when backed by Metal (`None` on CPU-rendered windows). Only
    /// `CAMetalLayer` responds to `setPresentsWithTransaction:`.
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    live_end: Option<Retained<AnyObject>>,
    slots: Vec<Slot>,
    /// Consecutive frames where every shown native material kept the exact same geometry, corner
    /// radius/curve, alpha, and owner.
    static_frames: u8,
}

impl Materials {
    pub(crate) fn new() -> Self {
        Self::with_mode(Mode::from_env())
    }

    fn with_mode(mode: Mode) -> Self {
        Materials {
            mode,
            active: false,
            view: None,
            host: None,
            content_layer: None,
            metal: None,
            flag: Rc::default(),
            live_end: None,
            slots: Vec::new(),
            static_frames: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn new_with_mode(mode: Mode) -> Self {
        Self::with_mode(mode)
    }

    /// Shared `presentsWithTransaction` coordinator for sibling native view hosts.
    pub(crate) fn present_flag(&self) -> Rc<Cell<PresentFlag>> { self.flag.clone() }

    fn matches(&self, draws: &[MaterialDraw], scale: f32) -> bool {
        if self.host.is_none() {
            return false;
        }
        let mode = self.mode;
        let has_glass = glass_effect_class().is_some();
        slots_match_draws_by(
            self.slots.len(),
            |i| {
                let s = &self.slots[i];
                MaterialSlotState { material: s.material, owner: s.owner, shape: s.shape, shown: s.shown }
            },
            draws,
            scale,
            |m| mode.resolve_with(m, has_glass),
        )
    }

    /// Whether this frame's elements should leave their interior to native views.
    pub(crate) fn native(&self) -> bool { self.active }

    /// Whether native materials currently require a synchronous full frame (blocking
    /// `only_loops` and `Gate::QuietTimer`): false once active synced/legacy materials have
    /// settled for `STATIC_SETTLE_FRAMES` unchanged frames and dropped `presentsWithTransaction`.
    pub(crate) fn requires_sync(&self) -> bool {
        materials_require_sync(
            self.mode,
            self.active,
            self.host.is_some(),
            self.slots.iter().any(|s| s.shown.is_some()),
            self.static_frames,
            self.flag.get(),
        )
    }

    /// Whether the Metal layer currently presents inside Core Animation transactions
    /// (`presentsWithTransaction = YES`).
    pub(crate) fn presents_with_transaction(&self) -> bool { self.flag.get().written() }

    /// Whether `present` would only present: no material views to move with the drawable, and
    /// the layer presents without transactions, so the present can happen on another thread.
    pub(crate) fn presents_plainly(&self) -> bool {
        !self.active && self.slots.iter().all(|s| s.shown.is_none()) && !self.flag.get().written()
    }

    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    /// A window frame animation started or stopped: it presents with transactions while it
    /// moves, and native materials keep them on after it lands.
    pub(crate) fn set_moving(&mut self, surface: &wgpu::Surface<'_>, on: bool) {
        if let Some(on) = self.update_flag(|f| f.moving(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// A newly created window's first frame presents inside the order-in Core Animation
    /// transaction so the window comes on screen with its first drawable; turning it off right
    /// after restores async presentation unless materials, a move, or live resize need it.
    pub(crate) fn set_launch(&mut self, surface: &wgpu::Surface<'_>, on: bool) {
        if let Some(on) = self.update_flag(|f| f.launch(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// The user started or stopped dragging the window's edge: each frame of the drag presents
    /// in the transaction that resizes the window, and `NSWindowDidEndLiveResizeNotification`
    /// turns it off as soon as they let go even if the window is idle afterwards.
    pub(crate) fn set_live(&mut self, window: &winit::window::Window, surface: &wgpu::Surface<'_>, on: bool) {
        if on && self.live_end.is_none()
            && let (Some(win), Some(metal)) = (crate::platform::macos::ns_window(window), metal_layer(surface))
        {
            self.live_end = watch_live_end(&win, &metal, self.flag.clone());
        }
        if let Some(on) = self.update_flag(|f| f.live(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// Reconciles native material views for a CPU-rendered (`CALayer`) window without touching
    /// `wgpu` or Metal. Returns `true` when the caller must rebuild this frame's instance stream
    /// for the updated [`Self::native`] state before painting.
    pub(crate) fn update_cpu(
        &mut self,
        transparent: bool,
        found: bool,
        window: &winit::window::Window,
        layer: &Retained<AnyObject>,
    ) -> bool {
        let next = cpu_material_update(self.active, transparent, found, self.mode);
        if next.active && self.view.is_none() {
            let Some(view) = retain_content_view(window) else { return false };
            self.view = Some(view);
        }
        self.apply_cpu_update(next, layer)
    }

    #[cfg(test)]
    pub(super) fn update_cpu_for_view(
        &mut self,
        transparent: bool,
        found: bool,
        view: &Retained<AnyObject>,
        layer: &Retained<AnyObject>,
    ) -> bool {
        let next = cpu_material_update(self.active, transparent, found, self.mode);
        if next.active && self.view.is_none() {
            self.view = Some(Retained::clone(view));
        }
        self.apply_cpu_update(next, layer)
    }

    fn apply_cpu_update(&mut self, next: CpuMaterialUpdate, layer: &Retained<AnyObject>) -> bool {
        if !next.active {
            if self.active {
                self.active = false;
                self.static_frames = 0;
                if self.metal.take().is_some() {
                    let _changed = self.update_flag(|f| f.materials(false));
                }
            }
            if self.host.is_some() {
                self.attach_cpu_layer(layer);
            }
            return next.rebuild;
        }
        let switched_layer = self.attach_cpu_layer(layer);
        if !self.active || switched_layer {
            self.static_frames = 0;
        }
        self.active = true;
        next.rebuild
    }

    fn attach_cpu_layer(&mut self, layer: &Retained<AnyObject>) -> bool {
        let had_metal = self.metal.take().is_some();
        if had_metal {
            let _changed = self.update_flag(|f| f.materials(false));
        }
        let changed = had_metal
            || !self
                .content_layer
                .as_deref()
                .is_some_and(|cur| std::ptr::eq(cur, &**layer));
        if changed {
            self.content_layer = Some(Retained::clone(layer));
            if self.host.is_some() {
                self.ensure_content_layer_order();
            }
        }
        changed
    }

    /// Binds `self` to `surface`'s `CAMetalLayer` (reusing any existing `RuneMaterialHost` and
    /// material subviews from a prior CPU-rendered phase without duplication). Returns
    /// `Some(true)` when newly attached or handed over, `Some(false)` when already bound to the
    /// same `CAMetalLayer`, or `None` if the window/surface layer is unavailable.
    fn attach_metal(
        &mut self,
        window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
    ) -> Option<bool> {
        let metal = metal_layer(surface)?;
        let view = match self.view.clone() {
            Some(view) => view,
            None => retain_content_view(window)?,
        };
        Some(self.attach_metal_layer(&view, &metal))
    }

    fn attach_metal_layer(
        &mut self,
        view: &Retained<AnyObject>,
        metal: &Retained<AnyObject>,
    ) -> bool {
        if self.view.is_none() {
            self.view = Some(Retained::clone(view));
        }
        let already_same = self
            .metal
            .as_deref()
            .is_some_and(|cur| std::ptr::eq(cur, &**metal))
            && self
                .content_layer
                .as_deref()
                .is_some_and(|cur| std::ptr::eq(cur, &**metal));
        if already_same {
            return false;
        }
        self.content_layer = Some(Retained::clone(metal));
        self.metal = Some(Retained::clone(metal));
        if self.host.is_some() {
            self.ensure_content_layer_order();
        }
        true
    }

    #[cfg(test)]
    pub(super) fn attach_metal_layer_for_test(
        &mut self,
        view: &Retained<AnyObject>,
        metal: &Retained<AnyObject>,
    ) -> bool {
        self.attach_metal_layer(view, metal)
    }

    /// After a build: switches native views on when a transparent window's frame found material
    /// elements, and off when it found none (or lost transparency). True when it switched them on,
    /// handed over from CPU to Metal with transactions armed, or needs a fallback rebuild: wgpu
    /// reads `presentsWithTransaction` when it acquires a drawable, and this one is already out.
    pub(crate) fn update(&mut self, transparent: bool, found: bool, window: &winit::window::Window, surface: &wgpu::Surface<'_>) -> bool {
        if self.active && (!found || !transparent || self.mode == Mode::Off) {
            let _attached = self.attach_metal(window, surface);
            // `present` hides the views in this frame's transaction; they stay for the next activation.
            self.active = false;
            self.static_frames = 0;
            if let Some(on) = self.update_flag(|f| f.materials(false)) { crate::platform::macos::present_with_transaction(surface, on); }
            return found;
        }
        if self.active {
            if self.attach_metal(window, surface) == Some(true) {
                self.static_frames = 0;
                if self.mode != Mode::Unsynced && let Some(on) = self.update_flag(|f| f.materials(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
            }
            return false;
        }
        if !found || !transparent || self.mode == Mode::Off { return false; }
        if self.attach_metal(window, surface).is_none() { return false; }
        if self.mode != Mode::Unsynced && let Some(on) = self.update_flag(|f| f.materials(true)) {
            crate::platform::macos::present_with_transaction(surface, on);
        }
        self.active = true;
        self.static_frames = 0;
        true
    }

    /// Like [`Self::update`], also toggling `presentsWithTransaction` off once every shown
    /// native material has stayed static for `STATIC_SETTLE_FRAMES` frames (avoiding a main-thread
    /// `waitUntilScheduled` stall on unrelated scroll/animation frames) and re-enabling it with a
    /// drawable reacquire on the first frame a material changes, hands over from CPU, or hides.
    pub(crate) fn update_draws(
        &mut self,
        transparent: bool,
        draws: &[MaterialDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
    ) -> bool {
        if !self.active {
            return self.update(transparent, !draws.is_empty(), window, surface);
        }
        if draws.is_empty() || !transparent || self.mode == Mode::Off {
            let had_draws = !draws.is_empty();
            let _attached = self.attach_metal(window, surface);
            self.active = false;
            self.static_frames = 0;
            let has_shown = self.slots.iter().any(|s| s.shown.is_some());
            if self.mode != Mode::Unsynced && has_shown && !self.flag.get().written() {
                if let Some(on) = self.update_flag(|f| f.materials(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                }
                return true;
            }
            // When synced views are still shown and transactions are already active, keep them
            // armed until `present()` finishes committing the hiding `CATransaction`.
            if (!has_shown || self.mode == Mode::Unsynced)
                && let Some(on) = self.update_flag(|f| f.materials(false))
            {
                crate::platform::macos::present_with_transaction(surface, on);
            }
            return had_draws;
        }
        let handed_over = self.attach_metal(window, surface) == Some(true);
        if self.mode == Mode::Unsynced {
            return false;
        }
        let changed = handed_over || !self.matches(draws, scale);
        match material_sync_flag(changed, &mut self.static_frames) {
            Some(true) => {
                if let Some(on) = self.update_flag(|f| f.materials(true)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                    return on;
                }
                false
            }
            Some(false) => {
                if let Some(on) = self.update_flag(|f| f.materials(false)) {
                    crate::platform::macos::present_with_transaction(surface, on);
                }
                false
            }
            None => false,
        }
    }

    /// Presents the frame with the material views matching `draws`: in one transaction with
    /// the Metal drawable or CPU `CALayer` contents when synced, or just before it otherwise.
    /// Skips opening a `CATransaction` and mutating AppKit views when every shown material already
    /// matches `draws`.
    pub(crate) fn present<R>(&mut self, draws: &[MaterialDraw], scale: f32, present: impl FnOnce() -> R) -> R {
        if !self.active && self.slots.iter().all(|s| s.shown.is_none()) { return present(); }
        let draws = if self.active { draws } else { &[] };
        if self.matches(draws, scale) {
            return present();
        }
        let transaction = AnyClass::get(c"CATransaction");
        let synced = self.mode != Mode::Unsynced && transaction.is_some();
        let mut open = Transaction::begin(transaction);
        self.sync(draws, scale);
        if !synced { open.commit(); }
        let out = present();
        // With the drawable / CPU CALayer contents inside it when synced.
        open.commit();
        // When `update_draws` re-armed transactions purely to hide static views on unmount, drop
        // `materials` right after the hiding transaction commits so the next frame is async.
        if !self.active
            && let Some(on) = self.update_flag(|f| f.materials(false))
            && let Some(metal) = self.metal.as_deref()
        {
            // SAFETY: a live CAMetalLayer on the main thread.
            unsafe { let _: () = msg_send![metal, setPresentsWithTransaction: Bool::new(on)]; }
        }
        out
    }

    fn sync(&mut self, draws: &[MaterialDraw], scale: f32) {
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
            let slot = &mut self.slots[k];
            slot.owner = Some(id);
            let (frame, radius) = draw.points(scale);
            let shape = (frame, radius, draw.continuous);
            let alpha = f64::from(draw.opacity.clamp(0.0, 1.0));
            let view = &*slot.view;
            // SAFETY: NSView and NSGlassEffectView setters and CALayer properties on the main thread.
            unsafe {
                if slot.shown != Some(alpha) { let _: () = msg_send![view, setAlphaValue: alpha]; }
                if slot.shape != Some(shape) {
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
                    let _: () = msg_send![view, layoutSubtreeIfNeeded];
                    let _: () = msg_send![view, displayIfNeeded];
                }
            }
            slot.shape = Some(shape);
            slot.shown = Some(alpha);
        }
        for (slot, _) in self.slots.iter_mut().zip(taken).filter(|(s, taken)| !taken && s.shown.is_some()) {
            // SAFETY: an NSView setter on the main thread. Zero alpha rather than hidden keeps
            // the view's backdrop layers, as at creation.
            unsafe { let _: () = msg_send![&*slot.view, setAlphaValue: 0.0f64]; }
            slot.shown = None;
            slot.owner = None;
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
    fn ensure_content_layer_order(&self) {
        let (Some(view), Some(host)) = (self.view.as_deref(), self.host.as_deref()) else { return };
        // SAFETY: CALayer reads and sublayer/zPosition updates within the content view's own layer
        // on the AppKit main thread.
        unsafe {
            let root: *mut AnyObject = msg_send![view, layer];
            let host_layer: *mut AnyObject = msg_send![host, layer];
            if let Some(host_layer) = host_layer.as_ref() {
                let _: () = msg_send![host_layer, setZPosition: 0.0f64];
            }
            if let (Some(root), Some(host_layer), Some(layer)) =
                (root.as_ref(), host_layer.as_ref(), self.content_layer.as_deref())
            {
                let layers: *mut AnyObject = msg_send![root, sublayers];
                let missing = layers.as_ref().is_none_or(|layers| {
                    let idx: usize = msg_send![layers, indexOfObjectIdenticalTo: layer];
                    idx == usize::MAX
                });
                if missing {
                    let _: () = msg_send![root, insertSublayer: layer, above: host_layer];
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

    #[cfg(test)]
    pub(super) fn host_view(&self) -> Option<&AnyObject> {
        self.host.as_deref()
    }

    #[cfg(test)]
    pub(super) fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[cfg(test)]
    pub(super) fn shown_slot_count(&self) -> usize {
        self.slots.iter().filter(|s| s.shown.is_some()).count()
    }

    #[cfg(test)]
    pub(super) fn has_metal(&self) -> bool {
        self.metal.is_some()
    }

    #[cfg(test)]
    pub(super) fn content_layer(&self) -> Option<&AnyObject> {
        self.content_layer.as_deref()
    }

    #[cfg(test)]
    pub(super) fn slot_view(&self, index: usize) -> Option<&AnyObject> {
        self.slots.get(index).map(|s| &*s.view)
    }

    #[cfg(test)]
    pub(super) fn slot_is_glass(&self, index: usize) -> Option<bool> {
        self.slots.get(index).map(|s| s.glass)
    }
}

/// An open `CATransaction`, committed once: by `commit`, or on drop when `sync` or the present
/// panics, so `begin` is always balanced.
struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    fn begin(class: Option<&'static AnyClass>) -> Self {
        if let Some(t) = class {
            // SAFETY: CATransaction class methods on the main thread, balanced by `commit`.
            unsafe { let _: () = msg_send![t, begin]; let _: () = msg_send![t, setDisableActions: true]; }
        }
        Self(class)
    }

    fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the transaction `begin` opened.
            unsafe { let _: () = msg_send![t, commit]; }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) { self.commit(); }
}

impl Drop for Materials {
    fn drop(&mut self) {
        if let Some(token) = &self.live_end {
            unwatch_live_end(token);
        }
        if let Some(host) = &self.host {
            // SAFETY: removes the host this struct added; drop runs on the main thread with the window.
            unsafe { let _: () = msg_send![&**host, removeFromSuperview]; }
        }
    }
}

/// Turns `presentsWithTransaction` off when AppKit ends the user's live resize: winit sends
/// no event for `windowDidEndLiveResize:`, so an idle window draws no frame after mouse-up.
pub(super) fn watch_live_end(window: &AnyObject, layer: &Retained<AnyObject>, flag: Rc<Cell<PresentFlag>>) -> Option<Retained<AnyObject>> {
    let center = AnyClass::get(c"NSNotificationCenter")?;
    let weak = objc2::rc::Weak::from_retained(layer);
    let block = block2::RcBlock::new(move |_: *mut AnyObject| {
        let mut f = flag.get();
        let change = f.live(false);
        flag.set(f);
        if let (Some(on), Some(layer)) = (change, weak.load()) {
            // SAFETY: a live CAMetalLayer on the main thread.
            unsafe { let _: () = msg_send![&*layer, setPresentsWithTransaction: Bool::new(on)]; }
        }
    });
    let name = objc2_foundation::NSString::from_str("NSWindowDidEndLiveResizeNotification");
    // SAFETY: main thread; `Materials::drop` removes the returned observer token.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center, defaultCenter];
        msg_send![&*center, addObserverForName: &*name, object: window,
            queue: std::ptr::null::<AnyObject>(), usingBlock: &*block]
    }
}

pub(super) fn unwatch_live_end(token: &AnyObject) {
    let Some(center) = AnyClass::get(c"NSNotificationCenter") else { return };
    // SAFETY: removes an observer `watch_live_end` added on the main thread.
    unsafe {
        let center: Retained<AnyObject> = msg_send![center, defaultCenter];
        let _: () = msg_send![&*center, removeObserver: token];
    }
}

/// Cached lookup of AppKit's `NSGlassEffectView` class (present on macOS 26+).
fn glass_effect_class() -> Option<&'static AnyClass> {
    static CLASS: std::sync::OnceLock<Option<&'static AnyClass>> = std::sync::OnceLock::new();
    *CLASS.get_or_init(|| AnyClass::get(c"NSGlassEffectView"))
}

impl Mode {
    /// The material actually shown: `Glass` falls back to the popover effect view before
    /// macOS 26 and in legacy mode; `Popover` and `Sidebar` stay as requested.
    pub(super) fn resolve(self, material: SystemMaterial) -> SystemMaterial {
        self.resolve_with(material, glass_effect_class().is_some())
    }
}

/// A transparent material view in `host`.
pub(super) fn make_view(material: SystemMaterial, host: &AnyObject) -> Option<Slot> {
    let glass = material == SystemMaterial::Glass;
    let class = if glass { glass_effect_class() } else { AnyClass::get(c"NSVisualEffectView") }?;
    // SAFETY: AppKit initializers and setters on the main thread; the view is retained by its slot.
    unsafe {
        let alloc: *mut AnyObject = msg_send![class, alloc];
        let view: *mut AnyObject = msg_send![alloc, initWithFrame: rect(0.0, 0.0, 0.0, 0.0)];
        let view = Retained::from_raw(view)?;
        let _: () = msg_send![&*view, setWantsLayer: true];
        if glass {
            // NSGlassEffectViewStyleRegular.
            let _: () = msg_send![&*view, setStyle: 0isize];
        } else {
            let (ve_material, blending, state) = visual_effect_config(material);
            let _: () = msg_send![&*view, setMaterial: ve_material];
            let _: () = msg_send![&*view, setBlendingMode: blending];
            let _: () = msg_send![&*view, setState: state];
            let layer: *mut AnyObject = msg_send![&*view, layer];
            if let Some(layer) = layer.as_ref() { let _: () = msg_send![layer, setMasksToBounds: true]; }
        }
        // Built visible at zero alpha: AppKit skips a hidden glass view's backdrop layers until
        // its first visible frame, which then shows unrefracted.
        let _: () = msg_send![&*view, setAlphaValue: 0.0f64];
        let _: () = msg_send![host, addSubview: &*view];
        let _: () = msg_send![&*view, displayIfNeeded];
        Some(Slot { view, material, glass, owner: None, shape: None, shown: None })
    }
}

/// Retains winit's content `NSView` as `AnyObject`.
fn retain_content_view(window: &winit::window::Window) -> Option<Retained<AnyObject>> {
    let view = crate::platform::macos::content_view(window)?;
    // SAFETY: winit's content view outlives this retain, which only adds a reference.
    unsafe { Retained::retain(Retained::as_ptr(&view).cast::<AnyObject>().cast_mut()) }
}

/// The surface's CAMetalLayer, when it is one on Metal.
fn metal_layer(surface: &wgpu::Surface<'_>) -> Option<Retained<AnyObject>> {
    crate::gpu::with_layer(surface, objc2::Message::retain)
}
