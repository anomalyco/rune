//! Tests for native OS stack segment continuation (`maybe_grow`).

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::rc::Rc;

use crate::stack::{maybe_grow, stack_grow_count};

thread_local! {
    static TLS_TAG: Cell<u64> = const { Cell::new(0) };
}

#[test]
fn maybe_grow_smoke_preserves_tls_and_non_send_borrows() {
    let non_send = Rc::new(Cell::new(0usize));
    TLS_TAG.with(|tag| tag.set(10));
    let before = stack_grow_count();

    let got = maybe_grow(|| {
        non_send.set(non_send.get() + 1);
        TLS_TAG.with(|tag| tag.set(tag.get() + 5));
        maybe_grow(|| {
            non_send.set(non_send.get() + 2);
            TLS_TAG.with(|tag| tag.set(tag.get() + 7));
            42u64
        })
    });

    assert_eq!(got, 42);
    assert_eq!(non_send.get(), 3);
    assert_eq!(TLS_TAG.with(Cell::get), 22);
    assert!(stack_grow_count() >= before);
}

#[cfg(any(
    windows,
    all(
        any(target_os = "macos", target_os = "linux"),
        any(target_arch = "aarch64", target_arch = "x86_64")
    )
))]
mod native_continuation {
    use std::cell::Cell;
    use std::hint::black_box;
    use std::rc::Rc;
    use std::thread::{self, ThreadId};

    use super::TLS_TAG;
    use crate::stack::{maybe_grow, stack_grow_count};

    /// Non-tail-recursive probe that holds a live 4 KiB array on each stack frame so 2,000 frames
    /// require ~8 MiB of stack — guaranteed to cross multiple 1 MiB continuation segments on a
    /// 512 KiB worker thread even under `-O2` (`[profile.test]`).
    #[inline(never)]
    fn deep_sum(depth: usize, expected_tid: ThreadId, non_send: &Rc<Cell<usize>>) -> u64 {
        let mut frame_scratch = [0u8; 4096];
        frame_scratch[0] = (depth & 0xff) as u8;
        frame_scratch[4095] = ((depth >> 8) & 0xff) as u8;
        black_box(&mut frame_scratch);

        assert_eq!(
            thread::current().id(),
            expected_tid,
            "stack continuation must stay on the exact same OS thread"
        );
        non_send.set(non_send.get() + 1);
        TLS_TAG.with(|tag| tag.set(tag.get() + 1));

        let sub = if depth == 0 {
            0
        } else {
            maybe_grow(|| deep_sum(depth - 1, expected_tid, non_send))
        };

        let lo = u64::from(black_box(&frame_scratch)[0]);
        let hi = u64::from(black_box(&frame_scratch)[4095]);
        sub + lo + hi + 1
    }

    #[inline(never)]
    fn deep_panic_probe(depth: usize, before_grow: u64, visited: &Rc<Cell<usize>>) -> u64 {
        let mut frame_scratch = [0u8; 4096];
        frame_scratch[0] = (depth & 0xff) as u8;
        black_box(&mut frame_scratch);

        visited.set(visited.get() + 1);
        TLS_TAG.with(|tag| tag.set(tag.get() + 1));

        if depth == 0 {
            assert!(
                stack_grow_count() > before_grow,
                "panic probe must have entered at least one grown stack segment before panicking"
            );
            panic!("boom from grown stack segment");
        }

        let sub = maybe_grow(|| deep_panic_probe(depth - 1, before_grow, visited));
        sub + u64::from(black_box(&frame_scratch)[0])
    }

