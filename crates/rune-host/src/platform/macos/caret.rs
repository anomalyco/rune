//! macOS Core Animation host for unobstructed hard-blinking text carets.
//!
//! Each promoted [`HostCaretDraw`] gets a clipped `CALayer` pair at [`HOST_Z_POSITION`] (`1.5`,
//! above `CAMetalLayer` and below `RuneNativeViewHost`). A discrete repeating
//! `CAKeyframeAnimation` on `"opacity"` drives the on/off blink directly in Core Animation for
//! [`IDLE_TIMEOUT_SECS`], then removes itself so the layer rests solid at `opacity = 1.0` with
//! zero CPU or GPU wakeups.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::ptr;
use std::rc::Rc;

use rune_motion::NodeId;
use rune_objc::foundation::{NSArray, NSNumber, NSThread};
use rune_objc::quartz_core::{
    CACurrentMediaTime, kCAAnimationDiscrete, kCACornerCurveCircular, kCAFillModeBackwards,
};
use rune_objc::{
    AnyObject, BOOL, CGFloat, CGRect, NO, NSString, Retained, YES, from_objc_bool, lookup_class,
    msg_send, objc_bool,
};

use super::background::{self, BackgroundColorSpace};
use super::dot_cycle::{
    DotCycleColorConfig, EPOCH_DRIFT_LIMIT, HOST_Z_POSITION, Transaction, cg_rect, cg_rect_eq,
    new_layer, set_layer_color,
};
use crate::runtime::HostCaretDraw;
use crate::window::shell_hooks::PresentFlag;

/// Matches `rune_runtime::runtime::selection::blink::IDLE_TIMEOUT_SECS`.
#[doc(hidden)] pub const IDLE_TIMEOUT_SECS: f64 = 60.0;

/// Animation key installed on each blinking caret bar `CALayer`.
#[doc(hidden)] pub const ANIMATION_KEY: &str = "rune.caret_blink";

/// Environment variable gating macOS Core Animation caret offload (default off; set `"1"` / `"true"` / `"TRUE"` / `"yes"` / `"YES"` to opt in).
#[doc(hidden)] pub const CA_CARETS_ENV: &str = "RUNE_CA_CARETS";

/// Parses [`CA_CARETS_ENV`], returning `true` only for explicit truthy values.
#[inline]
#[doc(hidden)] pub fn parse_ca_carets_env(val: Option<&str>) -> bool {
    matches!(val.map(str::trim), Some("1" | "true" | "TRUE" | "yes" | "YES"))
}

/// Returns `true` when macOS Core Animation caret offload is explicitly enabled via
/// [`CA_CARETS_ENV`] (default `false`; cached once via `OnceLock`).
#[inline]
#[doc(hidden)] pub fn ca_carets_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| parse_ca_carets_env(rune_core::env::var(CA_CARETS_ENV).as_deref()))
}

/// Pure timing tuple `(begin_time, duration, on_frac, repeat_duration)` for a discrete caret
/// blink `CAKeyframeAnimation`, or `None` when the cycle is already past [`IDLE_TIMEOUT_SECS`].
#[inline]
#[doc(hidden)] pub fn blink_animation_timing(
    started: f64,
    on_secs: f64,
    off_secs: f64,
    epoch: f64,
    media_now: f64,
) -> Option<(f64, f64, f64, f64)> {
    let period = on_secs + off_secs;
    if !(started.is_finite()
        && on_secs.is_finite()
        && off_secs.is_finite()
        && on_secs > 0.0
        && off_secs > 0.0
        && period.is_finite()
        && period > 0.0
        && epoch.is_finite()
        && media_now.is_finite())
    {
        return None;
    }
    let timeout = rune_core::runtime_pods::caret_blink::idle_timeout_secs();
    let begin_time = epoch + started;
    if timeout <= 0.0 || media_now >= begin_time + timeout {
        return None;
    }
    let on_frac = (on_secs / period).clamp(0.0, 1.0);
    Some((begin_time, period, on_frac, timeout))
}

