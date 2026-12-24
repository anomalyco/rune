//! Pictures that stand still, shown by Core Animation straight from their `IOSurface`.
//!
//! The picture goes on a `CALayer` under the window's Metal layer, and the window punches its
//! place out of its own pixels. A new frame then only changes the layer's contents: no drawable
//! and no Metal work.
//!
//! The hole is cut where the picture would have been painted, so whatever the window paints
//! later (menus, handles, banners) and the picture's rounded corners stay the window's, above
//! it. The window paints the picture itself while it moves, during a live resize or a capture,
//! and where something over it reads the pixels below (a backdrop blur, a blend mode).
//!
//! A layer comes, moves or goes in one `CATransaction` with the drawable of the frame that
//! punches or paints its place, so a hole never shows without its picture.
//!
//! Off unless the app starts with `RUNE_VIDEO_LAYER=1`: the window server reads the frames
//! themselves, so their producer must leave a surface alone until its `PixelBuffer` is released.

#![allow(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;
use std::sync::Mutex;
use std::time::Duration;

use objc2::rc::{Retained, autoreleasepool};
use objc2::runtime::{AnyClass, AnyObject, Bool};
use objc2::{MainThreadMarker, msg_send, sel};
use objc2_core_foundation::{CGFloat, CGPoint, CGRect, CGSize};
use rune_media::native_surface::macos::PixelBuffer;
use rune_media::native_surface::{ImageFilter, PunchState, SurfaceDraw, place};
use rune_paint::{Blend, Instance, Kind};

use crate::system_material::{CONTENT_LAYER_Z_POSITION, PresentFlag};
use crate::time::Instant;

/// Above the system materials (`0.0`), below the Metal layer (`CONTENT_LAYER_Z_POSITION`).
const Z_POSITION: CGFloat = 0.5;

/// How long no picture wants a layer before the Metal layer is opaque again.
const OPAQUE_AFTER: Duration = Duration::from_secs(2);

/// When to look again for frames the window server has let go of, if no newer frame does.
/// It keeps a replaced one until the next refresh (at most 22 ms later on a 60 Hz display).
const LOOK_AGAIN: Duration = Duration::from_millis(25);

/// Minimum delay before checking `IOSurfaceIsInUse` on a newly replaced frame, because
/// `CATransaction::commit()` does not flush until an enclosing implicit transaction ends.
const POST_FLUSH_WAIT: Duration = Duration::from_millis(4);

/// After a retired frame stays in use this long (e.g. a sleeping display), poll less often
/// instead of force-releasing a surface the window server may still be scanning out.
const SLOW_AFTER: Duration = Duration::from_secs(1);
const LOOK_AGAIN_SLOW: Duration = Duration::from_millis(250);

/// What a window's frame is like for the pictures in it.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Frame {
    pub(crate) scale: f32,
    /// The Metal layer is composited over what is under it.
    pub(crate) blended: bool,
    /// Compilation state of the pipeline that punches a picture's place out.
    pub(crate) punch: PunchState,
    /// An opaque sRGB window that is neither being resized nor captured.
    pub(crate) plain: bool,
}

/// Where a picture is, in device pixels. The same two frames running means it stands still.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Place {
    /// The whole picture, `[x, y, width, height]`.
    image: [f32; 4],
    /// The part of it that shows, `[x0, y0, x1, y1]`.
    shown: [f32; 4],
    scale: f32,
}

struct Picture {
    revision: u64,
    buffer: PixelBuffer,
}

/// A picture on its layer, as last committed.
struct OnLayer {
    layer: Retained<AnyObject>,
    place: Place,
    picture: Picture,
}

struct Entry {
    key: usize,
    last: Option<Place>,
    /// What the layer shows once this frame presents. None: the window paints the picture.
    next: Option<OnLayer>,
    now: Option<OnLayer>,
}

