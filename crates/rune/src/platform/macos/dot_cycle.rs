//! macOS Core Animation host for unobstructed [`crate::DotCycle`] elements.
//!
//! Each eligible spinner mounts a lightweight `clip CALayer -> body CALayer -> dot CALayer`s
//! hierarchy inside a transparent flipped host `CALayer` sitting at `zPosition = 1.5` (above
//! `CAMetalLayer`'s `1.0` and below `RuneNativeViewHost`'s `2.0`). Repeating
//! `CAKeyframeAnimation`s on `"opacity"` share a single per-window `CACurrentMediaTime()` epoch
//! anchored to Rune's wall clock with a one-period lead-in so every spinner sweeps in phase and
//! newly mounted spinners start seamlessly mid-cycle while the app window stays idle at 0 fps.
//!
//! Every layer addition, geometry/color update, and removal on fallback or unmount commits inside
//! an action-disabled `CATransaction` carrying the Metal drawable (`PresentFlag::dot_cycles`) so
//! transitions between Core Animation and Rune GPU fallback never flicker or leave ghost layers.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{MainThreadMarker, msg_send};
use objc2_core_foundation::{CFRetained, CGFloat, CGPoint, CGRect, CGSize};
use objc2_core_graphics::CGColor;
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, ns_string};
use rune_motion::NodeId;

use super::background::{self, BackgroundColorSpace};
use crate::MacColorSpace;
use crate::runtime::HostDotCycleDraw;
use crate::system_material::PresentFlag;

/// Window color-space settings controlling how [`DotCycleLayers`] encodes dot colors for AppKit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DotCycleColorConfig {
    pub(crate) color_space: MacColorSpace,
    pub(crate) wide_color: bool,
}

/// Above `CAMetalLayer` (`zPosition = 1.0`) and below `RuneNativeViewHost` (`zPosition = 2.0`).
const HOST_Z_POSITION: CGFloat = 1.5;

/// Animation key installed on each animated dot `CALayer`.
const ANIMATION_KEY: &str = "rune.dot_cycle";

/// Maximum drift (seconds) before re-anchoring the window's Core Animation clock epoch to Rune's
/// wall clock (e.g. after system sleep or a virtual clock jump).
const EPOCH_DRIFT_LIMIT: f64 = 0.1;

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    fn CACurrentMediaTime() -> f64;
    static kCACornerCurveContinuous: *const AnyObject;
    static kCACornerCurveCircular: *const AnyObject;
    static kCAMediaTimingFunctionLinear: *const AnyObject;
    static kCAAnimationLinear: *const AnyObject;
    static kCAFillModeBoth: *const AnyObject;
}

/// Computes the Core Animation `beginTime` for a repeating opacity cycle of `period` seconds and
/// `phase` fraction (`0..1`), anchored to `epoch = media_now - rt_clock`, with at least one full
/// period of lead-in (`begin_time <= media_now - period`).
#[inline]
pub(crate) fn phase_begin_time(epoch: f64, media_now: f64, period: f64, phase: f64) -> f64 {
    let elapsed_periods = ((media_now - epoch) / period - phase).floor();
    epoch + (phase + elapsed_periods - 1.0) * period
}

#[inline]
fn cg_rect(r: [f64; 4]) -> CGRect {
    CGRect {
        origin: CGPoint { x: r[0], y: r[1] },
        size: CGSize { width: r[2], height: r[3] },
    }
}

#[inline]
fn cg_rect_eq(a: CGRect, b: CGRect) -> bool {
    a.origin.x == b.origin.x
        && a.origin.y == b.origin.y
        && a.size.width == b.size.width
        && a.size.height == b.size.height
}

/// Balanced `CATransaction` guard with implicit animations disabled (`setDisableActions: YES`).
struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    fn begin() -> Self {
        let class = AnyClass::get(c"CATransaction");
        if let Some(t) = class {
            // SAFETY: main-thread `CATransaction` class methods paired with `commit` / `Drop`.
            unsafe {
                let _: () = msg_send![t, begin];
                let _: () = msg_send![t, setDisableActions: Bool::YES];
            }
        }
        Self(class)
    }

    fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the transaction opened by `begin`.
            unsafe {
                let _: () = msg_send![t, commit];
            }
        }
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        self.commit();
    }
}

