//! Manual `serde` implementations for [`NodeProps`] and [`PropsPatch`].

use std::fmt;

use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use super::FieldKey;
use crate::props::{NodeProps, PropChange, PropsPatch};
use crate::types::{
    ClipMode, ColorSpec, CursorKind, InputModeKind, ItemsAlign, Justify, RoleKind, ScrollMode,
    TextAlign,
};

macro_rules! impl_default_struct_serde {
    ($ty:ident, $name:literal, [$($field:ident : $fty:ty),+ $(,)?]) => {
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                const LEN: usize = 0 $(+ { let _ = stringify!($field); 1 })+;
                let mut state = serializer.serialize_struct($name, LEN)?;
                $(state.serialize_field(stringify!($field), &self.$field)?;)+
                state.end()
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct StructVisitor;

                impl<'de> Visitor<'de> for StructVisitor {
                    type Value = $ty;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str(concat!("struct ", $name))
                    }

                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<$ty, A::Error> {
                        Ok($ty {
                            $($field: seq.next_element()?.unwrap_or_default(),)+
                        })
                    }

                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<$ty, A::Error> {
                        $(let mut $field: Option<$fty> = None;)+
                        while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                            match key.0.as_ref() {
                                $(
                                    stringify!($field) => {
                                        if $field.is_some() {
                                            return Err(de::Error::duplicate_field(stringify!($field)));
                                        }
                                        $field = Some(map.next_value()?);
                                    }
                                )+
                                _ => {
                                    let _ = map.next_value::<de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok($ty {
                            $($field: $field.unwrap_or_default(),)+
                        })
                    }
                }

                const FIELDS: &[&str] = &[$(stringify!($field),)+];
                deserializer.deserialize_struct($name, FIELDS, StructVisitor)
            }
        }
    };
}

macro_rules! impl_props_patch_serde {
    ([$($field:ident : $fty:ty => $skip:path),+ $(,)?]) => {
        impl Serialize for PropsPatch {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                let len = 0usize $(+ usize::from(!$skip(&self.$field)))+;
                let mut state = serializer.serialize_struct("PropsPatch", len)?;
                $(
                    if !$skip(&self.$field) {
                        state.serialize_field(stringify!($field), &self.$field)?;
                    }
                )+
                state.end()
            }
        }

        impl<'de> Deserialize<'de> for PropsPatch {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct PatchVisitor;

                impl<'de> Visitor<'de> for PatchVisitor {
                    type Value = PropsPatch;

                    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                        f.write_str("struct PropsPatch")
                    }

                    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<PropsPatch, A::Error> {
                        Ok(PropsPatch {
                            $($field: seq.next_element()?.unwrap_or_default(),)+
                        })
                    }

                    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<PropsPatch, A::Error> {
                        $(let mut $field: Option<$fty> = None;)+
                        while let Some(key) = map.next_key::<FieldKey<'de>>()? {
                            match key.0.as_ref() {
                                $(
                                    stringify!($field) => {
                                        if $field.is_some() {
                                            return Err(de::Error::duplicate_field(stringify!($field)));
                                        }
                                        $field = Some(map.next_value()?);
                                    }
                                )+
                                _ => {
                                    let _ = map.next_value::<de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok(PropsPatch {
                            $($field: $field.unwrap_or_default(),)+
                        })
                    }
                }

                const FIELDS: &[&str] = &[$(stringify!($field),)+];
                deserializer.deserialize_struct("PropsPatch", FIELDS, PatchVisitor)
            }
        }
    };
}

impl_default_struct_serde!(
    NodeProps,
    "NodeProps",
    [
        w: Option<f32>,
        h: Option<f32>,
        w_full: bool,
        h_full: bool,
        w_fit: bool,
        h_fit: bool,
        w_frac: Option<f32>,
        h_frac: Option<f32>,
        min_w: Option<f32>,
        max_w: Option<f32>,
        min_h: Option<f32>,
        max_h: Option<f32>,
        grow: Option<f32>,
        shrink: Option<f32>,
        aspect_ratio: Option<f32>,
        pad: Option<f32>,
        px: Option<f32>,
        py: Option<f32>,
        pt: Option<f32>,
        pr: Option<f32>,
        pb: Option<f32>,
        pl: Option<f32>,
        mt: Option<f32>,
        mr: Option<f32>,
        mb: Option<f32>,
        ml: Option<f32>,
        gap: Option<f32>,
        flex_wrap: bool,
        align_items: Option<ItemsAlign>,
        justify: Option<Justify>,
        absolute: Option<[f32; 2]>,
        fill: Option<ColorSpec>,
        radius: Option<f32>,
        corners: Option<[f32; 4]>,
        border_width: Option<f32>,
        border_color: Option<ColorSpec>,
        opacity: Option<f32>,
        clip: Option<ClipMode>,
        cursor: Option<CursorKind>,
        scroll: Option<ScrollMode>,
        text: Option<String>,
        font_size: Option<f32>,
        font_weight: Option<f32>,
        line_height: Option<f32>,
        tracking: Option<f32>,
        mono: bool,
        italic: bool,
        color: Option<ColorSpec>,
        text_align: Option<TextAlign>,
        wrap_text: bool,
        truncate: bool,
        max_lines: Option<usize>,
        selectable: bool,
        value: Option<String>,
        ack_seq: Option<u64>,
        placeholder: Option<String>,
        placeholder_color: Option<ColorSpec>,
        caret_color: Option<ColorSpec>,
        selection_color: Option<ColorSpec>,
        single_line: bool,
        secure: bool,
        read_only: bool,
        max_len: Option<usize>,
        input_mode: Option<InputModeKind>,
        on_press: bool,
        on_double_press: bool,
        on_input: bool,
        on_submit: bool,
        on_focus: bool,
        on_hover: bool,
        want_rect: bool,
        focusable: Option<bool>,
        disabled: bool,
        label: Option<String>,
        role: Option<RoleKind>,
        test_id: Option<String>,
    ]
);

