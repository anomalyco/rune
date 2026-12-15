//! `org.a11y.atspi.Cache` interface and cache-item builders.

use std::sync::{Arc, OnceLock};

use zbus::names::{OwnedUniqueName, UniqueName};
use zbus::{fdo, interface};

use super::super::node::{PlatformNode, PlatformRoot};
use super::super::wire::{CacheItem, CacheNode, NodeIdOrRoot, ObjectAddress, ObjectId, Result};
use super::map_root_error;

pub(crate) fn cache_item_for_node(bus_name: &UniqueName<'_>, node: &PlatformNode) -> Result<CacheItem> {
    Ok(cache_item(bus_name, node.cache_node()?))
}

fn cache_item(bus_name: &UniqueName<'_>, node: CacheNode) -> CacheItem {
    let parent = match node.parent {
        NodeIdOrRoot::Root => ObjectId::Root,
        NodeIdOrRoot::Node(node_id) => ObjectId::Node {
            adapter: node.adapter_id,
            node: node_id,
        },
    };
    CacheItem {
        object: ObjectId::Node {
            adapter: node.adapter_id,
            node: node.id,
        }
        .to_address(bus_name),
        app: ObjectId::Root.to_address(bus_name),
        parent: parent.to_address(bus_name),
        index: node.index_in_parent,
        children: node.child_count,
        ifaces: node.interfaces,
        short_name: node.name,
        role: node.role,
        name: node.description,
        states: node.states,
    }
}

fn application_cache_item(
    bus_name: &UniqueName<'_>,
    root: &PlatformRoot,
    desktop: ObjectAddress,
) -> Result<CacheItem> {
    Ok(CacheItem {
        object: ObjectId::Root.to_address(bus_name),
        app: ObjectId::Root.to_address(bus_name),
        parent: desktop,
        index: root.index_in_parent(),
        children: root.child_count()?,
        ifaces: root.interfaces(),
        short_name: root.name()?,
        role: root.role(),
        name: root.description()?,
        states: root.state(),
    })
}

pub(crate) struct CacheInterface {
    bus_name: OwnedUniqueName,
    root: PlatformRoot,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl CacheInterface {
    pub(crate) fn new(
        bus_name: OwnedUniqueName,
        root: PlatformRoot,
        desktop: Arc<OnceLock<ObjectAddress>>,
    ) -> Self {
        Self {
            bus_name,
            root,
            desktop,
        }
    }

    pub(crate) fn items(&self) -> Result<Vec<CacheItem>> {
        let bus_name = self.bus_name.inner();
        let descendants: Vec<CacheItem> = self
            .root
            .map_descendant_cache_nodes(|node| cache_item(bus_name, node))?;
        let desktop = self.desktop.get().cloned().unwrap_or_default();
        let mut items = Vec::with_capacity(descendants.len() + 1);
        items.push(application_cache_item(bus_name, &self.root, desktop)?);
        items.extend(descendants);
        Ok(items)
    }
}

#[interface(name = "org.a11y.atspi.Cache")]
impl CacheInterface {
    fn get_items(&self) -> fdo::Result<Vec<CacheItem>> {
        self.items().map_err(map_root_error)
    }
}