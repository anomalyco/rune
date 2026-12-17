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

#[cfg(feature = "macos-backdrop")]
#[doc(hidden)] pub mod backdrop;
#[doc(hidden)] pub mod live;
#[doc(hidden)] pub mod mask;
#[doc(hidden)] pub mod sync;
#[doc(hidden)] pub mod views;

use super::{
    BackdropConfig, CpuMaterialUpdate, DeferredTxFlush, DeferredTxFlushEffect,
    DeferredTxFlushEvent, FadeMaskKey, MaterialDraw, MaterialSlotState, Mode, PresentFlag,
    SystemMaterial, cpu_material_update, material_sync_flag, materials_require_quiet_sync,
    materials_require_sync, slots_match_draws_by,
};
use crate::system_material::MaterialModeExt as _;
use live::Transaction;
#[doc(hidden)] pub use live::{unwatch_live_end, watch_live_end};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use mask::MaskCache;
use rune_motion::NodeId;
use rune_objc::{
    AnyObject, BOOL, CGPoint, Class, Imp, NO, Retained, Sel, YES, lookup_class, msg_send,
    objc_bool, register_once, sel,
};
use std::ffi::CStr;
use std::sync::OnceLock;
use std::{cell::Cell, mem, ptr, rc::Rc};
#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub use views::MacosMaterialModeExt;
use views::{backdrop_availability_runtime, glass_effect_class, metal_layer, retain_content_view};

#[cfg(target_arch = "aarch64")]
const BOOL_GETTER_TYPES: &CStr = c"B@:";
#[cfg(not(target_arch = "aarch64"))]
const BOOL_GETTER_TYPES: &CStr = c"c@:";

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn make_view(material: SystemMaterial, host: &AnyObject) -> Option<Slot> {
    views::make_view(material, host)
}

/// The host view: flipped, so frames come straight from Rune's top-left points, never hit by
/// pointer events, and hidden from AppKit accessibility so backdrop effect views neither appear
/// in VoiceOver nor capture accessibility hit tests.
#[doc(hidden)] pub fn host_class() -> Option<&'static Class> {
    static CLASS: OnceLock<&'static Class> = OnceLock::new();
    const NAME: &CStr = c"RuneMaterialHost";
    let ns_view = lookup_class(c"NSView")?;
    unsafe extern "C-unwind" fn flipped(_: *mut AnyObject, _: Sel) -> BOOL { YES }
    unsafe extern "C-unwind" fn hit_test(_: *mut AnyObject, _: Sel, _: CGPoint) -> *mut AnyObject {
        ptr::null_mut()
    }
    unsafe extern "C-unwind" fn is_a11y_element(_: *mut AnyObject, _: Sel) -> BOOL { NO }
    unsafe extern "C-unwind" fn is_a11y_ignored(_: *mut AnyObject, _: Sel) -> BOOL { YES }
    unsafe extern "C-unwind" fn a11y_children(_: *mut AnyObject, _: Sel) -> *mut AnyObject {
        let Some(array) = lookup_class(c"NSArray") else { return ptr::null_mut() };
        // SAFETY: `+[NSArray array]` returns an autoreleased empty NSArray.
        unsafe { msg_send![array, array] }
    }
    Some(register_once(&CLASS, ns_view, NAME, |builder| {
        // SAFETY: the signatures match NSView's `isFlipped`, `hitTest:`, and NSAccessibility's
        // `isAccessibilityElement`, `accessibilityIsIgnored`, `accessibilityChildren`,
        // `accessibilityChildrenInNavigationOrder`, and `accessibilityHitTest:`.
        unsafe {
            let bool_imp = |f: unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL| {
                mem::transmute::<unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> BOOL, Imp>(f)
            };
            let hit_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel, CGPoint) -> *mut AnyObject,
                Imp,
            >(hit_test);
            let children_imp = mem::transmute::<
                unsafe extern "C-unwind" fn(*mut AnyObject, Sel) -> *mut AnyObject,
                Imp,
            >(a11y_children);
            let _ = builder.add_method(sel!(isFlipped), bool_imp(flipped), BOOL_GETTER_TYPES);
            let _ = builder.add_method(sel!(hitTest:), hit_imp, c"@@:{CGPoint=dd}");
            let _ = builder.add_method(
                sel!(isAccessibilityElement),
                bool_imp(is_a11y_element),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(
                sel!(accessibilityIsIgnored),
                bool_imp(is_a11y_ignored),
                BOOL_GETTER_TYPES,
            );
            let _ = builder.add_method(sel!(accessibilityChildren), children_imp, c"@@:");
            let _ = builder.add_method(
                sel!(accessibilityChildrenInNavigationOrder),
                children_imp,
                c"@@:",
            );
            let _ = builder.add_method(sel!(accessibilityHitTest:), hit_imp, c"@@:{CGPoint=dd}");
        }
    }))
}