fn build_blink_animation(
    started: f64,
    on_secs: f64,
    off_secs: f64,
    epoch: f64,
    media_now: f64,
) -> Option<Retained<AnyObject>> {
    let (begin_time, period, on_frac, repeat_duration) =
        blink_animation_timing(started, on_secs, off_secs, epoch, media_now)?;
    let anim_cls = lookup_class(c"CAKeyframeAnimation")?;
    let key_times = [NSNumber::new_f64(0.0), NSNumber::new_f64(on_frac), NSNumber::new_f64(1.0)];
    let values = [NSNumber::new_f32(1.0), NSNumber::new_f32(0.0)];
    let kt_ptrs = key_times.each_ref().map(|n| n.as_ptr().cast_const().cast::<AnyObject>());
    let val_ptrs = values.each_ref().map(|n| n.as_ptr().cast_const().cast::<AnyObject>());
    // SAFETY: `key_times` and `values` stay alive and hold valid non-null `NSNumber` pointers.
    let (kt_arr, val_arr) = unsafe { (NSArray::from_ptrs(&kt_ptrs), NSArray::from_ptrs(&val_ptrs)) };
    let key_path = NSString::from_str("opacity");
    // SAFETY: QuartzCore calls on the main thread with live Foundation objects and constant strings;
    // `animationWithKeyPath:` returns a `+0` autoreleased `CAKeyframeAnimation`.
    unsafe {
        let raw: *mut AnyObject = msg_send![anim_cls, animationWithKeyPath: key_path.as_objc_ptr()];
        let anim = Retained::retain_raw(raw)?;
        let (): () = msg_send![&*anim, setKeyTimes: kt_arr.as_ptr()];
        let (): () = msg_send![&*anim, setValues: val_arr.as_ptr()];
        let (): () = msg_send![&*anim, setDuration: period];
        let (): () = msg_send![&*anim, setRepeatDuration: repeat_duration];
        let (): () = msg_send![&*anim, setBeginTime: begin_time];
        let (): () = msg_send![&*anim, setRemovedOnCompletion: YES];
        if !kCAAnimationDiscrete.is_null() {
            let (): () = msg_send![&*anim, setCalculationMode: kCAAnimationDiscrete];
        }
        if !kCAFillModeBackwards.is_null() {
            let (): () = msg_send![&*anim, setFillMode: kCAFillModeBackwards];
        }
        Some(anim)
    }
}

#[derive(Clone, Debug)]
struct AppliedCaret {
    id: NodeId,
    ordinal: u16,
    clip_pt: [f64; 4],
    bar_pt: [f64; 4],
    radius_pt: f64,
    scale: f64,
    rgba: [f32; 4],
    color_space: BackgroundColorSpace,
    opacity: f32,
    started_bits: u64,
    on_bits: u64,
    off_bits: u64,
    epoch_gen: u64,
}

impl PartialEq for AppliedCaret {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.ordinal == other.ordinal
            && self.clip_pt.map(f64::to_bits) == other.clip_pt.map(f64::to_bits)
            && self.bar_pt.map(f64::to_bits) == other.bar_pt.map(f64::to_bits)
            && self.radius_pt.to_bits() == other.radius_pt.to_bits()
            && self.scale.to_bits() == other.scale.to_bits()
            && self.rgba.map(f32::to_bits) == other.rgba.map(f32::to_bits)
            && self.color_space == other.color_space
            && self.opacity.to_bits() == other.opacity.to_bits()
            && self.started_bits == other.started_bits
            && self.on_bits == other.on_bits
            && self.off_bits == other.off_bits
            && self.epoch_gen == other.epoch_gen
    }
}

impl Eq for AppliedCaret {}