/// The Metal layer going back to opaque, which spares the window server a blend.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Opaque {
    #[default]
    Idle,
    /// At this instant; the window wakes for it.
    At(Instant),
    /// That instant came: the next frame does it.
    Owed,
}

struct HostLayers {
    root: Retained<AnyObject>,
    metal: Retained<AnyObject>,
}

/// One window's pictures on layers.
pub(crate) struct VideoLayers {
    on: bool,
    host: Option<HostLayers>,
    flag: Rc<Cell<PresentFlag>>,
    entries: Vec<Entry>,
    /// Pictures no longer drawn, whose layers go as this frame presents.
    leaving: Vec<(usize, OnLayer)>,
    /// Replaced frames the window server may still be reading, and since when.
    retired: Vec<(PixelBuffer, Instant)>,
    look_again: Option<Instant>,
    /// `prepare` ran for the frame about to present.
    prepared: bool,
    /// Another frame is needed for a picture to reach its layer.
    again: bool,
    pending_alpha: Option<bool>,
    opaque: Opaque,
    alpha_refused: bool,
}

impl VideoLayers {
    pub(crate) fn new(flag: Rc<Cell<PresentFlag>>) -> Self {
        Self {
            on: std::env::var_os("RUNE_VIDEO_LAYER").is_some_and(|v| v == "1"),
            host: None,
            flag,
            entries: Vec::new(),
            leaving: Vec::new(),
            retired: Vec::new(),
            look_again: None,
            prepared: false,
            again: false,
            pending_alpha: None,
            opaque: Opaque::Idle,
            alpha_refused: false,
        }
    }

    /// Whether the app asked for layers.
    pub(crate) fn on(&self) -> bool {
        self.on
    }

    /// Whether surface `key` is on a layer, so a newer frame of it leaves the window as it is.
    pub(crate) fn shows(&self, key: usize) -> bool {
        self.entries.iter().any(|e| e.key == key && e.now.is_some())
    }

    /// Whether any surface is on a layer.
    pub(crate) fn any(&self) -> bool {
        self.entries.iter().any(|e| e.now.is_some())
    }

    /// The surfaces whose places this frame punches out: the ones `prepare` left to layers, or
    /// in a frame it didn't see, the ones on layers now.
    pub(crate) fn punched(&self) -> Vec<usize> {
        let punched = |e: &&Entry| if self.prepared { e.next.is_some() } else { e.now.is_some() };
        self.entries.iter().filter(punched).map(|e| e.key).collect()
    }

    pub(crate) fn take_again(&mut self) -> bool {
        std::mem::take(&mut self.again)
    }

    /// Whether the window must draw even if nothing in it changed.
    pub(crate) fn needs_frame(&self) -> bool {
        self.pending_alpha.is_some() || self.opaque == Opaque::Owed
    }

    /// Whether the Metal layer should blend with what is under it (true) or be opaque (false),
    /// when that is to change before the next frame.
    pub(crate) fn take_alpha(&mut self) -> Option<bool> {
        self.pending_alpha.take()
    }

    pub(crate) fn alpha_refused(&mut self) {
        self.alpha_refused = true;
    }

    /// When the window next wakes for its layers.
    pub(crate) fn deadline(&self) -> Option<Instant> {
        let opaque = match self.opaque {
            Opaque::At(at) => Some(at),
            Opaque::Idle | Opaque::Owed => None,
        };
        opaque.into_iter().chain(self.look_again).min()
    }

    /// Runs what `deadline` was for. Returns whether the window should draw.
    pub(crate) fn wake(&mut self, now: Instant) -> bool {
        if self.look_again.is_some_and(|at| at <= now) {
            self.release_unused(now);
        }
        let due = matches!(self.opaque, Opaque::At(at) if at <= now);
        if due {
            self.opaque = Opaque::Owed;
        }
        due
    }