    #[test]
    fn deep_recursion_grows_preserves_tls_and_non_send_borrows() {
        let handle = thread::Builder::new()
            .name("rune-taffy-stack-deep".into())
            .stack_size(512 * 1024)
            .spawn(|| {
                let tid = thread::current().id();
                let non_send = Rc::new(Cell::new(0usize));
                TLS_TAG.with(|tag| tag.set(100));

                let before = stack_grow_count();
                let depth = 2_000usize;
                let got = maybe_grow(|| deep_sum(depth, tid, &non_send));
                let after = stack_grow_count();

                let expected: u64 = (0..=depth)
                    .map(|d| u64::from((d & 0xff) as u8) + u64::from(((d >> 8) & 0xff) as u8) + 1)
                    .sum();
                assert_eq!(got, expected);
                assert_eq!(non_send.get(), depth + 1);
                assert_eq!(TLS_TAG.with(Cell::get), 100 + (depth as u64) + 1);
                assert_eq!(thread::current().id(), tid);
                assert!(
                    after >= before + 2,
                    "expected multiple nested stack continuations for 2,000 × 4 KiB frames (before={before}, after={after})"
                );
            })
            .expect("spawn stack test thread");
        handle.join().expect("deep recursion thread panicked");
    }

    #[test]
    fn panic_inside_grown_segment_unwinds_cleanly_and_recovers() {
        let handle = thread::Builder::new()
            .name("rune-taffy-stack-panic".into())
            .stack_size(512 * 1024)
            .spawn(|| {
                let tid = thread::current().id();
                let visited = Rc::new(Cell::new(0usize));
                TLS_TAG.with(|tag| tag.set(7));
                let before = stack_grow_count();

                let caught = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    maybe_grow(|| deep_panic_probe(600, before, &visited))
                }));

                let err = caught.expect_err("expected panic to propagate out of grown segment");
                let msg = err
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| err.downcast_ref::<String>().map(String::as_str));
                assert_eq!(msg, Some("boom from grown stack segment"));
                assert_eq!(visited.get(), 601);
                assert_eq!(TLS_TAG.with(Cell::get), 7 + 601);
                assert_eq!(thread::current().id(), tid);

                // Verify the thread's TLS bounds, segment pool, and fiber state were cleanly
                // restored by running another multi-segment recursion immediately after recovery.
                let non_send = Rc::new(Cell::new(0usize));
                TLS_TAG.with(|tag| tag.set(0));
                let follow_up = maybe_grow(|| deep_sum(600, tid, &non_send));
                let expected: u64 = (0..=600usize)
                    .map(|d| u64::from((d & 0xff) as u8) + u64::from(((d >> 8) & 0xff) as u8) + 1)
                    .sum();
                assert_eq!(follow_up, expected);
                assert_eq!(non_send.get(), 601);
                assert_eq!(TLS_TAG.with(Cell::get), 601);
            })
            .expect("spawn panic test thread");
        handle.join().expect("panic recovery thread panicked");
    }

    #[test]
    fn sequential_grows_reuse_pool_and_preserve_fp_state() {
        let handle = thread::Builder::new()
            .name("rune-taffy-stack-reuse".into())
            .stack_size(512 * 1024)
            .spawn(|| {
                let tid = thread::current().id();
                let non_send = Rc::new(Cell::new(0usize));
                let mut acc_f64 = black_box(1.25f64);

                for round in 0..6usize {
                    non_send.set(0);
                    TLS_TAG.with(|tag| tag.set(round as u64));
                    let pre = black_box(acc_f64 * 1.5 + 0.125);
                    let sum = maybe_grow(|| deep_sum(400, tid, &non_send));
                    let expected: u64 = (0..=400usize)
                        .map(|d| {
                            u64::from((d & 0xff) as u8) + u64::from(((d >> 8) & 0xff) as u8) + 1
                        })
                        .sum();
                    assert_eq!(sum, expected);
                    assert_eq!(non_send.get(), 401);
                    assert_eq!(TLS_TAG.with(Cell::get), (round as u64) + 401);
                    assert_eq!(pre, black_box(acc_f64 * 1.5 + 0.125));
                    acc_f64 = pre;
                }
            })
            .expect("spawn reuse test thread");
        handle.join().expect("sequential reuse thread panicked");
    }
}
