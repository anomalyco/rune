//! Consolidated cross-platform, Linux/Wayland, and Windows `harness = false` GUI test dispatcher.
//!
//! Each suite runs in its own isolated child process via `RUNE_HARNESS_SUITE=<name>` when
//! `RUNE_GUI_TESTS` is set, keeping event loops, GPU devices, and OS handles isolated across
//! suites. Select a single suite with a positional filter (e.g.
//! `RUNE_GUI_TESTS=1 cargo test -p rune --test gui_harness -- secondary_window`) or
//! `RUNE_HARNESS_SUITE`.

#[path = "../harness_support/mod.rs"]
mod harness_support;

#[cfg(target_os = "windows")]
mod accessibility_windows;
#[cfg(not(target_os = "macos"))]
mod overlay_gpu_lifecycle;
mod overlay_soak;
mod secondary_window;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland_display_queue;
#[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
mod wayland_window_geometry;

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
pub(crate) fn windows_private_mb() -> f64 {
    #[repr(C)]
    #[derive(Default)]
    struct Counters {
        cb: u32,
        faults: u32,
        peak_ws: usize,
        ws: usize,
        qpp: usize,
        qp: usize,
        qnpp: usize,
        qnp: usize,
        pagefile: usize,
        peak_pagefile: usize,
        private: usize,
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentProcess() -> isize;
        fn K32GetProcessMemoryInfo(process: isize, counters: *mut Counters, cb: u32) -> i32;
    }
    let mut c = Counters { cb: std::mem::size_of::<Counters>() as u32, ..Default::default() };
    // SAFETY: fills `c`, whose `cb` names PROCESS_MEMORY_COUNTERS_EX.
    unsafe { K32GetProcessMemoryInfo(GetCurrentProcess(), &mut c, c.cb) };
    c.private as f64 / 1e6
}

fn main() {
    use harness_support::Suite;

    const SUITES: &[Suite] = &[
        Suite {
            name: "secondary_window",
            gui_only: true,
            skip_message: "secondary_window: skipped (set RUNE_GUI_TESTS=1 in a GUI session)",
            run: secondary_window::main,
        },
        Suite {
            name: "overlay_soak",
            gui_only: true,
            skip_message: "overlay_soak: skipped (set RUNE_GUI_TESTS=1 in a desktop session)",
            run: overlay_soak::main,
        },
        #[cfg(not(target_os = "macos"))]
        Suite {
            name: "overlay_gpu_lifecycle",
            gui_only: true,
            skip_message: "overlay_gpu_lifecycle: skipped (set RUNE_GUI_TESTS=1 in a desktop session)",
            run: overlay_gpu_lifecycle::main,
        },
        #[cfg(target_os = "windows")]
        Suite {
            name: "accessibility_windows",
            gui_only: true,
            skip_message: "accessibility_windows: skipped (set RUNE_GUI_TESTS=1 in a desktop session)",
            run: accessibility_windows::main,
        },
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        Suite {
            name: "wayland_display_queue",
            gui_only: true,
            skip_message: "wayland_display_queue: skipped (set RUNE_GUI_TESTS=1 with WAYLAND_DISPLAY)",
            run: wayland_display_queue::main,
        },
        #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
        Suite {
            name: "wayland_window_geometry",
            gui_only: true,
            skip_message: "wayland_window_geometry: skipped (set RUNE_GUI_TESTS=1 with WAYLAND_DISPLAY and SWAYSOCK)",
            run: wayland_window_geometry::main,
        },
    ];

    harness_support::dispatch("gui_harness", SUITES);
}
