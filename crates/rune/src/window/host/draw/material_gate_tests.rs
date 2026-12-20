use super::*;
use crate::frame::host_step::{self, Acquire, FrameHost, Gate, Outcome, PostStepCheck, ReacquireReason, RenderPrep, StepInfo};
use crate::system_material::{
    material_sync_flag, materials_require_sync, Mode, PresentFlag, STATIC_SETTLE_FRAMES,
};
use crate::window::surface::LoopGate;

fn clean_loop_gate(native_blocking: bool) -> LoopGate {
    LoopGate {
        untouched: true,
        app_wake_pending: false,
        hidden: false,
        live_resize: false,
        tracing: false,
        window_frame_pending: false,
        frame_moving: false,
        compositor_animating: false,
        native_blocking,
    }
}

#[test]
fn macos_material_settle_unblocks_only_loops_and_quiet_timer_and_reblocks_on_dirty() {
    let mut flag = PresentFlag::default();
    let mut static_frames = 0u8;

    // 1. Inactive with no shown slots and no transaction owners: fast paths allowed.
    let req = materials_require_sync(Mode::Synced, false, false, false, static_frames, flag);
    assert!(!req);
    let blocking = macos_native_blocking(false, req);
    assert!(!blocking);
    assert!(clean_loop_gate(blocking).allowed());

    // 2. Activating native materials arms `flag.materials(true)` and blocks both gates.
    assert_eq!(flag.materials(true), Some(true));
    assert!(materials_require_sync(Mode::Synced, true, false, false, static_frames, flag));
    assert!(materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));

    // 3. First `STATIC_SETTLE_FRAMES - 1` unchanged frames keep transactions & blocking on.
    for step in 1..STATIC_SETTLE_FRAMES {
        assert_eq!(material_sync_flag(false, &mut static_frames), None);
        assert_eq!(static_frames, step);
        let req = materials_require_sync(Mode::Synced, true, true, true, static_frames, flag);
        assert!(req, "frame {step} of {STATIC_SETTLE_FRAMES} must stay blocked while settling");
        let blocking = macos_native_blocking(false, req);
        assert!(blocking);
        assert!(!clean_loop_gate(blocking).allowed());
    }

    // 4. Mid-settle change resets the settle counter and stays blocked.
    assert_eq!(material_sync_flag(true, &mut static_frames), Some(true));
    assert_eq!(static_frames, 0);
    assert_eq!(flag.materials(true), None);
    assert!(materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));

    // 5. Reaching `STATIC_SETTLE_FRAMES` unchanged frames drops transactions and unblocks gates.
    for _ in 0..STATIC_SETTLE_FRAMES - 1 {
        assert_eq!(material_sync_flag(false, &mut static_frames), None);
        assert!(materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));
    }
    assert_eq!(material_sync_flag(false, &mut static_frames), Some(false));
    assert_eq!(flag.materials(false), Some(false));
    assert!(!flag.written());

    for mode in [Mode::Synced, Mode::Legacy] {
        let req = materials_require_sync(mode, true, true, true, static_frames, flag);
        assert!(!req, "mode={mode:?} must unblock once settled and transactions dropped");
        let blocking = macos_native_blocking(false, req);
        assert!(!blocking);
        assert!(clean_loop_gate(blocking).allowed());
        // `PresumeShown` still blocks even after materials settle.
        assert!(macos_native_blocking(true, req));
        assert!(!clean_loop_gate(macos_native_blocking(true, req)).allowed());
    }

    // 6. Missing host view or `Mode::Unsynced` stays blocked even with transactions off.
    assert!(materials_require_sync(Mode::Synced, true, false, true, static_frames, flag));
    assert!(materials_require_sync(Mode::Unsynced, true, true, true, static_frames, flag));

    // 7. Re-dirtying after settle resets `static_frames`, re-arms transactions, and re-blocks.
    assert_eq!(material_sync_flag(true, &mut static_frames), Some(true));
    assert_eq!(static_frames, 0);
    assert_eq!(flag.materials(true), Some(true));
    assert!(flag.written());
    let req = materials_require_sync(Mode::Synced, true, true, true, static_frames, flag);
    assert!(req, "re-dirtied material must immediately re-block fast paths");
    assert!(!clean_loop_gate(macos_native_blocking(false, req)).allowed());
}

