//! Internal zero-dependency JSON codec helpers backed by `rune-json`.

#![forbid(unsafe_code)]
#![allow(dead_code)]

mod codecs;
mod platform;

use std::collections::BTreeMap;
use std::path::PathBuf;

use rune_json::{JsonError, JsonSink, JsonWriter, Node, Value};

#[inline]
pub(crate) fn jerr(err: JsonError) -> String {
    err.to_string()
}

pub(crate) trait JsonEncode {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String>;
}

pub(crate) trait JsonDecode: Sized {
    fn decode(node: Node<'_>) -> Result<Self, String>;
}

/// Deduplicated JSON object view where duplicate keys resolve last-wins before
/// field-value validation (matching `JSON.parse`).
pub(crate) struct Obj<'a> {
    fields: BTreeMap<&'a str, Node<'a>>,
    label: &'static str,
}

impl<'a> Obj<'a> {
    pub(crate) fn from_node(node: Node<'a>, label: &'static str) -> Result<Self, String> {
        let iter = node
            .iter_object()
            .ok_or_else(|| format!("expected JSON object for {label}"))?;
        let mut fields = BTreeMap::new();
        for (k, v) in iter {
            fields.insert(k, v);
        }
        Ok(Self { fields, label })
    }

    pub(crate) fn req<T: JsonDecode>(&self, key: &str) -> Result<T, String> {
        let node = self
            .fields
            .get(key)
            .copied()
            .ok_or_else(|| format!("{}: missing field '{key}'", self.label))?;
        T::decode(node).map_err(|e| format!("{}.{key}: {e}", self.label))
    }

    pub(crate) fn req_str(&self, key: &str) -> Result<&'a str, String> {
        let node = self
            .fields
            .get(key)
            .copied()
            .ok_or_else(|| format!("{}: missing field '{key}'", self.label))?;
        node.as_str()
            .ok_or_else(|| format!("{}.{key}: expected string", self.label))
    }

    pub(crate) fn opt<T: JsonDecode>(&self, key: &str) -> Result<Option<T>, String> {
        let Some(&node) = self.fields.get(key) else {
            return Ok(None);
        };
        if node.is_null() {
            return Ok(None);
        }
        T::decode(node)
            .map(Some)
            .map_err(|e| format!("{}.{key}: {e}", self.label))
    }

    pub(crate) fn def<T: JsonDecode + Default>(&self, key: &str) -> Result<T, String> {
        match self.fields.get(key) {
            None => Ok(T::default()),
            Some(&node) => T::decode(node).map_err(|e| format!("{}.{key}: {e}", self.label)),
        }
    }

    pub(crate) fn def_with<T: JsonDecode>(
        &self,
        key: &str,
        default: fn() -> T,
    ) -> Result<T, String> {
        match self.fields.get(key) {
            None => Ok(default()),
            Some(&node) => T::decode(node).map_err(|e| format!("{}.{key}: {e}", self.label)),
        }
    }

    pub(crate) fn single_entry(&self) -> Result<(&'a str, Node<'a>), String> {
        if self.fields.len() != 1 {
            return Err(format!(
                "{}: expected single-entry object, got {} keys",
                self.label,
                self.fields.len()
            ));
        }
        let (&k, &v) = self.fields.iter().next().expect("checked len == 1");
        Ok((k, v))
    }
}

pub(crate) fn field<S: JsonSink + ?Sized, T: JsonEncode + ?Sized>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: &T,
) -> Result<(), String> {
    w.key(key).map_err(jerr)?;
    val.encode(w)
}

pub(crate) fn field_opt<S: JsonSink + ?Sized, T: JsonEncode>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: &Option<T>,
) -> Result<(), String> {
    if let Some(inner) = val {
        field(w, key, inner)?;
    }
    Ok(())
}

pub(crate) fn field_slice<S: JsonSink + ?Sized, T: JsonEncode>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: &[T],
) -> Result<(), String> {
    if !val.is_empty() {
        field(w, key, val)?;
    }
    Ok(())
}

pub(crate) fn field_map<S: JsonSink + ?Sized, V: JsonEncode>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: &BTreeMap<String, V>,
) -> Result<(), String> {
    if !val.is_empty() {
        field(w, key, val)?;
    }
    Ok(())
}

pub(crate) fn encode_tagged_newtype<S: JsonSink + ?Sized, T: JsonEncode + ?Sized>(
    w: &mut JsonWriter<'_, S>,
    tag: &str,
    val: &T,
) -> Result<(), String> {
    w.begin_object().map_err(jerr)?;
    field(w, tag, val)?;
    w.end_object().map_err(jerr)
}

