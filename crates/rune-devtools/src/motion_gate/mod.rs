//! A motion gate for an app's own tests: drive the real app headless on the virtual clock, record
//! every element's presented rect, visible part and opacity each frame, and list what a person
//! would see go wrong (see [`check()`] and [`RULES`]).
//!
//! An app lists cells, one scenario in one circumstance each, and runs them in a test:
//!
//! ```no_run
//! # use rune::{Cx, El, Env, Runtime, el};
//! # #[derive(Default)] struct State;
//! # fn view(_: &State, _: &mut Cx<State>) -> El { el().key("add").size(40.0, 40.0) }
//! use rune::motion_gate::{self, AllowRow, Job, Run};
//!
//! const ALLOW: &[AllowRow] = &[
//!     AllowRow::new("fade-snap", "badge", "add-row", "the badge swaps at once, by design").max(1),
//! ];
//!
//! fn add_row() -> motion_gate::Recording {
//!     let mut r = Run::new(Runtime::new(State::default(), view, (800.0, 600.0), Env::new(true, 1.0)), 120.0);
//!     r.idle(1.0);
//!     r.step(); // frame 0: the settled start
//!     r.act("tap add", |rt| Run::tap(rt, "add"));
//!     r.play(1.0);
//!     r.rec
//! }
//!
//! fn motion_gate() {
//!     motion_gate::gate_rows(vec![("add-row/wide".into(), Box::new(add_row) as Job)], ALLOW);
//! }
//! # motion_gate();
//! ```
//!
//! [`gate`] reads its settings from the environment, which `scripts/motion-audit/gate` sets:
//! `MOTION_GATE` keeps cells whose name contains it, `MOTION_GATE_OUT` names a file for the full
//! report, `MOTION_GATE_ALLOWED` lists allowed findings too, `MOTION_GATE_DUMP=<cell>|<path
//! part>[|from|to]` writes those tracks' frames to `MOTION_GATE_OUT`.dump, and
//! `MOTION_GATE_SHEET=<cell>|<frame>[|<path part>]` writes a contact strip of the frames around
//! `frame` to `MOTION_GATE_OUT`.sheet.png. An empty cell part matches any cell, and headless
//! `rune` under `RUNE_MOTION_GATE` writes them beside its report.
//!
//! Beside geometry and opacity, each element's painted properties are followed frame by frame
//! (its colours in OKLab, corners, blurs, shadow, effect payload, image and place in the paint
//! order), and the composited window as a grid of cells a few points across: a CPU raster of
//! the painter stream, or a GPU frame through [`Run::pixels`]. `snap`, `flash` and
//! `changes-twice` find a property or a region that steps, blinks or changes twice. An input
//! ([`Run::act`]), a hover or press highlight landing, a `Tx::instant` commit,
//! `El::instant_changes` and `El::motion_intent` marks keep a deliberate change from counting.
//! So does `El::motion(Spring::NONE)` written on the element itself, for the properties that
//! spring governs there (colours but text, corners, shadow, blur; `El::blur_motion(Spring::NONE)`
//! for blur alone). A `Spring::NONE` it inherits, takes from a theme or token
//! (`El::token_motion`) or gets under Reduce Motion marks nothing, since no one chose it there.

use rune_runtime_paint::paint_ext::PaintProbeCoreExt as _;
pub mod check;
#[doc(hidden)] pub mod gate;
pub mod metrics;

pub use check::{
    ActionContract, AlphaWitness, AnchorExemption, AnchorWitness, EdgePortSpec, ExclusiveInkSpec,
    ExpectedEffect, Finding, FoldWitness, FrameMeta, Handover, LumaFrame, PoseSample,
    RECORDING_VERSION, RULES, RasterSeamSpec, Recording, RevealGateSpec, RevealPredicate, Rule,
    ScrollSample, Snap, Track, ViewportWitness, WitnessSet, check, check_json, dump, rule,
    semantic_id_of, short,
};
#[cfg(feature = "png")]
pub use check::{SheetImage, sheet};
pub use gate::{Allow, AllowRow, Cell, Job, Report, allowed, gate, gate_rows, report, report_rows, run};
pub use metrics::{CellMetrics, metrics};
#[doc(hidden)] pub use gate::evidence;

use std::sync::Arc;

use crate::{ElementInfo, Runtime};

