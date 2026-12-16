//! Manual `serde` implementations for `rune-embed` wire protocol types.

use std::fmt;

use serde::de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor};
use serde::ser::SerializeStruct;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::map::Entry;
use serde_json::{Map, Number, Value};

use super::FieldKey;
use crate::props::NodeProps;
use crate::types::{
    ClipMode, ColorSpec, CursorKind, EmbedEvent, HostCommand, InputModeKind, ItemsAlign, Justify,
    NodeId, NodeKind, Patch, RoleKind, ScrollMode, TextAlign, TreeOp, TreeSpec,
};

impl Serialize for NodeId {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for NodeId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        u32::deserialize(deserializer).map(Self)
    }
}

macro_rules! impl_unit_enum_serde {
    ($ty:ident, $name:literal, [$($variant:ident => $wire:literal),+ $(,)?]) => {
        impl Serialize for $ty {
            fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                const VARIANTS: &[&str] = &[$($wire),+];
                let wire = match self {
                    $(Self::$variant => $wire,)+
                };
                let idx = VARIANTS.iter().position(|&v| v == wire).unwrap_or(0) as u32;
                serializer.serialize_unit_variant($name, idx, wire)
            }
        }

        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                const VARIANTS: &[&str] = &[$($wire),+];
                let key = FieldKey::deserialize(deserializer)?;
                match key.0.as_ref() {
                    $($wire => Ok(Self::$variant),)+
                    other => Err(de::Error::unknown_variant(other, VARIANTS)),
                }
            }
        }
    };
}

impl_unit_enum_serde!(
    NodeKind,
    "NodeKind",
    [
        Box => "box",
        Row => "row",
        Col => "col",
        Spacer => "spacer",
        Text => "text",
        TextInput => "text_input",
    ]
);

impl_unit_enum_serde!(
    ItemsAlign,
    "ItemsAlign",
    [
        Start => "start",
        Center => "center",
        End => "end",
        Stretch => "stretch",
        Baseline => "baseline",
    ]
);

impl_unit_enum_serde!(
    Justify,
    "Justify",
    [
        Start => "start",
        Center => "center",
        End => "end",
        Between => "between",
        Around => "around",
        Evenly => "evenly",
    ]
);

impl_unit_enum_serde!(
    TextAlign,
    "TextAlign",
    [Start => "start", Center => "center", End => "end"]
);

impl_unit_enum_serde!(
    ScrollMode,
    "ScrollMode",
    [
        Vertical => "vertical",
        VerticalStickBottom => "vertical_stick_bottom",
        Horizontal => "horizontal",
        Both => "both",
    ]
);

impl_unit_enum_serde!(
    CursorKind,
    "CursorKind",
    [
        Default => "default",
        Pointer => "pointer",
        Text => "text",
        Grab => "grab",
        Grabbing => "grabbing",
        NotAllowed => "not_allowed",
        Move => "move",
        AllScroll => "all_scroll",
        ResizeColumn => "resize_column",
        ResizeRow => "resize_row",
        ResizeEw => "resize_ew",
        ResizeNs => "resize_ns",
    ]
);

impl_unit_enum_serde!(
    InputModeKind,
    "InputModeKind",
    [
        Text => "text",
        Email => "email",
        Url => "url",
        Search => "search",
        Numeric => "numeric",
        Decimal => "decimal",
        Tel => "tel",
        None => "none",
    ]
);

impl_unit_enum_serde!(
    RoleKind,
    "RoleKind",
    [
        Group => "group",
        Button => "button",
        Text => "text",
        Heading => "heading",
        Link => "link",
        Textbox => "textbox",
        Searchbox => "searchbox",
        Checkbox => "checkbox",
        Switch => "switch",
        Radio => "radio",
        List => "list",
        ListItem => "list_item",
        Listbox => "listbox",
        Option => "option",
        Tab => "tab",
        TabList => "tab_list",
        TabPanel => "tab_panel",
        Dialog => "dialog",
        Region => "region",
        Main => "main",
        Navigation => "navigation",
        Toolbar => "toolbar",
        Status => "status",
        Alert => "alert",
        Separator => "separator",
        None => "none",
    ]
);

impl Serialize for ColorSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Hex(s) => s.serialize(serializer),
            Self::Srgba(rgba) => rgba.serialize(serializer),
        }
    }
}

