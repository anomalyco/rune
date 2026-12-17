//! `rune-json` codec implementations for `rune-embed` wire protocol types.

use rune_json::{ArrayIter, Node};

use super::{Decode, Encode, Error, ObjectWriter, Writer};
use crate::props::NodeProps;
use crate::types::{
    ClipMode, ColorSpec, CursorKind, EmbedEvent, HostCommand, InputModeKind, ItemsAlign, Justify,
    NodeId, NodeKind, Patch, RoleKind, ScrollMode, TextAlign, TreeOp, TreeSpec,
};

impl Encode for NodeId {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        self.0.encode(w)
    }
}

impl Decode for NodeId {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        u32::decode(node).map(Self)
    }
}

macro_rules! impl_unit_enum_json {
    ($ty:ident, $name:literal, [$($variant:ident => $wire:literal),+ $(,)?]) => {
        impl Encode for $ty {
            fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
                let wire = match self {
                    $(Self::$variant => $wire,)+
                };
                w.str(wire);
                Ok(())
            }
        }

        impl Decode for $ty {
            fn decode(node: Node<'_>) -> Result<Self, Error> {
                const VARIANTS: &[&str] = &[$($wire),+];
                let Some(wire) = node.as_str() else {
                    return Err(Error::msg(concat!("expected string for ", $name)));
                };
                match wire {
                    $($wire => Ok(Self::$variant),)+
                    other => Err(Error::unknown_variant(other, VARIANTS)),
                }
            }
        }
    };
}

impl_unit_enum_json!(
    NodeKind,
    "NodeKind",
    [Box => "box", Row => "row", Col => "col", Spacer => "spacer", Text => "text", TextInput => "text_input"]
);

impl_unit_enum_json!(
    ItemsAlign,
    "ItemsAlign",
    [Start => "start", Center => "center", End => "end", Stretch => "stretch", Baseline => "baseline"]
);

impl_unit_enum_json!(
    Justify,
    "Justify",
    [Start => "start", Center => "center", End => "end", Between => "between", Around => "around", Evenly => "evenly"]
);

impl_unit_enum_json!(
    TextAlign,
    "TextAlign",
    [Start => "start", Center => "center", End => "end"]
);

impl_unit_enum_json!(
    ScrollMode,
    "ScrollMode",
    [Vertical => "vertical", VerticalStickBottom => "vertical_stick_bottom", Horizontal => "horizontal", Both => "both"]
);

impl_unit_enum_json!(
    CursorKind,
    "CursorKind",
    [
        Default => "default", Pointer => "pointer", Text => "text", Grab => "grab",
        Grabbing => "grabbing", NotAllowed => "not_allowed", Move => "move",
        AllScroll => "all_scroll", ResizeColumn => "resize_column", ResizeRow => "resize_row",
        ResizeEw => "resize_ew", ResizeNs => "resize_ns",
    ]
);

impl_unit_enum_json!(
    InputModeKind,
    "InputModeKind",
    [
        Text => "text", Email => "email", Url => "url", Search => "search",
        Numeric => "numeric", Decimal => "decimal", Tel => "tel", None => "none",
    ]
);

impl_unit_enum_json!(
    RoleKind,
    "RoleKind",
    [
        Group => "group", Button => "button", Text => "text", Heading => "heading", Link => "link",
        Textbox => "textbox", Searchbox => "searchbox", Checkbox => "checkbox", Switch => "switch",
        Radio => "radio", List => "list", ListItem => "list_item", Listbox => "listbox",
        Option => "option", Tab => "tab", TabList => "tab_list", TabPanel => "tab_panel",
        Dialog => "dialog", Region => "region", Main => "main", Navigation => "navigation",
        Toolbar => "toolbar", Status => "status", Alert => "alert", Separator => "separator",
        None => "none",
    ]
);

impl Encode for ColorSpec {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::Hex(s) => {
                w.str(s);
                Ok(())
            }
            Self::Srgba(rgba) => rgba.encode(w),
        }
    }
}

impl Decode for ColorSpec {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        if let Some(s) = node.as_str() {
            Ok(Self::Hex(s.to_owned()))
        } else if node.is_array() {
            <[f32; 4] as Decode>::decode(node).map(Self::Srgba)
        } else {
            Err(Error::msg(
                "data did not match any variant of untagged enum ColorSpec",
            ))
        }
    }
}

