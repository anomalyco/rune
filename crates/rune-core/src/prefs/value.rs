//! Typed JSON value conversions and sorted-map encoding helpers for [`Prefs`](super::Prefs).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;

use rune_json::{JsonError, JsonErrorKind, JsonSink, JsonWriter, Value};

use super::PrefsError;

/// A value that can be encoded and stored in [`Prefs`](super::Prefs).
///
/// Implemented for booleans, integers, finite floats, `char`, `()`, strings (`str`, `String`,
/// `Cow<'_, str>`), `Option<T>`, slices/arrays/`Vec<T>`, string-keyed `BTreeMap` and `HashMap`,
/// [`rune_json::Value`], tuples up to arity 6, and references/`Box<T>` to any encodable type.
pub trait ToPrefsValue {
    /// Encodes `self` as a JSON [`Value`], returning an error message when it cannot be
    /// represented in RFC 8259 JSON (such as a non-finite float).
    fn to_prefs_value(&self) -> Result<Value, String>;
}

/// An owned value that can be decoded from [`Prefs`](super::Prefs).
pub trait FromPrefsValue: Sized {
    /// Decodes `value` into `Self`, returning `None` when the stored value has a different shape
    /// or falls outside the representable range of `Self`.
    fn from_prefs_value(value: &Value) -> Option<Self>;
}

/// A value that can both be written to and read back from [`Prefs`](super::Prefs).
pub trait PrefsValue: ToPrefsValue + FromPrefsValue {}

impl<T: ToPrefsValue + FromPrefsValue> PrefsValue for T {}

fn non_finite_err() -> String {
    JsonErrorKind::NonFiniteFloat.to_string()
}

fn ensure_finite(root: &Value) -> Result<(), String> {
    let mut stack = Vec::new();
    let mut current = root;
    loop {
        match current {
            Value::Float(v) if !v.is_finite() => return Err(non_finite_err()),
            Value::Array(items) => stack.extend(items.iter()),
            Value::Object(entries) => stack.extend(entries.iter().map(|(_, v)| v)),
            _ => {}
        }
        let Some(next) = stack.pop() else {
            return Ok(());
        };
        current = next;
    }
}

impl ToPrefsValue for () {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::Null)
    }
}

impl FromPrefsValue for () {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        value.is_null().then_some(())
    }
}

impl ToPrefsValue for bool {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::Bool(*self))
    }
}

impl FromPrefsValue for bool {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        value.as_bool()
    }
}

macro_rules! impl_prefs_signed {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ToPrefsValue for $ty {
                fn to_prefs_value(&self) -> Result<Value, String> {
                    Ok(Value::Int(i64::from(*self)))
                }
            }

            impl FromPrefsValue for $ty {
                fn from_prefs_value(value: &Value) -> Option<Self> {
                    Self::try_from(value.as_i64()?).ok()
                }
            }
        )+
    };
}

macro_rules! impl_prefs_unsigned_small {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl ToPrefsValue for $ty {
                fn to_prefs_value(&self) -> Result<Value, String> {
                    // Emit `Value::Int` to match `rune_json::parse_owned` so `reload()` equality
                    // sees no spurious change after writing a small unsigned integer.
                    Ok(Value::Int(i64::from(*self)))
                }
            }

            impl FromPrefsValue for $ty {
                fn from_prefs_value(value: &Value) -> Option<Self> {
                    Self::try_from(value.as_u64()?).ok()
                }
            }
        )+
    };
}

impl_prefs_signed!(i8, i16, i32, i64);
impl_prefs_unsigned_small!(u8, u16, u32);

impl ToPrefsValue for isize {
    fn to_prefs_value(&self) -> Result<Value, String> {
        i64::try_from(*self)
            .map(Value::Int)
            .map_err(|e| e.to_string())
    }
}

impl FromPrefsValue for isize {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        Self::try_from(value.as_i64()?).ok()
    }
}

impl ToPrefsValue for u64 {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::from(*self))
    }
}

impl FromPrefsValue for u64 {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        value.as_u64()
    }
}

impl ToPrefsValue for usize {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::from(*self))
    }
}

impl FromPrefsValue for usize {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        Self::try_from(value.as_u64()?).ok()
    }
}

impl ToPrefsValue for f32 {
    fn to_prefs_value(&self) -> Result<Value, String> {
        let v = f64::from(*self);
        if v.is_finite() {
            Ok(Value::Float(v))
        } else {
            Err(non_finite_err())
        }
    }
}

