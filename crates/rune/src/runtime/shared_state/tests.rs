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
    let core_ptr = std::ptr::from_ref(rt.core());
    rt.with_runtime_temporarily(|r| {
        assert_eq!(r.state, 7);
        r.state = 8;
    });
    assert_eq!(std::ptr::from_ref(rt.core()), core_ptr, "lend/restore must reuse the core box");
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
    let core_ptr = std::ptr::from_ref(rt.core());
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rt.with_runtime_temporarily(|r| {
            r.state = 4;
            panic!("inside the lend");
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(std::ptr::from_ref(rt.core()), core_ptr, "panic restore must reuse the core box");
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

struct DropTag {
    label: &'static str,
    log: std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
}

impl Drop for DropTag {
    fn drop(&mut self) {
        self.log.lock().unwrap().push(self.label);
    }
}

fn fresh_text() -> crate::text::TextSystem {
    use crate::text::{FontConfig, TextSystem};

    let mut text =
        TextSystem::with_config(FontConfig::new().bundled_fonts(false).system_fonts(false));
    text.set_respect_user_font_smoothing(false);
    text
}

fn fresh_core() -> crate::runtime::RuntimeCore {
    crate::runtime::RuntimeCore::new((64.0, 48.0), Env::default(), fresh_text())
}

fn tagged_waker(
    log: &std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    label: &'static str,
) -> crate::Waker {
    let tag = DropTag { label, log: std::sync::Arc::clone(log) };
    std::sync::Arc::new(move || {
        let _ = &tag;
    })
}

fn tagged_on_panic<S: 'static>(
    log: &std::sync::Arc<std::sync::Mutex<Vec<&'static str>>>,
    label: &'static str,
) -> std::rc::Rc<dyn Fn(&mut S, &crate::PanicReport, &mut crate::Tx)> {
    let tag = DropTag { label, log: std::sync::Arc::clone(log) };
    std::rc::Rc::new(move |_, _, _| {
        let _ = &tag;
    })
}

#[test]
fn core_slot_and_split_runtime_preserve_core_and_drop_state_once() {
    use std::cell::Cell;
    use std::rc::Rc;
    use std::sync::{Arc, Mutex};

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

    let core_log = Arc::new(Mutex::new(Vec::new()));
    let mut first = fresh_core();
    first.set_live_waker(tagged_waker(&core_log, "first"));
    let mut slot = CoreSlot::new(first);
    assert!(slot.is_some());
    let slot_ptr = std::ptr::from_ref(&*slot);
    slot.as_mut().expect("core present").t = 2.5;
    let taken = slot.try_take().expect("take core");
    assert!(slot.is_none());
    assert!(slot.try_take().is_none());
    slot.put(taken);
    assert_eq!(std::ptr::from_ref(&*slot), slot_ptr, "try_take/put must reuse the same heap box");
    assert_eq!(slot.as_ref().expect("core restored").t, 2.5);
    let taken = slot.take();
    assert!(slot.is_none());
    slot.put(taken);
    assert_eq!(std::ptr::from_ref(&*slot), slot_ptr, "take/put must reuse the same heap box");
    assert!(core_log.lock().unwrap().is_empty());

    // Replacing a live core must drop the previous core in place and reuse the same heap box.
    let mut second = fresh_core();
    second.set_live_waker(tagged_waker(&core_log, "second"));
    slot.put(second);
    assert_eq!(std::ptr::from_ref(&*slot), slot_ptr, "replacing an occupied core must reuse box");
    assert_eq!(*core_log.lock().unwrap(), vec!["first"]);
    assert_eq!(slot.t, 0.0);
    drop(slot);
    assert_eq!(*core_log.lock().unwrap(), vec!["first", "second"]);

    // Dropping an empty slot after `take` frees only the backing box, leaving the taken core live.
    let mut lent = CoreSlot::new(fresh_core());
    lent.set_live_waker(tagged_waker(&core_log, "held"));
    let held = lent.take();
    drop(lent);
    assert_eq!(*core_log.lock().unwrap(), vec!["first", "second"]);
    drop(held);
    assert_eq!(*core_log.lock().unwrap(), vec!["first", "second", "held"]);

    let drops = Rc::new(Cell::new(0));
    let mut split = SplitRuntime::new(
        fresh_core(),
        Counted { value: 10, drops: Rc::clone(&drops) },
        counted_view,
    );
    let split_core_ptr = std::ptr::from_ref(split.core());
    let split_state_ptr = split.in_turn_scope_state(|s| std::ptr::from_ref(s));
    split.update(|s, _| s.value += 5);
    assert!(!split.update_if(|_, _| false));
    split.with_runtime_temporarily(|rt| {
        assert_eq!(rt.state.value, 15);
        rt.state.value = 21;
    });
    assert_eq!(std::ptr::from_ref(split.core()), split_core_ptr);
    assert_eq!(split.in_turn_scope_state(|s| std::ptr::from_ref(s)), split_state_ptr);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        split.with_runtime_temporarily(|rt| {
            rt.state.value = 30;
            panic!("unwind inside split lend");
        });
    }));
    assert!(panicked.is_err());
    assert_eq!(std::ptr::from_ref(split.core()), split_core_ptr);
    assert_eq!(split.in_turn_scope_state(|s| std::ptr::from_ref(s)), split_state_ptr);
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

