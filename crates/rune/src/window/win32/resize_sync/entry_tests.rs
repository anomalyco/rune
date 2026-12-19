//! Regression tests for `BeginDrag` GPU-present synchronization, two-frame DWM composition
//! gating before `detach_dcomp`, pre-paint `WM_ERASEBKGND` suppression, stray damage disarming,
//! and capacited drag-target pixel parity across overlay/layer/cache/backdrop-blur mount and
//! unmount transitions (#2113).

use std::sync::Arc;

use super::DragResizeSync;
use super::frame::{DragFrameConsumers, DragFramePhase, DragFrameOutcome, run_drag_frame};
use super::gpu::{DragDevice, DragSeam, SharedDragTarget};
use super::machine::{DETACH_DWM_FRAMES, DcompPhase, Effect, Eligibility, Event, State, step};
use crate::machine::Seq;
use crate::frame::clock::FrameClock;
use crate::frame::encoded::FrameReports;
use crate::frame::surface_stats::SurfaceMeter;
use crate::render::{Gpu, Renderer};
use crate::window::host::app::TypedWindowApp;
use crate::window::state::Rest;
use crate::window::surface::damage::Damage;
use crate::{Color, El, Env, Runtime, col, el, text};

#[derive(Debug, PartialEq, Eq)]
enum SeamCall {
    SetValidRects(bool),
    PresentShared { wait_for_present: bool },
    DwmFrameCount,
    DetachDcomp,
    AttachDcomp,
    ReleaseSwapChain,
}

struct RecordingSeam {
    calls: Vec<SeamCall>,
    last_pixels: Vec<u8>,
    fail_present: bool,
    dwm_frame: Option<u64>,
}

impl Default for RecordingSeam {
    fn default() -> Self {
        Self {
            calls: Vec::new(),
            last_pixels: Vec::new(),
            fail_present: false,
            dwm_frame: Some(100),
        }
    }
}

impl DragSeam for RecordingSeam {
    fn present_shared(
        &mut self,
        drag: &mut DragDevice,
        target: &SharedDragTarget,
        copy_size: (u32, u32),
        ready_value: u64,
        wait_for_present: bool,
    ) -> Result<u64, String> {
        self.calls.push(SeamCall::PresentShared { wait_for_present });
        if self.fail_present {
            return Err("injected present failure".into());
        }
        let (pixels, release_value) = drag.readback_via_d3d11(target, copy_size, ready_value)?;
        self.last_pixels = pixels;
        if wait_for_present {
            // Exercise the exact post-present fence signal + CPU event wait path used by
            // `Win32DragSeam` on `BeginDrag` before sampling DWM's composition frame count.
            let done = drag.signal_post_present()?;
            drag.wait_for_release(done)?;
            return Ok(done);
        }
        Ok(release_value)
    }

    fn dwm_frame_count(&mut self) -> Option<u64> {
        self.calls.push(SeamCall::DwmFrameCount);
        self.dwm_frame
    }

    fn detach_dcomp(&mut self) -> Result<(), String> {
        self.calls.push(SeamCall::DetachDcomp);
        Ok(())
    }

    fn attach_dcomp(&mut self) -> Result<(), String> {
        self.calls.push(SeamCall::AttachDcomp);
        Ok(())
    }

    fn set_valid_rects_active(&mut self, active: bool) {
        self.calls.push(SeamCall::SetValidRects(active));
    }

    fn release_swap_chain(&mut self) {
        self.calls.push(SeamCall::ReleaseSwapChain);
    }
}

#[derive(Clone, Copy, Default)]
struct OverlayScene {
    dialog_open: bool,
    blur_popover_open: bool,
}

const fn rgb(r: f32, g: f32, b: f32) -> Color {
    Color { r, g, b, a: 1.0 }
}

