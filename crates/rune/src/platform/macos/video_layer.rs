//! macOS Core Animation host for stationary `IOSurface`-backed [`NativeSurface`] elements.
//!
//! Operates in two automatic modes per surface:
//! - **Overlay** (`zPosition = 1.25`, above `CAMetalLayer`'s `1.0` and below `DotCycleLayers`'s
//!   `1.5`): used whenever the surface is square-cornered and no later Rune `Instance`, surface,
//!   or global effect overlaps its clipped rect. `CAMetalLayer` stays `Opaque` (`opaque = YES`),
//!   eliminating WindowServer alpha-compositing overhead across the window while `SurfaceRenderer`
//!   skips drawing the offloaded surface completely.
//! - **Underlay** (`zPosition = 0.5`, above `RuneMaterialHost`'s `0.0` and strictly below
//!   `CAMetalLayer`'s `1.0`): used whenever any Rune overlay overlaps the surface (selection
//!   outlines, handles, snap guides, Cover banner, menus, dialogs, rounded corners). Rune switches
//!   `CAMetalLayer` to `PostMultiplied` (`opaque = NO`) and punches the surface's exact SDF
//!   coverage (`PUNCH` blend), keeping every Rune overlay strictly above the video by construction.
//!
//! Once layered in either mode, new `IOSurface` frames update `image_layer.contents` directly
//! inside an action-disabled `CATransaction` with zero `CAMetalLayer` redraws, zero
//! `nextDrawable()` calls, and zero Metal command buffers — even at 5K Retina (> 32 MiB) where
//! partial redraw is off. Retired `PixelBuffer`s stay retained until `IOSurfaceIsInUse` clears so
//! the producer never overwrites a surface WindowServer is still scanning out.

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
use rune_paint::{Instance, Kind};

use crate::MacColorSpace;
use crate::system_material::{CONTENT_LAYER_Z_POSITION, PresentFlag};
use crate::time::Instant;

/// Strictly above `RuneMaterialHost` (`0.0`) and strictly below `CAMetalLayer` (`1.0`).
const UNDERLAY_Z_POSITION: CGFloat = 0.5;

/// Strictly above `CAMetalLayer` (`1.0`) and strictly below `DotCycleLayers` (`1.5`).
const OVERLAY_Z_POSITION: CGFloat = 1.25;

/// How long no surface wants an underlay before `CAMetalLayer` returns from `PostMultiplied` to `Opaque`.
const OPAQUE_AFTER: Duration = Duration::from_secs(2);

/// Delay before checking retired `PixelBuffer`s when no new frames arrive (still scene).
const REAP_POLL: Duration = Duration::from_millis(35);

/// Fallback ceiling for releasing a retired `PixelBuffer` on headless/occluded displays where
/// WindowServer may never clear `IOSurfaceIsInUse` on its own.
const REAP_FALLBACK: Duration = Duration::from_millis(250);

