use super::geometry::{
    MacResizeDraw, MacResizeDrawInputs, SyncResizeGuard, SyncResizeHost, macos_resize_draw_action,
};
use crate::ResizeSync;
use crate::system_material::PresentFlag;

fn ready_inputs() -> MacResizeDrawInputs {
    MacResizeDrawInputs {
        size: (1280, 800),
        in_live_resize: false,
        reentrant: false,
        shown: true,
        uncovered: true,
        minimized: false,
        frame_moving: false,
        resize_sync: ResizeSync::Auto,
    }
}

#[test]
fn macos_non_live_resize_draws_synchronously_by_default_and_respects_all_guards() {
    // Zoom / un-zoom / animated setFrame:display:animate:YES (`inLiveResize == NO`) draws
    // synchronously inside a scoped transaction under both `Auto` and `On`.
    assert_eq!(macos_resize_draw_action(ready_inputs()), MacResizeDraw::SyncTransaction);
    assert_eq!(
        macos_resize_draw_action(MacResizeDrawInputs { resize_sync: ResizeSync::On, ..ready_inputs() }),
        MacResizeDraw::SyncTransaction
    );

    // Explicit opt-out (`ResizeSync::Off` / `RUNE_RESIZE_SYNC=0`) falls back to deferred redraw.
    assert_eq!(
        macos_resize_draw_action(MacResizeDrawInputs { resize_sync: ResizeSync::Off, ..ready_inputs() }),
        MacResizeDraw::RequestRedraw
    );
    assert!(ResizeSync::Auto.allows_macos_sync_redraw());
    assert!(ResizeSync::On.allows_macos_sync_redraw());
    assert!(!ResizeSync::Off.allows_macos_sync_redraw());

    // Live edge drag keeps the live-resize path (even when `ResizeSync::Off` is set).
    assert_eq!(
        macos_resize_draw_action(MacResizeDrawInputs {
            in_live_resize: true,
            resize_sync: ResizeSync::Off,
            ..ready_inputs()
        }),
        MacResizeDraw::LiveResize
    );

    // Hidden / before first show / covered / minimized / zero-size / Rune-driven frame move /
    // re-entrancy all decline synchronous draws cleanly.
    for (label, inputs) in [
        ("zero width", MacResizeDrawInputs { size: (0, 800), ..ready_inputs() }),
        ("zero height", MacResizeDrawInputs { size: (1280, 0), ..ready_inputs() }),
        ("not shown", MacResizeDrawInputs { shown: false, ..ready_inputs() }),
        ("covered", MacResizeDrawInputs { uncovered: false, ..ready_inputs() }),
        ("minimized", MacResizeDrawInputs { minimized: true, ..ready_inputs() }),
        ("frame_moving", MacResizeDrawInputs { frame_moving: true, ..ready_inputs() }),
        ("reentrant non-live", MacResizeDrawInputs { reentrant: true, ..ready_inputs() }),
        ("reentrant live", MacResizeDrawInputs { in_live_resize: true, reentrant: true, ..ready_inputs() }),
    ] {
        assert_eq!(
            macos_resize_draw_action(inputs),
            MacResizeDraw::RequestRedraw,
            "{label} must defer to RequestRedraw"
        );
    }
}

struct FakeSyncHost {
    in_draw: bool,
    in_sync_resize_draw: bool,
    flag: PresentFlag,
    layer_tx: bool,
    writes: Vec<bool>,
}

impl FakeSyncHost {
    fn new() -> Self {
        Self {
            in_draw: false,
            in_sync_resize_draw: false,
            flag: PresentFlag::default(),
            layer_tx: false,
            writes: Vec::new(),
        }
    }

    fn apply_flag(&mut self, change: Option<bool>) {
        if let Some(on) = change {
            self.layer_tx = on;
            self.writes.push(on);
        }
    }
}

impl SyncResizeHost for FakeSyncHost {
    fn sync_resize_busy(&self) -> bool {
        self.in_draw || self.in_sync_resize_draw
    }

    fn set_sync_resize_busy(&mut self, busy: bool) {
        self.in_sync_resize_draw = busy;
    }

    fn set_sync_resize_transaction(&mut self, on: bool) {
        let change = self.flag.sync_resize(on);
        self.apply_flag(change);
    }
}