fn overlay_view(s: &OverlayScene, _: &mut crate::Cx<OverlayScene>) -> El {
    let mut root = col()
        .w_full()
        .h_full()
        .fill(rgb(0.11, 0.12, 0.15))
        .padding(12.0)
        .gap(8.0)
        .child(
            el().key("cached-card")
                .w_full()
                .h(44.0)
                .radius(8.0)
                .fill(rgb(0.20, 0.45, 0.85))
                .padding(8.0)
                .cache()
                .child(text("Cached header").color(Color::WHITE)),
        )
        .child(
            el().key("body-card")
                .w_full()
                .grow(1.0)
                .radius(6.0)
                .fill(rgb(0.18, 0.19, 0.23))
                .border(1.0, Color::WHITE.alpha(0.2))
                .padding(8.0)
                .child(text("Gallery body").color(rgb(0.92, 0.93, 0.96))),
        );

    if s.dialog_open {
        root = root
            .child(
                el().key("dialog-scrim")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .fill(Color::BLACK.alpha(0.55)),
            )
            .child(
                col()
                    .key("dialog-layer")
                    .absolute(0.0, 0.0)
                    .w_full()
                    .h_full()
                    .center()
                    .child(
                        col()
                            .key("dialog-panel")
                            .size(160.0, 88.0)
                            .radius(8.0)
                            .fill(rgb(0.22, 0.24, 0.29))
                            .border(1.0, Color::WHITE.alpha(0.35))
                            .padding(10.0)
                            .scale(0.96)
                            .layer_opacity(0.88)
                            .child(text("Dialog").color(Color::WHITE)),
                    ),
            );
    }

    if s.blur_popover_open {
        root = root
            .child(
                col()
                    .key("blur-popover")
                    .absolute(24.0, 24.0)
                    .size(140.0, 72.0)
                    .radius(8.0)
                    .backdrop_blur(10.0)
                    .fill(rgb(0.16, 0.18, 0.22).alpha(0.6))
                    .border(1.0, Color::WHITE.alpha(0.3))
                    .padding(8.0)
                    .child(text("Frosted").color(Color::WHITE)),
            )
            .child(
                // Post-blur element covering the bottom-right corner inside the viewport, proving
                // the pass re-opened by `ActivePass::split` keeps viewport + scissor aligned.
                el().key("post-blur-badge")
                    .absolute(172.0, 108.0)
                    .size(48.0, 24.0)
                    .radius(4.0)
                    .fill(rgb(0.95, 0.35, 0.25)),
            );
    }

    root
}

