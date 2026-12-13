//! Pure cross-OS `--apply-update` handoff supervisor state machines.
//!
//! Every OS supervisor (`linux`, `macos`, `windows`) is parameterized over abstract linear
//! resource tokens `<Swap, Child, Pipe>` and performs zero I/O, zero sleeps, and zero implicit
//! resource drops inside `step`. All three machines compile and are exhaustively graph-walked on
//! every target platform.

#![forbid(unsafe_code)]

use std::time::Duration;

pub mod linux;
pub mod macos;
pub mod windows;

/// Maximum time a handoff supervisor waits for the exiting previous app process.
pub const EXIT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Maximum time waiting for `'M'` (`enter_main`) on a FUSE-mounted Linux AppImage.
pub const MAIN_TIMEOUT_FUSE: Duration = Duration::from_secs(8);
/// Maximum time waiting for `'M'` (`enter_main`) on an extract-and-run Linux AppImage.
pub const MAIN_TIMEOUT_EXTRACT: Duration = Duration::from_secs(15);
/// Maximum time waiting for Frame 1 (`'R'`) after the replacement starts presenting on Unix.
pub const FIRST_FRAME_TIMEOUT: Duration = Duration::from_secs(5);
/// Maximum time waiting for the replacement process to become ready on Windows (allowing for cold
/// Defender scanning and legacy `v1` window startup).
pub const WINDOWS_READY_TIMEOUT: Duration = Duration::from_secs(30);
/// Survival verification window for macOS `NSWorkspace` fallback launches.
pub const FALLBACK_SURVIVAL_WINDOW: Duration = Duration::from_millis(500);

/// Linear resources returned to the caller on an unexpected `(state, event)` transition so no
/// swap record, child handle, or pipe descriptor is ever dropped silently inside `step`.
#[derive(Debug, PartialEq, Eq)]
pub struct ReleasedResources<Swap, Child, Pipe> {
    pub swaps: Vec<Swap>,
    pub children: Vec<Child>,
    pub pipes: Vec<Pipe>,
}

impl<Swap, Child, Pipe> Default for ReleasedResources<Swap, Child, Pipe> {
    fn default() -> Self {
        Self {
            swaps: Vec::new(),
            children: Vec::new(),
            pipes: Vec::new(),
        }
    }
}

impl<Swap, Child, Pipe> ReleasedResources<Swap, Child, Pipe> {
    pub fn is_empty(&self) -> bool {
        self.swaps.is_empty() && self.children.is_empty() && self.pipes.is_empty()
    }
}
