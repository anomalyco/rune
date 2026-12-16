//! Regression tests for macOS live-resize `DisplayTick` quiet admission, `DeferredTxFlush`
//! end-of-turn transaction flushing, `requires_quiet_sync` parity, and fail-closed surface
//! geometry/scale checks (#7890).

use super::quiet::{UnchangedPacing, quiet_tick_eligible, settle_unchanged_core};
use super::quiet_app::quiet_surface_matches_geometry;
use super::{macos_live_resize_transaction, macos_native_blocking};
use crate::frame::clock::FrameClock;
use crate::frame::host_step::{
    self, Acquire, FrameHost, Gate, Outcome, PostStepCheck, RenderPrep, StepInfo,
};
use crate::runtime::RuntimeCore;
use crate::system_material::{
    DeferredTxFlush, DeferredTxFlushEffect, DeferredTxFlushEvent, Mode, PresentFlag,
    STATIC_SETTLE_FRAMES, materials_require_quiet_sync, materials_require_sync,
};
use crate::time::Instant;
use crate::window::surface::{FrameDecision, LoopGate, Presented, PresentedSurface};
use crate::{Color, Env, Runtime, el};

fn surface_config(width: u32, height: u32) -> rune_gpu::SurfaceConfiguration {
    rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width,
        height,
        present_mode: rune_gpu::PresentMode::AutoVsync,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::Opaque,
        view_formats: vec![],
        color_space: Default::default(),
    }
}

#[test]
fn deferred_tx_flush_transitions_cover_resizing_launch_turn_ending_and_reset() {
    let mut flush = DeferredTxFlush::default();
    assert_eq!(flush, DeferredTxFlush::Idle);
    assert_eq!(flush.step(DeferredTxFlushEvent::TurnEnding), None);

    // Non-transactional present leaves state Idle.
    assert_eq!(
        flush.step(DeferredTxFlushEvent::Presented {
            transactional: false,
            resizing: false,
            launch_waiting: false,
        }),
        None
    );
    assert_eq!(flush, DeferredTxFlush::Idle);

    // Non-resize, non-launch transactional present arms DeferredTxFlush.
    assert_eq!(
        flush.step(DeferredTxFlushEvent::Presented {
            transactional: true,
            resizing: false,
            launch_waiting: false,
        }),
        None
    );
    assert_eq!(flush, DeferredTxFlush::Armed);

    // Subsequent non-transactional present in the same turn keeps pending tx armed.
    assert_eq!(
        flush.step(DeferredTxFlushEvent::Presented {
            transactional: false,
            resizing: false,
            launch_waiting: false,
        }),
        None
    );
    assert_eq!(flush, DeferredTxFlush::Armed);

    // TurnEnding emits Flush exactly once and disarms to Idle.
    assert_eq!(flush.step(DeferredTxFlushEvent::TurnEnding), Some(DeferredTxFlushEffect::Flush));
    assert_eq!(flush, DeferredTxFlush::Idle);
    assert_eq!(flush.step(DeferredTxFlushEvent::TurnEnding), None);

    // Synchronous resize callback clears Armed to Idle without flushing (AppKit owns transaction).
    let _ = flush.step(DeferredTxFlushEvent::Presented {
        transactional: true,
        resizing: false,
        launch_waiting: false,
    });
    assert_eq!(flush, DeferredTxFlush::Armed);
    assert_eq!(
        flush.step(DeferredTxFlushEvent::Presented {
            transactional: true,
            resizing: true,
            launch_waiting: false,
        }),
        None
    );
    assert_eq!(flush, DeferredTxFlush::Idle);
    assert_eq!(flush.step(DeferredTxFlushEvent::TurnEnding), None);

    // Launch frame (`launch_waiting = true`) clears Armed and never arms (handled by launch flush).
    let _ = flush.step(DeferredTxFlushEvent::Presented {
        transactional: true,
        resizing: false,
        launch_waiting: false,
    });
    assert_eq!(
        flush.step(DeferredTxFlushEvent::Presented {
            transactional: true,
            resizing: false,
            launch_waiting: true,
        }),
        None
    );
    assert_eq!(flush, DeferredTxFlush::Idle);

    // Reset (lost present) disarms without emitting Flush.
    let _ = flush.step(DeferredTxFlushEvent::Presented {
        transactional: true,
        resizing: false,
        launch_waiting: false,
    });
    assert_eq!(flush, DeferredTxFlush::Armed);
    assert_eq!(flush.step(DeferredTxFlushEvent::Reset), None);
    assert_eq!(flush, DeferredTxFlush::Idle);
    assert_eq!(flush.step(DeferredTxFlushEvent::TurnEnding), None);
}

