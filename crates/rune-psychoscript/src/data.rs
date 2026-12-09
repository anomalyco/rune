//! [`Data`]: plain, `Send` owned values that cross VM boundaries: worker threads into scripts,
//! host signals ([`Script::fire`](crate::Script::fire)), and hot-reload state.

use std::collections::BTreeMap;

use crate::bridge::{HostCtx, Val};

/// A plain, owned value without functions or live VM references. `Send`, so worker threads can return one.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Data {
    #[default]
    Nil,
    Bool(bool),
    /// A whole number within IEEE 754 safe integer range.
    Integer(i64),
    Number(f64),
    String(String),
    /// Raw bytes (`Uint8Array` / `ArrayBuffer`).
    Bytes(Vec<u8>),
    /// A JS array (0-based).
    List(Vec<Data>),
    /// A JS plain object with string keys.
    Map(BTreeMap<String, Data>),
}

/// Deepest nesting [`Data`] converts before stopping at `Nil`.
const MAX_DEPTH: usize = 64;

/// Maximum values visited in one [`Data`] conversion so cyclic/DAG graphs stay bounded.
pub(crate) const MAX_VALUES: usize = 65_536;

impl Data {
    /// Creates a [`Data::Bytes`] payload.
    pub fn bytes(bytes: impl Into<Vec<u8>>) -> Self {
        Data::Bytes(bytes.into())
    }

    /// The value as a boolean, if it is one.
    pub fn as_bool(&self) -> Option<bool> {
        if let Data::Bool(b) = self {
            Some(*b)
        } else {
            None
        }
    }

    /// The value as a number, if it is one.
    pub fn as_f64(&self) -> Option<f64> {
        match self {
            Data::Number(n) => Some(*n),
            Data::Integer(i) => Some(*i as f64),
            _ => None,
        }
    }

    /// The value as an integer, if it is a whole number.
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Data::Integer(i) => Some(*i),
            _ => None,
        }
    }

    /// The value as a string, if it is one.
    pub fn as_str(&self) -> Option<&str> {
        if let Data::String(s) = self {
            Some(s)
        } else {
            None
        }
    }

    /// The value as raw bytes, if it is [`Data::Bytes`].
    pub fn as_bytes(&self) -> Option<&[u8]> {
        if let Data::Bytes(b) = self {
            Some(b)
        } else {
            None
        }
    }

    /// The field `key` of a map, or [`Data::Nil`].
    pub fn get(&self, key: &str) -> &Data {
        const NIL: Data = Data::Nil;
        match self {
            Data::Map(m) => m.get(key).unwrap_or(&NIL),
            _ => &NIL,
        }
    }

    /// Converts a live JS [`Val`] to owned [`Data`] within the default depth and visit budgets.
    pub fn from_val(ctx: &HostCtx<'_>, val: Val) -> Data {
        let mut budget = MAX_VALUES;
        Self::from_val_budget(ctx, val, &mut budget)
    }

    /// Converts a live JS [`Val`] to owned [`Data`], sharing `budget` across multiple conversions.
    pub fn from_val_budget(ctx: &HostCtx<'_>, val: Val, budget: &mut usize) -> Data {
        let mut cacheable = false;
        from_val_inner(ctx, val, 0, budget, 0, &mut cacheable)
    }

    /// Converts a live JS [`Val`] to owned [`Data`] like [`Data::from_val_budget`], while setting
    /// `cacheable = false` if any reachable value is non-frozen, a function, raw bytes, exotic
    /// (`SlotKind::Other`), truncated by depth/budget, or drops `budget` below `cache_floor`.
    pub(crate) fn from_val_checked(
        ctx: &HostCtx<'_>,
        val: Val,
        budget: &mut usize,
        cache_floor: usize,
        cacheable: &mut bool,
    ) -> Data {
        from_val_inner(ctx, val, 0, budget, cache_floor, cacheable)
    }

    /// Materializes this [`Data`] inside the live VM.
    pub fn to_val(&self, ctx: &mut HostCtx<'_>) -> Val {
        to_val_inner(self, ctx, 0)
    }

    /// Returns `Some(total_bytes)` if this value is or contains at least one [`Data::Bytes`]
    /// payload (summing byte lengths with saturation across nested lists and maps), or `None` if
    /// no binary payload is present.
    ///
    /// Scalars, strings, and empty containers return `None` immediately with zero heap allocation.
    pub(crate) fn binary_payload(&self) -> Option<usize> {
        match self {
            Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) | Data::String(_) => {
                None
            }
            Data::Bytes(b) => Some(b.len()),
            Data::List(items) if items.is_empty() => None,
            Data::Map(fields) if fields.is_empty() => None,
            Data::List(_) | Data::Map(_) => binary_payload_nested(self),
        }
    }

    /// Decodes into a host record via serde.
    #[cfg(feature = "serde")]
    pub fn decode<T: serde::de::DeserializeOwned>(&self) -> Result<T, serde_json::Error> {
        serde_json::from_value(self.to_json())
    }

    /// Converts to [`serde_json::Value`].
    #[cfg(feature = "serde")]
    pub fn to_json(&self) -> serde_json::Value {
        use serde_json::Value as J;
        match self {
            Data::Nil => J::Null,
            Data::Bool(b) => J::Bool(*b),
            Data::Integer(i) => J::from(*i),
            Data::Number(n) => serde_json::Number::from_f64(*n).map_or(J::Null, J::Number),
            Data::String(s) => J::String(s.clone()),
            Data::Bytes(b) => J::Array(b.iter().map(|&x| J::from(x)).collect()),
            Data::List(items) => J::Array(items.iter().map(Data::to_json).collect()),
            Data::Map(fields) => J::Object(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), v.to_json()))
                    .collect(),
            ),
        }
    }

    /// Converts a [`serde_json::Value`] into [`Data`].
    #[cfg(feature = "serde")]
    pub fn from_json(v: &serde_json::Value) -> Data {
        use serde_json::Value as J;
        match v {
            J::Null => Data::Nil,
            J::Bool(b) => Data::Bool(*b),
            J::Number(n) => n
                .as_i64()
                .map_or_else(|| Data::Number(n.as_f64().unwrap_or(0.0)), Data::Integer),
            J::String(s) => Data::String(s.clone()),
            J::Array(items) => Data::List(items.iter().map(Data::from_json).collect()),
            J::Object(fields) => Data::Map(
                fields
                    .iter()
                    .map(|(k, v)| (k.clone(), Data::from_json(v)))
                    .collect(),
            ),
        }
    }
}

