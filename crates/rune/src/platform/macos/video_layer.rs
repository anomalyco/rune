//! macOS Core Animation host for stationary `IOSurface`-backed [`NativeSurface`] elements.
//!
//! Each eligible surface mounts a `clip CALayer -> image CALayer` pair inside a flipped
//! `CALayer` host sitting at `zPosition = 0.5` (above `RuneMaterialHost`'s `0.0` and strictly
//! below `CAMetalLayer`'s `1.0`). While stationary and unobstructed by isolated layers, Rune
//! punches its exact SDF coverage (`radii`, `clip`, `fade`) out of `CAMetalLayer` (`PUNCH` blend),
//! so every Rune overlay painted after it (selection outlines, handles, guides, Cover banner,
//! scrims, menus, dialogs, rounded borders) stays above the video in `CAMetalLayer` by
//! construction.
//!
//! Once layered, new `IOSurface` frames update `image_layer.contents` directly inside an
//! action-disabled `CATransaction` with zero `CAMetalLayer` redraws, zero `nextDrawable()` calls,
//! and zero Metal command buffers — even at 5K Retina (> 32 MiB) where partial redraw is off.
//! Retired `PixelBuffer`s stay retained until `IOSurfaceIsInUse` clears so the producer never
//! overwrites a surface WindowServer is still scanning out.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Duration;

use objc2::msg_send;
use objc2::rc::Retained;
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use objc2_foundation::{NSDictionary, NSString, ns_string};
use rune_media::native_surface::macos::PixelBuffer;
use rune_media::native_surface::{ColorGamut, ImageFilter, Orient, SurfaceDraw, Transfer, place};

use crate::MacColorSpace;
use crate::system_material::{CONTENT_LAYER_Z_POSITION, PresentFlag};
use crate::time::Instant;

/// Strictly above `RuneMaterialHost` (`0.0`) and strictly below `CAMetalLayer` (`1.0`).
const HOST_Z_POSITION: CGFloat = 0.5;

/// How long no surface wants a layer before `CAMetalLayer` returns from `PostMultiplied` to `Opaque`.
const OPAQUE_AFTER: Duration = Duration::from_secs(2);

/// Delay before checking retired `PixelBuffer`s when no new frames arrive (still scene).
const REAP_POLL: Duration = Duration::from_millis(35);

/// Fallback ceiling for releasing a retired `PixelBuffer` on headless/occluded displays where
/// WindowServer may never clear `IOSurfaceIsInUse` on its own.
const REAP_FALLBACK: Duration = Duration::from_millis(250);

#[link(name = "QuartzCore", kind = "framework")]
unsafe extern "C" {
    static kCAGravityResize: &'static AnyObject;
    static kCAFilterLinear: &'static AnyObject;
    static kCAFilterNearest: &'static AnyObject;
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

/// Whether macOS Core Animation video layers are enabled (`RUNE_VIDEO_LAYER != "0"`).
pub(crate) fn enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("RUNE_VIDEO_LAYER").is_none_or(|v| v != "0"))
}

/// Pure placement signature; matching two frames running proves the surface held still.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    image: [f32; 4],
    node: [f32; 4],
    radii: [f32; 4],
    clip: [f32; 4],
    fade: [u32; 4],
    opacity: f32,
    filter: ImageFilter,
    scale: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Drawn,
    Layered,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Opaque {
    #[default]
    Idle,
    At(Instant),
    Owed,
}

struct LayerNodes {
    clip_layer: Retained<AnyObject>,
    image_layer: Retained<AnyObject>,
    applied_clip: [f64; 4],
    applied_image: [f64; 4],
    applied_filter: ImageFilter,
    applied_scale: f64,
}

impl LayerNodes {
    fn detach(&self) {
        // SAFETY: `image_layer` and `clip_layer` are live `CALayer`s on the main thread.
        unsafe {
            let _: () = msg_send![&*self.image_layer, setContents: std::ptr::null::<AnyObject>()];
            let _: () = msg_send![&*self.image_layer, removeFromSuperlayer];
            let _: () = msg_send![&*self.clip_layer, removeFromSuperlayer];
        }
    }
}

struct RetiredFrame {
    pb: PixelBuffer,
    retired_at: Instant,
}

struct Entry {
    key: usize,
    phase: Phase,
    last: Option<Place>,
    desired_frame_id: Option<u64>,
    desired_pb: Option<PixelBuffer>,
    shown_frame_id: Option<u64>,
    showing: Option<PixelBuffer>,
    retired: VecDeque<RetiredFrame>,
    nodes: Option<LayerNodes>,
    order: usize,
}

impl Entry {
    fn reap_retired(&mut self, now: Instant, keep_latest: bool) {
        let min_len = usize::from(keep_latest);
        while self.retired.len() > min_len {
            let can_drop = self.retired.front().is_some_and(|r| {
                !r.pb.io_surface_is_in_use()
                    || now.saturating_duration_since(r.retired_at) >= REAP_FALLBACK
            });
            if can_drop {
                self.retired.pop_front();
            } else {
                break;
            }
        }
    }

    fn detach(&mut self) {
        if let Some(nodes) = self.nodes.take() {
            nodes.detach();
        }
        self.shown_frame_id = None;
        self.desired_frame_id = None;
        self.desired_pb = None;
        self.showing = None;
        self.retired.clear();
    }
}

/// Outcome of `MacVideoLayers::try_fast_update` (before acquiring a `CAMetalDrawable`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FastUpdate {
    /// No layered surface changed its frame.
    Unchanged,
    /// One or more layered surfaces updated `CALayer.contents` directly in Core Animation.
    Updated,
    /// A layered surface changed dimensions/format/eligibility; draw a normal `CAMetalLayer` frame.
    NeedsDraw,
}