    /// Before a frame is painted: which pictures it leaves to layers. Returns true when the
    /// drawable must be taken again, to present in a transaction.
    pub(crate) fn prepare(
        &mut self,
        draws: &[SurfaceDraw],
        instances: &[Instance],
        frame: Frame,
        surface: &wgpu::Surface<'_>,
    ) -> bool {
        if !self.on {
            return false;
        }
        if !draws.is_empty() {
            let host = crate::gpu::with_layer(surface, host_layers).flatten();
            if self.host.as_ref().map(|h| Retained::as_ptr(&h.metal)) != host.as_ref().map(|h| Retained::as_ptr(&h.metal)) {
                let had_host = self.host.is_some();
                self.clear();
                if had_host {
                    let mut flag = self.flag.get();
                    flag.reset_written();
                    self.flag.set(flag);
                }
                self.host = host;
            }
        }
        let sync = self.plan(draws, instances, frame);
        self.present_in_transaction(sync, surface)
    }

    /// Returns whether a layer comes, moves or goes with this frame.
    fn plan(&mut self, draws: &[SurfaceDraw], instances: &[Instance], frame: Frame) -> bool {
        self.prepared = true;
        self.again = false;
        let mut wanted = false;
        let isolated = crate::render::isolated_surfaces(draws, instances);
        for (i, d) in draws.iter().enumerate() {
            let key = d.surface.key();
            let picture = (frame.plain && self.host.is_some() && !isolated[i] && !read_below(i, draws, instances))
                .then(|| layerable(i, draws, frame.scale))
                .flatten();
            let at = self.entries.iter().position(|e| e.key == key).unwrap_or_else(|| {
                self.entries.push(Entry { key, last: None, next: None, now: None });
                self.entries.len() - 1
            });
            let entry = &mut self.entries[at];
            entry.next = None;
            let last = std::mem::replace(&mut entry.last, picture.as_ref().map(|(place, _)| *place));
            let Some((place, picture)) = picture else { continue };
            if last != Some(place) {
                // It may stand still from here on.
                self.again = true;
                continue;
            }
            if frame.punch == PunchState::Failed {
                continue;
            }
            wanted = true;
            if frame.blended && frame.punch == PunchState::Ready {
                let layer = entry.now.as_ref().map(|now| now.layer.clone()).or_else(new_layer);
                entry.next = layer.map(|layer| OnLayer { layer, place, picture });
            } else if !self.alpha_refused {
                self.again = true;
            }
        }
        let leaving = &mut self.leaving;
        self.entries.retain_mut(|e| {
            let drawn = draws.iter().any(|d| d.surface.key() == e.key);
            if !drawn && let Some(now) = e.now.take() {
                leaving.push((e.key, now));
            }
            drawn
        });
        self.follow_alpha(wanted, frame.blended);
        !self.leaving.is_empty()
            || self.entries.iter().any(|e| e.next.as_ref().map(|n| n.place) != e.now.as_ref().map(|n| n.place))
    }

    /// Asks for a blended Metal layer while a picture wants a layer, and for an opaque one once
    /// none has for `OPAQUE_AFTER`.
    fn follow_alpha(&mut self, wanted: bool, blended: bool) {
        if wanted || !blended {
            self.opaque = Opaque::Idle;
            self.pending_alpha = (wanted && !blended && !self.alpha_refused).then_some(true);
            return;
        }
        let now = crate::time::now();
        match self.opaque {
            Opaque::Idle => self.opaque = Opaque::At(now + OPAQUE_AFTER),
            Opaque::At(at) if now < at => {}
            Opaque::At(_) | Opaque::Owed => {
                self.opaque = Opaque::Idle;
                self.pending_alpha = Some(false);
                self.again = true;
            }
        }
    }

