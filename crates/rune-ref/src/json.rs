//! `rune-json` encoders and decoders for `rune-ref` report and replay types, preserving exact field
//! order, shortest `f32` formatting matching `serde_json` (`zmij`), duplicate-key rejection,
//! positional array decoding, streaming `JsonSink` output, and wire layout with zero `serde`
//! dependencies.

use std::fmt;
use std::io::{Cursor, Write as _};

use rune_json::{JsonError, JsonSink, Node, ParseOptions, parse_with, write_escaped_str};

use crate::{
    Atlas, Difference, PixelAttribution, PixelBlame, PixelContribution, Primitive, Scene,
    UnsupportedHit, UnsupportedReason,
};

/// Error returned when encoding or decoding `rune-ref` JSON values.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Error(String);

impl Error {
    fn msg(message: impl Into<String>) -> Self {
        Self(message.into())
    }

    fn missing_field(field: &str) -> Self {
        Self(format!("missing field `{field}`"))
    }

    fn duplicate_field(field: &str) -> Self {
        Self(format!("duplicate field `{field}`"))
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

mod sealed {
    pub trait Sealed {}
}

/// Sealed trait implemented by `rune-ref` types that encode to JSON.
pub trait ToJson: sealed::Sealed {
    #[doc(hidden)]
    fn write_json_sink(&self, sink: &mut dyn JsonSink, pretty: bool) -> Result<(), Error>;
}

/// Sealed trait implemented by `rune-ref` types that decode from JSON.
pub trait FromJson: sealed::Sealed + Sized {
    #[doc(hidden)]
    fn decode_json_str(input: &str) -> Result<Self, Error>;
}

/// Streams `value` as compact UTF-8 JSON into `sink`.
pub fn to_sink<T: ToJson, S: JsonSink>(sink: &mut S, value: &T) -> Result<(), Error> {
    value.write_json_sink(sink, false)
}

/// Streams `value` as pretty-printed UTF-8 JSON (two-space indent) into `sink`.
pub fn to_sink_pretty<T: ToJson, S: JsonSink>(sink: &mut S, value: &T) -> Result<(), Error> {
    value.write_json_sink(sink, true)
}

/// Serializes `value` as compact UTF-8 JSON.
pub fn to_string<T: ToJson>(value: &T) -> Result<String, Error> {
    let mut out = String::new();
    to_sink(&mut out, value)?;
    Ok(out)
}

/// Serializes `value` as pretty-printed UTF-8 JSON (two-space indent).
pub fn to_string_pretty<T: ToJson>(value: &T) -> Result<String, Error> {
    let mut out = String::new();
    to_sink_pretty(&mut out, value)?;
    Ok(out)
}

/// Serializes `value` as pretty-printed UTF-8 JSON bytes (two-space indent).
pub fn to_vec_pretty<T: ToJson>(value: &T) -> Result<Vec<u8>, Error> {
    let mut out = Vec::new();
    to_sink_pretty(&mut out, value)?;
    Ok(out)
}

/// Parses `input` as JSON (rejecting duplicate object keys) and decodes `T`.
pub fn from_str<T: FromJson>(input: &str) -> Result<T, Error> {
    T::decode_json_str(input)
}

/// Parses UTF-8 `input` bytes as JSON (rejecting duplicate object keys) and decodes `T`.
pub fn from_slice<T: FromJson>(input: &[u8]) -> Result<T, Error> {
    let text =
        std::str::from_utf8(input).map_err(|e| Error::msg(format!("invalid UTF-8: {e}")))?;
    from_str(text)
}

/// Zero padding table covering the leading/trailing zeros needed for `f32` fixed-point output in
/// `-6..=12` (at most 12 trailing zeros for `1e12`).
const FIXED_ZEROS: &str = "0000000000000000";

/// Maximum container nesting tracked inline by [`Writer`] (all `rune-ref` schemas nest <= 4 deep).
const MAX_WRITER_DEPTH: usize = 16;

#[derive(Clone, Copy, Eq, PartialEq)]
enum Container {
    Array,
    Object,
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum WriterState {
    Root,
    ArrayFirst,
    ArrayNext,
    ObjectFirst,
    ObjectNext,
    ObjectValue,
    Done,
}

/// Streaming RFC 8259 JSON writer over any [`JsonSink`], delegating string escaping to
/// [`rune_json::write_escaped_str`] while formatting `f32` with `serde_json` (`zmij`)'s
/// `-6..=12` fixed-notation exponent range (since `rune_json::JsonWriter::f64` uses `1e-4..1e20`).
struct Writer<'a> {
    out: &'a mut dyn JsonSink,
    pretty: bool,
    state: WriterState,
    stack: [Container; MAX_WRITER_DEPTH],
    depth: usize,
}

impl<'a> Writer<'a> {
    fn new(out: &'a mut dyn JsonSink, pretty: bool) -> Self {
        Self {
            out,
            pretty,
            state: WriterState::Root,
            stack: [Container::Array; MAX_WRITER_DEPTH],
            depth: 0,
        }
    }

    fn null(&mut self) -> Result<(), Error> {
        self.before_value()?;
        self.out.push_str("null");
        self.finish_value();
        Ok(())
    }

    fn bool(&mut self, value: bool) -> Result<(), Error> {
        self.before_value()?;
        self.out.push_str(if value { "true" } else { "false" });
        self.finish_value();
        Ok(())
    }

    fn u64(&mut self, value: u64) -> Result<(), Error> {
        self.before_value()?;
        self.write_u64(value);
        self.finish_value();
        Ok(())
    }

    fn f32(&mut self, value: f32) -> Result<(), Error> {
        if !value.is_finite() {
            return Err(Error::msg(
                "cannot serialize non-finite float (NaN or infinity)",
            ));
        }
        self.before_value()?;
        self.write_finite_f32(value);
        self.finish_value();
        Ok(())
    }

    fn str(&mut self, value: &str) -> Result<(), Error> {
        self.before_value()?;
        write_escaped_str(self.out, value);
        self.finish_value();
        Ok(())
    }

    fn begin_array(&mut self) -> Result<(), Error> {
        if self.depth == self.stack.len() {
            return Err(Error::msg("JSON nesting depth exceeded"));
        }
        self.before_value()?;
        self.out.push_char('[');
        self.stack[self.depth] = Container::Array;
        self.depth += 1;
        self.state = WriterState::ArrayFirst;
        Ok(())
    }

    fn end_array(&mut self) -> Result<(), Error> {
        let nonempty = match self.state {
            WriterState::ArrayFirst => false,
            WriterState::ArrayNext => true,
            _ => return Err(Error::msg("invalid JSON writer state")),
        };
        self.pop_container(Container::Array)?;
        if nonempty {
            self.write_newline_indent();
        }
        self.out.push_char(']');
        self.finish_value();
        Ok(())
    }

    fn begin_object(&mut self) -> Result<(), Error> {
        if self.depth == self.stack.len() {
            return Err(Error::msg("JSON nesting depth exceeded"));
        }
        self.before_value()?;
        self.out.push_char('{');
        self.stack[self.depth] = Container::Object;
        self.depth += 1;
        self.state = WriterState::ObjectFirst;
        Ok(())
    }

    fn key(&mut self, key: &str) -> Result<(), Error> {
        match self.state {
            WriterState::ObjectFirst => {}
            WriterState::ObjectNext => self.out.push_char(','),
            _ => return Err(Error::msg("invalid JSON writer state")),
        }
        self.write_newline_indent();
        write_escaped_str(self.out, key);
        self.out.push_str(if self.pretty { ": " } else { ":" });
        self.state = WriterState::ObjectValue;
        Ok(())
    }

    fn end_object(&mut self) -> Result<(), Error> {
        let nonempty = match self.state {
            WriterState::ObjectFirst => false,
            WriterState::ObjectNext => true,
            _ => return Err(Error::msg("invalid JSON writer state")),
        };
        self.pop_container(Container::Object)?;
        if nonempty {
            self.write_newline_indent();
        }
        self.out.push_char('}');
        self.finish_value();
        Ok(())
    }

    fn finish(self) -> Result<(), Error> {
        if self.state == WriterState::Done {
            Ok(())
        } else {
            Err(Error::msg("invalid JSON writer state"))
        }
    }

    fn pop_container(&mut self, expected: Container) -> Result<(), Error> {
        let Some(idx) = self.depth.checked_sub(1) else {
            return Err(Error::msg("invalid JSON writer state"));
        };
        if self.stack[idx] != expected {
            return Err(Error::msg("invalid JSON writer state"));
        }
        self.depth = idx;
        Ok(())
    }

    fn before_value(&mut self) -> Result<(), Error> {
        match self.state {
            WriterState::Root | WriterState::ObjectValue => Ok(()),
            WriterState::ArrayFirst => {
                self.write_newline_indent();
                Ok(())
            }
            WriterState::ArrayNext => {
                self.out.push_char(',');
                self.write_newline_indent();
                Ok(())
            }
            WriterState::ObjectFirst | WriterState::ObjectNext | WriterState::Done => {
                Err(Error::msg("invalid JSON writer state"))
            }
        }
    }

    fn finish_value(&mut self) {
        self.state = match self.depth.checked_sub(1).map(|i| self.stack[i]) {
            None => WriterState::Done,
            Some(Container::Array) => WriterState::ArrayNext,
            Some(Container::Object) => WriterState::ObjectNext,
        };
    }

    fn write_newline_indent(&mut self) {
        if self.pretty {
            self.out.push_char('\n');
            for _ in 0..self.depth {
                self.out.push_str("  ");
            }
        }
    }

    fn write_u64(&mut self, mut value: u64) {
        if value == 0 {
            self.out.push_char('0');
            return;
        }
        let mut buf = [0u8; 20];
        let mut idx = buf.len();
        while value > 0 {
            idx -= 1;
            buf[idx] = b'0' + (value % 10) as u8;
            value /= 10;
        }
        self.out
            .push_str(std::str::from_utf8(&buf[idx..]).expect("ASCII decimal digits"));
    }

    /// Formats a finite `f32` using Rust's shortest round-trip decimal digits and `serde_json`
    /// (`zmij`)'s `f32` fixed-notation exponent range (`-6..=12`): `0.0` / `-0.0` for zeros, fixed
    /// decimal with trailing `.0` on whole numbers when `-6 <= exp <= 12`, and `e+` / `e-` scientific
    /// notation outside that range.
    fn write_finite_f32(&mut self, value: f32) {
        if value == 0.0 {
            self.out
                .push_str(if value.is_sign_negative() { "-0.0" } else { "0.0" });
            return;
        }
        if value.is_sign_negative() {
            self.out.push_char('-');
        }
        let abs = value.abs();
        let mut raw = [0u8; 24];
        let mut cursor = Cursor::new(&mut raw[..]);
        write!(cursor, "{abs:e}")
            .expect("finite positive f32 scientific notation fits in 24 bytes");
        let len = cursor.position() as usize;
        let sci = std::str::from_utf8(&raw[..len]).expect("ASCII float digits");
        let (mantissa, exp_str) = sci.split_once('e').expect("LowerExp always emits 'e'");
        let exp: i32 = exp_str
            .parse()
            .expect("LowerExp emits a signed integer exponent");

        if !(-6..=12).contains(&exp) {
            if exp > 0 {
                self.out.push_str(mantissa);
                self.out.push_str("e+");
                self.out.push_str(exp_str);
            } else {
                self.out.push_str(sci);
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
            self.out.push_str("0.");
            self.out.push_str(&FIXED_ZEROS[..zeros]);
            self.out.push_str(digits_str);
        } else {
            let int_digits = (exp + 1) as usize;
            if digit_len <= int_digits {
                self.out.push_str(digits_str);
                self.out.push_str(&FIXED_ZEROS[..int_digits - digit_len]);
                self.out.push_str(".0");
            } else {
                self.out.push_str(&digits_str[..int_digits]);
                self.out.push_char('.');
                self.out.push_str(&digits_str[int_digits..]);
            }
        }
    }
}

trait Encode {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error>;
}

trait Decode: Sized {
    fn decode(node: Node<'_>) -> Result<Self, Error>;
}

fn encode_sink(value: &dyn Encode, sink: &mut dyn JsonSink, pretty: bool) -> Result<(), Error> {
    let mut writer = Writer::new(sink, pretty);
    value.encode(&mut writer)?;
    writer.finish()
}

fn decode_str<T: Decode>(input: &str) -> Result<T, Error> {
    let opts = ParseOptions {
        reject_duplicate_keys: true,
        ..ParseOptions::new()
    };
    let doc = parse_with(input, opts)?;
    T::decode(doc.root())
}

impl Encode for bool {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.bool(*self)
    }
}

impl Encode for u8 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(u64::from(*self))
    }
}

impl Encode for u32 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(u64::from(*self))
    }
}