#[test]
fn macos_material_sync_respects_other_transaction_owners_and_pending_unmount_hide() {
    let mut flag = PresentFlag::default();
    let static_frames = STATIC_SETTLE_FRAMES;

    // Settled static materials remain blocked while moving, live resize, or launch holds transactions,
    // then unblock immediately once that owner releases without needing extra settle frames.
    assert!(!materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));
    for set in [
        (|f: &mut PresentFlag, on| f.moving(on)) as fn(&mut PresentFlag, bool) -> Option<bool>,
        |f, on| f.live(on),
        |f, on| f.launch(on),
        |f, on| f.sync_resize(on),
    ] {
        assert_eq!(set(&mut flag, true), Some(true));
        assert!(materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));
        assert_eq!(set(&mut flag, false), Some(false));
        assert!(!materials_require_sync(Mode::Synced, true, true, true, static_frames, flag));
    }

    // Unmount with a still-shown slot (e.g. replacement acquire missed before `present()` hid it)
    // stays blocked both with transactions armed and even if `flag.written()` is false.
    assert!(materials_require_sync(Mode::Synced, false, true, true, 0, flag));
    assert_eq!(flag.materials(true), Some(true));
    assert!(materials_require_sync(Mode::Synced, false, true, true, 0, flag));

    // Once `present()` hides the view and clears `flag.materials(false)`, fast paths resume.
    assert_eq!(flag.materials(false), Some(false));
    assert!(!materials_require_sync(Mode::Synced, false, true, false, 0, flag));
}