    /// Presents the frame, with the layers that change in the same transaction.
    pub(crate) fn present(&mut self, surface: Option<&wgpu::Surface<'_>>, present: impl FnOnce()) {
        let same = |e: &Entry| match (&e.next, &e.now) {
            (None, None) => true,
            (Some(next), Some(now)) => next.place == now.place && next.picture.revision == now.picture.revision,
            _ => false,
        };
        let was_prepared = std::mem::take(&mut self.prepared);
        if !was_prepared || (self.leaving.is_empty() && self.entries.iter().all(same)) {
            for entry in &mut self.entries {
                entry.next = None;
            }
            present();
            if was_prepared {
                self.release_present_flag(surface);
            }
            return;
        }
        let now = crate::time::now();
        let transaction = Transaction::begin();
        for (_, gone) in std::mem::take(&mut self.leaving) {
            self.take_off(gone, now);
        }
        for i in 0..self.entries.len() {
            let entry = &mut self.entries[i];
            match (entry.next.take(), entry.now.take()) {
                (None, None) => {}
                (None, Some(gone)) => self.take_off(gone, now),
                (Some(next), old) => {
                    if old.as_ref().is_none_or(|old| old.place != next.place) {
                        next.put(self.host.as_ref());
                    }
                    if old.as_ref().is_none_or(|old| old.picture.revision != next.picture.revision) {
                        next.show();
                        self.retired.extend(old.map(|old| (old.picture.buffer, now)));
                    }
                    self.entries[i].now = Some(next);
                }
            }
        }
        present();
        drop(transaction);
        self.release_unused(now);
        self.release_present_flag(surface);
    }

    /// Shows the newest frames of the pictures on layers, in a window with nothing else to
    /// draw. Returns false when the window has to draw after all.
    pub(crate) fn swap(&mut self, draws: &[SurfaceDraw], frame: Frame) -> bool {
        if !self.any() {
            return true;
        }
        if !frame.plain || !self.leaving.is_empty() {
            return false;
        }
        let mut newer = Vec::new();
        for (at, entry) in self.entries.iter().enumerate() {
            let Some(now) = &entry.now else { continue };
            let picture = draws
                .iter()
                .position(|d| d.surface.key() == entry.key)
                .and_then(|i| layerable(i, draws, frame.scale));
            match picture {
                Some((place, picture)) if place == now.place => {
                    if picture.revision != now.picture.revision {
                        newer.push((at, picture));
                    }
                }
                _ => return false,
            }
        }
        let now = crate::time::now();
        if !newer.is_empty() {
            let _transaction = Transaction::begin();
            for (at, picture) in newer {
                let Some(shown) = &mut self.entries[at].now else { continue };
                let old = std::mem::replace(&mut shown.picture, picture);
                shown.show();
                self.retired.push((old.buffer, now));
            }
        }
        self.release_unused(now);
        true
    }

    /// Discards an unpresented `prepare` plan after a missed drawable so a later pose-only frame
    /// cannot commit stale `entry.next` / `leaving` state or keep `presentsWithTransaction` set.
    pub(crate) fn cancel(&mut self, surface: Option<&wgpu::Surface<'_>>) {
        self.prepared = false;
        for entry in &mut self.entries {
            entry.next = None;
        }
        // Layers moved into `leaving` during `plan` are still mounted until `present` runs.
        for (key, gone) in std::mem::take(&mut self.leaving) {
            if let Some(entry) = self.entries.iter_mut().find(|e| e.key == key) {
                if entry.now.is_none() {
                    entry.now = Some(gone);
                } else {
                    self.take_off(gone, crate::time::now());
                }
            } else {
                self.entries.push(Entry { key, last: None, next: None, now: Some(gone) });
            }
        }
        self.release_present_flag(surface);
    }