/// A frame's pixels, for [`Run::pixels`]: width, height and 8-bit sRGB RGBA rows.
pub type Pixels = (u32, u32, Vec<u8>);

#[doc(hidden)]
pub use rune_el::runtime_pods::motion_gate::VerticalThumbMetrics;

/// A runtime being recorded: every [`step`](Run::step) frames it on the virtual clock and samples
/// its element tree, what each element paints and the composited window into `rec`.
pub struct Run<S: 'static> {
    pub rt: Runtime<S>,
    pub rec: Recording,
    /// Seconds per frame.
    pub dt: f64,
    /// Reads a drawn frame for the region checks in place of the CPU raster ([`Run::pixels`]).
    #[allow(clippy::type_complexity)]
    #[doc(hidden)] pub draw: Option<Box<dyn FnMut(&mut Runtime<S>) -> Option<Pixels>>>,
    #[doc(hidden)] pub raster: Raster,
}

/// The CPU raster of a runtime's painter stream, reused while the stream is unchanged.
#[derive(Default)]
#[doc(hidden)] pub struct Raster(#[doc(hidden)] pub Option<(u64, Arc<check::raster::Grid>)>);

impl Raster {
    #[doc(hidden)] pub fn of(&mut self, rt: &crate::runtime::RuntimeCore, size: (f32, f32)) -> Arc<check::raster::Grid> {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        bytemuck::cast_slice::<_, u8>(&rt.instances).hash(&mut hasher);
        let key = hasher.finish();
        if let Some((k, g)) = &self.0 && *k == key { return g.clone(); }
        let g = Arc::new(check::raster::rasterize_with(&rt.instances, size, rt.env.scale, rt.icon_aprons(), &rt.text.glyph_shifts()));
        self.0 = Some((key, g.clone()));
        g
    }
}

/// Samples a frame `rt` just took into `rec`: why it committed, its elements, what they paint
/// and the composited window (`grid`, else the CPU raster).
#[doc(hidden)] pub fn sample(rt: &mut crate::runtime::RuntimeCore, rec: &mut Recording, raster: &mut Raster, grid: Option<Arc<check::raster::Grid>>) {
    let why = rt.take_commit_why();
    rec.commits(rt.scrolling(), why);
    let els: Vec<ElementInfo> = rt.elements();
    let paints = rt.paints();
    let probes = rt.motion_probes();
    let frame = rec.frames;
    let script_step = rec
        .inputs
        .iter()
        .rfind(|(ik, _)| *ik == frame)
        .map(|(_, what)| what.clone());
    rec.sample_presented(&els, Some(&paints), Some(&probes));
    rec.push_frame_meta(rt.frame_meta(why, script_step));
    rec.scroll_samples(rt.scroll_samples());
    for h in rt.matched_handovers() {
        rec.handover(frame, h.from, h.to, h.from_rect, h.to_rect);
    }
    let grid = grid.unwrap_or_else(|| raster.of(rt, rec.size));
    rec.grid(Some(grid));
    rec.tips.resize(rec.frames.saturating_sub(1), None);
    rec.tips.push(rt.help_tooltip().map(|t| t.1));
}

/// Records a runtime someone else steps, as headless `rune` does under `RUNE_MOTION_GATE`:
/// call [`input`](Sampler::input) for each input before its frame and
/// [`frame`](Sampler::frame) after each frame.
pub struct Sampler {
    pub rec: Recording,
    #[doc(hidden)] pub raster: Raster,
}

impl Sampler {
    pub fn new<S>(rt: &mut Runtime<S>, hz: f64) -> Self {
        Self::new_core(rt.core_mut(), hz)
    }