impl<'de> Deserialize<'de> for ColorSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        match Value::deserialize(deserializer)? {
            Value::String(s) => Ok(Self::Hex(s)),
            val @ Value::Array(_) => serde_json::from_value(val)
                .map(Self::Srgba)
                .map_err(de::Error::custom),
            _ => Err(de::Error::custom(
                "data did not match any variant of untagged enum ColorSpec",
            )),
        }
    }
}

impl Serialize for TreeSpec {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let len = 3 + usize::from(self.key.is_some()) + usize::from(!self.children.is_empty());
        let mut s = serializer.serialize_struct("TreeSpec", len)?;
        s.serialize_field("id", &self.id)?;
        s.serialize_field("kind", &self.kind)?;
        if let Some(ref key) = self.key {
            s.serialize_field("key", key)?;
        }
        s.serialize_field("props", &self.props)?;
        if !self.children.is_empty() {
            s.serialize_field("children", &self.children)?;
        }
        s.end()
    }
}

impl<'de> Deserialize<'de> for TreeSpec {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct TreeVisitor;

        impl<'de> Visitor<'de> for TreeVisitor {
            type Value = TreeSpec;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("struct TreeSpec")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<TreeSpec, A::Error> {
                Ok(TreeSpec {
                    id: seq.next_element()?.ok_or_else(|| de::Error::missing_field("id"))?,
                    kind: seq.next_element()?.ok_or_else(|| de::Error::missing_field("kind"))?,
                    key: seq.next_element()?.unwrap_or_default(),
                    props: seq.next_element()?.unwrap_or_default(),
                    children: seq.next_element()?.unwrap_or_default(),
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<TreeSpec, A::Error> {
                let mut id: Option<NodeId> = None;
                let mut kind: Option<NodeKind> = None;
                let mut key: Option<Option<String>> = None;
                let mut props: Option<NodeProps> = None;
                let mut children: Option<Vec<TreeSpec>> = None;
                while let Some(field) = map.next_key::<FieldKey<'de>>()? {
                    match field.0.as_ref() {
                        "id" => {
                            if id.is_some() {
                                return Err(de::Error::duplicate_field("id"));
                            }
                            id = Some(map.next_value()?);
                        }
                        "kind" => {
                            if kind.is_some() {
                                return Err(de::Error::duplicate_field("kind"));
                            }
                            kind = Some(map.next_value()?);
                        }
                        "key" => {
                            if key.is_some() {
                                return Err(de::Error::duplicate_field("key"));
                            }
                            key = Some(map.next_value()?);
                        }
                        "props" => {
                            if props.is_some() {
                                return Err(de::Error::duplicate_field("props"));
                            }
                            props = Some(map.next_value()?);
                        }
                        "children" => {
                            if children.is_some() {
                                return Err(de::Error::duplicate_field("children"));
                            }
                            children = Some(map.next_value()?);
                        }
                        _ => {
                            let _ = map.next_value::<de::IgnoredAny>()?;
                        }
                    }
                }
                Ok(TreeSpec {
                    id: id.ok_or_else(|| de::Error::missing_field("id"))?,
                    kind: kind.ok_or_else(|| de::Error::missing_field("kind"))?,
                    key: key.unwrap_or_default(),
                    props: props.unwrap_or_default(),
                    children: children.unwrap_or_default(),
                })
            }
        }

        const FIELDS: &[&str] = &["id", "kind", "key", "props", "children"];
        deserializer.deserialize_struct("TreeSpec", FIELDS, TreeVisitor)
    }
}

impl Serialize for Patch {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut s = serializer.serialize_struct("Patch", 1)?;
        s.serialize_field("ops", &self.ops)?;
        s.end()
    }
}

impl<'de> Deserialize<'de> for Patch {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct PatchVisitor;

        impl<'de> Visitor<'de> for PatchVisitor {
            type Value = Patch;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("struct Patch")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Patch, A::Error> {
                Ok(Patch {
                    ops: seq.next_element()?.ok_or_else(|| de::Error::missing_field("ops"))?,
                })
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Patch, A::Error> {
                let mut ops: Option<Vec<TreeOp>> = None;
                while let Some(field) = map.next_key::<FieldKey<'de>>()? {
                    if field.0.as_ref() == "ops" {
                        if ops.is_some() {
                            return Err(de::Error::duplicate_field("ops"));
                        }
                        ops = Some(map.next_value()?);
                    } else {
                        let _ = map.next_value::<de::IgnoredAny>()?;
                    }
                }
                Ok(Patch {
                    ops: ops.ok_or_else(|| de::Error::missing_field("ops"))?,
                })
            }
        }