/// Disables Core Animation's implicit 0.25 s property transitions on a dot-cycle `CALayer`.
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the main thread.
unsafe fn disable_dot_layer_actions(layer: &AnyObject) {
    // SAFETY: `+[NSNull null]` returns the immutable process-lifetime singleton; caller guarantees
    // main-thread access to a live `CALayer`.
    unsafe {
        if let Some(null_cls) = AnyClass::get(c"NSNull") {
            let null: *const AnyObject = msg_send![null_cls, null];
            if let Some(null) = null.as_ref() {
                let keys: [&NSString; 12] = [
                    ns_string!("bounds"),
                    ns_string!("position"),
                    ns_string!("frame"),
                    ns_string!("opacity"),
                    ns_string!("backgroundColor"),
                    ns_string!("cornerRadius"),
                    ns_string!("cornerCurve"),
                    ns_string!("contentsScale"),
                    ns_string!("masksToBounds"),
                    ns_string!("hidden"),
                    ns_string!("sublayers"),
                    ns_string!("zPosition"),
                ];
                let actions = NSDictionary::from_slices(&keys, &[null; 12]);
                let _: () = msg_send![layer, setActions: &*actions];
            }
        }
    }
}

/// Allocates a `CALayer` with implicit actions disabled and `contentsScale` set to `scale`.
///
/// # Safety
/// Must be called on the AppKit main thread.
unsafe fn new_layer(scale: f64) -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"CALayer")?;
    // SAFETY: `+[CALayer new]` returns a retained `CALayer` on the main thread.
    let layer: Option<Retained<AnyObject>> = unsafe { msg_send![cls, new] };
    let layer = layer?;
    // SAFETY: `layer` is a freshly created live `CALayer` on the main thread.
    unsafe {
        disable_dot_layer_actions(&layer);
        let _: () = msg_send![&*layer, setContentsScale: scale as CGFloat];
    }
    Some(layer)
}

/// Applies encoded straight-alpha `rgba` in `space` to `layer.backgroundColor`.
///
/// # Safety
/// `layer` must be a live `CALayer` accessed on the main thread.
unsafe fn set_layer_color(layer: &AnyObject, rgba: [f32; 4], space: BackgroundColorSpace) {
    let Some(cg_color) = background::cg_color(rgba, space) else { return };
    let cg_ptr: *const CGColor = CFRetained::as_ptr(&cg_color).as_ptr().cast_const();
    // SAFETY: `cg_color` stays retained across `setBackgroundColor:`, which retains the
    // resulting `CGColorRef` on `layer`.
    unsafe {
        let _: () = msg_send![layer, setBackgroundColor: cg_ptr];
    }
}

