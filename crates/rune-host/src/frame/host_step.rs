//! Shared host frame sequencer: one definition of the order every host (window, overlay, Apple
//! layer, headless, virtual desktop, and web) drives a frame through.
//!
//! The sequence is governed by an explicit phase state machine ([`Phase`], [`Event`],
//! [`Effect`], [`step`]) so every ordering invariant — acquiring a drawable before stepping on
//! normal frames, stepping before acquiring on quiet timer frames without double-stepping on a
//! miss, dropping the old drawable before post-step reconfiguration and re-acquisition, and
//! reporting presentation to [`FrameClock`] and interaction timing — is enforced in one place.
//! Each host supplies only its host-specific work through [`FrameHost`].

#[doc(hidden)] pub mod machine;

#[doc(hidden)] pub use machine::*;

use crate::frame::clock::FrameClock;
use crate::machine::Effects;
use crate::render::{Gpu, Renderer};
use crate::runtime::RuntimeCore;
use crate::time::Instant;
use crate::window::Missed;

/// Host-specific callbacks driven in one shared order by [`run`].
#[doc(hidden)] pub trait FrameHost {
    /// Acquired drawable handle held across the step and dropped before any post-step
    /// reconfiguration/re-acquisition. Zero-sized `()` for offscreen and CPU hosts.
    type Drawable;
    /// Prepared render state passed from [`Self::prepare_render`] through [`Self::render`] to
    /// [`Self::submit_and_present`].
    type Prepared;

    /// Decides whether a frame proceeds and which path it takes (normal draw, quiet resting timer,
    /// pre-stepped multi-window render, or skip).
    fn gate(&mut self) -> Gate;

    /// Optional CPU work-interval budget for an admitted visible frame on macOS. Returning `None`
    /// (the default) skips work-interval bracketing for hidden, prewarm, or headless frames.
    #[cfg(target_os = "macos")]
    #[inline]
    fn work_interval_budget(&self) -> Option<std::time::Duration> { None }

    /// Moves an animated window frame before surface reconfiguration and drawable acquisition.
    #[inline]
    fn before_acquire(&mut self) {}

    /// Whether the surface/renderer blend mode or format needs updating before acquisition.
    #[inline]
    fn needs_reblend(&self) -> bool { false }

    /// Reconfigures the surface and rebuilds the renderer to match `rt.srgb_blend()`. Returns
    /// `false` when the surface refused the new configuration.
    #[inline]
    fn reblend(&mut self) -> bool { true }

    /// Steps a resting timer frame before acquiring a drawable (only called after
    /// [`Gate::QuietTimer`]).
    #[inline]
    fn step_quiet(&mut self) -> StepInfo {
        unreachable!("host returned Gate::QuietTimer without implementing step_quiet")
    }

    /// Whether the quiet timer frame produced identical pixels and needs no presentation.
    #[inline]
    fn is_unchanged(&mut self, _info: &StepInfo) -> bool { false }

    /// Syncs platform state and stops pacing when a quiet timer frame skips presentation.
    #[inline]
    fn on_unchanged(&mut self, _info: &StepInfo) {}

    /// Prepares pacing or present-worker state once a quiet timer frame discovers it must draw.
    #[inline]
    fn on_quiet_will_draw(&mut self) {}

    /// Acquires the next drawable.
    fn acquire(&mut self) -> Acquire<Self::Drawable>;

    /// Advances the frame clock and runs the runtime pass for this frame.
    fn step_runtime(&mut self) -> StepInfo;

    /// Checks after stepping whether the acquired drawable must be replaced (macOS native
    /// materials or `Tx::set_srgb_blend`), treated as missed, or dropped as unchanged.
    #[inline]
    fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck { PostStepCheck::Keep }

    /// Rebuilds or reconfigures after [`run`] has dropped the old drawable, right before the
    /// replacement [`Self::acquire`]. Returning `false` ends the frame with
    /// `Missed::Unconfigured`.
    #[inline]
    fn prepare_reacquire(&mut self, _reason: ReacquireReason, _info: &mut StepInfo) -> bool { true }

    /// Called immediately after [`run`] drops an acquired drawable early (before post-step
    /// reacquisition, diagnostic miss, Wayland content-resize hold, or unchanged abort) so hosts
    /// can release frame-texture tracking before any surface teardown or reconfiguration.
    #[inline]
    fn on_drawable_dropped(&mut self) {}

    /// Handles a missed acquire or failed reconfiguration. `stepped` is `true` iff the runtime
    /// already stepped for this frame, so the host must not step it a second time.
    #[inline]
    fn on_missed(&mut self, _missed: Missed, _stepped: bool) {}

    /// Syncs host state and requests after stepping (clipboard, IME, cursor, secure input, help,
    /// hit regions, unsupported request dropping, headless popups/placement).
    #[inline]
    fn sync_after_step(&mut self, _info: &mut StepInfo) {}

    /// Uploads images, prepares native surfaces, and creates the view and command encoder.
    fn prepare_render(&mut self, drawable: Self::Drawable, info: &mut StepInfo) -> RenderPrep<Self::Prepared>;

    /// Encodes either the app's custom compositor or the default UI pass. Returns `true` when a
    /// compositor reported that it is still animating.
    fn render(&mut self, prepared: &mut Self::Prepared, info: &StepInfo) -> bool;

    /// Submits GPU work, presents the drawable, performs any post-present GPU sync, and returns
    /// the submission timestamp recorded on the frame clock and interaction tracker.
    fn submit_and_present(&mut self, prepared: Self::Prepared, info: &StepInfo) -> Instant;

    /// Supplies the wall-clock [`FrameClock`] (when the host has one) and [`RuntimeCore`] so
    /// [`run`] itself records presentation on both the clock and interaction latency tracker.
    fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore);

    /// Updates idle/presented state, frame reports, traces, and next-frame scheduling.
    #[inline]
    fn settle(&mut self, _submitted: Instant, _info: &StepInfo) {}
}

