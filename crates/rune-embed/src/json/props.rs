//! `rune-json` codec implementations for [`PropChange`], [`NodeProps`], and [`PropsPatch`].

use rune_json::Node;

use super::{Decode, Encode, Error, Writer};
use crate::props::{NodeProps, PropChange, PropsPatch};
use crate::types::{
    ClipMode, ColorSpec, CursorKind, InputModeKind, ItemsAlign, Justify, RoleKind, ScrollMode,
    TextAlign,
};

impl<T: Encode> Encode for PropChange<T> {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::Keep | Self::Clear => {
                w.null();
                Ok(())
            }
            Self::Set(value) => value.encode(w),
        }
    }
}

impl<T: Decode> Decode for PropChange<T> {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        if node.is_null() {
            Ok(Self::Clear)
        } else {
            T::decode(node).map(Self::Set)
        }
    }
}

macro_rules! impl_default_struct_json {
    ($ty:ident, $name:literal, [$($field:ident : $fty:ty),+ $(,)?]) => {
        impl Encode for $ty {
            fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
                let mut obj = w.object();
                $(obj.field(stringify!($field), &self.$field)?;)+
                obj.end();
                Ok(())
            }
        }

        impl Decode for $ty {
            fn decode(node: Node<'_>) -> Result<Self, Error> {
                if let Some(mut seq) = node.iter_array() {
                    let value = Self {
                        $(
                            $field: match seq.next() {
                                Some(item) => <$fty as Decode>::decode(item)?,
                                None => Default::default(),
                            },
                        )+
                    };
                    if seq.next().is_some() {
                        return Err(Error::msg(concat!("trailing elements in struct ", $name)));
                    }
                    return Ok(value);
                }
                let Some(map) = node.iter_object() else {
                    return Err(Error::msg(concat!("expected struct ", $name)));
                };
                $(let mut $field: Option<$fty> = None;)+
                for (key, value) in map {
                    match key {
                        $(
                            stringify!($field) => {
                                if $field.is_some() {
                                    return Err(Error::duplicate_field(stringify!($field)));
                                }
                                $field = Some(<$fty as Decode>::decode(value)?);
                            }
                        )+
                        _ => {}
                    }
                }
                Ok(Self {
                    $($field: $field.unwrap_or_default(),)+
                })
            }
        }
    };
}

macro_rules! impl_props_patch_json {
    ([$($field:ident : $fty:ty => $skip:path),+ $(,)?]) => {
        impl Encode for PropsPatch {
            fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
                let mut obj = w.object();
                $(
                    if !$skip(&self.$field) {
                        obj.field(stringify!($field), &self.$field)?;
                    }
                )+
                obj.end();
                Ok(())
            }
        }

        impl Decode for PropsPatch {
            fn decode(node: Node<'_>) -> Result<Self, Error> {
                if let Some(mut seq) = node.iter_array() {
                    let value = Self {
                        $(
                            $field: match seq.next() {
                                Some(item) => <$fty as Decode>::decode(item)?,
                                None => Default::default(),
                            },
                        )+
                    };
                    if seq.next().is_some() {
                        return Err(Error::msg("trailing elements in struct PropsPatch"));
                    }
                    return Ok(value);
                }
                let Some(map) = node.iter_object() else {
                    return Err(Error::msg("expected struct PropsPatch"));
                };
                $(let mut $field: Option<$fty> = None;)+
                for (key, value) in map {
                    match key {
                        $(
                            stringify!($field) => {
                                if $field.is_some() {
                                    return Err(Error::duplicate_field(stringify!($field)));
                                }
                                $field = Some(<$fty as Decode>::decode(value)?);
                            }
                        )+
                        _ => {}
                    }
                }
                Ok(Self {
                    $($field: $field.unwrap_or_default(),)+
                })
            }
        }
    };
}

impl_default_struct_json!(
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

impl_props_patch_json!([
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
