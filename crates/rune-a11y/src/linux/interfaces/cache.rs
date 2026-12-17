//! `org.a11y.atspi.Cache` interface and cache-item builders.

use std::sync::{Arc, OnceLock};

use rune_dbus::{CallContext, Decoder, EncodedBody, Interface, MethodError, fdo};

use super::super::node::{PlatformNode, PlatformRoot};
use super::super::wire::{CacheItem, CacheNode, NodeIdOrRoot, ObjectAddress, ObjectId, Result};
use super::map_root_error;

pub(crate) fn cache_item_for_node(bus_name: &str, node: &PlatformNode) -> Result<CacheItem> {
    Ok(cache_item(bus_name, node.cache_node()?))
}

fn cache_item(bus_name: &str, node: CacheNode) -> CacheItem {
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
    bus_name: &str,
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
    bus_name: String,
    root: PlatformRoot,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl CacheInterface {
    pub(crate) fn new(
        bus_name: String,
        root: PlatformRoot,
        desktop: Arc<OnceLock<ObjectAddress>>,
    ) -> Self {
        Self { bus_name, root, desktop }
    }

    pub(crate) fn items(&self) -> Result<Vec<CacheItem>> {
        let bus_name = self.bus_name.as_str();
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

impl Interface for CacheInterface {
    fn name(&self) -> &'static str {
        "org.a11y.atspi.Cache"
    }

    fn expected_method_signature(&self, member: &str) -> Option<&'static str> {
        (member == "GetItems").then_some("")
    }

    fn introspect_methods(&self, out: &mut String) {
        out.push_str(r#"    <method name="GetItems"><arg type="a((so)(so)(so)iiassusau)" direction="out"/></method>
    <signal name="AddAccessible"><arg type="((so)(so)(so)iiassusau)"/></signal>
    <signal name="RemoveAccessible"><arg type="(so)"/></signal>
"#);
    }

    fn call(
        &self,
        _ctx: &CallContext<'_>,
        member: &str,
        _args: &mut Decoder<'_>,
    ) -> fdo::Result<EncodedBody> {
        match member {
            "GetItems" => {
                let items = self.items().map_err(map_root_error)?;
                Ok(EncodedBody::encode(&(items,))?)
            }
            other => Err(MethodError::unknown_method(other)),
        }
    }
}