        deserializer.deserialize_struct("Patch", &["ops"], PatchVisitor)
    }
}

struct UniqueJson(Value);

fn insert_unique_entries<'de, A: MapAccess<'de>>(
    mut map: A,
) -> Result<Map<String, Value>, A::Error> {
    let mut obj = Map::new();
    while let Some(key) = map.next_key::<String>()? {
        match obj.entry(key) {
            Entry::Occupied(entry) => {
                return Err(de::Error::custom(format!("duplicate field `{}`", entry.key())));
            }
            Entry::Vacant(entry) => {
                let val = map.next_value::<UniqueJson>()?;
                entry.insert(val.0);
            }
        }
    }
    Ok(obj)
}

impl<'de> Deserialize<'de> for UniqueJson {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct UniqueVisitor;
        impl<'de> Visitor<'de> for UniqueVisitor {
            type Value = Value;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a JSON value without duplicate object keys")
            }
            fn visit_bool<E>(self, v: bool) -> Result<Value, E> {
                Ok(Value::Bool(v))
            }
            fn visit_i64<E>(self, v: i64) -> Result<Value, E> {
                Ok(Value::from(v))
            }
            fn visit_u64<E>(self, v: u64) -> Result<Value, E> {
                Ok(Value::from(v))
            }
            fn visit_f64<E>(self, v: f64) -> Result<Value, E> {
                Ok(Number::from_f64(v).map_or(Value::Null, Value::Number))
            }
            fn visit_str<E>(self, v: &str) -> Result<Value, E> {
                Ok(Value::String(v.to_owned()))
            }
            fn visit_string<E>(self, v: String) -> Result<Value, E> {
                Ok(Value::String(v))
            }
            fn visit_none<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_unit<E>(self) -> Result<Value, E> {
                Ok(Value::Null)
            }
            fn visit_some<D2: Deserializer<'de>>(self, d: D2) -> Result<Value, D2::Error> {
                UniqueJson::deserialize(d).map(|u| u.0)
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Value, A::Error> {
                let mut items = Vec::new();
                while let Some(elem) = seq.next_element::<UniqueJson>()? {
                    items.push(elem.0);
                }
                Ok(Value::Array(items))
            }
            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Value, A::Error> {
                insert_unique_entries(map).map(Value::Object)
            }
        }
        deserializer.deserialize_any(UniqueVisitor).map(Self)
    }
}

fn deserialize_unique_map<'de, D: Deserializer<'de>>(d: D) -> Result<Map<String, Value>, D::Error> {
    struct UniqueMapVisitor;
    impl<'de> Visitor<'de> for UniqueMapVisitor {
        type Value = Map<String, Value>;
        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("a JSON object without duplicate keys")
        }
        fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
            insert_unique_entries(map)
        }
    }
    d.deserialize_map(UniqueMapVisitor)
}

fn take_tag<E: de::Error>(map: &mut Map<String, Value>, key: &'static str) -> Result<String, E> {
    let Some(val) = map.remove(key) else {
        return Err(E::missing_field(key));
    };
    match val {
        Value::String(s) => Ok(s),
        _ => Err(E::custom(format!("expected string for field `{key}`"))),
    }
}

fn req<T: DeserializeOwned, E: de::Error>(
    map: &mut Map<String, Value>,
    key: &'static str,
) -> Result<T, E> {
    let Some(val) = map.remove(key) else {
        return Err(E::missing_field(key));
    };
    serde_json::from_value(val).map_err(E::custom)
}

fn def<T: DeserializeOwned + Default, E: de::Error>(
    map: &mut Map<String, Value>,
    key: &'static str,
) -> Result<T, E> {
    match map.remove(key) {
        Some(val) => serde_json::from_value(val).map_err(E::custom),
        None => Ok(T::default()),
    }
}

macro_rules! ser_tagged {
    ($ser:expr, $type_name:literal, $tag_key:literal => $tag_val:literal $(, $k:literal => $v:expr)* $(; opt $ok:literal => $ov:expr)*) => {{
        let len = 1usize $(+ { let _ = $k; 1 })* $(+ usize::from($ov.is_some()))*;
        let mut s = $ser.serialize_struct($type_name, len)?;
        s.serialize_field($tag_key, $tag_val)?;
        $(s.serialize_field($k, $v)?;)*
        $(
            if let Some(val) = $ov {
                s.serialize_field($ok, val)?;
            }
        )*
        s.end()
    }};
}