fn render_exact_reference(
    gpu: &Gpu,
    renderer: &mut Renderer,
    rt: &mut crate::runtime::RuntimeCore,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
) -> Vec<u8> {
    let (width, height) = size;
    let tex = gpu.device.create_texture(&rune_gpu::TextureDescriptor {
        label: Some("exact resize-sync reference"),
        size: rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: rune_gpu::TextureDimension::D2,
        format,
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT | rune_gpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = tex.create_view(&Default::default());
    crate::frame::host_step::prepare_gpu_resources_with(renderer, gpu, rt, size, true, |r, _| {
        r.set_punched_surfaces(Vec::new());
    });
    renderer.next_instances(rt.paint_count(), None, &rt.instances);
    let mut encoder = gpu.device.create_command_encoder(&Default::default());
    let clear = rt.clear_color();
    crate::frame::host_step::draw_ui(renderer, gpu, &mut encoder, &view, rt, size, clear);
    let row = (width * 4).div_ceil(rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * rune_gpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let staging = gpu.device.create_buffer(&rune_gpu::BufferDescriptor {
        label: Some("exact resize-sync readback"),
        size: u64::from(row) * u64::from(height),
        usage: rune_gpu::BufferUsages::COPY_DST | rune_gpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        tex.as_image_copy(),
        rune_gpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: rune_gpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(row),
                rows_per_image: Some(height),
            },
        },
        rune_gpu::Extent3d { width, height, depth_or_array_layers: 1 },
    );
    renderer.submit(&gpu.queue, encoder);
    let slice = staging.slice(..);
    slice.map_async(rune_gpu::MapMode::Read, |_| {});
    rune_gpu::health::poll(&gpu.device, rune_gpu::PollType::wait_indefinitely()).expect("gpu poll");
    let mapped = slice.get_mapped_range().expect("mapped staging");
    let row_bytes = (width as usize) * 4;
    let mut out = vec![0u8; row_bytes * (height as usize)];
    for y in 0..height as usize {
        let start = y * (row as usize);
        out[y * row_bytes..(y + 1) * row_bytes].copy_from_slice(&mapped[start..start + row_bytes]);
    }
    out
}

fn run_one_drag_step<S: 'static>(
    sync: &mut DragResizeSync,
    gpu: &Gpu,
    renderer: &mut Renderer,
    app: &mut TypedWindowApp<S>,
    seam: &mut RecordingSeam,
    size: (u32, u32),
    format: rune_gpu::TextureFormat,
    phase: DragFramePhase,
) -> Result<DragFrameOutcome, String> {
    let now = crate::time::now();
    let mut clock = FrameClock::new(now);
    let mut meter = SurfaceMeter::new("main", Arc::default());
    let mut frame_reports = FrameReports::new(None, Some("main"));
    let mut rest = Rest::default();
    let mut damage = Damage::default();
    let mut trace = None;
    let mut trace_frames = 0;
    let mut idle = true;
    app.rt.core_mut().set_viewport((size.0 as f32, size.1 as f32), 1.0);
    let mut consumers = DragFrameConsumers {
        app,
        clock: &mut clock,
        meter: &mut meter,
        frame_reports: &mut frame_reports,
        observability: None,
        rest: &mut rest,
        rest_after: crate::window::state::rest::REST_AFTER,
        damage: &mut damage,
        trace: &mut trace,
        trace_start: Some(now),
        trace_frames: &mut trace_frames,
        trace_limit: None,
        frame_moving: false,
        idle: &mut idle,
        refresh_hz: Some(239.0),
        paced_for_stats: true,
        next_tick: None,
        base_format: format,
        damage_snapshot: None,
    };
    run_drag_frame(sync, gpu, renderer, &mut consumers, seam, size, phase, || {})
}

#[test]
fn begin_drag_suppresses_erase_waits_for_present_and_keeps_dcomp_until_dwm_advances() {
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(true);

    let mut rt = Runtime::new(OverlayScene::default(), overlay_view, (240.0, 160.0), Env::new(true, 1.0));
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let mut app = TypedWindowApp::for_test(rt, None);

    let mut sync = DragResizeSync::default();
    let mut seam = RecordingSeam { dwm_frame: Some(500), ..RecordingSeam::default() };

    // Frame 0 (`Begin`): suppress erase before `BeginPaint`, wait on the D3D11 post-present
    // fence, sample DWM's composed frame count strictly after present, and keep DComp attached.
    let out0 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (240, 160), format, DragFramePhase::Begin)
        .expect("begin drag succeeds");
    assert_eq!(out0.dwm_frame, Some(500));
    assert_eq!(
        seam.calls,
        vec![
            SeamCall::SetValidRects(true),
            SeamCall::PresentShared { wait_for_present: true },
            SeamCall::DwmFrameCount,
        ],
    );

    // Priming frame: no CPU fence wait, still samples DWM's frame count.
    seam.calls.clear();
    seam.dwm_frame = Some(501);
    let out1 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (260, 164), format, DragFramePhase::Priming)
        .expect("priming drag step succeeds");
    assert_eq!(out1.dwm_frame, Some(501));
    assert_eq!(
        seam.calls,
        vec![
            SeamCall::PresentShared { wait_for_present: false },
            SeamCall::DwmFrameCount,
        ],
    );

    // Steady-state drag frames: never block on `wait_for_present`, skip DWM timing queries,
    // and never re-detach DComp.
    seam.calls.clear();
    let out2 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (272, 168), format, DragFramePhase::Steady)
        .expect("steady drag step succeeds");
    let out3 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (300, 180), format, DragFramePhase::Steady)
        .expect("steady drag step 2 succeeds");
    assert_eq!(out2.dwm_frame, None);
    assert_eq!(out3.dwm_frame, None);
    assert_eq!(
        seam.calls,
        vec![
            SeamCall::PresentShared { wait_for_present: false },
            SeamCall::PresentShared { wait_for_present: false },
        ],
    );

    // On a `Begin` present failure, neither DWM sampling nor `detach_dcomp` runs.
    seam.calls.clear();
    seam.fail_present = true;
    let err = match run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (312, 184), format, DragFramePhase::Begin) {
        Ok(_) => panic!("expected injected present failure"),
        Err(err) => err,
    };
    assert!(err.contains("injected present failure"), "unexpected error: {err}");
    assert_eq!(
        seam.calls,
        vec![
            SeamCall::SetValidRects(true),
            SeamCall::PresentShared { wait_for_present: true },
        ],
    );

    sync.release_drag_resources();
    assert!(!sync.has_device());
}

