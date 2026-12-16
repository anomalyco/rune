//! Owned dynamic D-Bus [`Value`] (`"v"`) representation and ergonomic conversions.

use std::collections::HashMap;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd};
#[cfg(unix)]
use std::sync::Arc;

use crate::error::{Error, Result};
use crate::names::{
    MAX_DEPTH, MAX_SIGNATURE_LEN, ObjectPath, Signature, is_basic_type,
    validate_single_complete_type,
};

pub(crate) fn validate_basic_dict_key(sig: &str) -> Result<()> {
    let bytes = sig.as_bytes();
    if bytes.len() != 1 || !is_basic_type(bytes[0]) {
        return Err(Error::Protocol(format!(
            "D-Bus dict entry key must be a basic type, got {sig:?}"
        )));
    }
    Ok(())
}

fn enter_depth(depth: usize) -> Result<usize> {
    if depth >= MAX_DEPTH {
        return Err(Error::Protocol("D-Bus value exceeds maximum nesting depth".into()));
    }
    Ok(depth + 1)
}

/// Owned `a{sv}` dictionary of string keys to dynamic [`Value`]s.
pub type VarDict = HashMap<String, Value>;

/// Shared Unix file descriptor wrapper for D-Bus `"h"` arguments and [`Value::Fd`].
#[cfg(unix)]
#[derive(Clone, Debug)]
pub struct Fd(pub Arc<OwnedFd>);

#[cfg(unix)]
impl Fd {
    pub fn new(fd: OwnedFd) -> Self {
        Self(Arc::new(fd))
    }

    pub fn as_fd(&self) -> BorrowedFd<'_> {
        self.0.as_fd()
    }
}

#[cfg(unix)]
impl PartialEq for Fd {
    fn eq(&self, other: &Self) -> bool {
        self.0.as_raw_fd() == other.0.as_raw_fd()
    }
}

#[cfg(unix)]
impl Eq for Fd {}

#[cfg(unix)]
impl From<OwnedFd> for Fd {
    fn from(fd: OwnedFd) -> Self {
        Self::new(fd)
    }
}

#[cfg(unix)]
impl From<std::fs::File> for Fd {
    fn from(file: std::fs::File) -> Self {
        Self::new(file.into())
    }
}

/// Owned dynamic D-Bus value carrying its own wire type information.
///
/// Encoding `Value` in a `"v"` (variant) slot writes its inner signature followed by the payload.
/// Nested `Value::Variant(Box<Value>)` preserves double-wrapped variants such as XDG Settings
/// portal `Read` responses (`v(v(u))`), while [`Value::unwrap_variants`] strips all wrappers.
#[derive(Clone, Debug)]
pub enum Value {
    U8(u8),
    Bool(bool),
    I16(i16),
    U16(u16),
    I32(i32),
    U32(u32),
    I64(i64),
    U64(u64),
    F64(f64),
    Str(String),
    ObjectPath(ObjectPath),
    Signature(Signature),
    Bytes(Vec<u8>),
    /// Typed array `(element_signature, elements)`.
    Array(Signature, Vec<Value>),
    /// Non-empty D-Bus struct `(...)`.
    Struct(Vec<Value>),
    /// Typed dict `(key_signature, value_signature, entries)` (`a{KV}`).
    Dict(Signature, Signature, Vec<(Value, Value)>),
    /// Explicit nested D-Bus variant `v`.
    Variant(Box<Value>),
    /// Unix file descriptor (`h`).
    #[cfg(unix)]
    Fd(Arc<OwnedFd>),
}

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::U8(a), Self::U8(b)) => a == b,
            (Self::Bool(a), Self::Bool(b)) => a == b,
            (Self::I16(a), Self::I16(b)) => a == b,
            (Self::U16(a), Self::U16(b)) => a == b,
            (Self::I32(a), Self::I32(b)) => a == b,
            (Self::U32(a), Self::U32(b)) => a == b,
            (Self::I64(a), Self::I64(b)) => a == b,
            (Self::U64(a), Self::U64(b)) => a == b,
            (Self::F64(a), Self::F64(b)) => a == b,
            (Self::Str(a), Self::Str(b)) => a == b,
            (Self::ObjectPath(a), Self::ObjectPath(b)) => a == b,
            (Self::Signature(a), Self::Signature(b)) => a == b,
            (Self::Bytes(a), Self::Bytes(b)) => a == b,
            (Self::Array(sa, a), Self::Array(sb, b)) => sa == sb && a == b,
            (Self::Struct(a), Self::Struct(b)) => a == b,
            (Self::Dict(ka, va, a), Self::Dict(kb, vb, b)) => ka == kb && va == vb && a == b,
            (Self::Variant(a), Self::Variant(b)) => a == b,
            #[cfg(unix)]
            (Self::Fd(a), Self::Fd(b)) => a.as_raw_fd() == b.as_raw_fd(),
            _ => false,
        }
    }
}

impl Value {
    /// Returns the single-complete-type D-Bus signature of this value's payload.
    pub fn value_signature(&self) -> Result<Signature> {
        let mut out = String::new();
        self.write_value_signature_checked(&mut out, 0)?;
        Signature::new_single(out)
    }

