//! Manual `serde` implementations for `rune-ref` report and replay types so the crate builds
//! without `serde_derive` while preserving exact field order, `f32` formatting, and wire layout.

use std::borrow::Cow;
use std::fmt;

use serde::de::{self, MapAccess, SeqAccess, Visitor};

struct FieldKey<'de>(Cow<'de, str>);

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
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::{
    Atlas, Difference, PixelAttribution, PixelBlame, PixelContribution, Primitive, Scene,
    UnsupportedHit, UnsupportedReason,
};

macro_rules! impl_serialize_struct {
    ($ty:ident, $name:literal, [$($field:ident),+ $(,)?], [$($opt:ident),* $(,)?]) => {
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let len = 0usize $(+ { let _ = stringify!($field); 1 })+ $(+ usize::from(self.$opt.is_some()))*;
                let mut state = serializer.serialize_struct($name, len)?;
                $(state.serialize_field(stringify!($field), &self.$field)?;)+
                $(
                    if let Some(ref value) = self.$opt {
                        state.serialize_field(stringify!($opt), value)?;
                    }
                )*
                state.end()
            }
        }
    };
}

macro_rules! impl_deserialize_struct {
    (
        $ty:ident,
        $name:literal,
        $expecting:literal,
        [$($req:ident : $rty:ty),+ $(,)?],
        [$($opt:ident : $oty:ty),* $(,)?]
    ) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct StructVisitor;

                impl<'de> Visitor<'de> for StructVisitor {
                    type Value = $ty;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str($expecting)
                    }

                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<$ty, A::Error> {
                        Ok($ty {
                            $(
                                $req: seq
                                    .next_element()?
                                    .ok_or_else(|| de::Error::missing_field(stringify!($req)))?,
                            )+
                            $(
                                $opt: seq.next_element()?.unwrap_or_default(),
                            )*
                        })
                    }

                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<$ty, A::Error> {
                        $(let mut $req: Option<$rty> = None;)+
                        $(let mut $opt: Option<$oty> = None;)*
                        while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                            match key.0.as_ref() {
                                $(
                                    stringify!($req) => {
                                        if $req.is_some() {
                                            return Err(de::Error::duplicate_field(stringify!($req)));
                                        }
                                        $req = Some(map.next_value()?);
                                    }
                                )+
                                $(
                                    stringify!($opt) => {
                                        if $opt.is_some() {
                                            return Err(de::Error::duplicate_field(stringify!($opt)));
                                        }
                                        $opt = Some(map.next_value()?);
                                    }
                                )*
                                _ => {
                                    let _ = map.next_value::<de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok($ty {
                            $($req: $req.ok_or_else(|| de::Error::missing_field(stringify!($req)))?,)+
                            $($opt: $opt.unwrap_or_default(),)*
                        })
                    }
                }

                const FIELDS: &[&str] = &[$(stringify!($req),)+ $(stringify!($opt),)*];
                deserializer.deserialize_struct($name, FIELDS, StructVisitor)
            }
        }
    };
}

impl_serialize_struct!(
    Primitive,
    "Primitive",
    [node, source, rect, radii, fill, border, params, uv, clip, fade],
    [fade_origin, turn, clip_radii]
);

impl_deserialize_struct!(
    Primitive,
    "Primitive",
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

impl_serialize_struct!(Atlas, "Atlas", [width, height, data], []);
impl_deserialize_struct!(
    Atlas,
    "Atlas",
    "struct Atlas",
    [width: u32, height: u32, data: Vec<u8>],
    []
);

impl_serialize_struct!(Scene, "Scene", [width, height, clear, primitives, atlas], []);
impl_deserialize_struct!(
    Scene,
    "Scene",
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

impl Serialize for UnsupportedReason {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let (index, name) = match self {
            Self::Image => (0, "image"),
            Self::BackdropBlur => (1, "backdrop_blur"),
            Self::LayerBlur => (2, "layer_blur"),
            Self::CustomShader => (3, "custom_shader"),
            Self::IsolatedLayer => (4, "isolated_layer"),
            Self::TransformedLayer => (5, "transformed_layer"),
            Self::ConicGradient => (6, "conic_gradient"),
            Self::InvalidAtlas => (7, "invalid_atlas"),
            Self::LayerDepthExceeded => (8, "layer_depth_exceeded"),
            Self::UnbalancedLayer => (9, "unbalanced_layer"),
            Self::NonFinitePrimitive => (10, "non_finite_primitive"),
            Self::UnknownKind => (11, "unknown_kind"),
        };
        serializer.serialize_unit_variant("UnsupportedReason", index, name)
    }
}

impl_serialize_struct!(
    UnsupportedHit,
    "UnsupportedHit",
    [index, node, source, kind, reason],
    []
);

impl_serialize_struct!(
    PixelContribution,
    "PixelContribution",
    [index, node, source, kind, premul_rgba, alpha, opaque],
    []
);

impl_serialize_struct!(
    PixelAttribution,
    "PixelAttribution",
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

impl_serialize_struct!(
    Difference,
    "Difference",
    [max_channel, outlier_pixels, first],
    []
);

impl_serialize_struct!(
    PixelBlame,
    "PixelBlame",
    [x, y, expected, actual, node, source],
    []
);

#[cfg(test)]
#[path = "json_tests.rs"]
mod tests;