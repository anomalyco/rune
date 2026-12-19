//! [`SharedRuntime::with_runtime_temporarily`] lends the window's own tree and hooks out and
//! back: it builds no placeholder `RuntimeCore`, so it never resets a headless clock, and it
//! restores the window even when the closure panics.

use super::*;
use crate::SharedWindowSpec;
use crate::app::shared_runtime::shared_runtime_for_spec;
use crate::runtime::Env;

fn view(_: &u32, _: &mut crate::Cx<u32>) -> crate::El {
    crate::el().size(10.0, 10.0)
}

fn shared(state: u32) -> SharedRuntime<u32> {
    let shared = SharedState::new(state);
    let spec = SharedWindowSpec::new("secondary", "Secondary", (80.0, 60.0), view);
    shared_runtime_for_spec(&spec, shared, (80.0, 60.0), Env::default(), std::sync::Arc::new(|| {}), None, true)
}

#[test]
fn with_runtime_temporarily_keeps_state_and_restores_the_window() {
    let mut rt = shared(7);
    rt.with_runtime_temporarily(|r| {
        assert_eq!(r.state, 7);
        r.state = 8;
    });
    assert_eq!(*rt.shared.borrow(), 8, "the state is installed again");
    // The retained tree came back too: a frame still draws through the window's own core.
    rt.with_driver(&mut |core, app| {
        core.frame(app, 0.0);
    });
    assert!(!rt.core().tree.nodes.is_empty(), "the window's tree survived the lend");
}

#[test]
fn with_runtime_temporarily_restores_state_and_tree_through_a_panic() {
    let mut rt = shared(3);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.with_runtime_temporarily(|r| {
            r.state = 4;
            panic!("inside the lend");
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(*rt.shared.borrow(), 4, "the state is installed again after a panic");
    rt.with_driver(&mut |core, app| {
        core.frame(app, 0.0);
    });
    assert!(!rt.core().tree.nodes.is_empty(), "the window's tree survived the panic");
}

/// A lend must not build a `RuntimeCore`, whose headless resets restart a recording's clock:
/// a lent-and-restored window leaves a running fake recording where its frames had it.
#[cfg(feature = "media")]
#[test]
fn with_runtime_temporarily_does_not_reset_the_headless_recorder_clock() {
    crate::FakeMicrophone::silence().install();
    let path = std::env::temp_dir().join(format!("rune-shared-lend-{}.wav", std::process::id()));
    // The window is built (and its new `RuntimeCore` resets the headless clock) before the
    // recording starts, so only the lend sits between the start and the frames after it.
    let mut rt = shared(0);
    let rec = crate::Recorder::to_file(path.clone()).fake(crate::FakeMicrophone::silence());
    crate::video::headless_frame(4.0);
    rec.start();
    crate::recorder::headless_frame(4.0);
    assert!(rec.elapsed().abs() < 1e-6, "{}", rec.elapsed());

    rt.with_runtime_temporarily(|_| {});

    crate::video::headless_frame(5.0);
    crate::recorder::headless_frame(5.0);
    let elapsed = rec.elapsed();
    rec.cancel();
    std::fs::remove_file(&path).ok();
    assert!((elapsed - 1.0).abs() < 1e-6, "the lend reset the recording clock: {elapsed}");
}

#[test]
fn core_slot_and_split_runtime_preserve_core_and_drop_state_once() {
    use std::cell::Cell;
    use std::rc::Rc;
    use crate::runtime::RuntimeCore;
    use crate::text::{FontConfig, TextSystem};

    struct Counted {
        value: u32,
        drops: Rc<Cell<usize>>,
    }
    impl Drop for Counted {
        fn drop(&mut self) {
            self.drops.set(self.drops.get() + 1);
        }
    }
    fn counted_view(_: &Counted, _: &mut crate::Cx<Counted>) -> crate::El {
        crate::el().size(12.0, 8.0)
    }
    fn fresh_core() -> RuntimeCore {
        let mut text =
            TextSystem::with_config(FontConfig::new().bundled_fonts(false).system_fonts(false));
        text.set_respect_user_font_smoothing(false);
        RuntimeCore::new((64.0, 48.0), Env::default(), text)
    }

    let mut slot = CoreSlot::new(fresh_core());
    assert!(slot.is_some());
    slot.as_mut().expect("core present").t = 2.5;
    let taken = slot.try_take().expect("take core");
    assert!(slot.is_none());
    assert!(slot.try_take().is_none());
    slot.put(taken);
    assert_eq!(slot.as_ref().expect("core restored").t, 2.5);
    // Replacing a live core must route the previous boxed core through `drop_boxed_core`.
    slot.put(fresh_core());
    assert_eq!(slot.t, 0.0);
    drop(slot);

    let drops = Rc::new(Cell::new(0));
    let mut split = SplitRuntime::new(
        fresh_core(),
        Counted { value: 10, drops: Rc::clone(&drops) },
        counted_view,
    );
    split.update(|s, _| s.value += 5);
    assert!(!split.update_if(|_, _| false));
    split.with_runtime_temporarily(|rt| {
        assert_eq!(rt.state.value, 15);
        rt.state.value = 21;
    });
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        split.with_runtime_temporarily(|rt| {
            rt.state.value = 30;
            panic!("unwind inside split lend");
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(split.in_turn_scope_state(|s| s.value), 30);
    split.with_scoped_driver(|core, app| {
        core.frame(app, 0.0);
    });
    assert!(!split.core().tree.nodes.is_empty());
    assert_eq!(drops.get(), 0);
    drop(split);
    assert_eq!(drops.get(), 1);

    let from_rt = SplitRuntime::from_runtime(crate::Runtime::from_core(
        fresh_core(),
        Counted { value: 42, drops: Rc::clone(&drops) },
        counted_view,
    ));
    drop(from_rt);
    assert_eq!(drops.get(), 2);
}
