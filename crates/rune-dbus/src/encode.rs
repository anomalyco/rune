//! Little-endian D-Bus v1 binary wire encoder, [`DbusEncode`], and [`EncodeBody`].

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap};
use std::hash::BuildHasher;
#[cfg(unix)]
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use crate::error::{Error, Result};
use crate::names::{MAX_DEPTH, ObjectPath, Signature, type_alignment, validate_single_complete_type};
#[cfg(unix)]
use crate::value::Fd;
use crate::value::{Value, validate_basic_dict_key};

/// Maximum byte length of a single D-Bus array (64 MiB per specification).
pub const MAX_ARRAY_LEN: usize = 64 * 1024 * 1024;

/// Safely zeroizes a byte buffer without `unsafe` code, preventing dead-store elimination.
pub(crate) fn wipe_bytes(buf: &mut [u8]) {
    buf.fill(0);
    core::hint::black_box(&buf);
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
}

/// D-Bus v1 wire encoder (little-endian by default; supports big-endian for header reserialization).
pub struct Encoder {
    buf: Vec<u8>,
    #[cfg(unix)]
    fds: Vec<OwnedFd>,
    big_endian: bool,
    zeroize: bool,
    depth: usize,
}

impl Default for Encoder {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        if self.zeroize {
            wipe_bytes(&mut self.buf);
        }
    }
}

impl Encoder {
    pub fn new() -> Self {
        Self::with_options(0, false, false)
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self::with_options(cap, false, false)
    }

    /// Creates an encoder that wipes its internal buffer when dropped.
    pub fn new_sensitive() -> Self {
        Self::with_options(0, false, true)
    }