impl Encode for usize {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.u64(*self as u64)
    }
}

impl Encode for f32 {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.f32(*self)
    }
}

impl Encode for String {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.str(self)
    }
}

impl<T: Encode, const N: usize> Encode for [T; N] {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.begin_array()?;
        for item in self {
            item.encode(w)?;
        }
        w.end_array()
    }
}

impl<T: Encode> Encode for Vec<T> {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        w.begin_array()?;
        for item in self {
            item.encode(w)?;
        }
        w.end_array()
    }
}

impl<T: Encode> Encode for Option<T> {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Some(value) => value.encode(w),
            None => w.null(),
        }
    }
}

impl Decode for u8 {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_u64()
            .and_then(|v| u8::try_from(v).ok())
            .ok_or_else(|| Error::msg("expected u8 integer"))
    }
}

impl Decode for u32 {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        node.as_u64()
            .and_then(|v| u32::try_from(v).ok())
            .ok_or_else(|| Error::msg("expected u32 integer"))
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

macro_rules! impl_encode_struct {
    ($ty:ident, [$($field:ident),+ $(,)?], [$($opt:ident),* $(,)?]) => {
        impl sealed::Sealed for $ty {}

        impl ToJson for $ty {
            fn write_json_sink(&self, sink: &mut dyn JsonSink, pretty: bool) -> Result<(), Error> {
                encode_sink(self, sink, pretty)
            }
        }

        impl Encode for $ty {
            fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
                w.begin_object()?;
                $(
                    w.key(stringify!($field))?;
                    self.$field.encode(w)?;
                )+
                $(
                    if let Some(ref value) = self.$opt {
                        w.key(stringify!($opt))?;
                        value.encode(w)?;
                    }
                )*
                w.end_object()
            }
        }
    };
}

