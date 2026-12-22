//! D-Bus v1 binary wire decoder supporting both little-endian (`'l'`) and big-endian (`'B'`)
//! frames, [`DbusDecode`], and [`DecodeBody`].

use std::collections::{BTreeMap, HashMap};
use std::hash::{BuildHasher, Hash};
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::sync::Arc;

use crate::encode::MAX_ARRAY_LEN;
use crate::error::{Error, Result};
use crate::message::Message;
use crate::names::{
    MAX_DEPTH, ObjectPath, Signature, parse_complete_type, type_alignment, validate_signature,
    validate_single_complete_type,
};
use crate::value::Value;

const SWAR_HI: u64 = 0x8080_8080_8080_8080;
const SWAR_LO7: u64 = 0x7f7f_7f7f_7f7f_7f7f;

/// Returns the byte offset of the first byte outside `0x01..=0x7f` (NUL or non-ASCII), or
/// `bytes.len()` when every byte is valid non-NUL ASCII UTF-8.
///
/// Carry-free across all eight lanes: masking with `SWAR_LO7` keeps every lane in `0x00..=0x7f`,
/// so adding `SWAR_LO7` stays in `0x7f..=0xfe` without carrying into the next byte and leaves bit
/// 7 clear iff the low 7 bits were zero.
#[inline]
pub(crate) fn first_non_ascii_or_nul(bytes: &[u8]) -> usize {
    let (chunks, tail) = bytes.as_chunks::<8>();
    for (idx, &chunk) in chunks.iter().enumerate() {
        let w = u64::from_le_bytes(chunk);
        let non_nul = (w & SWAR_LO7).wrapping_add(SWAR_LO7);
        let bad = (w | !non_nul) & SWAR_HI;
        if bad != 0 {
            return idx * 8 + (bad.trailing_zeros() as usize >> 3);
        }
    }
    let base = chunks.len() * 8;
    for (idx, &b) in tail.iter().enumerate() {
        if b == 0 || b >= 0x80 {
            return base + idx;
        }
    }
    bytes.len()
}

#[inline]
fn single_byte_signature(b: u8) -> Option<&'static str> {
    match b {
        b'y' => Some("y"),
        b'b' => Some("b"),
        b'n' => Some("n"),
        b'q' => Some("q"),
        b'i' => Some("i"),
        b'u' => Some("u"),
        b'x' => Some("x"),
        b't' => Some("t"),
        b'd' => Some("d"),
        b's' => Some("s"),
        b'o' => Some("o"),
        b'g' => Some("g"),
        b'h' => Some("h"),
        b'v' => Some("v"),
        _ => None,
    }
}

fn decode_signature_str_slow(data: &[u8]) -> Result<&str> {
    let s = core::str::from_utf8(data)
        .map_err(|e| Error::Protocol(format!("invalid UTF-8 in D-Bus signature: {e}")))?;
    validate_signature(s)?;
    Ok(s)
}

/// D-Bus v1 binary wire decoder over a borrowed byte slice (and optional Unix FD table).
pub struct Decoder<'a> {
    bytes: &'a [u8],
    pos: usize,
    big_endian: bool,
    #[cfg(unix)]
    fds: &'a [OwnedFd],
    depth: usize,
}

impl<'a> Decoder<'a> {
    #[cfg(unix)]
    pub fn new(bytes: &'a [u8], big_endian: bool, fds: &'a [OwnedFd]) -> Self {
        Self { bytes, pos: 0, big_endian, fds, depth: 0 }
    }

    #[cfg(not(unix))]
    pub fn new(bytes: &'a [u8], big_endian: bool) -> Self {
        Self { bytes, pos: 0, big_endian, depth: 0 }
    }