#[test]
fn sync_resize_guard_enables_and_restores_transactions_without_leaking_on_idle_or_unwind() {
    let mut host = FakeSyncHost::new();
    assert!(!host.layer_tx);

    // Normal zoom frame step: enables transaction before draw, blocks re-entry, restores async
    // presentation immediately on drop.
    {
        let guard = SyncResizeGuard::enter(&mut host).expect("first entry succeeds");
        assert!(guard.host.layer_tx, "presentsWithTransaction enabled during synchronous resize draw");
        assert!(guard.host.flag.written());
        assert!(guard.host.in_sync_resize_draw);
        assert!(SyncResizeGuard::enter(guard.host).is_none(), "nested sync resize draw rejected");
    }
    assert!(!host.layer_tx, "steady-state async presentation restored after zoom step");
    assert!(!host.flag.written());
    assert!(!host.in_sync_resize_draw);
    assert_eq!(host.writes, vec![true, false]);

    // Re-entering while already inside `Host::draw` is rejected without touching transactions.
    host.writes.clear();
    host.in_draw = true;
    assert!(SyncResizeGuard::enter(&mut host).is_none());
    assert!(!host.layer_tx);
    assert!(host.writes.is_empty());
    host.in_draw = false;

    // Panic unwind inside the draw still restores `presentsWithTransaction` and busy state.
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let guard = SyncResizeGuard::enter(&mut host).expect("entry before unwind");
        assert!(guard.host.layer_tx);
        panic!("simulated draw panic");
    }));
    assert!(res.is_err());
    assert!(!host.layer_tx, "unwind must restore async presentation");
    assert!(!host.flag.written());
    assert!(!host.in_sync_resize_draw);
}

#[test]
fn sync_resize_guard_preserves_transactions_needed_by_other_owners() {
    for (label, set_owner) in [
        ("live_resize", (|f: &mut PresentFlag, on| f.live(on)) as fn(&mut PresentFlag, bool) -> Option<bool>),
        ("materials", |f, on| f.materials(on)),
        ("moving", |f, on| f.moving(on)),
        ("native_views", |f, on| f.native_views(on)),
        ("dot_cycles", |f, on| f.dot_cycles(on)),
        ("launch", |f, on| f.launch(on)),
    ] {
        let mut host = FakeSyncHost::new();
        let on = set_owner(&mut host.flag, true);
        host.apply_flag(on);
        assert!(host.layer_tx, "{label} enabled transactions");
        host.writes.clear();

        {
            let guard = SyncResizeGuard::enter(&mut host).expect("guard enters");
            assert!(guard.host.layer_tx);
        }
        assert!(host.layer_tx, "{label} must keep transactions on after sync_resize exits");
        assert!(host.flag.written());
        assert!(host.writes.is_empty(), "{label} already held transactions; zero redundant writes");

        let off = set_owner(&mut host.flag, false);
        host.apply_flag(off);
        assert!(!host.layer_tx, "dropping {label} finally restores async presentation");
    }

    // If a material activates *during* a sync resize draw, dropping the guard keeps transactions
    // on for the material rather than turning them off underneath it.
    let mut host = FakeSyncHost::new();
    {
        let guard = SyncResizeGuard::enter(&mut host).expect("guard enters");
        assert!(guard.host.layer_tx);
        let change = guard.host.flag.materials(true);
        assert_eq!(change, None, "already transactional during sync resize draw");
    }
    assert!(host.layer_tx, "material activated mid-draw keeps transactions on");
    assert!(host.flag.written());
    let off = host.flag.materials(false);
    host.apply_flag(off);
    assert!(!host.layer_tx);
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
#[test]
fn macos_metal_layer_presents_with_transaction_toggles_and_restores_across_sync_resize() {
    use objc2::rc::Retained;
    use objc2::runtime::{AnyClass, AnyObject, Bool};
    use objc2::msg_send;

    // SAFETY: `CAMetalLayer` is a standard QuartzCore class whose `+new` returns a retained instance.
    let layer: Retained<AnyObject> = unsafe {
        msg_send![AnyClass::get(c"CAMetalLayer").expect("QuartzCore"), new]
    };
    let read_tx = |layer: &AnyObject| -> bool {
        // SAFETY: `layer` is a live `CAMetalLayer`; `presentsWithTransaction` returns `BOOL`.
        unsafe {
            let b: Bool = msg_send![layer, presentsWithTransaction];
            b.as_bool()
        }
    };

    struct MetalLayerHost<'a> {
        layer: &'a AnyObject,
        busy: bool,
        flag: PresentFlag,
    }
    impl SyncResizeHost for MetalLayerHost<'_> {
        fn sync_resize_busy(&self) -> bool { self.busy }
        fn set_sync_resize_busy(&mut self, busy: bool) { self.busy = busy; }
        fn set_sync_resize_transaction(&mut self, on: bool) {
            if let Some(write) = self.flag.sync_resize(on) {
                // SAFETY: `self.layer` is a live `CAMetalLayer` owned by this test.
                unsafe { let _: () = msg_send![self.layer, setPresentsWithTransaction: Bool::new(write)]; }
            }
        }
    }

    let mut host = MetalLayerHost { layer: &layer, busy: false, flag: PresentFlag::default() };
    assert!(!read_tx(&layer));
    {
        let guard = SyncResizeGuard::enter(&mut host).expect("enter");
        assert!(read_tx(guard.host.layer), "CAMetalLayer.presentsWithTransaction must be YES during zoom draw");
    }
    assert!(!read_tx(&layer), "CAMetalLayer.presentsWithTransaction must return to NO after zoom draw");
}

