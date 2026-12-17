//! Shared headless capture harness for `rune-fx` compositor-layer integration tests.
//!
//! Reuses one headless `Gpu` per process (matching Rune's internal test cache, which is gated on
//! `rune`'s own `#[cfg(test)]`) and one `HeadlessStepper` per `(scale, srgb, transparent)` key
//! within each test, reading raw uncompressed RGBA8 pixels directly instead of creating a fresh
//! `App`/device and round-tripping through PNG files on every capture.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};

use rune::color::hex;
use rune::compose::{Compositor, Frame};
use rune::render::{EffectPhase, EffectSite, Gpu, KIND_EFFECT};
use rune::tooling::{HeadlessPixelFormat, HeadlessStepper, HeadlessStepperConfig};
use rune::{App, AppSpec, Cx, El, el};
use rune_fx::{
    Fx, FxFrame, FxLayer, FxOptions, FxRenderer, FxSlot, GlowParams, MeshGradientParams, Shape,
};

pub type ViewFn = fn(&(), &mut Cx<()>) -> El;
pub type Formats = Arc<Mutex<Vec<(rune_gpu::TextureFormat, bool)>>>;

type EffectFn = Box<dyn FnMut(u32) -> Fx>;

const VIEWPORT: (f32, f32) = (96.0, 96.0);

fn empty_view(_: &(), _: &mut Cx<()>) -> El {
    el().size(VIEWPORT.0, VIEWPORT.1)
}

thread_local! {
    static CURRENT_VIEW: Cell<(ViewFn, u64)> = const { Cell::new((empty_view as ViewFn, 0)) };
}

fn dispatch_view(state: &(), cx: &mut Cx<()>) -> El {
    let (view, seq) = CURRENT_VIEW.with(Cell::get);
    let child = view(state, cx);
    // A fresh sibling key per shot forces the runtime to unmount the prior subtree (including
    // `stick_bottom` scroll state and live bindings) while keeping `Renderer` and `FxRenderer`.
    el().size(VIEWPORT.0, VIEWPORT.1).child(child.key(format!("shot-{seq}")))
}

struct ViewGuard;

impl Drop for ViewGuard {
    fn drop(&mut self) {
        CURRENT_VIEW.with(|slot| slot.set((empty_view as ViewFn, 0)));
    }
}

struct ActiveShot {
    formats: Formats,
    effect: EffectFn,
}

impl Default for ActiveShot {
    fn default() -> Self {
        Self { formats: Arc::default(), effect: Box::new(|_| dusk()) }
    }
}

struct ShotGuard(Rc<RefCell<ActiveShot>>);

impl Drop for ShotGuard {
    fn drop(&mut self) {
        *self.0.borrow_mut() = ActiveShot::default();
    }
}

struct Dusk {
    fx: Option<FxRenderer>,
    active: Rc<RefCell<ActiveShot>>,
}

impl Compositor<()> for Dusk {
    fn release_gpu(&mut self) {
        self.fx = None;
    }

    fn render(&mut self, f: &mut Frame<'_, ()>) {
        let (device, queue, size) = (f.device, f.queue, f.size);
        let marks = f.rt.marks();
        let slots: Vec<(u32, rune::render::Instance, u32)> = f.rt.instances().iter().enumerate()
            .filter(|(_, i)| i.params[1] == KIND_EFFECT)
            .map(|(n, i)| (n as u32, *i, marks.get(n).copied().unwrap_or(1)))
            .collect();
        let (layers, formats) = {
            let mut shot = self.active.borrow_mut();
            let formats = Arc::clone(&shot.formats);
            let effect = &mut shot.effect;
            let layers: Vec<FxLayer> = slots.iter()
                .map(|(_, i, m)| {
                    let k = i.params[3];
                    let [x, y, w, h] = i.rect.map(|v| v / k);
                    let r = i.radii.iter().fold(0.0f32, |a, v| a.max(v.abs())) / k;
                    effect(*m).on(Shape::rounded(x, y, w, h, r)).at(1.0).opacity(i.fill[3])
                })
                .collect();
            (layers, formats)
        };
        let fx = self.fx.get_or_insert_with(|| FxRenderer::new(device, f.format, FxOptions::default()));
        fx.set_srgb_blend(f.srgb_blend());
        fx.add_format(device, f.ui.layer_format());
        let placements: Vec<_> = slots.iter().map(|(_, i, _)| FxSlot::default().scale(i.params[3]).clip(i.clip, i.fade)).collect();
        fx.prepare_with_slots(device, queue, &FxFrame { viewport: [size.0, size.1], scale: 1.0, layers: &layers, backdrop: None, sources: &[] }, &placements);
        let clear = f.rt.clear_color();
        f.prepare_ui();
        f.ui.draw_with_backdrop(f.encoder, f.target, clear, &mut |phase, s: &EffectSite<'_>| match phase {
            EffectPhase::Backdrop(enc) => {
                if let (Some(bd), Some(k)) = (s.backdrop, slots.iter().position(|(at, _, _)| *at == s.index)) {
                    fx.blur_backdrop(device, queue, enc, bd, k);
                }
            }
            EffectPhase::Draw(pass) => {
                {
                    let mut seen = formats.lock().unwrap();
                    let entry = (s.format, s.in_layer);
                    if !seen.contains(&entry) { seen.push(entry); }
                }
                if let Some(k) = slots.iter().position(|(at, _, _)| *at == s.index) {
                    assert_eq!(s.scale, slots[k].1.params[3]);
                    fx.draw_layer_in(pass, s.format, s.origin, k);
                }
            }
        });
    }
}

