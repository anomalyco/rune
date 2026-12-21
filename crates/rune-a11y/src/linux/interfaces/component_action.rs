//! `org.a11y.atspi.{Component, Action, Hyperlink, Image, Document}` interfaces.

use rune_dbus::{
    CallContext, DbusDecode, Decoder, EncodedBody, Interface, MethodError, dbus_properties, fdo,
};

use super::super::node::PlatformNode;
use super::super::wire::{CoordType, DocumentTextSelection, Error, ObjectId, ScrollType};
use super::{map_node_error, optional_object_address};

pub(crate) struct ComponentInterface {
    bus_name: String,
    node: PlatformNode,
}

impl ComponentInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }
}

impl Interface for ComponentInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Component"
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "Contains" | "GetAccessibleAtPoint" => Some("iiu"),
            "GetExtents" | "ScrollTo" => Some("u"),
            "GetLayer" | "GrabFocus" => Some(""),
            "ScrollToPoint" => Some("uii"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="Contains"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="b" direction="out"/></method>
    <method name="GetAccessibleAtPoint"><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="u" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetExtents"><arg type="u" direction="in"/><arg type="(iiii)" direction="out"/></method>
    <method name="GetLayer"><arg type="u" direction="out"/></method>
    <method name="GrabFocus"><arg type="b" direction="out"/></method>
    <method name="ScrollTo"><arg type="u" direction="in"/><arg type="b" direction="out"/></method>
    <method name="ScrollToPoint"><arg type="u" direction="in"/><arg type="i" direction="in"/><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "Contains" => {
                let x = args.read_i32()?;
                let y = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let hit = self.node.contains(x, y, coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(hit,))?)
            }
            "GetAccessibleAtPoint" => {
                let x = args.read_i32()?;
                let y = args.read_i32()?;
                let coord_type = CoordType::decode(args)?;
                let accessible = self
                    .node
                    .accessible_at_point(x, y, coord_type)
                    .map_err(self.map_err())?
                    .map(|node| ObjectId::Node { adapter: self.node.adapter_id(), node });
                Ok(EncodedBody::encode(&optional_object_address(&self.bus_name, accessible))?)
            }
            "GetExtents" => {
                let coord_type = CoordType::decode(args)?;
                let rect = self.node.extents(coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(rect,))?)
            }
            "GetLayer" => {
                let layer = self.node.layer().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(layer,))?)
            }
            "GrabFocus" => {
                let ok = self.node.grab_focus().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "ScrollTo" => {
                let scroll_type = ScrollType::decode(args)?;
                let ok = self.node.scroll_to(scroll_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            "ScrollToPoint" => {
                let coord_type = CoordType::decode(args)?;
                let x = args.read_i32()?;
                let y = args.read_i32()?;
                let ok = self.node.scroll_to_point(coord_type, x, y).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

pub(crate) struct ActionInterface(PlatformNode);

impl ActionInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.0, error)
    }
}

impl Interface for ActionInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Action"
    }

    dbus_properties!(
        self,
        get: {
            "NActions": "i" => self.0.n_actions().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetDescription" | "GetName" | "GetLocalizedName" | "GetKeyBinding" | "DoAction" => {
                Some("i")
            }
            "GetActions" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetDescription"><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetName"><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetLocalizedName"><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetKeyBinding"><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetActions"><arg type="a(sss)" direction="out"/></method>
    <method name="DoAction"><arg type="i" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetDescription" => {
                let _index = args.read_i32()?;
                Ok(EncodedBody::encode(&("",))?)
            }
            "GetKeyBinding" => {
                let index = args.read_i32()?;
                let binding = self.0.action_key_binding(index).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(binding,))?)
            }
            "GetName" | "GetLocalizedName" => {
                let index = args.read_i32()?;
                let name = self.0.action_name(index).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(name,))?)
            }
            "GetActions" => {
                let actions = self.0.actions().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(actions,))?)
            }
            "DoAction" => {
                let index = args.read_i32()?;
                let ok = self.0.do_action(index).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(ok,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

pub(crate) struct HyperlinkInterface {
    bus_name: String,
    node: PlatformNode,
}

impl HyperlinkInterface {
    pub(crate) fn new(bus_name: String, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.node, error)
    }

    pub(crate) fn dispatch(
        &self,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetObject" => {
                let index = args.read_i32()?;
                let object = self
                    .node
                    .hyperlink_object(index)
                    .map_err(self.map_err())?
                    .map(|node| ObjectId::Node {
                        adapter: self.node.adapter_id(),
                        node,
                    });
                Ok(EncodedBody::encode(&optional_object_address(
                    &self.bus_name,
                    object,
                ))?)
            }
            "GetURI" => {
                let index = args.read_i32()?;
                let uri = self.node.uri(index).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(uri,))?)
            }
            "IsValid" => {
                let valid = self.node.hyperlink_is_valid().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(valid,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

impl Interface for HyperlinkInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Hyperlink"
    }

    dbus_properties!(
        self,
        get: {
            "NAnchors": "n" => self.node.n_anchors().map_err(self.map_err()),
            "StartIndex": "i" => self.node.hyperlink_start_index().map_err(self.map_err()),
            "EndIndex": "i" => self.node.hyperlink_end_index().map_err(self.map_err()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetObject" | "GetURI" => Some("i"),
            "IsValid" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetObject"><arg type="i" direction="in"/><arg type="(so)" direction="out"/></method>
    <method name="GetURI"><arg type="i" direction="in"/><arg type="s" direction="out"/></method>
    <method name="IsValid"><arg type="b" direction="out"/></method>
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

pub(crate) struct ImageInterface(PlatformNode);

impl ImageInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.0, error)
    }
}

impl Interface for ImageInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Image"
    }

    dbus_properties!(
        self,
        get: {
            "ImageDescription": "s" => self.0.image_description().map_err(self.map_err()),
            "ImageLocale": "s" => Err::<String, _>(MethodError::not_supported("image locale is not supported")),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetImageExtents" | "GetImagePosition" => Some("u"),
            "GetImageSize" => Some(""),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetImageExtents"><arg type="u" direction="in"/><arg type="(iiii)" direction="out"/></method>
    <method name="GetImagePosition"><arg type="u" direction="in"/><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
    <method name="GetImageSize"><arg type="i" direction="out"/><arg type="i" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetImageExtents" => {
                let coord_type = CoordType::decode(args)?;
                let rect = self.0.image_extents(coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(rect,))?)
            }
            "GetImagePosition" => {
                let coord_type = CoordType::decode(args)?;
                let pos = self.0.image_position(coord_type).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&pos)?)
            }
            "GetImageSize" => {
                let size = self.0.image_size().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&size)?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}