impl Encode for TreeSpec {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        let mut stack: Vec<&[Self]> = Vec::new();
        let mut current = self;
        loop {
            let mut obj = w.object();
            obj.field("id", &current.id)?;
            obj.field("kind", &current.kind)?;
            if let Some(ref key) = current.key {
                obj.field_str("key", key);
            }
            obj.field("props", &current.props)?;
            if let Some((first, rest)) = current.children.split_first() {
                obj.begin_array_field("children");
                stack.push(rest);
                current = first;
                continue;
            }
            obj.end();

            loop {
                let Some(rest) = stack.last_mut() else {
                    return Ok(());
                };
                if let Some((next, tail)) = rest.split_first() {
                    *rest = tail;
                    w.comma();
                    current = next;
                    break;
                }
                stack.pop();
                w.end_array();
                w.end_object();
            }
        }
    }
}

fn decode_tree_spec_header(node: Node<'_>) -> Result<(TreeSpec, Option<ArrayIter<'_>>), Error> {
    if let Some(mut seq) = node.iter_array() {
        let id = NodeId::decode(seq.next().ok_or_else(|| Error::missing_field("id"))?)?;
        let kind = NodeKind::decode(seq.next().ok_or_else(|| Error::missing_field("kind"))?)?;
        let key = match seq.next() {
            Some(item) => Option::<String>::decode(item)?,
            None => None,
        };
        let props = match seq.next() {
            Some(item) => NodeProps::decode(item)?,
            None => NodeProps::default(),
        };
        let children = match seq.next() {
            Some(item) => Some(
                item.iter_array()
                    .ok_or_else(|| Error::msg("expected array"))?,
            ),
            None => None,
        };
        if seq.next().is_some() {
            return Err(Error::msg("trailing elements in struct TreeSpec"));
        }
        let cap = children.as_ref().map_or(0, ExactSizeIterator::len);
        return Ok((
            TreeSpec {
                id,
                kind,
                key,
                props,
                children: Vec::with_capacity(cap),
            },
            children,
        ));
    }
    let Some(map) = node.iter_object() else {
        return Err(Error::msg("expected struct TreeSpec"));
    };
    let mut id: Option<NodeId> = None;
    let mut kind: Option<NodeKind> = None;
    let mut key: Option<Option<String>> = None;
    let mut props: Option<NodeProps> = None;
    let mut children: Option<ArrayIter<'_>> = None;
    for (field, value) in map {
        match field {
            "id" => {
                if id.is_some() {
                    return Err(Error::duplicate_field("id"));
                }
                id = Some(NodeId::decode(value)?);
            }
            "kind" => {
                if kind.is_some() {
                    return Err(Error::duplicate_field("kind"));
                }
                kind = Some(NodeKind::decode(value)?);
            }
            "key" => {
                if key.is_some() {
                    return Err(Error::duplicate_field("key"));
                }
                key = Some(Option::<String>::decode(value)?);
            }
            "props" => {
                if props.is_some() {
                    return Err(Error::duplicate_field("props"));
                }
                props = Some(NodeProps::decode(value)?);
            }
            "children" => {
                if children.is_some() {
                    return Err(Error::duplicate_field("children"));
                }
                children = Some(
                    value
                        .iter_array()
                        .ok_or_else(|| Error::msg("expected array"))?,
                );
            }
            _ => {}
        }
    }
    let cap = children.as_ref().map_or(0, ExactSizeIterator::len);
    Ok((
        TreeSpec {
            id: id.ok_or_else(|| Error::missing_field("id"))?,
            kind: kind.ok_or_else(|| Error::missing_field("kind"))?,
            key: key.unwrap_or_default(),
            props: props.unwrap_or_default(),
            children: Vec::with_capacity(cap),
        },
        children,
    ))
}

impl Decode for TreeSpec {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        struct Frame<'a> {
            spec: TreeSpec,
            pending: ArrayIter<'a>,
        }

        let mut stack: Vec<Frame<'_>> = Vec::new();
        let mut current = node;
        loop {
            let (spec, children) = decode_tree_spec_header(current)?;
            if let Some(mut pending) = children
                && let Some(first) = pending.next()
            {
                stack.push(Frame { spec, pending });
                current = first;
                continue;
            }
            let mut finished = spec;
            loop {
                let Some(top) = stack.last_mut() else {
                    return Ok(finished);
                };
                top.spec.children.push(finished);
                if let Some(next) = top.pending.next() {
                    current = next;
                    break;
                }
                finished = stack.pop().expect("non-empty stack").spec;
            }
        }
    }
}

impl Encode for Patch {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        let mut obj = w.object();
        obj.field("ops", &self.ops)?;
        obj.end();
        Ok(())
    }
}