    pub(crate) fn write_value_signature_checked(
        &self,
        out: &mut String,
        depth: usize,
    ) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Error::Protocol("D-Bus value exceeds maximum nesting depth".into()));
        }
        match self {
            Self::U8(_) => out.push('y'),
            Self::Bool(_) => out.push('b'),
            Self::I16(_) => out.push('n'),
            Self::U16(_) => out.push('q'),
            Self::I32(_) => out.push('i'),
            Self::U32(_) => out.push('u'),
            Self::I64(_) => out.push('x'),
            Self::U64(_) => out.push('t'),
            Self::F64(_) => out.push('d'),
            Self::Str(_) => out.push('s'),
            Self::ObjectPath(_) => out.push('o'),
            Self::Signature(_) => out.push('g'),
            Self::Bytes(_) => {
                enter_depth(depth)?;
                out.push_str("ay");
            }
            Self::Array(elem_sig, items) => {
                validate_single_complete_type(elem_sig.as_str())?;
                let elem_depth = enter_depth(depth)?;
                for item in items {
                    item.check_matches_signature(elem_sig.as_str(), elem_depth)?;
                }
                out.push('a');
                out.push_str(elem_sig.as_str());
            }
            Self::Struct(fields) => {
                if fields.is_empty() {
                    return Err(Error::Protocol("cannot encode empty D-Bus struct".into()));
                }
                let field_depth = enter_depth(depth)?;
                out.push('(');
                for field in fields {
                    field.write_value_signature_checked(out, field_depth)?;
                    if out.len() > MAX_SIGNATURE_LEN {
                        return Err(Error::Protocol(format!(
                            "D-Bus signature exceeds {MAX_SIGNATURE_LEN} bytes"
                        )));
                    }
                }
                out.push(')');
            }
            Self::Dict(k_sig, v_sig, entries) => {
                validate_basic_dict_key(k_sig.as_str())?;
                validate_single_complete_type(v_sig.as_str())?;
                let array_depth = enter_depth(depth)?;
                for (k, v) in entries {
                    let entry_depth = enter_depth(array_depth)?;
                    k.check_matches_signature(k_sig.as_str(), entry_depth)?;
                    v.check_matches_signature(v_sig.as_str(), entry_depth)?;
                }
                out.push_str("a{");
                out.push_str(k_sig.as_str());
                out.push_str(v_sig.as_str());
                out.push('}');
            }
            Self::Variant(inner) => {
                let inner_depth = enter_depth(depth)?;
                let mut inner_sig = String::new();
                inner.write_value_signature_checked(&mut inner_sig, inner_depth)?;
                out.push('v');
            }
            #[cfg(unix)]
            Self::Fd(_) => out.push('h'),
        }
        if out.len() > MAX_SIGNATURE_LEN {
            return Err(Error::Protocol(format!(
                "D-Bus signature exceeds {MAX_SIGNATURE_LEN} bytes"
            )));
        }
        Ok(())
    }

    pub(crate) fn check_matches_signature(&self, expected: &str, depth: usize) -> Result<()> {
        // Variant slots (`"v"`) add an implicit outer variant wrapper during wire coding.
        let inner_depth = if expected == "v" { enter_depth(depth)? } else { depth };
        if inner_depth > MAX_DEPTH {
            return Err(Error::Protocol("D-Bus value exceeds maximum nesting depth".into()));
        }
        let mut actual = String::new();
        self.write_value_signature_checked(&mut actual, inner_depth)?;
        if expected != "v" && actual != expected {
            return Err(Error::Protocol(format!(
                "D-Bus value signature mismatch: expected {expected:?}, got {actual:?}"
            )));
        }
        Ok(())
    }

    /// Strips any outer [`Value::Variant`] wrappers and returns the innermost value.
    pub fn unwrap_variants(&self) -> &Self {
        let mut cur = self;
        while let Self::Variant(inner) = cur {
            cur = inner;
        }
        cur
    }

    /// Consumes outer [`Value::Variant`] wrappers and returns the innermost owned value.
    pub fn into_unwrapped(mut self) -> Self {
        while let Self::Variant(inner) = self {
            self = *inner;
        }
        self
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.unwrap_variants() {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u8(&self) -> Option<u8> {
        match self.unwrap_variants() {
            Self::U8(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_i16(&self) -> Option<i16> {
        match self.unwrap_variants() {
            Self::I16(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u16(&self) -> Option<u16> {
        match self.unwrap_variants() {
            Self::U16(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_i32(&self) -> Option<i32> {
        match self.unwrap_variants() {
            Self::I32(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u32(&self) -> Option<u32> {
        match self.unwrap_variants() {
            Self::U32(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.unwrap_variants() {
            Self::I64(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.unwrap_variants() {
            Self::U64(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.unwrap_variants() {
            Self::F64(v) => Some(*v),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self.unwrap_variants() {
            Self::Str(v) => Some(v.as_str()),
            _ => None,
        }
    }

    pub fn as_object_path(&self) -> Option<&ObjectPath> {
        match self.unwrap_variants() {
            Self::ObjectPath(v) => Some(v),
            _ => None,
        }
    }

    pub fn as_bytes(&self) -> Option<&[u8]> {
        match self.unwrap_variants() {
            Self::Bytes(v) => Some(v.as_slice()),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<(&Signature, &[Value])> {
        match self.unwrap_variants() {
            Self::Array(sig, items) => Some((sig, items.as_slice())),
            _ => None,
        }
    }

    pub fn as_struct(&self) -> Option<&[Value]> {
        match self.unwrap_variants() {
            Self::Struct(fields) => Some(fields.as_slice()),
            _ => None,
        }
    }

    pub fn as_dict(&self) -> Option<(&Signature, &Signature, &[(Value, Value)])> {
        match self.unwrap_variants() {
            Self::Dict(k, v, entries) => Some((k, v, entries.as_slice())),
            _ => None,
        }
    }
}

impl From<u8> for Value { fn from(v: u8) -> Self { Self::U8(v) } }
impl From<bool> for Value { fn from(v: bool) -> Self { Self::Bool(v) } }
impl From<i16> for Value { fn from(v: i16) -> Self { Self::I16(v) } }
impl From<u16> for Value { fn from(v: u16) -> Self { Self::U16(v) } }
impl From<i32> for Value { fn from(v: i32) -> Self { Self::I32(v) } }
impl From<u32> for Value { fn from(v: u32) -> Self { Self::U32(v) } }
impl From<i64> for Value { fn from(v: i64) -> Self { Self::I64(v) } }
impl From<u64> for Value { fn from(v: u64) -> Self { Self::U64(v) } }
impl From<f64> for Value { fn from(v: f64) -> Self { Self::F64(v) } }
impl From<String> for Value { fn from(v: String) -> Self { Self::Str(v) } }
impl From<&str> for Value { fn from(v: &str) -> Self { Self::Str(v.to_owned()) } }
impl From<ObjectPath> for Value { fn from(v: ObjectPath) -> Self { Self::ObjectPath(v) } }
impl From<Signature> for Value { fn from(v: Signature) -> Self { Self::Signature(v) } }
impl From<Vec<u8>> for Value { fn from(v: Vec<u8>) -> Self { Self::Bytes(v) } }

impl From<Vec<String>> for Value {
    fn from(items: Vec<String>) -> Self {
        Self::Array(
            Signature::from_static("s"),
            items.into_iter().map(Self::Str).collect(),
        )
    }
}

impl From<VarDict> for Value {
    fn from(dict: VarDict) -> Self {
        Self::Dict(
            Signature::from_static("s"),
            Signature::from_static("v"),
            dict.into_iter().map(|(k, v)| (Self::Str(k), v)).collect(),
        )
    }
}

#[cfg(unix)]
impl From<Fd> for Value {
    fn from(fd: Fd) -> Self {
        Self::Fd(fd.0)
    }
}

#[cfg(unix)]
impl From<OwnedFd> for Value {
    fn from(fd: OwnedFd) -> Self {
        Self::Fd(Arc::new(fd))
    }
}

macro_rules! impl_try_from_value {
    ($ty:ty, $variant:ident, $label:literal) => {
        impl TryFrom<Value> for $ty {
            type Error = Error;
            fn try_from(value: Value) -> Result<Self> {
                match value.into_unwrapped() {
                    Value::$variant(v) => Ok(v),
                    other => Err(Error::Protocol(format!(
                        "expected D-Bus {} value, got {:?}",
                        $label, other
                    ))),
                }
            }
        }
    };
}

impl_try_from_value!(u8, U8, "y");
impl_try_from_value!(bool, Bool, "b");
impl_try_from_value!(i16, I16, "n");
impl_try_from_value!(u16, U16, "q");
impl_try_from_value!(i32, I32, "i");
impl_try_from_value!(u32, U32, "u");
impl_try_from_value!(i64, I64, "x");
impl_try_from_value!(u64, U64, "t");
impl_try_from_value!(f64, F64, "d");
impl_try_from_value!(String, Str, "s");
impl_try_from_value!(ObjectPath, ObjectPath, "o");
impl_try_from_value!(Signature, Signature, "g");
impl_try_from_value!(Vec<u8>, Bytes, "ay");

impl TryFrom<Value> for Vec<String> {
    type Error = Error;
    fn try_from(value: Value) -> Result<Self> {
        match value.into_unwrapped() {
            Value::Array(sig, items) if sig.as_str() == "s" => {
                items.into_iter().map(String::try_from).collect()
            }
            other => Err(Error::Protocol(format!("expected D-Bus as value, got {other:?}"))),
        }
    }
}

impl TryFrom<Value> for VarDict {
    type Error = Error;
    fn try_from(value: Value) -> Result<Self> {
        match value.into_unwrapped() {
            Value::Dict(k, v, entries) if k.as_str() == "s" && v.as_str() == "v" => {
                let mut map = HashMap::with_capacity(entries.len());
                for (key, val) in entries {
                    map.insert(String::try_from(key)?, val);
                }
                Ok(map)
            }
            other => Err(Error::Protocol(format!("expected D-Bus a{{sv}} value, got {other:?}"))),
        }
    }
}