/// How long a non-layered (Metal-drawn) `NativeSurface` stream keeps DisplayLink active after
/// its last revision advance so 60 fps fallback/trace frames stay vblank-locked without an app
/// BEAT timer.
const DRAWN_SURFACE_PLAYING: Duration = Duration::from_millis(100);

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
enum LayerMode {
    /// Mounted above opaque `CAMetalLayer` (`zPosition = 1.25`), skipped in `SurfaceRenderer`.
    Overlay,
    /// Mounted below `PostMultiplied` `CAMetalLayer` (`zPosition = 0.5`), punched out via `PUNCH`.
    Underlay,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Drawn,
    Layered(LayerMode),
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
    mounted_mode: LayerMode,
    applied_clip: [f64; 4],
    applied_image: [f64; 4],
    applied_masks: bool,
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
    /// Kernel `IOSurfaceID`s already tagged with `kCGColorSpaceSRGB` so we avoid
    /// repeating the kernel `IOSurfaceSetValue` call 60 times/sec on ring-reused surfaces.
    tagged_srgb_ids: VecDeque<u32>,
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
        self.tagged_srgb_ids.clear();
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

fn tag_iosurface_colorspace(
    pb: &PixelBuffer,
    color_space: MacColorSpace,
    tagged_ids: &mut VecDeque<u32>,
) {
    if color_space != MacColorSpace::Srgb {
        return;
    }
    if let Some(id) = pb.io_surface_id()
        && id != 0
    {
        if tagged_ids.contains(&id) {
            return;
        }
        if tagged_ids.len() >= 16 {
            tagged_ids.pop_front();
        }
        tagged_ids.push_back(id);
    }
    pb.tag_io_surface_srgb();
}

fn drawn_multiple_times(draws: &[SurfaceDraw], key: usize) -> bool {
    draws.iter().filter(|d| d.surface.key() == key).count() > 1
}

/// Clipped visible device-pixel bounds `[x0, y0, x1, y1]` of a `SurfaceDraw`.
#[inline]
fn clipped_bounds(rect: [f32; 4], clip: [f32; 4]) -> [f32; 4] {
    let x0 = rect[0].max(clip[0]);
    let y0 = rect[1].max(clip[1]);
    let x1 = (rect[0] + rect[2]).min(clip[2]);
    let y1 = (rect[1] + rect[3]).min(clip[3]);
    [x0, y0, x1, y1]
}

#[inline]
fn rects_intersect(a: [f32; 4], b: [f32; 4]) -> bool {
    a[2] > a[0] && a[3] > a[1] && b[2] > b[0] && b[3] > b[1] && a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

/// Conservatively determines whether `draws[draw_index]` has any rounded corners, global effects,
/// later `SurfaceDraw`, or later Rune `Instance` overlapping its visible pixels. When `false`,
/// the surface can safely mount as an opaque overlay (`zPosition = 1.25`) above an opaque
/// `CAMetalLayer` without changing a single composited pixel.
fn surface_overlapped(
    draw_index: usize,
    draws: &[SurfaceDraw],
    instances: &[Instance],
    has_global_effects: bool,
) -> bool {
    let d = &draws[draw_index];
    if has_global_effects || d.radii != [0.0; 4] || d.fade != [0; 4] {
        return true;
    }
    let vb = clipped_bounds(d.rect, d.clip);
    if vb[2] <= vb[0] || vb[3] <= vb[1] {
        return true;
    }
    // Any later surface intersecting our visible bounds stays ordered via Underlay.
    for later in &draws[draw_index + 1..] {
        if rects_intersect(vb, clipped_bounds(later.rect, later.clip)) {
            return true;
        }
    }
    let start = (d.before_instance as usize).min(instances.len());
    for inst in &instances[start..] {
        let Some(kind) = inst.kind() else {
            return true;
        };
        match kind {
            Kind::LayerEnd => continue,
            Kind::Layer => {
                // Transformed or blurred layers after this surface may project into `vb`.
                if inst.layer_transform().is_some() || inst.params[2] > 0.0 {
                    return true;
                }
                if inst.rect[2] > 0.0 && inst.rect[3] > 0.0 {
                    let lb = clipped_bounds(inst.rect, inst.clip);
                    if rects_intersect(vb, lb) {
                        return true;
                    }
                }
                continue;
            }
            Kind::BackdropBlur | Kind::Effect => {
                let eb = clipped_bounds(inst.rect, inst.clip);
                if rects_intersect(vb, eb) {
                    return true;
                }
                continue;
            }
            _ => {}
        }
        let (mut x0, mut y0, mut x1, mut y1) = match kind {
            Kind::Segment => {
                let hw = inst.params[0].max(1.0) + 2.0;
                (
                    inst.radii[0].min(inst.radii[2]) - hw,
                    inst.radii[1].min(inst.radii[3]) - hw,
                    inst.radii[0].max(inst.radii[2]) + hw,
                    inst.radii[1].max(inst.radii[3]) + hw,
                )
            }
            Kind::Triangle => (
                inst.radii[0].min(inst.radii[2]).min(inst.uv[0]) - 2.0,
                inst.radii[1].min(inst.radii[3]).min(inst.uv[1]) - 2.0,
                inst.radii[0].max(inst.radii[2]).max(inst.uv[0]) + 2.0,
                inst.radii[1].max(inst.radii[3]).max(inst.uv[1]) + 2.0,
            ),
            _ => {
                let [rx, ry, rw, rh] = inst.rect;
                if rw <= 0.0 && rh <= 0.0 {
                    continue;
                }
                let border = inst.params[0].max(0.0);
                let sigma = inst.params[2].max(0.0);
                let pad = if border > 0.0 || sigma > 0.0 {
                    1.0 + border + sigma * 3.0
                } else {
                    0.0
                };
                (rx - pad, ry - pad, rx + rw.max(0.0) + pad, ry + rh.max(0.0) + pad)
            }
        };
        if inst.clip[2] > inst.clip[0] && inst.clip[3] > inst.clip[1] {
            x0 = x0.max(inst.clip[0]);
            y0 = y0.max(inst.clip[1]);
            x1 = x1.min(inst.clip[2]);
            y1 = y1.min(inst.clip[3]);
        }
        if rects_intersect(vb, [x0, y0, x1, y1]) {
            return true;
        }
    }
    false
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

#[derive(Default)]
struct HostLayerSlot {
    layer: Option<Retained<AnyObject>>,
    applied_bounds: Option<CGRect>,
    applied_scale: f64,
}

impl HostLayerSlot {
    fn detach(&mut self) {
        if let Some(h) = self.layer.take() {
            // SAFETY: main-thread `CALayer` detach.
            unsafe {
                let _: () = msg_send![&*h, removeFromSuperlayer];
            }
        }
        self.applied_bounds = None;
        self.applied_scale = 0.0;
    }

    fn invalidate(&mut self) {
        self.applied_bounds = None;
        self.applied_scale = 0.0;
    }

    fn ensure(
        &mut self,
        root: &Retained<AnyObject>,
        scale: f64,
        z_position: CGFloat,
    ) -> Option<Retained<AnyObject>> {
        // SAFETY: `root` is the live `CAMetalLayer` superlayer (`WinitView.layer`) on the main thread.
        unsafe {
            let bounds: CGRect = msg_send![&**root, bounds];
            let root_flipped: Bool = msg_send![&**root, contentsAreFlipped];
            let want_flipped = !root_flipped.as_bool();
            let host = if let Some(h) = &self.layer {
                h.clone()
            } else {
                let h = new_layer(scale)?;
                let _: () = msg_send![&*h, setGeometryFlipped: Bool::new(want_flipped)];
                // Children already clip to window bounds via `compute_rects`; leaving the
                // host unmasked avoids forcing QuartzCore offscreen clip passes.
                let _: () = msg_send![&*h, setMasksToBounds: Bool::NO];
                let _: () = msg_send![&*h, setFrame: bounds];
                let _: () = msg_send![&*h, setZPosition: z_position];
                // `kCALayerWidthSizable | kCALayerHeightSizable` (`(1 << 1) | (1 << 4)` = 18).
                let _: () = msg_send![&*h, setAutoresizingMask: 18u32];
                let _: () = msg_send![&**root, addSublayer: &*h];
                self.layer = Some(h.clone());
                self.applied_bounds = Some(bounds);
                self.applied_scale = scale;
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
                .applied_bounds
                .is_some_and(|prev| cg_rect_eq(prev, bounds))
            {
                let _: () = msg_send![&*host, setFrame: bounds];
                self.applied_bounds = Some(bounds);
            }
            if self.applied_scale != scale {
                let _: () = msg_send![&*host, setContentsScale: scale as CGFloat];
                let _: () = msg_send![&*host, setZPosition: z_position];
                self.applied_scale = scale;
            }
            Some(host)
        }
    }
}

/// Per-window macOS Core Animation video-layer host.
pub(crate) struct MacVideoLayers {
    root_layer: Option<Retained<AnyObject>>,
    underlay_host: HostLayerSlot,
    overlay_host: HostLayerSlot,
    metal: Option<Retained<AnyObject>>,
    flag: Rc<Cell<PresentFlag>>,
    entries: Vec<Entry>,
    /// Nodes removed in `prepare_frame` waiting to detach atomically inside `present()`'s
    /// `CATransaction` alongside the replacement `CAMetalLayer` frame (prevents 1-frame flashes).
    pending_detach: Vec<LayerNodes>,
    punched: Vec<usize>,
    skipped: Vec<usize>,
    again: bool,
    pending_alpha: Option<bool>,
    opaque: Opaque,
    alpha_refused: bool,
    /// Set if Core Animation layer creation or host binding ever fails: permanently falls back
    /// to Metal drawing for this window with zero blank or transparent frames.
    layer_refused: bool,
    #[cfg(test)]
    fail_layer_alloc: bool,
    sync_needed: bool,
    display_dirty: bool,
    applied_metal_z: bool,
    last_reap_due: Option<Instant>,
    drawn_surface_revs: Vec<(usize, u64)>,
    drawn_surface_playing_until: Option<Instant>,
}

impl MacVideoLayers {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            root_layer: None,
            underlay_host: HostLayerSlot::default(),
            overlay_host: HostLayerSlot::default(),
            metal: None,
            flag,
            entries: Vec::new(),
            pending_detach: Vec::new(),
            punched: Vec::new(),
            skipped: Vec::new(),
            again: false,
            pending_alpha: None,
            opaque: Opaque::Idle,
            alpha_refused: false,
            layer_refused: false,
            #[cfg(test)]
            fail_layer_alloc: false,
            sync_needed: false,
            display_dirty: false,
            applied_metal_z: false,
            last_reap_due: None,
            drawn_surface_revs: Vec::new(),
            drawn_surface_playing_until: None,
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
        self.entries
            .iter()
            .any(|e| matches!(e.phase, Phase::Layered(_)))
    }

    pub(crate) fn has_host_layer(&self) -> bool {
        self.underlay_host.layer.is_some()
            || self.overlay_host.layer.is_some()
            || self.entries.iter().any(|e| e.nodes.is_some())
            || !self.pending_detach.is_empty()
    }

    pub(crate) fn is_layered(&self, key: usize) -> bool {
        self.entries
            .iter()
            .any(|e| e.key == key && matches!(e.phase, Phase::Layered(_)))
    }

    /// Records whether any Metal-drawn (non-layered, or all while tracing) `NativeSurface`
    /// advanced its frame revision on this draw. While active, DisplayLink stays vblank-locked;
    /// once all surfaces are offloaded to Core Animation layers, DisplayLink stops cleanly.
    pub(crate) fn note_drawn_surfaces(&mut self, draws: &[SurfaceDraw], tracing: bool, now: Instant) {
        let mut any_non_layered = false;
        let mut advanced = false;
        for d in draws {
            let key = d.surface.key();
            if !tracing && self.is_layered(key) {
                continue;
            }
            any_non_layered = true;
            let rev = d.surface.revision();
            if rev != 0 && self.drawn_surface_revs.iter().find(|&&(k, _)| k == key).map(|&(_, r)| r) != Some(rev) {
                advanced = true;
            }
        }
        self.drawn_surface_revs.clear();
        for d in draws {
            let key = d.surface.key();
            if !tracing && self.is_layered(key) {
                continue;
            }
            self.drawn_surface_revs.push((key, d.surface.revision()));
        }
        if !any_non_layered {
            self.drawn_surface_playing_until = None;
        } else if advanced {
            self.drawn_surface_playing_until = Some(now + DRAWN_SURFACE_PLAYING);
        }
    }

    pub(crate) fn drawn_surface_playing(&self, now: Instant) -> bool {
        self.drawn_surface_playing_until.is_some_and(|until| now < until)
    }

    pub(crate) fn punched_keys(&self) -> Vec<usize> {
        self.punched.clone()
    }

    pub(crate) fn skipped_keys(&self) -> Vec<usize> {
        self.skipped.clone()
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
        self.underlay_host.invalidate();
        self.overlay_host.invalidate();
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
    /// whether each surface runs as an opaque Overlay (`zPosition = 1.25`, `CAMetalLayer` opaque),
    /// a punched Underlay (`zPosition = 0.5`, `CAMetalLayer` `PostMultiplied`), or Drawn in Metal.
    /// Returns `true` when `presentsWithTransaction` just turned on and the current drawable must
    /// be reacquired so `CAMetalLayer` and `CALayer` commit atomically.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn prepare_frame(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[Instance],
        scale: f32,
        premultiplied: bool,
        punch_ready: bool,
        fixed_alpha: bool,
        wide_color: bool,
        color_space: MacColorSpace,
        capturing: bool,
        live_resize: bool,
        has_global_effects: bool,
        window: &winit::window::Window,
        surface: &wgpu::Surface<'_>,
    ) -> bool {
        // Bind Metal layer and its parent `root_layer` lazily before promoting so a missing
        // layer host or failed CALayer allocation falls back to Metal BEFORE any punch/skip.
        if !self.layer_refused && !draws.is_empty() && enabled() && !live_resize && !capturing {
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
            if self.root_layer.is_none() {
                self.layer_refused = true;
            }
        }

        let topology_or_geom_changed = self.evaluate_frame(
            draws,
            instances,
            scale,
            premultiplied,
            punch_ready,
            fixed_alpha,
            wide_color,
            color_space,
            capturing,
            live_resize,
            has_global_effects,
        );

        self.sync_needed = topology_or_geom_changed;
        if let Some(on_flag) = self.update_flag(topology_or_geom_changed) {
            crate::platform::macos::present_with_transaction(surface, on_flag);
            return on_flag;
        }
        false
    }

    /// Core window-independent state machine for `prepare_frame` (also exercised directly by
    /// QuartzCore `CARenderer` numbered-frame handoff tests).
    #[allow(clippy::too_many_arguments)]
    fn evaluate_frame(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[Instance],
        scale: f32,
        premultiplied: bool,
        punch_ready: bool,
        fixed_alpha: bool,
        wide_color: bool,
        color_space: MacColorSpace,
        capturing: bool,
        live_resize: bool,
        has_global_effects: bool,
    ) -> bool {
        self.punched.clear();
        self.skipped.clear();
        self.again = false;
        #[cfg(test)]
        let alloc_ok = !self.fail_layer_alloc;
        #[cfg(not(test))]
        let alloc_ok = true;
        if !alloc_ok || (self.root_layer.is_none() && AnyClass::get(c"CALayer").is_none()) {
            self.layer_refused = true;
        }
        let on = enabled()
            && !self.layer_refused
            && self.root_layer.is_some()
            && !wide_color
            && color_space == MacColorSpace::Srgb
            && !capturing;
        let underlay_ready = on && premultiplied && punch_ready && !live_resize && !self.alpha_refused;
        let overlay_ready = on && !live_resize && !fixed_alpha;
        let isolated_now = crate::render::isolated_surfaces(draws, instances);
        let mut wanted_underlay = false;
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
                        tagged_srgb_ids: VecDeque::new(),
                        nodes: None,
                        order: draw_index,
                    });
                    self.entries.last_mut().unwrap()
                }
            };
            if entry.order != draw_index && matches!(entry.phase, Phase::Layered(_)) {
                topology_or_geom_changed = true;
            }
            entry.order = draw_index;

