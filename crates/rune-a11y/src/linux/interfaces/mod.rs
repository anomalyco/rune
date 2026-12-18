//! `rune-dbus` [`rune_dbus::Interface`] adapters exposing AT-SPI2 interfaces over [`PlatformNode`]
//! and [`PlatformRoot`].

mod accessible;
mod cache;
mod collection;
mod component_action;
mod hypertext;
mod table;
mod table_cell;
mod text;
mod value_selection;

use rune_dbus::MethodError;

use super::node::PlatformNode;
use super::wire::{Error, ObjectAddress, ObjectId, map_error};

pub(super) fn map_root_error(error: Error) -> MethodError {
    map_error(ObjectId::Root, error)
}

pub(super) fn map_node_error(node: &PlatformNode, error: Error) -> MethodError {
    map_error(
        ObjectId::Node {
            adapter: node.adapter_id(),
            node: node.id(),
        },
        error,
    )
}

pub(super) fn optional_object_address(
    bus_name: &str,
    object_id: Option<ObjectId>,
) -> (ObjectAddress,) {
    match object_id {
        Some(id) => (id.to_address(bus_name),),
        None => (ObjectAddress::null(),),
    }
}

pub(crate) use accessible::{ApplicationInterface, NodeAccessibleInterface, RootAccessibleInterface};
pub(crate) use cache::{CacheInterface, cache_item_for_node};
pub(crate) use collection::CollectionInterface;
pub(crate) use component_action::{
    ActionInterface, ComponentInterface, DocumentInterface, HyperlinkInterface, ImageInterface,
};
pub(crate) use hypertext::HypertextInterface;
pub(crate) use table::TableInterface;
pub(crate) use table_cell::TableCellInterface;
pub(crate) use text::{EditableTextInterface, TextInterface};
pub(crate) use value_selection::{SelectionInterface, ValueInterface};