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