enum GateAction {
    Done(Outcome),
    FrameMove,
    QuietStep,
    PreReblend,
}

enum PostStepDrop {
    Reacquire(ReacquireReason),
    #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
    Miss(Missed, Outcome),
    #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
    Hold(Outcome),
    #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
    Unchanged(Outcome),
}

#[cold]
#[inline(never)]
fn invalid_transition() -> ! { unreachable!() }

#[inline(never)]
fn expect_effect(phase: &mut Phase, event: Event, expected: Effect) {
    let Effects::One(actual) = step(phase, event) else { invalid_transition() };
    if actual != expected { invalid_transition() }
}

#[inline(never)]
fn finish_none(phase: &mut Phase, event: Event) -> Outcome {
    let Effects::None = step(phase, event) else { invalid_transition() };
    phase.outcome()
}

#[inline(never)]
fn begin_after_gate(gate: GateKind) -> (Phase, GateAction) {
    let mut phase = Phase::Start;
    expect_effect(&mut phase, Event::Begin, Effect::Gate);
    let action = match step(&mut phase, Event::Gate(gate)) {
        Effects::None => GateAction::Done(phase.outcome()),
        Effects::One(Effect::FrameMove) => GateAction::FrameMove,
        Effects::One(Effect::QuietStep) => GateAction::QuietStep,
        Effects::One(Effect::PreReblend) => GateAction::PreReblend,
        _ => invalid_transition(),
    };
    (phase, action)
}

#[inline(never)]
fn advance_quiet(phase: &mut Phase, unchanged: bool) -> Option<Outcome> {
    let event = if unchanged { Event::QuietUnchanged } else { Event::QuietChanged };
    match step(phase, event) {
        Effects::One(Effect::Unchanged) => Some(phase.outcome()),
        Effects::One(Effect::Acquire) => None,
        _ => invalid_transition(),
    }
}