impl Decode for Patch {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        if let Some(mut seq) = node.iter_array() {
            let value = Self {
                ops: Vec::<TreeOp>::decode(
                    seq.next().ok_or_else(|| Error::missing_field("ops"))?,
                )?,
            };
            if seq.next().is_some() {
                return Err(Error::msg("trailing elements in struct Patch"));
            }
            return Ok(value);
        }
        let Some(map) = node.iter_object() else {
            return Err(Error::msg("expected struct Patch"));
        };
        let mut ops: Option<Vec<TreeOp>> = None;
        for (field, value) in map {
            if field == "ops" {
                if ops.is_some() {
                    return Err(Error::duplicate_field("ops"));
                }
                ops = Some(Vec::<TreeOp>::decode(value)?);
            }
        }
        Ok(Self {
            ops: ops.ok_or_else(|| Error::missing_field("ops"))?,
        })
    }
}

fn take_tag<'a>(node: Node<'a>, key: &'static str) -> Result<&'a str, Error> {
    if !node.is_object() {
        return Err(Error::msg("expected JSON object"));
    }
    let Some(val) = node.get(key) else {
        return Err(Error::missing_field(key));
    };
    val.as_str()
        .ok_or_else(|| Error::msg(format!("expected string for field `{key}`")))
}

fn req<T: Decode>(node: Node<'_>, key: &'static str) -> Result<T, Error> {
    let Some(val) = node.get(key) else {
        return Err(Error::missing_field(key));
    };
    T::decode(val)
}

fn def<T: Decode + Default>(node: Node<'_>, key: &'static str) -> Result<T, Error> {
    match node.get(key) {
        Some(val) => T::decode(val),
        None => Ok(T::default()),
    }
}

macro_rules! encode_tagged {
    ($w:expr, $tag_key:literal => $tag_val:literal $(, $k:literal => $v:expr)* $(; opt $ok:literal => $ov:expr)*) => {{
        let mut obj = $w.object();
        obj.field_str($tag_key, $tag_val);
        $(obj.field($k, $v)?;)*
        $(
            if let Some(val) = $ov {
                obj.field($ok, val)?;
            }
        )*
        obj.end();
        Ok(())
    }};
}

impl Encode for ClipMode {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::Rounded { radius } => encode_tagged!(w, "mode" => "rounded", "radius" => radius),
            Self::Soft { fade } => encode_tagged!(w, "mode" => "soft", "fade" => fade),
            Self::X => encode_tagged!(w, "mode" => "x"),
            Self::Y => encode_tagged!(w, "mode" => "y"),
        }
    }
}

impl Decode for ClipMode {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        const VARIANTS: &[&str] = &["rounded", "soft", "x", "y"];
        match take_tag(node, "mode")? {
            "rounded" => Ok(Self::Rounded { radius: req(node, "radius")? }),
            "soft" => Ok(Self::Soft { fade: req(node, "fade")? }),
            "x" => Ok(Self::X),
            "y" => Ok(Self::Y),
            other => Err(Error::unknown_variant(other, VARIANTS)),
        }
    }
}

impl Encode for TreeOp {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::Clear => encode_tagged!(w, "op" => "clear"),
            Self::SetRoot { id } => encode_tagged!(w, "op" => "set_root", "id" => id),
            Self::Create { id, kind, key, props } => {
                let mut obj = w.object();
                obj.field_str("op", "create");
                obj.field("id", id)?;
                obj.field("kind", kind)?;
                if let Some(k) = key {
                    obj.field_str("key", k);
                }
                obj.field("props", props)?;
                obj.end();
                Ok(())
            }
            Self::SetKey { id, key } => encode_tagged!(w, "op" => "set_key", "id" => id, "key" => key),
            Self::SetProps { id, props } => encode_tagged!(w, "op" => "set_props", "id" => id, "props" => props),
            Self::PatchProps { id, patch } => encode_tagged!(w, "op" => "patch_props", "id" => id, "patch" => patch),
            Self::SetText { id, text } => encode_tagged!(w, "op" => "set_text", "id" => id, "text" => text),
            Self::SetValue { id, value, ack_seq, selection } => {
                encode_tagged!(w, "op" => "set_value", "id" => id, "value" => value; opt "ack_seq" => ack_seq; opt "selection" => selection)
            }
            Self::SetChildren { parent, children } => encode_tagged!(w, "op" => "set_children", "parent" => parent, "children" => children),
            Self::InsertChild { parent, child, index } => {
                encode_tagged!(w, "op" => "insert_child", "parent" => parent, "child" => child; opt "index" => index)
            }
            Self::RemoveChild { parent, child } => encode_tagged!(w, "op" => "remove_child", "parent" => parent, "child" => child),
            Self::MoveChild { parent, child, index } => encode_tagged!(w, "op" => "move_child", "parent" => parent, "child" => child, "index" => index),
            Self::Remove { id, recursive } => encode_tagged!(w, "op" => "remove", "id" => id, "recursive" => recursive),
            Self::WantRects { ids } => encode_tagged!(w, "op" => "want_rects", "ids" => ids),
            Self::Focus { id, ring } => encode_tagged!(w, "op" => "focus", "id" => id, "ring" => ring),
            Self::Blur => encode_tagged!(w, "op" => "blur"),
            Self::ScrollTo { id, x, y, instant } => encode_tagged!(w, "op" => "scroll_to", "id" => id, "x" => x, "y" => y, "instant" => instant),
            Self::ScrollIntoView { id } => encode_tagged!(w, "op" => "scroll_into_view", "id" => id),
        }
    }
}

