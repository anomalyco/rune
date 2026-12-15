//! `org.a11y.atspi.Accessible` (node and root) and `org.a11y.atspi.Application` interfaces.

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use zbus::names::OwnedUniqueName;
use zbus::{fdo, interface};

use super::super::node::{PlatformNode, PlatformRoot};
use super::super::wire::{
    AtspiRole, Error, InterfaceSet, NodeIdOrRoot, ObjectAddress, ObjectId, RelationType, StateSet,
};
use super::{map_node_error, map_root_error, optional_object_address};

pub(crate) struct NodeAccessibleInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl NodeAccessibleInterface {
    pub(crate) fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl NodeAccessibleInterface {
    #[zbus(property)]
    fn name(&self) -> fdo::Result<String> {
        self.node.name().map_err(self.map_err())
    }

    #[zbus(property)]
    fn description(&self) -> fdo::Result<String> {
        self.node.description().map_err(self.map_err())
    }

    #[zbus(property)]
    fn parent(&self) -> fdo::Result<ObjectAddress> {
        self.node.parent().map_err(self.map_err()).map(|parent| {
            match parent {
                NodeIdOrRoot::Node(node) => ObjectId::Node {
                    adapter: self.node.adapter_id(),
                    node,
                },
                NodeIdOrRoot::Root => ObjectId::Root,
            }
            .to_address(self.bus_name.inner())
        })
    }

    #[zbus(property)]
    fn child_count(&self) -> fdo::Result<i32> {
        self.node.child_count().map_err(self.map_err())
    }

    #[zbus(property)]
    fn locale(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn accessible_id(&self) -> fdo::Result<String> {
        self.node.accessible_id().map_err(self.map_err())
    }

    fn get_child_at_index(&self, index: i32) -> fdo::Result<(ObjectAddress,)> {
        let index = usize::try_from(index)
            .map_err(|_| fdo::Error::InvalidArgs("Index can't be negative.".into()))?;
        let child = self
            .node
            .child_at_index(index)
            .map_err(self.map_err())?
            .map(|child| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node: child,
            });
        Ok(optional_object_address(self.bus_name.inner(), child))
    }

    fn get_children(&self) -> fdo::Result<Vec<ObjectAddress>> {
        self.node
            .map_children(|child| {
                ObjectId::Node {
                    adapter: self.node.adapter_id(),
                    node: child,
                }
                .to_address(self.bus_name.inner())
            })
            .map_err(self.map_err())
    }

    fn get_index_in_parent(&self) -> fdo::Result<i32> {
        self.node.index_in_parent().map_err(self.map_err())
    }

    fn get_relation_set(&self) -> fdo::Result<Vec<(RelationType, Vec<ObjectAddress>)>> {
        self.node
            .relation_set(|relation| {
                ObjectId::Node {
                    adapter: self.node.adapter_id(),
                    node: relation,
                }
                .to_address(self.bus_name.inner())
            })
            .map(|set| set.into_iter().collect())
            .map_err(self.map_err())
    }

    fn get_role(&self) -> fdo::Result<AtspiRole> {
        self.node.role().map_err(self.map_err())
    }

    fn get_localized_role_name(&self) -> fdo::Result<String> {
        self.node.localized_role_name().map_err(self.map_err())
    }

    fn get_state(&self) -> StateSet {
        self.node.state()
    }

    fn get_attributes(&self) -> fdo::Result<HashMap<&str, String>> {
        self.node.attributes().map_err(self.map_err())
    }

    fn get_application(&self) -> (ObjectAddress,) {
        (ObjectId::Root.to_address(self.bus_name.inner()),)
    }

    fn get_interfaces(&self) -> fdo::Result<InterfaceSet> {
        self.node.interfaces().map_err(self.map_err())
    }
}

pub(crate) struct RootAccessibleInterface {
    bus_name: OwnedUniqueName,
    root: PlatformRoot,
    desktop: Arc<OnceLock<ObjectAddress>>,
}

impl RootAccessibleInterface {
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
}

#[interface(name = "org.a11y.atspi.Accessible")]
impl RootAccessibleInterface {
    #[zbus(property)]
    fn name(&self) -> fdo::Result<String> {
        self.root.name().map_err(map_root_error)
    }

    #[zbus(property)]
    fn description(&self) -> fdo::Result<String> {
        self.root.description().map_err(map_root_error)
    }

    #[zbus(property)]
    fn parent(&self) -> ObjectAddress {
        self.desktop.get().cloned().unwrap_or_default()
    }

    #[zbus(property)]
    fn child_count(&self) -> fdo::Result<i32> {
        self.root.child_count().map_err(map_root_error)
    }

    #[zbus(property)]
    fn locale(&self) -> &str {
        ""
    }

    #[zbus(property)]
    fn accessible_id(&self) -> &str {
        ""
    }

    fn get_child_at_index(&self, index: i32) -> fdo::Result<(ObjectAddress,)> {
        let index = usize::try_from(index)
            .map_err(|_| fdo::Error::InvalidArgs("Index can't be negative.".into()))?;
        let child = self
            .root
            .child_id_at_index(index)
            .map_err(map_root_error)?
            .map(|(adapter, node)| ObjectId::Node { adapter, node });
        Ok(optional_object_address(self.bus_name.inner(), child))
    }

    fn get_children(&self) -> fdo::Result<Vec<ObjectAddress>> {
        self.root
            .map_child_ids(|(adapter, node)| {
                ObjectId::Node { adapter, node }.to_address(self.bus_name.inner())
            })
            .map_err(map_root_error)
    }

    fn get_index_in_parent(&self) -> i32 {
        self.root.index_in_parent()
    }

    fn get_relation_set(&self) -> Vec<(RelationType, Vec<ObjectAddress>)> {
        Vec::new()
    }

    fn get_role(&self) -> AtspiRole {
        self.root.role()
    }

    fn get_state(&self) -> StateSet {
        self.root.state()
    }

    fn get_application(&self) -> (ObjectAddress,) {
        (ObjectId::Root.to_address(self.bus_name.inner()),)
    }

    fn get_interfaces(&self) -> InterfaceSet {
        self.root.interfaces()
    }
}

pub(crate) struct ApplicationInterface(pub(crate) PlatformRoot);

#[interface(name = "org.a11y.atspi.Application")]
impl ApplicationInterface {
    #[zbus(property)]
    fn toolkit_name(&self) -> fdo::Result<String> {
        self.0.toolkit_name().map_err(map_root_error)
    }

    #[zbus(property)]
    fn version(&self) -> fdo::Result<String> {
        self.0.toolkit_version().map_err(map_root_error)
    }

    #[zbus(property)]
    fn atspi_version(&self) -> &str {
        "2.1"
    }

    #[zbus(property)]
    fn id(&self) -> fdo::Result<i32> {
        self.0.id().map_err(map_root_error)
    }

    #[zbus(property)]
    fn set_id(&mut self, id: i32) -> fdo::Result<()> {
        self.0.set_id(id).map_err(map_root_error)
    }
}