#[inline(never)]
fn advance_acquired(phase: &mut Phase, stepped: bool) {
    let expected = if stepped { Effect::PostStepCheck } else { Effect::Step };
    expect_effect(phase, Event::Acquired, expected);
    if !stepped { debug_assert_eq!(*phase, Phase::Stepping); }
}

#[cold]
#[inline(never)]
fn advance_missed(phase: &mut Phase, event: Event) -> (Missed, bool, Outcome) {
    let Effects::One(Effect::Missed { missed, stepped }) = step(phase, event) else { invalid_transition() };
    (missed, stepped, phase.outcome())
}

#[inline(never)]
fn advance_post_step(phase: &mut Phase, check: PostStepCheck) -> Option<PostStepDrop> {
    let event = match check {
        PostStepCheck::Keep => Event::PostStepKeep,
        PostStepCheck::Reacquire(reason) => Event::PostStepReacquire(reason),
        #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
        PostStepCheck::Missed(missed) => Event::PostStepMissed(missed),
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        PostStepCheck::Hold => Event::PostStepHold,
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
        PostStepCheck::Unchanged => Event::PostStepUnchanged,
    };
    match step(phase, event) {
        Effects::One(Effect::Sync) => None,
        Effects::One(Effect::DropAndReacquire(reason)) => Some(PostStepDrop::Reacquire(reason)),
        #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
        Effects::One(Effect::DropAndMiss(missed)) => Some(PostStepDrop::Miss(missed, phase.outcome())),
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        Effects::One(Effect::DropAndHold) => Some(PostStepDrop::Hold(phase.outcome())),
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
        Effects::One(Effect::DropAndUnchanged) => Some(PostStepDrop::Unchanged(phase.outcome())),
        _ => invalid_transition(),
    }
}

#[inline(never)]
fn record_presented(
    phase: &mut Phase,
    clock: Option<&mut FrameClock>,
    rt: &mut RuntimeCore,
    submitted: Instant,
    presents_at: Option<Instant>,
) {
    expect_effect(phase, Event::Presented, Effect::RecordPresented);
    if let Some(clock) = clock { clock.presented_core(rt, submitted); }
    rt.interaction_presented(submitted, presents_at);
    expect_effect(phase, Event::Recorded, Effect::Settle);
}

#[cold]
#[inline(never)]
fn finish_missed<H: FrameHost>(phase: &mut Phase, event: Event, host: &mut H) -> Outcome {
    let (missed, stepped, outcome) = advance_missed(phase, event);
    host.on_missed(missed, stepped);
    outcome
}

#[inline]
fn run_acquire<H: FrameHost>(phase: &mut Phase, host: &mut H, stepped: bool) -> Result<H::Drawable, Outcome> {
    match host.acquire() {
        Acquire::Ready(drawable) => {
            advance_acquired(phase, stepped);
            Ok(drawable)
        }
        Acquire::Missed(missed) => Err(finish_missed(phase, Event::AcquireMissed(missed), host)),
    }
}

#[inline]
fn reblend_and_acquire<H: FrameHost>(phase: &mut Phase, host: &mut H, stepped: bool) -> Result<H::Drawable, Outcome> {
    if !host.needs_reblend() || host.reblend() {
        expect_effect(phase, Event::ReblendOk, Effect::Acquire);
        return run_acquire(phase, host, stepped);
    }
    Err(finish_missed(phase, Event::ReblendFailed, host))
}