impl Decode for TreeOp {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        const VARIANTS: &[&str] = &[
            "clear", "set_root", "create", "set_key", "set_props", "patch_props", "set_text",
            "set_value", "set_children", "insert_child", "remove_child", "move_child", "remove",
            "want_rects", "focus", "blur", "scroll_to", "scroll_into_view",
        ];
        match take_tag(node, "op")? {
            "clear" => Ok(Self::Clear),
            "set_root" => Ok(Self::SetRoot { id: def(node, "id")? }),
            "create" => Ok(Self::Create {
                id: req(node, "id")?,
                kind: req(node, "kind")?,
                key: def(node, "key")?,
                props: def(node, "props")?,
            }),
            "set_key" => Ok(Self::SetKey { id: req(node, "id")?, key: def(node, "key")? }),
            "set_props" => Ok(Self::SetProps { id: req(node, "id")?, props: req(node, "props")? }),
            "patch_props" => Ok(Self::PatchProps { id: req(node, "id")?, patch: req(node, "patch")? }),
            "set_text" => Ok(Self::SetText { id: req(node, "id")?, text: req(node, "text")? }),
            "set_value" => Ok(Self::SetValue {
                id: req(node, "id")?,
                value: req(node, "value")?,
                ack_seq: def(node, "ack_seq")?,
                selection: def(node, "selection")?,
            }),
            "set_children" => Ok(Self::SetChildren { parent: req(node, "parent")?, children: req(node, "children")? }),
            "insert_child" => Ok(Self::InsertChild {
                parent: req(node, "parent")?,
                child: req(node, "child")?,
                index: def(node, "index")?,
            }),
            "remove_child" => Ok(Self::RemoveChild { parent: req(node, "parent")?, child: req(node, "child")? }),
            "move_child" => Ok(Self::MoveChild {
                parent: req(node, "parent")?,
                child: req(node, "child")?,
                index: req(node, "index")?,
            }),
            "remove" => Ok(Self::Remove { id: req(node, "id")?, recursive: def(node, "recursive")? }),
            "want_rects" => Ok(Self::WantRects { ids: req(node, "ids")? }),
            "focus" => Ok(Self::Focus { id: req(node, "id")?, ring: def(node, "ring")? }),
            "blur" => Ok(Self::Blur),
            "scroll_to" => Ok(Self::ScrollTo {
                id: req(node, "id")?,
                x: req(node, "x")?,
                y: req(node, "y")?,
                instant: def(node, "instant")?,
            }),
            "scroll_into_view" => Ok(Self::ScrollIntoView { id: req(node, "id")? }),
            other => Err(Error::unknown_variant(other, VARIANTS)),
        }
    }
}

fn begin_event<'w>(
    w: &'w mut Writer<'_>,
    tag: &'static str,
    id: &NodeId,
    key: &Option<String>,
) -> Result<ObjectWriter<'w>, Error> {
    let mut obj = w.object();
    obj.field_str("type", tag);
    obj.field("id", id)?;
    if let Some(k) = key {
        obj.field_str("key", k);
    }
    Ok(obj)
}