#[test]
fn split_runtime_from_boxed_preserves_fields_size_and_drop_order() {
    use std::sync::{Arc, Mutex};

    struct Tagged {
        value: u32,
        _tag: DropTag,
    }
    fn tagged_view(_: &Tagged, _: &mut crate::Cx<Tagged>) -> crate::El {
        crate::el().size(12.0, 8.0)
    }
    fn poll_fn(_: &mut Tagged, _: f64, _: &mut crate::Tx) -> bool {
        false
    }
    fn on_key_fn(_: &mut Tagged, _: &crate::KeyEvent, _: &mut crate::Tx) -> bool {
        false
    }

    assert_eq!(
        std::mem::size_of::<SplitRuntime<[u8; 65_536]>>(),
        std::mem::size_of::<SplitRuntime<()>>(),
        "SplitRuntime<S> size must not grow with state S",
    );

    let build_boxed = |log: &Arc<Mutex<Vec<&'static str>>>| {
        let mut hooks = crate::runtime::RuntimeHooks::new(tagged_view);
        hooks.on_panic = Some(tagged_on_panic(log, "hooks"));
        let mut rt = crate::Runtime::boxed_from_parts(
            (64.0, 48.0),
            Env::default(),
            fresh_text(),
            Box::new(Tagged { value: 7, _tag: DropTag { label: "state", log: Arc::clone(log) } }),
            Some(poll_fn),
            Some(on_key_fn),
            hooks,
        );
        rt.core_mut().set_live_waker(tagged_waker(log, "core"));
        rt
    };

    let baseline_log = Arc::new(Mutex::new(Vec::new()));
    drop(build_boxed(&baseline_log));
    let expected = baseline_log.lock().unwrap().clone();
    assert_eq!(expected, vec!["core", "state", "hooks"]);

    let boxed_log = Arc::new(Mutex::new(Vec::new()));
    let mut split = SplitRuntime::from_boxed_runtime(build_boxed(&boxed_log));
    assert!(boxed_log.lock().unwrap().is_empty(), "splitting must not drop any field");
    assert!(split.poll.is_some());
    assert!(split.on_key.is_some());
    let core_ptr = std::ptr::from_ref(split.core());
    let state_ptr = split.in_turn_scope_state(|s| std::ptr::from_ref(s));
    split.with_runtime_temporarily(|rt| {
        assert_eq!(rt.state.value, 7);
        rt.state.value = 99;
    });
    assert_eq!(std::ptr::from_ref(split.core()), core_ptr);
    assert_eq!(split.in_turn_scope_state(|s| std::ptr::from_ref(s)), state_ptr);
    assert_eq!(split.in_turn_scope_state(|s| s.value), 99);
    assert!(boxed_log.lock().unwrap().is_empty());
    drop(split);
    assert_eq!(*boxed_log.lock().unwrap(), expected, "from_boxed_runtime must match Runtime drop order");

    let new_log = Arc::new(Mutex::new(Vec::new()));
    let mut split_new = SplitRuntime::new(
        fresh_core(),
        Tagged { value: 1, _tag: DropTag { label: "state", log: Arc::clone(&new_log) } },
        tagged_view,
    );
    split_new.set_live_waker(tagged_waker(&new_log, "core"));
    let mut cfg = crate::runtime::api::RuntimeConfig::default();
    cfg.on_panic = Some(tagged_on_panic(&new_log, "hooks"));
    split_new.configure(cfg);
    drop(split_new);
    assert_eq!(*new_log.lock().unwrap(), expected, "SplitRuntime::new must match Runtime drop order");
}

#[cfg(all(debug_assertions, not(target_arch = "wasm32")))]
#[test]
fn debug_split_runtime_from_boxed_keeps_512_kib_state_off_1_mb_stack() {
    type HalfMeg = [u8; 512 * 1024];

    let handle = std::thread::Builder::new()
        .name("rune-512k-split-runtime-stack".into())
        .stack_size(1024 * 1024)
        .spawn(|| {
            let state: Box<HalfMeg> = vec![1u8; 512 * 1024]
                .into_boxed_slice()
                .try_into()
                .expect("512 KiB boxed slice converts to boxed array in place");
            let spec = crate::AppSpec::new(
                "half-meg-split",
                (120.0, 80.0),
                || unreachable!("runtime_for_configured uses caller-supplied Box<S>"),
                |_: &HalfMeg, _: &mut crate::Cx<HalfMeg>| crate::el(),
            );
            let rt = crate::app::runtime_for_configured(
                &spec,
                state,
                spec.size,
                Env::new(true, 1.0),
                std::sync::Arc::new(|| {}),
                None,
            );
            let mut split = SplitRuntime::from_boxed_runtime(rt);
            split.in_turn_scope_state(|s| s.iter().map(|&b| usize::from(b)).sum::<usize>())
        })
        .expect("spawn 1 MB stack thread");
    assert_eq!(
        handle.join().expect("512 KiB SplitRuntime::from_boxed_runtime must not overflow 1 MB stack"),
        512 * 1024,
    );
}