pub(crate) fn to_string<T: JsonEncode + ?Sized>(val: &T) -> Result<String, String> {
    let mut out = String::new();
    let mut w = JsonWriter::compact(&mut out);
    val.encode(&mut w)?;
    w.finish().map_err(jerr)?;
    Ok(out)
}

pub(crate) fn to_vec<T: JsonEncode + ?Sized>(val: &T) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut w = JsonWriter::compact(&mut out);
    val.encode(&mut w)?;
    w.finish().map_err(jerr)?;
    Ok(out)
}

pub(crate) fn to_vec_pretty<T: JsonEncode + ?Sized>(val: &T) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut w = JsonWriter::pretty(&mut out);
    val.encode(&mut w)?;
    w.finish().map_err(jerr)?;
    Ok(out)
}

pub(crate) fn to_value<T: JsonEncode + ?Sized>(val: &T) -> Result<Value, String> {
    let json = to_string(val)?;
    rune_json::parse_owned(&json).map_err(jerr)
}

pub(crate) fn from_str<T: JsonDecode>(s: &str) -> Result<T, String> {
    let doc = rune_json::parse(s).map_err(jerr)?;
    T::decode(doc.root())
}

pub(crate) fn from_slice<T: JsonDecode>(bytes: &[u8]) -> Result<T, String> {
    let s = std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"))?;
    from_str(s)
}

pub(crate) fn from_value<T: JsonDecode>(val: &Value) -> Result<T, String> {
    let json = rune_json::to_string(val).map_err(jerr)?;
    from_str(&json)
}

impl JsonEncode for bool {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.bool(*self).map_err(jerr)
    }
}

impl JsonDecode for bool {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_bool().ok_or_else(|| "expected boolean".to_owned())
    }
}

impl JsonEncode for u8 {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.u64(u64::from(*self)).map_err(jerr)
    }
}

impl JsonDecode for u8 {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_u64()
            .and_then(|v| Self::try_from(v).ok())
            .ok_or_else(|| "expected u8 integer".to_owned())
    }
}

impl JsonEncode for u32 {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.u64(u64::from(*self)).map_err(jerr)
    }
}

impl JsonDecode for u32 {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_u64()
            .and_then(|v| Self::try_from(v).ok())
            .ok_or_else(|| "expected u32 integer".to_owned())
    }
}

impl JsonEncode for u64 {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.u64(*self).map_err(jerr)
    }
}

impl JsonDecode for u64 {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_u64()
            .ok_or_else(|| "expected u64 integer".to_owned())
    }
}

impl JsonEncode for i32 {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.i64(i64::from(*self)).map_err(jerr)
    }
}

impl JsonDecode for i32 {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_i64()
            .and_then(|v| Self::try_from(v).ok())
            .ok_or_else(|| "expected i32 integer".to_owned())
    }
}

impl JsonEncode for i64 {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.i64(*self).map_err(jerr)
    }
}

impl JsonDecode for i64 {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_i64()
            .ok_or_else(|| "expected i64 integer".to_owned())
    }
}

impl JsonEncode for str {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.str(self).map_err(jerr)
    }
}

impl JsonEncode for String {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.str(self).map_err(jerr)
    }
}

impl JsonDecode for String {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_str()
            .map(str::to_owned)
            .ok_or_else(|| "expected string".to_owned())
    }
}

impl JsonEncode for PathBuf {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        let s = self
            .to_str()
            .ok_or_else(|| "path is not valid UTF-8".to_owned())?;
        w.str(s).map_err(jerr)
    }
}

impl JsonDecode for PathBuf {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        node.as_str()
            .map(Self::from)
            .ok_or_else(|| "expected string path".to_owned())
    }
}

/// Deduplicates nested object keys to last-wins in place (with sorted keys)
/// so persisted [`Value`] trees never retain shadowed duplicate keys.
pub(crate) fn dedup_value_last_wins(root: &mut Value) {
    let mut stack = vec![root];
    while let Some(cur) = stack.pop() {
        match cur {
            Value::Array(items) => stack.extend(items.iter_mut()),
            Value::Object(entries) => {
                let mut deduped = BTreeMap::new();
                for (k, v) in entries.drain(..) {
                    deduped.insert(k, v);
                }
                entries.extend(deduped);
                stack.extend(entries.iter_mut().map(|(_, v)| v));
            }
            Value::Null
            | Value::Bool(_)
            | Value::Int(_)
            | Value::Uint(_)
            | Value::Float(_)
            | Value::String(_) => {}
        }
    }
}