#[test]
fn capacited_drag_target_matches_normal_across_overlay_layer_blur_cache_and_armed_damage() {
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    for (srgb_blend, format) in [
        (true, rune_gpu::TextureFormat::Bgra8Unorm),
        (false, rune_gpu::TextureFormat::Bgra8UnormSrgb),
    ] {
        let mut renderer = Renderer::new(&gpu.device, format);
        renderer.attach_gpu(&gpu);
        renderer.set_retained_damage_policy(rune_render_core::damaged::RetainedDamagePolicy::Standard);
        renderer.set_srgb_blend(srgb_blend);

        let mut rt = Runtime::new(OverlayScene::default(), overlay_view, (240.0, 160.0), Env::new(true, 1.0));
        rt.set_srgb_blend(srgb_blend);
        rt.frame(0.0);
        let mut app = TypedWindowApp::for_test(rt, None);
        let mut sync = DragResizeSync::default();
        let mut seam = RecordingSeam::default();

        let transitions = [
            ("closed + stray armed damage", OverlayScene { dialog_open: false, blur_popover_open: false }, (240, 160), true),
            ("dialog + scrim + isolated layer", OverlayScene { dialog_open: true, blur_popover_open: false }, (264, 176), true),
            ("dialog + backdrop_blur popover (ActivePass::split)", OverlayScene { dialog_open: true, blur_popover_open: true }, (288, 192), false),
            ("dialog closed (parked spare/retained layers)", OverlayScene { dialog_open: false, blur_popover_open: false }, (252, 168), true),
        ];

        for (label, state, size, begin_drag) in transitions {
            app.rt.state = state;
            app.rt.core_mut().set_viewport((size.0 as f32, size.1 as f32), 1.0);
            app.rt.settle_all();
            app.rt.frame(0.0);
            assert_eq!(
                app.rt.core().instances.iter().any(|i| i.kind() == Some(crate::render::Kind::BackdropBlur)),
                state.blur_popover_open,
                "backdrop blur presence must match {label}",
            );
            // Simulate a stray armed partial-damage rect whose retained buffer matches the
            // capacited drag target's full dimensions (as when shrinking from a 256-aligned size):
            // `run_drag_frame` must disarm it before `draw_ui` rather than running `draw_armed`.
            if begin_drag {
                let cap = super::gpu::grow_capacity(None, size, gpu.device.limits().max_texture_dimension_2d, false);
                renderer.arm_damage(
                    &gpu.device,
                    &gpu.queue,
                    &[[0, 0, 32, 32]],
                    app.rt.core().clear_color(),
                    cap,
                    format,
                    true,
                );
            }
            let phase = if begin_drag { DragFramePhase::Begin } else { DragFramePhase::Steady };
            run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, size, format, phase)
                .unwrap_or_else(|e| panic!("drag step failed for {label} ({format:?}): {e}"));
            let cap = sync.ring_capacity().expect("capacited ring");
            assert!(cap.0 > size.0 && cap.1 > size.1, "expected capacited target for {label}: cap={cap:?} size={size:?}");

            let expected = render_exact_reference(&gpu, &mut renderer, app.rt.core_mut(), size, format);
            let diff_pixels = seam
                .last_pixels
                .chunks_exact(4)
                .zip(expected.chunks_exact(4))
                .filter(|(a, b)| a != b)
                .count();
            assert_eq!(
                diff_pixels, 0,
                "capacited drag target diverged from exact-sized reference on {label} ({format:?}): {diff_pixels} differing pixels"
            );
            if begin_drag {
                // End the drag cleanly between overlay transitions so the next transition exercises
                // a fresh `BeginDrag` D3D11 device + ring allocation just like live drags.
                sync.release_drag_resources();
                assert!(!sync.has_device());
            }
        }

        sync.release_drag_resources();
    }
}

fn eligible() -> Eligibility {
    Eligibility {
        opt_in: true,
        opaque: true,
        overlay: false,
        dxgi_from_visual: true,
        handed_over: true,
        d3d12_live: true,
        hardware_adapter: true,
        supported_format: true,
    }
}

#[test]
fn priming_gates_detach_on_two_dwm_compositions_and_handles_reset_and_unavailability() {
    let mut seq = Seq::default();
    let mut state = State::Idle;
    let t0 = crate::time::now();

    let _ = step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::Resize { size: (640, 480), eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (640, 480), dwm_frame: 100 });
    assert_eq!(state, State::Dragging { size: (640, 480), dcomp: DcompPhase::Priming { presented_at: 100 } });

    // Same composition (delta 0) and next composition (delta 1): must NOT detach yet.
    assert!(step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: Some(100) }).into_iter().next().is_none());
    assert!(state.is_priming());
    assert!(step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: Some(101) }).into_iter().next().is_none());
    assert!(state.is_priming());

    // Counter reset (e.g. DWM restart / mode switch): re-baselines instead of detaching early.
    assert!(step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: Some(5) }).into_iter().next().is_none());
    assert_eq!(state, State::Dragging { size: (640, 480), dcomp: DcompPhase::Priming { presented_at: 5 } });
    assert!(step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: Some(6) }).into_iter().next().is_none());
    assert!(state.is_priming());

    // Once two compositions have elapsed since the baseline, DetachDcomp fires exactly once.
    let effects: Vec<_> = step(
        &mut seq,
        &mut state,
        Event::DragFramePresented { dwm_frame: Some(5 + DETACH_DWM_FRAMES) },
    ).into_iter().collect();
    assert_eq!(effects, vec![Effect::DetachDcomp]);
    assert_eq!(state, State::Dragging { size: (640, 480), dcomp: DcompPhase::Detached });
    assert!(!state.is_priming());
    assert!(step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: Some(99) }).into_iter().next().is_none());

    // Unreadable DWM frame count while priming must abort back to normal DComp resize instead
    // of leaving DComp permanently attached over a frozen surface.
    state = State::Idle;
    let _ = step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (640, 480), dwm_frame: 200 });
    let effects: Vec<_> = step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: None }).into_iter().collect();
    assert_eq!(effects, vec![Effect::AttachDcomp, Effect::ReleaseDragResources]);
    assert_eq!(state, State::Idle);

    // Quick drag that exits while still priming must still transition cleanly through Leaving.
    let _ = step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (700, 500), dwm_frame: 300 });
    assert!(state.is_priming());
    let exit_effects: Vec<_> = step(&mut seq, &mut state, Event::ExitSizeMove { now: t0 }).into_iter().collect();
    assert_eq!(exit_effects.len(), 2);
    assert_eq!(exit_effects[0], Effect::RequestExitFrame);
    assert!(state.is_leaving());
    let done_effects: Vec<_> = step(&mut seq, &mut state, Event::ExitFrameCompleted).into_iter().collect();
    assert_eq!(done_effects, vec![Effect::AttachDcomp, Effect::ReleaseDragResources]);
    assert_eq!(state, State::Idle);
}