fn doc_unsupported() -> MethodError {
    MethodError::not_supported("document operation is not supported")
}

pub(crate) struct DocumentInterface(PlatformNode);

impl DocumentInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> MethodError {
        |error| map_node_error(&self.0, error)
    }
}

impl Interface for DocumentInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Document"
    }

    dbus_properties!(
        self,
        get: {
            "CurrentPageNumber": "i" => Err::<i32, _>(doc_unsupported()),
            "PageCount": "i" => Err::<i32, _>(doc_unsupported()),
        }
    );

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        match member {
            "GetAttributeValue" => Some("s"),
            "GetAttributes" | "GetLocale" | "GetTextSelections" => Some(""),
            "SetTextSelections" => Some("a((so)i(so)ib)"),
            _ => None,
        }
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetAttributeValue"><arg type="s" direction="in"/><arg type="s" direction="out"/></method>
    <method name="GetAttributes"><arg type="a{ss}" direction="out"/></method>
    <method name="GetLocale"><arg type="s" direction="out"/></method>
    <method name="GetTextSelections"><arg type="a((so)i(so)ib)" direction="out"/></method>
    <method name="SetTextSelections"><arg type="a((so)i(so)ib)" direction="in"/><arg type="b" direction="out"/></method>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetAttributeValue" => {
                let attr = args.read_str()?;
                let val = self.0.document_attribute_value(attr).map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(val,))?)
            }
            "GetAttributes" => {
                let attrs = self.0.document_attributes().map_err(self.map_err())?;
                Ok(EncodedBody::encode(&(attrs,))?)
            }
            "GetLocale" | "GetTextSelections" => Err(doc_unsupported()),
            "SetTextSelections" => {
                let _selections = Vec::<DocumentTextSelection>::decode(args)?;
                Err(doc_unsupported())
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}