impl Serialize for ClipMode {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Rounded { radius } => ser_tagged!(s, "ClipMode", "mode" => "rounded", "radius" => radius),
            Self::Soft { fade } => ser_tagged!(s, "ClipMode", "mode" => "soft", "fade" => fade),
            Self::X => ser_tagged!(s, "ClipMode", "mode" => "x"),
            Self::Y => ser_tagged!(s, "ClipMode", "mode" => "y"),
        }
    }
}

impl<'de> Deserialize<'de> for ClipMode {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &["rounded", "soft", "x", "y"];
        let mut m = deserialize_unique_map(d)?;
        match take_tag(&mut m, "mode")?.as_str() {
            "rounded" => Ok(Self::Rounded { radius: req(&mut m, "radius")? }),
            "soft" => Ok(Self::Soft { fade: req(&mut m, "fade")? }),
            "x" => Ok(Self::X),
            "y" => Ok(Self::Y),
            other => Err(de::Error::unknown_variant(other, VARIANTS)),
        }
    }
}

impl Serialize for TreeOp {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Clear => ser_tagged!(s, "TreeOp", "op" => "clear"),
            Self::SetRoot { id } => ser_tagged!(s, "TreeOp", "op" => "set_root", "id" => id),
            Self::Create { id, kind, key, props } => {
                let mut st = s.serialize_struct("TreeOp", 4 + usize::from(key.is_some()))?;
                st.serialize_field("op", "create")?;
                st.serialize_field("id", id)?;
                st.serialize_field("kind", kind)?;
                if let Some(k) = key {
                    st.serialize_field("key", k)?;
                }
                st.serialize_field("props", props)?;
                st.end()
            }
            Self::SetKey { id, key } => ser_tagged!(s, "TreeOp", "op" => "set_key", "id" => id, "key" => key),
            Self::SetProps { id, props } => ser_tagged!(s, "TreeOp", "op" => "set_props", "id" => id, "props" => props),
            Self::PatchProps { id, patch } => ser_tagged!(s, "TreeOp", "op" => "patch_props", "id" => id, "patch" => patch),
            Self::SetText { id, text } => ser_tagged!(s, "TreeOp", "op" => "set_text", "id" => id, "text" => text),
            Self::SetValue { id, value, ack_seq, selection } => {
                ser_tagged!(s, "TreeOp", "op" => "set_value", "id" => id, "value" => value; opt "ack_seq" => ack_seq; opt "selection" => selection)
            }
            Self::SetChildren { parent, children } => ser_tagged!(s, "TreeOp", "op" => "set_children", "parent" => parent, "children" => children),
            Self::InsertChild { parent, child, index } => {
                ser_tagged!(s, "TreeOp", "op" => "insert_child", "parent" => parent, "child" => child; opt "index" => index)
            }
            Self::RemoveChild { parent, child } => ser_tagged!(s, "TreeOp", "op" => "remove_child", "parent" => parent, "child" => child),
            Self::MoveChild { parent, child, index } => ser_tagged!(s, "TreeOp", "op" => "move_child", "parent" => parent, "child" => child, "index" => index),
            Self::Remove { id, recursive } => ser_tagged!(s, "TreeOp", "op" => "remove", "id" => id, "recursive" => recursive),
            Self::WantRects { ids } => ser_tagged!(s, "TreeOp", "op" => "want_rects", "ids" => ids),
            Self::Focus { id, ring } => ser_tagged!(s, "TreeOp", "op" => "focus", "id" => id, "ring" => ring),
            Self::Blur => ser_tagged!(s, "TreeOp", "op" => "blur"),
            Self::ScrollTo { id, x, y, instant } => ser_tagged!(s, "TreeOp", "op" => "scroll_to", "id" => id, "x" => x, "y" => y, "instant" => instant),
            Self::ScrollIntoView { id } => ser_tagged!(s, "TreeOp", "op" => "scroll_into_view", "id" => id),
        }
    }
}