#[test]
fn sync_resize_guard_clears_flag_even_when_surface_is_lost_mid_draw() {
    struct SurfaceLossHost {
        has_surface: bool,
        busy: bool,
        flag: PresentFlag,
        layer_writes: Vec<bool>,
    }

    impl SyncResizeHost for SurfaceLossHost {
        fn sync_resize_busy(&self) -> bool {
            self.busy
        }

        fn set_sync_resize_busy(&mut self, busy: bool) {
            self.busy = busy;
        }

        fn set_sync_resize_transaction(&mut self, on: bool) {
            if let Some(write) = self.flag.apply_sync_resize(self.has_surface, on)
                && self.has_surface
            {
                self.layer_writes.push(write);
            }
        }
    }

    // Arming when no Metal surface exists (CPU window or already-lost surface) must not latch.
    let mut cpu_host = SurfaceLossHost {
        has_surface: false,
        busy: false,
        flag: PresentFlag::default(),
        layer_writes: Vec::new(),
    };
    {
        let guard = SyncResizeGuard::enter(&mut cpu_host).expect("enter without surface");
        assert!(!guard.host.flag.written(), "arming without a surface must not latch sync_resize");
    }
    assert!(!cpu_host.flag.written());
    assert!(cpu_host.layer_writes.is_empty());

    // Surface present on entry, then lost mid-draw (`Win::surface.take()` during failed recovery):
    // guard drop must still clear `PresentFlag::sync_resize` unconditionally.
    let mut loss_host = SurfaceLossHost {
        has_surface: true,
        busy: false,
        flag: PresentFlag::default(),
        layer_writes: Vec::new(),
    };
    {
        let guard = SyncResizeGuard::enter(&mut loss_host).expect("enter with surface");
        assert!(guard.host.flag.written());
        assert_eq!(guard.host.layer_writes, vec![true]);
        // Simulate mid-draw surface teardown / failed recovery.
        guard.host.has_surface = false;
    }
    assert!(!loss_host.flag.written(), "sync_resize must clear even after mid-draw surface loss");
    assert!(!loss_host.busy);
    // Re-attaching a new surface later starts clean (async) and can arm/clear normally.
    loss_host.has_surface = true;
    assert_eq!(loss_host.flag.apply_sync_resize(true, true), Some(true));
    assert_eq!(loss_host.flag.apply_sync_resize(true, false), Some(false));
    assert!(!loss_host.flag.written());

    // Mid-draw surface loss while another owner (materials) is still active clears only
    // `sync_resize`, preserving the other owner until it clears too.
    let mut shared_host = SurfaceLossHost {
        has_surface: true,
        busy: false,
        flag: PresentFlag::default(),
        layer_writes: Vec::new(),
    };
    assert_eq!(shared_host.flag.materials(true), Some(true));
    {
        let guard = SyncResizeGuard::enter(&mut shared_host).expect("enter with materials");
        assert!(guard.host.flag.written());
        guard.host.has_surface = false;
    }
    assert!(shared_host.flag.written(), "materials owner still active");
    assert_eq!(shared_host.flag.materials(false), Some(false));
    assert!(!shared_host.flag.written(), "sync_resize did not stay latched after materials cleared");
}