/// Builds a linear repeating `CAKeyframeAnimation` on `"opacity"` matching `curve`.
fn build_opacity_animation(
    curve: crate::Cycle,
    epoch: f64,
    media_now: f64,
) -> Option<Retained<AnyObject>> {
    let anim_cls = AnyClass::get(c"CAKeyframeAnimation")?;
    let timing_cls = AnyClass::get(c"CAMediaTimingFunction")?;
    let period = f64::from(curve.period);
    let phase = f64::from(curve.phase);
    let begin_time = phase_begin_time(epoch, media_now, period, phase);

    let mut key_times: Vec<Retained<NSNumber>> = Vec::with_capacity(curve.stops.len() + 2);
    let mut values: Vec<Retained<NSNumber>> = Vec::with_capacity(curve.stops.len() + 2);
    if let Some(&(first_at, first_v)) = curve.stops.first()
        && first_at > 0.0
    {
        key_times.push(NSNumber::new_f64(0.0));
        values.push(NSNumber::new_f32(first_v.clamp(0.0, 1.0)));
    }
    for &(at, v) in curve.stops {
        key_times.push(NSNumber::new_f64(f64::from(at.clamp(0.0, 1.0))));
        values.push(NSNumber::new_f32(v.clamp(0.0, 1.0)));
    }
    if let Some(&(last_at, last_v)) = curve.stops.last()
        && last_at < 1.0
    {
        key_times.push(NSNumber::new_f64(1.0));
        values.push(NSNumber::new_f32(last_v.clamp(0.0, 1.0)));
    }
    let key_times_arr = NSArray::from_retained_slice(&key_times);
    let values_arr = NSArray::from_retained_slice(&values);
    let key_path = ns_string!("opacity");

    // SAFETY: QuartzCore class/property calls on the main thread with live Foundation objects and
    // framework-owned QuartzCore constant strings.
    unsafe {
        let anim: Option<Retained<AnyObject>> = msg_send![anim_cls, animationWithKeyPath: key_path];
        let anim = anim?;
        let _: () = msg_send![&*anim, setKeyTimes: &*key_times_arr];
        let _: () = msg_send![&*anim, setValues: &*values_arr];
        let _: () = msg_send![&*anim, setDuration: period];
        let _: () = msg_send![&*anim, setRepeatCount: f32::INFINITY];
        let _: () = msg_send![&*anim, setBeginTime: begin_time];
        let _: () = msg_send![&*anim, setRemovedOnCompletion: Bool::NO];
        if let Some(mode) = kCAAnimationLinear.as_ref() {
            let _: () = msg_send![&*anim, setCalculationMode: mode];
        }
        if let Some(fill_mode) = kCAFillModeBoth.as_ref() {
            let _: () = msg_send![&*anim, setFillMode: fill_mode];
        }
        if let Some(timing_name) = kCAMediaTimingFunctionLinear.as_ref() {
            let timing: Option<Retained<AnyObject>> =
                msg_send![timing_cls, functionWithName: timing_name];
            if let Some(timing) = timing {
                let _: () = msg_send![&*anim, setTimingFunction: &*timing];
            }
        }
        Some(anim)
    }
}

#[derive(Clone, Debug)]
struct AppliedSpinner {
    id: NodeId,
    clip_pt: [f64; 4],
    body_pt: [f64; 4],
    scale: f64,
    rgba: [f32; 4],
    color_space: BackgroundColorSpace,
    opacity: f32,
    continuous: bool,
    mirror_x: bool,
    view: f32,
    dots: &'static [crate::DotCycleDot],
    epoch_gen: u64,
}

impl PartialEq for AppliedSpinner {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id && self.clip_pt == other.clip_pt && self.body_pt == other.body_pt
            && self.scale == other.scale && self.rgba == other.rgba
            && self.color_space == other.color_space && self.opacity == other.opacity
            && self.continuous == other.continuous && self.mirror_x == other.mirror_x
            && self.view == other.view && self.epoch_gen == other.epoch_gen
            && (std::ptr::eq(self.dots, other.dots) || self.dots == other.dots)
    }
}

impl AppliedSpinner {
    fn from_draw(draw: &HostDotCycleDraw, scale: f32, color: DotCycleColorConfig, epoch_gen: u64) -> Self {
        let s = f64::from(scale.max(1e-3));
        let (rect_pt, clip_pt) = draw.points(scale);
        let body_pt = [rect_pt[0] - clip_pt[0], rect_pt[1] - clip_pt[1], rect_pt[2], rect_pt[3]];
        let opacity = if draw.opacity.is_finite() { draw.opacity.clamp(0.0, 1.0) } else { 0.0 };
        Self {
            id: draw.id,
            clip_pt,
            body_pt,
            scale: s,
            rgba: background::linear_color_to_srgb(draw.color, color.wide_color),
            color_space: BackgroundColorSpace::resolve(color.color_space, color.wide_color),
            opacity: if opacity == 0.0 { 0.0 } else { opacity },
            continuous: draw.continuous,
            mirror_x: draw.mirror_x,
            view: draw.spec.view,
            dots: draw.spec.dots,
            epoch_gen,
        }
    }