impl JsonEncode for Value {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        let mut deduped = self.clone();
        dedup_value_last_wins(&mut deduped);
        w.value(&deduped).map_err(jerr)
    }
}

impl JsonDecode for Value {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let mut val = node.to_value();
        dedup_value_last_wins(&mut val);
        Ok(val)
    }
}

impl<T: JsonEncode> JsonEncode for Option<T> {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        match self {
            Some(v) => v.encode(w),
            None => w.null().map_err(jerr),
        }
    }
}

impl<T: JsonDecode> JsonDecode for Option<T> {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        if node.is_null() {
            Ok(None)
        } else {
            T::decode(node).map(Some)
        }
    }
}

impl<T: JsonEncode> JsonEncode for [T] {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.begin_array().map_err(jerr)?;
        for item in self {
            item.encode(w)?;
        }
        w.end_array().map_err(jerr)
    }
}

impl<T: JsonEncode> JsonEncode for Vec<T> {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        self.as_slice().encode(w)
    }
}

impl<T: JsonDecode> JsonDecode for Vec<T> {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let iter = node
            .iter_array()
            .ok_or_else(|| "expected JSON array".to_owned())?;
        iter.map(T::decode).collect::<Result<Self, String>>()
    }
}

impl JsonEncode for [u8; 32] {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        self.as_slice().encode(w)
    }
}

impl JsonDecode for [u8; 32] {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let iter = node
            .iter_array()
            .ok_or_else(|| "expected 32-byte JSON array".to_owned())?;
        let items = iter.map(u8::decode).collect::<Result<Vec<u8>, String>>()?;
        items
            .try_into()
            .map_err(|v: Vec<u8>| format!("expected 32-byte array, got {}", v.len()))
    }
}

impl<V: JsonEncode> JsonEncode for BTreeMap<String, V> {
    fn encode<S: JsonSink + ?Sized>(&self, w: &mut JsonWriter<'_, S>) -> Result<(), String> {
        w.begin_object().map_err(jerr)?;
        for (k, v) in self {
            field(w, k, v)?;
        }
        w.end_object().map_err(jerr)
    }
}

impl<V: JsonDecode> JsonDecode for BTreeMap<String, V> {
    fn decode(node: Node<'_>) -> Result<Self, String> {
        let iter = node
            .iter_object()
            .ok_or_else(|| "expected JSON object".to_owned())?;
        let mut raw: BTreeMap<&str, Node<'_>> = BTreeMap::new();
        for (k, v) in iter {
            raw.insert(k, v);
        }
        let mut out = Self::new();
        for (k, v) in raw {
            let decoded = V::decode(v).map_err(|e| format!("key '{k}': {e}"))?;
            out.insert(k.to_owned(), decoded);
        }
        Ok(out)
    }
}

/// Optional unified telemetry fields included in `apply-timing.json` (serialized as `null`
/// when absent so cross-platform consumers see one stable top-level schema).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct TimingExtra<'a> {
    pub(crate) click_epoch_us: Option<u64>,
    pub(crate) verify_quick_us: Option<u64>,
    pub(crate) full_hashes: Option<u32>,
    pub(crate) full_dll_hashes: Option<u32>,
    pub(crate) tx_mode: Option<&'a str>,
    pub(crate) helper_age_us: Option<u64>,
    pub(crate) exit_wait_us: Option<u64>,
    pub(crate) identify_staged_us: Option<u64>,
    pub(crate) identify_prior_us: Option<u64>,
    pub(crate) place_us: Option<u64>,
    pub(crate) spawn_us: Option<u64>,
    pub(crate) ready_wait_us: Option<u64>,
    pub(crate) ready_source: Option<&'a str>,
    pub(crate) apply_done_epoch_us: Option<u64>,
    /// Optional Windows pre-wait/warm/lock breakdown fields (omitted when `None` so Linux and
    /// macOS output stay byte-for-byte unchanged).
    pub(crate) pre_wait_us: Option<u64>,
    pub(crate) warm_us: Option<u64>,
    pub(crate) lock_us: Option<u64>,
}

fn write_opt_u64<S: JsonSink + ?Sized>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: Option<u64>,
) -> Result<(), JsonError> {
    match val {
        Some(v) => w.field_u64(key, v),
        None => w.field_null(key),
    }
}