#[test]
fn second_drag_never_exposes_previous_drag_redirection_pixels_before_two_dwm_frames() {
    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(true);

    // Model Windows DWM's HWND redirection surface: it retains the previous drag's pixels after
    // DComp re-attaches, and only composes a newly presented copy-model frame after two DWM
    // compositions have elapsed.
    let mut rt = Runtime::new(
        OverlayScene { dialog_open: true, blur_popover_open: false },
        overlay_view,
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let mut app = TypedWindowApp::for_test(rt, None);
    let mut sync = DragResizeSync::default();
    let mut seam = RecordingSeam { dwm_frame: Some(100), ..RecordingSeam::default() };
    let mut seq = Seq::default();
    let mut state = State::Idle;

    // Drag #1 (dialog open): completes and leaves dialog pixels in the redirection surface.
    let _ = step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::Resize { size: (240, 160), eligibility: eligible() });
    let out = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (240, 160), format, DragFramePhase::Begin)
        .expect("drag 1 begin");
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (240, 160), dwm_frame: out.dwm_frame.unwrap() });
    seam.dwm_frame = Some(102);
    let out = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (256, 168), format, DragFramePhase::Priming)
        .expect("drag 1 detach step");
    let effects: Vec<_> = step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: out.dwm_frame }).into_iter().collect();
    assert_eq!(effects, vec![Effect::DetachDcomp]);
    let stale_prev_drag_pixels = seam.last_pixels.clone();
    let _ = step(&mut seq, &mut state, Event::ExitSizeMove { now: crate::time::now() });
    let _ = step(&mut seq, &mut state, Event::ExitFrameCompleted);
    sync.release_drag_resources();
    assert!(!sync.has_device(), "returning to Idle after drag 1 must drop DragDevice");
    assert_eq!(state, State::Idle);

    // Between drags: close dialog and open the frosted popover (normal DComp presentation;
    // the hidden HWND redirection surface still holds `stale_prev_drag_pixels`). Land default
    // opacity transitions so Drag #2 renders the settled popover scene instead of starting at
    // opacity 0, where a microsecond `run_one_drag_step` clock gap leaves Drag #1's exiting
    // dialog opaque and Drag #2's entering popover culled.
    app.rt.state = OverlayScene { dialog_open: false, blur_popover_open: true };
    app.rt.settle_all();
    app.rt.frame(0.0);
    assert!(
        app.rt.core().instances.iter().any(|i| i.kind() == Some(crate::render::Kind::BackdropBlur)),
        "drag 2 must settle the frosted popover before drag begins",
    );

    // Drag #2 begins at cFrame = 500: DWM's visible redirection surface would still expose
    // `stale_prev_drag_pixels` at cFrame 500 and 501, and only guarantees Drag #2's pixels at 502.
    seam.calls.clear();
    seam.dwm_frame = Some(500);
    let mut visible_redirection_pixels = stale_prev_drag_pixels.clone();
    let mut dcomp_detached = false;

    let _ = step(&mut seq, &mut state, Event::EnterSizeMove { eligibility: eligible() });
    let _ = step(&mut seq, &mut state, Event::Resize { size: (256, 168), eligibility: eligible() });
    let out0 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (256, 168), format, DragFramePhase::Begin)
        .expect("drag 2 begin");
    // Render the exact reference at the exact same post-clock_advance pose as Drag #2 frame 0.
    let expected_drag2 = render_exact_reference(&gpu, &mut renderer, app.rt.core_mut(), (256, 168), format);
    assert_ne!(stale_prev_drag_pixels, expected_drag2, "drag 2 scene must differ from drag 1");
    let pending_redirection_at = Some((500, seam.last_pixels.clone()));
    let _ = step(&mut seq, &mut state, Event::DragStarted { size: (256, 168), dwm_frame: out0.dwm_frame.unwrap() });
    assert!(!dcomp_detached && state.is_priming(), "must not detach on frame 0 while redirection surface is stale");

    // Step 1 arrives only 1 DWM composition later (cFrame = 501): redirection surface STILL stale!
    seam.dwm_frame = Some(501);
    let out1 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (256, 168), format, DragFramePhase::Priming)
        .expect("drag 2 priming step");
    for eff in step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: out1.dwm_frame }) {
        if eff == Effect::DetachDcomp {
            dcomp_detached = true;
        }
    }
    assert!(!dcomp_detached && state.is_priming(), "must not detach after only 1 DWM composition");
    assert_eq!(visible_redirection_pixels, stale_prev_drag_pixels);

    // Step 2 arrives at cFrame = 502 (2 DWM compositions after first present): DWM has now
    // composed Drag #2's first frame into the redirection surface -> DetachDcomp is safe!
    seam.dwm_frame = Some(502);
    if let Some((at, px)) = pending_redirection_at.as_ref() && 502 >= at + DETACH_DWM_FRAMES {
        visible_redirection_pixels = px.clone();
    }
    let out2 = run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (256, 168), format, DragFramePhase::Priming)
        .expect("drag 2 detach step");
    for eff in step(&mut seq, &mut state, Event::DragFramePresented { dwm_frame: out2.dwm_frame }) {
        if eff == Effect::DetachDcomp {
            seam.detach_dcomp().expect("detach dcomp");
            dcomp_detached = true;
        }
    }
    assert!(dcomp_detached && !state.is_priming(), "must detach once DWM has composed two frames");
    assert_eq!(
        visible_redirection_pixels, expected_drag2,
        "redirection surface revealed on DetachDcomp must match Drag #2 bit-for-bit, never Drag #1",
    );

    sync.release_drag_resources();
    assert!(!sync.has_device(), "returning to Idle after drag 2 must drop DragDevice");
}