static SHARED_GPU: Mutex<Option<Arc<Gpu>>> = Mutex::new(None);

fn cached_gpu() -> Option<Arc<Gpu>> {
    let mut retired = None;
    let found = {
        let mut slot = SHARED_GPU.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|gpu| gpu.is_lost()) {
            retired = slot.take();
        }
        slot.clone()
    };
    // Drop any evicted GPU handle outside the mutex.
    drop(retired);
    found
}

fn remember_gpu(gpu: &Arc<Gpu>) {
    if gpu.is_lost() {
        return;
    }
    let retired = {
        let mut slot = SHARED_GPU.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_none_or(|existing| existing.is_lost()) {
            slot.replace(Arc::clone(gpu))
        } else {
            None
        }
    };
    drop(retired);
}

fn clear_cached_gpu(failed: &Arc<Gpu>) {
    let retired = {
        let mut slot = SHARED_GPU.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_some_and(|existing| Arc::ptr_eq(existing, failed)) {
            slot.take()
        } else {
            None
        }
    };
    drop(retired);
}

struct Slot {
    key: (u32, bool, bool),
    active: Rc<RefCell<ActiveShot>>,
    stepper: HeadlessStepper<()>,
    rendered: bool,
}

/// Per-test headless stepper cache that drops on the test's stack (never inside TLS teardown).
pub struct Harness {
    slots: Vec<Slot>,
    next_seq: u64,
}

impl Harness {
    pub fn new() -> Option<Self> {
        if !Gpu::test_adapter_available() {
            return None;
        }
        Some(Self { slots: Vec::new(), next_seq: 0 })
    }

    fn slot_mut(&mut self, scale: u32, srgb: bool, transparent: bool) -> &mut Slot {
        let key = (scale, srgb, transparent);
        if let Some(pos) = self.slots.iter().position(|s| s.key == key) {
            return &mut self.slots[pos];
        }
        let pixel_format = if srgb {
            HeadlessPixelFormat::SrgbRgba8
        } else {
            HeadlessPixelFormat::LinearBlendSrgbRgba8
        };
        let make_cfg = || {
            HeadlessStepperConfig::default()
                .size(VIEWPORT.0, VIEWPORT.1)
                .scale(scale as f32)
                .transparent(transparent)
                .pixel_format(pixel_format)
                .gpu_timestamps(false)
        };
        let make_app = |active: Rc<RefCell<ActiveShot>>| {
            App::new(AppSpec::new("in-layer", VIEWPORT, || (), dispatch_view))
                .transparent(transparent)
                .compositor(Dusk { fx: None, active })
        };
        let active = Rc::new(RefCell::new(ActiveShot::default()));
        let stepper = if let Some(gpu) = cached_gpu() {
            match HeadlessStepper::with_gpu(make_app(Rc::clone(&active)), Arc::clone(&gpu), make_cfg()) {
                Ok(stepper) => stepper,
                Err(_) => {
                    clear_cached_gpu(&gpu);
                    let fresh = HeadlessStepper::new(make_app(Rc::clone(&active)), make_cfg()).unwrap();
                    remember_gpu(fresh.gpu());
                    fresh
                }
            }
        } else {
            let fresh = HeadlessStepper::new(make_app(Rc::clone(&active)), make_cfg()).unwrap();
            remember_gpu(fresh.gpu());
            fresh
        };
        self.slots.push(Slot { key, active, stepper, rendered: false });
        self.slots.last_mut().unwrap()
    }