    pub fn pos(&self) -> usize {
        self.pos
    }

    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.pos)
    }

    #[inline]
    pub fn align(&mut self, align: usize) -> Result<()> {
        if !matches!(align, 1 | 2 | 4 | 8) {
            return Err(Error::Protocol(format!("invalid D-Bus alignment: {align}")));
        }
        let rem = self.pos & (align - 1);
        if rem != 0 {
            let pad = align - rem;
            let next = self
                .pos
                .checked_add(pad)
                .ok_or_else(|| Error::Protocol("D-Bus decoder offset overflow".into()))?;
            if next > self.bytes.len() {
                return Err(Error::Protocol("unexpected EOF while reading D-Bus alignment padding".into()));
            }
            self.pos = next;
        }
        Ok(())
    }

    #[inline]
    fn take_bytes(&mut self, n: usize) -> Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .ok_or_else(|| Error::Protocol("D-Bus decoder offset overflow".into()))?;
        let slice = self
            .bytes
            .get(self.pos..end)
            .ok_or_else(|| Error::Protocol("unexpected EOF in D-Bus wire frame".into()))?;
        self.pos = end;
        Ok(slice)
    }

    #[inline]
    pub(crate) fn skip_bytes(&mut self, n: usize) -> Result<()> {
        self.take_bytes(n)?;
        Ok(())
    }

    #[inline]
    pub fn read_u8(&mut self) -> Result<u8> {
        Ok(self.take_bytes(1)?[0])
    }

    #[inline]
    pub fn read_bool(&mut self) -> Result<bool> {
        match self.read_u32()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(Error::Protocol(format!("invalid D-Bus boolean value: {other}"))),
        }
    }

    #[inline]
    pub fn read_i16(&mut self) -> Result<i16> {
        self.align(2)?;
        let raw: [u8; 2] = self.take_bytes(2)?.try_into().unwrap();
        Ok(if self.big_endian { i16::from_be_bytes(raw) } else { i16::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_u16(&mut self) -> Result<u16> {
        self.align(2)?;
        let raw: [u8; 2] = self.take_bytes(2)?.try_into().unwrap();
        Ok(if self.big_endian { u16::from_be_bytes(raw) } else { u16::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_i32(&mut self) -> Result<i32> {
        self.align(4)?;
        let raw: [u8; 4] = self.take_bytes(4)?.try_into().unwrap();
        Ok(if self.big_endian { i32::from_be_bytes(raw) } else { i32::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_u32(&mut self) -> Result<u32> {
        self.align(4)?;
        let raw: [u8; 4] = self.take_bytes(4)?.try_into().unwrap();
        Ok(if self.big_endian { u32::from_be_bytes(raw) } else { u32::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_i64(&mut self) -> Result<i64> {
        self.align(8)?;
        let raw: [u8; 8] = self.take_bytes(8)?.try_into().unwrap();
        Ok(if self.big_endian { i64::from_be_bytes(raw) } else { i64::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_u64(&mut self) -> Result<u64> {
        self.align(8)?;
        let raw: [u8; 8] = self.take_bytes(8)?.try_into().unwrap();
        Ok(if self.big_endian { u64::from_be_bytes(raw) } else { u64::from_le_bytes(raw) })
    }

    #[inline]
    pub fn read_f64(&mut self) -> Result<f64> {
        self.align(8)?;
        let raw: [u8; 8] = self.take_bytes(8)?.try_into().unwrap();
        Ok(if self.big_endian { f64::from_be_bytes(raw) } else { f64::from_le_bytes(raw) })
    }

    pub fn read_str(&mut self) -> Result<&'a str> {
        let len = self.read_u32()? as usize;
        let data = self.take_bytes(len)?;
        let nul = self.read_u8()?;
        if nul != 0 {
            return Err(Error::Protocol("D-Bus string missing trailing NUL byte".into()));
        }
        if data.is_empty() {
            return Ok("");
        }
        let bad = first_non_ascii_or_nul(data);
        if bad < data.len() && (data[bad] == 0 || data[bad + 1..].contains(&0)) {
            return Err(Error::Protocol("D-Bus string contains interior NUL byte".into()));
        }
        core::str::from_utf8(data)
            .map_err(|e| Error::Protocol(format!("invalid UTF-8 in D-Bus string: {e}")))
    }

    pub fn read_object_path(&mut self) -> Result<ObjectPath> {
        let s = self.read_str()?;
        ObjectPath::new(s)
    }

    /// Reads a validated D-Bus signature borrowed from the wire buffer without allocating.
    pub(crate) fn read_signature_str(&mut self) -> Result<&'a str> {
        let len = self.read_u8()? as usize;
        let data = self.take_bytes(len)?;
        let nul = self.read_u8()?;
        if nul != 0 {
            return Err(Error::Protocol("D-Bus signature missing trailing NUL byte".into()));
        }
        if data.is_empty() {
            return Ok("");
        }
        if let &[b] = data
            && let Some(sig) = single_byte_signature(b)
        {
            return Ok(sig);
        }
        decode_signature_str_slow(data)
    }

    pub fn read_signature(&mut self) -> Result<Signature> {
        let s = self.read_signature_str()?;
        if s.is_empty() {
            return Ok(Signature::empty());
        }
        Signature::new(s)
    }

    #[cfg(unix)]
    pub fn read_fd(&mut self) -> Result<OwnedFd> {
        let idx = self.read_u32()? as usize;
        let fd = self
            .fds
            .get(idx)
            .ok_or_else(|| Error::Protocol(format!("D-Bus FD index {idx} out of range ({})", self.fds.len())))?;
        Ok(fd.try_clone()?)
    }

    pub fn read_byte_slice(&mut self) -> Result<&'a [u8]> {
        self.enter_depth(|dec| {
            let len = dec.read_u32()? as usize;
            if len > MAX_ARRAY_LEN {
                return Err(Error::Protocol("D-Bus byte array exceeds 64 MiB limit".into()));
            }
            dec.take_bytes(len)
        })
    }

    /// Reads an array length prefix and aligns to `elem_align` (even for empty arrays),
    /// returning the end byte offset of the array payload.
    pub fn read_array_end(&mut self, elem_align: usize) -> Result<usize> {
        if !matches!(elem_align, 1 | 2 | 4 | 8) {
            return Err(Error::Protocol(format!("invalid D-Bus array alignment: {elem_align}")));
        }
        let byte_len = self.read_u32()? as usize;
        if byte_len > MAX_ARRAY_LEN {
            return Err(Error::Protocol("D-Bus array exceeds 64 MiB limit".into()));
        }
        self.align(elem_align)?;
        let end = self
            .pos
            .checked_add(byte_len)
            .ok_or_else(|| Error::Protocol("D-Bus array end offset overflow".into()))?;
        if end > self.bytes.len() {
            return Err(Error::Protocol("D-Bus array exceeds message bounds".into()));
        }
        Ok(end)
    }

    /// Enters a nested container (struct, array, dict, variant) enforcing [`MAX_DEPTH`].
    fn enter_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(Error::Protocol("D-Bus wire nesting exceeds maximum depth".into()));
        }
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        res
    }

    /// Decodes a D-Bus struct or dict entry (aligned to 8 bytes, depth-checked).
    pub fn read_struct<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        self.align(8)?;
        self.enter_depth(f)
    }

    /// Enters a variant nesting level and passes its validated single-complete-type signature to
    /// `f` without allocating a [`Signature`].
    pub(crate) fn read_variant<T>(
        &mut self,
        f: impl FnOnce(&mut Self, &'a str) -> Result<T>,
    ) -> Result<T> {
        self.enter_depth(|dec| {
            let sig = dec.read_signature_str()?;
            validate_single_complete_type(sig)?;
            f(dec, sig)
        })
    }

    /// Decodes the payload of a variant whose signature `sig` was already validated as a single
    /// complete type.
    pub(crate) fn decode_variant_body(&mut self, sig: &str) -> Result<Value> {
        if sig == "v" {
            let inner = self.read_value()?;
            Ok(Value::Variant(Box::new(inner)))
        } else {
            self.decode_value_with_validated_sig(sig)
        }
    }

    /// Decodes a D-Bus variant (`"v"`) into an owned [`Value`].
    pub fn read_value(&mut self) -> Result<Value> {
        self.read_variant(|dec, sig| dec.decode_variant_body(sig))
    }

    /// Decodes a single complete D-Bus value whose wire signature is `sig`.
    pub fn decode_value_with_sig(&mut self, sig: &str) -> Result<Value> {
        validate_single_complete_type(sig)?;
        self.decode_value_with_validated_sig(sig)
    }

    fn decode_value_with_validated_sig(&mut self, sig: &str) -> Result<Value> {
        let bytes = sig.as_bytes();
        let &first = bytes
            .first()
            .ok_or_else(|| Error::Protocol("empty D-Bus type signature".into()))?;
        match first {
            b'y' => Ok(Value::U8(self.read_u8()?)),
            b'b' => Ok(Value::Bool(self.read_bool()?)),
            b'n' => Ok(Value::I16(self.read_i16()?)),
            b'q' => Ok(Value::U16(self.read_u16()?)),
            b'i' => Ok(Value::I32(self.read_i32()?)),
            b'u' => Ok(Value::U32(self.read_u32()?)),
            b'x' => Ok(Value::I64(self.read_i64()?)),
            b't' => Ok(Value::U64(self.read_u64()?)),
            b'd' => Ok(Value::F64(self.read_f64()?)),
            b's' => Ok(Value::Str(self.read_str()?.to_owned())),
            b'o' => Ok(Value::ObjectPath(self.read_object_path()?)),
            b'g' => Ok(Value::Signature(self.read_signature()?)),
            b'v' => self.read_value(),
            b'h' => {
                #[cfg(unix)]
                {
                    Ok(Value::Fd(Arc::new(self.read_fd()?)))
                }
                #[cfg(not(unix))]
                {
                    let _ = self.read_u32()?;
                    Err(Error::Protocol("Unix file descriptors are unsupported on this platform".into()))
                }
            }
            b'a' => self.decode_array_or_dict(&sig[1..]),
            b'(' => self.decode_struct_value(&sig[1..sig.len() - 1]),
            other => Err(Error::Protocol(format!("unexpected D-Bus type byte: 0x{other:02x}"))),
        }
    }

    fn decode_array_or_dict(&mut self, elem_sig: &str) -> Result<Value> {
        if elem_sig == "y" {
            return Ok(Value::Bytes(self.read_byte_slice()?.to_vec()));
        }
        self.enter_depth(|dec| {
            let elem_bytes = elem_sig.as_bytes();
            if elem_bytes.first() == Some(&b'{') {
                let inner = &elem_sig[1..elem_sig.len() - 1];
                let k_sig = &inner[..1];
                let v_sig = &inner[1..];
                let end = dec.read_array_end(8)?;
                let mut entries = Vec::new();
                while dec.pos < end {
                    dec.read_struct(|dec| {
                        let k = dec.decode_value_with_validated_sig(k_sig)?;
                        let v = dec.decode_value_with_validated_sig(v_sig)?;
                        entries.push((k, v));
                        Ok(())
                    })?;
                }
                if dec.pos != end {
                    return Err(Error::Protocol("D-Bus dict entry overran array boundary".into()));
                }
                Ok(Value::Dict(Signature::new_single(k_sig)?, Signature::new_single(v_sig)?, entries))
            } else {
                let first = *elem_bytes
                    .first()
                    .ok_or_else(|| Error::Protocol("empty array element signature".into()))?;
                let elem_align = type_alignment(first)?;
                let end = dec.read_array_end(elem_align)?;
                let mut items = Vec::new();
                while dec.pos < end {
                    items.push(dec.decode_value_with_validated_sig(elem_sig)?);
                }
                if dec.pos != end {
                    return Err(Error::Protocol("D-Bus array element overran array boundary".into()));
                }
                Ok(Value::Array(Signature::new_single(elem_sig)?, items))
            }
        })
    }

    fn decode_struct_value(&mut self, fields_sig: &str) -> Result<Value> {
        self.read_struct(|dec| {
            let mut fields = Vec::new();
            let bytes = fields_sig.as_bytes();
            let mut off = 0;
            while off < bytes.len() {
                let next = parse_complete_type(bytes, off, 0)?;
                fields.push(dec.decode_value_with_validated_sig(&fields_sig[off..next])?);
                off = next;
            }
            Ok(Value::Struct(fields))
        })
    }
}

/// One single complete D-Bus type decodable from a [`Decoder`].
pub trait DbusDecode: Sized {
    fn expected_signature(out: &mut String);
    fn alignment() -> usize;
    fn decode(dec: &mut Decoder<'_>) -> Result<Self>;

    fn decode_vec_fast(_dec: &mut Decoder<'_>) -> Option<Result<Vec<Self>>> {
        None
    }
}

impl DbusDecode for u8 {
    fn expected_signature(out: &mut String) { out.push('y'); }
    fn alignment() -> usize { 1 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_u8() }
    fn decode_vec_fast(dec: &mut Decoder<'_>) -> Option<Result<Vec<Self>>> {
        Some(dec.read_byte_slice().map(|s| s.to_vec()))
    }
}

impl DbusDecode for bool {
    fn expected_signature(out: &mut String) { out.push('b'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_bool() }
}

impl DbusDecode for i16 {
    fn expected_signature(out: &mut String) { out.push('n'); }
    fn alignment() -> usize { 2 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_i16() }
}

impl DbusDecode for u16 {
    fn expected_signature(out: &mut String) { out.push('q'); }
    fn alignment() -> usize { 2 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_u16() }
}

impl DbusDecode for i32 {
    fn expected_signature(out: &mut String) { out.push('i'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_i32() }
}

impl DbusDecode for u32 {
    fn expected_signature(out: &mut String) { out.push('u'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_u32() }
}

impl DbusDecode for i64 {
    fn expected_signature(out: &mut String) { out.push('x'); }
    fn alignment() -> usize { 8 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_i64() }
}

impl DbusDecode for u64 {
    fn expected_signature(out: &mut String) { out.push('t'); }
    fn alignment() -> usize { 8 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_u64() }
}

impl DbusDecode for f64 {
    fn expected_signature(out: &mut String) { out.push('d'); }
    fn alignment() -> usize { 8 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_f64() }
}

impl DbusDecode for String {
    fn expected_signature(out: &mut String) { out.push('s'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { Ok(dec.read_str()?.to_owned()) }
}

impl DbusDecode for ObjectPath {
    fn expected_signature(out: &mut String) { out.push('o'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_object_path() }
}

impl DbusDecode for Signature {
    fn expected_signature(out: &mut String) { out.push('g'); }
    fn alignment() -> usize { 1 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_signature() }
}

impl DbusDecode for Value {
    fn expected_signature(out: &mut String) { out.push('v'); }
    fn alignment() -> usize { 1 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_value() }
}

#[cfg(unix)]
impl DbusDecode for OwnedFd {
    fn expected_signature(out: &mut String) { out.push('h'); }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> { dec.read_fd() }
}

impl<T: DbusDecode> DbusDecode for Vec<T> {
    fn expected_signature(out: &mut String) {
        out.push('a');
        T::expected_signature(out);
    }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> {
        if let Some(res) = T::decode_vec_fast(dec) {
            return res;
        }
        dec.enter_depth(|dec| {
            let end = dec.read_array_end(T::alignment())?;
            let mut out = Vec::new();
            while dec.pos < end {
                out.push(T::decode(dec)?);
            }
            if dec.pos != end {
                return Err(Error::Protocol("D-Bus array element overran array boundary".into()));
            }
            Ok(out)
        })
    }
}

impl<K: DbusDecode + Eq + Hash, V: DbusDecode, S: BuildHasher + Default> DbusDecode
    for HashMap<K, V, S>
{
    fn expected_signature(out: &mut String) {
        out.push_str("a{");
        K::expected_signature(out);
        V::expected_signature(out);
        out.push('}');
    }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> {
        dec.enter_depth(|dec| {
            let end = dec.read_array_end(8)?;
            let mut map = HashMap::with_hasher(S::default());
            while dec.pos < end {
                dec.read_struct(|dec| {
                    let k = K::decode(dec)?;
                    let v = V::decode(dec)?;
                    map.insert(k, v);
                    Ok(())
                })?;
            }
            if dec.pos != end {
                return Err(Error::Protocol("D-Bus dict entry overran array boundary".into()));
            }
            Ok(map)
        })
    }
}

impl<K: DbusDecode + Ord, V: DbusDecode> DbusDecode for BTreeMap<K, V> {
    fn expected_signature(out: &mut String) {
        out.push_str("a{");
        K::expected_signature(out);
        V::expected_signature(out);
        out.push('}');
    }
    fn alignment() -> usize { 4 }
    fn decode(dec: &mut Decoder<'_>) -> Result<Self> {
        dec.enter_depth(|dec| {
            let end = dec.read_array_end(8)?;
            let mut map = BTreeMap::new();
            while dec.pos < end {
                dec.read_struct(|dec| {
                    let k = K::decode(dec)?;
                    let v = V::decode(dec)?;
                    map.insert(k, v);
                    Ok(())
                })?;
            }
            if dec.pos != end {
                return Err(Error::Protocol("D-Bus dict entry overran array boundary".into()));
            }
            Ok(map)
        })
    }
}

macro_rules! impl_struct_tuple_decode {
    ($(($($T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: DbusDecode),+> DbusDecode for ($($T,)+) {
                fn expected_signature(out: &mut String) {
                    out.push('(');
                    $( $T::expected_signature(out); )+
                    out.push(')');
                }
                fn alignment() -> usize { 8 }
                fn decode(dec: &mut Decoder<'_>) -> Result<Self> {
                    dec.read_struct(|dec| Ok(($( $T::decode(dec)?, )+)))
                }
            }
        )+
    };
}

impl_struct_tuple_decode!(
    (A, B),
    (A, B, C),
    (A, B, C, D),
    (A, B, C, D, E),
    (A, B, C, D, E, F),
    (A, B, C, D, E, F, G),
    (A, B, C, D, E, F, G, H),
);

/// Validates that `msg.header.signature` matches `expected`.
pub(crate) fn check_body_signature(msg: &Message, expected: &str) -> Result<()> {
    let actual = msg.header.signature.as_str();
    if actual != expected {
        return Err(Error::Protocol(format!(
            "D-Bus body signature mismatch: expected {expected:?}, got {actual:?}"
        )));
    }
    Ok(())
}

/// Validates that no unconsumed trailing bytes remain in `dec`.
pub(crate) fn check_fully_consumed(dec: &Decoder<'_>) -> Result<()> {
    let rem = dec.remaining();
    if rem != 0 {
        return Err(Error::Protocol(format!(
            "D-Bus body has {rem} trailing unconsumed byte(s)"
        )));
    }
    Ok(())
}

fn decode_single_body<T: DbusDecode>(msg: &Message) -> Result<T> {
    let mut expected = String::new();
    T::expected_signature(&mut expected);
    check_body_signature(msg, &expected)?;
    let mut dec = msg.decoder();
    let val = T::decode(&mut dec)?;
    check_fully_consumed(&dec)?;
    Ok(val)
}

/// Top-level D-Bus message body decoder (0..=8 concatenated arguments, plus single-arg types).
pub trait DecodeBody: Sized {
    fn decode_body(msg: &Message) -> Result<Self>;
}

impl DecodeBody for () {
    fn decode_body(msg: &Message) -> Result<Self> {
        check_body_signature(msg, "")?;
        check_fully_consumed(&msg.decoder())
    }
}

macro_rules! impl_decode_body_single {
    ($($ty:ty),+ $(,)?) => {
        $(
            impl DecodeBody for $ty {
                fn decode_body(msg: &Message) -> Result<Self> {
                    decode_single_body::<Self>(msg)
                }
            }
        )+
    };
}

impl_decode_body_single!(
    u8, bool, i16, u16, i32, u32, i64, u64, f64, String, ObjectPath, Signature, Value
);

#[cfg(unix)]
impl DecodeBody for OwnedFd {
    fn decode_body(msg: &Message) -> Result<Self> {
        decode_single_body::<Self>(msg)
    }
}

impl<T: DbusDecode> DecodeBody for Vec<T> {
    fn decode_body(msg: &Message) -> Result<Self> {
        decode_single_body::<Self>(msg)
    }
}

impl<K: DbusDecode + Eq + Hash, V: DbusDecode, S: BuildHasher + Default> DecodeBody
    for HashMap<K, V, S>
{
    fn decode_body(msg: &Message) -> Result<Self> {
        decode_single_body::<Self>(msg)
    }
}

impl<K: DbusDecode + Ord, V: DbusDecode> DecodeBody for BTreeMap<K, V> {
    fn decode_body(msg: &Message) -> Result<Self> {
        decode_single_body::<Self>(msg)
    }
}

macro_rules! impl_decode_body_tuples {
    ($(($($T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: DbusDecode),+> DecodeBody for ($($T,)+) {
                fn decode_body(msg: &Message) -> Result<Self> {
                    let mut expected = String::new();
                    $( $T::expected_signature(&mut expected); )+
                    check_body_signature(msg, &expected)?;
                    let mut dec = msg.decoder();
                    let val = ($( $T::decode(&mut dec)?, )+);
                    check_fully_consumed(&dec)?;
                    Ok(val)
                }
            }
        )+
    };
}

impl_decode_body_tuples!(
    (A),
    (A, B),
    (A, B, C),
    (A, B, C, D),
    (A, B, C, D, E),
    (A, B, C, D, E, F),
    (A, B, C, D, E, F, G),
    (A, B, C, D, E, F, G, H),
);

#[cfg(test)] #[path = "decode_fast_tests.rs"] mod decode_fast_tests;
