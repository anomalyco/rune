//! `org.a11y.atspi.{Component, Action, Hyperlink, Image, Document}` interfaces.

use std::collections::HashMap;

use zbus::names::OwnedUniqueName;
use zbus::{fdo, interface};

use super::super::node::PlatformNode;
use super::super::wire::{
    AtspiAction, AtspiRect, CoordType, DocumentTextSelection, Error, Layer, ObjectAddress,
    ObjectId, ScrollType,
};
use super::{map_node_error, optional_object_address};

pub(crate) struct ComponentInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl ComponentInterface {
    pub(crate) fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }
}

#[interface(name = "org.a11y.atspi.Component")]
impl ComponentInterface {
    fn contains(&self, x: i32, y: i32, coord_type: CoordType) -> fdo::Result<bool> {
        self.node
            .contains(x, y, coord_type)
            .map_err(self.map_err())
    }

    fn get_accessible_at_point(
        &self,
        x: i32,
        y: i32,
        coord_type: CoordType,
    ) -> fdo::Result<(ObjectAddress,)> {
        let accessible = self
            .node
            .accessible_at_point(x, y, coord_type)
            .map_err(self.map_err())?
            .map(|node| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node,
            });
        Ok(optional_object_address(self.bus_name.inner(), accessible))
    }

    fn get_extents(&self, coord_type: CoordType) -> fdo::Result<(AtspiRect,)> {
        self.node
            .extents(coord_type)
            .map(|rect| (rect,))
            .map_err(self.map_err())
    }

    fn get_layer(&self) -> fdo::Result<Layer> {
        self.node.layer().map_err(self.map_err())
    }

    fn grab_focus(&self) -> fdo::Result<bool> {
        self.node.grab_focus().map_err(self.map_err())
    }

    fn scroll_to(&self, scroll_type: ScrollType) -> fdo::Result<bool> {
        self.node.scroll_to(scroll_type).map_err(self.map_err())
    }

    fn scroll_to_point(&self, coord_type: CoordType, x: i32, y: i32) -> fdo::Result<bool> {
        self.node
            .scroll_to_point(coord_type, x, y)
            .map_err(self.map_err())
    }
}

pub(crate) struct ActionInterface(PlatformNode);

impl ActionInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.0, error)
    }
}

#[interface(name = "org.a11y.atspi.Action")]
impl ActionInterface {
    #[zbus(property)]
    fn n_actions(&self) -> fdo::Result<i32> {
        self.0.n_actions().map_err(self.map_err())
    }

    fn get_description(&self, _index: i32) -> &str {
        ""
    }

    fn get_name(&self, index: i32) -> fdo::Result<String> {
        self.0.action_name(index).map_err(self.map_err())
    }

    fn get_localized_name(&self, index: i32) -> fdo::Result<String> {
        self.0.action_name(index).map_err(self.map_err())
    }

    fn get_key_binding(&self, _index: i32) -> &str {
        ""
    }

    fn get_actions(&self) -> fdo::Result<Vec<AtspiAction>> {
        self.0.actions().map_err(self.map_err())
    }

    fn do_action(&self, index: i32) -> fdo::Result<bool> {
        self.0.do_action(index).map_err(self.map_err())
    }
}

pub(crate) struct HyperlinkInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl HyperlinkInterface {
    pub(crate) fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }
}

#[interface(name = "org.a11y.atspi.Hyperlink")]
impl HyperlinkInterface {
    #[zbus(property)]
    fn n_anchors(&self) -> fdo::Result<i16> {
        self.node.n_anchors().map_err(self.map_err())
    }

    #[zbus(property)]
    fn start_index(&self) -> fdo::Result<i32> {
        self.node.hyperlink_start_index().map_err(self.map_err())
    }

    #[zbus(property)]
    fn end_index(&self) -> fdo::Result<i32> {
        self.node.hyperlink_end_index().map_err(self.map_err())
    }

    fn get_object(&self, index: i32) -> fdo::Result<(ObjectAddress,)> {
        let object = self
            .node
            .hyperlink_object(index)
            .map_err(self.map_err())?
            .map(|node| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node,
            });
        Ok(optional_object_address(self.bus_name.inner(), object))
    }

    #[zbus(name = "GetURI")]
    fn get_uri(&self, index: i32) -> fdo::Result<String> {
        self.node.uri(index).map_err(self.map_err())
    }

    fn is_valid(&self) -> fdo::Result<bool> {
        self.node.hyperlink_is_valid().map_err(self.map_err())
    }
}

pub(crate) struct ImageInterface(PlatformNode);

impl ImageInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.0, error)
    }
}

#[interface(name = "org.a11y.atspi.Image")]
impl ImageInterface {
    #[zbus(property)]
    fn image_description(&self) -> fdo::Result<String> {
        self.0.image_description().map_err(self.map_err())
    }

    #[zbus(property)]
    fn image_locale(&self) -> fdo::Result<String> {
        Err(fdo::Error::NotSupported(
            "image locale is not supported".into(),
        ))
    }

    fn get_image_extents(&self, coord_type: CoordType) -> fdo::Result<(AtspiRect,)> {
        self.0
            .image_extents(coord_type)
            .map(|rect| (rect,))
            .map_err(self.map_err())
    }

    fn get_image_position(&self, coord_type: CoordType) -> fdo::Result<(i32, i32)> {
        self.0.image_position(coord_type).map_err(self.map_err())
    }

    fn get_image_size(&self) -> fdo::Result<(i32, i32)> {
        self.0.image_size().map_err(self.map_err())
    }
}

fn doc_unsupported() -> fdo::Error {
    fdo::Error::NotSupported("document operation is not supported".into())
}

pub(crate) struct DocumentInterface(PlatformNode);

impl DocumentInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self(node)
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.0, error)
    }
}

#[interface(name = "org.a11y.atspi.Document")]
impl DocumentInterface {
    #[zbus(property)]
    fn current_page_number(&self) -> fdo::Result<i32> {
        Err(doc_unsupported())
    }

    #[zbus(property)]
    fn page_count(&self) -> fdo::Result<i32> {
        Err(doc_unsupported())
    }

    fn get_attribute_value(&self, attribute_name: &str) -> fdo::Result<String> {
        self.0
            .document_attribute_value(attribute_name)
            .map_err(self.map_err())
    }

    fn get_attributes(&self) -> fdo::Result<HashMap<&'static str, String>> {
        self.0.document_attributes().map_err(self.map_err())
    }

    fn get_locale(&self) -> fdo::Result<String> {
        Err(doc_unsupported())
    }

    fn get_text_selections(&self) -> fdo::Result<Vec<DocumentTextSelection>> {
        Err(doc_unsupported())
    }

    fn set_text_selections(&self, _selections: Vec<DocumentTextSelection>) -> fdo::Result<bool> {
        Err(doc_unsupported())
    }
}