    fn matches_draw(&self, draw: &HostDotCycleDraw, scale: f32, color: DotCycleColorConfig) -> bool {
        let other = Self::from_draw(draw, scale, color, self.epoch_gen);
        *self == other
    }
}

struct SpinnerSlot {
    id: NodeId,
    clip_layer: Retained<AnyObject>,
    body_layer: Retained<AnyObject>,
    dot_layers: Vec<Retained<AnyObject>>,
    applied: AppliedSpinner,
}

impl SpinnerSlot {
    fn detach(&self) {
        // SAFETY: `clip_layer` and `dot_layers` are live owned `CALayer`s on the main thread.
        unsafe {
            for dot in &self.dot_layers {
                let _: () = msg_send![&**dot, removeAllAnimations];
                let _: () = msg_send![&**dot, removeFromSuperlayer];
            }
            let _: () = msg_send![&*self.body_layer, removeFromSuperlayer];
            let _: () = msg_send![&*self.clip_layer, removeFromSuperlayer];
        }
    }
}

/// Per-window macOS Core Animation host for unobstructed [`crate::DotCycle`] elements.
pub(crate) struct DotCycleLayers {
    root_layer: Option<Retained<AnyObject>>,
    host_layer: Option<Retained<AnyObject>>,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    slots: Vec<SpinnerSlot>,
    clock_epoch: Option<f64>,
    epoch_gen: u64,
}

