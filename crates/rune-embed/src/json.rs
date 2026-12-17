//! JSON wire codecs and NDJSON command dispatch shared by web (`wasm-bindgen`) and desktop
//! stdio/IPC bridges, backed by `rune-json` with zero `serde` dependencies.

mod props;
#[cfg(test)]
#[path = "json_tests.rs"]
mod tests;
mod types;

use std::fmt;
use std::io::{Cursor, Write as _};

use rune_json::{JsonError, Node, ParseOptions, parse_with, write_escaped_str};

use crate::host::EmbedHandle;
use crate::types::{EmbedEvent, HostCommand, Patch, PatchError, TreeSpec};

/// Zero padding table covering leading/trailing zeros for `f32` fixed-point output in `-6..=12`
/// (at most 12 trailing zeros for `1e12`).
const FIXED_ZEROS: &str = "0000000000000000";

/// Maximum JSON container nesting depth accepted when decoding `rune-embed` wire payloads.
///
/// Each [`TreeSpec`] level adds two JSON containers (the node itself and its `children` array),
/// plus headroom for an enclosing [`HostCommand::ReplaceTree`] envelope and nested property
/// containers so [`crate::Limits::default`]'s `max_depth = 128` round-trips cleanly.
const MAX_JSON_CONTAINER_DEPTH: usize = 512;

/// Error returned while encoding or decoding `rune-embed` JSON wire payloads.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Error(String);

impl Error {
    #[cold]
    #[inline(never)]
    pub(super) fn msg(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    #[cold]
    #[inline(never)]
    pub(super) fn missing_field(field: &str) -> Self {
        Self(format!("missing field `{field}`"))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn duplicate_field(field: &str) -> Self {
        Self(format!("duplicate field `{field}`"))
    }

    #[cold]
    #[inline(never)]
    pub(super) fn unknown_variant(variant: &str, expected: &[&str]) -> Self {
        let mut msg = format!("unknown variant `{variant}`, expected one of ");
        for (i, name) in expected.iter().enumerate() {
            if i > 0 {
                msg.push_str(", ");
            }
            msg.push('`');
            msg.push_str(name);
            msg.push('`');
        }
        Self(msg)
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Error {}

impl From<JsonError> for Error {
    fn from(err: JsonError) -> Self {
        Self(err.to_string())
    }
}

/// Compact single-line RFC 8259 JSON writer over a [`String`], delegating string escaping to
/// [`rune_json::write_escaped_str`] while formatting `f32` using Rust's shortest round-trip
/// decimal digits in `serde_json` (`zmij`)'s `-6..=12` fixed-notation exponent range (since
/// `rune_json::JsonWriter::f64` widens to `f64` and uses `1e-4..1e20`). Round-trip parity holds
/// for all finite `f32`; rare midpoint ties (e.g. `2097152.25_f32`) can differ in the last digit
/// (`2097152.3` vs `zmij`'s `2097152.2`).
pub(crate) struct Writer<'a> {
    out: &'a mut String,
}

impl Writer<'_> {
    pub(super) fn null(&mut self) {
        self.out.push_str("null");
    }

    pub(super) fn bool(&mut self, value: bool) {
        self.out.push_str(if value { "true" } else { "false" });
    }

    pub(super) fn u64(&mut self, value: u64) {
        write_u64(self.out, value);
    }

    pub(super) fn f32(&mut self, value: f32) -> Result<(), Error> {
        if !value.is_finite() {
            return Err(Error::msg(
                "cannot serialize non-finite float (NaN or infinity)",
            ));
        }
        write_finite_f32(self.out, value);
        Ok(())
    }

    pub(super) fn str(&mut self, value: &str) {
        write_escaped_str(self.out, value);
    }

    pub(super) fn object(&mut self) -> ObjectWriter<'_> {
        self.out.push('{');
        ObjectWriter {
            out: self.out,
            first: true,
        }
    }

    pub(super) fn comma(&mut self) {
        self.out.push(',');
    }

    pub(super) fn end_array(&mut self) {
        self.out.push(']');
    }

    pub(super) fn end_object(&mut self) {
        self.out.push('}');
    }
}

/// Scoped writer for members of a single compact JSON object.
pub(super) struct ObjectWriter<'w> {
    out: &'w mut String,
    first: bool,
}

