//! JSON wire codecs and NDJSON command dispatch shared by web (`wasm-bindgen`) and desktop
//! stdio/IPC bridges.

mod props;
#[cfg(test)]
#[path = "json_tests.rs"]
mod tests;
mod types;

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer};

use crate::host::EmbedHandle;
use crate::types::{EmbedEvent, HostCommand, Patch, PatchError, TreeSpec};

/// Field-name key that borrows zero-copy from `&str` / `&[u8]` inputs and falls back to owned
/// `String` when deserializing from `serde_json::Value`, readers, or escaped JSON keys.
pub(super) struct FieldKey<'de>(pub(super) Cow<'de, str>);

impl<'de> Deserialize<'de> for FieldKey<'de> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct KeyVisitor;

        impl<'de> Visitor<'de> for KeyVisitor {
            type Value = Cow<'de, str>;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("field identifier")
            }

            fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v.to_owned()))
            }

            fn visit_borrowed_str<E: de::Error>(self, v: &'de str) -> Result<Self::Value, E> {
                Ok(Cow::Borrowed(v))
            }

            fn visit_string<E: de::Error>(self, v: String) -> Result<Self::Value, E> {
                Ok(Cow::Owned(v))
            }
        }

        deserializer.deserialize_identifier(KeyVisitor).map(Self)
    }
}

/// Optional JSON mount options accepted by `JsEmbedHost::mount`.
#[cfg(any(
    test,
    all(target_arch = "wasm32", target_os = "unknown", feature = "wasm")
))]
#[derive(Debug, Default, PartialEq)]
pub(crate) struct MountOptionsJson {
    pub(crate) width: Option<f32>,
    pub(crate) height: Option<f32>,
    pub(crate) transparent: bool,
    pub(crate) fit_content_height: bool,
}

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_os = "unknown", feature = "wasm")
))]
impl<'de> Deserialize<'de> for MountOptionsJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct OptsVisitor;

        impl<'de> Visitor<'de> for OptsVisitor {
            type Value = MountOptionsJson;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("struct MountOptionsJson")
            }

            fn visit_seq<A: de::SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> Result<MountOptionsJson, A::Error> {
                Ok(MountOptionsJson {
                    width: seq.next_element()?.unwrap_or_default(),
                    height: seq.next_element()?.unwrap_or_default(),
                    transparent: seq.next_element()?.unwrap_or_default(),
                    fit_content_height: seq.next_element()?.unwrap_or_default(),
                })
            }

            fn visit_map<A: de::MapAccess<'de>>(
                self,
                mut map: A,
            ) -> Result<MountOptionsJson, A::Error> {
                let mut width = None;
                let mut height = None;
                let mut transparent = None;
                let mut fit_content_height = None;
                while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                    match key.0.as_ref() {
                        "width" => {
                            if width.is_some() {
                                return Err(de::Error::duplicate_field("width"));
                            }
                            width = Some(map.next_value()?);
                        }
                        "height" => {
                            if height.is_some() {
                                return Err(de::Error::duplicate_field("height"));
                            }
                            height = Some(map.next_value()?);
                        }
                        "transparent" => {
                            if transparent.is_some() {
                                return Err(de::Error::duplicate_field("transparent"));
                            }
                            transparent = Some(map.next_value()?);
                        }
                        "fit_content_height" => {
                            if fit_content_height.is_some() {
                                return Err(de::Error::duplicate_field("fit_content_height"));
                            }
                            fit_content_height = Some(map.next_value()?);
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(MountOptionsJson {
                    width: width.unwrap_or_default(),
                    height: height.unwrap_or_default(),
                    transparent: transparent.unwrap_or_default(),
                    fit_content_height: fit_content_height.unwrap_or_default(),
                })
            }
        }

        const FIELDS: &[&str] = &["width", "height", "transparent", "fit_content_height"];
        deserializer.deserialize_struct("MountOptionsJson", FIELDS, OptsVisitor)
    }
}

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_os = "unknown", feature = "wasm")
))]
pub(crate) fn parse_mount_options(input: &str) -> Result<MountOptionsJson, serde_json::Error> {
    serde_json::from_str(input)
}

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