#[test]
fn requires_quiet_sync_parity_covers_unsynced_missing_host_presume_shown_owners_and_draws() {
    let mut flag = PresentFlag::default();
    assert!(!flag.has_non_live_window_transaction());

    // Live-resize transaction alone blocks `requires_sync` (LoopOnly/PoseOnly),
    // but `requires_quiet_sync(..., ignore_live_resize = true)` permits quiet skip.
    assert_eq!(flag.live(true), Some(true));
    assert!(!flag.has_non_live_window_transaction());
    assert!(materials_require_sync(Mode::Synced, false, false, false, 0, flag));
    assert!(!materials_require_quiet_sync(Mode::Synced, false, false, false, 0, flag, false, true));
    assert!(materials_require_quiet_sync(Mode::Synced, false, false, false, 0, flag, false, false));

    // Active synced material matching draws skips during live-resize pause even when static_frames == 0.
    assert!(!materials_require_quiet_sync(Mode::Synced, true, true, true, 0, flag, true, true));
    assert!(materials_require_quiet_sync(Mode::Synced, true, true, true, STATIC_SETTLE_FRAMES, flag, true, false));

    // Changed draws, missing host, Mode::Unsynced, and pending unmount hide all keep blocking.
    assert!(materials_require_quiet_sync(Mode::Synced, true, true, true, STATIC_SETTLE_FRAMES, flag, false, true));
    assert!(materials_require_quiet_sync(Mode::Synced, true, false, true, STATIC_SETTLE_FRAMES, flag, true, true));
    assert!(materials_require_quiet_sync(Mode::Unsynced, true, true, true, STATIC_SETTLE_FRAMES, flag, true, true));
    assert!(materials_require_quiet_sync(Mode::Synced, false, true, true, 0, flag, true, true));

    // PresumeShown always blocks even when materials_require_quiet_sync is false.
    assert!(macos_native_blocking(
        true,
        materials_require_quiet_sync(Mode::Synced, true, true, true, 0, flag, true, true)
    ));

    // Non-live window transaction owners (moving, launch, sync_resize) keep blocking even with ignore_live_resize.
    for set in [
        (|f: &mut PresentFlag, on| f.moving(on)) as fn(&mut PresentFlag, bool) -> Option<bool>,
        |f, on| f.launch(on),
        |f, on| f.sync_resize(on),
    ] {
        let _ = set(&mut flag, true);
        assert!(flag.has_non_live_window_transaction());
        assert!(materials_require_quiet_sync(Mode::Synced, true, true, true, STATIC_SETTLE_FRAMES, flag, true, true));
        assert!(materials_require_quiet_sync(Mode::Synced, false, false, false, 0, flag, false, true));
        let _ = set(&mut flag, false);
        assert!(!flag.has_non_live_window_transaction());
    }
}

#[test]
fn quiet_surface_matches_geometry_fails_closed_on_extent_scale_minimized_or_unconfigured() {
    // Exact match passes.
    assert!(quiet_surface_matches_geometry(false, (960, 800), (960, 800), true, 8192, 2.0, 2.0));

    // Stale swapchain extent (pending resize) fails closed.
    assert!(!quiet_surface_matches_geometry(false, (972, 800), (960, 800), true, 8192, 2.0, 2.0));
    assert!(!quiet_surface_matches_geometry(false, (960, 812), (960, 800), true, 8192, 2.0, 2.0));

    // Oversized window extent fails closed even though `drawable_size` preserves the prior config.
    assert!(!quiet_surface_matches_geometry(false, (9000, 800), (960, 800), true, 8192, 2.0, 2.0));
    assert!(!quiet_surface_matches_geometry(false, (960, 9000), (960, 800), true, 8192, 2.0, 2.0));
    assert!(!quiet_surface_matches_geometry(false, (9000, 800), (9000, 800), true, 8192, 2.0, 2.0));

    // Backing scale divergence or non-finite scale fails closed.
    assert!(!quiet_surface_matches_geometry(false, (960, 800), (960, 800), true, 8192, 2.0, 1.0));
    assert!(!quiet_surface_matches_geometry(false, (960, 800), (960, 800), true, 8192, f32::NAN, 2.0));

    // Minimized, zero-sized, or unconfigured surface fails closed.
    assert!(!quiet_surface_matches_geometry(true, (960, 800), (960, 800), true, 8192, 2.0, 2.0));
    assert!(!quiet_surface_matches_geometry(false, (0, 800), (960, 800), true, 8192, 2.0, 2.0));
    assert!(!quiet_surface_matches_geometry(false, (960, 800), (960, 800), false, 8192, 2.0, 2.0));
}