/// Recursion depth before [`Data::binary_payload`] spills to an explicit heap stack.
const BINARY_SCAN_INLINE_DEPTH: usize = 16;

fn binary_payload_nested(root: &Data) -> Option<usize> {
    let mut found = false;
    let mut total = 0usize;
    let mut spill = Vec::new();
    scan_binary_inline(root, 0, &mut found, &mut total, &mut spill);
    while let Some(node) = spill.pop() {
        match node {
            Data::Bytes(b) => {
                found = true;
                total = total.saturating_add(b.len());
            }
            Data::List(items) => {
                for item in items {
                    if matches!(item, Data::Bytes(_) | Data::List(_) | Data::Map(_)) {
                        spill.push(item);
                    }
                }
            }
            Data::Map(fields) => {
                for value in fields.values() {
                    if matches!(value, Data::Bytes(_) | Data::List(_) | Data::Map(_)) {
                        spill.push(value);
                    }
                }
            }
            Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) | Data::String(_) => {}
        }
    }
    found.then_some(total)
}

fn scan_binary_inline<'a>(
    node: &'a Data,
    depth: usize,
    found: &mut bool,
    total: &mut usize,
    spill: &mut Vec<&'a Data>,
) {
    match node {
        Data::Bytes(b) => {
            *found = true;
            *total = total.saturating_add(b.len());
        }
        Data::List(items) => {
            if depth >= BINARY_SCAN_INLINE_DEPTH {
                spill.push(node);
                return;
            }
            for item in items {
                scan_binary_inline(item, depth + 1, found, total, spill);
            }
        }
        Data::Map(fields) => {
            if depth >= BINARY_SCAN_INLINE_DEPTH {
                spill.push(node);
                return;
            }
            for value in fields.values() {
                scan_binary_inline(value, depth + 1, found, total, spill);
            }
        }
        Data::Nil | Data::Bool(_) | Data::Integer(_) | Data::Number(_) | Data::String(_) => {}
    }
}