#[test]
fn ordinary_redraw_preserves_live_resize_transaction_while_appkit_in_live_resize() {
    use crate::window::host::draw::macos_live_resize_transaction;

    // Visible window while AppKit reports `inLiveResize == YES`: both resize-triggered and
    // ordinary redraws preserve `PresentFlag::live` until `NSWindowDidEndLiveResizeNotification`.
    assert!(macos_live_resize_transaction(false, true));
    let mut flag = PresentFlag::default();
    assert_eq!(flag.live(macos_live_resize_transaction(false, true)), Some(true));
    assert!(flag.written());
    // An ordinary redraw mid-drag still passes `in_live_resize == true`, keeping transactions on.
    assert_eq!(flag.live(macos_live_resize_transaction(false, true)), None);
    assert!(flag.written(), "ordinary redraw during live drag must not clear live transaction owner");

    // Non-live synchronous redraws (zoom / scale change where `in_live_resize == false`) must not
    // arm `PresentFlag::live`, and post-drag ordinary redraws clear `live`.
    assert!(!macos_live_resize_transaction(false, false));
    assert_eq!(flag.live(macos_live_resize_transaction(false, false)), Some(false));
    assert!(!flag.written());

    // Hidden windows never hold `PresentFlag::live`.
    assert!(!macos_live_resize_transaction(true, true));
    assert!(!macos_live_resize_transaction(true, false));
}

#[test]
fn scale_change_and_resize_paths_share_guard_predicate_and_macos_zoom_defers_off_event_handler() {
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let geometry_src = std::fs::read_to_string(
        manifest.join("src/window/host/events/window/geometry.rs"),
    )
    .expect("read geometry.rs");

    // `on_moved`, `on_resized`, and `on_scale_factor_changed` must all route through
    // `run_macos_resize_draw` (which enforces `macos_resize_draw_action`), and only
    // `run_macos_resize_draw` may invoke `draw_in_sync_resize_transaction`.
    let run_calls = geometry_src.matches("self.run_macos_resize_draw(").count();
    assert_eq!(
        run_calls, 3,
        "on_moved, on_resized, and on_scale_factor_changed must all route through run_macos_resize_draw (found {run_calls})"
    );
    let direct_sync_calls = geometry_src.matches("self.draw_in_sync_resize_transaction()").count();
    assert_eq!(
        direct_sync_calls, 1,
        "only run_macos_resize_draw may call draw_in_sync_resize_transaction directly (found {direct_sync_calls})"
    );

    // `chrome/mac.rs` must defer `zoom:` / `performZoom:` via `run_later` so winit's active
    // event handler returns before AppKit runs its `setFrame:display:animate:YES` loop.
    let chrome_mac_src = std::fs::read_to_string(
        manifest.join("src/window/chrome/mac.rs"),
    )
    .expect("read chrome/mac.rs");
    assert!(
        chrome_mac_src.contains("fn defer_ns_window_zoom(")
            && chrome_mac_src.contains("crate::platform::macos::run_later(\"window zoom\""),
        "chrome/mac.rs must defer AppKit zoom calls via platform::macos::run_later"
    );
}