#[doc(hidden)] pub struct Slot {
    #[doc(hidden)] pub view: Retained<AnyObject>,
    #[doc(hidden)] pub material: SystemMaterial,
    /// `NSGlassEffectView`, which rounds itself; the effect views round their layer.
    #[doc(hidden)] pub glass: bool,
    /// The element it showed last, which keeps it while it stays mounted.
    owner: Option<NodeId>,
    /// Frame, corner radius and curve last set, and the alpha (`None` once hidden).
    shape: Option<([f64; 4], f64, bool)>,
    shown: Option<f64>,
    /// Last applied `(material, blendingMode, state)` on `NSVisualEffectView` (`None` for glass/backdrop).
    #[doc(hidden)] pub ve_config: Option<(isize, isize, isize)>,
    /// Last applied fade mask key on `NSVisualEffectView` (`None` for glass/backdrop or unmasked).
    #[doc(hidden)] pub fade: Option<FadeMaskKey>,
    /// Last applied filter config on `SystemMaterial::Backdrop` (`None` for glass/visual-effect).
    #[doc(hidden)] pub backdrop: Option<BackdropConfig>,
    /// Digest of last applied upper-backdrop overlap cutouts (`0` when unmasked or non-backdrop).
    #[doc(hidden)] pub backdrop_cutout_digest: u64,
}

#[cfg(any(test, feature = "test-hooks"))]
impl Slot {
    #[doc(hidden)] pub fn view(&self) -> &AnyObject {
        &self.view
    }
}


/// One window's material views.
#[doc(hidden)] pub struct Materials {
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
    masks: mask::MaskCache,
    /// Consecutive frames where every shown native material kept the exact same geometry, corner
    /// radius/curve, alpha, visual-effect config, fade mask, and owner.
    static_frames: u8,
    /// Latched true if runtime `CABackdropLayer` / `CAFilter` setup ever fails so subsequent
    /// frames fall back cleanly to `SystemMaterial::Popover` without retrying a broken backdrop.
    backdrop_failed: bool,
    /// Tracks whether a non-resize transactional present needs an end-of-turn `CATransaction::flush`.
    tx_flush: DeferredTxFlush,
}