fn write_opt_str<S: JsonSink + ?Sized>(
    w: &mut JsonWriter<'_, S>,
    key: &str,
    val: Option<&str>,
) -> Result<(), JsonError> {
    match val {
        Some(s) => w.field_str(key, s),
        None => w.field_null(key),
    }
}

/// Serializes `--apply-update` supervisor milestone timing (`apply-timing.json`), sorting and
/// deduplicating mark keys last-wins to match `BTreeMap` output.
pub(crate) fn encode_timing_json_pretty(
    pid: u32,
    wait_pid: u32,
    version: &str,
    relaunch: bool,
    ok: bool,
    error: Option<&str>,
    swapped_via: Option<&str>,
    launched_via: Option<&str>,
    entered_realtime_us: u64,
    marks: &[(&str, u64, u64)],
) -> Result<Vec<u8>, JsonError> {
    encode_timing_json_pretty_inner(
        pid,
        wait_pid,
        version,
        relaunch,
        ok,
        error,
        swapped_via,
        launched_via,
        entered_realtime_us,
        marks,
        None,
    )
}

/// Like [`encode_timing_json_pretty`], appending the unified [`TimingExtra`] fields.
pub(crate) fn encode_timing_json_pretty_with(
    pid: u32,
    wait_pid: u32,
    version: &str,
    relaunch: bool,
    ok: bool,
    error: Option<&str>,
    swapped_via: Option<&str>,
    launched_via: Option<&str>,
    entered_realtime_us: u64,
    marks: &[(&str, u64, u64)],
    extra: &TimingExtra<'_>,
) -> Result<Vec<u8>, JsonError> {
    encode_timing_json_pretty_inner(
        pid,
        wait_pid,
        version,
        relaunch,
        ok,
        error,
        swapped_via,
        launched_via,
        entered_realtime_us,
        marks,
        Some(extra),
    )
}