#[test]
fn noop_occluded_false_preserves_presented_and_damage_while_genuine_uncover_clears() {
    use super::cover_transition_uncovered;
    use crate::window::state::{Cover, Life, Sight};
    use crate::window::surface::Presented;
    use crate::window::surface::damage::{Damage, GlyphAtlas};
    use crate::{Env, Runtime, el};

    let mut rt = Runtime::new((), |_, _| el().size(800.0, 500.0), (800.0, 500.0), Env::new(false, 2.0));
    rt.frame(0.0);
    let cfg = rune_gpu::SurfaceConfiguration {
        usage: rune_gpu::TextureUsages::RENDER_ATTACHMENT,
        format: rune_gpu::TextureFormat::Bgra8UnormSrgb,
        width: 1600,
        height: 1000,
        present_mode: rune_gpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode: rune_gpu::CompositeAlphaMode::PreMultiplied,
        view_formats: vec![],
        color_space: Default::default(),
    };
    let mut presented = None;
    assert!(Presented::settle_core(&mut presented, rt.core(), &cfg, false, None, true, false));
    assert!(Presented::is_valid(&presented));

    let size = (1600, 1000);
    let clear = [0.0; 4];
    let mut damage = Damage::default();
    damage.note_whole(size, clear, 1, GlyphAtlas::default(), [0.0; 2]);
    assert!(damage.current(size, clear, 1));

    // 1. Launch under PresumeShown: window is already Shown/Seen (`was == false`).
    //    Initial `Occluded(false)` confirms visibility with no cover transition and must preserve
    //    both `presented` and `damage`.
    let mut life = Life::Shown { sight: Sight::Seen };
    let was_covered = life.covered();
    let was = life.cover(Cover::System, false);
    assert!(!was && !life.covered());
    if was != life.covered() {
        presented = None;
    }
    if cover_transition_uncovered(was_covered, life.covered()) {
        damage.reset();
    }
    assert!(Presented::is_valid(&presented), "no-op Occluded(false) must preserve Frame 1 Presented");
    assert!(damage.current(size, clear, 1), "no-op Occluded(false) must preserve Frame 1 Damage");

    // 2. Genuine occlusion (`was == false -> covered == true`): clears `presented`, keeps `damage`
    //    until uncover.
    let was_covered = life.covered();
    let was = life.cover(Cover::System, true);
    assert!(!was && life.covered());
    if was != life.covered() {
        presented = None;
    }
    if cover_transition_uncovered(was_covered, life.covered()) {
        damage.reset();
    }
    assert!(!Presented::is_valid(&presented), "genuine Occluded(true) must clear Presented");
    assert!(damage.current(size, clear, 1));

    // Re-seed `presented` to prove genuine un-occlusion (`was == true -> covered == false`) clears
    // BOTH `presented` and `damage` and triggers reveal redraw (`was == true`).
    assert!(Presented::settle_core(&mut presented, rt.core(), &cfg, false, None, true, false));
    let was_covered = life.covered();
    let was = life.cover(Cover::System, false);
    assert!(was && !life.covered());
    if was != life.covered() {
        presented = None;
    }
    if cover_transition_uncovered(was_covered, life.covered()) {
        damage.reset();
    }
    assert!(!Presented::is_valid(&presented), "genuine un-occlusion must clear Presented");
    assert!(!damage.current(size, clear, 1), "genuine un-occlusion must reset Damage");

    // Verify `Host::set_cover` in `lifecycle.rs` guards `l.presented = None` on `was != self.life.covered()`.
    let manifest = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let lifecycle_src = std::fs::read_to_string(manifest.join("src/window/host/lifecycle.rs"))
        .expect("read lifecycle.rs");
    let set_cover_start = lifecycle_src.find("fn set_cover(").expect("set_cover in lifecycle.rs");
    let set_cover_end = lifecycle_src[set_cover_start..]
        .find("fn rest_step(")
        .map_or(lifecycle_src.len(), |off| set_cover_start + off);
    let set_cover_body = &lifecycle_src[set_cover_start..set_cover_end];
    assert!(
        set_cover_body.contains("if was != self.life.covered()"),
        "Host::set_cover must only invalidate l.presented on an actual cover transition"
    );
}