#[test]
fn live_resize_display_tick_skips_unchanged_and_acquires_transactionally_when_changed() {
    struct LiveResizeHost {
        rt: Runtime<u32>,
        cfg: rune_gpu::SurfaceConfiguration,
        presented: Option<Presented>,
        flag: PresentFlag,
        tx_flush: DeferredTxFlush,
        in_live_resize: bool,
        resizing: bool,
        hidden: bool,
        surface_matches: bool,
        trigger_change_in_quiet: bool,
        idle: bool,
        last_gate: Option<&'static str>,
        acquires: u32,
        presents: u32,
        unchanged: u32,
        last_action: Option<UnchangedPacing>,
        tx_on_present: Vec<bool>,
    }

    impl LiveResizeHost {
        fn new() -> Self {
            let mut rt = Runtime::new(
                0u32,
                |n, _| {
                    let shade = if *n % 2 == 0 { 0.2 } else { 0.8 };
                    el().size(400.0, 300.0).fill(Color { r: shade, g: 0.3, b: 0.4, a: 1.0 })
                },
                (400.0, 300.0),
                Env::default(),
            );
            rt.set_live_visible(true);
            rt.frame(0.0);
            let cfg = surface_config(800, 600);
            let mut presented = None;
            let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
            let _ = Presented::settle_surface(&mut presented, rt.core(), &cfg, surf, false, None, true, false);
            assert!(Presented::has_shown(&presented));
            let mut flag = PresentFlag::default();
            assert_eq!(flag.live(true), Some(true));
            Self {
                rt,
                cfg,
                presented,
                flag,
                tx_flush: DeferredTxFlush::Idle,
                in_live_resize: true,
                resizing: false,
                hidden: false,
                surface_matches: true,
                trigger_change_in_quiet: false,
                idle: false,
                last_gate: None,
                acquires: 0,
                presents: 0,
                unchanged: 0,
                last_action: None,
                tx_on_present: Vec::new(),
            }
        }
    }

    impl FrameHost for LiveResizeHost {
        type Drawable = bool;
        type Prepared = bool;

        fn gate(&mut self) -> Gate {
            let live_resize = !self.hidden && (self.resizing || self.in_live_resize);
            let loop_gate = LoopGate {
                untouched: true,
                app_wake_pending: false,
                hidden: self.hidden,
                live_resize,
                tracing: false,
                window_frame_pending: false,
                frame_moving: false,
                compositor_animating: false,
                native_blocking: self.flag.written(),
            };
            // LoopOnly stays blocked during live resize.
            assert!(!loop_gate.allowed());
            let quiet_native_blocking = materials_require_quiet_sync(
                Mode::Synced,
                false,
                false,
                false,
                0,
                self.flag,
                false,
                live_resize && !self.resizing,
            );
            let srgb = self.rt.core().srgb_blend();
            let can_quiet = quiet_tick_eligible(
                self.rt.core(),
                FrameDecision::Full,
                !self.hidden
                    && !self.resizing
                    && (!live_resize || self.surface_matches)
                    && !quiet_native_blocking
                    && Presented::has_shown(&self.presented),
                srgb,
            );
            if can_quiet {
                // Mirror `select_quiet_or_draw`: never clear `PresentFlag::live` while `live_resize`.
                if !live_resize {
                    let _ = self.flag.live(false);
                }
                self.last_gate = Some("quiet");
                Gate::QuietTimer
            } else {
                self.last_gate = Some("draw");
                Gate::Draw
            }
        }

        fn step_quiet(&mut self) -> StepInfo {
            if self.trigger_change_in_quiet {
                self.trigger_change_in_quiet = false;
                self.rt.update(|n, _| *n += 1);
            }
            self.rt.frame(0.016);
            StepInfo {
                runtime_animating: self.rt.core().animating,
                animating: self.rt.core().animating,
                dt: 0.016,
                update_ms: 0.0,
                presents_at: None,
            }
        }

        fn is_unchanged(&mut self, _: &StepInfo) -> bool {
            let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
            !self.resizing
                && (!self.in_live_resize || self.surface_matches)
                && self.presented.as_ref().is_some_and(|p| {
                    p.unchanged_tick_surface_with(self.rt.core(), &self.cfg, surf, false)
                })
        }

        fn on_unchanged(&mut self, info: &StepInfo) {
            self.unchanged += 1;
            let (action, _) = settle_unchanged_core(
                &mut self.presented,
                &mut self.idle,
                self.rt.core(),
                info.animating,
                false,
                None,
                false,
                false,
                self.hidden,
                false,
                1,
                true,
                false,
                true,
            );
            self.last_action = Some(action);
        }

        fn on_quiet_will_draw(&mut self) {
            // Mirror `prepare_quiet_draw`: sync `PresentFlag::live` right before acquire.
            let _ = self
                .flag
                .live(macos_live_resize_transaction(self.hidden, self.in_live_resize));
        }

        fn acquire(&mut self) -> Acquire<bool> {
            self.acquires += 1;
            Acquire::Ready(self.flag.written())
        }

        fn step_runtime(&mut self) -> StepInfo {
            self.rt.frame(0.016);
            StepInfo { runtime_animating: false, animating: false, dt: 0.016, update_ms: 0.0, presents_at: None }
        }

        fn post_step_check(&mut self, _: &mut StepInfo) -> PostStepCheck { PostStepCheck::Keep }

        fn prepare_render(&mut self, d: bool, _: &mut StepInfo) -> RenderPrep<bool> { RenderPrep::Ready(d) }

        fn render(&mut self, _: &mut bool, _: &StepInfo) -> bool { false }

        fn submit_and_present(&mut self, transactional: bool, _: &StepInfo) -> Instant {
            self.presents += 1;
            self.tx_on_present.push(transactional);
            let _ = self.tx_flush.step(DeferredTxFlushEvent::Presented {
                transactional,
                resizing: self.resizing,
                launch_waiting: false,
            });
            let surf = PresentedSurface { swap: 1, has_alpha: false, corners: 0.0 };
            let _ = Presented::settle_surface(&mut self.presented, self.rt.core(), &self.cfg, surf, false, None, true, false);
            crate::time::now()
        }

        fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
            (None, self.rt.core_mut())
        }
    }

    let mut host = LiveResizeHost::new();

    // 1. Unchanged mid-drag `DisplayTick` skips `nextDrawable()`, preserves `PresentFlag::live`,
    //    and transitions pacing to `CoastToIdle`.
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!(host.last_gate, Some("quiet"));
    assert_eq!(host.acquires, 0);
    assert_eq!(host.presents, 0);
    assert_eq!(host.unchanged, 1);
    assert!(host.flag.written(), "PresentFlag::live must stay armed across unchanged quiet ticks");
    assert_eq!(host.last_action, Some(UnchangedPacing::CoastToIdle));
    assert_eq!(host.tx_flush, DeferredTxFlush::Idle);

    // 2. Changed frame during live-resize `DisplayTick` enters quiet path, detects change,
    //    acquires transactionally, and arms DeferredTxFlush for end-of-turn flush.
    host.trigger_change_in_quiet = true;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.last_gate, Some("quiet"));
    assert_eq!(host.acquires, 1);
    assert_eq!(host.presents, 1);
    assert_eq!(host.tx_on_present, vec![true]);
    assert_eq!(host.tx_flush, DeferredTxFlush::Armed);
    assert_eq!(
        host.tx_flush.step(DeferredTxFlushEvent::TurnEnding),
        Some(DeferredTxFlushEffect::Flush)
    );
    assert_eq!(host.tx_flush, DeferredTxFlush::Idle);

    // 3. Stale surface geometry fails closed back to `Gate::Draw`.
    host.surface_matches = false;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.last_gate, Some("draw"));
    assert_eq!(host.acquires, 2);
}