    /// Takes every picture off its layer: the window hid, closes or lost its GPU.
    pub(crate) fn clear(&mut self) {
        let gone: Vec<_> = self
            .leaving
            .drain(..)
            .map(|(_, gone)| gone)
            .chain(self.entries.drain(..).filter_map(|e| e.now))
            .collect();
        if !gone.is_empty() || !self.retired.is_empty() {
            let now = crate::time::now();
            if !gone.is_empty() {
                let _transaction = Transaction::begin();
                for gone in gone {
                    self.take_off(gone, now);
                }
            }
            self.schedule_look_again(now);
        } else {
            self.look_again = None;
        }
        self.release_present_flag(None);
        if self.on {
            PixelBuffer::clear_tagged_io_surfaces();
        }
        self.host = None;
        self.prepared = false;
        self.again = false;
        self.pending_alpha = None;
        self.opaque = Opaque::Idle;
    }

    fn take_off(&mut self, gone: OnLayer, now: Instant) {
        // SAFETY: a live `CALayer`, on the main thread.
        unsafe {
            let _: () = msg_send![&*gone.layer, removeFromSuperlayer];
        }
        self.retired.push((gone.picture.buffer, now));
    }

    /// Hands back the replaced frames the window server has finished with. Never force-releases a
    /// surface while `IOSurfaceIsInUse` remains true, and waits one post-flush tick before
    /// inspecting newly replaced frames.
    fn release_unused(&mut self, now: Instant) {
        self.retired.retain(|(buffer, since)| {
            now.saturating_duration_since(*since) < POST_FLUSH_WAIT || buffer.io_surface_is_in_use()
        });
        self.schedule_look_again(now);
    }

    fn schedule_look_again(&mut self, now: Instant) {
        self.look_again = (!self.retired.is_empty()).then(|| {
            let all_old = self
                .retired
                .iter()
                .all(|(_, since)| now.saturating_duration_since(*since) >= SLOW_AFTER);
            now + if all_old { LOOK_AGAIN_SLOW } else { LOOK_AGAIN }
        });
    }

    /// Returns whether drawables start to present in the current transaction with this call.
    fn present_in_transaction(&self, on: bool, surface: &wgpu::Surface<'_>) -> bool {
        let mut flag = self.flag.get();
        let changed = flag.video_layers(on);
        self.flag.set(flag);
        if let Some(on) = changed {
            crate::platform::macos::present_with_transaction(surface, on);
        }
        changed == Some(true)
    }

    fn release_present_flag(&self, surface: Option<&wgpu::Surface<'_>>) {
        if let Some(surface) = surface {
            self.present_in_transaction(false, surface);
            return;
        }
        let mut flag = self.flag.get();
        let changed = flag.video_layers(false);
        self.flag.set(flag);
        if let Some(on) = changed
            && let Some(host) = &self.host
            && MainThreadMarker::new().is_some()
        {
            // SAFETY: `host.metal` is a live retained layer on the main thread; tests use a plain
            // `CALayer` stand-in, so check `respondsToSelector:` before calling `CAMetalLayer`'s setter.
            unsafe {
                let responds: Bool =
                    msg_send![&*host.metal, respondsToSelector: sel!(setPresentsWithTransaction:)];
                if responds.as_bool() {
                    let _: () = msg_send![&*host.metal, setPresentsWithTransaction: Bool::new(on)];
                }
            }
        }
    }
}

struct Orphaned {
    buffers: Vec<PixelBuffer>,
    running: bool,
}

static ORPHANED: Mutex<Orphaned> = Mutex::new(Orphaned {
    buffers: Vec::new(),
    running: false,
});