impl ObjectWriter<'_> {
    fn write_key(&mut self, key: &str) {
        if self.first {
            self.first = false;
        } else {
            self.out.push(',');
        }
        write_escaped_str(self.out, key);
        self.out.push(':');
    }

    pub(super) fn field<T: Encode + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), Error> {
        self.write_key(key);
        let mut writer = Writer { out: self.out };
        value.encode(&mut writer)
    }

    pub(super) fn field_str(&mut self, key: &str, value: &str) {
        self.write_key(key);
        write_escaped_str(self.out, value);
    }

    pub(super) fn begin_array_field(mut self, key: &str) {
        self.write_key(key);
        self.out.push('[');
    }

    pub(super) fn end(self) {
        self.out.push('}');
    }
}

fn write_u64(out: &mut String, mut value: u64) {
    if value == 0 {
        out.push('0');
        return;
    }
    let mut buf = [0u8; 20];
    let mut idx = buf.len();
    while value > 0 {
        idx -= 1;
        buf[idx] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    out.push_str(std::str::from_utf8(&buf[idx..]).expect("ASCII decimal digits"));
}

/// Formats a finite `f32` using Rust's shortest round-trip decimal digits and `serde_json`
/// (`zmij`)'s `f32` fixed-notation exponent range (`-6..=12`): `0.0` / `-0.0` for zeros, fixed
/// decimal with trailing `.0` on whole numbers when `-6 <= exp <= 12`, and `e+` / `e-` scientific
/// notation outside that range.
fn write_finite_f32(out: &mut String, value: f32) {
    if value == 0.0 {
        out.push_str(if value.is_sign_negative() { "-0.0" } else { "0.0" });
        return;
    }
    if value.is_sign_negative() {
        out.push('-');
    }
    let abs = value.abs();
    let mut raw = [0u8; 24];
    let mut cursor = Cursor::new(&mut raw[..]);
    write!(cursor, "{abs:e}").expect("finite positive f32 scientific notation fits in 24 bytes");
    let len = cursor.position() as usize;
    let sci = std::str::from_utf8(&raw[..len]).expect("ASCII float digits");
    let (mantissa, exp_str) = sci.split_once('e').expect("LowerExp always emits 'e'");
    let exp: i32 = exp_str.parse().expect("LowerExp emits a signed integer exponent");

    if !(-6..=12).contains(&exp) {
        if exp > 0 {
            out.push_str(mantissa);
            out.push_str("e+");
            out.push_str(exp_str);
        } else {
            out.push_str(sci);
        }
        return;
    }

    let (lead, frac) = mantissa.split_once('.').unwrap_or((mantissa, ""));
    let mut digits = [0u8; 16];
    let lead_bytes = lead.as_bytes();
    let frac_bytes = frac.as_bytes();
    let digit_len = lead_bytes.len() + frac_bytes.len();
    digits[..lead_bytes.len()].copy_from_slice(lead_bytes);
    digits[lead_bytes.len()..digit_len].copy_from_slice(frac_bytes);
    let digits_str = std::str::from_utf8(&digits[..digit_len]).expect("ASCII decimal digits");

    if exp < 0 {
        let zeros = (-exp - 1) as usize;
        out.push_str("0.");
        out.push_str(&FIXED_ZEROS[..zeros]);
        out.push_str(digits_str);
    } else {
        let int_digits = (exp + 1) as usize;
        if digit_len <= int_digits {
            out.push_str(digits_str);
            out.push_str(&FIXED_ZEROS[..int_digits - digit_len]);
            out.push_str(".0");
        } else {
            out.push_str(&digits_str[..int_digits]);
            out.push('.');
            out.push_str(&digits_str[int_digits..]);
        }
    }
}

pub(crate) trait Encode {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error>;
}

pub(crate) trait Decode: Sized {
    fn decode(node: Node<'_>) -> Result<Self, Error>;
}

pub(crate) fn to_string<T: Encode + ?Sized>(value: &T) -> Result<String, Error> {
    let mut out = String::new();
    let mut writer = Writer { out: &mut out };
    value.encode(&mut writer)?;
    Ok(out)
}

/// Parses `input` with duplicate-key rejection across every object, including repeated unknown
/// fields in standalone trees, props, patches, and mount options (stricter than prior `serde`
/// visitors, which ignored repeated unknown keys).
pub(crate) fn from_str<T: Decode>(input: &str) -> Result<T, Error> {
    let opts = ParseOptions::new()
        .max_depth(MAX_JSON_CONTAINER_DEPTH)
        .reject_duplicate_keys(true);
    let doc = parse_with(input, opts)?;
    T::decode(doc.root())
}

impl Encode for bool {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.bool(*self);
        Ok(())
    }
}

impl Encode for u32 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(u64::from(*self));
        Ok(())
    }
}