    #[doc(hidden)] pub fn new_core(core: &mut crate::runtime::RuntimeCore, hz: f64) -> Self {
        core.enable_paint_rank();
        Sampler { rec: Recording::new(core.viewport, hz), raster: Raster::default() }
    }

    /// An input on the next frame.
    pub fn input(&mut self, what: &str) {
        self.rec.input(what);
    }

    /// Clears what the last frame left, before `rt.frame`.
    pub fn before<S>(&mut self, rt: &mut Runtime<S>) {
        self.before_core(rt.core_mut());
    }

    #[doc(hidden)] pub fn before_core(&mut self, core: &mut crate::runtime::RuntimeCore) {
        core.begin_motion_gate_frame();
    }

    /// Samples the frame `rt` just took; `awake` is what `rt.frame` returned.
    pub fn frame<S>(&mut self, rt: &mut Runtime<S>, awake: bool) {
        self.frame_core(rt.core_mut(), awake);
    }

    #[doc(hidden)] pub fn frame_core(&mut self, core: &mut crate::runtime::RuntimeCore, awake: bool) {
        self.rec.awake.push(awake);
        sample(core, &mut self.rec, &mut self.raster, None);
    }
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
#[cfg_attr(not(any(feature = "tooling", all(debug_assertions, feature = "devtools"), test, feature = "test-hooks")), allow(dead_code))]
#[doc(hidden)] pub trait HeadlessOverlayGateExt {
    fn new_gate(&mut self, hz: f64) -> Sampler;
    fn gate_before(&mut self, gate: &mut Sampler);
    fn gate_frame(&mut self, gate: &mut Sampler, awake: bool);
}

#[cfg(not(any(target_arch = "wasm32", target_os = "ios", target_os = "android")))]
impl HeadlessOverlayGateExt for crate::overlay::headless::HeadlessOverlay {
    fn new_gate(&mut self, hz: f64) -> Sampler {
        Sampler::new_core(self.rt_mut(), hz)
    }

    fn gate_before(&mut self, gate: &mut Sampler) {
        gate.before_core(self.rt_mut());
    }

    fn gate_frame(&mut self, gate: &mut Sampler, awake: bool) {
        gate.frame_core(self.rt_mut(), awake);
    }
}

#[doc(hidden)] pub fn run_init(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, hz: f64) -> (Recording, f64) {
    core.enable_paint_rank();
    core.frame(app, 0.0);
    (Recording::new(core.viewport, hz), 1.0 / hz)
}

#[doc(hidden)] pub fn run_idle(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, dt: f64, secs: f64) {
    for _ in 0..(secs / dt).round() as usize {
        core.frame(app, dt);
    }
}

#[doc(hidden)] pub fn run_step_frame(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, rec: &mut Recording, dt: f64) {
    core.begin_motion_gate_frame();
    let played = app.playground_played();
    let t0 = crate::time::now();
    let awake = core.frame(app, dt);
    rec.frame_cpu_ms.push(t0.elapsed().as_secs_f32() * 1000.0);
    if app.playground_played() > played { rec.input("a story step's key"); }
    rec.awake.push(awake);
}

#[doc(hidden)] pub fn run_step_sample(core: &mut crate::runtime::RuntimeCore, rec: &mut Recording, raster: &mut Raster, pixels: Option<Pixels>) {
    let size = rec.size;
    let mut raw_rgba = None;
    let drawn = pixels.map(|(w, h, rgba)| {
        let g = Arc::new(check::raster::from_pixels(&rgba, w, h, size));
        raw_rgba = Some((w, h, rgba));
        g
    });
    sample(core, rec, raster, drawn);
    if let Some((w, h, rgba)) = raw_rgba {
        rec.push_rgba_pixels(w, h, &rgba);
    }
}

#[doc(hidden)] pub fn run_tap(core: &mut crate::runtime::RuntimeCore, app: &mut dyn crate::runtime::AppDriver, key: &str) {
    let (x, y) = core.find(key).unwrap_or_else(|| panic!("no {key}"));
    core.pointer_move(app, x, y);
    core.pointer_down(app, x, y);
    core.pointer_up(app, x, y);
}