impl FromPrefsValue for f32 {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let v = value.as_f64()? as f32;
        v.is_finite().then_some(v)
    }
}

impl ToPrefsValue for f64 {
    fn to_prefs_value(&self) -> Result<Value, String> {
        if self.is_finite() {
            Ok(Value::Float(*self))
        } else {
            Err(non_finite_err())
        }
    }
}

impl FromPrefsValue for f64 {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let v = value.as_f64()?;
        v.is_finite().then_some(v)
    }
}

impl ToPrefsValue for char {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::String(self.to_string()))
    }
}

impl FromPrefsValue for char {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let mut chars = value.as_str()?.chars();
        let ch = chars.next()?;
        chars.next().is_none().then_some(ch)
    }
}

impl ToPrefsValue for str {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::String(self.to_owned()))
    }
}

impl ToPrefsValue for String {
    fn to_prefs_value(&self) -> Result<Value, String> {
        Ok(Value::String(self.clone()))
    }
}

impl FromPrefsValue for String {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        value.as_str().map(str::to_owned)
    }
}

impl<T: ToPrefsValue + ?Sized> ToPrefsValue for &T {
    fn to_prefs_value(&self) -> Result<Value, String> {
        (**self).to_prefs_value()
    }
}

impl<T: ToPrefsValue + ?Sized> ToPrefsValue for &mut T {
    fn to_prefs_value(&self) -> Result<Value, String> {
        (**self).to_prefs_value()
    }
}

impl<T: ToPrefsValue + ?Sized> ToPrefsValue for Box<T> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        (**self).to_prefs_value()
    }
}

impl<T: FromPrefsValue> FromPrefsValue for Box<T> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        T::from_prefs_value(value).map(Box::new)
    }
}

impl<T: ToPrefsValue + ToOwned + ?Sized> ToPrefsValue for Cow<'_, T> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        (**self).to_prefs_value()
    }
}

impl<T: ToPrefsValue> ToPrefsValue for Option<T> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        match self {
            Some(v) => v.to_prefs_value(),
            None => Ok(Value::Null),
        }
    }
}

impl<T: FromPrefsValue> FromPrefsValue for Option<T> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        if value.is_null() {
            Some(None)
        } else {
            T::from_prefs_value(value).map(Some)
        }
    }
}

impl<T: ToPrefsValue> ToPrefsValue for [T] {
    fn to_prefs_value(&self) -> Result<Value, String> {
        self.iter()
            .map(ToPrefsValue::to_prefs_value)
            .collect::<Result<Vec<_>, _>>()
            .map(Value::Array)
    }
}

impl<T: ToPrefsValue, const N: usize> ToPrefsValue for [T; N] {
    fn to_prefs_value(&self) -> Result<Value, String> {
        self.as_slice().to_prefs_value()
    }
}

impl<T: FromPrefsValue, const N: usize> FromPrefsValue for [T; N] {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let items = value.as_array()?;
        if items.len() != N {
            return None;
        }
        let vec = items.iter().map(T::from_prefs_value).collect::<Option<Vec<T>>>()?;
        vec.try_into().ok()
    }
}

impl<T: ToPrefsValue> ToPrefsValue for Vec<T> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        self.as_slice().to_prefs_value()
    }
}

impl<T: FromPrefsValue> FromPrefsValue for Vec<T> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        value.as_array()?.iter().map(T::from_prefs_value).collect()
    }
}

impl<T: FromPrefsValue> FromPrefsValue for Box<[T]> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        Vec::<T>::from_prefs_value(value).map(Vec::into_boxed_slice)
    }
}

impl<K: AsRef<str>, V: ToPrefsValue> ToPrefsValue for BTreeMap<K, V> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        let mut entries = Vec::with_capacity(self.len());
        for (k, v) in self {
            entries.push((k.as_ref().to_owned(), v.to_prefs_value()?));
        }
        Ok(Value::Object(entries))
    }
}

fn dedup_object_entries(entries: &[(String, Value)]) -> BTreeMap<&str, &Value> {
    let mut last = BTreeMap::new();
    for (k, v) in entries {
        last.insert(k.as_str(), v);
    }
    last
}

impl<V: FromPrefsValue> FromPrefsValue for BTreeMap<String, V> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let entries = value.as_object()?;
        let mut out = BTreeMap::new();
        for (k, v) in dedup_object_entries(entries) {
            out.insert(k.to_owned(), V::from_prefs_value(v)?);
        }
        Some(out)
    }
}