impl Encode for u64 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(*self);
        Ok(())
    }
}

impl Encode for usize {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(*self as u64);
        Ok(())
    }
}

impl Encode for f32 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.f32(*self)
    }
}

impl Encode for String {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.str(self);
        Ok(())
    }
}

impl<T: Encode> Encode for [T] {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.out.push('[');
        for (i, item) in self.iter().enumerate() {
            if i > 0 {
                w.out.push(',');
            }
            item.encode(w)?;
        }
        w.out.push(']');
        Ok(())
    }
}

impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        self.as_slice().encode(w)
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        self.as_slice().encode(w)
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Some(value) => value.encode(w),
            None => {
                w.null();
                Ok(())
            }
        }
    }
}

impl Decode for bool {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_bool()
            .ok_or_else(|| Error::msg("expected boolean"))
    }
}

impl Decode for u32 {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| Error::msg("expected u32 integer"))
    }
}

impl Decode for u64 {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_u64()
            .ok_or_else(|| Error::msg("expected u64 integer"))
    }
}

impl Decode for usize {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_u64()
            .and_then(|v| usize::try_from(v).ok())
            .ok_or_else(|| Error::msg("expected usize integer"))
    }
}

impl Decode for f32 {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        let value = node
            .as_f64()
            .ok_or_else(|| Error::msg("expected finite f32 number"))?;
        let narrowed = value as f32;
        if !narrowed.is_finite() {
            return Err(Error::msg("f32 value out of finite range"));
        }
        Ok(narrowed)
    }
}

impl Decode for String {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_str()
            .map(str::to_owned)
            .ok_or_else(|| Error::msg("expected string"))
    }
}

impl<T: Decode, const N: usize> Decode for [T; N] {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        let iter = node
            .iter_array()
            .ok_or_else(|| Error::msg(format!("expected array of length {N}")))?;
        if iter.len() != N {
            return Err(Error::msg(format!(
                "expected array of length {N}, got {}",
                iter.len()
            )));
        }
        let mut items = Vec::with_capacity(N);
        for item in iter {
            items.push(T::decode(item)?);
        }
        items
            .try_into()
            .map_err(|_| Error::msg(format!("expected array of length {N}")))
    }
}

impl<T: Decode> Decode for Vec<T> {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        let iter = node
            .iter_array()
            .ok_or_else(|| Error::msg("expected array"))?;
        let mut items = Vec::with_capacity(iter.len());
        for item in iter {
            items.push(T::decode(item)?);
        }
        Ok(items)
    }
}