impl Materials {
    #[doc(hidden)] pub fn new() -> Self {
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
            masks: mask::MaskCache::new(),
            static_frames: 0,
            backdrop_failed: false,
            tx_flush: DeferredTxFlush::Idle,
        }
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn new_with_mode(mode: Mode) -> Self {
        Self::with_mode(mode)
    }

    /// Shared `presentsWithTransaction` coordinator for sibling native view hosts.
    #[doc(hidden)] pub fn present_flag(&self) -> Rc<Cell<PresentFlag>> { self.flag.clone() }

    fn matches(&self, draws: &[MaterialDraw], scale: f32) -> bool {
        if self.host.is_none() {
            return false;
        }
        let mode = self.mode;
        let has_glass = glass_effect_class().is_some();
        let (has_backdrop, has_backdrop_tone) = if self.backdrop_failed {
            (false, false)
        } else {
            backdrop_availability_runtime()
        };
        slots_match_draws_by(
            self.slots.len(),
            |i| {
                let s = &self.slots[i];
                MaterialSlotState {
                    material: s.material,
                    owner: s.owner,
                    shape: s.shape,
                    shown: s.shown,
                    ve_config: s.ve_config,
                    fade: s.fade,
                    backdrop: s.backdrop,
                    backdrop_cutout_digest: s.backdrop_cutout_digest,
                }
            },
            draws,
            scale,
            |m, p| mode.resolve_draw_with(m, p, has_glass, has_backdrop, has_backdrop_tone),
        )
    }

    /// Whether this frame's elements should leave their interior to native views.
    #[doc(hidden)] pub fn native(&self) -> bool { self.active }

    /// Whether native materials currently require a synchronous full frame (blocking
    /// `only_loops` and `Gate::QuietTimer`): false once active synced/legacy materials have
    /// settled for `STATIC_SETTLE_FRAMES` unchanged frames and dropped `presentsWithTransaction`.
    #[doc(hidden)] pub fn requires_sync(&self) -> bool {
        materials_require_sync(
            self.mode,
            self.active,
            self.host.is_some(),
            self.slots.iter().any(|s| s.shown.is_some()),
            self.static_frames,
            self.flag.get(),
        )
    }

    /// Quiet-path companion to [`Self::requires_sync`]: when `ignore_live_resize` is `true`,
    /// ignores `PresentFlag::live` alone so unchanged mid-drag ticks can skip `nextDrawable()`
    /// while still forcing a synchronous frame when any non-live transaction or material change
    /// requires one.
    #[doc(hidden)] pub fn requires_quiet_sync(
        &self,
        draws: &[MaterialDraw],
        scale: f32,
        ignore_live_resize: bool,
    ) -> bool {
        if !ignore_live_resize {
            return self.requires_sync();
        }
        materials_require_quiet_sync(
            self.mode,
            self.active,
            self.host.is_some(),
            self.slots.iter().any(|s| s.shown.is_some()),
            self.static_frames,
            self.flag.get(),
            self.active && self.matches(draws, scale),
            true,
        )
    }

    #[doc(hidden)] pub fn note_frame_presented(
        &mut self,
        transactional: bool,
        resizing: bool,
        launch_waiting: bool,
    ) {
        let _ = self.tx_flush.step(DeferredTxFlushEvent::Presented {
            transactional,
            resizing,
            launch_waiting,
        });
    }

    #[doc(hidden)] pub fn reset_tx_flush(&mut self) {
        let _ = self.tx_flush.step(DeferredTxFlushEvent::Reset);
    }

    #[doc(hidden)] pub fn flush_pending_turn_transaction(&mut self) {
        if self.tx_flush.step(DeferredTxFlushEvent::TurnEnding) == Some(DeferredTxFlushEffect::Flush)
        {
            crate::platform::macos::flush_present_transaction();
        }
    }

    /// Whether the Metal layer currently presents inside Core Animation transactions
    /// (`presentsWithTransaction = YES`).
    #[doc(hidden)] pub fn presents_with_transaction(&self) -> bool { self.flag.get().written() }

    /// Whether `present` would only present: no material views to move with the drawable, and
    /// the layer presents without transactions, so the present can happen on another thread.
    #[doc(hidden)] pub fn presents_plainly(&self) -> bool {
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
    #[doc(hidden)] pub fn set_moving(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        if let Some(on) = self.update_flag(|f| f.moving(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// A newly created window's first frame presents inside the order-in Core Animation
    /// transaction so the window comes on screen with its first drawable; turning it off right
    /// after restores async presentation unless materials, a move, or live resize need it.
    #[doc(hidden)] pub fn set_launch(&mut self, surface: &rune_gpu::Surface<'_>, on: bool) {
        if let Some(on) = self.update_flag(|f| f.launch(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// The user started or stopped dragging the window's edge: each frame of the drag presents
    /// in the transaction that resizes the window, and `NSWindowDidEndLiveResizeNotification`
    /// turns it off as soon as they let go even if the window is idle afterwards.
    #[doc(hidden)] pub fn set_live(&mut self, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>, on: bool) {
        if on && self.live_end.is_none()
            && let (Some(win), Some(metal)) = (crate::platform::macos::ns_window(window), metal_layer(surface))
        {
            self.live_end = watch_live_end(win.as_any_object(), &metal, self.flag.clone());
        }
        if let Some(on) = self.update_flag(|f| f.live(on)) { crate::platform::macos::present_with_transaction(surface, on); }
    }

    /// A synchronous non-live-resize frame (such as macOS zoom / un-zoom frame animation or
    /// cross-display scale change) presents inside AppKit's current Core Animation transaction;
    /// clearing it right after restores async presentation unless live resize, materials, native
    /// views, dot cycles, a window move, or launch still need transactions.
    ///
    /// Clearing (`on == false`) updates `PresentFlag::sync_resize` unconditionally even when
    /// `surface` disappeared mid-draw (such as failed surface recovery), preventing a permanently
    /// latched transaction flag.
    #[doc(hidden)] pub fn set_sync_resize(&mut self, surface: Option<&rune_gpu::Surface<'_>>, on: bool) {
        let Some(write) = self.update_flag(|f| f.apply_sync_resize(surface.is_some(), on)) else {
            return;
        };
        if let Some(surface) = surface {
            crate::platform::macos::present_with_transaction(surface, write);
        } else if let Some(metal) = self.metal.as_deref() {
            // SAFETY: a live CAMetalLayer on the main thread.
            unsafe { let (): () = msg_send![metal, setPresentsWithTransaction: objc_bool(write)]; }
        }
    }

    /// Reconciles native material views for a CPU-rendered (`CALayer`) window without touching
    /// `wgpu` or Metal. Returns `true` when the caller must rebuild this frame's instance stream
    /// for the updated [`Self::native`] state before painting.
    #[doc(hidden)] pub fn update_cpu(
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

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn update_cpu_for_view(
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
        surface: &rune_gpu::Surface<'_>,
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

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn attach_metal_layer_for_test(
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
    #[doc(hidden)] pub fn update(&mut self, transparent: bool, found: bool, window: &winit::window::Window, surface: &rune_gpu::Surface<'_>) -> bool {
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
    #[doc(hidden)] pub fn update_draws(
        &mut self,
        transparent: bool,
        draws: &[MaterialDraw],
        scale: f32,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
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
    #[doc(hidden)] pub fn present<R>(&mut self, draws: &[MaterialDraw], scale: f32, present: impl FnOnce() -> R) -> R {
        if !self.active && self.slots.iter().all(|s| s.shown.is_none()) { return present(); }
        let draws = if self.active { draws } else { &[] };
        if self.matches(draws, scale) {
            return present();
        }
        let transaction = lookup_class(c"CATransaction");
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
            unsafe { let (): () = msg_send![metal, setPresentsWithTransaction: objc_bool(on)]; }
        }
        out
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn host_view(&self) -> Option<&AnyObject> {
        self.host.as_deref()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn slot_count(&self) -> usize {
        self.slots.len()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn shown_slot_count(&self) -> usize {
        self.slots.iter().filter(|s| s.shown.is_some()).count()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn has_metal(&self) -> bool {
        self.metal.is_some()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn content_layer(&self) -> Option<&AnyObject> {
        self.content_layer.as_deref()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn slot_view(&self, index: usize) -> Option<&AnyObject> {
        self.slots.get(index).map(|s| &*s.view)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn slot_is_glass(&self, index: usize) -> Option<bool> {
        self.slots.get(index).map(|s| s.glass)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn slot_material(&self, index: usize) -> Option<SystemMaterial> {
        self.slots.get(index).map(|s| s.material)
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn matches_for_test(&self, draws: &[MaterialDraw], scale: f32) -> bool {
        self.matches(draws, scale)
    }
}

impl Drop for Materials {
    fn drop(&mut self) {
        if let Some(token) = &self.live_end {
            unwatch_live_end(token);
        }
        if let Some(host) = &self.host {
            // SAFETY: removes the host this struct added; drop runs on the main thread with the window.
            unsafe { let (): () = msg_send![host, removeFromSuperview]; }
        }
    }
}