#[cold]
#[inline(never)]
fn handle_post_step_drop<H: FrameHost>(
    phase: &mut Phase,
    host: &mut H,
    info: &mut StepInfo,
    drawable: H::Drawable,
    action: PostStepDrop,
) -> Result<H::Drawable, Outcome> {
    drop(drawable);
    host.on_drawable_dropped();
    match action {
        PostStepDrop::Reacquire(reason) => {
            let reacquired = if host.prepare_reacquire(reason, info) {
                host.acquire()
            } else {
                Acquire::Missed(Missed::Unconfigured)
            };
            match reacquired {
                Acquire::Ready(next) => {
                    expect_effect(phase, Event::Reacquired, Effect::PostStepCheck);
                    Ok(next)
                }
                Acquire::Missed(missed) => Err(finish_missed(phase, Event::ReacquireMissed(missed), host)),
            }
        }
        #[cfg(any(test, feature = "test-hooks", feature = "frame-profile"))]
        PostStepDrop::Miss(missed, outcome) => {
            host.on_missed(missed, true);
            Err(outcome)
        }
        #[cfg(any(test, feature = "test-hooks", all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android"))))]
        PostStepDrop::Hold(outcome) => Err(outcome),
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "macos"))]
        PostStepDrop::Unchanged(outcome) => {
            host.on_unchanged(info);
            Err(outcome)
        }
    }
}

#[inline]
fn run_step<H: FrameHost>(host: &mut H) -> Result<Outcome, Outcome> {
    let gate = host.gate();
    let (mut phase, action) = begin_after_gate(gate.kind());
    if let GateAction::Done(outcome) = action {
        return Err(outcome);
    }
    #[cfg(target_os = "macos")]
    let _work_interval = host
        .work_interval_budget()
        .and_then(crate::frame::work_interval::begin);
    let (mut drawable, mut info) = match action {
        GateAction::Done(outcome) => return Err(outcome),
        GateAction::FrameMove => {
            host.before_acquire();
            expect_effect(&mut phase, Event::FrameMoved, Effect::PreReblend);
            let drawable = reblend_and_acquire(&mut phase, host, false)?;
            let info = host.step_runtime();
            expect_effect(&mut phase, Event::Stepped, Effect::PostStepCheck);
            (drawable, info)
        }
        GateAction::QuietStep => {
            let info = host.step_quiet();
            if let Some(outcome) = advance_quiet(&mut phase, host.is_unchanged(&info)) {
                host.on_unchanged(&info);
                return Err(outcome);
            }
            host.on_quiet_will_draw();
            (run_acquire(&mut phase, host, true)?, info)
        }
        GateAction::PreReblend => {
            let Gate::PreStepped(info) = gate else { invalid_transition() };
            (reblend_and_acquire(&mut phase, host, true)?, info)
        }
    };
    while let Some(action) = advance_post_step(&mut phase, host.post_step_check(&mut info)) {
        drawable = handle_post_step_drop(&mut phase, host, &mut info, drawable, action)?;
    }
    host.sync_after_step(&mut info);
    expect_effect(&mut phase, Event::Synced, Effect::Prepare);
    let mut prepared = match host.prepare_render(drawable, &mut info) {
        RenderPrep::Ready(prepared) => {
            expect_effect(&mut phase, Event::Prepared, Effect::Render);
            prepared
        }
        #[cfg(any(test, feature = "test-hooks", target_os = "windows", target_os = "linux", target_os = "macos", target_arch = "wasm32"))]
        RenderPrep::Abort => return Err(finish_none(&mut phase, Event::PrepareAborted)),
    };
    let comp_animating = host.render(&mut prepared, &info);
    info.animating |= comp_animating;
    expect_effect(&mut phase, Event::Rendered, Effect::Present);
    let submitted = host.submit_and_present(prepared, &info);
    let (clock, rt) = host.present_targets();
    record_presented(&mut phase, clock, rt, submitted, info.presents_at);
    host.settle(submitted, &info);
    Ok(finish_none(&mut phase, Event::Settled))
}

/// Runs one frame through the shared [`step`] state machine for `host`.
#[doc(hidden)] pub fn run<H: FrameHost>(host: &mut H) -> Outcome {
    match run_step(host) {
        Ok(outcome) | Err(outcome) => outcome,
    }
}