#[test]
fn idle_compositor_reuses_capacited_drag_ring_and_switches_exact_when_active() {
    use std::cell::{Cell, RefCell};
    use std::rc::Rc;
    use crate::compose::{Compositor, Frame};

    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(true);

    #[derive(Clone, Copy, Default)]
    struct Scene {
        show_effect: bool,
        show_mark: bool,
    }

    fn view(s: &Scene, _: &mut crate::Cx<Scene>) -> crate::El {
        let mut root = crate::col()
            .w_full()
            .h_full()
            .fill(crate::oklch(0.18, 0.02, 240.0))
            .padding(12.0)
            .child(
                crate::el()
                    .w_full()
                    .h(44.0)
                    .radius(8.0)
                    .fill(crate::oklch(0.45, 0.14, 250.0)),
            );
        if s.show_effect {
            root = root.child(crate::effect(7).w(40.0).h(40.0).transition(crate::Transition::none()));
        }
        if s.show_mark {
            root = root.child(crate::el().size(24.0, 24.0).fill(crate::oklch(0.7, 0.12, 140.0)).mark(9));
        }
        root
    }

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    struct SeenFrame {
        size: (u32, u32),
        target: (u32, u32),
        active: bool,
    }

    /// On-demand compositor (like an app with optional custom effect slots): reports
    /// `draws_own() == false` while idle and `true` whenever an effect slot or mark is present.
    struct OnDemandCompositor {
        draws_own: bool,
        seen_target_sizes: Rc<RefCell<Vec<SeenFrame>>>,
    }

    impl Compositor<Scene> for OnDemandCompositor {
        fn draws_own(&self) -> bool {
            self.draws_own
        }

        fn render(&mut self, f: &mut Frame<'_, Scene>) {
            let active = f.effect_slot(7).is_some() || f.rt.marks.iter().any(|&m| m != 0);
            self.draws_own = active;
            let tex = f.target.texture();
            self.seen_target_sizes.borrow_mut().push(SeenFrame {
                size: f.size,
                target: (tex.width(), tex.height()),
                active,
            });
            f.draw_ui();
        }
    }

    let seen = Rc::new(RefCell::new(Vec::new()));
    let now = crate::time::now();
    let mut rt = Runtime::new(Scene::default(), view, (240.0, 160.0), Env::new(true, 1.0));
    rt.wall_start = Some(now);
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let mut app = TypedWindowApp::for_test(rt, None).with_test_compositor(OnDemandCompositor {
        draws_own: false,
        seen_target_sizes: seen.clone(),
    });
    let mut sync = DragResizeSync::default();
    let mut seam = RecordingSeam { dwm_frame: Some(10), ..RecordingSeam::default() };

    // 1. Idle drag across 8 distinct sizes inside ring capacity: must reuse the 2-slot capacited
    //    ring with zero per-step reallocation and match normal rendering bit-for-bit.
    for (i, &(w, h)) in [
        (240u32, 160u32), (260, 172), (284, 184), (308, 196),
        (332, 208), (300, 192), (272, 180), (248, 164),
    ].iter().enumerate() {
        run_one_drag_step(
            &mut sync, &gpu, &mut renderer, &mut app, &mut seam, (w, h), format,
            if i == 0 { DragFramePhase::Begin } else { DragFramePhase::Steady },
        ).expect("idle compositor drag step");
    }
    assert_eq!(sync.ring_allocations(), 2, "idle on-demand compositor must reuse the 2-slot capacited ring");
    let cap = sync.ring_capacity().expect("capacited ring");
    assert!(cap.0 > 332 && cap.1 > 208, "expected capacited headroom, got {cap:?}");
    let expected = render_exact_reference(&gpu, &mut renderer, app.rt.core_mut(), (248, 164), format);
    assert_eq!(seam.last_pixels, expected, "idle compositor capacited render must match exact render");

    // 2. Effect slot mounts mid-drag: must re-acquire an exact-size target BEFORE render_compositor
    //    runs so the active compositor never sees an oversized texture.
    app.rt.state.show_effect = true;
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (276, 184), format, DragFramePhase::Steady)
        .expect("mid-drag effect mount step");
    let last = *seen.borrow().last().expect("recorded");
    assert_eq!(
        last,
        SeenFrame { size: (276, 184), target: (276, 184), active: true },
        "newly active effect slot must get exact target",
    );

    // 3. Subsequent active resize step still receives an exact-size target.
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (292, 192), format, DragFramePhase::Steady)
        .expect("active effect resize step");
    let last = *seen.borrow().last().expect("recorded");
    assert_eq!(last, SeenFrame { size: (292, 192), target: (292, 192), active: true });

    // 4. Effect slot unmounts: unmount frame finishes on its exact target, then following idle
    //    steps return to capacited 2-slot ring reuse with zero per-step reallocations.
    app.rt.state.show_effect = false;
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (280, 180), format, DragFramePhase::Steady)
        .expect("effect unmount step");
    let allocs_before_idle = sync.ring_allocations();
    for &(w, h) in &[(264u32, 172u32), (288, 188), (312, 200), (276, 176)] {
        run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (w, h), format, DragFramePhase::Steady)
            .expect("post-unmount idle step");
    }
    assert_eq!(
        sync.ring_allocations(),
        allocs_before_idle + 2,
        "returning to idle must re-enter the 2-slot capacited ring without per-step reallocations",
    );

    // 5. Non-zero `El::mark` without an effect slot also triggers exact sizing on the same frame.
    app.rt.state.show_mark = true;
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (304, 196), format, DragFramePhase::Steady)
        .expect("mark mount step");
    let last = *seen.borrow().last().expect("recorded");
    assert_eq!(
        last,
        SeenFrame { size: (304, 196), target: (304, 196), active: true },
        "non-zero mark must get exact target",
    );

    // 5b. Combined srgb_blend flip + effect mount on the same frame re-acquires an exact-size
    //     target in the new format; combined srgb_blend flip + unmount returns to capacited.
    app.rt.state.show_mark = false;
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (296, 188), format, DragFramePhase::Steady)
        .expect("mark unmount step");
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (288, 184), format, DragFramePhase::Steady)
        .expect("idle step before combined srgb+effect");
    app.rt.state.show_effect = true;
    app.rt.core_mut().set_srgb_blend(false);
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (300, 192), format, DragFramePhase::Steady)
        .expect("combined srgb flip + effect mount");
    let last = *seen.borrow().last().expect("recorded");
    assert_eq!(
        last,
        SeenFrame { size: (300, 192), target: (300, 192), active: true },
        "combined srgb_blend flip + effect mount must re-acquire exact target in new format",
    );
    app.rt.state.show_effect = false;
    app.rt.core_mut().set_srgb_blend(true);
    app.rt.core_mut().commit.dirty = true;
    run_one_drag_step(&mut sync, &gpu, &mut renderer, &mut app, &mut seam, (284, 180), format, DragFramePhase::Steady)
        .expect("combined srgb flip + effect unmount");

    // 6. Always-on compositor (default `draws_own() == true`) always gets exact-size targets.
    struct AlwaysOn(Rc<Cell<u32>>);
    impl Compositor<()> for AlwaysOn {
        fn render(&mut self, f: &mut Frame<'_, ()>) {
            let tex = f.target.texture();
            assert_eq!((tex.width(), tex.height()), f.size, "always-on compositor must always get exact size");
            self.0.set(self.0.get() + 1);
            f.draw_ui();
        }
    }
    let always_calls = Rc::new(Cell::new(0u32));
    let mut rt2 = Runtime::new((), |_: &(), _: &mut crate::Cx<()>| crate::col().w_full().h_full(), (240.0, 160.0), Env::new(true, 1.0));
    rt2.wall_start = Some(now);
    rt2.set_srgb_blend(true);
    rt2.frame(0.0);
    let mut app2 = TypedWindowApp::for_test(rt2, None).with_test_compositor(AlwaysOn(always_calls.clone()));
    let mut sync2 = DragResizeSync::default();
    let mut seam2 = RecordingSeam { dwm_frame: Some(10), ..RecordingSeam::default() };
    for (i, &(w, h)) in [(240u32, 160u32), (264, 176), (288, 192)].iter().enumerate() {
        run_one_drag_step(
            &mut sync2, &gpu, &mut renderer, &mut app2, &mut seam2, (w, h), format,
            if i == 0 { DragFramePhase::Begin } else { DragFramePhase::Steady },
        ).expect("always-on drag step");
    }
    assert_eq!(always_calls.get(), 3);

    sync.release_drag_resources();
    sync2.release_drag_resources();
}