macro_rules! impl_decode_struct {
    (
        $ty:ident,
        $expecting:literal,
        [$($req:ident : $rty:ty),+ $(,)?],
        [$($opt:ident : $oty:ty),* $(,)?]
    ) => {
        impl FromJson for $ty {
            fn decode_json_str(input: &str) -> Result<Self, Error> {
                decode_str(input)
            }
        }

        impl Decode for $ty {
            fn decode(node: Node<'_>) -> Result<Self, Error> {
                if let Some(mut seq) = node.iter_array() {
                    let value = Self {
                        $(
                            $req: <$rty as Decode>::decode(
                                seq.next()
                                    .ok_or_else(|| Error::missing_field(stringify!($req)))?,
                            )?,
                        )+
                        $(
                            $opt: match seq.next() {
                                Some(item) => <$oty as Decode>::decode(item)?,
                                None => Default::default(),
                            },
                        )*
                    };
                    if seq.next().is_some() {
                        return Err(Error::msg(concat!("trailing elements in ", $expecting)));
                    }
                    return Ok(value);
                }
                let Some(map) = node.iter_object() else {
                    return Err(Error::msg(concat!("expected ", $expecting)));
                };
                $(let mut $req: Option<$rty> = None;)+
                $(let mut $opt: Option<$oty> = None;)*
                for (key, value) in map {
                    match key {
                        $(
                            stringify!($req) => {
                                if $req.is_some() {
                                    return Err(Error::duplicate_field(stringify!($req)));
                                }
                                $req = Some(<$rty as Decode>::decode(value)?);
                            }
                        )+
                        $(
                            stringify!($opt) => {
                                if $opt.is_some() {
                                    return Err(Error::duplicate_field(stringify!($opt)));
                                }
                                $opt = Some(<$oty as Decode>::decode(value)?);
                            }
                        )*
                        _ => {}
                    }
                }
                Ok(Self {
                    $($req: $req.ok_or_else(|| Error::missing_field(stringify!($req)))?,)+
                    $($opt: $opt.unwrap_or_default(),)*
                })
            }
        }
    };
}

