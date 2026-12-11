//! JSON wire codecs and NDJSON command dispatch shared by web (`wasm-bindgen`) and desktop
//! stdio/IPC bridges.

use crate::host::EmbedHandle;
use crate::types::{EmbedEvent, HostCommand, Patch, PatchError, TreeSpec};

/// Parses a full recursive [`TreeSpec`] from JSON.
pub fn parse_tree_json(input: &str) -> Result<TreeSpec, PatchError> {
    serde_json::from_str(input).map_err(invalid_json)
}

/// Parses an incremental [`Patch`] (`{"ops":[...]}`) from JSON.
pub fn parse_patch_json(input: &str) -> Result<Patch, PatchError> {
    serde_json::from_str(input).map_err(invalid_json)
}

/// Parses a single [`HostCommand`] envelope (`{"cmd":...}`) from JSON.
pub fn parse_command_json(input: &str) -> Result<HostCommand, PatchError> {
    serde_json::from_str(input).map_err(invalid_json)
}

/// Serializes one [`EmbedEvent`] to compact single-line JSON (suitable for NDJSON stdio output).
pub fn encode_event_json(event: &EmbedEvent) -> Result<String, PatchError> {
    serde_json::to_string(event).map_err(invalid_json)
}

/// Serializes a slice of [`EmbedEvent`]s to a JSON array string.
pub fn encode_events_json(events: &[EmbedEvent]) -> Result<String, PatchError> {
    serde_json::to_string(events).map_err(invalid_json)
}

/// Wraps a `serde_json` failure as [`PatchError::InvalidJson`], kept out of line so the five
/// codec entrypoints above stay thin on their success paths.
#[cold]
#[inline(never)]
fn invalid_json(e: serde_json::Error) -> PatchError {
    PatchError::InvalidJson(e.to_string())
}

/// Parses and dispatches one newline-delimited JSON [`HostCommand`] line onto `handle`.
///
/// Blank / whitespace-only lines are ignored (`Ok(true)`). Returns `Ok(false)` when the line
/// requests [`HostCommand::Unmount`].
pub fn dispatch_ndjson_line(handle: &EmbedHandle, line: &str) -> Result<bool, PatchError> {
    let trimmed = line.trim();
    if trimmed.is_empty() {
        return Ok(true);
    }
    let cmd = parse_command_json(trimmed)?;
    Ok(handle.dispatch(cmd))
}