#[test]
fn noop_scale_factor_changed_preserves_damage_and_real_change_resets() {
    use super::geometry::reset_damage_if_scale_changed;
    use crate::window::surface::damage::{Damage, GlyphAtlas};

    let size = (1600, 1000);
    let clear = [0.0; 4];
    let mut damage = Damage::default();
    damage.note_whole(size, clear, 1, GlyphAtlas::default(), [0.0; 2]);
    assert!(damage.current(size, clear, 1));

    // Initial launch `ScaleFactorChanged { scale_factor: 2.0 }` when Frame 1 already rendered at
    // 2.0x with the same viewport and unresized surface must be a clean no-op preserving `damage`.
    assert!(
        !reset_damage_if_scale_changed(&mut damage, false, (800.0, 500.0), (800.0, 500.0), 2.0, 2.0),
        "no-op ScaleFactorChanged must report unchanged"
    );
    assert!(damage.current(size, clear, 1), "no-op ScaleFactorChanged must preserve Damage");

    // Genuine scale change resets `damage`.
    assert!(reset_damage_if_scale_changed(&mut damage, false, (800.0, 500.0), (800.0, 500.0), 1.0, 2.0));
    assert!(!damage.current(size, clear, 1), "scale change must reset Damage");

    // Genuine viewport change resets `damage`.
    damage.note_whole(size, clear, 1, GlyphAtlas::default(), [0.0; 2]);
    assert!(reset_damage_if_scale_changed(&mut damage, false, (900.0, 500.0), (800.0, 500.0), 2.0, 2.0));
    assert!(!damage.current(size, clear, 1), "viewport change must reset Damage");

    // Surface resize resets `damage` even if viewport/scale happen to match.
    damage.note_whole(size, clear, 1, GlyphAtlas::default(), [0.0; 2]);
    assert!(reset_damage_if_scale_changed(&mut damage, true, (800.0, 500.0), (800.0, 500.0), 2.0, 2.0));
    assert!(!damage.current(size, clear, 1), "surface resize must reset Damage");
}

#[test]
fn pending_surface_resize_coalesces_bursts_round_trips_and_zero_size_before_acquire() {
    use crate::window::host::draw::{AcquirePrep, prepare_window_acquire};
    use crate::window::surface::configure::{PendingSurfaceResize, should_defer_surface_configure};

    const MAX_DIM: u32 = 16_384;
    let a = (800, 600);
    let b = (920, 660);
    let c = (1080, 740);

    for defer in [false, true] {
        for has_surface in [false, true] {
            for has_gpu in [false, true] {
                assert_eq!(
                    should_defer_surface_configure(defer, has_surface, has_gpu),
                    defer && has_surface && has_gpu,
                );
            }
        }
    }

    let mut configured = a;
    let mut pending = PendingSurfaceResize::default();

    // A -> B -> C while gated: coalesces to a single Reconfigure(C) when acquire runs.
    assert_eq!(pending.stage(configured, b), (true, b));
    assert!(pending.is_pending());
    assert_eq!(pending.effective(configured), b);
    assert_eq!(pending.stage(configured, c), (true, c));
    assert!(pending.is_pending());
    assert_eq!(pending.effective(configured), c);
    assert_eq!(
        prepare_window_acquire(false, c, configured, true, MAX_DIM),
        AcquirePrep::Reconfigure(c.0, c.1),
    );
    configured = c;
    pending.clear();
    assert!(!pending.is_pending());

    // Round-trip C -> B -> C before acquire: 0 reconfigures, pending cleared, still reports changed.
    assert_eq!(pending.stage(configured, b), (true, b));
    assert!(pending.is_pending());
    assert_eq!(pending.stage(configured, c), (true, c));
    assert!(!pending.is_pending());
    assert_eq!(
        prepare_window_acquire(false, c, configured, true, MAX_DIM),
        AcquirePrep::Ready,
    );
    assert_eq!(pending.take(), None);

    // Stale staged B when live inner_size already reverted to C: 0 reconfigures, take() reports Some(B)
    // so prepare_surface_for_acquire reconciles the runtime viewport back to C.
    assert_eq!(pending.stage(configured, b), (true, b));
    assert_eq!(
        prepare_window_acquire(false, c, configured, true, MAX_DIM),
        AcquirePrep::Ready,
    );
    assert_eq!(pending.take(), Some(b));
    assert!(!pending.is_pending());

    // Zero-size minimize after staging clears pending state and skips acquire with 0 reconfigures.
    assert_eq!(pending.stage(configured, a), (true, a));
    pending.clear();
    assert!(!pending.is_pending());
    assert_eq!(
        prepare_window_acquire(false, (0, 0), configured, true, MAX_DIM),
        AcquirePrep::SkipOccluded,
    );
    assert_eq!(
        prepare_window_acquire(true, a, configured, true, MAX_DIM),
        AcquirePrep::SkipOccluded,
    );
}