impl<T: Decode> Decode for Option<T> {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        if node.is_null() {
            Ok(None)
        } else {
            T::decode(node).map(Some)
        }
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
impl Decode for MountOptionsJson {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        if let Some(mut seq) = node.iter_array() {
            let value = Self {
                width: match seq.next() {
                    Some(item) => Option::<f32>::decode(item)?,
                    None => None,
                },
                height: match seq.next() {
                    Some(item) => Option::<f32>::decode(item)?,
                    None => None,
                },
                transparent: match seq.next() {
                    Some(item) => bool::decode(item)?,
                    None => false,
                },
                fit_content_height: match seq.next() {
                    Some(item) => bool::decode(item)?,
                    None => false,
                },
            };
            if seq.next().is_some() {
                return Err(Error::msg("trailing elements in struct MountOptionsJson"));
            }
            return Ok(value);
        }
        let Some(map) = node.iter_object() else {
            return Err(Error::msg("expected struct MountOptionsJson"));
        };
        let mut width: Option<Option<f32>> = None;
        let mut height: Option<Option<f32>> = None;
        let mut transparent: Option<bool> = None;
        let mut fit_content_height: Option<bool> = None;
        for (key, value) in map {
            match key {
                "width" => {
                    if width.is_some() {
                        return Err(Error::duplicate_field("width"));
                    }
                    width = Some(Option::<f32>::decode(value)?);
                }
                "height" => {
                    if height.is_some() {
                        return Err(Error::duplicate_field("height"));
                    }
                    height = Some(Option::<f32>::decode(value)?);
                }
                "transparent" => {
                    if transparent.is_some() {
                        return Err(Error::duplicate_field("transparent"));
                    }
                    transparent = Some(bool::decode(value)?);
                }
                "fit_content_height" => {
                    if fit_content_height.is_some() {
                        return Err(Error::duplicate_field("fit_content_height"));
                    }
                    fit_content_height = Some(bool::decode(value)?);
                }
                _ => {}
            }
        }
        Ok(Self {
            width: width.unwrap_or_default(),
            height: height.unwrap_or_default(),
            transparent: transparent.unwrap_or_default(),
            fit_content_height: fit_content_height.unwrap_or_default(),
        })
    }
}

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_os = "unknown", feature = "wasm")
))]
pub(crate) fn parse_mount_options(input: &str) -> Result<MountOptionsJson, Error> {
    from_str(input)
}

#[cfg(any(
    test,
    all(target_arch = "wasm32", target_os = "unknown", feature = "wasm")
))]
pub(crate) fn parse_node_ids(input: &str) -> Result<Vec<crate::types::NodeId>, Error> {
    from_str(input)
}

/// Parses a full recursive [`TreeSpec`] from JSON.
pub fn parse_tree_json(input: &str) -> Result<TreeSpec, PatchError> {
    from_str(input).map_err(invalid_json)
}

/// Parses an incremental [`Patch`] (`{"ops":[...]}`) from JSON.
pub fn parse_patch_json(input: &str) -> Result<Patch, PatchError> {
    from_str(input).map_err(invalid_json)
}

/// Parses a single [`HostCommand`] envelope (`{"cmd":...}`) from JSON.
pub fn parse_command_json(input: &str) -> Result<HostCommand, PatchError> {
    from_str(input).map_err(invalid_json)
}

/// Serializes one [`EmbedEvent`] to compact single-line JSON (suitable for NDJSON stdio output).
pub fn encode_event_json(event: &EmbedEvent) -> Result<String, PatchError> {
    to_string(event).map_err(invalid_json)
}

/// Serializes a slice of [`EmbedEvent`]s to a JSON array string.
pub fn encode_events_json(events: &[EmbedEvent]) -> Result<String, PatchError> {
    to_string(events).map_err(invalid_json)
}

/// Wraps a JSON codec failure as [`PatchError::InvalidJson`], kept out of line so the five
/// codec entrypoints above stay thin on their success paths.
#[cold]
#[inline(never)]
fn invalid_json(e: Error) -> PatchError {
    PatchError::InvalidJson(e.0)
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