impl AppliedCaret {
    fn from_draw(draw: &HostCaretDraw, scale: f32, color: DotCycleColorConfig, epoch_gen: u64) -> Self {
        let s = f64::from(scale.max(1e-3));
        let (rect_pt, clip_pt, radius_pt) = draw.points(scale);
        let bar_pt = [rect_pt[0] - clip_pt[0], rect_pt[1] - clip_pt[1], rect_pt[2], rect_pt[3]];
        let opacity = if draw.opacity.is_finite() { draw.opacity.clamp(0.0, 1.0) } else { 0.0 };
        Self {
            id: draw.id,
            ordinal: draw.ordinal,
            clip_pt,
            bar_pt,
            radius_pt,
            scale: s,
            rgba: background::linear_color_to_srgb(draw.color, color.wide_color),
            color_space: BackgroundColorSpace::resolve(color.color_space, color.wide_color),
            opacity: if opacity == 0.0 { 0.0 } else { opacity },
            started_bits: draw.started.to_bits(),
            on_bits: draw.on_secs.to_bits(),
            off_bits: draw.off_secs.to_bits(),
            epoch_gen,
        }
    }

    fn matches_draw(&self, draw: &HostCaretDraw, scale: f32, color: DotCycleColorConfig) -> bool {
        *self == Self::from_draw(draw, scale, color, self.epoch_gen)
    }

    fn timing_eq(&self, other: &Self) -> bool {
        self.started_bits == other.started_bits
            && self.on_bits == other.on_bits
            && self.off_bits == other.off_bits
            && self.epoch_gen == other.epoch_gen
    }
}

struct CaretSlot {
    id: NodeId,
    ordinal: u16,
    clip_layer: Retained<AnyObject>,
    bar_layer: Retained<AnyObject>,
    applied: AppliedCaret,
}

impl CaretSlot {
    fn detach(&self) {
        // SAFETY: `clip_layer` and `bar_layer` are live owned `CALayer`s on the main thread.
        unsafe {
            let _: () = msg_send![&*self.bar_layer, removeAllAnimations];
            let _: () = msg_send![&*self.bar_layer, removeFromSuperlayer];
            let _: () = msg_send![&*self.clip_layer, removeFromSuperlayer];
        }
    }
}

fn install_animation(bar: &AnyObject, a: &AppliedCaret, epoch: f64, media_now: f64) {
    let key = NSString::from_str(ANIMATION_KEY);
    // SAFETY: `bar` is a live `CALayer` on the main thread; `key` is a live `NSString`.
    unsafe {
        if let Some(anim) = build_blink_animation(
            f64::from_bits(a.started_bits),
            f64::from_bits(a.on_bits),
            f64::from_bits(a.off_bits),
            epoch,
            media_now,
        ) {
            let (): () = msg_send![bar, addAnimation: anim.as_ptr(), forKey: key.as_objc_ptr()];
        } else {
            let (): () = msg_send![bar, removeAnimationForKey: key.as_objc_ptr()];
        }
    }
}

fn create_slot(host: &AnyObject, a: &AppliedCaret, epoch: f64, media_now: f64) -> Option<CaretSlot> {
    // SAFETY: main-thread `CALayer` allocation and attachment inside an open `CATransaction`.
    unsafe {
        let clip_layer = new_layer(a.scale)?;
        let bar_layer = new_layer(a.scale)?;
        let (): () = msg_send![&*clip_layer, setMasksToBounds: YES];
        let (): () = msg_send![&*clip_layer, setFrame: cg_rect(a.clip_pt)];
        let (): () = msg_send![&*clip_layer, setOpacity: a.opacity];
        let (): () = msg_send![&*bar_layer, setFrame: cg_rect(a.bar_pt)];
        let (): () = msg_send![&*bar_layer, setOpacity: 1.0_f32];
        let (): () = msg_send![&*bar_layer, setCornerRadius: a.radius_pt as CGFloat];
        if !kCACornerCurveCircular.is_null() {
            let (): () = msg_send![&*bar_layer, setCornerCurve: kCACornerCurveCircular];
        }
        set_layer_color(&bar_layer, a.rgba, a.color_space);
        install_animation(&bar_layer, a, epoch, media_now);
        let (): () = msg_send![&*clip_layer, addSublayer: bar_layer.as_ptr()];
        let (): () = msg_send![host, addSublayer: clip_layer.as_ptr()];
        Some(CaretSlot { id: a.id, ordinal: a.ordinal, clip_layer, bar_layer, applied: a.clone() })
    }
}