/// Uploads dirty images, optionally kicks off asynchronous native-surface pipeline compilation,
/// runs `before_surfaces` (for example Windows DirectComposition video layers), prepares native
/// surfaces, and registers the frame wake for off-thread pipeline builds.
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn prepare_gpu_resources_with(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    async_surfaces: bool,
    before_surfaces: impl FnOnce(&mut Renderer, &RuntimeCore),
) {
    renderer.upload_images(&gpu.device, &gpu.queue, &mut rt.images);
    #[cfg(feature = "native-surface")]
    if async_surfaces {
        crate::render::runtime_hooks::build_gpu_surfaces(renderer, &gpu.device, rt);
    }
    before_surfaces(renderer, rt);
    #[cfg(feature = "native-surface")]
    crate::render::runtime_hooks::prepare_gpu_surfaces(renderer, &gpu.device, &gpu.queue, rt, size);
    #[cfg(not(feature = "native-surface"))]
    let _ = size;
    sync_effect_slices(renderer, rt);
    crate::render::runtime_hooks::set_sync_element_shaders(
        renderer,
        rt.has_pending_frame_captures(),
    );
    if async_surfaces {
        renderer.set_frame_wake(rt.live_wake());
    }
    watch_element_shaders(renderer, gpu, rt);
}

/// Polls settled async element-shader compilations on `renderer` and syncs their statuses into
/// `rt` before a frame's view runs. Returns `true` when at least one shader watched by the last
/// committed view changed status (marking `rt` dirty and disabling loop-only stepping).
#[inline]
#[doc(hidden)] pub fn flush_element_shader_statuses(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) -> bool {
    crate::render::runtime_hooks::flush_element_shader_statuses(renderer, gpu, rt)
}

/// Registers `rt`'s watched shader hashes on `renderer` so queued or in-flight background
/// prewarm compiles wake `rt.live_wake()` on settlement, and notifies `rt` immediately if any
/// newly watched shader is already cached (`Ready`) or known `Failed`.
#[inline]
#[doc(hidden)] pub fn watch_element_shaders(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
) {
    crate::render::runtime_hooks::watch_element_shaders(renderer, gpu, rt);
}

/// Syncs per-frame shader, mask, motion-blur, scroll-fade-blur, and backdrop-filter slices from
/// `rt` into `renderer`, skipping any slice whose pending records already match.
#[inline]
#[doc(hidden)] pub fn sync_effect_slices(renderer: &mut Renderer, rt: &RuntimeCore) {
    renderer.core.layers.frame_seq = renderer.core.layers.frame_seq.max(rt.frame.frame_seq);
    renderer.core.sync_effect_slices(
        rt.element_shaders(),
        rt.layer_masks(),
        rt.layer_motion_blurs(),
        rt.layer_scroll_fade_blurs(),
        rt.layer_drop_shadows(),
        rt.backdrop_filters(),
    );
    renderer.set_layer_render_effects(rt.layer_render_effects());
    renderer.set_presence_blur_cohort(rt.presence_blur_cohort());
    renderer.set_backdrop_blur_batching(rt.backdrop_blur_batching());
    renderer.set_effect_backdrops(rt.effect_backdrops());
    renderer.set_spatial_nodes(rt.spatial_nodes());
}

/// Whether active or just-retired non-identity spatial nodes require a whole-frame redraw.
#[inline]
#[doc(hidden)] pub fn spatial_forces_whole_frame(
    had_non_identity: bool,
    cur_non_identity: bool,
    renderer_non_identity: bool,
    spatial_hints_usable: bool,
) -> bool {
    (had_non_identity || cur_non_identity || renderer_non_identity) && !spatial_hints_usable
}

/// Returns the spatial table to install on the flat `prepare_ui` fallback (`&[]` when all
/// active spatial nodes are `IDENTITY`, clearing any prior non-identity slots).
#[inline]
#[doc(hidden)] pub fn flat_fallback_spatial_nodes(
    rt: &RuntimeCore,
) -> &[rune_paint::SpatialNode] {
    if rt.has_non_identity_spatial_nodes() { rt.spatial_nodes() } else { &[] }
}

