//! `org.a11y.atspi.Text` and `org.a11y.atspi.EditableText` interfaces.

use rune_dbus::{
    CallContext, DbusDecode, Decoder, EncodedBody, Interface, MethodError, dbus_properties, fdo,
};

use super::super::node::PlatformNode;
use super::super::wire::{CoordType, Error, Granularity, ScrollType};
use super::map_node_error;

pub(crate) struct TextInterface {
    node: PlatformNode,
}

impl TextInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self { node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }
}

impl Interface for TextInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Text"
    }

    dbus_properties!(
        self,
        get: {
            "CharacterCount": "i" => self.node.character_count().map_err(self.map_err()),
            "CaretOffset": "i" => self.node.caret_offset().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetStringAtOffset" | "GetCharacterExtents" => Some("iu"),
            "GetText" | "AddSelection" => Some("ii"),
            "SetCaretOffset" | "GetAttributes" | "GetSelection" | "RemoveSelection" => Some("i"),
            "GetAttributeValue" => Some("is"),
            "GetDefaultAttributes" | "GetNSelections" => Some(""),
            "GetOffsetAtPoint" | "GetRangeExtents" | "ScrollSubstringTo" => Some("iiu"),
            "SetSelection" => Some("iii"),
            "GetAttributeRun" => Some("ib"),
            "ScrollSubstringToPoint" => Some("iiuii"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetStringAtOffset"><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="s" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetText"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="SetCaretOffset"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="GetAttributeValue"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetAttributes"><arg type="i" direction="in"/><arg type="a{ss}" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetDefaultAttributes"><arg type="a{ss}" direction="out"/></method>
    <method name="GetCharacterExtents"><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetOffsetAtPoint"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="i" direction="out"/></method>
    <method name="GetNSelections"><arg type="i" direction="out"/></method>
    <method name="GetSelection"><arg type="i" direction="in"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="AddSelection"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="RemoveSelection"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="SetSelection"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="GetRangeExtents"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetAttributeRun"><arg type="i" direction="in"/><arg type="b" direction="in"/><arg type="a{ss}" direction="out"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="ScrollSubstringTo"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="b" direction="out"/></method>
    <method name="ScrollSubstringToPoint"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetStringAtOffset" => {
                let offset = args.read_i32()?;
                let granularity = Granularity::decode(args)?;
                let res = self.node.string_at_offset(offset, granularity).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&res)?)
            }
            "GetText" => {
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let text = self.node.text(start, end).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(text,))?)
            }
            "SetCaretOffset" => {
                let offset = args.read_i32()?;
                let ok = self.node.set_caret_offset(offset).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "GetAttributeValue" => {
                let offset = args.read_i32()?;
                let attr = args.read_str()?;
                let val = self.node.text_attribute_value(offset, attr).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(val,))?)
            }
            "GetAttributes" => {
                let offset = args.read_i32()?;
                let res = self.node.text_attributes(offset).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&res)?)
            }
            "GetDefaultAttributes" => {
                let attrs = self.node.default_text_attributes().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(attrs,))?)
            }
            "GetCharacterExtents" => {
                let offset = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let r = self.node.character_extents(offset, coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(r.x, r.y, r.width, r.height))?)
            }
            "GetOffsetAtPoint" => {
                let x = args.read_i32()?;
                let y = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let off = self.node.offset_at_point(x, y, coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(off,))?)
            }
            "GetNSelections" => {
                let n = self.node.n_selections().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(n,))?)
            }
            "GetSelection" => {
                let num = args.read_i32()?;
                let sel = self.node.selection(num).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&sel)?)
            }
            "AddSelection" => {
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let ok = self.node.add_selection(start, end).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "RemoveSelection" => {
                let num = args.read_i32()?;
                let ok = self.node.remove_selection(num).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "SetSelection" => {
                let num = args.read_i32()?;
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let ok = self.node.set_selection(num, start, end).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "GetRangeExtents" => {
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let r = self.node.range_extents(start, end, coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(r.x, r.y, r.width, r.height))?)
            }
            "GetAttributeRun" => {
                let offset = args.read_i32()?;
                let include_defaults = args.read_bool()?;
                let res = self
                    .node
                    .text_attribute_run(offset, include_defaults)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&res)?)
            }
            "ScrollSubstringTo" => {
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let scroll_type = ScrollType::decode(args)?;
                let ok = self
                    .node
                    .scroll_substring_to(start, end, scroll_type)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "ScrollSubstringToPoint" => {
                let start = args.read_i32()?;
                let end = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let x = args.read_i32()?;
                let y = args.read_i32()?;
                let ok = self
                    .node
                    .scroll_substring_to_point(start, end, coord_type, x, y)
                    .map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

pub(crate) struct EditableTextInterface(PlatformNode);

impl EditableTextInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.0, error)
    }

    pub(crate) fn dispatch(&self, member: &str, args: &mut Decoder<'_>) -> fdo::Result<EncodedBody> {
        match member {
            "SetTextContents" => {
                let new_contents = args.read_str()?;
                let ok = self.0.set_text_contents(new_contents).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "InsertText" => {
                let position = args.read_i32()?;
                let text = args.read_str()?;
                let length = args.read_i32()?;
                let ok = self.0.insert_text(position, text, length).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "CopyText" => {
                let start_pos = args.read_i32()?;
                let end_pos = args.read_i32()?;
                self.0.copy_text(start_pos, end_pos).map_err(self.map_err())?;
                Ok(EncodedBody::empty())
            }
            "CutText" => {
                let start_pos = args.read_i32()?;
                let end_pos = args.read_i32()?;
                let ok = self.0.cut_text(start_pos, end_pos).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "DeleteText" => {
                let start_pos = args.read_i32()?;
                let end_pos = args.read_i32()?;
                let ok = self.0.delete_text(start_pos, end_pos).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "PasteText" => {
                let position = args.read_i32()?;
                let ok = self.0.paste_text(position).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl Interface for EditableTextInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.EditableText"
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "SetTextContents" => Some("s"),
            "InsertText" => Some("isi"),
            "CopyText" | "CutText" | "DeleteText" => Some("ii"),
            "PasteText" => Some("i"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="SetTextContents"><arg type="s" direction="in"/><arg type="b" direction="out"/></method>
    <method name="InsertText"><arg type="i" direction="in"/><arg type="s" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="CopyText"><arg type="i" direction="in"/><arg type="i" direction="in"/></method>
    <method name="CutText"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="DeleteText"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
    <method name="PasteText"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        self.dispatch(member, args)
    }
}