fn update_slot(slot: &mut CaretSlot, a: &AppliedCaret, epoch: f64, media_now: f64) {
    if slot.applied == *a { return; }
    // SAFETY: `clip_layer` and `bar_layer` are live `CALayer`s updated inside an open `CATransaction`.
    unsafe {
        if slot.applied.scale.to_bits() != a.scale.to_bits() {
            let (): () = msg_send![&*slot.clip_layer, setContentsScale: a.scale as CGFloat];
            let (): () = msg_send![&*slot.bar_layer, setContentsScale: a.scale as CGFloat];
        }
        if slot.applied.clip_pt.map(f64::to_bits) != a.clip_pt.map(f64::to_bits) {
            let (): () = msg_send![&*slot.clip_layer, setFrame: cg_rect(a.clip_pt)];
        }
        if slot.applied.opacity.to_bits() != a.opacity.to_bits() {
            let (): () = msg_send![&*slot.clip_layer, setOpacity: a.opacity];
        }
        if slot.applied.bar_pt.map(f64::to_bits) != a.bar_pt.map(f64::to_bits) {
            let (): () = msg_send![&*slot.bar_layer, setFrame: cg_rect(a.bar_pt)];
        }
        if slot.applied.radius_pt.to_bits() != a.radius_pt.to_bits() {
            let (): () = msg_send![&*slot.bar_layer, setCornerRadius: a.radius_pt as CGFloat];
        }
        if slot.applied.rgba.map(f32::to_bits) != a.rgba.map(f32::to_bits)
            || slot.applied.color_space != a.color_space
        {
            set_layer_color(&slot.bar_layer, a.rgba, a.color_space);
        }
        if !slot.applied.timing_eq(a) {
            install_animation(&slot.bar_layer, a, epoch, media_now);
        }
    }
    slot.applied = a.clone();
}

/// Per-window macOS Core Animation host for unobstructed hard-blinking text carets.
#[doc(hidden)] pub struct CaretLayers {
    root_layer: Option<Retained<AnyObject>>,
    host_layer: Option<Retained<AnyObject>>,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    slots: Vec<CaretSlot>,
    clock_epoch: Option<f64>,
    epoch_gen: u64,
    setup_failed: bool,
}