/// Uploads dirty images and prepares native surfaces (with async build and frame wake when
/// `async_surfaces` is true).
#[cfg_attr(target_arch = "wasm32", allow(dead_code))]
#[inline]
#[doc(hidden)] pub fn prepare_gpu_resources(
    renderer: &mut Renderer,
    gpu: &Gpu,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    async_surfaces: bool,
) {
    prepare_gpu_resources_with(renderer, gpu, rt, size, async_surfaces, |_, _| {});
}

/// When [`create_frame_encoder`] runs a non-blocking `Device::poll(Poll)` relative to
/// `Device::create_command_encoder`.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[doc(hidden)] pub enum EncoderPoll {
    Skip,
    BeforeCreate,
    AfterCreate,
}

/// Selects the per-frame non-blocking `Device::poll(Poll)` order for `(backend, _vendor)`.
///
/// `direct_vulkan` and `direct_dx12` retire completed submissions via explicit fence polling:
/// live Vulkan polls *after* `create_command_encoder` (bounding Mesa ANV's binding-table pool
/// without NVIDIA Vulkan churn), while live D3D12 polls *before* `create_command_encoder` on
/// every frame for all vendors (including Intel `0x8086`) so completed command buffers and
/// upload slabs are retired continuously under `reap_lock` (with completion callbacks running
/// outside `reap_lock`) instead of accumulating into a deferred batch stall. Metal, GL, WebGPU,
/// Noop, and lost devices skip polling.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub const fn encoder_poll_order(backend: rune_gpu::Backend, _vendor: u32, lost: bool) -> EncoderPoll {
    if lost { return EncoderPoll::Skip; }
    match backend {
        rune_gpu::Backend::Vulkan => EncoderPoll::AfterCreate,
        rune_gpu::Backend::Dx12 => EncoderPoll::BeforeCreate,
        _ => EncoderPoll::Skip,
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn create_frame_encoder_with<E>(
    backend: rune_gpu::Backend,
    vendor: u32,
    lost: bool,
    create: impl FnOnce() -> E,
    poll: impl FnOnce() -> Result<rune_gpu::PollStatus, rune_gpu::health::PollFailed>,
    mark_lost: impl FnOnce(),
) -> E {
    match encoder_poll_order(backend, vendor, lost) {
        EncoderPoll::Skip => create(),
        EncoderPoll::BeforeCreate => {
            if matches!(poll(), Err(rune_gpu::health::PollFailed::Lost)) { mark_lost(); }
            create()
        }
        EncoderPoll::AfterCreate => {
            let encoder = create();
            if matches!(poll(), Err(rune_gpu::health::PollFailed::Lost)) { mark_lost(); }
            encoder
        }
    }
}

/// Creates a frame command encoder and runs a non-blocking `Device::poll(Poll)` on live
/// `direct_vulkan` (after creation) and live `direct_dx12` (before creation, all vendors) so
/// completed command buffers, upload slabs, and callbacks are reaped every frame.
#[cfg(not(target_arch = "wasm32"))]
#[inline]
#[doc(hidden)] pub fn create_frame_encoder(gpu: &Gpu) -> rune_gpu::CommandEncoder {
    let (backend, lost) = (gpu.backend(), gpu.is_lost());
    let vendor = gpu.vendor();
    create_frame_encoder_with(
        backend,
        vendor,
        lost,
        || gpu.device.create_command_encoder(&Default::default()),
        || rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::Poll),
        || gpu.mark_lost(),
    )
}

