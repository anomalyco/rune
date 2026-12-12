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
        let mut guard = SyncResizeGuard::enter(&mut host).expect("first entry succeeds");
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
        let mut guard = SyncResizeGuard::enter(&mut host).expect("guard enters");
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