impl Encode for EmbedEvent {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::Press { id, key } => begin_event(w, "press", id, key)?.end(),
            Self::DoublePress { id, key } => begin_event(w, "double_press", id, key)?.end(),
            Self::Input { id, key, value, seq, anchor, focus } => {
                let mut obj = begin_event(w, "input", id, key)?;
                obj.field_str("value", value);
                obj.field("seq", seq)?;
                obj.field("anchor", anchor)?;
                obj.field("focus", focus)?;
                obj.end();
            }
            Self::Submit { id, key, value, seq } => {
                let mut obj = begin_event(w, "submit", id, key)?;
                obj.field_str("value", value);
                obj.field("seq", seq)?;
                obj.end();
            }
            Self::Focus { id, key, focused } => {
                let mut obj = begin_event(w, "focus", id, key)?;
                obj.field("focused", focused)?;
                obj.end();
            }
            Self::Hover { id, key, hovered } => {
                let mut obj = begin_event(w, "hover", id, key)?;
                obj.field("hovered", hovered)?;
                obj.end();
            }
            Self::LayoutRect { id, key, rect, scale } => {
                let mut obj = begin_event(w, "layout_rect", id, key)?;
                obj.field("rect", rect)?;
                obj.field("scale", scale)?;
                obj.end();
            }
            Self::Error { message } => return encode_tagged!(w, "type" => "error", "message" => message),
            Self::Unmounted => return encode_tagged!(w, "type" => "unmounted"),
        }
        Ok(())
    }
}

impl Decode for EmbedEvent {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        const VARIANTS: &[&str] = &[
            "press", "double_press", "input", "submit", "focus", "hover", "layout_rect", "error",
            "unmounted",
        ];
        match take_tag(node, "type")? {
            "press" => Ok(Self::Press { id: req(node, "id")?, key: def(node, "key")? }),
            "double_press" => Ok(Self::DoublePress { id: req(node, "id")?, key: def(node, "key")? }),
            "input" => Ok(Self::Input {
                id: req(node, "id")?,
                key: def(node, "key")?,
                value: req(node, "value")?,
                seq: req(node, "seq")?,
                anchor: req(node, "anchor")?,
                focus: req(node, "focus")?,
            }),
            "submit" => Ok(Self::Submit {
                id: req(node, "id")?,
                key: def(node, "key")?,
                value: req(node, "value")?,
                seq: req(node, "seq")?,
            }),
            "focus" => Ok(Self::Focus { id: req(node, "id")?, key: def(node, "key")?, focused: req(node, "focused")? }),
            "hover" => Ok(Self::Hover { id: req(node, "id")?, key: def(node, "key")?, hovered: req(node, "hovered")? }),
            "layout_rect" => Ok(Self::LayoutRect {
                id: req(node, "id")?,
                key: def(node, "key")?,
                rect: req(node, "rect")?,
                scale: req(node, "scale")?,
            }),
            "error" => Ok(Self::Error { message: req(node, "message")? }),
            "unmounted" => Ok(Self::Unmounted),
            other => Err(Error::unknown_variant(other, VARIANTS)),
        }
    }
}

impl Encode for HostCommand {
    fn encode(&self, w: &mut Writer<'_>) -> Result<(), Error> {
        match self {
            Self::ReplaceTree { tree } => encode_tagged!(w, "cmd" => "replace_tree", "tree" => tree),
            Self::Patch { ops } => encode_tagged!(w, "cmd" => "patch", "ops" => ops),
            Self::WantRects { ids } => encode_tagged!(w, "cmd" => "want_rects", "ids" => ids),
            Self::Focus { id, ring } => encode_tagged!(w, "cmd" => "focus", "id" => id, "ring" => ring),
            Self::Blur => encode_tagged!(w, "cmd" => "blur"),
            Self::ScrollTo { id, x, y, instant } => encode_tagged!(w, "cmd" => "scroll_to", "id" => id, "x" => x, "y" => y, "instant" => instant),
            Self::ScrollIntoView { id } => encode_tagged!(w, "cmd" => "scroll_into_view", "id" => id),
            Self::Unmount => encode_tagged!(w, "cmd" => "unmount"),
        }
    }
}

impl Decode for HostCommand {
    fn decode(node: Node<'_>) -> Result<Self, Error> {
        const VARIANTS: &[&str] = &[
            "replace_tree", "patch", "want_rects", "focus", "blur", "scroll_to",
            "scroll_into_view", "unmount",
        ];
        match take_tag(node, "cmd")? {
            "replace_tree" => Ok(Self::ReplaceTree { tree: req(node, "tree")? }),
            "patch" => Ok(Self::Patch { ops: req(node, "ops")? }),
            "want_rects" => Ok(Self::WantRects { ids: req(node, "ids")? }),
            "focus" => Ok(Self::Focus { id: req(node, "id")?, ring: def(node, "ring")? }),
            "blur" => Ok(Self::Blur),
            "scroll_to" => Ok(Self::ScrollTo {
                id: req(node, "id")?,
                x: req(node, "x")?,
                y: req(node, "y")?,
                instant: def(node, "instant")?,
            }),
            "scroll_into_view" => Ok(Self::ScrollIntoView { id: req(node, "id")? }),
            "unmount" => Ok(Self::Unmount),
            other => Err(Error::unknown_variant(other, VARIANTS)),
        }
    }
}