            let Some((frame_id, pb, size)) = frame else {
                if matches!(entry.phase, Phase::Layered(_)) || entry.nodes.is_some() {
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

            let overlapped = surface_overlapped(draw_index, draws, instances, has_global_effects);
            let want_mode = if !overlapped && overlay_ready {
                LayerMode::Overlay
            } else {
                wanted_underlay = true;
                LayerMode::Underlay
            };

            let mode_ready = match want_mode {
                LayerMode::Overlay => overlay_ready,
                LayerMode::Underlay => underlay_ready,
            };

            if still && mode_ready {
                let target_phase = Phase::Layered(want_mode);
                if entry.phase != target_phase {
                    entry.phase = target_phase;
                    topology_or_geom_changed = true;
                }
                entry.desired_frame_id = Some(frame_id);
                entry.desired_pb = Some(pb);
                match want_mode {
                    LayerMode::Overlay => self.skipped.push(key),
                    LayerMode::Underlay => self.punched.push(key),
                }
            } else {
                if matches!(entry.phase, Phase::Layered(_)) || entry.nodes.is_some() {
                    entry.phase = Phase::Drawn;
                    topology_or_geom_changed = true;
                }
                entry.desired_frame_id = None;
                entry.desired_pb = None;
                if on
                    && !live_resize
                    && (!still
                        || (want_mode == LayerMode::Underlay
                            && (!premultiplied || !punch_ready)
                            && !self.alpha_refused))
                {
                    self.again = true;
                }
            }
        }

        // Queue removed entries' nodes to detach atomically in `present()`'s `CATransaction`.
        let mut i = 0;
        while i < self.entries.len() {
            if !kept.contains(&self.entries[i].key) {
                let mut removed = self.entries.swap_remove(i);
                if matches!(removed.phase, Phase::Layered(_)) || removed.nodes.is_some() {
                    topology_or_geom_changed = true;
                }
                if let Some(nodes) = removed.nodes.take() {
                    self.pending_detach.push(nodes);
                }
            } else {
                i += 1;
            }
        }

        if self.punched.is_empty() && self.underlay_host.layer.is_some() {
            topology_or_geom_changed = true;
        }
        if self.skipped.is_empty() && self.overlay_host.layer.is_some() {
            topology_or_geom_changed = true;
        }

        // Request `PostMultiplied` alpha ONLY when an Underlay surface needs punching; return
        // `CAMetalLayer` to `Opaque` after `OPAQUE_AFTER` once no surface needs Underlay.
        let now = crate::time::now();
        if wanted_underlay {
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

        topology_or_geom_changed
    }

    fn ensure_metal_z(&mut self) {
        if !self.applied_metal_z
            && let Some(metal) = &self.metal
        {
            // SAFETY: `metal` is a live `CAMetalLayer` on the main thread.
            unsafe {
                let _: () = msg_send![&**metal, setZPosition: CONTENT_LAYER_Z_POSITION];
            }
            self.applied_metal_z = true;
        }
    }

    fn needs_ca_commit(&self, scale_f64: f64) -> bool {
        if self.sync_needed || !self.pending_detach.is_empty() {
            return true;
        }
        let has_underlay = self
            .entries
            .iter()
            .any(|e| e.phase == Phase::Layered(LayerMode::Underlay));
        let has_overlay = self
            .entries
            .iter()
            .any(|e| e.phase == Phase::Layered(LayerMode::Overlay));
        if (!has_underlay && self.underlay_host.layer.is_some())
            || (!has_overlay && self.overlay_host.layer.is_some())
        {
            return true;
        }
        if has_underlay
            && (self.underlay_host.layer.is_none() || self.underlay_host.applied_scale != scale_f64)
        {
            return true;
        }
        if has_overlay
            && (self.overlay_host.layer.is_none() || self.overlay_host.applied_scale != scale_f64)
        {
            return true;
        }
        if (has_underlay || has_overlay) && self.metal.is_some() && !self.applied_metal_z {
            return true;
        }
        for e in &self.entries {
            let Phase::Layered(mode) = e.phase else {
                if e.nodes.is_some() {
                    return true;
                }
                continue;
            };
            let Some(nodes) = &e.nodes else {
                return true;
            };
            if nodes.mounted_mode != mode {
                return true;
            }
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
    /// completely when no `CALayer` state or frame changed (e.g. meter-only redraws).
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
        self.entries.sort_by_key(|e| e.order);

        let has_underlay = self
            .entries
            .iter()
            .any(|e| e.phase == Phase::Layered(LayerMode::Underlay));
        let has_overlay = self
            .entries
            .iter()
            .any(|e| e.phase == Phase::Layered(LayerMode::Overlay));

        let root = self.root_layer.clone();
        let underlay = if has_underlay {
            root.as_ref()
                .and_then(|r| self.underlay_host.ensure(r, scale_f64, UNDERLAY_Z_POSITION))
        } else {
            self.underlay_host.detach();
            None
        };
        let overlay = if has_overlay {
            root.as_ref()
                .and_then(|r| self.overlay_host.ensure(r, scale_f64, OVERLAY_Z_POSITION))
        } else {
            self.overlay_host.detach();
            None
        };
        if has_underlay || has_overlay {
            self.ensure_metal_z();
        }

        let mut any_retired = false;
        for entry in &mut self.entries {
            let Phase::Layered(mode) = entry.phase else {
                entry.detach();
                continue;
            };
            let host = match mode {
                LayerMode::Overlay => overlay.as_ref(),
                LayerMode::Underlay => underlay.as_ref(),
            };
            let (Some(host), Some(place), Some(frame_id), Some(pb)) = (
                host,
                entry.last,
                entry.desired_frame_id,
                entry.desired_pb.take(),
            ) else {
                continue;
            };
            let (clip_pt, img_pt) = compute_rects(&place);
            let need_mask = img_pt[0] < -0.25
                || img_pt[1] < -0.25
                || img_pt[0] + img_pt[2] > clip_pt[2] + 0.25
                || img_pt[1] + img_pt[3] > clip_pt[3] + 0.25;
            let nodes = match entry.nodes.as_mut() {
                Some(n) => {
                    if n.mounted_mode != mode {
                        // SAFETY: reparents live `clip_layer` between overlay/underlay hosts inside `CATransaction`.
                        unsafe {
                            let _: () = msg_send![&*n.clip_layer, removeFromSuperlayer];
                            let _: () = msg_send![&**host, addSublayer: &*n.clip_layer];
                        }
                        n.mounted_mode = mode;
                    }
                    n
                }
                None => {
                    // SAFETY: main-thread `CALayer` creation inside `CATransaction`.
                    let (Some(clip_layer), Some(image_layer)) =
                        (unsafe { new_layer(scale_f64) }, unsafe { new_layer(scale_f64) })
                    else {
                        self.layer_refused = true;
                        entry.phase = Phase::Drawn;
                        self.again = true;
                        continue;
                    };
                    // SAFETY: `clip_layer`, `image_layer`, and `host` are live `CALayer`s on the main thread.
                    unsafe {
                        let _: () = msg_send![&*clip_layer, setMasksToBounds: Bool::new(need_mask)];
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
                        mounted_mode: mode,
                        applied_clip: clip_pt,
                        applied_image: img_pt,
                        applied_masks: need_mask,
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
                if nodes.applied_masks != need_mask {
                    let _: () = msg_send![&*nodes.clip_layer, setMasksToBounds: Bool::new(need_mask)];
                    nodes.applied_masks = need_mask;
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
                    tag_iosurface_colorspace(&pb, color_space, &mut entry.tagged_srgb_ids);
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

    /// Zero-redraw fast path: when only `Phase::Layered(_)` surfaces changed their pushed frame
    /// and nothing in `CAMetalLayer` changed, updates `CALayer.contents` in one action-disabled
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
            || self.layer_refused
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
            if !matches!(entry.phase, Phase::Layered(_)) {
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
            tag_iosurface_colorspace(&pb, color_space, &mut entry.tagged_srgb_ids);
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
        self.skipped.clear();
        self.again = false;
        self.underlay_host.detach();
        self.overlay_host.detach();
        tx.commit();
        self.root_layer = None;
        self.metal = None;
        self.pending_alpha = None;
        self.opaque = Opaque::Idle;
        self.sync_needed = false;
        self.display_dirty = false;
        self.applied_metal_z = false;
        self.last_reap_due = None;
        self.drawn_surface_revs.clear();
        self.drawn_surface_playing_until = None;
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

    fn rect_instance(rect: [f32; 4]) -> Instance {
        Instance {
            rect,
            radii: [0.0; 4],
            fill: [1.0, 1.0, 1.0, 1.0],
            border: [0.0; 4],
            params: [0.0, rune_paint::KIND_RECT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: [0.0, 0.0, 800.0, 600.0],
            fade: [0; 4],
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
    fn surface_overlapped_detects_later_overlays_and_allows_disjoint_chrome() {
        let surf = NativeSurface::new();
        let draw = make_draw(&surf); // [20, 40, 320, 180] -> x=[20..340], y=[40..220]
        // Disjoint meter bar below the preview: [20, 300, 200, 16]
        let meter = rect_instance([20.0, 300.0, 200.0, 16.0]);
        assert!(!surface_overlapped(0, &[draw.clone()], &[meter], false));

        // Cover banner along top of preview: [20, 40, 320, 28]
        let cover_banner = rect_instance([20.0, 40.0, 320.0, 28.0]);
        assert!(surface_overlapped(0, &[draw.clone()], &[meter, cover_banner], false));

        // Rounded corners force Underlay so CAMetalLayer's SDF masks the corners.
        let mut rounded = draw.clone();
        rounded.radii = [8.0; 4];
        assert!(surface_overlapped(0, &[rounded], &[meter], false));

        // Global effect (mask / drop shadow / backdrop filter) forces Underlay.
        assert!(surface_overlapped(0, &[draw.clone()], &[meter], true));

        // Snap guide segment crossing the preview (coordinates live in `radii`, not `rect`).
        let seg_over = Instance {
            rect: [0.0; 4],
            radii: [180.0, 10.0, 180.0, 260.0],
            fill: [1.0; 4],
            border: [0.0; 4],
            params: [1.0, rune_paint::KIND_SEGMENT, 0.0, 1.0],
            uv: [0.0; 4],
            clip: [0.0, 0.0, 800.0, 600.0],
            fade: [0; 4],
        };
        assert!(surface_overlapped(0, &[draw.clone()], &[seg_over], false));
        let seg_far = Instance {
            radii: [500.0, 10.0, 500.0, 260.0],
            ..seg_over
        };
        assert!(!surface_overlapped(0, &[draw.clone()], &[seg_far], false));

        // Filled triangle crossing the preview (vertices in `radii` + `uv.xy`).
        let tri_over = Instance {
            rect: [0.0; 4],
            radii: [100.0, 100.0, 120.0, 100.0],
            fill: [1.0; 4],
            border: [0.0; 4],
            params: [0.0, rune_paint::KIND_TRIANGLE, 0.0, 1.0],
            uv: [110.0, 120.0, 0.0, 0.0],
            clip: [0.0, 0.0, 800.0, 600.0],
            fade: [0; 4],
        };
        assert!(surface_overlapped(0, &[draw.clone()], &[tri_over], false));

        // An instance BEFORE `before_instance` (e.g. stage background / border ring) does not overlap.
        let mut draw_after_bg = draw;
        draw_after_bg.before_instance = 1;
        let bg = rect_instance([0.0, 0.0, 800.0, 600.0]);
        assert!(!surface_overlapped(0, &[draw_after_bg], &[bg, meter], false));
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
        let pb = make_rgba_pixel_buffer(32, 32, ColorInfo::default()).on_release(move || {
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
            phase: Phase::Layered(LayerMode::Overlay),
            last: Some(place),
            desired_frame_id: Some(1),
            desired_pb: Some(pb_got),
            shown_frame_id: None,
            showing: None,
            retired: VecDeque::new(),
            tagged_srgb_ids: VecDeque::new(),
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

    /// Numbered-frame QuartzCore `CARenderer` compositing proof across every transition:
    /// Drawn -> Overlay -> fast update -> Dialog open (Drawn -> Underlay+PUNCH) -> Dialog close
    /// -> Resize start/end -> Cover pressed (zero frames of uncovered picture retained!) ->
    /// second preview/projector open (zero cross-source leak) -> Engine loss (clean teardown).
    #[test]
    fn numbered_frames_never_flash_black_transparent_or_stale_across_handoffs_and_cover() {
        use objc2_core_graphics::CGColorSpace;
        use objc2_metal::{MTLCommandBuffer, MTLCommandQueue, MTLCreateSystemDefaultDevice, MTLDevice, MTLPixelFormat, MTLRegion, MTLSize, MTLOrigin, MTLStorageMode, MTLTexture, MTLTextureDescriptor, MTLTextureUsage};
        use rune_media::native_surface::SurfaceRenderer;

        let Some(gpu) = crate::render::Gpu::test_headless() else {
            return;
        };
        let Some(mtl_dev) = MTLCreateSystemDefaultDevice() else {
            return;
        };
        let Some(mtl_queue) = mtl_dev.newCommandQueue() else {
            return;
        };

        const W: u32 = 160;
        const H: u32 = 120;
        const BG: [u8; 4] = [30, 34, 40, 255];

        // Build a QuartzCore root CALayer hosting a simulated CAMetalLayer backing layer at z=1.0
        // alongside MacVideoLayers' overlay (z=1.25) and underlay (z=0.5) host layers.
        // SAFETY: allocates standalone test `CALayer`s.
        let root = unsafe { new_layer(1.0) }.expect("root CALayer");
        // SAFETY: allocates standalone simulated `CAMetalLayer` content layer.
        let metal_sim = unsafe { new_layer(1.0) }.expect("metal sim CALayer");
        // SAFETY: configures frame, flipped root geometry, and zPosition = 1.0 on `metal_sim`.
        unsafe {
            let _: () = msg_send![&*root, setFrame: cg_rect([0.0, 0.0, f64::from(W), f64::from(H)])];
            let _: () = msg_send![&*root, setGeometryFlipped: Bool::YES];
            let _: () = msg_send![&*metal_sim, setFrame: cg_rect([0.0, 0.0, f64::from(W), f64::from(H)])];
            let _: () = msg_send![&*metal_sim, setZPosition: CONTENT_LAYER_Z_POSITION];
            let _: () = msg_send![&*metal_sim, setContentsGravity: kCAGravityResize];
            let _: () = msg_send![&*root, addSublayer: &*metal_sim];
        }

        // Backing IOSurface used to hand our rendered wgpu/Metal frame to `metal_sim.contents`.
        // `Offscreen` renders to `Rgba8Unorm` (RGBA bytes directly).
        let metal_pb_rgba = |pixels: &[u8]| -> PixelBuffer {
            make_rgba_pixel_buffer_fill(W as i32, H as i32, ColorInfo::default(), |x, y| {
                let i = (y as usize * W as usize + x as usize) * 4;
                [pixels[i], pixels[i + 1], pixels[i + 2], pixels[i + 3]]
            })
        };

        let mut vl = MacVideoLayers::new(Rc::new(Cell::new(PresentFlag::default())));
        vl.root_layer = Some(root.clone());
        vl.metal = Some(metal_sim.clone());

        let mut sr = SurfaceRenderer::new(&gpu.device, crate::render::OFFSCREEN_FORMAT);
        while !sr.punch_ready() {
            std::thread::sleep(Duration::from_millis(2));
        }

        let target = crate::render::Offscreen::new(&gpu.device, W, H);
        let mut premultiplied = false;
        let mut held_metal_pb: Option<PixelBuffer> = None;

        // Composite the full QuartzCore layer tree (`root` -> underlay 0.5 + metal_sim 1.0 + overlay 1.25)
        // using real `CARenderer` and read back `[R, G, B, A]` at top-left logical pixel `(x, y)`.
        let composite_and_read = |root: &Retained<AnyObject>| -> Vec<u8> {
            let td = unsafe {
                MTLTextureDescriptor::texture2DDescriptorWithPixelFormat_width_height_mipmapped(
                    MTLPixelFormat::BGRA8Unorm,
                    W as usize,
                    H as usize,
                    false,
                )
            };
            td.setUsage(MTLTextureUsage::RenderTarget | MTLTextureUsage::ShaderRead);
            td.setStorageMode(MTLStorageMode::Shared);
            let tex = mtl_dev.newTextureWithDescriptor(&td).expect("CARenderer tex");

            #[link(name = "QuartzCore", kind = "framework")]
            unsafe extern "C" {
                static kCARendererColorSpace: &'static NSString;
                static kCARendererMetalCommandQueue: &'static NSString;
                fn CACurrentMediaTime() -> f64;
            }
            let cs = CGColorSpace::with_name(Some(
                &CFString::from_static_str("kCGColorSpaceSRGB"),
            ))
            .expect("sRGB CGColorSpace");
            let opts = NSDictionary::from_slices(
                &[unsafe { kCARendererColorSpace }, unsafe { kCARendererMetalCommandQueue }],
                &[
                    // SAFETY: CF/ObjC toll-free bridge of `CGColorSpace` and `MTLCommandQueue` for `CARenderer`.
                    unsafe { &*(&*cs as *const CGColorSpace).cast::<AnyObject>() },
                    unsafe { &*(&*mtl_queue as *const _ as *const AnyObject) },
                ],
            );
            let renderer_cls = AnyClass::get(c"CARenderer").expect("CARenderer");
            // SAFETY: creates and runs `CARenderer` against our live `tex` and `root` layer.
            unsafe {
                let r: Retained<AnyObject> = msg_send![
                    renderer_cls,
                    rendererWithMTLTexture: &*tex,
                    options: &*opts
                ];
                let _: () = msg_send![&*r, setBounds: cg_rect([0.0, 0.0, f64::from(W), f64::from(H)])];
                let _: () = msg_send![&*r, setLayer: &**root];
                let tx_cls = AnyClass::get(c"CATransaction").expect("CATransaction");
                let _: () = msg_send![tx_cls, flush];
                let t = CACurrentMediaTime();
                let _: () = msg_send![&*r, beginFrameAtTime: t, timeStamp: std::ptr::null::<objc2_core_video::CVTimeStamp>()];
                let _: () = msg_send![&*r, addUpdateRect: cg_rect([0.0, 0.0, f64::from(W), f64::from(H)])];
                let _: () = msg_send![&*r, render];
                let _: () = msg_send![&*r, endFrame];
            }
            let cb = mtl_queue.commandBuffer().expect("fence cb");
            cb.commit();
            cb.waitUntilCompleted();
            let mut bgra = vec![0u8; (W * H * 4) as usize];
            // SAFETY: reads `W * H * 4` bytes from the shared `tex`.
            unsafe {
                tex.getBytes_bytesPerRow_fromRegion_mipmapLevel(
                    std::ptr::NonNull::new(bgra.as_mut_ptr().cast()).unwrap(),
                    (W * 4) as usize,
                    MTLRegion {
                        origin: MTLOrigin { x: 0, y: 0, z: 0 },
                        size: MTLSize { width: W as usize, height: H as usize, depth: 1 },
                    },
                    0,
                );
            }
            // Note: CARenderer outputs bottom-up rows into MTLTexture for flipped root (y_top = H - 1 - y_logical).
            bgra
        };

        let sample_px = |buf: &[u8], x: u32, y_logical: u32| -> [u8; 4] {
            let y_mtl = H - 1 - y_logical;
            let i = ((y_mtl * W + x) * 4) as usize;
            [buf[i + 2], buf[i + 1], buf[i], buf[i + 3]]
        };
        let assert_near = |got: [u8; 4], want: [u8; 4], label: &str| {
            for c in 0..4 {
                assert!(
                    got[c].abs_diff(want[c]) <= 2,
                    "{label}: got {got:?}, expected {want:?}"
                );
            }
        };

        // Helper that executes ONE full frame step (alpha rebind -> evaluate_frame -> SurfaceRenderer
        // + optional overlay fill on CPU over the rendered Metal buffer -> MacVideoLayers::present -> CARenderer).
        let mut step_frame = |vl: &mut MacVideoLayers,
                              premultiplied: &mut bool,
                              draws: &[SurfaceDraw],
                              overlays: &[([u32; 4], [u8; 4])],
                              live_resize: bool|
         -> Vec<u8> {
            if let Some(p) = vl.take_alpha() {
                *premultiplied = p;
            }
            let instances: Vec<Instance> = overlays
                .iter()
                .map(|&(r, _)| {
                    rect_instance([r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32])
                })
                .collect();
            let _ = vl.evaluate_frame(
                draws,
                &instances,
                1.0,
                *premultiplied,
                true,
                false,
                false,
                MacColorSpace::Srgb,
                false,
                live_resize,
                false,
            );
            sr.set_punched(vl.punched_keys());
            sr.set_skipped(vl.skipped_keys());
            sr.prepare(&gpu.device, &gpu.queue, draws, (W, H));
            let mut enc = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("handoff test"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &target.view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: f64::from(BG[0]) / 255.0,
                                g: f64::from(BG[1]) / 255.0,
                                b: f64::from(BG[2]) / 255.0,
                                a: 1.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                });
                for i in 0..sr.len() {
                    sr.draw_main(&mut pass, i, crate::render::OFFSCREEN_FORMAT, rune_paint::Blend::SourceOver);
                }
            }
            target.copy(&mut enc);
            sr.submit(&gpu.queue, enc);
            let mut bgra = target.read(&gpu.device);
            // Composite any simulated Rune overlays painted AFTER the video onto `bgra` (premultiplied Over).
            for &(rect, rgba) in overlays {
                let sa = f32::from(rgba[3]) / 255.0;
                for y in rect[1]..(rect[1] + rect[3]).min(H) {
                    for x in rect[0]..(rect[0] + rect[2]).min(W) {
                        let i = ((y * W + x) * 4) as usize;
                        let da = f32::from(bgra[i + 3]) / 255.0;
                        let out_a = sa + da * (1.0 - sa);
                        let blend_ch = |sc: u8, dc: u8| -> u8 {
                            ((f32::from(sc) * sa + f32::from(dc) * (1.0 - sa)).round()).clamp(0.0, 255.0) as u8
                        };
                        bgra[i] = blend_ch(rgba[0], bgra[i]);
                        bgra[i + 1] = blend_ch(rgba[1], bgra[i + 1]);
                        bgra[i + 2] = blend_ch(rgba[2], bgra[i + 2]);
                        bgra[i + 3] = (out_a * 255.0).round().clamp(0.0, 255.0) as u8;
                    }
                }
            }
            let next_metal_pb = metal_pb_rgba(&bgra);
            next_metal_pb.tag_io_surface_srgb();
            let is_opaque = !*premultiplied;
            vl.present(1.0, MacColorSpace::Srgb, None, || {
                // SAFETY: updates `metal_sim.opaque` and `metal_sim.contents` atomically inside `CATransaction`.
                unsafe {
                    let _: () = msg_send![&*metal_sim, setOpaque: Bool::new(is_opaque)];
                    let raw: *const AnyObject = next_metal_pb.io_surface_ptr().unwrap().cast();
                    let _: () = msg_send![&*metal_sim, setContents: raw];
                }
                held_metal_pb = Some(next_metal_pb);
            });
            composite_and_read(&root)
        };

        let surf_a = NativeSurface::new();
        let surf_b = NativeSurface::new();
        let push_color = |s: &NativeSurface, id: u64, c: [u8; 4]| {
            let pb = make_rgba_pixel_buffer_fill(64, 48, ColorInfo::default(), |_, _| c);
            s.push(pb, id).expect("push");
        };
        let draw_rect = |s: &NativeSurface, r: [f32; 4]| SurfaceDraw {
            surface: s.clone(),
            rect: r,
            radii: [0.0; 4],
            clip: [0.0, 0.0, W as f32, H as f32],
            fade: [0; 4],
            opacity: 1.0,
            fit: SurfaceFit::Stretch,
            filter: ImageFilter::Nearest,
            place: SurfacePlace::CENTRED,
            before_instance: 0,
        };

        let r_main = [10.0, 20.0, 80.0, 60.0];
        let c1 = [220, 60, 50, 255];
        let c2 = [50, 180, 70, 255];
        let c3 = [40, 110, 230, 255];
        let c4 = [230, 170, 40, 255];
        let c5 = [180, 60, 210, 255];
        let c6 = [40, 200, 190, 255];
        let c7 = [210, 110, 60, 255];
        let c8 = [120, 210, 90, 255];
        let c_cover_1 = [20, 20, 25, 255]; // Cover scene color (distinct from c8!)
        let c_cover_2 = [25, 25, 30, 255];
        let c_src_b = [240, 220, 40, 255];

        // Frame 1: initial Drawn frame (color #1)
        push_color(&surf_a, 1, c1);
        let f1 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert_near(sample_px(&f1, 50, 50), c1, "F1 Drawn");
        assert_near(sample_px(&f1, 5, 5), BG, "F1 bg");
        assert!(!premultiplied, "unobstructed stays opaque");

        // Frame 2: promotes to Overlay (z=1.25, CAMetalLayer stays Opaque!)
        push_color(&surf_a, 2, c2);
        let f2 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Overlay));
        assert!(!premultiplied, "Overlay keeps CAMetalLayer Opaque");
        assert_near(sample_px(&f2, 50, 50), c2, "F2 Overlay");

        // Frame 3: zero-redraw fast update on Overlay (color #3)
        push_color(&surf_a, 3, c3);
        let fast = vl.try_fast_update(&[draw_rect(&surf_a, r_main)], 1.0, false, false, MacColorSpace::Srgb, false);
        assert_eq!(fast, FastUpdate::Updated);
        let f3 = composite_and_read(&root);
        assert_near(sample_px(&f3, 50, 50), c3, "F3 Overlay fast update");

        // Frame 4: Dialog opens over right half of preview (x=50..100, y=30..70, opaque white dialog)
        let dialog_rect = [50, 30, 50, 40];
        let dialog_col = [245, 245, 245, 255];
        push_color(&surf_a, 4, c4);
        let f4 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[(dialog_rect, dialog_col)], false);
        assert_near(sample_px(&f4, 25, 50), c4, "F4 Dialog open: unobstructed video pixel");
        assert_near(sample_px(&f4, 70, 50), dialog_col, "F4 Dialog open: dialog strictly above video");

        // Frame 5 & 6: Rebinds PostMultiplied and promotes to Underlay + PUNCH with dialog still on top
        push_color(&surf_a, 5, c5);
        let f5 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[(dialog_rect, dialog_col)], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Underlay));
        assert!(premultiplied);
        assert_near(sample_px(&f5, 25, 50), c5, "F5 Underlay video pixel");
        assert_near(sample_px(&f5, 70, 50), dialog_col, "F5 Underlay dialog strictly above video");

        // Frame 6: Dialog closes -> transitions Underlay -> Overlay seamlessly (premultiplied still true)
        push_color(&surf_a, 6, c6);
        let f6 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Overlay));
        assert_near(sample_px(&f6, 25, 50), c6, "F6 Dialog closed left");
        assert_near(sample_px(&f6, 70, 50), c6, "F6 Dialog closed right");

        // Frame 6b: Dialog reopens within OPAQUE_AFTER -> direct Overlay -> Underlay reparent
        let f6b = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[(dialog_rect, dialog_col)], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Underlay));
        assert_near(sample_px(&f6b, 25, 50), c6, "F6b Direct Overlay->Underlay video");
        assert_near(sample_px(&f6b, 70, 50), dialog_col, "F6b Direct Overlay->Underlay dialog on top");

        // Frame 6c: Dialog closes again + OPAQUE_AFTER elapses -> returns CAMetalLayer to Opaque seamlessly
        let f6c = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Overlay));
        assert_near(sample_px(&f6c, 50, 50), c6, "F6c Overlay before Opaque return");
        assert!(vl.opaque_due(crate::time::now() + OPAQUE_AFTER + Duration::from_millis(10)));
        let f6d = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        let f6e = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert!(!premultiplied, "CAMetalLayer returned to Opaque after OPAQUE_AFTER");
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Overlay));
        assert_near(sample_px(&f6d, 50, 50), c6, "F6d Opaque return transition frame");
        assert_near(sample_px(&f6e, 50, 50), c6, "F6e Opaque steady Overlay");

        // Frame 7: Live resize starts (rect moves/grows -> Drawn immediately, zero stale/black pixels)
        let r_resized = [16.0, 24.0, 96.0, 72.0];
        push_color(&surf_a, 7, c7);
        let f7 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_resized)], &[], true);
        assert_eq!(vl.entries[0].phase, Phase::Drawn);
        assert_near(sample_px(&f7, 60, 60), c7, "F7 Live resize video");
        assert_near(sample_px(&f7, 12, 22), BG, "F7 Old top-left outside resized video is clean BG");

        // Frame 8 & 9: Resize ends -> settles at new rect and re-promotes to Overlay
        push_color(&surf_a, 8, c8);
        let f8a = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_resized)], &[], false);
        assert_near(sample_px(&f8a, 60, 60), c8, "F8a Resize end settle");
        let f8b = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_resized)], &[], false);
        assert_eq!(vl.entries[0].phase, Phase::Layered(LayerMode::Overlay));
        assert_near(sample_px(&f8b, 60, 60), c8, "F8b Resize end Overlay");

        // Frame 9: COVER PRESSED! Uncovered picture `c8` MUST vanish on this exact frame!
        // Cover scene `c_cover_1` arrives + Cover banner ([16, 24, 96, 16], dark red) overlaps top strip.
        let cover_banner = ([16, 24, 96, 16], [190, 40, 40, 255]);
        push_color(&surf_a, 9, c_cover_1);
        let f9 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_resized)], &[cover_banner], false);
        assert_near(sample_px(&f9, 60, 30), cover_banner.1, "F9 Cover banner immediately visible");
        assert_near(sample_px(&f9, 60, 70), c_cover_1, "F9 Cover picture immediately replaces uncovered c8");
        assert_ne!(sample_px(&f9, 60, 70), c8, "F9 ZERO stale uncovered pixels allowed after Cover");

        // Frame 10: Cover steady frame #2
        push_color(&surf_a, 10, c_cover_2);
        let f10 = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_resized)], &[cover_banner], false);
        assert_near(sample_px(&f10, 60, 30), cover_banner.1, "F10 Cover banner");
        assert_near(sample_px(&f10, 60, 70), c_cover_2, "F10 Cover steady picture");

        // Frame 11: Projector / second preview opens side-by-side (source A left, source B right)
        let r_left = [8.0, 20.0, 64.0, 48.0];
        let r_right = [84.0, 20.0, 64.0, 48.0];
        push_color(&surf_a, 11, c1);
        push_color(&surf_b, 1, c_src_b);
        let f11a = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_left), draw_rect(&surf_b, r_right)], &[], false);
        assert_near(sample_px(&f11a, 40, 44), c1, "F11a Source A");
        assert_near(sample_px(&f11a, 116, 44), c_src_b, "F11a Source B (no cross-source leak)");
        let f11b = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_left), draw_rect(&surf_b, r_right)], &[], false);
        assert_eq!(vl.entries.len(), 2);
        assert_near(sample_px(&f11b, 40, 44), c1, "F11b Source A layered");
        assert_near(sample_px(&f11b, 116, 44), c_src_b, "F11b Source B layered");

        // Frame 12: Engine lost (0 surfaces mounted) -> all video layers detached atomically, pure BG!
        let f12 = step_frame(&mut vl, &mut premultiplied, &[], &[], false);
        assert_near(sample_px(&f12, 40, 44), BG, "F12 Engine lost left is clean BG");
        assert_near(sample_px(&f12, 116, 44), BG, "F12 Engine lost right is clean BG");
        assert!(!vl.has_host_layer(), "F12 zero host layers left behind after engine loss");

        // Frame 13: Automatic fallback when CALayer creation fails -> stays Drawn in Metal with
        // zero black/transparent frames and zero hosted sublayers.
        vl.fail_layer_alloc = true;
        push_color(&surf_a, 13, c2);
        let f13a = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        let f13b = step_frame(&mut vl, &mut premultiplied, &[draw_rect(&surf_a, r_main)], &[], false);
        assert!(vl.layer_refused, "failed layer allocation must latch layer_refused fallback");
        assert!(!vl.has_layered(), "fallback must keep surface in Metal Drawn phase");
        assert!(!vl.has_host_layer(), "fallback must mount zero CALayer hosts");
        assert_near(sample_px(&f13a, 50, 50), c2, "F13a Automatic fallback frame 1 exact video");
        assert_near(sample_px(&f13b, 50, 50), c2, "F13b Automatic fallback frame 2 exact video");
    }
}