impl<'de> Deserialize<'de> for TreeOp {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &[
            "clear", "set_root", "create", "set_key", "set_props", "patch_props", "set_text",
            "set_value", "set_children", "insert_child", "remove_child", "move_child", "remove",
            "want_rects", "focus", "blur", "scroll_to", "scroll_into_view",
        ];
        let mut m = deserialize_unique_map(d)?;
        match take_tag(&mut m, "op")?.as_str() {
            "clear" => Ok(Self::Clear),
            "set_root" => Ok(Self::SetRoot { id: def(&mut m, "id")? }),
            "create" => Ok(Self::Create {
                id: req(&mut m, "id")?,
                kind: req(&mut m, "kind")?,
                key: def(&mut m, "key")?,
                props: def(&mut m, "props")?,
            }),
            "set_key" => Ok(Self::SetKey { id: req(&mut m, "id")?, key: def(&mut m, "key")? }),
            "set_props" => Ok(Self::SetProps { id: req(&mut m, "id")?, props: req(&mut m, "props")? }),
            "patch_props" => Ok(Self::PatchProps { id: req(&mut m, "id")?, patch: req(&mut m, "patch")? }),
            "set_text" => Ok(Self::SetText { id: req(&mut m, "id")?, text: req(&mut m, "text")? }),
            "set_value" => Ok(Self::SetValue {
                id: req(&mut m, "id")?,
                value: req(&mut m, "value")?,
                ack_seq: def(&mut m, "ack_seq")?,
                selection: def(&mut m, "selection")?,
            }),
            "set_children" => Ok(Self::SetChildren { parent: req(&mut m, "parent")?, children: req(&mut m, "children")? }),
            "insert_child" => Ok(Self::InsertChild {
                parent: req(&mut m, "parent")?,
                child: req(&mut m, "child")?,
                index: def(&mut m, "index")?,
            }),
            "remove_child" => Ok(Self::RemoveChild { parent: req(&mut m, "parent")?, child: req(&mut m, "child")? }),
            "move_child" => Ok(Self::MoveChild {
                parent: req(&mut m, "parent")?,
                child: req(&mut m, "child")?,
                index: req(&mut m, "index")?,
            }),
            "remove" => Ok(Self::Remove { id: req(&mut m, "id")?, recursive: def(&mut m, "recursive")? }),
            "want_rects" => Ok(Self::WantRects { ids: req(&mut m, "ids")? }),
            "focus" => Ok(Self::Focus { id: req(&mut m, "id")?, ring: def(&mut m, "ring")? }),
            "blur" => Ok(Self::Blur),
            "scroll_to" => Ok(Self::ScrollTo {
                id: req(&mut m, "id")?,
                x: req(&mut m, "x")?,
                y: req(&mut m, "y")?,
                instant: def(&mut m, "instant")?,
            }),
            "scroll_into_view" => Ok(Self::ScrollIntoView { id: req(&mut m, "id")? }),
            other => Err(de::Error::unknown_variant(other, VARIANTS)),
        }
    }
}

fn begin_event<S: Serializer>(
    s: S,
    tag: &'static str,
    id: &NodeId,
    key: &Option<String>,
    extra: usize,
) -> Result<S::SerializeStruct, S::Error> {
    let mut st = s.serialize_struct("EmbedEvent", 2 + usize::from(key.is_some()) + extra)?;
    st.serialize_field("type", tag)?;
    st.serialize_field("id", id)?;
    if let Some(k) = key {
        st.serialize_field("key", k)?;
    }
    Ok(st)
}

impl Serialize for EmbedEvent {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::Press { id, key } => begin_event(s, "press", id, key, 0)?.end(),
            Self::DoublePress { id, key } => begin_event(s, "double_press", id, key, 0)?.end(),
            Self::Input { id, key, value, seq, anchor, focus } => {
                let mut st = begin_event(s, "input", id, key, 4)?;
                st.serialize_field("value", value)?;
                st.serialize_field("seq", seq)?;
                st.serialize_field("anchor", anchor)?;
                st.serialize_field("focus", focus)?;
                st.end()
            }
            Self::Submit { id, key, value, seq } => {
                let mut st = begin_event(s, "submit", id, key, 2)?;
                st.serialize_field("value", value)?;
                st.serialize_field("seq", seq)?;
                st.end()
            }
            Self::Focus { id, key, focused } => {
                let mut st = begin_event(s, "focus", id, key, 1)?;
                st.serialize_field("focused", focused)?;
                st.end()
            }
            Self::Hover { id, key, hovered } => {
                let mut st = begin_event(s, "hover", id, key, 1)?;
                st.serialize_field("hovered", hovered)?;
                st.end()
            }
            Self::LayoutRect { id, key, rect, scale } => {
                let mut st = begin_event(s, "layout_rect", id, key, 2)?;
                st.serialize_field("rect", rect)?;
                st.serialize_field("scale", scale)?;
                st.end()
            }
            Self::Error { message } => ser_tagged!(s, "EmbedEvent", "type" => "error", "message" => message),
            Self::Unmounted => ser_tagged!(s, "EmbedEvent", "type" => "unmounted"),
        }
    }
}