impl DotCycleLayers {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            root_layer: None,
            host_layer: None,
            metal: None,
            flag,
            slots: Vec::new(),
            clock_epoch: None,
            epoch_gen: 0,
        }
    }

    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    /// Whether the currently mounted `CALayer`s already match `draws` at `scale` and `color`.
    pub(crate) fn matches(&self, draws: &[HostDotCycleDraw], scale: f32, color: DotCycleColorConfig) -> bool {
        self.slots.len() == draws.len()
            && self.slots.iter().zip(draws).all(|(slot, draw)| slot.applied.matches_draw(draw, scale, color))
    }

    /// Whether Core Animation dot-cycle layers currently hold `presentsWithTransaction` open.
    pub(crate) fn requires_sync(&self) -> bool {
        self.flag.get().written()
    }

    /// Reconciles `CAMetalLayer.presentsWithTransaction` after a frame build so any spinner
    /// layer creation, geometry/clip update, or fallback removal commits in the exact same
    /// `CATransaction` as the Metal drawable. Returns `true` when transactions flipped off -> on.
    pub(crate) fn update_draws(
        &mut self,
        draws: &[HostDotCycleDraw],
        scale: f32,
        color: DotCycleColorConfig,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        if self.matches(draws, scale, color) {
            if let Some(on) = self.update_flag(|f| f.dot_cycles(false)) {
                crate::platform::macos::present_with_transaction(surface, on);
            }
            return false;
        }
        if self.root_layer.is_none() && !draws.is_empty() {
            let Some(view) = crate::platform::macos::content_view(window) else {
                return false;
            };
            view.setWantsLayer(true);
            // SAFETY: `view` is a live layer-backed `NSView` on the main thread.
            let root: Option<Retained<AnyObject>> = unsafe { msg_send![&*view, layer] };
            let Some(root) = root else { return false };
            self.root_layer = Some(root);
        }
        if self.metal.is_none() {
            self.metal = crate::platform::macos::with_objc_layer(surface, objc2::Message::retain);
        }
        if let Some(on) = self.update_flag(|f| f.dot_cycles(true)) {
            crate::platform::macos::present_with_transaction(surface, on);
            return on;
        }
        false
    }

    /// Presents the frame, syncing any changed Core Animation dot-cycle layers inside an
    /// action-disabled `CATransaction` surrounding `present`, then releases
    /// `PresentFlag::dot_cycles` so subsequent frames stay asynchronous or idle.
    pub(crate) fn present(
        &mut self,
        draws: &[HostDotCycleDraw],
        scale: f32,
        color: DotCycleColorConfig,
        rt_clock: f64,
        present: impl FnOnce(),
    ) {
        if self.matches(draws, scale, color) {
            self.release_present_flag();
            return present();
        }
        let mut tx = Transaction::begin();
        // SAFETY: `CACurrentMediaTime` has no preconditions.
        let media_now = unsafe { CACurrentMediaTime() };
        self.sync_draws_at(draws, scale, color, rt_clock, media_now);
        present();
        tx.commit();
        self.release_present_flag();
    }

    fn release_present_flag(&self) {
        if let Some(on) = self.update_flag(|f| f.dot_cycles(false))
            && let Some(metal) = self.metal.as_deref()
        {
            // SAFETY: `metal` is a live retained `CAMetalLayer` on the main thread.
            unsafe {
                let _: () = msg_send![metal, setPresentsWithTransaction: Bool::new(on)];
            }
        }
    }

    /// Removes every mounted spinner `CALayer` (called when a window hides or winds down) while
    /// preserving the host container for clean re-activation on show.
    pub(crate) fn clear(&mut self) {
        if self.slots.is_empty() {
            return;
        }
        if MainThreadMarker::new().is_some() {
            let mut tx = Transaction::begin();
            for slot in self.slots.drain(..) {
                slot.detach();
            }
            tx.commit();
        } else {
            self.slots.clear();
        }
    }

    /// Tears down all spinner layers and removes the host `CALayer` from `root_layer`.
    pub(crate) fn detach_all(&mut self) {
        if MainThreadMarker::new().is_some() {
            let mut tx = Transaction::begin();
            for slot in self.slots.drain(..) {
                slot.detach();
            }
            if let Some(host) = self.host_layer.take() {
                // SAFETY: `host` is our own live `CALayer` on the main thread.
                unsafe {
                    let _: () = msg_send![&*host, removeFromSuperlayer];
                }
            }
            tx.commit();
            self.release_present_flag();
        } else {
            self.slots.clear();
            self.host_layer = None;
            let _ = self.update_flag(|f| f.dot_cycles(false));
        }
        self.root_layer = None;
        self.metal = None;
        self.clock_epoch = None;
    }

    fn resolve_epoch(&mut self, media_now: f64, rt_clock: f64) -> (f64, u64) {
        let candidate = media_now - rt_clock;
        match self.clock_epoch {
            Some(epoch) if (epoch - candidate).abs() < EPOCH_DRIFT_LIMIT => (epoch, self.epoch_gen),
            _ => {
                self.clock_epoch = Some(candidate);
                self.epoch_gen = self.epoch_gen.wrapping_add(1);
                (candidate, self.epoch_gen)
            }
        }
    }

    fn ensure_host(&mut self, scale: f64) -> Option<Retained<AnyObject>> {
        let _mtm = MainThreadMarker::new()?;
        let root = self.root_layer.clone()?;
        if self.host_layer.is_none() {
            // SAFETY: main thread proven by `_mtm`; `root` is a live `CALayer`.
            unsafe {
                let host = new_layer(scale)?;
                let bounds: CGRect = msg_send![&*root, bounds];
                // `CALayer.geometryFlipped` flips relative to its superlayer: `WinitView.layer`
                // already has `contentsAreFlipped == YES`, so only flip `host` when `root` is
                // unflipped (`contentsAreFlipped == NO`) to keep `host.contentsAreFlipped == YES`.
                let root_flipped: Bool = msg_send![&*root, contentsAreFlipped];
                let _: () = msg_send![&*host, setGeometryFlipped: Bool::new(!root_flipped.as_bool())];
                let _: () = msg_send![&*host, setMasksToBounds: Bool::NO];
                let _: () = msg_send![&*host, setFrame: bounds];
                let _: () = msg_send![&*host, setZPosition: HOST_Z_POSITION];
                // `kCALayerWidthSizable | kCALayerHeightSizable` (`(1 << 1) | (1 << 4)` = 18).
                let _: () = msg_send![&*host, setAutoresizingMask: 18u32];
                let _: () = msg_send![&*root, addSublayer: &*host];
                self.host_layer = Some(host);
            }
        }
        let host = self.host_layer.clone()?;
        // SAFETY: main thread; keep host orientation, attachment, bounds, scale, and zPosition
        // synchronized with `root`.
        unsafe {
            let root_flipped: Bool = msg_send![&*root, contentsAreFlipped];
            let want_flipped = !root_flipped.as_bool();
            let cur_flipped: Bool = msg_send![&*host, isGeometryFlipped];
            if cur_flipped.as_bool() != want_flipped {
                let _: () = msg_send![&*host, setGeometryFlipped: Bool::new(want_flipped)];
            }
            let host_super: *mut AnyObject = msg_send![&*host, superlayer];
            if host_super.cast_const() != Retained::as_ptr(&root) {
                let _: () = msg_send![&*root, addSublayer: &*host];
            }
            let bounds: CGRect = msg_send![&*root, bounds];
            let frame: CGRect = msg_send![&*host, frame];
            if !cg_rect_eq(frame, bounds) {
                let _: () = msg_send![&*host, setFrame: bounds];
            }
            let _: () = msg_send![&*host, setContentsScale: scale as CGFloat];
            let _: () = msg_send![&*host, setZPosition: HOST_Z_POSITION];
        }
        Some(host)
    }

    fn sync_draws_at(&mut self, draws: &[HostDotCycleDraw], scale: f32, color: DotCycleColorConfig, rt_clock: f64, media_now: f64) {
        if draws.is_empty() {
            for slot in self.slots.drain(..) {
                slot.detach();
            }
            return;
        }
        let scale_f64 = f64::from(scale.max(1e-3));
        let Some(host) = self.ensure_host(scale_f64) else {
            return;
        };
        let (epoch, epoch_gen) = self.resolve_epoch(media_now, rt_clock);
        let mut old_slots = std::mem::take(&mut self.slots);
        let mut next_slots = Vec::with_capacity(draws.len());

        for draw in draws {
            let desired = AppliedSpinner::from_draw(draw, scale, color, epoch_gen);
            if let Some(pos) = old_slots.iter().position(|s| s.id == draw.id) {
                let mut slot = old_slots.swap_remove(pos);
                update_slot(&mut slot, &desired, epoch, media_now);
                next_slots.push(slot);
            } else if let Some(slot) = create_slot(&host, &desired, epoch, media_now) {
                next_slots.push(slot);
            }
        }

        // Remove any previously mounted spinners that unmounted or fell back to GPU.
        for leftover in old_slots {
            leftover.detach();
        }
        self.slots = next_slots;
    }

    #[cfg(test)]
    pub(super) fn sync_into_root_layer_for_test(
        &mut self,
        root_layer: &AnyObject,
        draws: &[HostDotCycleDraw],
        scale: f32,
        color: DotCycleColorConfig,
        rt_clock: f64,
        media_now: f64,
    ) {
        if self.root_layer.is_none() {
            // SAFETY: test passes a live `CALayer` on the main thread.
            self.root_layer = unsafe { Retained::retain((root_layer as *const AnyObject).cast_mut()) };
        }
        let mut tx = Transaction::begin();
        self.sync_draws_at(draws, scale, color, rt_clock, media_now);
        tx.commit();
    }

    #[cfg(test)]
    pub(super) fn host_layer_for_test(&self) -> Option<&AnyObject> {
        self.host_layer.as_deref()
    }

    #[cfg(test)]
    pub(super) fn slot_pointers_for_test(&self) -> Vec<(*const AnyObject, *const AnyObject, Vec<*const AnyObject>)> {
        self.slots
            .iter()
            .map(|s| {
                (
                    Retained::as_ptr(&s.clip_layer),
                    Retained::as_ptr(&s.body_layer),
                    s.dot_layers.iter().map(Retained::as_ptr).collect(),
                )
            })
            .collect()
    }
}