struct Transaction(Option<&'static AnyClass>);
impl Transaction {
    fn begin() -> Self {
        let cls = AnyClass::get(c"CATransaction");
        if let Some(t) = cls {
            // SAFETY: main-thread CATransaction class methods, balanced by `commit`.
            unsafe {
                let _: () = msg_send![t, begin];
                let _: () = msg_send![t, setDisableActions: Bool::YES];
            }
        }
        Self(cls)
    }
    fn commit(&mut self) {
        if let Some(t) = self.0.take() {
            // SAFETY: closes the transaction `begin` opened.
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

unsafe fn disable_layer_actions(layer: &AnyObject) {
    let Some(null_cls) = AnyClass::get(c"NSNull") else {
        return;
    };
    // SAFETY: `+[NSNull null]` returns the singleton; `setActions:` takes an `NSDictionary`.
    unsafe {
        let null: *const AnyObject = msg_send![null_cls, null];
        if let Some(null) = null.as_ref() {
            let keys: [&NSString; 14] = [
                ns_string!("bounds"),
                ns_string!("position"),
                ns_string!("frame"),
                ns_string!("contents"),
                ns_string!("contentsGravity"),
                ns_string!("contentsScale"),
                ns_string!("cornerRadius"),
                ns_string!("cornerCurve"),
                ns_string!("masksToBounds"),
                ns_string!("hidden"),
                ns_string!("sublayers"),
                ns_string!("zPosition"),
                ns_string!("magnificationFilter"),
                ns_string!("minificationFilter"),
            ];
            let actions = NSDictionary::from_slices(&keys, &[null; 14]);
            let _: () = msg_send![layer, setActions: &*actions];
        }
    }
}

unsafe fn new_layer(scale: f64) -> Option<Retained<AnyObject>> {
    let cls = AnyClass::get(c"CALayer")?;
    // SAFETY: `+[CALayer new]` returns a retained `CALayer` on the main thread.
    let layer: Option<Retained<AnyObject>> = unsafe { msg_send![cls, new] };
    let layer = layer?;
    // SAFETY: `layer` is a live `CALayer` created on the main thread.
    unsafe {
        disable_layer_actions(&layer);
        let _: () = msg_send![&*layer, setContentsScale: scale as CGFloat];
    }
    Some(layer)
}

fn tag_iosurface_colorspace(pb: &PixelBuffer, color_space: MacColorSpace) {
    if color_space == MacColorSpace::Srgb {
        pb.tag_io_surface_srgb();
    }
}

fn drawn_multiple_times(draws: &[SurfaceDraw], key: usize) -> bool {
    draws.iter().filter(|d| d.surface.key() == key).count() > 1
}

/// Checks if `d` is eligible for zero-redraw macOS `CALayer` offload, returning its live frame.
fn layerable_frame(
    d: &SurfaceDraw,
    isolated: bool,
    duplicate: bool,
    fixed_alpha: bool,
) -> Option<(u64, PixelBuffer, [u32; 2])> {
    if isolated || duplicate {
        return None;
    }
    if d.invert_colors() || (d.opacity - 1.0).abs() > 1e-4 || d.fade != [0; 4] {
        return None;
    }
    // On a transparent window, rounded corners have no opaque background in `CAMetalLayer` to
    // cover the `CALayer`'s square corners, so leave rounded transparent surfaces to the shader.
    if fixed_alpha && d.radii != [0.0; 4] {
        return None;
    }
    if d.rect[2] <= 0.0 || d.rect[3] <= 0.0 {
        return None;
    }
    let (frame_id, pb, size, color, orient, mirrored) = d.surface.macos_layer_frame()?;
    if orient != Orient::UP
        || mirrored
        || color.transfer != Transfer::Srgb
        || color.gamut != ColorGamut::Srgb
        || !pb.has_io_surface()
    {
        return None;
    }
    Some((frame_id, pb, size))
}

fn compute_rects(place: &Place) -> ([f64; 4], [f64; 4]) {
    let s = f64::from(place.scale.max(1e-3));
    let [nx, ny, nw, nh] = place.node.map(f64::from);
    let [cx0, cy0, cx1, cy1] = place.clip.map(f64::from);
    let x0 = nx.max(cx0);
    let y0 = ny.max(cy0);
    let x1 = (nx + nw).min(cx1);
    let y1 = (ny + nh).min(cy1);
    let clip_pt = [
        x0 / s,
        y0 / s,
        (x1 - x0).max(0.0) / s,
        (y1 - y0).max(0.0) / s,
    ];
    let [ix, iy, iw, ih] = place.image.map(f64::from);
    let img_rel_pt = [
        (ix - x0) / s,
        (iy - y0) / s,
        iw.max(0.0) / s,
        ih.max(0.0) / s,
    ];
    (clip_pt, img_rel_pt)
}

/// Per-window macOS Core Animation video-layer host.
pub(crate) struct MacVideoLayers {
    root_layer: Option<Retained<AnyObject>>,
    host_layer: Option<Retained<AnyObject>>,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    entries: Vec<Entry>,
    /// Nodes removed in `prepare_frame` waiting to detach atomically inside `present()`'s
    /// `CATransaction` alongside the un-punched `CAMetalLayer` frame (prevents 1-frame flashes).
    pending_detach: Vec<LayerNodes>,
    punched: Vec<usize>,
    again: bool,
    pending_alpha: Option<bool>,
    opaque: Opaque,
    alpha_refused: bool,
    sync_needed: bool,
    display_dirty: bool,
    applied_host_bounds: Option<CGRect>,
    applied_host_scale: f64,
    applied_metal_z: bool,
    last_reap_due: Option<Instant>,
}

impl MacVideoLayers {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            root_layer: None,
            host_layer: None,
            metal: None,
            flag,
            entries: Vec::new(),
            pending_detach: Vec::new(),
            punched: Vec::new(),
            again: false,
            pending_alpha: None,
            opaque: Opaque::Idle,
            alpha_refused: false,
            sync_needed: false,
            display_dirty: false,
            applied_host_bounds: None,
            applied_host_scale: 0.0,
            applied_metal_z: false,
            last_reap_due: None,
        }
    }

    fn update_flag(&self, on: bool) -> Option<bool> {
        let mut f = self.flag.get();
        let out = f.video_layers(on);
        self.flag.set(f);
        out
    }

    pub(crate) fn requires_sync(&self) -> bool {
        self.sync_needed || self.flag.get().written()
    }

    pub(crate) fn has_layered(&self) -> bool {
        self.entries.iter().any(|e| e.phase == Phase::Layered)
    }

    pub(crate) fn has_host_layer(&self) -> bool {
        self.host_layer.is_some() || !self.entries.is_empty() || !self.pending_detach.is_empty()
    }

    pub(crate) fn is_layered(&self, key: usize) -> bool {
        self.entries
            .iter()
            .any(|e| e.key == key && e.phase == Phase::Layered)
    }

    pub(crate) fn punched_keys(&self) -> Vec<usize> {
        self.punched.clone()
    }

    pub(crate) fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    pub(crate) fn needs_frame(&self) -> bool {
        self.pending_alpha.is_some() || self.opaque == Opaque::Owed || self.display_dirty
    }

    /// Marks the host layer hierarchy dirty after a display topology/profile/move change so the
    /// next frame re-verifies bounds, scale, z-ordering, and color-space attachment.
    pub(crate) fn invalidate_display(&mut self) {
        self.applied_host_bounds = None;
        self.applied_host_scale = 0.0;
        self.applied_metal_z = false;
        if self.has_host_layer() {
            self.display_dirty = true;
        }
    }

    pub(crate) fn take_alpha(&mut self) -> Option<bool> {
        self.pending_alpha.take()
    }

    pub(crate) fn alpha_failed(&mut self, premultiplied: bool) {
        if premultiplied {
            self.alpha_refused = true;
        }
    }

    pub(crate) fn opaque_deadline(&self) -> Option<Instant> {
        let op = match self.opaque {
            Opaque::At(at) => Some(at),
            _ => None,
        };
        match (op, self.last_reap_due) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    pub(crate) fn opaque_due(&mut self, now: Instant) -> bool {
        if self.last_reap_due.is_some_and(|at| at <= now) {
            self.reap_all(now, false);
        }
        if let Opaque::At(at) = self.opaque
            && at <= now
        {
            self.opaque = Opaque::Owed;
            return true;
        }
        false
    }

    pub(crate) fn reap_all(&mut self, now: Instant, keep_latest: bool) {
        let mut any_retired = false;
        for e in &mut self.entries {
            e.reap_retired(now, keep_latest);
            any_retired |= !e.retired.is_empty();
        }
        self.last_reap_due = any_retired.then(|| now + REAP_POLL);
    }

    /// Evaluates each drawn surface in `post_step_check_inner` (before GPU render), deciding
    /// which surfaces will be punched out of `CAMetalLayer` and shown on their own `CALayer`
    /// underneath. Returns `true` when `presentsWithTransaction` just turned on and the current
    /// drawable must be reacquired so the punch and layer attach/detach land in one transaction.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_frame(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[crate::render::Instance],
        scale: f32,
        premultiplied: bool,
        punch_ready: bool,
        fixed_alpha: bool,
        wide_color: bool,
        color_space: MacColorSpace,
        capturing: bool,
        live_resize: bool,
        window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
    ) -> bool {
        self.punched.clear();
        self.again = false;
        let on = enabled()
            && !wide_color
            && color_space == MacColorSpace::Srgb
            && !capturing
            && !self.alpha_refused;
        let window_ready = on && premultiplied && punch_ready && !live_resize;
        let isolated_now = crate::render::isolated_surfaces(draws, instances);
        let mut wanted = false;
        let mut kept = Vec::with_capacity(draws.len());
        let mut topology_or_geom_changed = std::mem::take(&mut self.display_dirty);

        for (draw_index, d) in draws.iter().enumerate() {
            let key = d.surface.key();
            if kept.contains(&key) {
                continue;
            }
            kept.push(key);
            let isolated = isolated_now.get(draw_index).copied().unwrap_or(true);
            let duplicate = drawn_multiple_times(draws, key);
            let frame = if on && !live_resize {
                layerable_frame(d, isolated, duplicate, fixed_alpha)
            } else {
                None
            };
            let entry = match self.entries.iter().position(|e| e.key == key) {
                Some(i) => &mut self.entries[i],
                None => {
                    self.entries.push(Entry {
                        key,
                        phase: Phase::Drawn,
                        last: None,
                        desired_frame_id: None,
                        desired_pb: None,
                        shown_frame_id: None,
                        showing: None,
                        retired: VecDeque::new(),
                        nodes: None,
                        order: draw_index,
                    });
                    self.entries.last_mut().unwrap()
                }
            };
            if entry.order != draw_index && entry.phase == Phase::Layered {
                topology_or_geom_changed = true;
            }
            entry.order = draw_index;

            let Some((frame_id, pb, size)) = frame else {
                if entry.phase == Phase::Layered || entry.nodes.is_some() {
                    entry.phase = Phase::Drawn;
                    topology_or_geom_changed = true;
                }
                entry.last = None;
                entry.desired_frame_id = None;
                entry.desired_pb = None;
                continue;
            };

            let image = place::image_rect(d.rect, size, d.fit, d.place);
            let here = Place {
                image,
                node: d.rect,
                radii: d.radii,
                clip: d.clip,
                fade: d.fade,
                opacity: d.opacity,
                filter: d.filter,
                scale,
            };
            let still = entry.last == Some(here);
            entry.last = Some(here);
            wanted = true;

            if still && window_ready {
                if entry.phase != Phase::Layered {
                    entry.phase = Phase::Layered;
                    topology_or_geom_changed = true;
                }
                entry.desired_frame_id = Some(frame_id);
                entry.desired_pb = Some(pb);
                self.punched.push(key);
            } else {
                if entry.phase == Phase::Layered || entry.nodes.is_some() {
                    entry.phase = Phase::Drawn;
                    topology_or_geom_changed = true;
                }
                entry.desired_frame_id = None;
                entry.desired_pb = None;
                if on && !live_resize && (!still || !premultiplied || !punch_ready) {
                    self.again = true;
                }
            }
        }

        // Queue removed entries' nodes to detach atomically in `present()`'s `CATransaction`.
        let mut i = 0;
        while i < self.entries.len() {
            if !kept.contains(&self.entries[i].key) {
                let mut removed = self.entries.swap_remove(i);
                if removed.phase == Phase::Layered || removed.nodes.is_some() {
                    topology_or_geom_changed = true;
                }
                if let Some(nodes) = removed.nodes.take() {
                    self.pending_detach.push(nodes);
                }
            } else {
                i += 1;
            }
        }

        if self.punched.is_empty() && self.host_layer.is_some() {
            topology_or_geom_changed = true;
        }

        // Request `PostMultiplied` alpha when a surface wants a layer; schedule return to `Opaque`
        // after `OPAQUE_AFTER` once no surface wants one.
        let now = crate::time::now();
        if wanted {
            self.opaque = Opaque::Idle;
            if !premultiplied && !fixed_alpha && !self.alpha_refused {
                self.pending_alpha = Some(true);
                self.again = true;
            }
        } else if premultiplied && !fixed_alpha {
            match self.opaque {
                Opaque::Idle => {
                    self.opaque = Opaque::At(now + OPAQUE_AFTER);
                }
                Opaque::At(at) if at <= now => {
                    self.opaque = Opaque::Idle;
                    self.pending_alpha = Some(false);
                }
                Opaque::At(_) => {}
                Opaque::Owed => {
                    self.opaque = Opaque::Idle;
                    self.pending_alpha = Some(false);
                }
            }
        } else {
            self.opaque = Opaque::Idle;
        }

        // Bind Metal layer and its parent `root_layer` lazily on first layered promotion.
        if !self.punched.is_empty() {
            if self.metal.is_none() {
                self.metal = crate::gpu::with_layer(surface, objc2::Message::retain);
            }
            if self.root_layer.is_none() {
                let metal_super: Option<Retained<AnyObject>> = self.metal.as_ref().and_then(|m| {
                    // SAFETY: `m` is a live `CAMetalLayer` on the main thread.
                    unsafe { msg_send![&**m, superlayer] }
                });
                self.root_layer = metal_super.or_else(|| {
                    let view = crate::platform::macos::content_view(window)?;
                    view.setWantsLayer(true);
                    // SAFETY: `view` is a live layer-backed `NSView` on the main thread.
                    unsafe { msg_send![&*view, layer] }
                });
            }
        }

        self.sync_needed = topology_or_geom_changed;
        if let Some(on_flag) = self.update_flag(topology_or_geom_changed) {
            crate::platform::macos::present_with_transaction(surface, on_flag);
            return on_flag;
        }
        false
    }

    fn ensure_host_layer(&mut self, scale: f64) -> Option<Retained<AnyObject>> {
        let root = self.root_layer.as_ref()?;
        // SAFETY: `root` is the live `CAMetalLayer` superlayer (`WinitView.layer`) on the main thread.
        unsafe {
            let bounds: CGRect = msg_send![&**root, bounds];
            let root_flipped: Bool = msg_send![&**root, contentsAreFlipped];
            let want_flipped = !root_flipped.as_bool();
            let host = if let Some(h) = &self.host_layer {
                h.clone()
            } else {
                let h = new_layer(scale)?;
                let _: () = msg_send![&*h, setGeometryFlipped: Bool::new(want_flipped)];
                let _: () = msg_send![&*h, setMasksToBounds: Bool::YES];
                let _: () = msg_send![&*h, setFrame: bounds];
                let _: () = msg_send![&*h, setZPosition: HOST_Z_POSITION];
                // `kCALayerWidthSizable | kCALayerHeightSizable` (`(1 << 1) | (1 << 4)` = 18).
                let _: () = msg_send![&*h, setAutoresizingMask: 18u32];
                let _: () = msg_send![&**root, addSublayer: &*h];
                self.host_layer = Some(h.clone());
                self.applied_host_bounds = Some(bounds);
                self.applied_host_scale = scale;
                self.applied_metal_z = false;
                h
            };
            let cur_flipped: Bool = msg_send![&*host, isGeometryFlipped];
            if cur_flipped.as_bool() != want_flipped {
                let _: () = msg_send![&*host, setGeometryFlipped: Bool::new(want_flipped)];
            }
            let host_super: *mut AnyObject = msg_send![&*host, superlayer];
            if host_super.cast_const() != Retained::as_ptr(root) {
                let _: () = msg_send![&**root, addSublayer: &*host];
            }
            if !self
                .applied_host_bounds
                .is_some_and(|prev| cg_rect_eq(prev, bounds))
            {
                let _: () = msg_send![&*host, setFrame: bounds];
                self.applied_host_bounds = Some(bounds);
            }
            if self.applied_host_scale != scale {
                let _: () = msg_send![&*host, setContentsScale: scale as CGFloat];
                let _: () = msg_send![&*host, setZPosition: HOST_Z_POSITION];
                self.applied_host_scale = scale;
            }
            if !self.applied_metal_z
                && let Some(metal) = &self.metal
            {
                let _: () = msg_send![&**metal, setZPosition: CONTENT_LAYER_Z_POSITION];
                self.applied_metal_z = true;
            }
            Some(host)
        }
    }

    fn needs_ca_commit(&self, scale_f64: f64) -> bool {
        if self.sync_needed || !self.pending_detach.is_empty() {
            return true;
        }
        let has_layered = self.entries.iter().any(|e| e.phase == Phase::Layered);
        if !has_layered && self.host_layer.is_some() {
            return true;
        }
        if has_layered
            && (self.host_layer.is_none()
                || self.applied_host_scale != scale_f64
                || (self.metal.is_some() && !self.applied_metal_z))
        {
            return true;
        }
        for e in &self.entries {
            if e.phase != Phase::Layered {
                if e.nodes.is_some() {
                    return true;
                }
                continue;
            }
            let Some(nodes) = &e.nodes else {
                return true;
            };
            if e.desired_frame_id.is_some() && e.shown_frame_id != e.desired_frame_id {
                return true;
            }
            if let Some(place) = e.last {
                let (clip_pt, img_pt) = compute_rects(&place);
                if nodes.applied_clip != clip_pt
                    || nodes.applied_image != img_pt
                    || nodes.applied_scale != scale_f64
                    || nodes.applied_filter != place.filter
                {
                    return true;
                }
            }
        }
        false
    }

    /// Syncs `CALayer`s inside the same `CATransaction` as `present`, then clears the synchronous
    /// transaction flag so steady frames stay asynchronous. Skips opening a `CATransaction`
    /// completely when no `CALayer` state or frame changed (e.g. audio meter redraws).
    pub(crate) fn present(
        &mut self,
        scale: f32,
        color_space: MacColorSpace,
        surface: Option<&wgpu::Surface<'_>>,
        present: impl FnOnce(),
    ) {
        let now = crate::time::now();
        let scale_f64 = f64::from(scale.max(1.0));
        if !self.needs_ca_commit(scale_f64) {
            // Release any unused desired_pb clones from unchanged steady frames, then present directly.
            for entry in &mut self.entries {
                entry.desired_pb = None;
            }
            present();
            self.reap_all(now, true);
            return;
        }

        let mut tx = Transaction::begin();
        for nodes in self.pending_detach.drain(..) {
            nodes.detach();
        }
        // Sort layered entries by painter order so overlapping surfaces stack identically to Rune.
        self.entries.sort_by_key(|e| e.order);
        let has_layered = self.entries.iter().any(|e| e.phase == Phase::Layered);
        let host = if has_layered {
            self.ensure_host_layer(scale_f64)
        } else {
            if let Some(h) = self.host_layer.take() {
                // SAFETY: main-thread `CALayer` detach inside `CATransaction`.
                unsafe {
                    let _: () = msg_send![&*h, removeFromSuperlayer];
                }
                self.applied_host_bounds = None;
                self.applied_host_scale = 0.0;
            }
            None
        };

        let mut any_retired = false;
        for entry in &mut self.entries {
            if entry.phase != Phase::Layered {
                entry.detach();
                continue;
            }
            let (Some(host), Some(place), Some(frame_id), Some(pb)) = (
                host.as_ref(),
                entry.last,
                entry.desired_frame_id,
                entry.desired_pb.take(),
            ) else {
                continue;
            };
            let (clip_pt, img_pt) = compute_rects(&place);
            let nodes = match entry.nodes.as_mut() {
                Some(n) => n,
                None => {
                    // SAFETY: main-thread `CALayer` creation inside `CATransaction`.
                    let (Some(clip_layer), Some(image_layer)) =
                        (unsafe { new_layer(scale_f64) }, unsafe { new_layer(scale_f64) })
                    else {
                        continue;
                    };
                    // SAFETY: `clip_layer`, `image_layer`, and `host` are live `CALayer`s on the main thread.
                    unsafe {
                        let _: () = msg_send![&*clip_layer, setMasksToBounds: Bool::YES];
                        let _: () = msg_send![&*image_layer, setContentsGravity: kCAGravityResize];
                        let _: () = msg_send![&*image_layer, setOpaque: Bool::YES];
                        let filter_obj = match place.filter {
                            ImageFilter::Linear => kCAFilterLinear,
                            ImageFilter::Nearest => kCAFilterNearest,
                        };
                        let _: () = msg_send![&*image_layer, setMagnificationFilter: filter_obj];
                        let _: () = msg_send![&*image_layer, setMinificationFilter: filter_obj];
                        let _: () = msg_send![&*clip_layer, setFrame: cg_rect(clip_pt)];
                        let _: () = msg_send![&*image_layer, setFrame: cg_rect(img_pt)];
                        let _: () = msg_send![&*clip_layer, addSublayer: &*image_layer];
                        let _: () = msg_send![&**host, addSublayer: &*clip_layer];
                    }
                    entry.nodes = Some(LayerNodes {
                        clip_layer,
                        image_layer,
                        applied_clip: clip_pt,
                        applied_image: img_pt,
                        applied_filter: place.filter,
                        applied_scale: scale_f64,
                    });
                    entry.nodes.as_mut().unwrap()
                }
            };
            // SAFETY: `nodes` holds live `CALayer`s on the main thread and `pb` is retained in `entry.showing`.
            unsafe {
                if nodes.applied_clip != clip_pt {
                    let _: () = msg_send![&*nodes.clip_layer, setFrame: cg_rect(clip_pt)];
                    nodes.applied_clip = clip_pt;
                }
                if nodes.applied_image != img_pt {
                    let _: () = msg_send![&*nodes.image_layer, setFrame: cg_rect(img_pt)];
                    nodes.applied_image = img_pt;
                }
                if nodes.applied_scale != scale_f64 {
                    let _: () =
                        msg_send![&*nodes.clip_layer, setContentsScale: scale_f64 as CGFloat];
                    let _: () =
                        msg_send![&*nodes.image_layer, setContentsScale: scale_f64 as CGFloat];
                    nodes.applied_scale = scale_f64;
                }
                if nodes.applied_filter != place.filter {
                    let filter_obj = match place.filter {
                        ImageFilter::Linear => kCAFilterLinear,
                        ImageFilter::Nearest => kCAFilterNearest,
                    };
                    let _: () = msg_send![&*nodes.image_layer, setMagnificationFilter: filter_obj];
                    let _: () = msg_send![&*nodes.image_layer, setMinificationFilter: filter_obj];
                    nodes.applied_filter = place.filter;
                }
                if entry.shown_frame_id != Some(frame_id)
                    && let Some(raw_ptr) = pb.io_surface_ptr()
                {
                    tag_iosurface_colorspace(&pb, color_space);
                    let raw: *const AnyObject = raw_ptr.cast();
                    let _: () = msg_send![&*nodes.image_layer, setContents: raw];
                    if let Some(old_pb) = entry.showing.replace(pb) {
                        entry.retired.push_back(RetiredFrame {
                            pb: old_pb,
                            retired_at: now,
                        });
                    }
                    entry.shown_frame_id = Some(frame_id);
                }
            }
            entry.reap_retired(now, true);
            any_retired |= !entry.retired.is_empty();
        }
        self.last_reap_due = any_retired.then(|| now + REAP_POLL);

        present();
        tx.commit();

        self.sync_needed = false;
        if let Some(on) = self.update_flag(false)
            && let Some(surface) = surface
        {
            crate::platform::macos::present_with_transaction(surface, on);
        }
    }

    /// Zero-redraw fast path: when only `Phase::Layered` surfaces changed their pushed frame and
    /// nothing in `CAMetalLayer` changed, updates `CALayer.contents` in one action-disabled
    /// `CATransaction` and returns `FastUpdate::Updated` (or `Unchanged`). Returns `NeedsDraw` if
    /// any layered surface changed dimensions/format/eligibility and must transition back to `Drawn`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn try_fast_update(
        &mut self,
        draws: &[SurfaceDraw],
        scale: f32,
        fixed_alpha: bool,
        wide_color: bool,
        color_space: MacColorSpace,
        capturing: bool,
    ) -> FastUpdate {
        if !self.has_layered() {
            return FastUpdate::Unchanged;
        }
        if !enabled()
            || wide_color
            || color_space != MacColorSpace::Srgb
            || capturing
            || self.display_dirty
            || !self.pending_detach.is_empty()
        {
            return FastUpdate::NeedsDraw;
        }
        // Validate every layered entry BEFORE mutating any layer (atomic fail-closed).
        let mut updates: Vec<(usize, u64, PixelBuffer)> = Vec::new();
        for (idx, entry) in self.entries.iter().enumerate() {
            if entry.phase != Phase::Layered {
                continue;
            }
            if entry.nodes.is_none() {
                return FastUpdate::NeedsDraw;
            }
            let Some(d) = draws.iter().find(|d| d.surface.key() == entry.key) else {
                return FastUpdate::NeedsDraw;
            };
            let duplicate = drawn_multiple_times(draws, entry.key);
            let Some((frame_id, pb, size)) = layerable_frame(d, false, duplicate, fixed_alpha)
            else {
                return FastUpdate::NeedsDraw;
            };
            let Some(last) = entry.last else {
                return FastUpdate::NeedsDraw;
            };
            let image = place::image_rect(d.rect, size, d.fit, d.place);
            let here = Place {
                image,
                node: d.rect,
                radii: d.radii,
                clip: d.clip,
                fade: d.fade,
                opacity: d.opacity,
                filter: d.filter,
                scale,
            };
            if here != last {
                return FastUpdate::NeedsDraw;
            }
            if entry.shown_frame_id != Some(frame_id) {
                updates.push((idx, frame_id, pb));
            }
        }
        let now = crate::time::now();
        if updates.is_empty() {
            self.reap_all(now, false);
            return FastUpdate::Unchanged;
        }
        let mut tx = Transaction::begin();
        for (idx, frame_id, pb) in updates {
            let entry = &mut self.entries[idx];
            let Some(nodes) = &entry.nodes else {
                continue;
            };
            let Some(raw_ptr) = pb.io_surface_ptr() else {
                continue;
            };
            tag_iosurface_colorspace(&pb, color_space);
            // SAFETY: `image_layer` is a live `CALayer` and `pb` is retained in `entry.showing`.
            unsafe {
                let raw: *const AnyObject = raw_ptr.cast();
                let _: () = msg_send![&*nodes.image_layer, setContents: raw];
            }
            if let Some(old_pb) = entry.showing.replace(pb) {
                entry.retired.push_back(RetiredFrame {
                    pb: old_pb,
                    retired_at: now,
                });
            }
            entry.shown_frame_id = Some(frame_id);
        }
        tx.commit();
        self.reap_all(now, true);
        FastUpdate::Updated
    }

    /// Detaches all hosted video layers (window hide, close, sleep, occlusion, or GPU loss).
    pub(crate) fn clear(&mut self) {
        let mut tx = Transaction::begin();
        for nodes in self.pending_detach.drain(..) {
            nodes.detach();
        }
        for entry in &mut self.entries {
            entry.detach();
            entry.phase = Phase::Drawn;
            entry.last = None;
        }
        self.entries.clear();
        self.punched.clear();
        self.again = false;
        if let Some(host) = self.host_layer.take() {
            // SAFETY: main-thread `CALayer` detach.
            unsafe {
                let _: () = msg_send![&*host, removeFromSuperlayer];
            }
        }
        tx.commit();
        self.root_layer = None;
        self.metal = None;
        self.pending_alpha = None;
        self.opaque = Opaque::Idle;
        self.sync_needed = false;
        self.display_dirty = false;
        self.applied_host_bounds = None;
        self.applied_host_scale = 0.0;
        self.applied_metal_z = false;
        self.last_reap_due = None;
        let _ = self.update_flag(false);
    }
}

impl Drop for MacVideoLayers {
    fn drop(&mut self) {
        self.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_core_foundation::{CFDictionary, CFNumber, CFString};
    use rune_media::native_surface::{ColorInfo, NativeSurface, SurfaceFit, SurfacePlace};

    #[link(name = "IOSurface", kind = "framework")]
    unsafe extern "C" {
        fn IOSurfaceCreate(properties: *const std::ffi::c_void) -> *mut std::ffi::c_void;
        fn IOSurfaceLock(buffer: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(buffer: *mut std::ffi::c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBaseAddress(buffer: *mut std::ffi::c_void) -> *mut u8;
        fn IOSurfaceGetBytesPerRow(buffer: *mut std::ffi::c_void) -> usize;
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(cf: *const std::ffi::c_void);
    }

    fn make_rgba_pixel_buffer_fill(
        w: i32,
        h: i32,
        color: ColorInfo,
        fill: impl Fn(i32, i32) -> [u8; 4],
    ) -> PixelBuffer {
        let bpr = ((w * 4 + 15) & !15) as i32;
        let keys = [
            CFString::from_static_str("IOSurfaceWidth"),
            CFString::from_static_str("IOSurfaceHeight"),
            CFString::from_static_str("IOSurfaceBytesPerElement"),
            CFString::from_static_str("IOSurfaceBytesPerRow"),
            CFString::from_static_str("IOSurfacePixelFormat"),
        ];
        let vals = [
            CFNumber::new_i32(w),
            CFNumber::new_i32(h),
            CFNumber::new_i32(4),
            CFNumber::new_i32(bpr),
            CFNumber::new_i32(u32::from_be_bytes(*b"RGBA") as i32),
        ];
        let krefs: Vec<&CFString> = keys.iter().map(|s| &**s).collect();
        let vrefs: Vec<&CFNumber> = vals.iter().map(|n| &**n).collect();
        let dict = CFDictionary::from_slices(&krefs, &vrefs);
        // SAFETY: `dict` is a valid CoreFoundation dictionary describing an RGBA IOSurface.
        let raw = unsafe { IOSurfaceCreate((dict.as_opaque() as *const CFDictionary).cast()) };
        assert!(!raw.is_null(), "IOSurfaceCreate");
        // SAFETY: `raw` is a live, uniquely owned IOSurface locked for CPU writes within `w * h`.
        unsafe {
            assert_eq!(IOSurfaceLock(raw, 0, std::ptr::null_mut()), 0);
            let base = IOSurfaceGetBaseAddress(raw);
            let stride = IOSurfaceGetBytesPerRow(raw);
            for y in 0..h {
                for x in 0..w {
                    let px = fill(x, y);
                    let dst = base.add(y as usize * stride + x as usize * 4);
                    std::ptr::copy_nonoverlapping(px.as_ptr(), dst, 4);
                }
            }
            assert_eq!(IOSurfaceUnlock(raw, 0, std::ptr::null_mut()), 0);
        }
        // SAFETY: `raw` is a live initialized RGBA `IOSurfaceRef` that `from_iosurface` retains.
        let pb = unsafe { PixelBuffer::from_iosurface(raw, color) }.expect("from_iosurface");
        // SAFETY: balances the +1 retain returned by `IOSurfaceCreate`.
        unsafe { CFRelease(raw) };
        pb
    }

    fn make_rgba_pixel_buffer(w: i32, h: i32, color: ColorInfo) -> PixelBuffer {
        make_rgba_pixel_buffer_fill(w, h, color, |_, _| [224, 90, 71, 255])
    }

    fn make_draw(surface: &NativeSurface) -> SurfaceDraw {
        SurfaceDraw {
            surface: surface.clone(),
            rect: [20.0, 40.0, 320.0, 180.0],
            radii: [0.0; 4],
            clip: [0.0, 0.0, 800.0, 600.0],
            fade: [0; 4],
            opacity: 1.0,
            fit: SurfaceFit::Fit,
            filter: ImageFilter::Linear,
            place: SurfacePlace::CENTRED,
            before_instance: 0,
        }
    }

    #[test]
    fn compute_rects_clips_and_scales_to_points() {
        let p = Place {
            image: [10.0, 20.0, 200.0, 100.0],
            node: [0.0, 0.0, 220.0, 140.0],
            radii: [0.0; 4],
            clip: [40.0, 10.0, 180.0, 130.0],
            fade: [0; 4],
            opacity: 1.0,
            filter: ImageFilter::Linear,
            scale: 2.0,
        };
        let (clip_pt, img_pt) = compute_rects(&p);
        assert_eq!(clip_pt, [20.0, 5.0, 70.0, 60.0]);
        assert_eq!(img_pt, [-15.0, 5.0, 100.0, 50.0]);
    }

    #[test]
    fn layerable_frame_rejects_isolated_duplicate_translucent_hdr_and_mirrored() {
        let surf = NativeSurface::new();
        let pb = make_rgba_pixel_buffer(16, 16, ColorInfo::default());
        surf.push(pb, 1).expect("push");
        let base = make_draw(&surf);

        assert!(layerable_frame(&base, false, false, false).is_some());
        assert!(layerable_frame(&base, true, false, false).is_none(), "isolated");
        assert!(layerable_frame(&base, false, true, false).is_none(), "duplicate");

        let mut semi = base.clone();
        semi.opacity = 0.5;
        assert!(layerable_frame(&semi, false, false, false).is_none(), "opacity");

        let mut rounded_transparent = base.clone();
        rounded_transparent.radii = [8.0; 4];
        assert!(
            layerable_frame(&rounded_transparent, false, false, false).is_some(),
            "rounded opaque ok"
        );
        assert!(
            layerable_frame(&rounded_transparent, false, false, true).is_none(),
            "rounded transparent rejected"
        );

        surf.set_mirrored(true);
        assert!(layerable_frame(&base, false, false, false).is_none(), "mirrored");
        surf.set_mirrored(false);

        let pb_p3 = make_rgba_pixel_buffer(
            16,
            16,
            ColorInfo {
                gamut: ColorGamut::DisplayP3,
                ..ColorInfo::default()
            },
        );
        surf.push(pb_p3, 2).expect("push p3");
        assert!(
            layerable_frame(&base, false, false, false).is_none(),
            "p3 gamut rejected"
        );
    }

    #[test]
    fn present_flag_tracks_video_layers_independently() {
        let mut f = PresentFlag::default();
        assert_eq!(f.video_layers(true), Some(true));
        assert_eq!(f.video_layers(true), None);
        assert_eq!(f.dot_cycles(true), None);
        assert_eq!(f.video_layers(false), None, "dot_cycles still holds flag");
        assert_eq!(f.dot_cycles(false), Some(false));
    }

    #[test]
    fn clear_and_display_invalidation_leave_zero_sublayers_and_release_buffers() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // SAFETY: allocates a standalone test `CALayer`.
        let root = unsafe { new_layer(1.0) }.expect("CALayer");
        // SAFETY: configures frame and flipped geometry on the standalone test `CALayer`.
        unsafe {
            let _: () = msg_send![&*root, setFrame: cg_rect([0.0, 0.0, 200.0, 120.0])];
            let _: () = msg_send![&*root, setGeometryFlipped: Bool::YES];
        }
        let flag = Rc::new(Cell::new(PresentFlag::default()));
        let mut vl = MacVideoLayers::new(flag);
        vl.root_layer = Some(root.clone());

        let released = Arc::new(AtomicUsize::new(0));
        let rel_clone = Arc::clone(&released);
        let pb = make_rgba_pixel_buffer(32, 32, ColorInfo::default())
            .on_release(move || {
                rel_clone.fetch_add(1, Ordering::SeqCst);
            });
        let surf = NativeSurface::new();
        surf.push(pb, 1).expect("push");
        let draw = make_draw(&surf);
        let (_, pb_got, size) = layerable_frame(&draw, false, false, false).expect("layerable");
        let place = Place {
            image: place::image_rect(draw.rect, size, draw.fit, draw.place),
            node: draw.rect,
            radii: draw.radii,
            clip: draw.clip,
            fade: draw.fade,
            opacity: draw.opacity,
            filter: draw.filter,
            scale: 1.0,
        };
        vl.entries.push(Entry {
            key: surf.key(),
            phase: Phase::Layered,
            last: Some(place),
            desired_frame_id: Some(1),
            desired_pb: Some(pb_got),
            shown_frame_id: None,
            showing: None,
            retired: VecDeque::new(),
            nodes: None,
            order: 0,
        });
        vl.sync_needed = true;
        vl.present(1.0, MacColorSpace::Srgb, None, || {});
        assert!(vl.has_host_layer());
        assert!(!vl.needs_ca_commit(1.0), "unchanged meter frame skips CATransaction");

        // Display change invalidates cached host geometry and forces next frame sync.
        vl.invalidate_display();
        assert!(vl.needs_frame());
        assert!(
            matches!(
                vl.try_fast_update(&[draw], 1.0, false, false, MacColorSpace::Srgb, false),
                FastUpdate::NeedsDraw
            ),
            "display_dirty must force a normal sync frame instead of fast update"
        );

        // Teardown removes every sublayer from root and drops retained PixelBuffers (once surface clears too).
        vl.clear();
        surf.clear();
        assert!(!vl.has_host_layer());
        // SAFETY: reads `sublayers` from the live test `CALayer`.
        let sublayers: *mut AnyObject = unsafe { msg_send![&*root, sublayers] };
        // SAFETY: `sublayers` is either null or a live `NSArray`.
        let count: usize = if let Some(arr) = unsafe { sublayers.as_ref() } {
            // SAFETY: `arr` is a live `NSArray`.
            unsafe { msg_send![arr, count] }
        } else {
            0
        };
        assert_eq!(count, 0, "clear() must leave zero sublayers on root");
        assert_eq!(released.load(Ordering::SeqCst), 1, "PixelBuffer lease released on clear");
    }
}