impl<'de> Deserialize<'de> for EmbedEvent {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &[
            "press", "double_press", "input", "submit", "focus", "hover", "layout_rect", "error",
            "unmounted",
        ];
        let mut m = deserialize_unique_map(d)?;
        match take_tag(&mut m, "type")?.as_str() {
            "press" => Ok(Self::Press { id: req(&mut m, "id")?, key: def(&mut m, "key")? }),
            "double_press" => Ok(Self::DoublePress { id: req(&mut m, "id")?, key: def(&mut m, "key")? }),
            "input" => Ok(Self::Input {
                id: req(&mut m, "id")?,
                key: def(&mut m, "key")?,
                value: req(&mut m, "value")?,
                seq: req(&mut m, "seq")?,
                anchor: req(&mut m, "anchor")?,
                focus: req(&mut m, "focus")?,
            }),
            "submit" => Ok(Self::Submit {
                id: req(&mut m, "id")?,
                key: def(&mut m, "key")?,
                value: req(&mut m, "value")?,
                seq: req(&mut m, "seq")?,
            }),
            "focus" => Ok(Self::Focus { id: req(&mut m, "id")?, key: def(&mut m, "key")?, focused: req(&mut m, "focused")? }),
            "hover" => Ok(Self::Hover { id: req(&mut m, "id")?, key: def(&mut m, "key")?, hovered: req(&mut m, "hovered")? }),
            "layout_rect" => Ok(Self::LayoutRect {
                id: req(&mut m, "id")?,
                key: def(&mut m, "key")?,
                rect: req(&mut m, "rect")?,
                scale: req(&mut m, "scale")?,
            }),
            "error" => Ok(Self::Error { message: req(&mut m, "message")? }),
            "unmounted" => Ok(Self::Unmounted),
            other => Err(de::Error::unknown_variant(other, VARIANTS)),
        }
    }
}

impl Serialize for HostCommand {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::ReplaceTree { tree } => ser_tagged!(s, "HostCommand", "cmd" => "replace_tree", "tree" => tree),
            Self::Patch { ops } => ser_tagged!(s, "HostCommand", "cmd" => "patch", "ops" => ops),
            Self::WantRects { ids } => ser_tagged!(s, "HostCommand", "cmd" => "want_rects", "ids" => ids),
            Self::Focus { id, ring } => ser_tagged!(s, "HostCommand", "cmd" => "focus", "id" => id, "ring" => ring),
            Self::Blur => ser_tagged!(s, "HostCommand", "cmd" => "blur"),
            Self::ScrollTo { id, x, y, instant } => ser_tagged!(s, "HostCommand", "cmd" => "scroll_to", "id" => id, "x" => x, "y" => y, "instant" => instant),
            Self::ScrollIntoView { id } => ser_tagged!(s, "HostCommand", "cmd" => "scroll_into_view", "id" => id),
            Self::Unmount => ser_tagged!(s, "HostCommand", "cmd" => "unmount"),
        }
    }
}

impl<'de> Deserialize<'de> for HostCommand {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        const VARIANTS: &[&str] = &[
            "replace_tree", "patch", "want_rects", "focus", "blur", "scroll_to",
            "scroll_into_view", "unmount",
        ];
        let mut m = deserialize_unique_map(d)?;
        match take_tag(&mut m, "cmd")?.as_str() {
            "replace_tree" => Ok(Self::ReplaceTree { tree: req(&mut m, "tree")? }),
            "patch" => Ok(Self::Patch { ops: req(&mut m, "ops")? }),
            "want_rects" => Ok(Self::WantRects { ids: req(&mut m, "ids")? }),
            "focus" => Ok(Self::Focus { id: req(&mut m, "id")?, ring: def(&mut m, "ring")? }),
            "blur" => Ok(Self::Blur),
            "scroll_to" => Ok(Self::ScrollTo {
                id: req(&mut m, "id")?,
                x: req(&mut m, "x")?,
                y: req(&mut m, "y")?,
                instant: def(&mut m, "instant")?,
            }),
            "scroll_into_view" => Ok(Self::ScrollIntoView { id: req(&mut m, "id")? }),
            "unmount" => Ok(Self::Unmount),
            other => Err(de::Error::unknown_variant(other, VARIANTS)),
        }
    }
}