/// Holds `PixelBuffer`s still marked `IOSurfaceIsInUse` when `VideoLayers` drops on a single
/// shared background thread until the window server releases them.
fn retire_in_background(mut buffers: Vec<PixelBuffer>) {
    let spawn = {
        let mut state = ORPHANED.lock().unwrap_or_else(|e| e.into_inner());
        state.buffers.append(&mut buffers);
        if state.running {
            false
        } else {
            state.running = true;
            true
        }
    };
    if !spawn {
        return;
    }
    let spawned = std::thread::Builder::new()
        .name("rune-video-retire".into())
        .spawn(|| {
            let mut ticks = 0u32;
            loop {
                std::thread::sleep(if ticks < 40 { LOOK_AGAIN } else { LOOK_AGAIN_SLOW });
                ticks = ticks.saturating_add(1);
                let mut done = Vec::new();
                let empty = {
                    let mut state = ORPHANED.lock().unwrap_or_else(|e| e.into_inner());
                    let mut i = 0;
                    while i < state.buffers.len() {
                        if state.buffers[i].io_surface_is_in_use() {
                            i += 1;
                        } else {
                            done.push(state.buffers.swap_remove(i));
                        }
                    }
                    if state.buffers.is_empty() {
                        state.running = false;
                        true
                    } else {
                        false
                    }
                };
                if !done.is_empty() {
                    autoreleasepool(|_| drop(done));
                }
                if empty {
                    return;
                }
            }
        });
    if spawned.is_err() {
        let leaked = {
            let mut state = ORPHANED.lock().unwrap_or_else(|e| e.into_inner());
            state.running = false;
            std::mem::take(&mut state.buffers)
        };
        drop(leaked);
    }
}

impl Drop for VideoLayers {
    fn drop(&mut self) {
        self.clear();
        let still_in_use: Vec<PixelBuffer> = self
            .retired
            .drain(..)
            .map(|(buffer, _)| buffer)
            .filter(PixelBuffer::io_surface_is_in_use)
            .collect();
        if !still_in_use.is_empty() {
            retire_in_background(still_in_use);
        }
    }
}

impl OnLayer {
    /// Puts the layer in its place, under the window's Metal layer.
    fn put(&self, host: Option<&HostLayers>) {
        let (frame, contents) = layer_rects(&self.place);
        let Some(host) = host else { return };
        // SAFETY: live `CALayer`s, on the main thread, in a transaction without animations.
        unsafe {
            let _: () = msg_send![&*host.metal, setZPosition: CONTENT_LAYER_Z_POSITION];
            let _: () = msg_send![&*self.layer, setFrame: frame];
            let _: () = msg_send![&*self.layer, setContentsRect: contents];
            let _: () = msg_send![&*host.root, addSublayer: &*self.layer];
        }
    }

    fn show(&self) {
        let Some(contents) = self.picture.buffer.io_surface_ptr() else { return };
        // As the window's own pixels are: untagged, a wide-gamut display would stretch it.
        self.picture.buffer.tag_io_surface_srgb();
        // SAFETY: a live `CALayer` on the main thread, and an `IOSurface` that `self.picture`
        // keeps until the window server has let go of it (`VideoLayers::retired`).
        unsafe {
            let _: () = msg_send![&*self.layer, setContents: contents.cast::<AnyObject>()];
        }
    }
}

/// The window's Metal layer and the layer it is in, whose points run down from the top left as
/// Rune's do.
fn host_layers(metal: &AnyObject) -> Option<HostLayers> {
    // SAFETY: property reads of live `CALayer`s on the main thread.
    let (root, down) = unsafe {
        let root: Option<Retained<AnyObject>> = msg_send![metal, superlayer];
        let root = root?;
        let down: Bool = msg_send![&*root, contentsAreFlipped];
        (root, down.as_bool())
    };
    down.then(|| HostLayers { root, metal: objc2::Message::retain(metal) })
}

fn new_layer() -> Option<Retained<AnyObject>> {
    let class = AnyClass::get(c"CALayer")?;
    // SAFETY: a new `CALayer`, on the main thread.
    unsafe {
        let layer: Option<Retained<AnyObject>> = msg_send![class, new];
        let layer = layer?;
        let _: () = msg_send![&*layer, setOpaque: Bool::YES];
        let _: () = msg_send![&*layer, setZPosition: Z_POSITION];
        Some(layer)
    }
}

