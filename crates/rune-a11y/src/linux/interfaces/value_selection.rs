//! `org.a11y.atspi.Value` and `org.a11y.atspi.Selection` interfaces.

use zbus::names::OwnedUniqueName;
use zbus::{fdo, interface};

use super::super::node::PlatformNode;
use super::super::wire::{Error, ObjectAddress, ObjectId};
use super::{map_node_error, optional_object_address};

pub(crate) struct ValueInterface {
    node: PlatformNode,
}

impl ValueInterface {
    pub(crate) fn new(node: PlatformNode) -> Self {
        Self { node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }
}

#[interface(name = "org.a11y.atspi.Value")]
impl ValueInterface {
    #[zbus(property)]
    fn minimum_value(&self) -> fdo::Result<f64> {
        self.node.minimum_value().map_err(self.map_err())
    }

    #[zbus(property)]
    fn maximum_value(&self) -> fdo::Result<f64> {
        self.node.maximum_value().map_err(self.map_err())
    }

    #[zbus(property)]
    fn minimum_increment(&self) -> fdo::Result<f64> {
        self.node.minimum_increment().map_err(self.map_err())
    }

    #[zbus(property)]
    fn current_value(&self) -> fdo::Result<f64> {
        self.node.current_value().map_err(self.map_err())
    }

    #[zbus(property)]
    fn set_current_value(&mut self, value: f64) -> fdo::Result<()> {
        self.node.set_current_value(value).map_err(self.map_err())
    }
}

pub(crate) struct SelectionInterface {
    bus_name: OwnedUniqueName,
    node: PlatformNode,
}

impl SelectionInterface {
    pub(crate) fn new(bus_name: OwnedUniqueName, node: PlatformNode) -> Self {
        Self { bus_name, node }
    }

    fn map_err(&self) -> impl '_ + FnOnce(Error) -> fdo::Error {
        |error| map_node_error(&self.node, error)
    }
}

fn map_child_index(index: i32) -> fdo::Result<usize> {
    usize::try_from(index)
        .map_err(|_| fdo::Error::InvalidArgs("Index can't be negative.".into()))
}

#[interface(name = "org.a11y.atspi.Selection")]
impl SelectionInterface {
    #[zbus(property)]
    fn n_selected_children(&self) -> fdo::Result<i32> {
        self.node.n_selected_children().map_err(self.map_err())
    }

    fn get_selected_child(&self, selected_child_index: i32) -> fdo::Result<(ObjectAddress,)> {
        let child = self
            .node
            .selected_child(map_child_index(selected_child_index)?)
            .map_err(self.map_err())?
            .map(|child| ObjectId::Node {
                adapter: self.node.adapter_id(),
                node: child,
            });
        Ok(optional_object_address(self.bus_name.inner(), child))
    }

    fn select_child(&self, child_index: i32) -> fdo::Result<bool> {
        self.node
            .select_child(map_child_index(child_index)?)
            .map_err(self.map_err())
    }

    fn deselect_selected_child(&self, selected_child_index: i32) -> fdo::Result<bool> {
        self.node
            .deselect_selected_child(map_child_index(selected_child_index)?)
            .map_err(self.map_err())
    }

    fn is_child_selected(&self, child_index: i32) -> fdo::Result<bool> {
        self.node
            .is_child_selected(map_child_index(child_index)?)
            .map_err(self.map_err())
    }

    fn select_all(&self) -> fdo::Result<bool> {
        self.node.select_all().map_err(self.map_err())
    }

    fn clear_selection(&self) -> fdo::Result<bool> {
        self.node.clear_selection().map_err(self.map_err())
    }

    fn deselect_child(&self, child_index: i32) -> fdo::Result<bool> {
        self.node
            .deselect_child(map_child_index(child_index)?)
            .map_err(self.map_err())
    }
}