impl<S: 'static> Run<S> {
    /// Records `rt` at `hz` frames a second, after its first frame. Settle it with
    /// [`idle`](Run::idle) and set the scene up, then the first [`step`](Run::step) is the settled
    /// start the first action changes.
    #[inline]
    pub fn new(mut rt: Runtime<S>, hz: f64) -> Self {
        let (core, mut app) = rt.split_mut();
        let (rec, dt) = run_init(core, &mut app, hz);
        Run { rt, rec, dt, draw: None, raster: Raster::default() }
    }

    /// Reads each recorded frame's pixels with `draw` (a GPU render of the runtime) for the
    /// region checks, in place of rasterizing its painter stream on the CPU. `None` from it
    /// falls back to the raster for that frame.
    pub fn pixels(&mut self, draw: impl FnMut(&mut Runtime<S>) -> Option<Pixels> + 'static) {
        self.draw = Some(Box::new(draw));
    }

    /// Steps `secs` unrecorded (setting up, before the run).
    #[inline]
    pub fn idle(&mut self, secs: f64) {
        let (core, mut app) = self.rt.split_mut();
        run_idle(core, &mut app, self.dt, secs);
    }

    /// Records one frame. A key a playground story's step pressed on it (`Play::press`) is an
    /// input there, as [`act`](Run::act)'s are.
    #[inline]
    pub fn step(&mut self) {
        let (core, mut app) = self.rt.split_mut();
        run_step_frame(core, &mut app, &mut self.rec, self.dt);
        let pixels = self.draw.as_mut().and_then(|draw| draw(&mut self.rt));
        run_step_sample(self.rt.core_mut(), &mut self.rec, &mut self.raster, pixels);
    }

    pub fn step_n(&mut self, n: usize) {
        for _ in 0..n {
            self.step();
        }
    }

    /// Records `secs` of frames.
    pub fn play(&mut self, secs: f64) {
        self.step_n((secs / self.dt).round() as usize);
    }

    /// An input on the next frame: `f` runs, then the frame it lands on is recorded. Motion
    /// retargeted by an input isn't held to one path.
    pub fn act(&mut self, what: &str, f: impl FnOnce(&mut Runtime<S>)) {
        self.rec.input(what);
        f(&mut self.rt);
        self.step();
    }

    /// Marks the cell's motion as over from the next frame: frames asked for well after it are
    /// `wakes-after-end`.
    pub fn quiet(&mut self) {
        self.rec.quiet_from = Some(self.rec.frames);
    }

    /// A click at the middle of the element keyed `key`.
    #[inline]
    pub fn tap(rt: &mut Runtime<S>, key: &str) {
        let (core, mut app) = rt.split_mut();
        run_tap(core, &mut app, key);
    }

    /// Checks a declarative motion invariant on the most recently sampled frame, recording an
    /// `"invariant"` finding when `!ok`.
    pub fn assert_invariant(&mut self, element: impl Into<String>, ok: bool, detail: impl Into<String>) {
        self.rec.assert_invariant(element, ok, detail);
    }

    pub fn watch_anchor(&mut self, witness: AnchorWitness) -> &mut Self {
        self.rec.watch_anchor(witness);
        self
    }

    pub fn watch_anchor_group(&mut self, viewport: Option<&str>, pairs: &[(&str, &str)]) -> &mut Self {
        self.rec.watch_anchor_group(viewport, pairs);
        self
    }

    pub fn exempt_anchor(&mut self, exemption: AnchorExemption) -> &mut Self {
        self.rec.exempt_anchor(exemption);
        self
    }

    pub fn watch_fold(&mut self, fold: FoldWitness) -> &mut Self {
        self.rec.watch_fold(fold);
        self
    }

    pub fn watch_viewport(&mut self, vp: ViewportWitness) -> &mut Self {
        self.rec.watch_viewport(vp);
        self
    }

    pub fn watch_alpha(&mut self, alpha: AlphaWitness) -> &mut Self {
        self.rec.watch_alpha(alpha);
        self
    }

    pub fn declare_exclusive_ink(&mut self, spec: ExclusiveInkSpec) -> &mut Self {
        self.rec.declare_exclusive_ink(spec);
        self
    }

    pub fn require_reveal_after(&mut self, spec: RevealGateSpec) -> &mut Self {
        self.rec.require_reveal_after(spec);
        self
    }

    pub fn watch_edge_ports(&mut self, spec: EdgePortSpec) -> &mut Self {
        self.rec.watch_edge_ports(spec);
        self
    }

    pub fn watch_raster_seam(&mut self, spec: RasterSeamSpec) -> &mut Self {
        self.rec.watch_raster_seam(spec);
        self
    }

    pub fn expect_action(&mut self, contract: ActionContract) -> &mut Self {
        self.rec.expect_action(contract);
        self
    }

    /// Marks semantic end at the next frame and steps `ticks` logical frames to verify complete
    /// host sleep (`wake-after-drain`).
    pub fn drain(&mut self, ticks: usize) {
        self.rec.drain_ticks = ticks;
        self.rec.mark_semantic_end();
        self.step_n(ticks);
    }

    pub fn require_frame_budget(&mut self, budget_ms: f32) -> &mut Self {
        self.rec.require_frame_budget(budget_ms);
        self
    }

    /// What the checker finds in the recording.
    pub fn finish(&self) -> Vec<Finding> {
        check(&self.rec)
    }
}