impl_encode_struct!(
    Primitive,
    [node, source, rect, radii, fill, border, params, uv, clip, fade],
    [fade_origin, turn, clip_radii]
);

impl_decode_struct!(
    Primitive,
    "struct Primitive",
    [
        node: u32,
        source: String,
        rect: [f32; 4],
        radii: [f32; 4],
        fill: [f32; 4],
        border: [f32; 4],
        params: [f32; 4],
        uv: [f32; 4],
        clip: [f32; 4],
        fade: [f32; 4],
    ],
    [
        fade_origin: Option<[f32; 4]>,
        turn: Option<[f32; 3]>,
        clip_radii: Option<[f32; 4]>,
    ]
);

impl_encode_struct!(Atlas, [width, height, data], []);
impl_decode_struct!(
    Atlas,
    "struct Atlas",
    [width: u32, height: u32, data: Vec<u8>],
    []
);

impl_encode_struct!(Scene, [width, height, clear, primitives, atlas], []);
impl_decode_struct!(
    Scene,
    "struct Scene",
    [
        width: u32,
        height: u32,
        clear: [f32; 4],
        primitives: Vec<Primitive>,
        atlas: Atlas,
    ],
    []
);

impl sealed::Sealed for UnsupportedReason {}

impl ToJson for UnsupportedReason {
    fn write_json_sink(&self, sink: &mut dyn JsonSink, pretty: bool) -> Result<(), Error> {
        encode_sink(self, sink, pretty)
    }
}

