//! Cross-platform background subprocess helpers.
//!
//! Spawning a console executable from a GUI app on Windows via bare [`std::process::Command::new`]
//! flashes an empty console window unless [`CREATE_NO_WINDOW`] is set in the process creation
//! flags. [`command`] pre-configures that flag on Windows and delegates directly to
//! [`Command::new`] on every other target.

use std::ffi::OsStr;
use std::process::Command;

/// Windows `CreateProcessW` creation flag (`0x0800_0000`) that runs a console application without
/// creating or flashing a console window when spawned from a GUI process.
///
/// Applied automatically by [`command`] on Windows. Exposed so callers that also set other
/// creation flags via `std::os::windows::process::CommandExt::creation_flags` (which replaces
/// previous flags rather than bitwise-ORing them) can preserve it, e.g.
/// `CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP`.
pub const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Constructs a [`Command`] for `program` that will not flash a console window when spawned from
/// a GUI app on Windows.
///
/// - On Windows, applies [`CREATE_NO_WINDOW`] via
///   `std::os::windows::process::CommandExt::creation_flags`.
/// - On all other targets (macOS, Linux, other Unix, iOS, Android, and WebAssembly), returns
///   `Command::new(program)` unchanged.
///
/// Calling `CommandExt::creation_flags` on the returned [`Command`] on Windows replaces the flags
/// rather than ORing with them; include [`CREATE_NO_WINDOW`] in the bitmask if you need additional
/// creation flags.
#[inline]
pub fn command(program: impl AsRef<OsStr>) -> Command {
    command_inner(program.as_ref())
}

fn command_inner(program: &OsStr) -> Command {
    let mut cmd = Command::new(program);
    apply_no_window(&mut cmd);
    cmd
}

#[cfg(windows)]
fn apply_no_window(cmd: &mut Command) {
    use std::os::windows::process::CommandExt;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn apply_no_window(_cmd: &mut Command) {}

#[cfg(test)]
#[path = "process_tests.rs"]
mod tests;