/// Default UI render pass when a host has no custom [`crate::Compositor`]: uploads glyph atlas
/// and instance buffers, then draws into `target` with `clear`.
#[inline]
#[doc(hidden)] pub fn draw_ui(
    renderer: &mut Renderer,
    gpu: &Gpu,
    encoder: &mut rune_gpu::CommandEncoder,
    target: &rune_gpu::TextureView,
    rt: &mut RuntimeCore,
    size: (u32, u32),
    clear: [f32; 4],
) {
    crate::compose::draw_default_ui(
        renderer,
        &gpu.device,
        &gpu.queue,
        encoder,
        target,
        rt,
        size,
        clear,
    );
}

#[cfg(test)]
mod post_step_unchanged_tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::*;

    struct TestDrawable(Rc<RefCell<Vec<&'static str>>>);

    impl Drop for TestDrawable {
        fn drop(&mut self) {
            self.0.borrow_mut().push("drop_drawable");
        }
    }

    struct TestHost {
        log: Rc<RefCell<Vec<&'static str>>>,
        check: PostStepCheck,
    }

    impl FrameHost for TestHost {
        type Drawable = TestDrawable;
        type Prepared = ();

        fn gate(&mut self) -> Gate {
            self.log.borrow_mut().push("gate");
            Gate::Draw
        }

        fn acquire(&mut self) -> Acquire<Self::Drawable> {
            self.log.borrow_mut().push("acquire");
            Acquire::Ready(TestDrawable(Rc::clone(&self.log)))
        }

        fn step_runtime(&mut self) -> StepInfo {
            self.log.borrow_mut().push("step_runtime");
            StepInfo::default()
        }

        fn post_step_check(&mut self, _info: &mut StepInfo) -> PostStepCheck {
            self.log.borrow_mut().push("post_step_check");
            self.check
        }

        fn on_drawable_dropped(&mut self) {
            self.log.borrow_mut().push("on_drawable_dropped");
        }

        fn on_unchanged(&mut self, _info: &StepInfo) {
            self.log.borrow_mut().push("on_unchanged");
        }

        fn on_missed(&mut self, _missed: Missed, _stepped: bool) {
            self.log.borrow_mut().push("on_missed");
        }

        fn sync_after_step(&mut self, _info: &mut StepInfo) {
            self.log.borrow_mut().push("sync_after_step");
        }

        fn prepare_render(
            &mut self,
            _drawable: Self::Drawable,
            _info: &mut StepInfo,
        ) -> RenderPrep<Self::Prepared> {
            self.log.borrow_mut().push("prepare_render");
            RenderPrep::Ready(())
        }

        fn render(&mut self, _prepared: &mut Self::Prepared, _info: &StepInfo) -> bool {
            self.log.borrow_mut().push("render");
            false
        }

        fn submit_and_present(&mut self, _prepared: Self::Prepared, _info: &StepInfo) -> Instant {
            unreachable!("unchanged post-step frame must not present")
        }

        fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
            unreachable!("unchanged post-step frame must not record present")
        }

        fn settle(&mut self, _submitted: Instant, _info: &StepInfo) {
            self.log.borrow_mut().push("settle");
        }
    }

    #[test]
    fn post_step_unchanged_transitions_to_done_with_drop_and_unchanged() {
        for reacquired in [0, 1, MAX_POST_STEP_REACQUIRES] {
            let mut phase = Phase::PostStepChecking { reacquired };
            let effects = step(&mut phase, Event::PostStepUnchanged);
            assert_eq!(phase, Phase::Done(Outcome::Unchanged));
            assert_eq!(effects, Effects::one(Effect::DropAndUnchanged));
        }
    }

    #[test]
    fn run_drops_drawable_before_callbacks_on_post_step_unchanged() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let mut host = TestHost {
            log: Rc::clone(&log),
            check: PostStepCheck::Unchanged,
        };
        assert_eq!(run(&mut host), Outcome::Unchanged);
        assert_eq!(
            log.borrow().as_slice(),
            &[
                "gate",
                "acquire",
                "step_runtime",
                "post_step_check",
                "drop_drawable",
                "on_drawable_dropped",
                "on_unchanged",
            ]
        );
    }
}