fn encode_timing_json_pretty_inner(
    pid: u32,
    wait_pid: u32,
    version: &str,
    relaunch: bool,
    ok: bool,
    error: Option<&str>,
    swapped_via: Option<&str>,
    launched_via: Option<&str>,
    entered_realtime_us: u64,
    marks: &[(&str, u64, u64)],
    extra: Option<&TimingExtra<'_>>,
) -> Result<Vec<u8>, JsonError> {
    let mut marks_wall: BTreeMap<&str, u64> = BTreeMap::new();
    let mut marks_delta: BTreeMap<&str, u64> = BTreeMap::new();
    for &(name, wall, delta) in marks {
        marks_wall.insert(name, wall);
        marks_delta.insert(name, delta);
    }
    let mut out = Vec::with_capacity(if extra.is_some() { 768 } else { 512 });
    let mut w = JsonWriter::pretty(&mut out);
    w.begin_object()?;
    w.field_u64("pid", u64::from(pid))?;
    w.field_u64("wait_pid", u64::from(wait_pid))?;
    w.field_str("version", version)?;
    w.field_bool("relaunch", relaunch)?;
    w.field_bool("ok", ok)?;
    write_opt_str(&mut w, "error", error)?;
    write_opt_str(&mut w, "swapped_via", swapped_via)?;
    write_opt_str(&mut w, "launched_via", launched_via)?;
    w.field_u64("entered_realtime_us", entered_realtime_us)?;
    if let Some(extra) = extra {
        write_opt_u64(&mut w, "click_epoch_us", extra.click_epoch_us)?;
        write_opt_u64(&mut w, "verify_quick_us", extra.verify_quick_us)?;
        write_opt_u64(&mut w, "full_hashes", extra.full_hashes.map(u64::from))?;
        write_opt_u64(
            &mut w,
            "full_dll_hashes",
            extra.full_dll_hashes.map(u64::from),
        )?;
        write_opt_str(&mut w, "tx_mode", extra.tx_mode)?;
        write_opt_u64(&mut w, "helper_age_us", extra.helper_age_us)?;
        write_opt_u64(&mut w, "exit_wait_us", extra.exit_wait_us)?;
        write_opt_u64(&mut w, "identify_staged_us", extra.identify_staged_us)?;
        write_opt_u64(&mut w, "identify_prior_us", extra.identify_prior_us)?;
        write_opt_u64(&mut w, "place_us", extra.place_us)?;
        write_opt_u64(&mut w, "spawn_us", extra.spawn_us)?;
        write_opt_u64(&mut w, "ready_wait_us", extra.ready_wait_us)?;
        write_opt_str(&mut w, "ready_source", extra.ready_source)?;
        write_opt_u64(&mut w, "apply_done_epoch_us", extra.apply_done_epoch_us)?;
        if let Some(v) = extra.pre_wait_us {
            w.field_u64("pre_wait_us", v)?;
        }
        if let Some(v) = extra.warm_us {
            w.field_u64("warm_us", v)?;
        }
        if let Some(v) = extra.lock_us {
            w.field_u64("lock_us", v)?;
        }
    }
    w.key("marks_realtime_us")?;
    w.begin_object()?;
    for (name, wall) in marks_wall {
        w.field_u64(name, wall)?;
    }
    w.end_object()?;
    w.key("marks_delta_us")?;
    w.begin_object()?;
    for (name, delta) in marks_delta {
        w.field_u64(name, delta)?;
    }
    w.end_object()?;
    w.end_object()?;
    w.finish()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn duplicate_keys_resolve_last_wins_before_validation() {
        let doc = rune_json::parse(r#"{"a":"bad","a":42,"b":1,"b":null}"#).unwrap();
        let obj = Obj::from_node(doc.root(), "Sample").unwrap();
        assert_eq!(obj.req::<u32>("a").unwrap(), 42);
        assert_eq!(obj.opt::<u32>("b").unwrap(), None);
        assert_eq!(obj.def::<u32>("missing").unwrap(), 0);
        assert!(obj.def::<u32>("b").is_err());

        let map: BTreeMap<String, u32> = from_str(r#"{"k":"not-a-number","k":7,"m":9}"#).unwrap();
        assert_eq!(map.get("k"), Some(&7));
        assert_eq!(map.get("m"), Some(&9));

        let doc = rune_json::parse(r#"{"Only":"bad","Only":3}"#).unwrap();
        let (tag, val) = Obj::from_node(doc.root(), "Enum")
            .unwrap()
            .single_entry()
            .unwrap();
        assert_eq!(tag, "Only");
        assert_eq!(u32::decode(val).unwrap(), 3);

        let doc = rune_json::parse(r#"{"A":1,"B":2}"#).unwrap();
        assert!(
            Obj::from_node(doc.root(), "Enum")
                .unwrap()
                .single_entry()
                .is_err()
        );

        let val: Value =
            from_str(r#"{"z":1,"a":{"x":"old","x":"new"},"arr":[{"k":1,"k":2}],"z":3}"#).unwrap();
        assert_eq!(
            to_string(&val).unwrap(),
            r#"{"a":{"x":"new"},"arr":[{"k":2}],"z":3}"#
        );
    }

    #[test]
    fn apply_timing_json_encodes_unified_schema_and_omitted_defaults() {
        let extra = TimingExtra {
            click_epoch_us: Some(1_700_000_000_123_456),
            verify_quick_us: Some(420),
            full_hashes: Some(0),
            full_dll_hashes: Some(0),
            tx_mode: Some("transacted"),
            helper_age_us: Some(1_500),
            exit_wait_us: Some(300),
            identify_staged_us: Some(50),
            identify_prior_us: Some(60),
            place_us: Some(900),
            spawn_us: Some(250),
            ready_wait_us: Some(12_000),
            ready_source: Some("presented"),
            apply_done_epoch_us: Some(1_700_000_000_140_000),
            pre_wait_us: Some(330),
            warm_us: Some(110),
            lock_us: Some(220),
        };
        let bytes = encode_timing_json_pretty_with(
            10,
            9,
            "2.0.0",
            true,
            true,
            None,
            Some("transacted"),
            Some("ready_receipt"),
            1_700_000_000_125_000,
            &[("helper.entered", 1_700_000_000_125_000, 0)],
            &extra,
        )
        .unwrap();
        let parsed = rune_json::parse_owned(std::str::from_utf8(&bytes).unwrap()).unwrap();
        assert_eq!(parsed["pid"].as_u64(), Some(10));
        assert_eq!(parsed["wait_pid"].as_u64(), Some(9));
        assert_eq!(parsed["version"].as_str(), Some("2.0.0"));
        assert_eq!(parsed["relaunch"].as_bool(), Some(true));
        assert_eq!(parsed["ok"].as_bool(), Some(true));
        assert!(parsed["error"].is_null());
        assert_eq!(parsed["swapped_via"].as_str(), Some("transacted"));
        assert_eq!(parsed["launched_via"].as_str(), Some("ready_receipt"));
        assert_eq!(
            parsed["click_epoch_us"].as_u64(),
            Some(1_700_000_000_123_456)
        );
        assert_eq!(parsed["verify_quick_us"].as_u64(), Some(420));
        assert_eq!(parsed["full_hashes"].as_u64(), Some(0));
        assert_eq!(parsed["full_dll_hashes"].as_u64(), Some(0));
        assert_eq!(parsed["tx_mode"].as_str(), Some("transacted"));
        assert_eq!(parsed["helper_age_us"].as_u64(), Some(1_500));
        assert_eq!(parsed["exit_wait_us"].as_u64(), Some(300));
        assert_eq!(parsed["identify_staged_us"].as_u64(), Some(50));
        assert_eq!(parsed["identify_prior_us"].as_u64(), Some(60));
        assert_eq!(parsed["place_us"].as_u64(), Some(900));
        assert_eq!(parsed["spawn_us"].as_u64(), Some(250));
        assert_eq!(parsed["ready_wait_us"].as_u64(), Some(12_000));
        assert_eq!(parsed["ready_source"].as_str(), Some("presented"));
        assert_eq!(
            parsed["apply_done_epoch_us"].as_u64(),
            Some(1_700_000_000_140_000)
        );
        assert_eq!(parsed["pre_wait_us"].as_u64(), Some(330));
        assert_eq!(parsed["warm_us"].as_u64(), Some(110));
        assert_eq!(parsed["lock_us"].as_u64(), Some(220));
        assert_eq!(parsed["marks_delta_us"]["helper.entered"].as_u64(), Some(0));

        const EXTRA_KEYS: &[&str] = &[
            "click_epoch_us",
            "verify_quick_us",
            "full_hashes",
            "full_dll_hashes",
            "tx_mode",
            "helper_age_us",
            "exit_wait_us",
            "identify_staged_us",
            "identify_prior_us",
            "place_us",
            "spawn_us",
            "ready_wait_us",
            "ready_source",
            "apply_done_epoch_us",
        ];

        // Legacy wrapper omits all 14 unified keys so Linux output stays byte-for-byte unchanged.
        let legacy_bytes = encode_timing_json_pretty(
            1,
            0,
            "1.0.0",
            false,
            false,
            Some("boom"),
            None,
            None,
            42,
            &[],
        )
        .unwrap();
        let legacy_doc = rune_json::parse(std::str::from_utf8(&legacy_bytes).unwrap()).unwrap();
        assert_eq!(
            legacy_doc.root().get("ok").and_then(Node::as_bool),
            Some(false)
        );
        assert_eq!(
            legacy_doc.root().get("error").and_then(Node::as_str),
            Some("boom")
        );
        for &key in EXTRA_KEYS {
            assert!(
                legacy_doc.root().get(key).is_none(),
                "encode_timing_json_pretty must omit '{key}'"
            );
        }

        // Extended wrapper with default TimingExtra emits all 14 unified keys as explicit nulls.
        let default_bytes = encode_timing_json_pretty_with(
            1,
            0,
            "1.0.0",
            false,
            false,
            Some("boom"),
            None,
            None,
            42,
            &[],
            &TimingExtra::default(),
        )
        .unwrap();
        let default_doc = rune_json::parse(std::str::from_utf8(&default_bytes).unwrap()).unwrap();
        for &key in EXTRA_KEYS {
            assert!(
                default_doc.root().get(key).is_some_and(Node::is_null),
                "encode_timing_json_pretty_with(default) must emit null '{key}'"
            );
        }
        // Windows-only optional breakdown keys are omitted when None so macOS/Linux stay identical.
        for key in ["pre_wait_us", "warm_us", "lock_us"] {
            assert!(
                legacy_doc.root().get(key).is_none(),
                "encode_timing_json_pretty must omit '{key}'"
            );
            assert!(
                default_doc.root().get(key).is_none(),
                "encode_timing_json_pretty_with(default) must omit '{key}'"
            );
        }

        // Legacy install.json without optional telemetry fields decodes with None defaults.
        let install_doc = rune_json::parse(
            r#"{"app":"demo","artifact":"win","channel":"dev","method":"direct","root":"C:\\demo"}"#,
        )
        .unwrap();
        let install_obj = Obj::from_node(install_doc.root(), "InstallReceiptDoc").unwrap();
        assert_eq!(install_obj.opt::<u64>("click_epoch_us").unwrap(), None);
        assert_eq!(install_obj.opt::<u64>("verify_quick_us").unwrap(), None);
    }
}