fn create_slot(
    host: &AnyObject,
    desired: &AppliedSpinner,
    epoch: f64,
    media_now: f64,
) -> Option<SpinnerSlot> {
    // SAFETY: main-thread `CALayer` creation and hierarchy assembly inside an open `CATransaction`.
    unsafe {
        let clip_layer = new_layer(desired.scale)?;
        let _: () = msg_send![&*clip_layer, setMasksToBounds: Bool::YES];
        let _: () = msg_send![&*clip_layer, setFrame: cg_rect(desired.clip_pt)];
        let _: () = msg_send![&*clip_layer, setOpacity: 1.0f32];

        let body_layer = new_layer(desired.scale)?;
        let _: () = msg_send![&*body_layer, setMasksToBounds: Bool::NO];
        let _: () = msg_send![&*body_layer, setFrame: cg_rect(desired.body_pt)];
        let _: () = msg_send![&*body_layer, setOpacity: desired.opacity];
        let _: () = msg_send![&*clip_layer, addSublayer: &*body_layer];

        let dot_layers = build_dot_layers(&body_layer, desired, epoch, media_now)?;
        let _: () = msg_send![host, addSublayer: &*clip_layer];
        Some(SpinnerSlot {
            id: desired.id,
            clip_layer,
            body_layer,
            dot_layers,
            applied: desired.clone(),
        })
    }
}

