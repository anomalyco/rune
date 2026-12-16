//! Instruction-count benchmark harness for `rune-ref`.
//!
//! Runs without an external harness so `scripts/check-reference-instructions.sh`
//! can drive `valgrind --tool=callgrind` directly across all scenes while the
//! binary still compiles and runs on Linux, macOS, and Windows.

#![forbid(unsafe_code)]

use std::hint::black_box;
use std::process::ExitCode;

type SceneState = (rune_ref::Scene, rune_ref::Frame);

struct Bench {
    name: &'static str,
    run: fn(),
}

const BENCHES: &[Bench] = &[Bench {
    name: "steady_frame",
    run: run_steady_frame,
}];

fn setup_steady_frame() -> SceneState {
    let scene = rune_ref::generate::seeded(24, 5);
    let mut frame = rune_ref::Frame::new(scene.width, scene.height, false);
    frame.render(&scene);
    (scene, frame)
}

/// Kept `#[inline(never)]` so Callgrind can toggle collection around the
/// warmed render call alone, excluding scene setup and drop.
#[inline(never)]
fn bench_steady_frame((scene, mut frame): SceneState) -> SceneState {
    frame.render(black_box(&scene));
    black_box((scene, frame))
}

fn run_steady_frame() {
    let state = setup_steady_frame();
    let done = bench_steady_frame(black_box(state));
    drop(black_box(done));
}

fn print_usage() {
    eprintln!("usage: instructions [--list] [--exact] [filter]");
}

fn main() -> ExitCode {
    let mut list = false;
    let mut exact = false;
    let mut filter: Option<String> = None;

    for arg in std::env::args().skip(1) {
        match arg.as_str() {
            // Cargo passes `--bench` to `harness = false` benchmark binaries.
            "--bench" => {}
            "--list" => list = true,
            "--exact" => exact = true,
            "-h" | "--help" => {
                print_usage();
                return ExitCode::SUCCESS;
            }
            other if other.starts_with('-') => {
                eprintln!("unknown option: {other}");
                print_usage();
                return ExitCode::from(2);
            }
            other => {
                if filter.is_some() {
                    eprintln!("unexpected extra argument: {other}");
                    print_usage();
                    return ExitCode::from(2);
                }
                filter = Some(other.to_owned());
            }
        }
    }

    let matches = |name: &str| match filter.as_deref() {
        None => true,
        Some(f) if exact => name == f,
        Some(f) => name.contains(f),
    };

    if list {
        for bench in BENCHES {
            if matches(bench.name) {
                println!("{}", bench.name);
            }
        }
        return ExitCode::SUCCESS;
    }

    let mut ran = false;
    for bench in BENCHES {
        if matches(bench.name) {
            (bench.run)();
            ran = true;
        }
    }

    if !ran {
        if let Some(f) = filter.as_deref() {
            eprintln!("no benchmark matched filter: {f}");
        }
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