impl Encode for UnsupportedReason {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        let name = match self {
            Self::Image => "image",
            Self::BackdropBlur => "backdrop_blur",
            Self::LayerBlur => "layer_blur",
            Self::CustomShader => "custom_shader",
            Self::IsolatedLayer => "isolated_layer",
            Self::TransformedLayer => "transformed_layer",
            Self::ConicGradient => "conic_gradient",
            Self::InvalidAtlas => "invalid_atlas",
            Self::LayerDepthExceeded => "layer_depth_exceeded",
            Self::UnbalancedLayer => "unbalanced_layer",
            Self::NonFinitePrimitive => "non_finite_primitive",
            Self::UnknownKind => "unknown_kind",
        };
        w.str(name)
    }
}

impl_encode_struct!(
    UnsupportedHit,
    [index, node, source, kind, reason],
    []
);

impl_encode_struct!(
    PixelContribution,
    [index, node, source, kind, premul_rgba, alpha, opaque],
    []
);

impl_encode_struct!(
    PixelAttribution,
    [
        x,
        y,
        in_bounds,
        complete,
        resolved_rgba,
        last_contributor,
        translucent_top,
        total_contributors,
        contributors,
        contributors_truncated,
        dropped_contributors,
        unsupported,
        total_unsupported,
        unsupported_truncated,
    ],
    []
);

impl_encode_struct!(Difference, [max_channel, outlier_pixels, first], []);

impl_encode_struct!(PixelBlame, [x, y, expected, actual, node, source], []);

#[cfg(test)]
#[path = "json_tests.rs"]
mod tests;