    pub(crate) fn with_options(cap: usize, big_endian: bool, zeroize: bool) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
            #[cfg(unix)]
            fds: Vec::new(),
            big_endian,
            zeroize,
            depth: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.buf
    }

    pub fn into_bytes(mut self) -> Vec<u8> {
        self.zeroize = false;
        core::mem::take(&mut self.buf)
    }

    #[cfg(unix)]
    pub fn into_parts(mut self) -> (Vec<u8>, Vec<OwnedFd>) {
        self.zeroize = false;
        (core::mem::take(&mut self.buf), core::mem::take(&mut self.fds))
    }

    /// Pads the buffer with NUL bytes to the next multiple of `align` (1, 2, 4, or 8).
    ///
    /// Returns without modifying the buffer if `align` is not one of `1`, `2`, `4`, or `8`.
    #[inline]
    pub fn align(&mut self, align: usize) {
        if !matches!(align, 1 | 2 | 4 | 8) {
            return;
        }
        let rem = self.buf.len() & (align - 1);
        if rem != 0 {
            let pad = align - rem;
            self.buf.extend_from_slice(&[0u8; 8][..pad]);
        }
    }

    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.buf.push(v);
    }

    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_u32(u32::from(v));
    }

    #[inline]
    pub fn write_i16(&mut self, v: i16) {
        self.align(2);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.align(2);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.align(4);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.align(4);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_i64(&mut self, v: i64) {
        self.align(8);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.align(8);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    #[inline]
    pub fn write_f64(&mut self, v: f64) {
        self.align(8);
        let b = if self.big_endian { v.to_be_bytes() } else { v.to_le_bytes() };
        self.buf.extend_from_slice(&b);
    }

    pub fn write_str(&mut self, s: &str) -> Result<()> {
        if s.as_bytes().contains(&0) {
            return Err(Error::Protocol("D-Bus string contains interior NUL byte".into()));
        }
        let len = u32::try_from(s.len())
            .map_err(|_| Error::Protocol("D-Bus string exceeds u32::MAX".into()))?;
        self.write_u32(len);
        self.buf.extend_from_slice(s.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    pub fn write_object_path(&mut self, path: &ObjectPath) -> Result<()> {
        self.write_str(path.as_str())
    }

    pub fn write_signature(&mut self, sig: &Signature) -> Result<()> {
        self.write_signature_str(sig.as_str())
    }

    fn write_signature_str(&mut self, sig: &str) -> Result<()> {
        let len = u8::try_from(sig.len())
            .map_err(|_| Error::Protocol("D-Bus signature exceeds 255 bytes".into()))?;
        self.buf.push(len);
        self.buf.extend_from_slice(sig.as_bytes());
        self.buf.push(0);
        Ok(())
    }

    #[cfg(unix)]
    pub fn write_fd(&mut self, fd: BorrowedFd<'_>) -> Result<()> {
        let owned = fd.try_clone_to_owned()?;
        let idx = u32::try_from(self.fds.len())
            .map_err(|_| Error::Protocol("too many file descriptors in D-Bus message".into()))?;
        self.fds.push(owned);
        self.write_u32(idx);
        Ok(())
    }

    /// Writes a raw byte slice as a D-Bus `"ay"` byte array in O(1) without per-byte overhead.
    pub fn write_byte_array(&mut self, bytes: &[u8]) -> Result<()> {
        self.enter_depth(|enc| {
            if bytes.len() > MAX_ARRAY_LEN {
                return Err(Error::Protocol("D-Bus byte array exceeds 64 MiB limit".into()));
            }
            enc.write_u32(bytes.len() as u32);
            enc.buf.extend_from_slice(bytes);
            Ok(())
        })
    }

    /// Enters a nested container (struct, array, dict entry, variant) enforcing [`MAX_DEPTH`].
    fn enter_depth<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.depth >= MAX_DEPTH {
            return Err(Error::Protocol("D-Bus wire nesting exceeds maximum depth".into()));
        }
        self.depth += 1;
        let res = f(self);
        self.depth -= 1;
        res
    }

    /// Encodes a D-Bus struct or dict entry (always aligned to 8 bytes, no trailing padding).
    pub fn write_struct(&mut self, f: impl FnOnce(&mut Self) -> Result<()>) -> Result<()> {
        self.enter_depth(|enc| {
            enc.align(8);
            f(enc)
        })
    }

    /// Encodes a D-Bus array, aligning to `elem_align` immediately after the 4-byte length prefix
    /// even when the array is empty (per D-Bus v1 wire specification).
    pub fn write_array(
        &mut self,
        elem_align: usize,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        if !matches!(elem_align, 1 | 2 | 4 | 8) {
            return Err(Error::Protocol(format!("invalid D-Bus array alignment: {elem_align}")));
        }
        self.enter_depth(|enc| {
            enc.align(4);
            let len_pos = enc.buf.len();
            enc.buf.extend_from_slice(&[0u8; 4]);
            enc.align(elem_align);
            let data_start = enc.buf.len();
            f(enc)?;
            let byte_len = enc.buf.len() - data_start;
            if byte_len > MAX_ARRAY_LEN {
                return Err(Error::Protocol("D-Bus array exceeds 64 MiB limit".into()));
            }
            let len_bytes = if enc.big_endian {
                (byte_len as u32).to_be_bytes()
            } else {
                (byte_len as u32).to_le_bytes()
            };
            enc.buf[len_pos..len_pos + 4].copy_from_slice(&len_bytes);
            Ok(())
        })
    }

    /// Encodes a D-Bus variant: 1-byte-aligned signature, padded to `inner_sig.alignment()`, then payload.
    pub fn write_variant(
        &mut self,
        inner_sig: &Signature,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        self.write_variant_str(inner_sig.as_str(), f)
    }

    /// Encodes a D-Bus variant from a borrowed signature slice without allocating a [`Signature`].
    pub(crate) fn write_variant_str(
        &mut self,
        inner_sig: &str,
        f: impl FnOnce(&mut Self) -> Result<()>,
    ) -> Result<()> {
        validate_single_complete_type(inner_sig)?;
        let align = inner_sig
            .as_bytes()
            .first()
            .and_then(|&b| type_alignment(b).ok())
            .unwrap_or(1);
        self.enter_depth(|enc| {
            enc.write_signature_str(inner_sig)?;
            enc.align(align);
            f(enc)
        })
    }

    /// Encodes a [`Value`] payload without an outer variant signature header.
    pub(crate) fn write_value_raw(&mut self, value: &Value) -> Result<()> {
        match value {
            Value::U8(v) => self.write_u8(*v),
            Value::Bool(v) => self.write_bool(*v),
            Value::I16(v) => self.write_i16(*v),
            Value::U16(v) => self.write_u16(*v),
            Value::I32(v) => self.write_i32(*v),
            Value::U32(v) => self.write_u32(*v),
            Value::I64(v) => self.write_i64(*v),
            Value::U64(v) => self.write_u64(*v),
            Value::F64(v) => self.write_f64(*v),
            Value::Str(v) => self.write_str(v)?,
            Value::ObjectPath(v) => self.write_object_path(v)?,
            Value::Signature(v) => self.write_signature(v)?,
            Value::Bytes(v) => self.write_byte_array(v)?,
            Value::Array(elem_sig, items) => {
                validate_single_complete_type(elem_sig.as_str())?;
                let elem_align = elem_sig.alignment();
                let is_variant_elem = elem_sig.as_str() == "v";
                self.write_array(elem_align, |enc| {
                    for item in items {
                        if is_variant_elem {
                            item.encode(enc)?;
                        } else {
                            item.check_matches_signature(elem_sig.as_str(), enc.depth)?;
                            enc.write_value_raw(item)?;
                        }
                    }
                    Ok(())
                })?;
            }
            Value::Struct(fields) => {
                if fields.is_empty() {
                    return Err(Error::Protocol("cannot encode empty D-Bus struct".into()));
                }
                self.write_struct(|enc| {
                    for field in fields {
                        enc.write_value_raw(field)?;
                    }
                    Ok(())
                })?;
            }
            Value::Dict(k_sig, v_sig, entries) => {
                validate_basic_dict_key(k_sig.as_str())?;
                validate_single_complete_type(v_sig.as_str())?;
                let is_variant_val = v_sig.as_str() == "v";
                self.write_array(8, |enc| {
                    for (k, v) in entries {
                        enc.write_struct(|enc| {
                            k.check_matches_signature(k_sig.as_str(), enc.depth)?;
                            enc.write_value_raw(k)?;
                            if is_variant_val {
                                v.encode(enc)
                            } else {
                                v.check_matches_signature(v_sig.as_str(), enc.depth)?;
                                enc.write_value_raw(v)
                            }
                        })?;
                    }
                    Ok(())
                })?;
            }
            Value::Variant(inner) => inner.encode(self)?,
            #[cfg(unix)]
            Value::Fd(fd) => self.write_fd(fd.as_fd())?,
        }
        Ok(())
    }
}

/// Marshaled D-Bus message body with its wire signature and attached file descriptors.
pub struct EncodedBody {
    pub signature: Signature,
    pub bytes: Vec<u8>,
    #[cfg(unix)]
    pub fds: Vec<OwnedFd>,
    pub(crate) zeroize: bool,
}

impl Drop for EncodedBody {
    fn drop(&mut self) {
        if self.zeroize {
            wipe_bytes(&mut self.bytes);
        }
    }
}

impl EncodedBody {
    pub fn empty() -> Self {
        Self {
            signature: Signature::empty(),
            bytes: Vec::new(),
            #[cfg(unix)]
            fds: Vec::new(),
            zeroize: false,
        }
    }

    pub fn encode<B: EncodeBody>(body: &B) -> Result<Self> {
        Self::encode_inner(body, false)
    }

    pub fn encode_sensitive<B: EncodeBody>(body: &B) -> Result<Self> {
        Self::encode_inner(body, true)
    }

    fn encode_inner<B: EncodeBody>(body: &B, zeroize: bool) -> Result<Self> {
        let mut enc = if zeroize { Encoder::new_sensitive() } else { Encoder::new() };
        body.encode_body(&mut enc)?;
        #[cfg(unix)]
        let (bytes, fds) = enc.into_parts();
        #[cfg(not(unix))]
        let bytes = enc.into_bytes();
        Ok(Self {
            signature: B::body_signature(),
            bytes,
            #[cfg(unix)]
            fds,
            zeroize,
        })
    }
}

/// One single complete D-Bus type (`u32` -> `"u"`, `(A, B)` -> `"(AB)"`, `Vec<T>` -> `"aT"`).
pub trait DbusEncode {
    fn write_signature(out: &mut String);
    fn alignment() -> usize;
    fn encode(&self, enc: &mut Encoder) -> Result<()>;

    /// Fast-path hook overridden by `u8` so `&[u8]` and `Vec<u8>` memcpy `"ay"` in O(1).
    fn encode_slice_fast(_slice: &[Self], _enc: &mut Encoder) -> Option<Result<()>>
    where
        Self: Sized,
    {
        None
    }
}

impl<T: DbusEncode + ?Sized> DbusEncode for &T {
    fn write_signature(out: &mut String) { T::write_signature(out); }
    fn alignment() -> usize { T::alignment() }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { (**self).encode(enc) }
}

impl DbusEncode for u8 {
    fn write_signature(out: &mut String) { out.push('y'); }
    fn alignment() -> usize { 1 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_u8(*self); Ok(()) }
    fn encode_slice_fast(slice: &[Self], enc: &mut Encoder) -> Option<Result<()>> {
        Some(enc.write_byte_array(slice))
    }
}

impl DbusEncode for bool {
    fn write_signature(out: &mut String) { out.push('b'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_bool(*self); Ok(()) }
}

impl DbusEncode for i16 {
    fn write_signature(out: &mut String) { out.push('n'); }
    fn alignment() -> usize { 2 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_i16(*self); Ok(()) }
}

impl DbusEncode for u16 {
    fn write_signature(out: &mut String) { out.push('q'); }
    fn alignment() -> usize { 2 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_u16(*self); Ok(()) }
}

impl DbusEncode for i32 {
    fn write_signature(out: &mut String) { out.push('i'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_i32(*self); Ok(()) }
}

impl DbusEncode for u32 {
    fn write_signature(out: &mut String) { out.push('u'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_u32(*self); Ok(()) }
}

impl DbusEncode for i64 {
    fn write_signature(out: &mut String) { out.push('x'); }
    fn alignment() -> usize { 8 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_i64(*self); Ok(()) }
}

impl DbusEncode for u64 {
    fn write_signature(out: &mut String) { out.push('t'); }
    fn alignment() -> usize { 8 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_u64(*self); Ok(()) }
}

impl DbusEncode for f64 {
    fn write_signature(out: &mut String) { out.push('d'); }
    fn alignment() -> usize { 8 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_f64(*self); Ok(()) }
}

impl DbusEncode for str {
    fn write_signature(out: &mut String) { out.push('s'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_str(self) }
}

impl DbusEncode for String {
    fn write_signature(out: &mut String) { out.push('s'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_str(self) }
}

impl DbusEncode for Cow<'_, str> {
    fn write_signature(out: &mut String) { out.push('s'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_str(self) }
}

impl DbusEncode for ObjectPath {
    fn write_signature(out: &mut String) { out.push('o'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_object_path(self) }
}

impl DbusEncode for Signature {
    fn write_signature(out: &mut String) { out.push('g'); }
    fn alignment() -> usize { 1 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_signature(self) }
}

impl DbusEncode for Value {
    fn write_signature(out: &mut String) { out.push('v'); }
    fn alignment() -> usize { 1 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> {
        let sig = self.value_signature()?;
        enc.write_variant(&sig, |enc| enc.write_value_raw(self))
    }
}

#[cfg(unix)]
impl DbusEncode for Fd {
    fn write_signature(out: &mut String) { out.push('h'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_fd(self.as_fd()) }
}

#[cfg(unix)]
impl DbusEncode for BorrowedFd<'_> {
    fn write_signature(out: &mut String) { out.push('h'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_fd(*self) }
}

#[cfg(unix)]
impl DbusEncode for OwnedFd {
    fn write_signature(out: &mut String) { out.push('h'); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { enc.write_fd(self.as_fd()) }
}

impl<T: DbusEncode> DbusEncode for [T] {
    fn write_signature(out: &mut String) {
        out.push('a');
        T::write_signature(out);
    }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> {
        if let Some(res) = T::encode_slice_fast(self, enc) {
            return res;
        }
        enc.write_array(T::alignment(), |enc| {
            for item in self {
                item.encode(enc)?;
            }
            Ok(())
        })
    }
}

impl<T: DbusEncode> DbusEncode for Vec<T> {
    fn write_signature(out: &mut String) { <[T]>::write_signature(out); }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> { self.as_slice().encode(enc) }
}

impl<K: DbusEncode, V: DbusEncode, S: BuildHasher> DbusEncode for HashMap<K, V, S> {
    fn write_signature(out: &mut String) {
        out.push_str("a{");
        K::write_signature(out);
        V::write_signature(out);
        out.push('}');
    }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> {
        let mut key_sig = String::new();
        K::write_signature(&mut key_sig);
        validate_basic_dict_key(&key_sig)?;
        enc.write_array(8, |enc| {
            for (k, v) in self {
                enc.write_struct(|enc| {
                    k.encode(enc)?;
                    v.encode(enc)
                })?;
            }
            Ok(())
        })
    }
}

impl<K: DbusEncode, V: DbusEncode> DbusEncode for BTreeMap<K, V> {
    fn write_signature(out: &mut String) {
        out.push_str("a{");
        K::write_signature(out);
        V::write_signature(out);
        out.push('}');
    }
    fn alignment() -> usize { 4 }
    fn encode(&self, enc: &mut Encoder) -> Result<()> {
        let mut key_sig = String::new();
        K::write_signature(&mut key_sig);
        validate_basic_dict_key(&key_sig)?;
        enc.write_array(8, |enc| {
            for (k, v) in self {
                enc.write_struct(|enc| {
                    k.encode(enc)?;
                    v.encode(enc)
                })?;
            }
            Ok(())
        })
    }
}

macro_rules! impl_struct_tuple_encode {
    ($(($($idx:tt : $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: DbusEncode),+> DbusEncode for ($($T,)+) {
                fn write_signature(out: &mut String) {
                    out.push('(');
                    $( $T::write_signature(out); )+
                    out.push(')');
                }
                fn alignment() -> usize { 8 }
                fn encode(&self, enc: &mut Encoder) -> Result<()> {
                    enc.write_struct(|enc| {
                        $( self.$idx.encode(enc)?; )+
                        Ok(())
                    })
                }
            }
        )+
    };
}

impl_struct_tuple_encode!(
    (0: A, 1: B),
    (0: A, 1: B, 2: C),
    (0: A, 1: B, 2: C, 3: D),
    (0: A, 1: B, 2: C, 3: D, 4: E),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F, 6: G),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F, 6: G, 7: H),
);

/// Top-level D-Bus message body (0..=8 concatenated arguments, with NO outer struct wrapper).
pub trait EncodeBody {
    fn body_signature() -> Signature;
    fn encode_body(&self, enc: &mut Encoder) -> Result<()>;
}

impl EncodeBody for () {
    fn body_signature() -> Signature { Signature::empty() }
    fn encode_body(&self, _enc: &mut Encoder) -> Result<()> { Ok(()) }
}

macro_rules! impl_encode_body_tuples {
    ($(($($idx:tt : $T:ident),+)),+ $(,)?) => {
        $(
            impl<$($T: DbusEncode),+> EncodeBody for ($($T,)+) {
                fn body_signature() -> Signature {
                    let mut sig = String::new();
                    $( $T::write_signature(&mut sig); )+
                    Signature::new(sig).expect("DbusEncode produced invalid body signature")
                }
                fn encode_body(&self, enc: &mut Encoder) -> Result<()> {
                    let mut sig = String::new();
                    $( $T::write_signature(&mut sig); )+
                    let _ = Signature::new(sig)?;
                    $( self.$idx.encode(enc)?; )+
                    Ok(())
                }
            }
        )+
    };
}

impl_encode_body_tuples!(
    (0: A),
    (0: A, 1: B),
    (0: A, 1: B, 2: C),
    (0: A, 1: B, 2: C, 3: D),
    (0: A, 1: B, 2: C, 3: D, 4: E),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F, 6: G),
    (0: A, 1: B, 2: C, 3: D, 4: E, 5: F, 6: G, 7: H),
);