impl<K: AsRef<str>, V: ToPrefsValue, S> ToPrefsValue for HashMap<K, V, S> {
    fn to_prefs_value(&self) -> Result<Value, String> {
        let mut entries = Vec::with_capacity(self.len());
        for (k, v) in self {
            entries.push((k.as_ref().to_owned(), v.to_prefs_value()?));
        }
        crate::sort::small_sort_unstable_by(&mut entries, |a, b| a.0 < b.0);
        Ok(Value::Object(entries))
    }
}

impl<V: FromPrefsValue, S: BuildHasher + Default> FromPrefsValue for HashMap<String, V, S> {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        let entries = value.as_object()?;
        let deduped = dedup_object_entries(entries);
        let mut out = HashMap::with_capacity_and_hasher(deduped.len(), S::default());
        for (k, v) in deduped {
            out.insert(k.to_owned(), V::from_prefs_value(v)?);
        }
        Some(out)
    }
}

impl ToPrefsValue for Value {
    fn to_prefs_value(&self) -> Result<Value, String> {
        ensure_finite(self)?;
        Ok(self.clone())
    }
}

impl FromPrefsValue for Value {
    fn from_prefs_value(value: &Value) -> Option<Self> {
        Some(value.clone())
    }
}

macro_rules! impl_prefs_tuple {
    ($len:literal, $($idx:tt : $ty:ident),+) => {
        impl<$($ty: ToPrefsValue),+> ToPrefsValue for ($($ty,)+) {
            fn to_prefs_value(&self) -> Result<Value, String> {
                Ok(Value::Array(vec![$(self.$idx.to_prefs_value()?),+]))
            }
        }

        impl<$($ty: FromPrefsValue),+> FromPrefsValue for ($($ty,)+) {
            fn from_prefs_value(value: &Value) -> Option<Self> {
                let items = value.as_array()?;
                if items.len() != $len {
                    return None;
                }
                Some(($($ty::from_prefs_value(&items[$idx])?,)+))
            }
        }
    };
}

impl_prefs_tuple!(1, 0: T0);
impl_prefs_tuple!(2, 0: T0, 1: T1);
impl_prefs_tuple!(3, 0: T0, 1: T1, 2: T2);
impl_prefs_tuple!(4, 0: T0, 1: T1, 2: T2, 3: T3);
impl_prefs_tuple!(5, 0: T0, 1: T1, 2: T2, 3: T3, 4: T4);
impl_prefs_tuple!(6, 0: T0, 1: T1, 2: T2, 3: T3, 4: T4, 5: T5);

/// Parses a JSON object string into a sorted map (last matching key wins). Returns `None` when
/// `text` is invalid JSON or its root is not an object.
pub(super) fn parse_map_str(text: &str) -> Option<BTreeMap<String, Value>> {
    let mut root = rune_json::parse_owned(text).ok()?;
    let entries = std::mem::take(root.as_object_mut()?);
    let mut map = BTreeMap::new();
    for (k, v) in entries {
        map.insert(k, v);
    }
    Some(map)
}

/// Parses UTF-8 JSON object bytes into a sorted map.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn parse_map_bytes(bytes: &[u8]) -> Option<BTreeMap<String, Value>> {
    let text = std::str::from_utf8(bytes).ok()?;
    parse_map_str(text)
}

/// Serializes `values` as a compact JSON object in sorted key order.
pub(super) fn write_map_compact(values: &BTreeMap<String, Value>) -> Result<String, PrefsError> {
    let mut out = String::new();
    write_map(JsonWriter::compact(&mut out), values)?;
    Ok(out)
}

/// Serializes `values` as a pretty-printed UTF-8 JSON object in sorted key order.
#[cfg(not(all(target_arch = "wasm32", target_os = "unknown")))]
pub(super) fn write_map_pretty(values: &BTreeMap<String, Value>) -> Result<Vec<u8>, PrefsError> {
    let mut out = Vec::new();
    write_map(JsonWriter::pretty(&mut out), values)?;
    Ok(out)
}

fn write_map<S: JsonSink>(
    mut writer: JsonWriter<'_, S>,
    values: &BTreeMap<String, Value>,
) -> Result<(), PrefsError> {
    let map_err = |e: JsonError| PrefsError::Serialize(e.to_string());
    writer.begin_object().map_err(map_err)?;
    for (k, v) in values {
        writer.key(k).map_err(map_err)?;
        writer.value(v).map_err(map_err)?;
    }
    writer.end_object().map_err(map_err)?;
    writer.finish().map_err(map_err)
}