/// The frame in points of a layer under `place`, and the part of the picture it shows. It covers
/// whole device pixels, repeating the picture's edge, so the hole over it alone has soft edges.
fn layer_rects(place: &Place) -> (CGRect, CGRect) {
    let [x0, y0, x1, y1] = place.shown.map(f64::from);
    let (x0, y0, x1, y1) = (x0.floor(), y0.floor(), x1.ceil(), y1.ceil());
    let [left, top, width, height] = place.image.map(f64::from);
    let scale = f64::from(place.scale);
    let rect = |x, y, width, height| CGRect { origin: CGPoint { x, y }, size: CGSize { width, height } };
    (
        rect(x0 / scale, y0 / scale, (x1 - x0) / scale, (y1 - y0) / scale),
        rect((x0 - left) / width, (y0 - top) / height, (x1 - x0) / width, (y1 - y0) / height),
    )
}

/// Where `draws[i]` shows its picture, and the picture, if a layer shows it as the window would.
fn layerable(i: usize, draws: &[SurfaceDraw], scale: f32) -> Option<(Place, Picture)> {
    let d = &draws[i];
    // A layer has one place; an opacity below zero is a picture painted inverted.
    let once = draws.iter().filter(|o| o.surface.key() == d.surface.key()).count() == 1;
    if !once || d.opacity != 1.0 || d.fade != [0; 4] || d.filter != ImageFilter::Linear {
        return None;
    }
    let (revision, buffer, size) = d.surface.plain_io_surface()?;
    let image = place::image_rect(d.rect, size, d.fit, d.place);
    let shown = shown(d, image);
    (shown[2] > shown[0] && shown[3] > shown[1]).then_some((Place { image, shown, scale }, Picture { revision, buffer }))
}

/// The part of `rect` that `d`'s element and clip let through.
fn shown(d: &SurfaceDraw, rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let [nx, ny, nw, nh] = d.rect;
    let clip = d.clip;
    [
        x.max(nx).max(clip[0]),
        y.max(ny).max(clip[1]),
        (x + w).min(nx + nw).min(clip[2]),
        (y + h).min(ny + nh).min(clip[3]),
    ]
}

/// Whether something painted after `draws[i]` needs its pixels in the window: another picture
/// over it, or an effect that reads what is below.
fn read_below(i: usize, draws: &[SurfaceDraw], instances: &[Instance]) -> bool {
    let d = &draws[i];
    let place = shown(d, d.rect);
    let overlaps = |b: [f32; 4]| place[0] < b[2] && place[2] > b[0] && place[1] < b[3] && place[3] > b[1];
    draws[i + 1..].iter().any(|over| overlaps(shown(over, over.rect)))
        || instances[(d.before_instance as usize).min(instances.len())..].iter().any(|q| match q.kind() {
            Some(Kind::BackdropBlur | Kind::Effect) => {
                q.damage_quad_bounds().is_none_or(|(x0, y0, x1, y1)| overlaps([x0, y0, x1, y1]))
            }
            Some(Kind::Layer) => q.layer_blend() != Blend::SourceOver || !q.layer_blend_mode().is_normal(),
            Some(_) => false,
            None => true,
        })
}

/// Commits its changes when dropped, without animating them.
struct Transaction(Option<&'static AnyClass>);

impl Transaction {
    fn begin() -> Self {
        let class = AnyClass::get(c"CATransaction");
        if let Some(class) = class {
            // SAFETY: class methods on the main thread; `drop` ends what this begins.
            unsafe {
                let _: () = msg_send![class, begin];
                let _: () = msg_send![class, setDisableActions: Bool::YES];
            }
        }
        Self(class)
    }
}

impl Drop for Transaction {
    fn drop(&mut self) {
        if let Some(class) = self.0 {
            // SAFETY: ends the transaction `begin` began.
            unsafe {
                let _: () = msg_send![class, commit];
            }
        }
    }
}

#[cfg(test)]
#[path = "video_layer_tests.rs"]
mod tests;