#[test]
fn quiet_timer_host_step_settles_skips_unchanged_and_reacquires_on_material_change() {
    struct MockHost {
        rt: crate::Runtime<()>,
        active: bool,
        has_host: bool,
        has_shown: bool,
        static_frames: u8,
        flag: PresentFlag,
        material_changed: bool,
        unmount_material: bool,
        materials_checked: bool,
        presumed_shown: bool,
        timer_quiet: bool,
        last_gate: Option<&'static str>,
        last_only_loops: bool,
        acquires: u32,
        reacquires: u32,
        presents: u32,
        unchanged: u32,
        tx_on_present: Vec<bool>,
    }

    impl MockHost {
        fn new() -> Self {
            let mut rt = crate::Runtime::new((), |_, _| crate::el(), (100.0, 100.0), crate::Env::default());
            rt.frame(0.0);
            let mut flag = PresentFlag::default();
            let armed = flag.materials(true);
            assert_eq!(armed, Some(true));
            Self {
                rt,
                active: true,
                has_host: true,
                has_shown: true,
                static_frames: 0,
                flag,
                material_changed: false,
                unmount_material: false,
                materials_checked: false,
                presumed_shown: false,
                timer_quiet: true,
                last_gate: None,
                last_only_loops: false,
                acquires: 0,
                reacquires: 0,
                presents: 0,
                unchanged: 0,
                tx_on_present: Vec::new(),
            }
        }

        fn requires_sync(&self) -> bool {
            materials_require_sync(Mode::Synced, self.active, self.has_host, self.has_shown, self.static_frames, self.flag)
        }
    }

    impl FrameHost for MockHost {
        type Drawable = bool;
        type Prepared = bool;

        fn gate(&mut self) -> Gate {
            self.materials_checked = false;
            let native_blocking = macos_native_blocking(self.presumed_shown, self.requires_sync());
            self.last_only_loops = clean_loop_gate(native_blocking).allowed();
            let quiet = self.timer_quiet && !native_blocking;
            if quiet {
                self.last_gate = Some("quiet");
                Gate::QuietTimer
            } else {
                self.last_gate = Some("draw");
                Gate::Draw
            }
        }

        fn step_quiet(&mut self) -> StepInfo {
            StepInfo { runtime_animating: false, animating: false, dt: 0.0, update_ms: 0.0, presents_at: None }
        }

        fn is_unchanged(&mut self, _: &StepInfo) -> bool {
            !self.material_changed && !self.unmount_material
        }

        fn on_unchanged(&mut self, _: &StepInfo) {
            self.unchanged += 1;
        }

        fn acquire(&mut self) -> Acquire<bool> {
            self.acquires += 1;
            // Capture `presentsWithTransaction` at acquire time, matching CAMetalLayer / wgpu.
            Acquire::Ready(self.flag.written())
        }

        fn step_runtime(&mut self) -> StepInfo {
            StepInfo { runtime_animating: false, animating: false, dt: 0.0, update_ms: 0.0, presents_at: None }
        }

        fn post_step_check(&mut self, _: &mut StepInfo) -> PostStepCheck {
            if self.materials_checked {
                return PostStepCheck::Keep;
            }
            self.materials_checked = true;
            if self.unmount_material {
                self.active = false;
                self.static_frames = 0;
                if self.has_shown && !self.flag.written() {
                    let _on = self.flag.materials(true);
                    return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
                }
                return PostStepCheck::Keep;
            }
            if let Some(on) = material_sync_flag(self.material_changed, &mut self.static_frames)
                && let Some(written) = self.flag.materials(on)
                && written
            {
                return PostStepCheck::Reacquire(ReacquireReason::NativeMaterials);
            }
            PostStepCheck::Keep
        }

        fn prepare_reacquire(&mut self, _: ReacquireReason, _: &mut StepInfo) -> bool {
            self.reacquires += 1;
            true
        }

        fn prepare_render(&mut self, drawable: bool, _: &mut StepInfo) -> RenderPrep<bool> {
            RenderPrep::Ready(drawable)
        }

        fn render(&mut self, _: &mut bool, _: &StepInfo) -> bool { false }

        fn submit_and_present(&mut self, drawable_tx: bool, _: &StepInfo) -> Instant {
            self.presents += 1;
            self.tx_on_present.push(drawable_tx);
            if !self.active && self.has_shown {
                self.has_shown = false;
                let _off = self.flag.materials(false);
            }
            crate::time::now()
        }

        fn present_targets(&mut self) -> (Option<&mut FrameClock>, &mut RuntimeCore) {
            (None, self.rt.core_mut())
        }
    }

    let mut host = MockHost::new();

    // Frames 1..=STATIC_SETTLE_FRAMES run `Gate::Draw` while settling (`only_loops` blocked).
    for i in 1..=STATIC_SETTLE_FRAMES {
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
        assert_eq!(host.last_gate, Some("draw"), "settle frame {i} uses Gate::Draw");
        assert!(!host.last_only_loops, "settle frame {i} blocks only_loops");
    }
    assert!(!host.flag.written(), "4th unchanged frame trimmed transactions");
    assert_eq!(host.acquires, u32::from(STATIC_SETTLE_FRAMES));
    assert_eq!(host.presents, u32::from(STATIC_SETTLE_FRAMES));

    // Once settled, unchanged resting timer wakes take `Gate::QuietTimer` with zero acquires.
    for _ in 0..3 {
        assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
        assert_eq!(host.last_gate, Some("quiet"));
        assert!(host.last_only_loops);
    }
    assert_eq!(host.unchanged, 3);
    assert_eq!(host.acquires, u32::from(STATIC_SETTLE_FRAMES));
    assert_eq!(host.presents, u32::from(STATIC_SETTLE_FRAMES));

    // Re-dirtying on a quiet timer acquires once async, then reacquires WITH transaction armed.
    host.material_changed = true;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.last_gate, Some("quiet"));
    assert_eq!(host.reacquires, 1);
    assert_eq!(host.tx_on_present.last().copied(), Some(true), "material change must present transactionally");
    assert!(host.flag.written(), "transactions stay armed after material change");
    assert_eq!(host.static_frames, 0);

    // Subsequent frame is back on `Gate::Draw` with `only_loops` blocked until re-settled.
    host.material_changed = false;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.last_gate, Some("draw"));
    assert!(!host.last_only_loops);

    // Finish re-settling (3 more unchanged frames -> total 4).
    for _ in 0..STATIC_SETTLE_FRAMES - 1 {
        assert_eq!(host_step::run(&mut host), Outcome::Presented);
    }
    assert!(!host.flag.written());

    // Unmounting after settle also reacquires transactionally, hides the slot, and drops transactions.
    host.unmount_material = true;
    assert_eq!(host_step::run(&mut host), Outcome::Presented);
    assert_eq!(host.last_gate, Some("quiet"));
    assert_eq!(host.reacquires, 2);
    assert_eq!(host.tx_on_present.last().copied(), Some(true), "unmount hide must present transactionally");
    assert!(!host.active && !host.has_shown && !host.flag.written());

    // After unmount completes, resting timer wakes immediately stay on `Gate::QuietTimer`.
    host.unmount_material = false;
    assert_eq!(host_step::run(&mut host), Outcome::Unchanged);
    assert_eq!(host.last_gate, Some("quiet"));
    assert!(host.last_only_loops);
}

#[test]
fn wants_native_carets_requires_env_windowed_healthy_and_dot_cycle_gate() {
    let rt = crate::Runtime::new((), |_, _| crate::el(), (100.0, 100.0), crate::Env::default());
    let core = rt.core();
    assert!(!core.paint.native_carets);
    assert!(!WindowFrame::wants_native_carets(false, false, core, false, false, false));
    assert!(!WindowFrame::wants_native_carets(false, true, core, false, false, true));
    assert!(!WindowFrame::wants_native_carets(false, false, core, false, true, true));
    assert!(!WindowFrame::wants_native_carets(true, false, core, false, false, true));
    assert!(!WindowFrame::wants_native_carets(false, false, core, true, false, true));
    let dot_cycles = WindowFrame::wants_native_dot_cycles(false, core, false);
    assert_eq!(dot_cycles, !core.loop_check_on());
    assert_eq!(
        WindowFrame::wants_native_carets(false, false, core, false, false, true),
        dot_cycles,
    );
}