#[cfg(target_os = "macos")]
#[test]
fn macos_coordinators_requires_quiet_sync_ignore_live_resize_only() {
    use std::cell::Cell;
    use std::rc::Rc;

    use crate::MacColorSpace;
    use crate::native_view::macos::NativeViews;
    use crate::platform::macos::dot_cycle::{DotCycleColorConfig, DotCycleLayers};
    use crate::system_material::macos::Materials;

    let materials = Materials::new();
    let flag: Rc<Cell<PresentFlag>> = materials.present_flag();
    let native_views = NativeViews::new(Rc::clone(&flag));
    let dot_cycles = DotCycleLayers::new(Rc::clone(&flag));
    let dc_color = DotCycleColorConfig { color_space: MacColorSpace::Srgb, wide_color: false };

    let mut f = flag.get();
    assert_eq!(f.live(true), Some(true));
    flag.set(f);

    // Normal `requires_sync` is blocked by `PresentFlag::live`.
    assert!(materials.requires_sync());
    assert!(native_views.requires_sync());
    assert!(dot_cycles.requires_sync());

    // Quiet path with `ignore_live_resize = true` unblocks all three when empty/matched.
    assert!(!materials.requires_quiet_sync(&[], 2.0, true));
    assert!(!native_views.requires_quiet_sync(&[], 2.0, true));
    assert!(!dot_cycles.requires_quiet_sync(&[], 2.0, dc_color, true));

    // Adding a non-live window transaction re-blocks all three even with `ignore_live_resize = true`.
    let mut f = flag.get();
    let _ = f.sync_resize(true);
    flag.set(f);
    assert!(materials.requires_quiet_sync(&[], 2.0, true));
    assert!(native_views.requires_quiet_sync(&[], 2.0, true));
    assert!(dot_cycles.requires_quiet_sync(&[], 2.0, dc_color, true));
}