fn update_slot(slot: &mut SpinnerSlot, desired: &AppliedSpinner, epoch: f64, media_now: f64) {
    if slot.applied == *desired {
        return;
    }
    let prev = &slot.applied;
    let same_dots = std::ptr::eq(prev.dots, desired.dots) || prev.dots == desired.dots;
    let same_epoch = prev.epoch_gen == desired.epoch_gen;

    // SAFETY: all layers in `slot` are live owned `CALayer`s accessed on the main thread.
    unsafe {
        if prev.clip_pt != desired.clip_pt {
            let _: () = msg_send![&*slot.clip_layer, setFrame: cg_rect(desired.clip_pt)];
        }
        if prev.scale != desired.scale {
            let _: () = msg_send![&*slot.clip_layer, setContentsScale: desired.scale as CGFloat];
            let _: () = msg_send![&*slot.body_layer, setContentsScale: desired.scale as CGFloat];
        }
        if prev.body_pt != desired.body_pt {
            let _: () = msg_send![&*slot.body_layer, setFrame: cg_rect(desired.body_pt)];
        }
        if prev.opacity != desired.opacity {
            let _: () = msg_send![&*slot.body_layer, setOpacity: desired.opacity];
        }
        if !same_dots || slot.dot_layers.len() != desired.dots.len() {
            for dot in slot.dot_layers.drain(..) {
                let _: () = msg_send![&*dot, removeAllAnimations];
                let _: () = msg_send![&*dot, removeFromSuperlayer];
            }
            if let Some(new_dots) = build_dot_layers(&slot.body_layer, desired, epoch, media_now) {
                slot.dot_layers = new_dots;
            }
        } else {
            let geom_changed = prev.body_pt[2] != desired.body_pt[2]
                || prev.body_pt[3] != desired.body_pt[3]
                || prev.view != desired.view
                || prev.mirror_x != desired.mirror_x
                || prev.continuous != desired.continuous;
            let color_changed = prev.rgba != desired.rgba || prev.color_space != desired.color_space;
            let scale_changed = prev.scale != desired.scale;
            let anim_key = NSString::from_str(ANIMATION_KEY);

            let ux = desired.body_pt[2] / f64::from(desired.view);
            let uy = desired.body_pt[3] / f64::from(desired.view);
            let ur = ux.min(uy);
            let curve_obj = if desired.continuous {
                kCACornerCurveContinuous
            } else {
                kCACornerCurveCircular
            }
            .as_ref();
            for (dot_layer, dot) in slot.dot_layers.iter().zip(desired.dots) {
                if geom_changed {
                    let dx = if desired.mirror_x {
                        f64::from(desired.view - dot.x - dot.size) * ux
                    } else {
                        f64::from(dot.x) * ux
                    };
                    let dy = f64::from(dot.y) * uy;
                    let dw = f64::from(dot.size) * ux;
                    let dh = f64::from(dot.size) * uy;
                    let rad = (f64::from(dot.radius) * ur).clamp(0.0, dw.min(dh) * 0.5);
                    let _: () = msg_send![&**dot_layer, setFrame: cg_rect([dx, dy, dw, dh])];
                    let _: () = msg_send![&**dot_layer, setCornerRadius: rad as CGFloat];
                    if let Some(curve_obj) = curve_obj {
                        let _: () = msg_send![&**dot_layer, setCornerCurve: curve_obj];
                    }
                }
                if color_changed {
                    set_layer_color(dot_layer, desired.rgba, desired.color_space);
                }
                if scale_changed {
                    let _: () = msg_send![&**dot_layer, setContentsScale: desired.scale as CGFloat];
                }
                if !same_epoch
                    && let Some(curve) = dot.cycle
                    && let Some(anim) = build_opacity_animation(curve, epoch, media_now)
                {
                    let _: () = msg_send![&**dot_layer, addAnimation: &*anim, forKey: &*anim_key];
                }
            }
        }
    }
    slot.applied = desired.clone();
}