#[test]
fn drag_resize_sync_records_damage_reason_and_drag_exec_path_when_observed() {
    use std::cell::RefCell;
    use std::rc::Rc;

    let Some(gpu) = Gpu::test_headless_wgpu() else { return };
    let format = rune_gpu::TextureFormat::Bgra8Unorm;
    let mut renderer = Renderer::new(&gpu.device, format);
    renderer.attach_gpu(&gpu);
    renderer.set_srgb_blend(true);

    let now = crate::time::now();
    let mut rt = Runtime::new(
        (),
        |_: &(), _: &mut crate::Cx<()>| crate::col().w_full().h_full(),
        (240.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.wall_start = Some(now);
    rt.set_srgb_blend(true);
    rt.frame(0.0);
    let mut app = TypedWindowApp::for_test(rt, None);
    let mut sync = DragResizeSync::default();
    let mut seam = RecordingSeam { dwm_frame: Some(10), ..RecordingSeam::default() };

    let gate = crate::FrameGate::new(true);
    let seen_exec = Rc::new(RefCell::new(Vec::new()));
    let seen_dmg = Rc::new(RefCell::new(Vec::new()));
    let exec_cb = seen_exec.clone();
    let dmg_cb = seen_dmg.clone();
    let obs = crate::frame::stage::new_host_observability(
        crate::frame::stage::WindowObservability {
            on_frame_observation: Some(crate::frame::stage::ObservationRegistration {
                gate,
                hook: Box::new(move |ev| match ev {
                    crate::FrameObservation::FastPaths(fp) => {
                        if let Some(d) = fp.damage() {
                            dmg_cb.borrow_mut().push(*d);
                        }
                    }
                    crate::FrameObservation::Encoded(enc) => {
                        exec_cb.borrow_mut().push((enc.exec_path(), enc.gpu_stats()));
                    }
                    _ => {}
                }),
            }),
            ..Default::default()
        },
        Some("drag"),
    );
    let mut frame_reports = FrameReports::with_observability(
        None,
        obs.wants_stages(),
        obs.observation_slot(),
        Some("drag"),
    );
    let mut clock = FrameClock::new(now);
    let mut meter = SurfaceMeter::new("drag", Default::default());
    let mut rest = Rest::default();
    let mut damage = Damage::default();
    let mut trace = None;
    let mut trace_frames = 0;
    let mut idle = true;
    let mut damage_snap = crate::DamageFastPathSnapshot::new().with_producer(7);

    let mut consumers = DragFrameConsumers {
        app: &mut app,
        clock: &mut clock,
        meter: &mut meter,
        frame_reports: &mut frame_reports,
        observability: Some(&obs),
        rest: &mut rest,
        rest_after: crate::window::state::rest::REST_AFTER,
        damage: &mut damage,
        trace: &mut trace,
        trace_start: Some(now),
        trace_frames: &mut trace_frames,
        trace_limit: None,
        frame_moving: false,
        idle: &mut idle,
        refresh_hz: Some(239.0),
        paced_for_stats: true,
        next_tick: None,
        base_format: format,
        damage_snapshot: Some(&mut damage_snap),
    };
    run_drag_frame(
        &mut sync,
        &gpu,
        &mut renderer,
        &mut consumers,
        &mut seam,
        (240, 160),
        DragFramePhase::Begin,
        || {},
    )
    .expect("observed drag frame");

    assert_eq!(damage_snap.whole_frames, 1);
    assert_eq!(damage_snap.whole_reasons.drag_resize, 1);
    assert_eq!(seen_dmg.borrow().len(), 1);
    assert_eq!(seen_dmg.borrow()[0].whole_reasons.drag_resize, 1);
    assert_eq!(seen_exec.borrow().len(), 1);
    assert_eq!(seen_exec.borrow()[0].0, crate::frame::stage::FrameExecPath::DragResizeSync);
    assert_eq!(
        seen_exec.borrow()[0].1.and_then(|s| s.whole_why),
        Some("drag resize sync")
    );
    sync.release_drag_resources();
}