fn from_val_inner(
    ctx: &HostCtx<'_>,
    v: Val,
    depth: usize,
    budget: &mut usize,
    cache_floor: usize,
    cacheable: &mut bool,
) -> Data {
    if *budget == 0 {
        *cacheable = false;
        return Data::Nil;
    }
    *budget -= 1;
    if *budget < cache_floor {
        *cacheable = false;
    }
    match v {
        Val::Undefined | Val::Null => return Data::Nil,
        Val::Bool(b) => return Data::Bool(b),
        Val::Num(n) => return v.as_i64().map_or(Data::Number(n), Data::Integer),
        _ => {}
    }
    if let Some(s) = ctx.as_str(v) {
        return Data::String(s);
    }
    if let Some(bytes) = ctx.as_bytes(v) {
        *cacheable = false;
        return Data::Bytes(bytes);
    }
    if depth >= MAX_DEPTH {
        *cacheable = false;
        return Data::Nil;
    }
    if let Some(len) = ctx.array_len(v) {
        *cacheable = *cacheable && ctx.obj_is_frozen(v);
        let mut items = Vec::with_capacity(len.min(*budget).min(1024));
        for i in 0..len {
            if *budget == 0 {
                *cacheable = false;
                break;
            }
            let elem = ctx.array_get(v, i).unwrap_or(Val::UNDEFINED);
            items.push(from_val_inner(
                ctx,
                elem,
                depth + 1,
                budget,
                cache_floor,
                cacheable,
            ));
        }
        return Data::List(items);
    }
    if ctx.is_object(v) {
        *cacheable = *cacheable && ctx.is_plain_object(v) && ctx.obj_is_frozen(v);
        let mut fields = BTreeMap::new();
        ctx.obj_for_each(v, |k, val| {
            if *budget == 0 || ctx.is_fn(val) {
                *cacheable = false;
                return;
            }
            if val.is_undefined() {
                return;
            }
            let item = from_val_inner(ctx, val, depth + 1, budget, cache_floor, cacheable);
            fields.insert(k.to_owned(), item);
        });
        return Data::Map(fields);
    }
    // Functions inside arrays and `SlotKind::Other` (symbols, bigints, etc.) are not cached.
    *cacheable = false;
    Data::Nil
}

fn to_val_inner(data: &Data, ctx: &mut HostCtx<'_>, depth: usize) -> Val {
    match data {
        Data::Nil => Val::NULL,
        Data::Bool(b) => Val::bool(*b),
        Data::Integer(i) => Val::from(*i),
        Data::Number(n) => Val::num(*n),
        Data::String(s) => ctx.new_str(s),
        Data::Bytes(b) => ctx.new_bytes(b),
        Data::List(_) | Data::Map(_) if depth >= MAX_DEPTH => Val::NULL,
        Data::List(items) => {
            let vals: Vec<Val> = items
                .iter()
                .map(|item| to_val_inner(item, ctx, depth + 1))
                .collect();
            ctx.new_array_from(&vals)
        }
        Data::Map(fields) => {
            let obj = ctx.new_object(fields.len());
            for (k, v) in fields {
                let val = to_val_inner(v, ctx, depth + 1);
                ctx.obj_set_str(obj, k, val);
            }
            obj
        }
    }
}

impl From<bool> for Data {
    fn from(v: bool) -> Self {
        Data::Bool(v)
    }
}

impl From<f64> for Data {
    fn from(v: f64) -> Self {
        Data::Number(v)
    }
}

impl From<i64> for Data {
    fn from(v: i64) -> Self {
        Data::Integer(v)
    }
}

impl From<&str> for Data {
    fn from(v: &str) -> Self {
        Data::String(v.to_owned())
    }
}

impl From<String> for Data {
    fn from(v: String) -> Self {
        Data::String(v)
    }
}

impl<T: Into<Data>> From<Vec<T>> for Data {
    fn from(v: Vec<T>) -> Self {
        Data::List(v.into_iter().map(Into::into).collect())
    }
}

#[cfg(test)]
#[path = "data_tests.rs"]
mod tests;