/// # Safety
/// `body_layer` must be a live `CALayer` accessed on the main thread.
unsafe fn build_dot_layers(
    body_layer: &AnyObject,
    desired: &AppliedSpinner,
    epoch: f64,
    media_now: f64,
) -> Option<Vec<Retained<AnyObject>>> {
    let view = f64::from(desired.view);
    if !(view.is_finite() && view > 0.0) {
        return None;
    }
    let ux = desired.body_pt[2] / view;
    let uy = desired.body_pt[3] / view;
    let ur = ux.min(uy);
    let anim_key = NSString::from_str(ANIMATION_KEY);
    // SAFETY: QuartzCore static constant strings; null-checked before use.
    let curve_obj = unsafe {
        if desired.continuous { kCACornerCurveContinuous } else { kCACornerCurveCircular }.as_ref()
    };

    let mut out = Vec::with_capacity(desired.dots.len());
    for dot in desired.dots {
        // SAFETY: main-thread `CALayer` creation & setup.
        let dot_layer = unsafe { new_layer(desired.scale)? };
        let dx = if desired.mirror_x {
            f64::from(desired.view - dot.x - dot.size) * ux
        } else {
            f64::from(dot.x) * ux
        };
        let dy = f64::from(dot.y) * uy;
        let dw = f64::from(dot.size) * ux;
        let dh = f64::from(dot.size) * uy;
        let rad = (f64::from(dot.radius) * ur).clamp(0.0, dw.min(dh) * 0.5);
        // SAFETY: `dot_layer` and `body_layer` are live `CALayer`s on the main thread.
        unsafe {
            let _: () = msg_send![&*dot_layer, setFrame: cg_rect([dx, dy, dw, dh])];
            let _: () = msg_send![&*dot_layer, setCornerRadius: rad as CGFloat];
            if let Some(curve_obj) = curve_obj {
                let _: () = msg_send![&*dot_layer, setCornerCurve: curve_obj];
            }
            set_layer_color(&dot_layer, desired.rgba, desired.color_space);
            match dot.cycle {
                Some(curve) => {
                    let _: () = msg_send![&*dot_layer, setOpacity: curve.still.clamp(0.0, 1.0)];
                    if let Some(anim) = build_opacity_animation(curve, epoch, media_now) {
                        let _: () = msg_send![&*dot_layer, addAnimation: &*anim, forKey: &*anim_key];
                    }
                }
                None => {
                    let _: () = msg_send![&*dot_layer, setOpacity: dot.still.clamp(0.0, 1.0)];
                }
            }
            let _: () = msg_send![body_layer, addSublayer: &*dot_layer];
        }
        out.push(dot_layer);
    }
    Some(out)
}

impl Drop for DotCycleLayers {
    fn drop(&mut self) {
        self.detach_all();
    }
}

#[cfg(test)]
#[path = "dot_cycle_tests.rs"]
mod tests;