impl CaretLayers {
    #[doc(hidden)] pub fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            root_layer: None,
            host_layer: None,
            metal: None,
            flag,
            slots: Vec::new(),
            clock_epoch: None,
            epoch_gen: 0,
            setup_failed: false,
        }
    }

    /// True after a native `CALayer` / `CAMetalLayer` lookup or allocation failed for a non-empty
    /// caret draw; callers fall back to GPU caret painting until [`Self::detach_all`] resets it.
    #[inline]
    #[doc(hidden)] pub fn setup_failed(&self) -> bool { self.setup_failed }

    fn update_flag(&self, f: impl FnOnce(&mut PresentFlag) -> Option<bool>) -> Option<bool> {
        let mut flag = self.flag.get();
        let out = f(&mut flag);
        self.flag.set(flag);
        out
    }

    #[doc(hidden)] pub fn matches(&self, draws: &[HostCaretDraw], scale: f32, color: DotCycleColorConfig) -> bool {
        self.slots.len() == draws.len()
            && self.slots.iter().zip(draws).all(|(slot, draw)| slot.applied.matches_draw(draw, scale, color))
    }

    #[doc(hidden)] pub fn requires_sync(&self) -> bool {
        self.flag.get().written()
    }

    #[doc(hidden)] pub fn requires_quiet_sync(
        &self,
        draws: &[HostCaretDraw],
        scale: f32,
        color: DotCycleColorConfig,
        ignore_live_resize: bool,
    ) -> bool {
        if !ignore_live_resize {
            return self.requires_sync();
        }
        self.flag.get().has_non_live_window_transaction() || !self.matches(draws, scale, color)
    }

    #[doc(hidden)] pub fn update_draws(
        &mut self,
        draws: &[HostCaretDraw],
        scale: f32,
        color: DotCycleColorConfig,
        window: &winit::window::Window,
        surface: &rune_gpu::Surface<'_>,
    ) -> bool {
        if self.setup_failed || self.matches(draws, scale, color) {
            if let Some(on) = self.update_flag(|f| f.carets(false)) {
                crate::platform::macos::present_with_transaction(surface, on);
            }
            return false;
        }
        if self.root_layer.is_none() && !draws.is_empty() {
            let Some(view) = super::geometry::rune_content_view(window) else {
                self.setup_failed = true;
                return false;
            };
            view.set_wants_layer(true);
            // SAFETY: `view` is a live layer-backed `NSView` on the main thread; `layer` is `+0`.
            let root_raw: *mut AnyObject = unsafe { msg_send![&*view, layer] };
            // SAFETY: `root_raw` is null or a live `CALayer`.
            let Some(root) = (unsafe { Retained::retain_raw(root_raw) }) else {
                self.setup_failed = true;
                return false;
            };
            self.root_layer = Some(root);
        }
        if self.metal.is_none() {
            self.metal = crate::gpu::with_layer(surface, |layer| {
                // SAFETY: `layer` is a live `CAMetalLayer` borrowed for the closure duration.
                unsafe { Retained::retain_raw(ptr::from_ref(layer).cast_mut()) }
            })
            .flatten();
            if self.metal.is_none() && !draws.is_empty() {
                self.setup_failed = true;
                return false;
            }
        }
        if let Some(on) = self.update_flag(|f| f.carets(true)) {
            crate::platform::macos::present_with_transaction(surface, on);
            return on;
        }
        false
    }

    #[doc(hidden)] pub fn present(
        &mut self,
        draws: &[HostCaretDraw],
        scale: f32,
        color: DotCycleColorConfig,
        rt_clock: f64,
        present: impl FnOnce(),
    ) {
        if self.setup_failed || self.matches(draws, scale, color) {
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
        if let Some(on) = self.update_flag(|f| f.carets(false))
            && let Some(metal) = self.metal.as_deref()
        {
            // SAFETY: `metal` is a live retained `CAMetalLayer` on the main thread.
            unsafe { let (): () = msg_send![metal, setPresentsWithTransaction: objc_bool(on)]; }
        }
    }

    fn detach_host_layer(&mut self) {
        if let Some(host) = self.host_layer.take() {
            // SAFETY: `host` is our own live `CALayer` on the main thread.
            unsafe { let (): () = msg_send![&*host, removeFromSuperlayer]; }
        }
    }

    #[doc(hidden)] pub fn clear(&mut self) {
        if self.slots.is_empty() && self.host_layer.is_none() { return; }
        if NSThread::is_main_thread() {
            let mut tx = Transaction::begin();
            for slot in self.slots.drain(..) { slot.detach(); }
            self.detach_host_layer();
            tx.commit();
        } else {
            self.slots.clear();
            self.host_layer = None;
        }
    }

    #[doc(hidden)] pub fn detach_all(&mut self) {
        if NSThread::is_main_thread() {
            let mut tx = Transaction::begin();
            for slot in self.slots.drain(..) { slot.detach(); }
            self.detach_host_layer();
            tx.commit();
            self.release_present_flag();
        } else {
            self.slots.clear();
            self.host_layer = None;
            let _ = self.update_flag(|f| f.carets(false));
        }
        self.root_layer = None;
        self.metal = None;
        self.clock_epoch = None;
        self.setup_failed = false;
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
        if !NSThread::is_main_thread() { return None; }
        let root = self.root_layer.clone()?;
        if self.host_layer.is_none() {
            // SAFETY: main thread verified above; `root` is a live `CALayer`.
            unsafe {
                let host = new_layer(scale)?;
                let bounds: CGRect = msg_send![&*root, bounds];
                let root_flipped: BOOL = msg_send![&*root, contentsAreFlipped];
                let (): () = msg_send![&*host, setGeometryFlipped: objc_bool(!from_objc_bool(root_flipped))];
                let (): () = msg_send![&*host, setMasksToBounds: NO];
                let (): () = msg_send![&*host, setFrame: bounds];
                let (): () = msg_send![&*host, setZPosition: HOST_Z_POSITION];
                let (): () = msg_send![&*host, setAutoresizingMask: 18u32];
                let (): () = msg_send![&*root, addSublayer: host.as_ptr()];
                self.host_layer = Some(host);
            }
        }
        let host = self.host_layer.clone()?;
        // SAFETY: main thread; keep host orientation, attachment, bounds, scale, and zPosition synced.
        unsafe {
            let root_flipped: BOOL = msg_send![&*root, contentsAreFlipped];
            let want_flipped = !from_objc_bool(root_flipped);
            let cur_flipped: BOOL = msg_send![&*host, isGeometryFlipped];
            if from_objc_bool(cur_flipped) != want_flipped {
                let (): () = msg_send![&*host, setGeometryFlipped: objc_bool(want_flipped)];
            }
            let host_super: *mut AnyObject = msg_send![&*host, superlayer];
            if host_super != root.as_ptr() {
                let (): () = msg_send![&*root, addSublayer: host.as_ptr()];
            }
            let bounds: CGRect = msg_send![&*root, bounds];
            let frame: CGRect = msg_send![&*host, frame];
            if !cg_rect_eq(frame, bounds) { let (): () = msg_send![&*host, setFrame: bounds]; }
            let (): () = msg_send![&*host, setContentsScale: scale as CGFloat];
            let (): () = msg_send![&*host, setZPosition: HOST_Z_POSITION];
        }
        Some(host)
    }

    fn sync_draws_at(
        &mut self,
        draws: &[HostCaretDraw],
        scale: f32,
        color: DotCycleColorConfig,
        rt_clock: f64,
        media_now: f64,
    ) {
        if draws.is_empty() {
            for slot in self.slots.drain(..) { slot.detach(); }
            self.detach_host_layer();
            return;
        }
        let scale_f64 = f64::from(scale.max(1e-3));
        let Some(host) = self.ensure_host(scale_f64) else {
            self.setup_failed = true;
            if NSThread::is_main_thread() {
                for slot in self.slots.drain(..) { slot.detach(); }
                self.detach_host_layer();
            } else {
                self.slots.clear();
                self.host_layer = None;
            }
            return;
        };
        let (epoch, epoch_gen) = self.resolve_epoch(media_now, rt_clock);
        let mut old_slots = std::mem::take(&mut self.slots);
        let mut next_slots = Vec::with_capacity(draws.len());
        for draw in draws {
            let desired = AppliedCaret::from_draw(draw, scale, color, epoch_gen);
            if let Some(pos) = old_slots.iter().position(|s| s.id == draw.id && s.ordinal == draw.ordinal) {
                let mut slot = old_slots.swap_remove(pos);
                update_slot(&mut slot, &desired, epoch, media_now);
                next_slots.push(slot);
            } else if let Some(slot) = create_slot(&host, &desired, epoch, media_now) {
                next_slots.push(slot);
            } else {
                self.setup_failed = true;
                for slot in next_slots { slot.detach(); }
                for leftover in old_slots { leftover.detach(); }
                self.detach_host_layer();
                return;
            }
        }
        for leftover in old_slots { leftover.detach(); }
        self.slots = next_slots;
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn slot_count(&self) -> usize { self.slots.len() }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn host_layer_for_test(&self) -> Option<&AnyObject> {
        self.host_layer.as_deref()
    }

    #[cfg(any(test, feature = "test-hooks"))]
    #[doc(hidden)] pub fn sync_into_root_layer_for_test(
        &mut self,
        root_layer: &AnyObject,
        draws: &[HostCaretDraw],
        scale: f32,
        color: DotCycleColorConfig,
        rt_clock: f64,
        media_now: f64,
    ) {
        if self.root_layer.is_none() {
            // SAFETY: test passes a live `CALayer` on the main thread.
            self.root_layer = unsafe { Retained::retain_raw(ptr::from_ref(root_layer).cast_mut()) };
        }
        let mut tx = Transaction::begin();
        self.sync_draws_at(draws, scale, color, rt_clock, media_now);
        tx.commit();
    }
}

impl Drop for CaretLayers {
    fn drop(&mut self) { self.detach_all(); }
}