    fn capture(
        &mut self,
        name: &'static str,
        view: ViewFn,
        srgb: bool,
        formats: Formats,
        scale: u32,
        transparent: bool,
        effect: EffectFn,
    ) -> (u32, Vec<u8>) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let seq = self.next_seq;
        CURRENT_VIEW.with(|cell| cell.set((view, seq)));
        let _view_guard = ViewGuard;

        let slot = self.slot_mut(scale, srgb, transparent);
        {
            let mut shot = slot.active.borrow_mut();
            shot.formats = formats;
            shot.effect = effect;
        }
        let _shot_guard = ShotGuard(Rc::clone(&slot.active));

        if slot.rendered {
            slot.stepper.update(|_, _| {});
        }
        drop(slot.stepper.step_by(0.0).unwrap_or_else(|e| panic!("snap {name}: {e}")));
        slot.rendered = true;
        let frame = slot.stepper.read_rgba_buffer().unwrap_or_else(|e| panic!("read {name}: {e}"));
        (frame.width, frame.bytes)
    }

    pub fn snap(&mut self, name: &'static str, view: ViewFn, srgb: bool, formats: Formats) -> (u32, Vec<u8>) {
        self.snap_with(name, view, srgb, formats, 1, dusk)
    }

    pub fn snap_at(&mut self, name: &'static str, view: ViewFn, srgb: bool, formats: Formats, scale: u32) -> (u32, Vec<u8>) {
        self.snap_with(name, view, srgb, formats, scale, dusk)
    }

    pub fn snap_with(&mut self, name: &'static str, view: ViewFn, srgb: bool, formats: Formats, scale: u32, effect: fn() -> Fx) -> (u32, Vec<u8>) {
        self.capture(name, view, srgb, formats, scale, false, Box::new(move |_| effect()))
    }

    pub fn snap_by_mark(&mut self, name: &'static str, view: ViewFn, srgb: bool, formats: Formats, effect: fn(u32) -> Fx) -> (u32, Vec<u8>) {
        self.capture(name, view, srgb, formats, 1, false, Box::new(effect))
    }

    pub fn snap_transparent(&mut self, name: &'static str, view: ViewFn, srgb: bool, mut effect: impl FnMut() -> Fx + 'static) -> (u32, Vec<u8>) {
        self.capture(name, view, srgb, Arc::default(), 1, true, Box::new(move |_| effect()))
    }
}

pub fn check_both(mut body: impl FnMut(&mut Harness, bool)) {
    let Some(mut h) = Harness::new() else { return };
    for srgb in [false, true] {
        body(&mut h, srgb);
    }
}

pub fn dusk() -> Fx {
    Fx::fill(MeshGradientParams::dusk())
}

pub fn glow(occlusion: f32) -> Fx {
    Fx::glow(GlowParams { radius: 12.0, occlusion, ..Default::default() })
}

pub fn px(rgba: &[u8], width: u32, x: u32, y: u32) -> [u8; 3] {
    let at = ((y * width + x) * 4) as usize;
    [rgba[at], rgba[at + 1], rgba[at + 2]]
}

pub fn background() -> El {
    el().size(VIEWPORT.0, VIEWPORT.1).fill(hex("#202020").unwrap())
}

pub fn plain(_: &(), _: &mut Cx<()>) -> El {
    background().child(rune::effect(1).absolute(16.0, 16.0).size(64.0, 64.0))
}

pub fn faded_rounded(_: &(), _: &mut Cx<()>) -> El {
    background().child(
        el().size(64.0, 64.0).absolute(16.0, 16.0).opacity(0.5).clip_rounded(24.0)
            .child(rune::effect(1).absolute(0.0, 0.0).size(64.0, 64.0))
            .child(el().absolute(48.0, 48.0).size(8.0, 8.0).fill(hex("#0000ff").unwrap())),
    )
}