impl_props_patch_serde!([
    w: PropChange<f32> => PropChange::is_keep,
    h: PropChange<f32> => PropChange::is_keep,
    w_full: Option<bool> => Option::is_none,
    h_full: Option<bool> => Option::is_none,
    w_fit: Option<bool> => Option::is_none,
    h_fit: Option<bool> => Option::is_none,
    w_frac: PropChange<f32> => PropChange::is_keep,
    h_frac: PropChange<f32> => PropChange::is_keep,
    min_w: PropChange<f32> => PropChange::is_keep,
    max_w: PropChange<f32> => PropChange::is_keep,
    min_h: PropChange<f32> => PropChange::is_keep,
    max_h: PropChange<f32> => PropChange::is_keep,
    grow: PropChange<f32> => PropChange::is_keep,
    shrink: PropChange<f32> => PropChange::is_keep,
    aspect_ratio: PropChange<f32> => PropChange::is_keep,
    pad: PropChange<f32> => PropChange::is_keep,
    px: PropChange<f32> => PropChange::is_keep,
    py: PropChange<f32> => PropChange::is_keep,
    pt: PropChange<f32> => PropChange::is_keep,
    pr: PropChange<f32> => PropChange::is_keep,
    pb: PropChange<f32> => PropChange::is_keep,
    pl: PropChange<f32> => PropChange::is_keep,
    mt: PropChange<f32> => PropChange::is_keep,
    mr: PropChange<f32> => PropChange::is_keep,
    mb: PropChange<f32> => PropChange::is_keep,
    ml: PropChange<f32> => PropChange::is_keep,
    gap: PropChange<f32> => PropChange::is_keep,
    flex_wrap: Option<bool> => Option::is_none,
    align_items: PropChange<ItemsAlign> => PropChange::is_keep,
    justify: PropChange<Justify> => PropChange::is_keep,
    absolute: PropChange<[f32; 2]> => PropChange::is_keep,
    fill: PropChange<ColorSpec> => PropChange::is_keep,
    radius: PropChange<f32> => PropChange::is_keep,
    corners: PropChange<[f32; 4]> => PropChange::is_keep,
    border_width: PropChange<f32> => PropChange::is_keep,
    border_color: PropChange<ColorSpec> => PropChange::is_keep,
    opacity: PropChange<f32> => PropChange::is_keep,
    clip: PropChange<ClipMode> => PropChange::is_keep,
    cursor: PropChange<CursorKind> => PropChange::is_keep,
    scroll: PropChange<ScrollMode> => PropChange::is_keep,
    text: PropChange<String> => PropChange::is_keep,
    font_size: PropChange<f32> => PropChange::is_keep,
    font_weight: PropChange<f32> => PropChange::is_keep,
    line_height: PropChange<f32> => PropChange::is_keep,
    tracking: PropChange<f32> => PropChange::is_keep,
    mono: Option<bool> => Option::is_none,
    italic: Option<bool> => Option::is_none,
    color: PropChange<ColorSpec> => PropChange::is_keep,
    text_align: PropChange<TextAlign> => PropChange::is_keep,
    wrap_text: Option<bool> => Option::is_none,
    truncate: Option<bool> => Option::is_none,
    max_lines: PropChange<usize> => PropChange::is_keep,
    selectable: Option<bool> => Option::is_none,
    value: PropChange<String> => PropChange::is_keep,
    ack_seq: PropChange<u64> => PropChange::is_keep,
    placeholder: PropChange<String> => PropChange::is_keep,
    placeholder_color: PropChange<ColorSpec> => PropChange::is_keep,
    caret_color: PropChange<ColorSpec> => PropChange::is_keep,
    selection_color: PropChange<ColorSpec> => PropChange::is_keep,
    single_line: Option<bool> => Option::is_none,
    secure: Option<bool> => Option::is_none,
    read_only: Option<bool> => Option::is_none,
    max_len: PropChange<usize> => PropChange::is_keep,
    input_mode: PropChange<InputModeKind> => PropChange::is_keep,
    on_press: Option<bool> => Option::is_none,
    on_double_press: Option<bool> => Option::is_none,
    on_input: Option<bool> => Option::is_none,
    on_submit: Option<bool> => Option::is_none,
    on_focus: Option<bool> => Option::is_none,
    on_hover: Option<bool> => Option::is_none,
    want_rect: Option<bool> => Option::is_none,
    focusable: PropChange<bool> => PropChange::is_keep,
    disabled: Option<bool> => Option::is_none,
    label: PropChange<String> => PropChange::is_keep,
    role: PropChange<RoleKind> => PropChange::is_keep,
    test_id: PropChange<String> => PropChange::is_keep,
]);